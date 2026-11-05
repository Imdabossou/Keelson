//! What a customer sees: their own invoices, orders and service jobs, and nothing else.
//! Every query here filters on the customer tied to the signed-in person's membership.
use crate::AppState;
use crate::auth;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

fn party(ctx: &Ctx) -> Result<Uuid> {
    ctx.party_id.filter(|_| ctx.can("portal.read")).ok_or_else(|| AppError::Forbidden("This sign-in is not linked to a customer.".into()))
}

pub async fn summary(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    let mut tx = ctx.begin(&st).await?;
    let customer: String = sqlx::query_scalar("select name from business_accounts where id = $1").bind(party).fetch_one(&mut *tx).await?;
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let balance: Decimal = sqlx::query_scalar(
        "select (select coalesce(sum(case doc_type when 'credit' then -open_balance else open_balance end),0) from invoices where side='ar' and party_id=$1 and status='released')
              - (select coalesce(sum(unapplied),0) from payments where side='ar' and party_id=$1 and status='released')",
    )
    .bind(party)
    .fetch_one(&mut *tx)
    .await?;
    let invoices: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id',id,'number',number,'doc_type',doc_type,'date',date,'due_date',due_date,'currency',currency,'total',total,'open_balance',open_balance,'reference',reference)
         from invoices where side='ar' and party_id=$1 and status='released' order by date desc, number desc limit 200",
    )
    .bind(party)
    .fetch_all(&mut *tx)
    .await?;
    let orders: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('number',number,'order_type',order_type,'date',date,'currency',currency,'total',total,'status',status,'reference',reference)
         from sales_orders where party_id=$1 and status <> 'draft' order by date desc, number desc limit 100",
    )
    .bind(party)
    .fetch_all(&mut *tx)
    .await?;
    let service: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('number',number,'date',date,'status',status,'description',description) from service_orders where party_id=$1 and status <> 'cancelled' order by date desc, number desc limit 100",
    )
    .bind(party)
    .fetch_all(&mut *tx)
    .await?;
    let shipments: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('number',number,'date',date,'carrier',carrier,'tracking_number',tracking_number) from shipments where party_id=$1 and status='released' order by date desc, number desc limit 100").bind(party).fetch_all(&mut *tx).await?;
    let cases: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('number',number,'subject',subject,'status',status,'resolution',resolution,'date',created_at::date) from cases where account_id=$1 order by created_at desc limit 100").bind(party).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"customer": customer, "company": company, "balance": balance, "invoices": invoices, "orders": orders, "service": service, "cases": cases, "shipments": shipments})))
}

pub async fn invoice(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    let mut tx = ctx.begin(&st).await?;
    let row: Value = sqlx::query_scalar(
        "select jsonb_build_object('number',number,'doc_type',doc_type,'date',date,'due_date',due_date,'currency',currency,'subtotal',subtotal,'tax_total',tax_total,'total',total,'open_balance',open_balance,'reference',reference)
         from invoices where id=$1 and party_id=$2 and side='ar' and status='released'",
    )
    .bind(id)
    .bind(party)
    .fetch_one(&mut *tx)
    .await?;
    let lines: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('description',description,'qty',qty,'unit_price',unit_price,'amount',amount,'tax_amount',tax_amount) from invoice_lines where invoice_id=$1 order by line_no").bind(id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut out = row;
    out["lines"] = Value::Array(lines);
    Ok(Json(out))
}

/// A customer pays one of their own invoices by card.
pub async fn pay(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    if ctx.read_only {
        return Err(AppError::Forbidden("Online payment is not available at the moment.".into()));
    }
    let mut tx = ctx.begin(&st).await?;
    let mine: bool = sqlx::query_scalar("select exists(select 1 from invoices where id = $1 and party_id = $2 and side = 'ar' and status = 'released')").bind(id).bind(party).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    if !mine {
        return Err(AppError::NotFound);
    }
    Ok(Json(json!({"url": crate::pay::create_link(&ctx, &st, id).await?})))
}

#[derive(Deserialize)]
pub struct ServiceRequest {
    pub description: String,
}

/// A customer reports a problem. It arrives as a draft service order for the company to pick up.
pub async fn service_request(ctx: Ctx, State(st): State<AppState>, Json(b): Json<ServiceRequest>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    if ctx.read_only {
        return Err(AppError::Forbidden("This company is not accepting requests online at the moment.".into()));
    }
    let desc = b.description.trim();
    if desc.is_empty() {
        return rule("Tell us what the problem is.");
    }
    let mut tx = ctx.begin(&st).await?;
    let number = gl::next_number(&mut tx, "service_order", "SVC-").await?;
    let currency: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(party).fetch_one(&mut *tx).await?;
    let id: Uuid = sqlx::query_scalar("insert into service_orders (number, party_id, date, currency, description) values ($1,$2,current_date,$3,$4) returning id")
        .bind(&number)
        .bind(party)
        .bind(currency.unwrap_or_else(|| ctx.base_currency.clone()))
        .bind(desc)
        .fetch_one(&mut *tx)
        .await?;
    gl::audit(&mut tx, &ctx, "service_orders", Some(id), "portal request", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"number": number})))
}

#[derive(Deserialize)]
pub struct RaiseCase {
    pub subject: String,
    pub description: Option<String>,
}

/// A customer asks for help. They see the status and the answer, never the internal notes.
pub async fn raise_case(ctx: Ctx, State(st): State<AppState>, Json(b): Json<RaiseCase>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    if ctx.read_only {
        return Err(AppError::Forbidden("This company is not accepting requests online at the moment.".into()));
    }
    let subject = b.subject.trim();
    if subject.is_empty() {
        return rule("Say what this is about.");
    }
    let mut tx = ctx.begin(&st).await?;
    let number = gl::next_number(&mut tx, "case", "CAS-").await?;
    let id: Uuid = sqlx::query_scalar("insert into cases (number, account_id, subject, description) values ($1,$2,$3,$4) returning id").bind(&number).bind(party).bind(subject).bind(b.description.as_deref()).fetch_one(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "cases", Some(id), "portal request", None, None).await?;
    crate::tidy::assign(&mut tx, crate::crud::res("cases")?, id).await?;
    tx.commit().await?;
    Ok(Json(json!({"number": number})))
}

#[derive(Deserialize)]
pub struct PortalInvite {
    pub customer_id: Uuid,
    pub email: String,
}

pub async fn invite(ctx: Ctx, State(st): State<AppState>, Json(b): Json<PortalInvite>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    auth::create_portal_invite(&ctx, &st, b.customer_id, &b.email).await.map(Json)
}

/// Published help for customers. Only what is marked for them, and only for someone signed in to the portal.
pub async fn articles(ctx: Ctx, State(st): State<AppState>, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>) -> Result<Json<Value>> {
    party(&ctx)?;
    let term = q.get("q").map(|s| s.trim()).unwrap_or("");
    let pattern = format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'title', title, 'category', category, 'body', body) from kb_articles where published and for_customers and (title ilike $1 or body ilike $1) order by category nulls last, title limit 100").bind(pattern).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}
