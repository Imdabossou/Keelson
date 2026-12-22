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
    let mut tx = ctx.begin(&st).await?;
    let done = sell(&mut tx, &ctx, &b).await?;
    // A preview works everything out and keeps none of it.
    if b.preview {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
    }
    Ok(Json(done))
}

/// Sells at an open till: an order, its shipment, its invoice and the money, in the caller's transaction.
pub async fn sell(c: &mut PgConnection, ctx: &Ctx, b: &Sale) -> Result<Value> {
    if b.lines.is_empty() || b.lines.iter().any(|l| l.qty <= Decimal::ZERO) {
        return rule("Add at least one item, each with a quantity above zero.");
    }
    if b.cash < Decimal::ZERO || b.card < Decimal::ZERO {
        return rule("A payment cannot be below zero.");
    }
    let s = sqlx::query("select s.status, r.cash_account_id, r.card_account_id, r.warehouse_id, r.customer_id from pos_sessions s join pos_registers r on r.id = s.register_id where s.id = $1 for update of s")
        .bind(b.session_id)
        .fetch_optional(&mut *c)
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
    let order = crud::create_record(&mut *c, ctx, orders, body).await?;
    Box::pin(actions::dispatch(&mut *c, ctx, orders, order, "confirm", &Value::Null)).await?;
    // It is in the customer's hands, so it goes first. Short even then, it can't be sold.
    sqlx::query("update sales_orders set priority = 0 where id = $1").bind(order).execute(&mut *c).await?;
    let short: Option<String> = sqlx::query_scalar("select i.sku from stock_reservations r join items i on i.id = r.item_id where r.order_id = $1 and r.short > 0 limit 1").bind(order).fetch_optional(&mut *c).await?;
    if let Some(sku) = short {
        return rule(format!("Not enough {sku} in stock at this till's warehouse."));
    }
    let stock: bool = sqlx::query_scalar("select exists(select 1 from sales_order_lines l join items i on i.id = l.item_id where l.order_id = $1 and i.type in ('stock','kit'))").bind(order).fetch_one(&mut *c).await?;
    if stock {
        let shipment = id_of(Box::pin(actions::dispatch(&mut *c, ctx, orders, order, "create_shipment", &Value::Null)).await?)?;
        Box::pin(actions::dispatch(&mut *c, ctx, crud::res("shipments")?, shipment, "release", &Value::Null)).await?;
    }
    let invoices = crud::res("ar_invoices")?;
    let invoice = id_of(Box::pin(actions::dispatch(&mut *c, ctx, orders, order, "create_invoice", &Value::Null)).await?)?;
    Box::pin(actions::dispatch(&mut *c, ctx, invoices, invoice, "release", &Value::Null)).await?;
    let total: Decimal = sqlx::query_scalar("select total from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
    if b.preview {
        return Ok(json!({"total": total}));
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
        pay(&mut *c, ctx, party, s.get("card_account_id"), invoice, b.card, &currency, "Till card").await?;
    }
    if cash_taken > Decimal::ZERO {
        pay(&mut *c, ctx, party, s.get("cash_account_id"), invoice, cash_taken, &currency, "Till cash").await?;
    }
    sqlx::query("insert into pos_sales (session_id, invoice_id, total, cash, card, change_given) values ($1,$2,$3,$4,$5,$6)").bind(b.session_id).bind(invoice).bind(total).bind(cash_taken).bind(b.card).bind(change).execute(&mut *c).await?;
    let number: String = sqlx::query_scalar("select number from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
    Ok(json!({"invoice_id": invoice, "number": number, "total": total, "change": change}))
}

/// What should be in the drawer: the float, plus the cash taken, less the cash given back.
async fn expected(c: &mut PgConnection, session: Uuid) -> Result<Decimal> {
    Ok(sqlx::query_scalar("select s.opening_float + coalesce((select sum(x.cash) from pos_sales x where x.session_id = s.id), 0) - coalesce((select sum(r.cash) from pos_refunds r where r.session_id = s.id and r.undone_at is null), 0) from pos_sessions s where s.id = $1").bind(session).fetch_one(&mut *c).await?)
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
        Some(s) => (Some(expected(&mut tx, s).await?), sqlx::query_scalar::<_, Decimal>("select coalesce((select sum(total) from pos_sales where session_id = $1), 0) - coalesce((select sum(total) from pos_refunds where session_id = $1 and undone_at is null), 0)").bind(s).fetch_one(&mut *tx).await?),
        None => (None, Decimal::ZERO),
    };
    tx.commit().await?;
    Ok(Json(json!({"code": r.get::<String, _>("code"), "name": r.get::<String, _>("name"), "session_id": session, "expected_cash": expected_cash, "takings": takings})))
}

/// A sale found by its invoice number, with what can still be brought back.
pub async fn find_sale(ctx: Ctx, State(st): State<AppState>, Path(number): Path<String>) -> Result<Json<Value>> {
    ctx.need("sales.read")?;
    let mut tx = ctx.begin(&st).await?;
    let sale = sqlx::query("select x.id, x.invoice_id, x.total from pos_sales x join invoices i on i.id = x.invoice_id where i.number = $1").bind(&number).fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule(format!("No till sale numbered {number}.")))?;
    let lines = refundable(&mut tx, sale.get("id"), sale.get("invoice_id")).await?;
    tx.commit().await?;
    Ok(Json(json!({"sale_id": sale.get::<Uuid, _>("id"), "number": number, "total": sale.get::<Decimal, _>("total"), "lines": lines.iter().map(|l| json!({"item_id": l.item, "label": l.label, "qty": l.left, "unit_price": l.price})).collect::<Vec<_>>()})))
}

