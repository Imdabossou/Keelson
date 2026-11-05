//! The print queue, and the small API a print agent talks to. An agent can do nothing else: its key isn't a sign-in.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::db;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// A job that was handed out and never heard of again goes back in the queue, this many times.
const MAX_ATTEMPTS: i32 = 5;

pub async fn add_agent(c: &mut PgConnection, name: &str) -> Result<String> {
    if name.trim().is_empty() {
        return rule("Name the PC this agent runs on.");
    }
    let id: Uuid = sqlx::query_scalar("insert into print_agents (name) values ($1) returning id").bind(name.trim()).fetch_one(&mut *c).await?;
    new_key(c, id).await
}

/// A fresh key replaces the old one straight away. It is shown this once and only its hash is kept.
pub async fn new_key(c: &mut PgConnection, agent: Uuid) -> Result<String> {
    let token = format!("kpa_{}", new_token());
    let n = sqlx::query("update print_agents set token_hash = $2, version = version + 1 where id = $1").bind(agent).bind(sha256_hex(&token)).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Choose one of this company's print agents.");
    }
    Ok(format!("Copy this key into the agent now. It won't be shown again: {token}"))
}

pub async fn send_to_printer(c: &mut PgConnection, resource: &str, id: Uuid, printer: Uuid, copies: i32) -> Result<()> {
    let (document, table, prefix) = match resource {
        "sales_orders" => ("pick_list", "sales_orders", "Pick list"),
        "shipments" => ("shipment", "shipments", "Shipment"),
        "pick_waves" => ("pick_wave", "pick_waves", "Pick wave"),
        "ar_invoices" => ("ar_invoice", "invoices", "Invoice"),
        _ => return rule("This can't be printed."),
    };
    if !(1..=20).contains(&copies) {
        return rule("Choose from 1 to 20 copies.");
    }
    let number: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select number from {table} where id = $1"))).bind(id).fetch_one(&mut *c).await?;
    sqlx::query("insert into print_jobs (printer_id, document, record_id, label, copies) values ($1,$2,$3,$4,$5)").bind(printer).bind(document).bind(id).bind(format!("{prefix} {number}")).bind(copies).execute(&mut *c).await?;
    Ok(())
}

pub async fn retry(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let n = sqlx::query("update print_jobs set status = 'queued', attempts = 0, error = null, claimed_at = null, version = version + 1 where id = $1 and status in ('failed','cancelled')").bind(id).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only a job that failed or was cancelled can be tried again.");
    }
    Ok(())
}

pub async fn cancel(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let n = sqlx::query("update print_jobs set status = 'cancelled', version = version + 1 where id = $1 and status in ('queued','failed')").bind(id).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("This job has already gone to the printer.");
    }
    Ok(())
}

/// Who is calling. Answers with the same refusal for every kind of bad key.
async fn agent(st: &AppState, headers: &HeaderMap) -> Result<(Uuid, Uuid)> {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).filter(|t| t.starts_with("kpa_")).ok_or(AppError::Unauthorized)?;
    let hash = sha256_hex(token);
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.lookup_hash', $1, true)").bind(&hash).execute(&mut *tx).await?;
    let row = sqlx::query("select tenant_id, id from print_agents where token_hash = $1 and active").bind(&hash).fetch_optional(&mut *tx).await?.ok_or(AppError::Unauthorized)?;
    tx.commit().await?;
    Ok((row.get("tenant_id"), row.get("id")))
}

/// Hands out what is waiting for this agent's printers. Each job goes to one caller, even with two running.
pub async fn next_jobs(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>> {
    let (tenant, agent) = agent(&st, &headers).await?;
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await?;
    sqlx::query("update print_agents set last_seen_at = now() where id = $1").bind(agent).execute(&mut *tx).await?;
    sqlx::query(
        "update print_jobs j set status = 'failed', error = 'The print agent took it and never said what happened.', version = j.version + 1
         from printers p where p.id = j.printer_id and p.agent_id = $1 and j.status = 'sent' and j.claimed_at < now() - interval '10 minutes' and j.attempts >= $2",
    )
    .bind(agent)
    .bind(MAX_ATTEMPTS)
    .execute(&mut *tx)
    .await?;
    let rows = sqlx::query(
        "with next as (
           select j.id from print_jobs j join printers p on p.id = j.printer_id
           where p.agent_id = $1 and p.active and (j.status = 'queued' or (j.status = 'sent' and j.claimed_at < now() - interval '10 minutes'))
           order by j.created_at limit 10 for update of j skip locked)
         update print_jobs j set status = 'sent', claimed_at = now(), attempts = j.attempts + 1, version = j.version + 1
         from next, printers p where j.id = next.id and p.id = j.printer_id
         returning j.id, j.label, j.copies, p.device_name",
    )
    .bind(agent)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let jobs: Vec<Value> = rows.iter().map(|r| json!({"id": r.get::<Uuid, _>("id"), "label": r.get::<String, _>("label"), "copies": r.get::<i32, _>("copies"), "printer": r.get::<String, _>("device_name")})).collect();
    Ok(Json(json!({"jobs": jobs})))
}

pub async fn job_pdf(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Result<Response> {
    let (tenant, agent) = agent(&st, &headers).await?;
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await?;
    let job = sqlx::query("select j.document, j.record_id from print_jobs j join printers p on p.id = j.printer_id where j.id = $1 and p.agent_id = $2 and j.status = 'sent'").bind(id).bind(agent).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let (_, body) = crate::documents::print_document(&mut tx, tenant, &job.get::<String, _>("document"), job.get("record_id")).await?;
    tx.commit().await?;
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, "application/pdf")], body).into_response())
}

#[derive(Deserialize)]
pub struct Outcome {
    pub ok: bool,
    pub error: Option<String>,
}

pub async fn job_done(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>, Json(b): Json<Outcome>) -> Result<Json<Value>> {
    let (tenant, agent) = agent(&st, &headers).await?;
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await?;
    let error: String = b.error.unwrap_or_else(|| "The printer reported a problem.".into()).chars().take(500).collect();
    let n = sqlx::query(
        "update print_jobs j set status = case when $3 then 'printed' when j.attempts >= $5 then 'failed' else 'queued' end,
                printed_at = case when $3 then now() end, error = case when $3 then null else $4 end, version = j.version + 1
         from printers p where j.id = $1 and p.id = j.printer_id and p.agent_id = $2 and j.status = 'sent'",
    )
    .bind(id)
    .bind(agent)
    .bind(b.ok)
    .bind(error)
    .bind(MAX_ATTEMPTS)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if n == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(json!({"ok": true})))
}
