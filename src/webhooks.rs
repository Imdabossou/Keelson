//! Tells other systems that something happened. Events join a queue in the same transaction as the change, so a rolled back action never announces itself.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::net;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use std::time::Duration;
use uuid::Uuid;

const MAX_ATTEMPTS: i32 = 8;

fn listens(events: &str, event: &str) -> bool {
    events.split(',').map(str::trim).any(|e| e == "*" || e == event)
}

/// Says what happened and to which record, and no more. A receiver fetches details with its own API token, so nothing private rides on the webhook.
pub async fn emit(c: &mut PgConnection, resource: &str, action: &str, id: Uuid, row: &Value) -> Result<()> {
    let endpoints = sqlx::query("select id, events from webhook_endpoints where active").fetch_all(&mut *c).await?;
    if endpoints.is_empty() {
        return Ok(());
    }
    let event = format!("{resource}.{action}");
    let mut payload = json!({"event": event, "id": id, "number": row.get("number"), "status": row.get("status"), "at": chrono::Utc::now().to_rfc3339()});
    if resource == "shipments" {
        payload["carrier"] = row.get("carrier").cloned().unwrap_or(Value::Null);
        payload["tracking_number"] = row.get("tracking_number").cloned().unwrap_or(Value::Null);
    }
    for e in endpoints {
        if listens(e.get("events"), &event) {
            sqlx::query("insert into webhook_deliveries (endpoint_id, event, payload) values ($1,$2,$3)").bind(e.get::<Uuid, _>("id")).bind(&event).bind(&payload).execute(&mut *c).await?;
        }
    }
    Ok(())
}

/// A new secret, shown once. Only the company's own systems ever see it.
pub async fn new_secret(ctx: &Ctx, st: &AppState, id: Uuid, r: &crate::meta::Res) -> Result<Value> {
    let secret = crate::auth::new_token();
    let enc = st.vault.encrypt(&secret)?;
    let mut tx = ctx.begin(st).await?;
    let done = sqlx::query("update webhook_endpoints set secret_enc = $2, version = version + 1 where id = $1").bind(id).bind(enc).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(crate::error::AppError::NotFound);
    }
    crate::gl::audit(&mut tx, ctx, r.name, Some(id), "new secret", None, None).await?;
    tx.commit().await?;
    Ok(json!({"message": format!("Signing secret, shown only now: {secret}")}))
}

pub fn signature(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{timestamp}.{body}").as_bytes());
    let bytes = mac.finalize().into_bytes();
    format!("t={timestamp},v1={}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// Waits longer after each failure, from a minute up to about an hour.
fn backoff(attempts: i32) -> Duration {
    Duration::from_secs(60 * (attempts as u64).pow(2))
}

/// One delivery pass across all companies. Each attempt's result commits on its own, so a slow receiver holds no locks.
pub async fn deliver_due(st: &AppState, owner: &PgPool) -> anyhow::Result<usize> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("select distinct tenant_id from webhook_deliveries where status = 'pending' and next_at <= now()").fetch_all(owner).await?;
    let mut sent = 0;
    for tenant in tenants {
        let test = crate::tenants::is_test(st, tenant).await;
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        // Claimed by pushing the next try forward, so a second server running this pass leaves them alone.
        let due = sqlx::query(
            "update webhook_deliveries d set next_at = now() + interval '5 minutes', attempts = d.attempts + 1 from webhook_endpoints e
             where e.id = d.endpoint_id and d.id in (select id from webhook_deliveries where status = 'pending' and next_at <= now() order by created_at limit 50 for update skip locked)
             returning d.id, d.payload, d.attempts, e.url, e.secret_enc, e.active",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for d in due {
            let id: Uuid = d.get("id");
            let attempts: i32 = d.get("attempts");
            let outcome = if test { Err((None, crate::tenants::NOT_SENT.to_string())) } else { attempt(st, d.get("url"), d.get("secret_enc"), d.get("active"), &d.get::<Value, _>("payload")).await };
            let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            match outcome {
                Ok(code) => {
                    sqlx::query("update webhook_deliveries set status = 'sent', last_status = $2, last_error = null where id = $1").bind(id).bind(code).execute(&mut *tx).await?;
                    sent += 1;
                }
                Err((code, why)) => {
                    let status = if attempts >= MAX_ATTEMPTS { "failed" } else { "pending" };
                    sqlx::query("update webhook_deliveries set status = $2, last_status = $3, last_error = $4, next_at = now() + make_interval(secs => $5) where id = $1")
                        .bind(id)
                        .bind(status)
                        .bind(code)
                        .bind(why)
                        .bind(backoff(attempts).as_secs() as f64)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            tx.commit().await?;
        }
    }
    Ok(sent)
}

async fn attempt(st: &AppState, url: String, secret_enc: Option<String>, active: bool, payload: &Value) -> std::result::Result<i32, (Option<i32>, String)> {
    if !active {
        return Err((None, "This endpoint is switched off.".to_string()));
    }
    let Some(enc) = secret_enc else { return Err((None, "This endpoint has no signing secret yet.".to_string())) };
    let secret = st.vault.decrypt(&enc).map_err(|_| (None, "The signing secret cannot be read.".to_string()))?;
    let (client, parsed) = net::safe_client(&url, st.cfg.allow_private_urls).await.map_err(|e| (None, e.to_string()))?;
    let body = payload.to_string();
    let now = chrono::Utc::now().timestamp();
    let res = client
        .post(parsed)
        .header("content-type", "application/json")
        .header("user-agent", "Keelson-Webhook")
        .header("x-keelson-signature", signature(&secret, now, &body))
        .body(body)
        .send()
        .await
        .map_err(|_| (None, "The address could not be reached.".to_string()))?;
    let code = res.status().as_u16() as i32;
    if res.status().is_success() { Ok(code) } else { Err((Some(code), format!("The address answered {code}."))) }
}