struct Left {
    item: Uuid,
    label: String,
    left: Decimal,
    price: Decimal,
    discount: Option<Decimal>,
    tax: Option<Uuid>,
    stock: bool,
}

async fn refundable(c: &mut PgConnection, sale: Uuid, invoice: Uuid) -> Result<Vec<Left>> {
    let rows = sqlx::query(
        "select l.item_id, coalesce(l.description, i.name) as label, sum(l.qty) as qty, max(l.unit_price) as price, max(l.discount_percent) as discount, (array_agg(l.tax_code_id))[1] as tax, i.type in ('stock','kit') as stock,
                coalesce((select sum(r.qty) from pos_refund_lines r join pos_refunds f on f.id = r.refund_id where f.sale_id = $2 and f.undone_at is null and r.item_id = l.item_id), 0) as back
         from invoice_lines l join items i on i.id = l.item_id where l.invoice_id = $1 group by l.item_id, l.description, i.name, i.type order by min(l.line_no)",
    )
    .bind(invoice)
    .bind(sale)
    .fetch_all(&mut *c)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Left { item: r.get("item_id"), label: r.get("label"), left: r.get::<Decimal, _>("qty") - r.get::<Decimal, _>("back"), price: r.get("price"), discount: r.get("discount"), tax: r.get("tax"), stock: r.get("stock") })
        .collect())
}

#[derive(Deserialize)]
pub struct Refund {
    pub session_id: Uuid,
    pub sale_id: Uuid,
    pub lines: Vec<SaleLine>,
    /// "cash" or "card".
    pub method: String,
}

