//! Subscription billing through Stripe. Card details never touch this server: Stripe hosts checkout and the billing portal.
use crate::AppState;
use crate::auth::constant_time_eq;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::Row;
use uuid::Uuid;

const TOLERANCE_SECS: i64 = 300;

fn secret_key(st: &AppState) -> Result<&str> {
    st.cfg.stripe_secret_key.as_deref().ok_or_else(|| AppError::Rule("Online billing is not set up on this server. Contact your provider to change plan.".into()))
}

fn api_base(st: &AppState) -> &str {
    st.cfg.stripe_api_base.as_deref().unwrap_or("https://api.stripe.com")
}

fn price_for<'a>(st: &'a AppState, plan: &str) -> Option<&'a str> {
    match plan {
        "team" => st.cfg.stripe_price_team.as_deref(),
        "business" => st.cfg.stripe_price_business.as_deref(),
        _ => None,
    }
}

fn plan_for(st: &AppState, price: &str) -> Option<&'static str> {
    if st.cfg.stripe_price_team.as_deref() == Some(price) {
        Some("team")
    } else if st.cfg.stripe_price_business.as_deref() == Some(price) {
        Some("business")
    } else {
        None
    }
}

/// What a person may do when a trial or subscription has lapsed must include paying for it, so these skip the read-only check.
fn need_billing(ctx: &Ctx) -> Result<()> {
    if ctx.can("admin.write") { Ok(()) } else { Err(AppError::Forbidden("Only an administrator can manage billing.".into())) }
}

pub async fn status(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select plan_code, subscription_status, stripe_customer_id, trial_ends_at from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let plans: Vec<Value> = sqlx::query_scalar("select to_jsonb(p) from plans p order by sort").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({
        "enabled": st.cfg.stripe_secret_key.is_some(),
        "plan": row.get::<String,_>("plan_code"),
        "subscription_status": row.get::<Option<String>,_>("subscription_status"),
        "has_customer": row.get::<Option<String>,_>("stripe_customer_id").is_some(),
        "trial_ends_at": row.get::<Option<chrono::DateTime<chrono::Utc>>,_>("trial_ends_at"),
        "plans": plans,
    })))
}

#[derive(Deserialize)]
pub struct Checkout {
    pub plan: String,
}

