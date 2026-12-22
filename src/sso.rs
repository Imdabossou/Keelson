//! Single sign-on with OpenID Connect, set up per company.
//!
//! A company's identity provider is trusted about that company only. So a session from it is locked to that company,
//! and cannot change anything about the person's account or reach their other companies. It can only link to a person
//! who is already a member, or create someone new: it can never claim an existing account by asserting its email.
use crate::AppState;
use crate::auth::{self, new_token, sha256_hex};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use crate::net;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

const STATE_COOKIE: &str = "ks_sso";

fn origin(st: &AppState) -> Result<String> {
    st.cfg.public_origin.clone().ok_or_else(|| AppError::Rule("Single sign-on needs PUBLIC_ORIGIN to be set on the server.".into()))
}

#[derive(Deserialize)]
pub struct SsoSettings {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub default_role_id: Option<Uuid>,
    pub auto_provision: Option<bool>,
    pub enabled: Option<bool>,
}

pub async fn get_settings(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row: Option<Value> = sqlx::query_scalar("select to_jsonb(s) - 'client_secret_enc' - 'tenant_id' from sso_configs s").fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let base = st.cfg.public_origin.clone().unwrap_or_default();
    Ok(Json(json!({"config": row, "login_url": format!("{base}/api/auth/sso/{}/start", ctx.tenant_id), "callback_url": format!("{base}/api/auth/sso/callback")})))
}

