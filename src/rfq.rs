//! Requests for quotation: asking several vendors the same question, comparing their answers, and turning one into an order.
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// Starts a quote for one vendor with the request's lines, ready for their prices.
pub async fn invite(c: &mut PgConnection, ctx: &Ctx, rfq: Uuid, vendor: Uuid) -> Result<Uuid> {
    let status: String = sqlx::query_scalar("select status from rfqs where id = $1 for update").bind(rfq).fetch_one(&mut *c).await?;
    if status != "open" {
        return rule("This request is closed.");
    }
    let already: bool = sqlx::query_scalar("select exists(select 1 from vendor_quotes where rfq_id = $1 and party_id = $2)").bind(rfq).bind(vendor).fetch_one(&mut *c).await?;
    if already {
        return rule("That vendor has already been asked.");
    }
    let lines = sqlx::query("select item_id, description, qty from rfq_lines where rfq_id = $1 order by line_no").bind(rfq).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("Add at least one line first.");
    }
    let currency: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1 and is_vendor").bind(vendor).fetch_optional(&mut *c).await?.ok_or_else(|| crate::error::AppError::Rule("Choose a vendor.".into()))?;
    let number = crate::gl::next_number(c, "vendor_quote", "VQ-").await?;
    let id: Uuid = sqlx::query_scalar("insert into vendor_quotes (number, rfq_id, party_id, currency) values ($1,$2,$3,$4) returning id")
        .bind(number)
        .bind(rfq)
        .bind(vendor)
        .bind(currency.unwrap_or_else(|| ctx.base_currency.clone()))
        .fetch_one(&mut *c)
        .await?;
    for (i, l) in lines.iter().enumerate() {
        sqlx::query("insert into vendor_quote_lines (quote_id, line_no, item_id, description, qty) values ($1,$2,$3,$4,$5)")
            .bind(id)
            .bind(i as i32 + 1)
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Option<String>, _>("description"))
            .bind(l.get::<rust_decimal::Decimal, _>("qty"))
            .execute(&mut *c)
            .await?;
    }
    Ok(id)
}

pub async fn mark_received(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let missing: i64 = sqlx::query_scalar("select count(*) from vendor_quote_lines where quote_id = $1 and unit_price is null").bind(id).fetch_one(&mut *c).await?;
    if missing > 0 {
        return rule(format!("{missing} lines have no price yet."));
    }
    sqlx::query("update vendor_quotes set status = 'received', version = version + 1 where id = $1 and status = 'invited'").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Takes this vendor's prices: a purchase order for them, and the request is done with. The others are told no by their status.
pub async fn accept(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let q = sqlx::query("select rfq_id, party_id, currency, status, number, valid_until from vendor_quotes where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if q.get::<String, _>("status") != "received" {
        return rule("Only a quote that has come back can be accepted.");
    }
    if q.get::<Option<chrono::NaiveDate>, _>("valid_until").is_some_and(|d| d < chrono::Local::now().date_naive()) {
        return rule("This quote has run out. Ask the vendor to confirm the prices and change the date.");
    }
    let rfq: Uuid = q.get("rfq_id");
    let status: String = sqlx::query_scalar("select status from rfqs where id = $1 for update").bind(rfq).fetch_one(&mut *c).await?;
    if status != "open" {
        return rule("This request is closed.");
    }
    let lines = sqlx::query("select item_id, description, qty, unit_price from vendor_quote_lines where quote_id = $1 order by line_no").bind(id).fetch_all(&mut *c).await?;
    let mut body = Map::new();
    body.insert("party_id".into(), json!(q.get::<Uuid, _>("party_id")));
    body.insert("currency".into(), json!(q.get::<String, _>("currency")));
    body.insert("date".into(), json!(chrono::Local::now().date_naive()));
    body.insert("reference".into(), json!(q.get::<String, _>("number")));
    let as_lines: Vec<Value> = lines.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "description": l.get::<Option<String>, _>("description"), "qty": l.get::<rust_decimal::Decimal, _>("qty"), "unit_price": l.get::<Option<rust_decimal::Decimal>, _>("unit_price")})).collect();
    body.insert("lines".into(), Value::Array(as_lines));
    let po = crud::create_record(c, ctx, crud::res("purchase_orders")?, body).await?;
    sqlx::query("update vendor_quotes set status = 'accepted', purchase_order_id = $2, version = version + 1 where id = $1").bind(id).bind(po).execute(&mut *c).await?;
    sqlx::query("update vendor_quotes set status = 'declined', version = version + 1 where rfq_id = $1 and id <> $2").bind(rfq).bind(id).execute(&mut *c).await?;
    sqlx::query("update rfqs set status = 'closed', version = version + 1 where id = $1").bind(rfq).execute(&mut *c).await?;
    Ok(po)
}

/// A company's own wording for an email if it has any, or the built-in one, with the document's details filled in.
pub async fn email_wording(c: &mut PgConnection, kind: &str, subject: String, body: String, details: &Value) -> Result<(String, String)> {
    let own = sqlx::query("select subject, body from email_templates where kind = $1").bind(kind).fetch_optional(&mut *c).await?;
    Ok(match own {
        Some(t) => (crate::automation::fill(t.get("subject"), details), crate::automation::fill(t.get("body"), details)),
        None => (subject, body),
    })
}

/// Emails a vendor what is being asked for. Sent after the transaction, so a slow mail server holds no locks.
pub async fn email_quote(ctx: &Ctx, st: &crate::AppState, id: Uuid) -> Result<axum::Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let q = sqlx::query("select q.number, q.status, b.name, b.email, r.needed_by, r.number as rfq from vendor_quotes q join business_accounts b on b.id = q.party_id join rfqs r on r.id = q.rfq_id where q.id = $1").bind(id).fetch_one(&mut *tx).await?;
    if q.get::<String, _>("status") != "invited" {
        return rule("This vendor has already answered.");
    }
    let Some(to) = q.get::<Option<String>, _>("email") else { return rule("This vendor has no email address.") };
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let lines = sqlx::query("select i.sku, coalesce(l.description, i.name) as what, l.qty from vendor_quote_lines l join items i on i.id = l.item_id where l.quote_id = $1 order by l.line_no").bind(id).fetch_all(&mut *tx).await?;
    let list: String = lines.iter().map(|l| format!("{}  {}  x {}\n", l.get::<String, _>("sku"), l.get::<String, _>("what"), l.get::<rust_decimal::Decimal, _>("qty").normalize())).collect();
    let number: String = q.get("number");
    let needed = q.get::<Option<chrono::NaiveDate>, _>("needed_by").map(|d| d.to_string()).unwrap_or_default();
    let details = json!({"number": number, "vendor": q.get::<String, _>("name"), "company": company, "needed_by": needed, "lines": list});
    let (subject, body) = email_wording(&mut tx, "vendor_quote", format!("Request for quotation {number} from {company}"), format!("{company} would like your best price and lead time for:\n\n{list}\nNeeded by: {needed}\nPlease quote {number} in your reply.\n"), &details).await?;
    crate::gl::audit(&mut tx, ctx, "vendor_quotes", Some(id), "email", None, Some(&json!({"to": to}))).await?;
    let row = crud::read_row(&mut tx, crud::res("vendor_quotes")?, id).await?;
    tx.commit().await?;
    crate::mailbox::send(st, ctx.tenant_id, &to, &subject, body, None).await.map_err(|e| {
        tracing::error!("quote request email failed: {e:#}");
        crate::error::AppError::Rule("The mail server did not accept this message.".into())
    })?;
    Ok(axum::Json(json!({"record": row, "redirect": null})))
}
