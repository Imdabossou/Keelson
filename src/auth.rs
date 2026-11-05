//! Sign-up, sign-in, sessions, invitations and API tokens.
use crate::ctx::{self, Ctx};
use crate::db;
use crate::error::{AppError, Result, rule};
use crate::seed;
use crate::AppState;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const COOKIE: &str = "ks_session";
const SESSION_DAYS: i32 = 14;

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn new_token() -> String {
    let mut b = [0u8; 32];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

pub async fn hash_password(pw: String) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let mut bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut bytes);
        let salt = SaltString::encode_b64(&bytes).map_err(|e| anyhow::anyhow!("salt: {e}"))?;
        Argon2::default().hash_password(pw.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| anyhow::anyhow!("hash: {e}"))
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?
    .map_err(AppError::Internal)
}

// Verified even for unknown addresses, so response time does not reveal who has an account.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$J3cR1E3q8mQ0m0m3l3yq3n2c2f3nZQ8n6kU7mX9m0rE";

pub async fn verify_password(pw: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash).map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok()).unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

fn check_password_rules(pw: &str) -> Result<()> {
    if pw.chars().count() < 10 {
        return rule("Use a password of at least 10 characters.");
    }
    if pw.len() > 512 {
        return rule("That password is too long.");
    }
    Ok(())
}

fn valid_email(e: &str) -> bool {
    let e = e.trim();
    e.len() <= 254 && e.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.contains('.') && !b.starts_with('.') && !e.contains(char::is_whitespace))
}

/// Fixed-window limiter for sign-in, held in memory. One instance per process.
#[derive(Default)]
pub struct Limiter(Mutex<HashMap<String, (Instant, u32)>>);

impl Limiter {
    pub fn hit(&self, key: &str, max: u32, window: Duration) -> Result<()> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if m.len() > 50_000 {
            m.retain(|_, (t, _)| now.duration_since(*t) < window);
        }
        let e = m.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(e.0) >= window {
            *e = (now, 0);
        }
        e.1 += 1;
        if e.1 > max { Err(AppError::TooMany) } else { Ok(()) }
    }
}

fn client_ip(state: &AppState, headers: &HeaderMap) -> String {
    if state.cfg.trust_proxy {
        if let Some(ip) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
            return ip.to_string();
        }
        if let Some(ip) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()) {
            return ip.trim().to_string();
        }
    }
    "direct".into()
}

