//! The till: a sale here is an order shipped, invoiced and paid in one go, using the same documents as everyone else,
//! so stock, tax and the ledger come out exactly as they do by the long way round.
use crate::AppState;
use crate::actions;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, State};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct SaleLine {
    pub item_id: Uuid,
    pub qty: Decimal,
}

#[derive(Deserialize)]
pub struct Sale {
    pub session_id: Uuid,
    pub lines: Vec<SaleLine>,
    #[serde(default)]
    pub cash: Decimal,
    #[serde(default)]
    pub card: Decimal,
    pub customer_id: Option<Uuid>,
    /// Works the sale out in full, with its tax and offers, then undoes it, to show the customer the total.
    #[serde(default)]
    pub preview: bool,
}

fn id_of(v: Option<Value>) -> Result<Uuid> {
    v.and_then(|r| r["id"].as_str().and_then(|s| Uuid::parse_str(s).ok())).ok_or_else(|| AppError::Rule("That step did not produce a document.".into()))
}

#[allow(clippy::too_many_arguments)]
async fn pay(c: &mut PgConnection, ctx: &Ctx, party: Uuid, bank: Uuid, invoice: Uuid, amount: Decimal, currency: &str, what: &str) -> Result<()> {
    let res = crud::res("ar_payments")?;
    let mut body = Map::new();
    body.insert("party_id".into(), json!(party));
    body.insert("bank_account_id".into(), json!(bank));
    body.insert("date".into(), json!(chrono::Local::now().date_naive()));
    body.insert("amount".into(), json!(amount));
    body.insert("currency".into(), json!(currency));
    body.insert("reference".into(), json!(what));
    body.insert("lines".into(), json!([{"invoice_id": invoice, "amount": amount, "discount": 0}]));
    let id = crud::create_record(c, ctx, res, body).await?;
    Box::pin(actions::dispatch(c, ctx, res, id, "release", &Value::Null)).await?;
    Ok(())
}

pub async fn sale(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Sale>) -> Result<Json<Value>> {
    ctx.need("sales.post")?;
    if b.lines.is_empty() || b.lines.iter().any(|l| l.qty <= Decimal::ZERO) {
        return rule("Add at least one item, each with a quantity above zero.");
    }
    if b.cash < Decimal::ZERO || b.card < Decimal::ZERO {
        return rule("A payment cannot be below zero.");
    }
    let mut tx = ctx.begin(&st).await?;
    let s = sqlx::query("select s.status, r.cash_account_id, r.card_account_id, r.warehouse_id, r.customer_id from pos_sessions s join pos_registers r on r.id = s.register_id where s.id = $1 for update of s")
        .bind(b.session_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if s.get::<String, _>("status") != "open" {
        return rule("This till has been closed. Open it again to sell.");
    }
    let party = b.customer_id.unwrap_or(s.get("customer_id"));
    // Everything at the till is in the company's own currency.
    let currency = ctx.base_currency.clone();
    let today = chrono::Local::now().date_naive();
    let orders = crud::res("sales_orders")?;
    let mut body = Map::new();
    body.insert("party_id".into(), json!(party));
    body.insert("currency".into(), json!(currency));
    body.insert("date".into(), json!(today));
    body.insert("warehouse_id".into(), json!(s.get::<Uuid, _>("warehouse_id")));
    body.insert("reference".into(), json!("Till sale"));
    body.insert("lines".into(), Value::Array(b.lines.iter().map(|l| json!({"item_id": l.item_id, "qty": l.qty})).collect()));
    let order = crud::create_record(&mut tx, &ctx, orders, body).await?;
    Box::pin(actions::dispatch(&mut tx, &ctx, orders, order, "confirm", &Value::Null)).await?;
    let stock: bool = sqlx::query_scalar("select exists(select 1 from sales_order_lines l join items i on i.id = l.item_id where l.order_id = $1 and i.type in ('stock','kit'))").bind(order).fetch_one(&mut *tx).await?;
    if stock {
        let shipment = id_of(Box::pin(actions::dispatch(&mut tx, &ctx, orders, order, "create_shipment", &Value::Null)).await?)?;
        Box::pin(actions::dispatch(&mut tx, &ctx, crud::res("shipments")?, shipment, "release", &Value::Null)).await?;
    }
    let invoices = crud::res("ar_invoices")?;
    let invoice = id_of(Box::pin(actions::dispatch(&mut tx, &ctx, orders, order, "create_invoice", &Value::Null)).await?)?;
    Box::pin(actions::dispatch(&mut tx, &ctx, invoices, invoice, "release", &Value::Null)).await?;
    let total: Decimal = sqlx::query_scalar("select total from invoices where id = $1").bind(invoice).fetch_one(&mut *tx).await?;
    if b.preview {
        tx.rollback().await?;
        return Ok(Json(json!({"total": total})));
    }
    if b.cash + b.card < total {
        return rule(format!("That is {} short of the {total} total.", total - b.cash - b.card));
    }
    if b.card > total {
        return rule("A card cannot be charged more than the total, as no change comes back from it.");
    }
    let cash_taken = total - b.card;
    let change = b.cash - cash_taken;
    if b.card > Decimal::ZERO {
        pay(&mut tx, &ctx, party, s.get("card_account_id"), invoice, b.card, &currency, "Till card").await?;
    }
    if cash_taken > Decimal::ZERO {
        pay(&mut tx, &ctx, party, s.get("cash_account_id"), invoice, cash_taken, &currency, "Till cash").await?;
    }
    sqlx::query("insert into pos_sales (session_id, invoice_id, total, cash, card) values ($1,$2,$3,$4,$5)").bind(b.session_id).bind(invoice).bind(total).bind(cash_taken).bind(b.card).execute(&mut *tx).await?;
    let number: String = sqlx::query_scalar("select number from invoices where id = $1").bind(invoice).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"invoice_id": invoice, "number": number, "total": total, "change": change})))
}

