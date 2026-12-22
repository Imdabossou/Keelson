//! Filing VAT returns with HMRC through its Making Tax Digital API. Sandbox unless an operator points it at production,
//! which also takes HMRC's own approval of the software.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::crud;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

const PROVIDER: &str = "hmrc";

pub(crate) fn base(st: &AppState) -> &str {
    st.cfg.hmrc_api_base.as_deref().unwrap_or("https://test-api.service.hmrc.gov.uk")
}

fn client(st: &AppState) -> Result<(&str, &str)> {
    match (st.cfg.hmrc_client_id.as_deref(), st.cfg.hmrc_client_secret.as_deref()) {
        (Some(a), Some(b)) => Ok((a, b)),
        _ => rule("Filing with HMRC is not set up on this server."),
    }
}

fn callback_url(st: &AppState) -> Result<String> {
    st.cfg.public_origin.as_ref().map(|o| format!("{o}/api/hmrc/callback")).ok_or_else(|| AppError::Rule("Filing needs PUBLIC_ORIGIN to be set on the server.".into()))
}

pub async fn status(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("gl.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select vrn, nino, itsa_business_id from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let vrn: Option<String> = row.get("vrn");
    let connected: bool = sqlx::query_scalar("select exists(select 1 from tax_connections where provider = $1)").bind(PROVIDER).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"enabled": st.cfg.hmrc_client_id.is_some(), "vrn": vrn, "nino": row.get::<Option<String>, _>("nino"), "itsa_business_id": row.get::<Option<String>, _>("itsa_business_id"), "connected": connected})))
}

#[derive(Deserialize)]
pub struct Settings {
    pub vrn: String,
}