fn set_cookie(state: &AppState, value: &str, max_age: i64) -> HeaderValue {
    let secure = if state.cfg.secure_cookies { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")).expect("cookie is ascii")
}

async fn start_session(state: &AppState, user: Uuid, tenant: Option<Uuid>) -> Result<String> {
    let token = new_token();
    sqlx::query("insert into sessions (token_hash, user_id, active_tenant_id, expires_at) values ($1,$2,$3, now() + make_interval(days => $4))")
        .bind(sha256_hex(&token))
        .bind(user)
        .bind(tenant)
        .bind(SESSION_DAYS)
        .execute(&state.pool)
        .await?;
    sqlx::query("delete from sessions where expires_at < now()").execute(&state.pool).await?;
    Ok(token)
}

fn with_cookie(state: &AppState, token: &str, body: Value) -> Response {
    let mut r = Json(body).into_response();
    r.headers_mut().insert(header::SET_COOKIE, set_cookie(state, token, SESSION_DAYS as i64 * 86400));
    r
}

#[derive(Deserialize)]
pub struct Signup {
    pub name: String,
    pub email: String,
    pub password: String,
    pub company: String,
    pub base_currency: Option<String>,
}

/// Creates a user and their first company. Also the entry point for the demo seeder.
pub async fn create_account(state: &AppState, b: Signup) -> Result<(Uuid, Uuid)> {
    let email = b.email.trim().to_lowercase();
    if !valid_email(&email) {
        return rule("Enter a valid email address.");
    }
    if b.name.trim().is_empty() || b.company.trim().is_empty() {
        return rule("Enter your name and a company name.");
    }
    check_password_rules(&b.password)?;
    let hash = hash_password(b.password).await?;
    let mut tx = state.pool.begin().await?;
    let user_id: Option<Uuid> = sqlx::query_scalar(
        "insert into users (email, name, password_hash) values ($1,$2,$3) on conflict (lower(email)) do nothing returning id",
    )
    .bind(&email)
    .bind(b.name.trim())
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(user_id) = user_id else {
        return Err(AppError::Conflict("That email already has an account. Sign in instead.".into()));
    };
    let tenant = seed::create_tenant(&mut tx, user_id, b.company.trim(), b.base_currency.as_deref().unwrap_or("GBP")).await?;
    tx.commit().await?;
    Ok((user_id, tenant))
}

pub async fn signup(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Signup>) -> Result<Response> {
    if !state.cfg.allow_signup {
        return Err(AppError::Forbidden("Sign-up is closed on this server. Ask an administrator for an invitation.".into()));
    }
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    state.limiter.hit(&format!("signup:{}", client_ip(&state, &headers)), 20, Duration::from_secs(3600))?;
    let (user, tenant) = create_account(&state, b).await?;
    let token = start_session(&state, user, Some(tenant)).await?;
    Ok(with_cookie(&state, &token, json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Login {
    pub email: String,
    pub password: String,
}

pub async fn login(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Login>) -> Result<Response> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let email = b.email.trim().to_lowercase();
    state.limiter.hit(&format!("login-ip:{}", client_ip(&state, &headers)), 60, Duration::from_secs(300))?;
    state.limiter.hit(&format!("login:{email}"), 10, Duration::from_secs(300))?;
    let row = sqlx::query("select id, password_hash from users where lower(email) = $1 and not disabled")
        .bind(&email)
        .fetch_optional(&state.pool)
        .await?;
    let (id, hash) = match &row {
        Some(r) => (Some(r.get::<Uuid, _>("id")), r.get::<String, _>("password_hash")),
        None => (None, DUMMY_HASH.to_string()),
    };
    let ok = verify_password(b.password, hash).await;
    let Some(user) = id.filter(|_| ok) else {
        return Err(AppError::Rule("Email or password is wrong.".into()));
    };
    let mut tx = db::user_tx(&state.pool, Some(user)).await?;
    let tenant: Option<Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1 and active order by created_at limit 1")
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    let token = start_session(&state, user, tenant).await?;
    Ok(with_cookie(&state, &token, json!({"ok": true})))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    if let Some(t) = ctx::session_token(&headers) {
        sqlx::query("delete from sessions where token_hash = $1").bind(sha256_hex(&t)).execute(&state.pool).await?;
    }
    let mut r = Json(json!({"ok": true})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, set_cookie(&state, "", 0));
    Ok(r)
}

pub async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>> {
    let su = ctx::session_user(&state, &headers).await?;
    let mut tx = db::user_tx(&state.pool, Some(su.user_id)).await?;
    let companies: Value = sqlx::query_scalar(
        "select coalesce(jsonb_agg(jsonb_build_object('id', t.id, 'name', t.name) order by t.name), '[]'::jsonb)
         from memberships m join tenants t on t.id = m.tenant_id where m.user_id = $1 and m.active",
    )
    .bind(su.user_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut out = json!({"id": su.user_id, "name": su.name, "email": su.email, "companies": companies, "tenant": null, "perms": []});
    if let Some(t) = su.active_tenant {
        let mut tx = db::tenant_tx(&state.pool, t, su.user_id).await?;
        let row = sqlx::query(
            "select t.name, t.base_currency, ks_dp(t.base_currency) as dp, t.plan_code, t.trial_ends_at, r.perms, r.name as role
             from tenants t join memberships m on m.tenant_id = t.id join roles r on r.id = m.role_id
             where t.id = $1 and m.user_id = $2 and m.active",
        )
        .bind(t)
        .bind(su.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        if let Some(r) = row {
            out["tenant"] = json!({
                "id": t, "name": r.get::<String,_>("name"), "base_currency": r.get::<String,_>("base_currency"), "base_decimals": r.get::<i32,_>("dp"),
                "plan": r.get::<String,_>("plan_code"), "role": r.get::<String,_>("role"),
                "trial_ends_at": r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("trial_ends_at"),
            });
            out["perms"] = json!(r.get::<Vec<String>, _>("perms"));
        }
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct Switch {
    pub tenant_id: Uuid,
}

pub async fn switch(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Switch>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    let mut tx = db::user_tx(&state.pool, Some(su.user_id)).await?;
    let ok: Option<i32> = sqlx::query_scalar("select 1 from memberships where user_id = $1 and tenant_id = $2 and active")
        .bind(su.user_id)
        .bind(b.tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    if ok.is_none() {
        return Err(AppError::NotFound);
    }
    sqlx::query("update sessions set active_tenant_id = $1 where token_hash = $2").bind(b.tenant_id).bind(&su.token_hash).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct NewCompany {
    pub company: String,
    pub base_currency: Option<String>,
}

pub async fn new_company(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<NewCompany>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    if b.company.trim().is_empty() {
        return rule("Enter a company name.");
    }
    let mut tx = state.pool.begin().await?;
    let t = seed::create_tenant(&mut tx, su.user_id, b.company.trim(), b.base_currency.as_deref().unwrap_or("GBP")).await?;
    tx.commit().await?;
    sqlx::query("update sessions set active_tenant_id = $1 where token_hash = $2").bind(t).bind(&su.token_hash).execute(&state.pool).await?;
    Ok(Json(json!({"id": t})))
}

#[derive(Deserialize)]
pub struct ChangePassword {
    pub current: String,
    pub new: String,
}

pub async fn change_password(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<ChangePassword>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    state.limiter.hit(&format!("pw:{}", su.user_id), 10, Duration::from_secs(300))?;
    check_password_rules(&b.new)?;
    let hash: String = sqlx::query_scalar("select password_hash from users where id = $1").bind(su.user_id).fetch_one(&state.pool).await?;
    if !verify_password(b.current, hash).await {
        return rule("Current password is wrong.");
    }
    let new_hash = hash_password(b.new).await?;
    sqlx::query("update users set password_hash = $1 where id = $2").bind(new_hash).bind(su.user_id).execute(&state.pool).await?;
    // Every other session ends: a changed password should lock out whoever had the old one.
    sqlx::query("delete from sessions where user_id = $1 and token_hash <> $2").bind(su.user_id).bind(&su.token_hash).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct NewInvite {
    pub email: String,
    pub role_id: Uuid,
}

pub async fn create_invite(ctx: Ctx, State(state): State<AppState>, Json(b): Json<NewInvite>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let email = b.email.trim().to_lowercase();
    if !valid_email(&email) {
        return rule("Enter a valid email address.");
    }
    let mut tx = ctx.begin(&state).await?;
    let (used, max): (i64, i32) = sqlx::query_as(
        "select (select count(*) from memberships where active) + (select count(*) from invites where accepted_at is null and expires_at > now()),
                p.max_users from tenants t join plans p on p.code = t.plan_code where t.id = $1",
    )
    .bind(ctx.tenant_id)
    .fetch_one(&mut *tx)
    .await?;
    if used >= max as i64 {
        return rule(format!("This plan allows {max} users. Upgrade the plan or remove a user first."));
    }
    let token = new_token();
    sqlx::query("insert into invites (email, role_id, token_hash, expires_at) values ($1,$2,$3, now() + interval '7 days')")
        .bind(&email)
        .bind(b.role_id)
        .bind(sha256_hex(&token))
        .execute(&mut *tx)
        .await?;
    crate::gl::audit(&mut tx, &ctx, "invites", None, "create", None, Some(&json!({"email": email}))).await?;
    tx.commit().await?;
    let path = format!("/#/invite/{token}");
    let mut emailed = false;
    if let Some(origin) = state.cfg.public_origin.as_ref().filter(|_| state.mailer.enabled()) {
        let body = format!("{} has invited you to Keelson. Use this link within 7 days to join:\n\n{origin}{path}", ctx.user_name);
        match state.mailer.send(&email, "You are invited to Keelson", body).await {
            Ok(()) => emailed = true,
            Err(e) => tracing::error!("invitation email failed: {e:#}"),
        }
    }
    Ok(Json(json!({"token": token, "path": path, "emailed": emailed})))
}

#[derive(Deserialize)]
pub struct AcceptInvite {
    pub token: String,
    pub name: Option<String>,
    pub password: String,
}

pub async fn accept_invite(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<AcceptInvite>) -> Result<Response> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    state.limiter.hit(&format!("invite:{}", client_ip(&state, &headers)), 30, Duration::from_secs(300))?;
    let hash = sha256_hex(&b.token);
    let mut tx = state.pool.begin().await?;
    sqlx::query("select set_config('app.lookup_hash', $1, true)").bind(&hash).execute(&mut *tx).await?;
    let inv = sqlx::query("select tenant_id, id, email, role_id from invites where token_hash = $1 and accepted_at is null and expires_at > now()")
        .bind(&hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Rule("This invitation has expired or was already used.".into()))?;
    let tenant: Uuid = inv.get("tenant_id");
    let email: String = inv.get("email");
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.to_string()).execute(&mut *tx).await?;
    let existing = sqlx::query("select id, password_hash from users where lower(email) = $1").bind(&email).fetch_optional(&mut *tx).await?;
    let user: Uuid = match existing {
        Some(r) => {
            // An existing account proves itself with its own password, so an invite link alone can't take it over.
            if !verify_password(b.password.clone(), r.get("password_hash")).await {
                return rule("This email already has an account. Enter that account's password to join.");
            }
            r.get("id")
        }
        None => {
            check_password_rules(&b.password)?;
            let name = b.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| AppError::Rule("Enter your name.".into()))?;
            let h = hash_password(b.password.clone()).await?;
            sqlx::query_scalar("insert into users (email, name, password_hash) values ($1,$2,$3) returning id")
                .bind(&email)
                .bind(name)
                .bind(h)
                .fetch_one(&mut *tx)
                .await?
        }
    };
    sqlx::query("insert into memberships (user_id, role_id) values ($1,$2) on conflict (tenant_id, user_id) do update set active = true, role_id = excluded.role_id")
        .bind(user)
        .bind(inv.get::<Uuid, _>("role_id"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("update invites set accepted_at = now() where id = $1").bind(inv.get::<Uuid, _>("id")).execute(&mut *tx).await?;
    tx.commit().await?;
    let token = start_session(&state, user, Some(tenant)).await?;
    Ok(with_cookie(&state, &token, json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Forgot {
    pub email: String,
}

/// Always answers the same way, so this cannot be used to find out who has an account.
pub async fn forgot(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Forgot>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let email = b.email.trim().to_lowercase();
    state.limiter.hit(&format!("forgot-ip:{}", client_ip(&state, &headers)), 20, Duration::from_secs(3600))?;
    state.limiter.hit(&format!("forgot:{email}"), 3, Duration::from_secs(3600))?;
    let reply = Json(json!({"ok": true, "email_enabled": state.mailer.enabled()}));
    // The link must use the configured address: a Host header is attacker-controlled.
    let Some(origin) = state.cfg.public_origin.clone().filter(|_| state.mailer.enabled()) else { return Ok(reply) };
    let user: Option<Uuid> = sqlx::query_scalar("select id from users where lower(email) = $1 and not disabled").bind(&email).fetch_optional(&state.pool).await?;
    if let Some(user) = user {
        let token = new_token();
        sqlx::query("insert into password_resets (token_hash, user_id, expires_at) values ($1,$2, now() + interval '1 hour')")
            .bind(sha256_hex(&token))
            .bind(user)
            .execute(&state.pool)
            .await?;
        let body = format!("Use this link within an hour to choose a new Keelson password:\n\n{origin}/#/reset/{token}\n\nIf you did not ask for this, you can ignore this email.");
        if let Err(e) = state.mailer.send(&email, "Reset your Keelson password", body).await {
            tracing::error!("password reset email failed: {e:#}");
        }
    }
    Ok(reply)
}

#[derive(Deserialize)]
pub struct Reset {
    pub token: String,
    pub password: String,
}

pub async fn reset(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Reset>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    state.limiter.hit(&format!("reset:{}", client_ip(&state, &headers)), 30, Duration::from_secs(300))?;
    check_password_rules(&b.password)?;
    let hash = hash_password(b.password).await?;
    let mut tx = state.pool.begin().await?;
    let user: Option<Uuid> = sqlx::query_scalar("update password_resets set used_at = now() where token_hash = $1 and used_at is null and expires_at > now() returning user_id")
        .bind(sha256_hex(&b.token))
        .fetch_optional(&mut *tx)
        .await?;
    let Some(user) = user else { return rule("This link has expired or was already used. Ask for a new one.") };
    sqlx::query("update users set password_hash = $1 where id = $2").bind(hash).bind(user).execute(&mut *tx).await?;
    sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct NewToken {
    pub name: String,
}

pub async fn create_api_token(ctx: Ctx, State(state): State<AppState>, Json(b): Json<NewToken>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if b.name.trim().is_empty() {
        return rule("Name the token so you can recognise it later.");
    }
    let token = format!("ks_{}", new_token());
    let mut tx = ctx.begin(&state).await?;
    sqlx::query("insert into api_tokens (user_id, name, token_hash) values ($1,$2,$3)")
        .bind(ctx.user_id)
        .bind(b.name.trim())
        .bind(sha256_hex(&token))
        .execute(&mut *tx)
        .await?;
    crate::gl::audit(&mut tx, &ctx, "api_tokens", None, "create", None, Some(&json!({"name": b.name}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"token": token})))
}