pub async fn checkout(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Checkout>) -> Result<Json<Value>> {
    need_billing(&ctx)?;
    let key = secret_key(&st)?;
    let Some(price) = price_for(&st, &b.plan) else { return rule("That plan cannot be bought online.") };
    let Some(origin) = st.cfg.public_origin.clone() else { return rule("Billing needs PUBLIC_ORIGIN to be set on the server.") };
    let mut tx = ctx.begin(&st).await?;
    let (customer, status): (Option<String>, Option<String>) = sqlx::query_as("select stripe_customer_id, subscription_status from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    // Checkout always starts another subscription, so a company that has one would pay for both.
    if matches!(status.as_deref(), Some("active" | "trialing" | "past_due" | "unpaid" | "paused")) {
        return rule("You already have a subscription. Change plan or pay under Manage payment and invoices.");
    }
    let tenant = ctx.tenant_id.to_string();
    let mut form: Vec<(&str, String)> = vec![
        ("mode", "subscription".into()),
        ("line_items[0][price]", price.into()),
        ("line_items[0][quantity]", "1".into()),
        ("client_reference_id", tenant.clone()),
        ("metadata[tenant_id]", tenant.clone()),
        ("metadata[plan]", b.plan.clone()),
        ("subscription_data[metadata][tenant_id]", tenant),
        ("success_url", format!("{origin}/#/settings")),
        ("cancel_url", format!("{origin}/#/settings")),
    ];
    if let Some(c) = customer {
        form.push(("customer", c));
    }
    let res = crate::net::http().post(format!("{}/v1/checkout/sessions", api_base(&st))).basic_auth(key, Some("")).form(&form).send().await.map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    if !res.status().is_success() {
        tracing::error!("stripe checkout failed: {}", res.status());
        return rule("The payment provider did not accept that. Try again shortly.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    Ok(Json(json!({"url": v["url"]})))
}

pub async fn portal(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    need_billing(&ctx)?;
    let key = secret_key(&st)?;
    let Some(origin) = st.cfg.public_origin.clone() else { return rule("Billing needs PUBLIC_ORIGIN to be set on the server.") };
    let mut tx = ctx.begin(&st).await?;
    let customer: Option<String> = sqlx::query_scalar("select stripe_customer_id from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let Some(customer) = customer else { return rule("There is no subscription to manage yet. Choose a plan first.") };
    let res = crate::net::http()
        .post(format!("{}/v1/billing_portal/sessions", api_base(&st)))
        .basic_auth(key, Some(""))
        .form(&[("customer", customer), ("return_url", format!("{origin}/#/settings"))])
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    if !res.status().is_success() {
        return rule("The payment provider did not accept that. Try again shortly.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("stripe: {e}"))?;
    Ok(Json(json!({"url": v["url"]})))
}

/// Checks a Stripe-Signature header: HMAC-SHA256 of "timestamp.body", recent enough not to be a replay.
pub fn verify_signature(secret: &str, header: &str, body: &[u8], now: i64) -> bool {
    let mut ts = None;
    let mut sigs = vec![];
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => ts = v.parse::<i64>().ok(),
            Some(("v1", v)) => sigs.push(v.to_string()),
            _ => {}
        }
    }
    let Some(ts) = ts else { return false };
    if (now - ts).abs() > TOLERANCE_SECS {
        return false;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length works");
    mac.update(ts.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = hex::encode(mac.finalize().into_bytes());
    sigs.iter().any(|s| constant_time_eq(s.as_bytes(), expected.as_bytes()))
}

/// Stripe tells us what happened. Only a correctly signed message can change a company's plan.
pub async fn webhook(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Result<Response> {
    let Some(secret) = st.cfg.stripe_webhook_secret.as_deref() else { return Err(AppError::NotFound) };
    let sig = headers.get("stripe-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !verify_signature(secret, sig, &body, chrono::Utc::now().timestamp()) {
        return Ok((StatusCode::BAD_REQUEST, "bad signature").into_response());
    }
    let event: Value = serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("not json".into()))?;
    let id = event["id"].as_str().ok_or_else(|| AppError::BadRequest("no event id".into()))?;
    let obj = &event["data"]["object"];
    let kind = event["type"].as_str().unwrap_or("");
    let tenant = obj["client_reference_id"].as_str().or(obj["metadata"]["tenant_id"].as_str()).and_then(|s| Uuid::parse_str(s).ok());
    let Some(tenant) = tenant else {
        // Not one of ours to act on. Stripe should still consider it delivered.
        return Ok((StatusCode::OK, "ignored").into_response());
    };
    let mut tx = st.pool.begin().await?;
    let fresh = sqlx::query("insert into billing_events (event_id) values ($1) on conflict do nothing").bind(id).execute(&mut *tx).await?;
    if fresh.rows_affected() == 0 {
        return Ok((StatusCode::OK, "already processed").into_response());
    }
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.to_string()).execute(&mut *tx).await?;
    match kind {
        "checkout.session.completed" => {
            let plan = obj["metadata"]["plan"].as_str().filter(|p| price_for(&st, p).is_some());
            sqlx::query(
                "update tenants set stripe_customer_id = coalesce($2, stripe_customer_id), stripe_subscription_id = coalesce($3, stripe_subscription_id),
                   subscription_status = 'active', plan_code = coalesce($4, plan_code) where id = $1",
            )
            .bind(tenant)
            .bind(obj["customer"].as_str())
            .bind(obj["subscription"].as_str())
            .bind(plan)
            .execute(&mut *tx)
            .await?;
        }
        "customer.subscription.updated" | "customer.subscription.created" => {
            let price = obj["items"]["data"][0]["price"]["id"].as_str().unwrap_or("");
            sqlx::query("update tenants set subscription_status = $2, stripe_subscription_id = $3, plan_code = coalesce($4, plan_code) where id = $1")
                .bind(tenant)
                .bind(obj["status"].as_str())
                .bind(obj["id"].as_str())
                .bind(plan_for(&st, price))
                .execute(&mut *tx)
                .await?;
        }
        "customer.subscription.deleted" => {
            // Only the subscription in use: an old one ending says nothing about the one that replaced it.
            sqlx::query("update tenants set subscription_status = 'canceled' where id = $1 and (stripe_subscription_id is null or stripe_subscription_id = $2)").bind(tenant).bind(obj["id"].as_str()).execute(&mut *tx).await?;
        }
        _ => {}
    }
    tx.commit().await?;
    Ok((StatusCode::OK, "ok").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &str, ts: i64, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(ts.to_string().as_bytes());
        mac.update(b".");
        mac.update(body);
        format!("t={ts},v1={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn signatures_must_match_and_be_fresh() {
        let body = b"{\"id\":\"evt\"}";
        let h = sign("whsec", 1000, body);
        assert!(verify_signature("whsec", &h, body, 1000));
        assert!(verify_signature("whsec", &h, body, 1250));
        assert!(!verify_signature("whsec", &h, body, 1400), "too old: a replay");
        assert!(!verify_signature("other", &h, body, 1000));
        assert!(!verify_signature("whsec", &h, b"tampered", 1000));
        assert!(!verify_signature("whsec", "", body, 1000));
        assert!(!verify_signature("whsec", "t=1000", body, 1000));
    }
}