/// Brings goods back: a return so stock comes in, a credit note at what was paid, and the money handed over.
pub async fn refund(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Refund>) -> Result<Json<Value>> {
    ctx.need("sales.post")?;
    ctx.need("inventory.post")?;
    if b.lines.is_empty() || b.lines.iter().any(|l| l.qty <= Decimal::ZERO) {
        return rule("Choose what is coming back, each with a quantity above zero.");
    }
    if !matches!(b.method.as_str(), "cash" | "card") {
        return rule("Choose cash or card.");
    }
    let mut tx = ctx.begin(&st).await?;
    let s = sqlx::query("select s.status, r.cash_account_id, r.card_account_id, r.warehouse_id from pos_sessions s join pos_registers r on r.id = s.register_id where s.id = $1 for update of s").bind(b.session_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if s.get::<String, _>("status") != "open" {
        return rule("This till has been closed. Open it again to give a refund.");
    }
    let sale = sqlx::query("select x.invoice_id, x.card, i.party_id, i.number, i.status from pos_sales x join invoices i on i.id = x.invoice_id where x.id = $1 for update of x").bind(b.sale_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if sale.get::<String, _>("status") == "void" {
        return rule("That sale has been voided, so there is nothing to refund.");
    }
    let invoice: Uuid = sale.get("invoice_id");
    let party: Uuid = sale.get("party_id");
    let left = refundable(&mut tx, b.sale_id, invoice).await?;
    let mut lines = vec![];
    for l in &b.lines {
        let Some(on_sale) = left.iter().find(|x| x.item == l.item_id) else { return rule("That item was not on this sale.") };
        // The same item can be on several lines, so the limit is on all of them together.
        if b.lines.iter().filter(|x| x.item_id == l.item_id).map(|x| x.qty).sum::<Decimal>() > on_sale.left {
            return rule(format!("Only {} of {} can still come back.", on_sale.left.normalize(), on_sale.label));
        }
        lines.push(json!({"item_id": l.item_id, "qty": l.qty, "unit_price": on_sale.price, "tax_code_id": on_sale.tax, "restock": on_sale.stock}));
    }
    let today = chrono::Local::now().date_naive();
    let returns = crud::res("customer_returns")?;
    let mut body = Map::new();
    body.insert("party_id".into(), json!(party));
    body.insert("warehouse_id".into(), json!(s.get::<Uuid, _>("warehouse_id")));
    body.insert("date".into(), json!(today));
    body.insert("currency".into(), json!(ctx.base_currency));
    body.insert("reason".into(), json!(format!("Till refund of {}", sale.get::<String, _>("number"))));
    body.insert("lines".into(), Value::Array(lines));
    let ret = crud::create_record(&mut tx, &ctx, returns, body).await?;
    Box::pin(actions::dispatch(&mut tx, &ctx, returns, ret, "release", &Value::Null)).await?;
    let credit = id_of(Box::pin(actions::dispatch(&mut tx, &ctx, returns, ret, "create_credit", &Value::Null)).await?)?;
    // The credit is at what they paid: the sale's discount, or none, rather than any offer running today.
    for l in &b.lines {
        let on_sale = left.iter().find(|x| x.item == l.item_id).expect("checked above");
        sqlx::query("update invoice_lines set discount_percent = $3, unit_price = $4 where invoice_id = $1 and item_id = $2").bind(credit).bind(l.item_id).bind(on_sale.discount.unwrap_or(Decimal::ZERO)).bind(on_sale.price).execute(&mut *tx).await?;
    }
    let invoices = crud::res("ar_invoices")?;
    crud::recalc(&mut tx, invoices, credit).await?;
    Box::pin(actions::dispatch(&mut tx, &ctx, invoices, credit, "release", &Value::Null)).await?;
    let total: Decimal = sqlx::query_scalar("select total from invoices where id = $1").bind(credit).fetch_one(&mut *tx).await?;
    let bank: Uuid = s.get(if b.method == "cash" { "cash_account_id" } else { "card_account_id" });
    crate::subledger::refund_credit(&mut tx, &ctx, credit, bank, Some(total), today, None).await?;
    let (cash, card) = if b.method == "cash" { (total, Decimal::ZERO) } else { (Decimal::ZERO, total) };
    let id: Uuid = sqlx::query_scalar("insert into pos_refunds (session_id, sale_id, invoice_id, total, cash, card) values ($1,$2,$3,$4,$5,$6) returning id").bind(b.session_id).bind(b.sale_id).bind(credit).bind(total).bind(cash).bind(card).fetch_one(&mut *tx).await?;
    for l in &b.lines {
        sqlx::query("insert into pos_refund_lines (refund_id, item_id, qty) values ($1,$2,$3)").bind(id).bind(l.item_id).bind(l.qty).execute(&mut *tx).await?;
    }
    let number: String = sqlx::query_scalar("select number from invoices where id = $1").bind(credit).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"invoice_id": credit, "number": number, "total": total})))
}

/// What goes on a till receipt, for a sale or a refund: enough for a simplified VAT invoice.
pub async fn receipt(ctx: Ctx, State(st): State<AppState>, Path(invoice): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("sales.read")?;
    let mut tx = ctx.begin(&st).await?;
    let sale = sqlx::query("select cash, card, change_given, created_at from pos_sales where invoice_id = $1").bind(invoice).fetch_optional(&mut *tx).await?;
    let back = sqlx::query("select cash, card, created_at from pos_refunds where invoice_id = $1").bind(invoice).fetch_optional(&mut *tx).await?;
    let (cash, card, change, at, is_refund) = match (&sale, &back) {
        (Some(s), _) => (s.get::<Decimal, _>("cash"), s.get::<Decimal, _>("card"), s.get::<Decimal, _>("change_given"), s.get::<chrono::DateTime<chrono::Utc>, _>("created_at"), false),
        (None, Some(r)) => (r.get::<Decimal, _>("cash"), r.get::<Decimal, _>("card"), Decimal::ZERO, r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"), true),
        _ => return Err(AppError::NotFound),
    };
    let brand = crate::documents::branding(&mut tx, ctx.tenant_id).await?;
    let h = sqlx::query("select number, subtotal, tax_total, total from invoices where id = $1").bind(invoice).fetch_one(&mut *tx).await?;
    let lines: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('description', coalesce(l.description, i.name), 'qty', l.qty, 'amount', l.amount, 'tax_amount', l.tax_amount, 'tax', coalesce(t.code, ''))
         from invoice_lines l join items i on i.id = l.item_id left join tax_codes t on t.id = l.tax_code_id where l.invoice_id = $1 order by l.line_no",
    )
    .bind(invoice)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({
        "company": brand.name, "address": brand.address, "tax_number": brand.tax_number, "footer": brand.footer,
        "refund": is_refund, "number": h.get::<String, _>("number"), "at": at,
        "lines": lines, "subtotal": h.get::<Decimal, _>("subtotal"), "tax_total": h.get::<Decimal, _>("tax_total"), "total": h.get::<Decimal, _>("total"),
        "cash": cash, "card": card, "change": change,
    })))
}
