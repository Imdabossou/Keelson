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
use sqlx::{Connection, PgConnection};
use std::time::Duration;
use uuid::Uuid;

fn party(ctx: &Ctx) -> Result<Uuid> {
    ctx.party_id.filter(|_| ctx.can("portal.read")).ok_or_else(|| AppError::Forbidden("This sign-in is not linked to a customer.".into()))
}

pub async fn summary(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    let party = party(&ctx)?;
    let mut tx = ctx.begin(&st).await?;
    let customer: String = sqlx::query_scalar("select name from business_accounts where id = $1").bind(party).fetch_one(&mut *tx).await?;
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    // Each currency by itself: pounds and euros don't add up to anything.
    let balances: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('currency', currency, 'amount', sum(amount)) from (
           select currency, case doc_type when 'credit' then -open_balance else open_balance end as amount from invoices where side='ar' and party_id=$1 and status='released'
           union all
           select currency, -unapplied from payments where side='ar' and party_id=$1 and status='released') x
         group by currency having sum(amount) <> 0 order by currency",
    )
    .bind(party)
    .fetch_all(&mut *tx)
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
         from sales_orders where party_id=$1 and (status <> 'draft' or from_portal) order by date desc, number desc limit 100",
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
    Ok(Json(json!({"customer": customer, "company": company, "balances": balances, "invoices": invoices, "orders": orders, "service": service, "cases": cases, "shipments": shipments})))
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
    let notice = crate::documents::vat_notice(&mut tx, id).await?;
    tx.commit().await?;
    let mut out = row;
    out["notice"] = json!(notice);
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

/// What this customer can order. Costs and stock figures stay in-house: only whether it's in stock.
pub async fn catalogue(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    party(&ctx)?;
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', i.id, 'sku', i.sku, 'name', i.name, 'uom', i.uom,
                'in_stock', i.type <> 'stock' or coalesce((select sum(b.qty) from stock_balances b where b.item_id = i.id), 0) > coalesce((select sum(r.reserved) from stock_reservations r where r.item_id = i.id), 0))
         from items i where i.active and i.portal_visible order by i.name limit 1000",
    )
    .fetch_all(&mut *tx)
    .await?;
    let sites: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'name', name, 'address', address) from customer_sites where party_id = $1 and active order by is_default desc, name").bind(party(&ctx)?).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"items": rows, "sites": sites})))
}

#[derive(Deserialize)]
pub struct PortalLine {
    pub item_id: Uuid,
    pub qty: Decimal,
}

#[derive(Deserialize)]
pub struct PortalOrder {
    pub lines: Vec<PortalLine>,
    pub reference: Option<String>,
    pub ship_to_id: Option<Uuid>,
}

/// Prices are always the server's, worked out exactly as for an order keyed in-house. What the customer's browser says isn't asked.
async fn make_portal_order(c: &mut PgConnection, ctx: &Ctx, customer: Uuid, b: &PortalOrder) -> Result<Uuid> {
    if b.lines.is_empty() {
        return rule("Add something to the order first.");
    }
    if b.lines.len() > 200 {
        return rule("That's too many lines for one order.");
    }
    let mut lines = vec![];
    for l in &b.lines {
        if l.qty <= Decimal::ZERO || l.qty > Decimal::from(1_000_000) {
            return rule("Enter a quantity above zero.");
        }
        let offered: bool = sqlx::query_scalar("select exists(select 1 from items where id = $1 and active and portal_visible)").bind(l.item_id).fetch_one(&mut *c).await?;
        if !offered {
            return rule("One of these items can't be ordered online.");
        }
        lines.push(json!({"item_id": l.item_id, "qty": l.qty.to_string()}));
    }
    if let Some(site) = b.ship_to_id {
        let mine: bool = sqlx::query_scalar("select exists(select 1 from customer_sites where id = $1 and party_id = $2 and active)").bind(site).bind(customer).fetch_one(&mut *c).await?;
        if !mine {
            return rule("Choose one of your delivery addresses.");
        }
    }
    let warehouses: Vec<Uuid> = sqlx::query_scalar("select id from warehouses limit 2").fetch_all(&mut *c).await?;
    let warehouse = if warehouses.len() == 1 { Some(warehouses[0]) } else { None };
    let Value::Object(body) = json!({"party_id": customer, "reference": b.reference.as_deref().map(str::trim).filter(|r| !r.is_empty()), "ship_to_id": b.ship_to_id, "warehouse_id": warehouse, "notes": "Ordered online", "lines": lines}) else {
        return rule("That order could not be read.");
    };
    crate::crud::create_record(c, ctx, crate::crud::res("sales_orders")?, body).await
}

async fn priced(c: &mut PgConnection, id: Uuid) -> Result<Value> {
    Ok(sqlx::query_scalar(
        "select jsonb_build_object('number', o.number, 'currency', o.currency, 'subtotal', o.subtotal, 'tax_total', o.tax_total, 'total', o.total, 'status', o.status,
                'lines', (select jsonb_agg(jsonb_build_object('item', i.name, 'sku', i.sku, 'qty', l.qty, 'unit_price', l.unit_price, 'amount', l.amount) order by l.line_no) from sales_order_lines l join items i on i.id = l.item_id where l.order_id = o.id))
         from sales_orders o where o.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?)
}

/// The prices the order would have, without placing it.
pub async fn preview(ctx: Ctx, State(st): State<AppState>, Json(b): Json<PortalOrder>) -> Result<Json<Value>> {
    let customer = party(&ctx)?;
    let mut tx = ctx.begin(&st).await?;
    let id = make_portal_order(&mut tx, &ctx, customer, &b).await?;
    let mut out = priced(&mut tx, id).await?;
    out["number"] = Value::Null;
    tx.rollback().await?;
    Ok(Json(out))
}

pub async fn place_order(ctx: Ctx, State(st): State<AppState>, Json(b): Json<PortalOrder>) -> Result<Json<Value>> {
    let customer = party(&ctx)?;
    if ctx.read_only {
        return Err(AppError::Forbidden("This company is not accepting requests online at the moment.".into()));
    }
    st.limiter.hit(&format!("portal-order:{customer}"), 30, Duration::from_secs(3600))?;
    let mut tx = ctx.begin(&st).await?;
    let id = make_portal_order(&mut tx, &ctx, customer, &b).await?;
    sqlx::query("update sales_orders set from_portal = true where id = $1").bind(id).execute(&mut *tx).await?;
    let row = crate::crud::read_row(&mut tx, crate::crud::res("sales_orders")?, id).await?;
    crate::webhooks::emit(&mut tx, "sales_orders", "create", id, &row).await?;
    // Goes straight through if the company says so, nobody has to sign it off, and nothing stops it. If something does, staff see it as a draft.
    let auto: bool = sqlx::query_scalar("select portal_auto_confirm and not exists(select 1 from approval_rules where resource = 'sales_orders' and active) from tenants where id = app_tenant()").fetch_one(&mut *tx).await?;
    if auto {
        let mut sp = Connection::begin(&mut *tx).await?;
        match crate::orders::confirm_sales(&mut sp, &ctx, id).await {
            Ok(()) => sp.commit().await?,
            Err(AppError::Rule(_)) => sp.rollback().await?,
            Err(e) => return Err(e),
        }
    }
    let out = priced(&mut tx, id).await?;
    gl::audit(&mut tx, &ctx, "sales_orders", Some(id), "portal order", None, None).await?;
    tx.commit().await?;
    Ok(Json(out))
}