pub async fn put_settings(ctx: Ctx, State(st): State<AppState>, Json(b): Json<SsoSettings>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let issuer = b.issuer.trim().trim_end_matches('/').to_string();
    // Checked now, so a mistake shows when saving and not when someone next tries to sign in.
    discover(&st, &issuer).await?;
    let secret = b.client_secret.as_deref().filter(|s| !s.is_empty());
    let enc = match secret {
        Some(s) => Some(st.vault.encrypt(s)?),
        None => None,
    };
    let mut tx = ctx.begin(&st).await?;
    let existed: bool = sqlx::query_scalar("select exists(select 1 from sso_configs)").fetch_one(&mut *tx).await?;
    if !existed && enc.is_none() {
        return rule("Enter the client secret from your identity provider.");
    }
    sqlx::query(
        "insert into sso_configs (issuer, client_id, client_secret_enc, default_role_id, auto_provision, enabled) values ($1,$2,coalesce($3,''),$4,$5,$6)
         on conflict (tenant_id) do update set issuer = $1, client_id = $2, client_secret_enc = coalesce($3, sso_configs.client_secret_enc), default_role_id = $4, auto_provision = $5, enabled = $6",
    )
    .bind(&issuer)
    .bind(b.client_id.trim())
    .bind(enc)
    .bind(b.default_role_id)
    .bind(b.auto_provision.unwrap_or(false))
    .bind(b.enabled.unwrap_or(true))
    .execute(&mut *tx)
    .await?;
    gl::audit(&mut tx, &ctx, "sso_configs", None, "update", None, Some(&json!({"issuer": issuer}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

struct Discovery {
    authorization_endpoint: String,
    token_endpoint: String,
}

async fn discover(st: &AppState, issuer: &str) -> Result<Discovery> {
    let bad = || AppError::Rule("That identity provider did not answer as expected. Check the issuer address.".into());
    let url = format!("{issuer}/.well-known/openid-configuration");
    let (client, parsed) = net::safe_client(&url, st.cfg.allow_private_urls).await?;
    let res = client.get(parsed).send().await.map_err(|_| bad())?;
    if !res.status().is_success() {
        return Err(bad());
    }
    let doc = net::read_json(res).await.ok_or_else(bad)?;
    if doc["issuer"].as_str().map(|s| s.trim_end_matches('/')) != Some(issuer) {
        return Err(bad());
    }
    let ep = |k: &str| -> Result<String> {
        let v = doc[k].as_str().ok_or_else(bad)?;
        // Goes into a browser redirect, so it must be a web address and nothing like javascript:.
        let ok = v.starts_with("https://") || (st.cfg.allow_private_urls && v.starts_with("http://"));
        if ok { Ok(v.to_string()) } else { Err(bad()) }
    };
    Ok(Discovery { authorization_endpoint: ep("authorization_endpoint")?, token_endpoint: ep("token_endpoint")? })
}

async fn load_config(st: &AppState, company: Uuid) -> Result<sqlx::postgres::PgRow> {
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let row = sqlx::query("select issuer, client_id, client_secret_enc, default_role_id, auto_provision from sso_configs where enabled").fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    tx.commit().await?;
    Ok(row)
}

fn state_cookie(st: &AppState, value: &str, max_age: i64) -> HeaderValue {
    let secure = if st.cfg.secure_cookies { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{STATE_COOKIE}={value}; Path=/api/auth/sso; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")).expect("cookie is ascii")
}

pub async fn start(State(st): State<AppState>, Path(company): Path<Uuid>) -> Result<Response> {
    let base = origin(&st)?;
    let cfg = load_config(&st, company).await?;
    let d = discover(&st, cfg.get("issuer")).await?;
    let (state, nonce, verifier) = (new_token(), new_token(), new_token());
    sqlx::query("insert into sso_states (state_hash, company, nonce, code_verifier, expires_at) values ($1,$2,$3,$4, now() + interval '10 minutes')")
        .bind(sha256_hex(&state))
        .bind(company)
        .bind(&nonce)
        .bind(&verifier)
        .execute(&st.pool)
        .await?;
    sqlx::query("delete from sso_states where expires_at < now()").execute(&st.pool).await?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = reqwest::Url::parse(&d.authorization_endpoint).map_err(|e| anyhow::anyhow!("{e}"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", cfg.get("client_id"))
        .append_pair("redirect_uri", &format!("{base}/api/auth/sso/callback"))
        .append_pair("scope", "openid email profile")
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, url.to_string())]).into_response();
    r.headers_mut().insert(header::SET_COOKIE, state_cookie(&st, &state, 600));
    Ok(r)
}

/// The browser lands back here. Any failure goes to a plain error page in the app, with details only in the log.
pub async fn callback(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    match finish(&st, &headers, &q).await {
        Ok(token) => {
            let mut r = (StatusCode::SEE_OTHER, [(header::LOCATION, "/#/".to_string())]).into_response();
            r.headers_mut().append(header::SET_COOKIE, auth::session_cookie(&st, &token));
            r.headers_mut().append(header::SET_COOKIE, state_cookie(&st, "", 0));
            r
        }
        Err(e) => {
            tracing::warn!("single sign-on failed: {e}");
            let code = match e {
                AppError::Forbidden(_) => "not-invited",
                _ => "failed",
            };
            (StatusCode::SEE_OTHER, [(header::LOCATION, format!("/#/sso-error/{code}"))]).into_response()
        }
    }
}

/// The claims inside an ID token. It came straight from the token endpoint over TLS, which OpenID Connect
/// accepts in place of checking its signature; issuer, audience, expiry and nonce are still all checked.
fn check_claims(id_token: &str, issuer: &str, client_id: &str, nonce: &str, now: i64) -> Result<Value> {
    let bad = |m: &str| AppError::Rule(format!("id token: {m}"));
    let payload = id_token.split('.').nth(1).ok_or_else(|| bad("malformed"))?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| bad("not base64"))?;
    let claims: Value = serde_json::from_slice(&bytes).map_err(|_| bad("not json"))?;
    if claims["iss"].as_str().map(|s| s.trim_end_matches('/')) != Some(issuer) {
        return Err(bad("wrong issuer"));
    }
    let aud_ok = match &claims["aud"] {
        Value::String(a) => a == client_id,
        Value::Array(a) => a.iter().any(|x| x.as_str() == Some(client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err(bad("wrong audience"));
    }
    if claims["exp"].as_i64().is_none_or(|e| e < now) {
        return Err(bad("expired"));
    }
    if claims["nonce"].as_str() != Some(nonce) {
        return Err(bad("wrong nonce"));
    }
    if claims["sub"].as_str().is_none_or(str::is_empty) {
        return Err(bad("no subject"));
    }
    Ok(claims)
}

async fn finish(st: &AppState, headers: &HeaderMap, q: &HashMap<String, String>) -> Result<String> {
    let base = origin(st)?;
    let state = q.get("state").ok_or_else(|| AppError::Rule("no state".into()))?;
    let code = q.get("code").ok_or_else(|| AppError::Rule("no code".into()))?;
    // The same browser that started must finish, so nobody can log a victim into the attacker's account.
    let cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).unwrap_or("").split(';').find_map(|p| p.trim().strip_prefix(&format!("{STATE_COOKIE}=")).map(str::to_string));
    if cookie.as_deref() != Some(state.as_str()) {
        return Err(AppError::Rule("state cookie does not match".into()));
    }
    let row = sqlx::query("delete from sso_states where state_hash = $1 and expires_at > now() returning company, nonce, code_verifier").bind(sha256_hex(state)).fetch_optional(&st.pool).await?.ok_or_else(|| AppError::Rule("unknown or expired state".into()))?;
    let company: Uuid = row.get("company");
    let cfg = load_config(st, company).await?;
    let issuer: String = cfg.get("issuer");
    let client_id: String = cfg.get("client_id");
    let d = discover(st, &issuer).await?;
    let secret = st.vault.decrypt(cfg.get("client_secret_enc"))?;
    let (client, url) = net::safe_client(&d.token_endpoint, st.cfg.allow_private_urls).await?;
    let verifier: String = row.get("code_verifier");
    let res = client
        .post(url)
        .form(&[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &format!("{base}/api/auth/sso/callback")), ("client_id", &client_id), ("client_secret", &secret), ("code_verifier", &verifier)])
        .send()
        .await
        .map_err(|e| AppError::Rule(format!("token request failed: {e}")))?;
    if !res.status().is_success() {
        return Err(AppError::Rule(format!("token endpoint answered {}", res.status())));
    }
    let tokens = net::read_json(res).await.ok_or_else(|| AppError::Rule("token answer was not json".into()))?;
    let id_token = tokens["id_token"].as_str().ok_or_else(|| AppError::Rule("no id token".into()))?;
    let now = chrono::Utc::now().timestamp();
    let claims = check_claims(id_token, &issuer, &client_id, row.get("nonce"), now)?;
    let subject = claims["sub"].as_str().unwrap_or_default().to_string();
    let email = claims["email"].as_str().map(|s| s.trim().to_lowercase()).filter(|s| s.contains('@'));
    if claims["email_verified"].as_bool() == Some(false) {
        return Err(AppError::Forbidden("identity provider says the email is not verified".into()));
    }
    let name = claims["name"].as_str().map(str::to_string).or_else(|| email.clone()).unwrap_or_else(|| "Single sign-on user".into());

    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
    let linked: Option<Uuid> = sqlx::query_scalar("select user_id from sso_identities where issuer = $1 and subject = $2").bind(&issuer).bind(&subject).fetch_optional(&mut *tx).await?;
    let user = match linked {
        Some(u) => u,
        None => {
            let Some(email) = email else { return Err(AppError::Forbidden("identity provider gave no email".into())) };
            let existing: Option<Uuid> = sqlx::query_scalar("select id from users where lower(email) = $1").bind(&email).fetch_optional(&mut *tx).await?;
            let user = match existing {
                Some(u) => {
                    // An identity provider is no proof of a person's account. They must already belong to this company.
                    let member: bool = sqlx::query_scalar("select exists(select 1 from memberships where user_id = $1)").bind(u).fetch_one(&mut *tx).await?;
                    if !member {
                        return Err(AppError::Forbidden("an account with this email exists and is not a member; it must be invited".into()));
                    }
                    u
                }
                None => {
                    if !cfg.get::<bool, _>("auto_provision") {
                        return Err(AppError::Forbidden("not a member, and this company does not add people automatically".into()));
                    }
                    // Another company has shown it owns this address's domain, so only it can make accounts there.
                    if crate::identity::holder(&mut tx, &email).await?.is_some_and(|h| h != company) {
                        return Err(AppError::Forbidden("that email domain belongs to another company".into()));
                    }
                    let role: Option<Uuid> = cfg.get("default_role_id");
                    let Some(role) = role else { return Err(AppError::Forbidden("no default role is set for new people".into())) };
                    let used: i64 = sqlx::query_scalar("select count(*) from memberships where active and party_id is null").fetch_one(&mut *tx).await?;
                    let max: i32 = sqlx::query_scalar("select p.max_users from tenants t join plans p on p.code = t.plan_code where t.id = $1").bind(company).fetch_one(&mut *tx).await?;
                    if used >= max as i64 && !st.cfg.self_hosted {
                        return Err(AppError::Forbidden("the plan's user limit has been reached".into()));
                    }
                    // No usable password: this person can only arrive through their identity provider.
                    let u: Uuid = sqlx::query_scalar("insert into users (email, name, password_hash, email_verified_at) values ($1,$2,'!sso-only',now()) returning id").bind(&email).bind(&name).fetch_one(&mut *tx).await?;
                    sqlx::query("insert into memberships (user_id, role_id) values ($1,$2)").bind(u).bind(role).execute(&mut *tx).await?;
                    u
                }
            };
            sqlx::query("insert into sso_identities (issuer, subject, user_id) values ($1,$2,$3)").bind(&issuer).bind(&subject).bind(user).execute(&mut *tx).await?;
            user
        }
    };
    let active: bool = sqlx::query_scalar("select exists(select 1 from memberships where user_id = $1 and active)").bind(user).fetch_one(&mut *tx).await?;
    if !active {
        return Err(AppError::Forbidden("this person's access to the company has been removed".into()));
    }
    tx.commit().await?;
    auth::start_sso_session(st, user, company).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(v: Value) -> String {
        format!("x.{}.y", URL_SAFE_NO_PAD.encode(v.to_string()))
    }

    #[test]
    fn every_claim_is_checked() {
        let good = json!({"iss":"https://id.example","aud":"app","exp":2000,"nonce":"n","sub":"u1"});
        assert!(check_claims(&token(good.clone()), "https://id.example", "app", "n", 1000).is_ok());
        let mut with_list = good.clone();
        with_list["aud"] = json!(["other", "app"]);
        assert!(check_claims(&token(with_list), "https://id.example", "app", "n", 1000).is_ok());
        for (k, v) in [("iss", json!("https://evil.example")), ("aud", json!("other")), ("exp", json!(999)), ("nonce", json!("zz")), ("sub", json!(""))] {
            let mut bad = good.clone();
            bad[k] = v;
            assert!(check_claims(&token(bad), "https://id.example", "app", "n", 1000).is_err(), "bad {k} must be refused");
        }
        for k in ["iss", "aud", "exp", "nonce", "sub"] {
            let mut missing = good.clone();
            missing.as_object_mut().unwrap().remove(k);
            assert!(check_claims(&token(missing), "https://id.example", "app", "n", 1000).is_err(), "missing {k} must be refused");
        }
        assert!(check_claims("garbage", "https://id.example", "app", "n", 1000).is_err());
    }
}