pub async fn settings(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    ctx.need("gl.post")?;
    let vrn: String = b.vrn.chars().filter(|c| c.is_ascii_digit()).collect();
    if vrn.len() != 9 {
        return rule("A VAT registration number has nine digits.");
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set vrn = $2 where id = $1").bind(ctx.tenant_id).bind(&vrn).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "set VAT number", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"vrn": vrn})))
}

pub async fn connect(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("gl.post")?;
    let (id, _) = client(&st)?;
    let cb = callback_url(&st)?;
    let state = new_token();
    sqlx::query("insert into tax_oauth_states (state_hash, company, user_id, expires_at) values ($1,$2,$3, now() + interval '10 minutes')").bind(sha256_hex(&state)).bind(ctx.tenant_id).bind(ctx.user_id).execute(&st.pool).await?;
    let mut url = reqwest::Url::parse(&format!("{}/oauth/authorize", base(&st))).map_err(|e| anyhow::anyhow!("{e}"))?;
    url.query_pairs_mut().append_pair("response_type", "code").append_pair("client_id", id).append_pair("scope", "read:vat write:vat read:self-assessment write:self-assessment").append_pair("redirect_uri", &cb).append_pair("state", &state);
    Ok(Json(json!({"url": url.to_string()})))
}

async fn store_tokens(c: &mut PgConnection, st: &AppState, v: &Value) -> Result<String> {
    let access = v["access_token"].as_str().ok_or_else(|| AppError::Rule("HMRC did not return a token.".into()))?;
    let secs = v["expires_in"].as_i64().unwrap_or(3600);
    let refresh = v["refresh_token"].as_str();
    let (a, r) = (st.vault.encrypt(access)?, match refresh {
        Some(x) => Some(st.vault.encrypt(x)?),
        None => None,
    });
    sqlx::query(
        "insert into tax_connections (provider, access_enc, refresh_enc, expires_at) values ($1,$2,$3, now() + make_interval(secs => $4))
         on conflict (tenant_id, provider) do update set access_enc = $2, refresh_enc = coalesce($3, tax_connections.refresh_enc), expires_at = now() + make_interval(secs => $4)",
    )
    .bind(PROVIDER)
    .bind(a)
    .bind(r)
    .bind((secs - 30).max(0) as f64)
    .execute(&mut *c)
    .await?;
    Ok(access.to_string())
}

/// The browser returns here from HMRC. The state must belong to the person signed in now.
pub async fn callback(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    let su = ctx::session_user(&st, &headers).await?;
    let (Some(state), Some(code)) = (q.get("state"), q.get("code")) else { return rule("HMRC did not complete the connection.") };
    let row = sqlx::query("delete from tax_oauth_states where state_hash = $1 and user_id = $2 and expires_at > now() returning company").bind(sha256_hex(state)).bind(su.user_id).fetch_optional(&st.pool).await?.ok_or_else(|| AppError::Rule("That connection attempt has expired. Start again.".into()))?;
    let company: Uuid = row.get("company");
    let other = ctx::load(&st, su.user_id, su.name.clone(), company).await?;
    other.need("gl.post")?;
    let (id, secret) = client(&st)?;
    let cb = callback_url(&st)?;
    let res = crate::net::http().post(format!("{}/oauth/token", base(&st))).form(&[("grant_type", "authorization_code"), ("code", code.as_str()), ("client_id", id), ("client_secret", secret), ("redirect_uri", cb.as_str())]).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    if !res.status().is_success() {
        return rule("HMRC refused the connection. Try again.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let mut tx = other.begin(&st).await?;
    store_tokens(&mut tx, &st, &v).await?;
    gl::audit(&mut tx, &other, "tenants", Some(company), "connect HMRC", None, None).await?;
    tx.commit().await?;
    Ok((StatusCode::SEE_OTHER, [(header::LOCATION, "/#/settings")]).into_response())
}

/// Returns a current access token, refreshing it first if needed.
pub(crate) async fn access_token(ctx: &Ctx, st: &AppState) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let row = sqlx::query("select access_enc, refresh_enc, expires_at > now() as live from tax_connections where provider = $1 for update").bind(PROVIDER).fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule("Connect to HMRC under Settings first.".into()))?;
    if row.get::<Option<bool>, _>("live").unwrap_or(false) {
        tx.commit().await?;
        return st.vault.decrypt(row.get("access_enc"));
    }
    let enc: Option<String> = row.get("refresh_enc");
    let Some(enc) = enc else { return rule("The connection to HMRC has expired. Connect again under Settings.") };
    let refresh = st.vault.decrypt(&enc)?;
    let (id, secret) = client(st)?;
    let res = crate::net::http().post(format!("{}/oauth/token", base(st))).form(&[("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", id), ("client_secret", secret)]).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    if !res.status().is_success() {
        return rule("The connection to HMRC has expired. Connect again under Settings.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let token = store_tokens(&mut tx, st, &v).await?;
    tx.commit().await?;
    Ok(token)
}

/// The fraud prevention details HMRC asks for that the server itself can honestly state.
fn with_headers(req: reqwest::RequestBuilder, token: &str, ctx: &Ctx) -> reqwest::RequestBuilder {
    with_headers_for(req, token, ctx, "application/vnd.hmrc.1.0+json")
}

/// The same, for an API whose version HMRC asks for in the Accept header.
pub(crate) fn with_headers_for(req: reqwest::RequestBuilder, token: &str, ctx: &Ctx, accept: &str) -> reqwest::RequestBuilder {
    req.bearer_auth(token)
        .header("Accept", accept)
        .header("Gov-Client-Connection-Method", "WEB_APP_VIA_SERVER")
        .header("Gov-Client-User-IDs", format!("keelson={}", ctx.user_id))
        .header("Gov-Vendor-Product-Name", "Keelson")
        .header("Gov-Vendor-Version", format!("keelson={}", env!("CARGO_PKG_VERSION")))
}

/// What the browser told us about itself when the person pressed File, passed on as HMRC asks. Nothing here is made up: what we do not know is left out.
pub(crate) fn with_client(mut req: reqwest::RequestBuilder, client: &Value, ip: &str) -> reqwest::RequestBuilder {
    let clean = |k: &str| client.get(k).and_then(Value::as_str).map(|s| s.chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).take(500).collect::<String>()).filter(|s| !s.is_empty());
    for (key, header) in [
        ("device_id", "Gov-Client-Device-ID"),
        ("user_agent", "Gov-Client-Browser-JS-User-Agent"),
        ("do_not_track", "Gov-Client-Browser-Do-Not-Track"),
        ("screens", "Gov-Client-Screens"),
        ("window_size", "Gov-Client-Window-Size"),
        ("timezone", "Gov-Client-Timezone"),
    ] {
        if let Some(v) = clean(key) {
            req = req.header(header, v);
        }
    }
    if clean("timezone").is_none() {
        req = req.header("Gov-Client-Timezone", "UTC+00:00");
    }
    if ip != "direct" {
        req = req.header("Gov-Client-Public-IP", ip.to_string()).header("Gov-Client-Public-IP-Timestamp", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    }
    req
}

async fn vrn_of(ctx: &Ctx, st: &AppState) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let vrn: Option<String> = sqlx::query_scalar("select vrn from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    vrn.ok_or_else(|| AppError::Rule("Enter the company's VAT number under Settings first.".into()))
}

pub async fn obligations(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("gl.read")?;
    let vrn = vrn_of(&ctx, &st).await?;
    let token = access_token(&ctx, &st).await?;
    let today = chrono::Local::now().date_naive();
    let from = q.get("from").cloned().unwrap_or_else(|| (today - chrono::Duration::days(365)).to_string());
    let to = q.get("to").cloned().unwrap_or_else(|| today.to_string());
    let res = with_client(with_headers(crate::net::http().get(format!("{}/organisations/vat/{vrn}/obligations", base(&st))).query(&[("from", from), ("to", to)]), &token, &ctx), &Value::Null, "direct").send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    if !res.status().is_success() {
        return rule("HMRC did not return the filing periods. Check the VAT number and connection.");
    }
    Ok(Json(res.json().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?))
}

fn num2(d: Decimal) -> Value {
    Value::Number(serde_json::Number::from_str(&d.round_dp(2).to_string()).unwrap_or_else(|_| 0.into()))
}

fn num0(d: Decimal) -> Value {
    Value::Number(serde_json::Number::from_str(&d.round().trunc().to_string()).unwrap_or_else(|_| 0.into()))
}

/// Sends a final return. The answer comes back before anything changes here, so a refusal leaves it ready to retry.
/// Holding the row's lock through the call stops the same return being filed twice.
pub async fn file_return(ctx: &Ctx, st: &AppState, id: Uuid, client: &Value, ip: &str) -> Result<Json<Value>> {
    if crate::tenants::is_test(st, ctx.tenant_id).await {
        return rule(crate::tenants::NOT_SENT);
    }
    let r = crud::res("tax_returns")?;
    let vrn = vrn_of(ctx, st).await?;
    let token = access_token(ctx, st).await?;
    let mut tx = ctx.begin(st).await?;
    let row = sqlx::query("select status, period_key, box1, box2, box3, box4, box5, box6, box7, box8, box9 from tax_returns where id = $1 for update").bind(id).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("status") != "final" {
        return rule("Finalise the return before filing it.");
    }
    let key: Option<String> = row.get("period_key");
    let Some(key) = key.filter(|k| !k.trim().is_empty()) else { return rule("Enter the filing period key from HMRC on this return first.") };
    let body = json!({
        "periodKey": key,
        "vatDueSales": num2(row.get("box1")),
        "vatDueAcquisitions": num2(row.get("box2")),
        "totalVatDue": num2(row.get("box3")),
        "vatReclaimedCurrPeriod": num2(row.get("box4")),
        "netVatDue": num2(row.get("box5")),
        "totalValueSalesExVAT": num0(row.get("box6")),
        "totalValuePurchasesExVAT": num0(row.get("box7")),
        "totalValueGoodsSuppliedExVAT": num0(row.get("box8")),
        "totalAcquisitionsExVAT": num0(row.get("box9")),
        "finalised": true,
    });
    let res = with_client(with_headers(crate::net::http().post(format!("{}/organisations/vat/{vrn}/returns", base(st))).json(&body), &token, ctx), client, ip).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let code = res.status();
    let answer: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        tracing::warn!("hmrc refused a return: {code} {answer}");
        let why = answer["message"].as_str().unwrap_or("no reason given");
        return rule(format!("HMRC did not accept this return: {why}"));
    }
    let reference = answer["formBundleNumber"].as_str().map(str::to_string).unwrap_or_else(|| "accepted".to_string());
    sqlx::query("update tax_returns set status = 'filed', filed_at = now(), filing_reference = $2, version = version + 1 where id = $1").bind(id).bind(&reference).execute(&mut *tx).await?;
    let mut after = crud::read_row(&mut tx, r, id).await?;
    gl::audit(&mut tx, ctx, r.name, Some(id), "file", None, Some(&json!({"reference": reference}))).await?;
    tx.commit().await?;
    crud::redact(ctx, r, &mut after);
    Ok(Json(json!({"record": after, "redirect": null})))
}