/// What should be in the drawer: the float plus the cash taken.
async fn expected(c: &mut PgConnection, session: Uuid) -> Result<Decimal> {
    Ok(sqlx::query_scalar("select s.opening_float + coalesce((select sum(x.cash) from pos_sales x where x.session_id = s.id), 0) from pos_sessions s where s.id = $1").bind(session).fetch_one(&mut *c).await?)
}

/// Counts the drawer and closes the till. Any difference goes to the ledger as cash over or short, as its own cash entry.
pub async fn close(c: &mut PgConnection, ctx: &Ctx, id: Uuid, counted: Decimal) -> Result<()> {
    let s = sqlx::query("select s.status, r.cash_account_id from pos_sessions s join pos_registers r on r.id = s.register_id where s.id = $1 for update of s").bind(id).fetch_one(&mut *c).await?;
    if s.get::<String, _>("status") != "open" {
        return rule("This till is already closed.");
    }
    if counted < Decimal::ZERO {
        return rule("The count cannot be below zero.");
    }
    let want = expected(c, id).await?;
    let difference = counted - want;
    let mut txn = None;
    if !difference.is_zero() {
        let res = crud::res("cash_txns")?;
        let mut body = Map::new();
        body.insert("bank_account_id".into(), json!(s.get::<Uuid, _>("cash_account_id")));
        body.insert("date".into(), json!(chrono::Local::now().date_naive()));
        body.insert("direction".into(), json!(if difference > Decimal::ZERO { "in" } else { "out" }));
        body.insert("amount".into(), json!(difference.abs()));
        body.insert("account_id".into(), json!(crate::gl::default_account(c, "cash_over_short").await?));
        body.insert("description".into(), json!("Till count difference"));
        let t = crud::create_record(c, ctx, res, body).await?;
        Box::pin(actions::dispatch(c, ctx, res, t, "release", &Value::Null)).await?;
        txn = Some(t);
    }
    sqlx::query("update pos_sessions set status = 'closed', closed_at = now(), expected_cash = $2, counted_cash = $3, difference = $4, cash_txn_id = $5, version = version + 1 where id = $1")
        .bind(id)
        .bind(want)
        .bind(counted)
        .bind(difference)
        .bind(txn)
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// The till screen's picture of a register: its open session if any, and what has been taken so far.
pub async fn register_state(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("sales.read")?;
    let mut tx = ctx.begin(&st).await?;
    let r = sqlx::query("select code, name from pos_registers where id = $1 and active").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let session: Option<Uuid> = sqlx::query_scalar("select id from pos_sessions where register_id = $1 and status = 'open'").bind(id).fetch_optional(&mut *tx).await?;
    let (expected_cash, takings) = match session {
        Some(s) => (Some(expected(&mut tx, s).await?), sqlx::query_scalar::<_, Decimal>("select coalesce(sum(total), 0) from pos_sales where session_id = $1").bind(s).fetch_one(&mut *tx).await?),
        None => (None, Decimal::ZERO),
    };
    tx.commit().await?;
    Ok(Json(json!({"code": r.get::<String, _>("code"), "name": r.get::<String, _>("name"), "session_id": session, "expected_cash": expected_cash, "takings": takings})))
}
