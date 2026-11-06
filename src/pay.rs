//! Customers paying invoices by card, through the company's own Stripe account. Card details never touch this server.
use crate::AppState;
use crate::billing::verify_signature;
use crate::crud;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::{actions, gl};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::str::FromStr;
use uuid::Uuid;

fn api_base(st: &AppState) -> &str {
    st.cfg.stripe_api_base.as_deref().unwrap_or("https://api.stripe.com")
}

#[derive(Deserialize)]
pub struct Settings {
    pub stripe_secret_key: Option<String>,
    pub webhook_secret: Option<String>,
    pub bank_account_id: Uuid,
    pub enabled: Option<bool>,
}

pub async fn get_settings(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row: Option<Value> = sqlx::query_scalar("select jsonb_build_object('bank_account_id', bank_account_id, 'enabled', enabled) from online_payment_settings").fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let base = st.cfg.public_origin.clone().unwrap_or_default();
    Ok(Json(json!({"config": row, "webhook_url": format!("{base}/api/pay/webhook/{}", ctx.tenant_id)})))
}

pub async fn put_settings(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let key = b.stripe_secret_key.as_deref().filter(|s| !s.is_empty()).map(|s| st.vault.encrypt(s)).transpose()?;
    let hook = b.webhook_secret.as_deref().filter(|s| !s.is_empty()).map(|s| st.vault.encrypt(s)).transpose()?;
    let mut tx = ctx.begin(&st).await?;
    let exists: bool = sqlx::query_scalar("select exists(select 1 from online_payment_settings)").fetch_one(&mut *tx).await?;
    if !exists && (key.is_none() || hook.is_none()) {
        return rule("Enter your Stripe secret key and webhook secret.");
    }
    sqlx::query(
        "insert into online_payment_settings (stripe_secret_enc, webhook_secret_enc, bank_account_id, enabled) values (coalesce($1,''), coalesce($2,''), $3, $4)
         on conflict (tenant_id) do update set stripe_secret_enc = coalesce($1, online_payment_settings.stripe_secret_enc), webhook_secret_enc = coalesce($2, online_payment_settings.webhook_secret_enc), bank_account_id = $3, enabled = $4",
    )
    .bind(key)
    .bind(hook)
    .bind(b.bank_account_id)
    .bind(b.enabled.unwrap_or(true))
    .execute(&mut *tx)
    .await?;
    gl::audit(&mut tx, &ctx, "online_payment_settings", None, "update", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Whole smallest units, as Stripe wants: pennies, or plain yen.
fn minor_units(amount: Decimal, dp: i32) -> i64 {
    use rust_decimal::prelude::ToPrimitive;
    (amount * Decimal::from(10i64.pow(dp as u32))).round().to_i64().unwrap_or(0)
}

/// A hosted payment page for what is still owed on an invoice.
pub async fn create_link(ctx: &Ctx, st: &AppState, invoice: Uuid) -> Result<String> {
    if crate::tenants::is_test(st, ctx.tenant_id).await {
        return rule(crate::tenants::NOT_SENT);
    }
    let Some(origin) = st.cfg.public_origin.clone() else { return rule("Card payments need PUBLIC_ORIGIN to be set on the server.") };
    let mut tx = ctx.begin(st).await?;
    let cfg = sqlx::query("select s.stripe_secret_enc, b.currency as bank_currency from online_payment_settings s join bank_accounts b on b.id = s.bank_account_id where s.enabled").fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule("Card payments are not set up for this company.".into()))?;
    let h = sqlx::query("select number, status, doc_type, currency, open_balance, ks_dp(currency) as dp from invoices where id = $1 and side = 'ar'").bind(invoice).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    if h.get::<String, _>("status") != "released" || h.get::<String, _>("doc_type") != "invoice" {
        return rule("Only a released invoice can be paid online.");
    }
    let open: Decimal = h.get("open_balance");
    if open <= Decimal::ZERO {
        return rule("Nothing is left to pay on this invoice.");
    }
    let currency: String = h.get("currency");
    if currency != cfg.get::<String, _>("bank_currency") {
        return rule(format!("This invoice is in {currency}, but card payments here go to a {} account.", cfg.get::<String, _>("bank_currency")));
    }
    let key = st.vault.decrypt(cfg.get("stripe_secret_enc"))?;
    let number: String = h.get("number");
    let form: Vec<(&str, String)> = vec![
        ("mode", "payment".into()),
        ("line_items[0][quantity]", "1".into()),
        ("line_items[0][price_data][currency]", currency.to_lowercase()),
        ("line_items[0][price_data][unit_amount]", minor_units(open, h.get("dp")).to_string()),
        ("line_items[0][price_data][product_data][name]", format!("Invoice {number}")),
        ("metadata[invoice_id]", invoice.to_string()),
        ("metadata[tenant_id]", ctx.tenant_id.to_string()),
        ("success_url", format!("{origin}/#/")),
        ("cancel_url", format!("{origin}/#/")),
    ];
    let res = reqwest::Client::new().post(format!("{}/v1/checkout/sessions", api_base(st))).basic_auth(&key, Some("")).form(&form).send().await.map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    if !res.status().is_success() {
        return rule("The payment provider did not accept that. Check the Stripe key under Settings.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    v["url"].as_str().map(str::to_string).ok_or_else(|| AppError::Rule("The payment provider gave no link.".into()))
}

/// Stripe says a card payment finished. Only a correctly signed message can record one, and only once.
pub async fn webhook(State(st): State<AppState>, Path(company): Path<Uuid>, headers: HeaderMap, body: Bytes) -> Result<Response> {
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let cfg = sqlx::query("select webhook_secret_enc, bank_account_id from online_payment_settings where enabled").fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    tx.commit().await?;
    let secret = st.vault.decrypt(cfg.get("webhook_secret_enc"))?;
    let sig = headers.get("stripe-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !verify_signature(&secret, sig, &body, chrono::Utc::now().timestamp()) {
        return Ok((StatusCode::BAD_REQUEST, "bad signature").into_response());
    }
    let event: Value = serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("not json".into()))?;
    let obj = &event["data"]["object"];
    if event["type"] != "checkout.session.completed" || obj["payment_status"] != "paid" {
        return Ok((StatusCode::OK, "ignored").into_response());
    }
    let (Some(session), Some(invoice)) = (obj["id"].as_str(), obj["metadata"]["invoice_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())) else {
        return Ok((StatusCode::OK, "ignored").into_response());
    };
    let ctx = ctx::system(&st, company, "Online payment").await?;
    let mut tx = ctx.begin(&st).await?;
    let first = sqlx::query("insert into online_payments (session_id, invoice_id, amount) values ($1,$2,0) on conflict (tenant_id, session_id) do nothing").bind(session).bind(invoice).execute(&mut *tx).await?;
    if first.rows_affected() == 0 {
        return Ok((StatusCode::OK, "already recorded").into_response());
    }
    let h = sqlx::query("select party_id, currency, open_balance, ks_dp(currency) as dp from invoices where id = $1 and side = 'ar' for update").bind(invoice).fetch_one(&mut *tx).await?;
    let dp: i32 = h.get("dp");
    let paid = Decimal::from_str(&obj["amount_total"].to_string()).map_err(|_| AppError::BadRequest("no amount".into()))? / Decimal::from(10i64.pow(dp as u32));
    let currency: String = h.get("currency");
    if obj["currency"].as_str().map(str::to_uppercase).as_deref() != Some(currency.as_str()) {
        return rule("The payment came in a different currency from the invoice.");
    }
    // If it was paid twice, or partly paid meanwhile, the extra stays on the customer's account as unapplied cash.
    let apply = paid.min(h.get("open_balance"));
    let lines = if apply > Decimal::ZERO { json!([{"invoice_id": invoice, "amount": apply.to_string()}]) } else { json!([]) };
    let Value::Object(b) = json!({"party_id": h.get::<Uuid, _>("party_id"), "bank_account_id": cfg.get::<Uuid, _>("bank_account_id"), "amount": paid.to_string(), "reference": session, "lines": lines}) else { unreachable!("built above") };
    let res = crud::res("ar_payments")?;
    let pid = crud::create_record(&mut tx, &ctx, res, b).await?;
    actions::dispatch(&mut tx, &ctx, res, pid, "release", &Value::Null).await?;
    sqlx::query("update online_payments set amount = $2, payment_id = $3 where session_id = $1").bind(session).bind(paid).bind(pid).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((StatusCode::OK, "recorded").into_response())
}

#[cfg(test)]
mod tests {
    use super::minor_units;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn amounts_in_smallest_units() {
        let d = |s| Decimal::from_str(s).unwrap();
        assert_eq!(minor_units(d("12.34"), 2), 1234);
        assert_eq!(minor_units(d("500"), 0), 500);
        assert_eq!(minor_units(d("1.234"), 3), 1234);
    }
}
