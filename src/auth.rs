//! Sign-up, sign-in, sessions, invitations and API tokens.
use crate::ctx::{self, Ctx};
use crate::db;
use crate::error::{AppError, Result, rule};
use crate::seed;
use crate::AppState;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use rust_decimal::Decimal;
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
        let hash: PasswordHash = Argon2::default().hash_password_with_salt(pw.as_bytes(), &bytes).map_err(|e| anyhow::anyhow!("hash: {e}"))?;
        Ok(hash.to_string())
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

pub fn check_password_rules(pw: &str) -> Result<()> {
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

pub fn client_ip(state: &AppState, headers: &HeaderMap) -> String {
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

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn session_cookie(state: &AppState, token: &str) -> HeaderValue {
    set_cookie(state, token, SESSION_DAYS as i64 * 86400)
}

/// A session locked to one company: what single sign-on hands out.
pub async fn start_sso_session(state: &AppState, user: Uuid, company: Uuid) -> Result<String> {
    let token = new_token();
    sqlx::query("insert into sessions (token_hash, user_id, active_tenant_id, sso_tenant_id, expires_at) values ($1,$2,$3,$3, now() + make_interval(days => $4))")
        .bind(sha256_hex(&token))
        .bind(user)
        .bind(company)
        .bind(SESSION_DAYS)
        .execute(&state.pool)
        .await?;
    Ok(token)
}

/// Invites someone to see one customer's records in the portal. Portal people do not count towards staff users.
pub async fn create_portal_invite(ctx: &Ctx, state: &AppState, customer: Uuid, email: &str) -> Result<Value> {
    let email = email.trim().to_lowercase();
    if !valid_email(&email) {
        return rule("Enter a valid email address.");
    }
    let mut tx = ctx.begin(state).await?;
    let is_customer: Option<bool> = sqlx::query_scalar("select is_customer from business_accounts where id = $1").bind(customer).fetch_optional(&mut *tx).await?;
    if is_customer != Some(true) {
        return Err(AppError::NotFound);
    }
    let role: Uuid = sqlx::query_scalar("select id from roles where name = 'Customer portal'").fetch_one(&mut *tx).await?;
    let token = new_token();
    sqlx::query("insert into invites (email, role_id, token_hash, expires_at, party_id) values ($1,$2,$3, now() + interval '7 days',$4)")
        .bind(&email)
        .bind(role)
        .bind(sha256_hex(&token))
        .bind(customer)
        .execute(&mut *tx)
        .await?;
    crate::gl::audit(&mut tx, ctx, "invites", None, "portal invite", None, Some(&json!({"email": email}))).await?;
    tx.commit().await?;
    let path = format!("/#/invite/{token}");
    let mut emailed = false;
    if let Some(origin) = state.cfg.public_origin.as_ref().filter(|_| state.mailer.enabled()) {
        let body = format!("You have been invited to see your account online. Use this link within 7 days:\n\n{origin}{path}");
        emailed = state.mailer.send(&email, "See your account online", body).await.is_ok();
    }
    Ok(json!({"token": token, "path": path, "emailed": emailed}))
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
    create_account_with(state, b, true).await
}

async fn create_account_with(state: &AppState, b: Signup, verified: bool) -> Result<(Uuid, Uuid)> {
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
    if crate::identity::holder(&mut tx, &email).await?.is_some() {
        return Err(AppError::Forbidden("Your company manages accounts on this email address. Ask your administrator to set you up.".into()));
    }
    let user_id: Option<Uuid> = sqlx::query_scalar(
        "insert into users (email, name, password_hash, email_verified_at) values ($1,$2,$3, case when $4 then now() end) on conflict (lower(email)) do nothing returning id",
    )
    .bind(&email)
    .bind(b.name.trim())
    .bind(&hash)
    .bind(verified)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(user_id) = user_id else {
        return Err(AppError::Conflict("That email already has an account. Sign in instead.".into()));
    };
    let tenant = seed::create_tenant(&mut tx, user_id, b.company.trim(), b.base_currency.as_deref().unwrap_or("GBP")).await?;
    tx.commit().await?;
    Ok((user_id, tenant))
}

/// Whether the sign-in screen should offer signing up.
pub async fn sign_up_open(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"open": state.cfg.allow_signup}))
}

pub async fn signup(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Signup>) -> Result<Response> {
    if !state.cfg.allow_signup {
        return Err(AppError::Forbidden("Sign-up is closed on this server. Ask an administrator for an invitation.".into()));
    }
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    state.limiter.hit(&format!("signup:{}", client_ip(&state, &headers)), 20, Duration::from_secs(3600))?;
    // With email available, an address must prove itself first, so nobody can sit on someone else's.
    let email = b.email.trim().to_lowercase();
    let must_verify = state.mailer.enabled() && state.cfg.public_origin.is_some();
    let (user, tenant) = create_account_with(&state, b, !must_verify).await?;
    if must_verify {
        send_verification(&state, user, &email).await?;
        return Ok(Json(json!({"ok": true, "verify_email": true})).into_response());
    }
    let token = start_session(&state, user, Some(tenant)).await?;
    Ok(with_cookie(&state, &token, json!({"ok": true})))
}

async fn send_verification(state: &AppState, user: Uuid, email: &str) -> Result<()> {
    let Some(origin) = state.cfg.public_origin.clone() else { return Ok(()) };
    let token = new_token();
    sqlx::query("insert into email_verifications (token_hash, user_id, expires_at) values ($1,$2, now() + interval '2 days')").bind(sha256_hex(&token)).bind(user).execute(&state.pool).await?;
    let body = format!("Confirm your email address to start using Keelson:\n\n{origin}/#/verify/{token}\n\nThe link works for two days. If you did not sign up, you can ignore this email.");
    if let Err(e) = state.mailer.send(email, "Confirm your Keelson email address", body).await {
        tracing::error!("verification email failed: {e:#}");
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct TokenBody {
    pub token: String,
}

pub async fn verify_email(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<TokenBody>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    state.limiter.hit(&format!("verify:{}", client_ip(&state, &headers)), 30, Duration::from_secs(300))?;
    let user: Option<Uuid> = sqlx::query_scalar("delete from email_verifications where token_hash = $1 and expires_at > now() returning user_id").bind(sha256_hex(&b.token)).fetch_optional(&state.pool).await?;
    let Some(user) = user else { return rule("This link has expired or was already used. Sign in to get a new one.") };
    sqlx::query("update users set email_verified_at = now() where id = $1").bind(user).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

/// Always answers the same way, so this cannot be used to find out who has an account.
pub async fn resend_verification(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Forgot>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let email = b.email.trim().to_lowercase();
    state.limiter.hit(&format!("verify-send:{email}"), 3, Duration::from_secs(3600))?;
    let user: Option<Uuid> = sqlx::query_scalar("select id from users where lower(email) = $1 and email_verified_at is null").bind(&email).fetch_optional(&state.pool).await?;
    if let Some(user) = user {
        send_verification(&state, user, &email).await?;
    }
    Ok(Json(json!({"ok": true})))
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
    let row = sqlx::query("select id, password_hash, email_verified_at is not null as verified, totp_enabled, auth_source, ldap_dn, managed_by from users where lower(email) = $1 and not disabled")
        .bind(&email)
        .fetch_optional(&state.pool)
        .await?;
    let (id, hash) = match &row {
        Some(r) => (Some(r.get::<Uuid, _>("id")), r.get::<String, _>("password_hash")),
        None => (None, DUMMY_HASH.to_string()),
    };
    // Someone from a company's directory has their password checked there.
    let directory = row.as_ref().filter(|r| r.get::<String, _>("auth_source") == "ldap").and_then(|r| Some((r.get::<Option<Uuid>, _>("managed_by")?, r.get::<Option<String>, _>("ldap_dn")?)));
    let ok = match directory {
        Some((company, dn)) => crate::identity::check_directory_password(&state, company, &dn, &b.password).await,
        None => verify_password(b.password, hash).await,
    };
    let Some(user) = id.filter(|_| ok) else {
        if let Some(u) = id {
            record_event(&state, u, "wrong_password", &headers).await;
        }
        return Err(AppError::Rule("Email or password is wrong.".into()));
    };
    // Only someone with the right password learns any of this.
    let row = row.expect("password matched a real user");
    if !row.get::<bool, _>("verified") {
        return Err(AppError::Rule("Confirm your email address first. Check your inbox for the link.".into()));
    }
    if row.get::<bool, _>("totp_enabled") {
        let challenge = new_token();
        sqlx::query("insert into login_challenges (token_hash, user_id, expires_at) values ($1,$2, now() + interval '5 minutes')").bind(sha256_hex(&challenge)).bind(user).execute(&state.pool).await?;
        return Ok(Json(json!({"two_factor": true, "challenge": challenge})).into_response());
    }
    record_event(&state, user, "signed_in", &headers).await;
    finish_login(&state, user).await
}

async fn finish_login(state: &AppState, user: Uuid) -> Result<Response> {
    let mut tx = db::user_tx(&state.pool, Some(user)).await?;
    let tenants: Vec<Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1 and active order by created_at limit 2")
        .bind(user)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    // With a choice of companies, nothing can be done until one is chosen, so nobody lands in production by default.
    let tenant = if tenants.len() == 1 { Some(tenants[0]) } else { None };
    let token = start_session(state, user, tenant).await?;
    Ok(with_cookie(state, &token, json!({"ok": true})))
}

async fn record_event(state: &AppState, user: Uuid, kind: &str, headers: &HeaderMap) {
    let ip = client_ip(state, headers);
    let done = sqlx::query("insert into auth_events (user_id, kind, ip) values ($1,$2,$3)").bind(user).bind(kind).bind(ip).execute(&state.pool).await;
    if let Err(e) = done {
        tracing::error!("could not record a sign-in event: {e}");
    }
}

/// A person's own recent sign-ins, so they can spot one that was not them.
pub async fn events(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>> {
    let su = ctx::session_user(&state, &headers).await?;
    let rows: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('kind', kind, 'ip', ip, 'at', at) from auth_events where user_id = $1 order by at desc limit 30").bind(su.user_id).fetch_all(&state.pool).await?;
    Ok(Json(json!({"rows": rows})))
}

pub async fn logout_all(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
    sqlx::query("delete from sessions where user_id = $1").bind(su.user_id).execute(&state.pool).await?;
    record_event(&state, su.user_id, "signed_out_everywhere", &headers).await;
    let mut r = Json(json!({"ok": true})).into_response();
    r.headers_mut().insert(header::SET_COOKIE, set_cookie(&state, "", 0));
    Ok(r)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Checks a code against the user's authenticator, and burns it, or a recovery code. Locks the user row, so a code cannot race itself.
async fn check_second_factor(state: &AppState, tx: &mut db::Tx, user: Uuid, code: &str) -> Result<bool> {
    let row = sqlx::query("select totp_secret_enc, totp_last_step from users where id = $1 for update").bind(user).fetch_one(&mut **tx).await?;
    let enc: Option<String> = row.get("totp_secret_enc");
    let Some(enc) = enc else { return Ok(false) };
    let secret = hex::decode(state.vault.decrypt(&enc)?).map_err(|_| anyhow::anyhow!("bad totp secret"))?;
    if let Some(step) = crate::totp::verify(&secret, code, now_secs(), row.get("totp_last_step")) {
        sqlx::query("update users set totp_last_step = $2 where id = $1").bind(user).bind(step).execute(&mut **tx).await?;
        return Ok(true);
    }
    let normal = code.trim().to_lowercase().replace('-', "");
    let used = sqlx::query("update recovery_codes set used_at = now() where code_hash = $1 and user_id = $2 and used_at is null").bind(sha256_hex(&normal)).bind(user).execute(&mut **tx).await?;
    Ok(used.rows_affected() == 1)
}

#[derive(Deserialize)]
pub struct Verify2fa {
    pub challenge: String,
    pub code: String,
}

pub async fn totp_verify(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Verify2fa>) -> Result<Response> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let hash = sha256_hex(&b.challenge);
    let user: Option<Uuid> = sqlx::query_scalar("select user_id from login_challenges where token_hash = $1 and expires_at > now()").bind(&hash).fetch_optional(&state.pool).await?;
    let Some(user) = user else { return rule("That sign-in attempt has expired. Start again.") };
    // Counted per user, not per attempt, or a new challenge would reset the guessing budget.
    state.limiter.hit(&format!("2fa:{user}"), 10, Duration::from_secs(300))?;
    let mut tx = state.pool.begin().await?;
    if !check_second_factor(&state, &mut tx, user, &b.code).await? {
        drop(tx);
        record_event(&state, user, "wrong_code", &headers).await;
        return rule("That code is not right. Try the next one your app shows.");
    }
    sqlx::query("delete from login_challenges where user_id = $1").bind(user).execute(&mut *tx).await?;
    tx.commit().await?;
    record_event(&state, user, "signed_in", &headers).await;
    finish_login(&state, user).await
}

pub async fn totp_setup(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
    let enabled: bool = sqlx::query_scalar("select totp_enabled from users where id = $1").bind(su.user_id).fetch_one(&state.pool).await?;
    if enabled {
        return rule("Two-factor sign-in is already on. Turn it off first to set up a new device.");
    }
    let mut secret = [0u8; 20];
    rand::rng().fill_bytes(&mut secret);
    let enc = state.vault.encrypt(&hex::encode(secret))?;
    sqlx::query("update users set totp_secret_enc = $2, totp_last_step = null where id = $1").bind(su.user_id).bind(enc).execute(&state.pool).await?;
    let b32 = crate::totp::base32(&secret);
    let label = su.email.replace(':', "");
    Ok(Json(json!({"secret": b32, "uri": format!("otpauth://totp/Keelson:{label}?secret={b32}&issuer=Keelson&algorithm=SHA1&digits=6&period=30")})))
}

#[derive(Deserialize)]
pub struct CodeBody {
    pub code: String,
}

pub async fn totp_enable(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<CodeBody>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
    state.limiter.hit(&format!("2fa:{}", su.user_id), 10, Duration::from_secs(300))?;
    let mut tx = state.pool.begin().await?;
    if !check_second_factor(&state, &mut tx, su.user_id, &b.code).await? {
        return rule("That code is not right. Check your app is set up, and try the next code it shows.");
    }
    sqlx::query("update users set totp_enabled = true where id = $1").bind(su.user_id).execute(&mut *tx).await?;
    sqlx::query("delete from recovery_codes where user_id = $1").bind(su.user_id).execute(&mut *tx).await?;
    let mut codes = vec![];
    for _ in 0..10 {
        let mut raw = [0u8; 8];
        rand::rng().fill_bytes(&mut raw);
        let c = hex::encode(raw);
        sqlx::query("insert into recovery_codes (code_hash, user_id) values ($1,$2)").bind(sha256_hex(&c)).bind(su.user_id).execute(&mut *tx).await?;
        codes.push(format!("{}-{}", &c[..8], &c[8..]));
    }
    tx.commit().await?;
    Ok(Json(json!({"recovery_codes": codes})))
}

#[derive(Deserialize)]
pub struct Disable2fa {
    pub password: String,
    pub code: String,
}

pub async fn totp_disable(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Disable2fa>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
    state.limiter.hit(&format!("2fa:{}", su.user_id), 10, Duration::from_secs(300))?;
    let hash: String = sqlx::query_scalar("select password_hash from users where id = $1").bind(su.user_id).fetch_one(&state.pool).await?;
    if !verify_password(b.password, hash).await {
        return rule("That password is not right.");
    }
    let mut tx = state.pool.begin().await?;
    if !check_second_factor(&state, &mut tx, su.user_id, &b.code).await? {
        return rule("That code is not right.");
    }
    sqlx::query("update users set totp_enabled = false, totp_secret_enc = null, totp_last_step = null where id = $1").bind(su.user_id).execute(&mut *tx).await?;
    sqlx::query("delete from recovery_codes where user_id = $1").bind(su.user_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct CompanySettings {
    pub require_2fa: Option<bool>,
    pub hidden_modules: Option<Vec<String>>,
    pub menu_style: Option<String>,
    pub ownership_percent: Option<Decimal>,
    pub default_tax_code_id: Option<Uuid>,
    pub year_start_month: Option<i32>,
    pub vat_scheme: Option<String>,
    pub holiday_year_month: Option<i32>,
    pub balance_branches: Option<bool>,
    pub portal_auto_confirm: Option<bool>,
    pub retention_years: Option<i32>,
    pub working_days: Option<Vec<i32>>,
    pub timesheet_approval: Option<bool>,
    pub theme: Option<String>,
    pub kind: Option<String>,
}

pub async fn company_settings(ctx: Ctx, State(state): State<AppState>, Json(b): Json<CompanySettings>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&state).await?;
    if let Some(v) = b.require_2fa {
        let mine: bool = sqlx::query_scalar("select totp_enabled from users where id = $1").bind(ctx.user_id).fetch_one(&mut *tx).await?;
        if v && !mine {
            return rule("Turn on two-factor sign-in for your own account first, or this would lock you out.");
        }
        sqlx::query("update tenants set require_2fa = $2 where id = $1").bind(ctx.tenant_id).bind(v).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "require_2fa", None, Some(&json!({"require_2fa": v}))).await?;
    }
    if let Some(code) = b.default_tax_code_id {
        // The foreign key would refuse another company's code too, but this says so plainly.
        let ok: bool = sqlx::query_scalar("select exists(select 1 from tax_codes where id = $1)").bind(code).fetch_one(&mut *tx).await?;
        if !ok {
            return rule("Choose one of this company's tax codes.");
        }
        sqlx::query("update tenants set default_tax_code_id = $2 where id = $1").bind(ctx.tenant_id).bind(code).execute(&mut *tx).await?;
    }
    if let Some(scheme) = &b.vat_scheme {
        if !matches!(scheme.as_str(), "invoice" | "cash") {
            return rule("Choose invoice or cash accounting.");
        }
        // Leaving cash accounting has to settle what is still waiting, so it has its own action.
        let now: String = sqlx::query_scalar("select vat_scheme from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        if now == "cash" && scheme == "invoice" {
            let waiting: bool = sqlx::query_scalar(
                "select exists(select 1 from invoice_tax_lines l join invoices i on i.id = l.invoice_id
                 where l.held and l.source_line is null and l.kind = 'normal' and i.status = 'released' and not i.cash_vat_closed and i.open_balance <> 0)",
            )
            .fetch_one(&mut *tx)
            .await?;
            if waiting {
                return rule("VAT is still waiting on unpaid invoices or bills. Use Leave cash accounting on Tax returns, which makes it due.");
            }
        }
        // Only documents released from now on follow it, so what is already on the books stays as it was.
        sqlx::query("update tenants set vat_scheme = $2 where id = $1").bind(ctx.tenant_id).bind(scheme).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "vat scheme", None, Some(&json!({"vat_scheme": scheme}))).await?;
    }
    if let Some(month) = b.holiday_year_month {
        if !(1..=12).contains(&month) {
            return rule("Choose a month from 1 to 12.");
        }
        sqlx::query("update tenants set holiday_year_month = $2 where id = $1").bind(ctx.tenant_id).bind(month).execute(&mut *tx).await?;
    }
    if let Some(years) = b.retention_years {
        if !(1..=50).contains(&years) {
            return rule("Choose from 1 to 50 years.");
        }
        sqlx::query("update tenants set retention_years = $2 where id = $1").bind(ctx.tenant_id).bind(years).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "retention", None, Some(&json!({"retention_years": years}))).await?;
    }
    if let Some(on) = b.portal_auto_confirm {
        sqlx::query("update tenants set portal_auto_confirm = $2 where id = $1").bind(ctx.tenant_id).bind(on).execute(&mut *tx).await?;
    }
    if let Some(on) = b.balance_branches {
        sqlx::query("update tenants set balance_branches = $2 where id = $1").bind(ctx.tenant_id).bind(on).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "balance branches", None, Some(&json!({"balance_branches": on}))).await?;
    }
    if let Some(days) = &b.working_days {
        if days.is_empty() || days.iter().any(|d| !(1..=7).contains(d)) {
            return rule("Choose at least one working day, from Monday to Sunday.");
        }
        sqlx::query("update tenants set working_days = $2 where id = $1").bind(ctx.tenant_id).bind(days).execute(&mut *tx).await?;
    }
    if let Some(on) = b.timesheet_approval {
        sqlx::query("update tenants set timesheet_approval = $2 where id = $1").bind(ctx.tenant_id).bind(on).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "timesheet approval", None, Some(&json!({"timesheet_approval": on}))).await?;
    }
    if let Some(month) = b.year_start_month {
        if !(1..=12).contains(&month) {
            return rule("Choose a month from 1 to 12.");
        }
        sqlx::query("update tenants set year_start_month = $2 where id = $1").bind(ctx.tenant_id).bind(month).execute(&mut *tx).await?;
    }
    if let Some(owned) = b.ownership_percent {
        if owned <= Decimal::ZERO || owned > Decimal::ONE_HUNDRED {
            return rule("Enter a share above 0 and up to 100.");
        }
        sqlx::query("update tenants set ownership_percent = $2 where id = $1").bind(ctx.tenant_id).bind(owned).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "ownership", None, Some(&json!({"ownership_percent": owned}))).await?;
    }
    if let Some(kind) = &b.kind {
        if kind != "production" && kind != "test" {
            return rule("A company is either production or test.");
        }
        let copy: bool = sqlx::query_scalar("select copied_at is not null from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        if copy && kind == "production" {
            return rule("A copy of another company stays a test company. It holds real customers' details from the day it was copied, and would start sending to them.");
        }
        sqlx::query("update tenants set kind = $2 where id = $1").bind(ctx.tenant_id).bind(kind).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "kind", None, Some(&json!({"kind": kind}))).await?;
    }
    if let Some(theme) = &b.theme {
        crate::themes::choose(&mut tx, ctx.tenant_id, theme).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "theme", None, Some(&json!({"theme": theme}))).await?;
    }
    if let Some(style) = &b.menu_style {
        if !["choice", "tiles", "list"].contains(&style.as_str()) {
            return rule("The menu is either each person's choice, areas as tiles, or every page in one list.");
        }
        sqlx::query("update tenants set menu_style = $2 where id = $1").bind(ctx.tenant_id).bind(style).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "menu", None, Some(&json!({"menu_style": style}))).await?;
    }
    if let Some(hidden) = &b.hidden_modules {
        if let Some(bad) = hidden.iter().find(|h| !crate::meta::MODULES.iter().any(|(k, _)| k == h)) {
            return rule(format!("There is no area called {bad}."));
        }
        // Without this one, nobody could get back to turn the others on.
        if hidden.iter().any(|h| h == "admin") {
            return rule("Administration always stays in the menu.");
        }
        sqlx::query("update tenants set hidden_modules = $2 where id = $1").bind(ctx.tenant_id).bind(hidden).execute(&mut *tx).await?;
        crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "hidden areas", None, Some(&json!({"hidden_modules": hidden}))).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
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
        "select coalesce(jsonb_agg(jsonb_build_object('id', t.id, 'name', t.name, 'kind', t.kind, 'portal', m.party_id is not null)
           order by array_position((select u.company_order from users u where u.id = $1), t.id) nulls last, t.kind = 'test', t.name), '[]'::jsonb)
         from memberships m join tenants t on t.id = m.tenant_id where m.user_id = $1 and m.active and ($2::uuid is null or t.id = $2)",
    )
    .bind(su.user_id)
    .bind(su.sso_tenant)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let own = sqlx::query("select totp_enabled, menu_style, motion from users where id = $1").bind(su.user_id).fetch_one(&state.pool).await?;
    let two_factor: bool = own.get("totp_enabled");
    let mut out = json!({"self_hosted": state.cfg.self_hosted, "id": su.user_id, "name": su.name, "email": su.email, "companies": companies, "tenant": null, "perms": [], "two_factor": two_factor, "menu_style": own.get::<Option<String>, _>("menu_style"), "motion": own.get::<Option<String>, _>("motion"), "sso": su.sso_tenant.is_some(), "must_change_password": su.must_change_password, "can_create_company": crate::tenants::can_create_company(&state, su.user_id, su.sso_tenant).await?});
    if let Some(t) = su.active_tenant {
        let mut tx = db::tenant_tx(&state.pool, t, su.user_id).await?;
        let row = sqlx::query(
            "select t.name, t.kind, t.copied_from_name, t.copied_at, t.ownership_percent, t.base_currency, ks_dp(t.base_currency) as dp, t.plan_code, t.trial_ends_at, t.require_2fa, r.perms, r.name as role, m.party_id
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
                "id": t, "name": r.get::<String,_>("name"), "kind": r.get::<String,_>("kind"), "copied_from": r.get::<Option<String>,_>("copied_from_name"), "copied_at": r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("copied_at"), "base_currency": r.get::<String,_>("base_currency"), "base_decimals": r.get::<i32,_>("dp"),
                "ownership_percent": r.get::<rust_decimal::Decimal,_>("ownership_percent"), "plan": r.get::<String,_>("plan_code"), "require_2fa": r.get::<bool,_>("require_2fa"), "role": r.get::<String,_>("role"),
                "trial_ends_at": r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("trial_ends_at"),
            });
            out["perms"] = json!(r.get::<Vec<String>, _>("perms"));
            out["portal"] = json!(r.get::<Option<Uuid>, _>("party_id").is_some());
        }
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct MenuStyle {
    pub style: Option<String>,
}

/// How this person likes the menu laid out, on every device. A company can still decide for everyone in it.
pub async fn menu_style(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<MenuStyle>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    if b.style.as_deref().is_some_and(|s| s != "tiles" && s != "list") {
        return rule("The menu can show areas as tiles, or every page in one list.");
    }
    sqlx::query("update users set menu_style = $2 where id = $1").bind(su.user_id).bind(&b.style).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Motion {
    pub motion: Option<String>,
}

/// Animations on or off for this person, whatever their company's theme does. Left unset, the theme decides.
pub async fn motion(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Motion>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    if b.motion.as_deref().is_some_and(|s| s != "on" && s != "off") {
        return rule("Animations are either on or off.");
    }
    sqlx::query("update users set motion = $2 where id = $1").bind(su.user_id).bind(&b.motion).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct CompanyOrder {
    pub order: Vec<Uuid>,
}

/// The order someone likes their companies in. Only ever their own, and it can't reveal anything: ids that aren't
/// theirs simply have no effect on what they see.
pub async fn company_order(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<CompanyOrder>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    if b.order.len() > 500 {
        return rule("That is too many companies.");
    }
    sqlx::query("update users set company_order = $2 where id = $1").bind(su.user_id).bind(&b.order).execute(&state.pool).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Switch {
    pub tenant_id: Uuid,
}

pub async fn switch(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<Switch>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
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
    pub kind: Option<String>,
}

pub async fn new_company(State(state): State<AppState>, headers: HeaderMap, Json(b): Json<NewCompany>) -> Result<Json<Value>> {
    ctx::check_origin(&state, &axum::http::Method::POST, &headers)?;
    let su = ctx::session_user(&state, &headers).await?;
    su.need_full_session()?;
    if !crate::tenants::can_create_company(&state, su.user_id, su.sso_tenant).await? {
        return Err(AppError::Forbidden("Your role does not allow starting a new company. Ask an administrator.".into()));
    }
    if b.company.trim().is_empty() {
        return rule("Enter a company name.");
    }
    let kind = b.kind.as_deref().unwrap_or("production");
    if kind != "production" && kind != "test" {
        return rule("A company is either production or test.");
    }
    let mut tx = state.pool.begin().await?;
    let t = seed::create_tenant(&mut tx, su.user_id, b.company.trim(), b.base_currency.as_deref().unwrap_or("GBP")).await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(t.to_string()).execute(&mut *tx).await?;
    sqlx::query("update tenants set kind = $2 where id = $1").bind(t).bind(kind).execute(&mut *tx).await?;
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
    if su.sso_tenant.is_some() {
        return Err(AppError::Forbidden("This is managed by your company's single sign-on.".into()));
    }
    state.limiter.hit(&format!("pw:{}", su.user_id), 10, Duration::from_secs(300))?;
    check_password_rules(&b.new)?;
    if b.new == b.current {
        return rule("Choose a password different from the one you were given.");
    }
    let hash: String = sqlx::query_scalar("select password_hash from users where id = $1").bind(su.user_id).fetch_one(&state.pool).await?;
    if !verify_password(b.current, hash).await {
        return rule("Current password is wrong.");
    }
    let new_hash = hash_password(b.new).await?;
    sqlx::query("update users set password_hash = $1, must_change_password = false where id = $2").bind(new_hash).bind(su.user_id).execute(&state.pool).await?;
    // Nor may a link asked for earlier change it again.
    sqlx::query("update password_resets set used_at = now() where user_id = $1 and used_at is null").bind(su.user_id).execute(&state.pool).await?;
    // Every other session ends: a changed password should lock out whoever had the old one.
    sqlx::query("delete from sessions where user_id = $1 and token_hash <> $2").bind(su.user_id).bind(&su.token_hash).execute(&state.pool).await?;
    record_event(&state, su.user_id, "password_changed", &headers).await;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct NewInvite {
    pub email: String,
    pub role_id: Uuid,
    pub name: Option<String>,
    #[serde(default)]
    pub branch_ids: Vec<Uuid>,
}

pub async fn create_invite(ctx: Ctx, State(state): State<AppState>, Json(b): Json<NewInvite>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let email = b.email.trim().to_lowercase();
    if !valid_email(&email) {
        return rule("Enter a valid email address.");
    }
    let mut tx = ctx.begin(&state).await?;
    // Someone on the company's own domain is set up directly. They only need inviting if they already have an account.
    if crate::identity::holder(&mut tx, &email).await? == Some(ctx.tenant_id) {
        let has_account: bool = sqlx::query_scalar("select exists(select 1 from users where lower(email) = $1)").bind(&email).fetch_one(&mut *tx).await?;
        if !has_account {
            return rule("That address is on your company's domain, so add them as a managed person rather than inviting them.");
        }
    }
    let (used, max): (i64, i32) = sqlx::query_as(
        "select (select count(*) from memberships where active and party_id is null) + (select count(*) from invites where accepted_at is null and expires_at > now() and party_id is null),
                p.max_users from tenants t join plans p on p.code = t.plan_code where t.id = $1",
    )
    .bind(ctx.tenant_id)
    .fetch_one(&mut *tx)
    .await?;
    if used >= max as i64 && !state.cfg.self_hosted {
        return rule(format!("This plan allows {max} users. Upgrade the plan or remove a user first."));
    }
    let token = new_token();
    sqlx::query("insert into invites (email, role_id, token_hash, expires_at, name, branch_ids) values ($1,$2,$3, now() + interval '7 days', $4, $5)")
        .bind(&email)
        .bind(b.role_id)
        .bind(sha256_hex(&token))
        .bind(b.name.as_deref().map(str::trim).filter(|n| !n.is_empty()))
        .bind(&b.branch_ids)
        .execute(&mut *tx)
        .await?;
    crate::gl::audit(&mut tx, &ctx, "invites", None, "create", None, Some(&json!({"email": email}))).await?;
    tx.commit().await?;
    let path = format!("/#/invite/{token}");
    let mut emailed = false;
    let can_mail = crate::mailbox::enabled(&state, ctx.tenant_id).await;
    if let Some(origin) = state.cfg.public_origin.as_ref().filter(|_| can_mail) {
        let body = format!("{} has invited you to Keelson. Use this link within 7 days to join:\n\n{origin}{path}", ctx.user_name);
        match crate::mailbox::send(&state, ctx.tenant_id, "notices", &email, "You are invited to Keelson", body, None).await {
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
    let inv = sqlx::query("select branch_ids, tenant_id, id, email, role_id, party_id, name from invites where token_hash = $1 and accepted_at is null and expires_at > now()")
        .bind(&hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::Rule("This invitation has expired or was already used.".into()))?;
    let tenant: Uuid = inv.get("tenant_id");
    let email: String = inv.get("email");
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.to_string()).execute(&mut *tx).await?;
    let existing = sqlx::query("select id, password_hash, totp_enabled from users where lower(email) = $1").bind(&email).fetch_optional(&mut *tx).await?;
    let mut needs_second_factor = false;
    let user: Uuid = match existing {
        Some(r) => {
            needs_second_factor = r.get("totp_enabled");
            // An existing account proves itself with its own password, so an invite link alone can't take it over.
            if !verify_password(b.password.clone(), r.get("password_hash")).await {
                return rule("This email already has an account. Enter that account's password to join.");
            }
            r.get("id")
        }
        None => {
            check_password_rules(&b.password)?;
            let offered: Option<String> = inv.get("name");
            let name = b.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(offered.as_deref()).ok_or_else(|| AppError::Rule("Enter your name.".into()))?;
            let h = hash_password(b.password.clone()).await?;
            sqlx::query_scalar("insert into users (email, name, password_hash, email_verified_at) values ($1,$2,$3, now()) returning id")
                .bind(&email)
                .bind(name)
                .bind(h)
                .fetch_one(&mut *tx)
                .await?
        }
    };
    sqlx::query("insert into memberships (user_id, role_id, party_id) values ($1,$2,$3) on conflict (tenant_id, user_id) do update set active = true, role_id = excluded.role_id, party_id = excluded.party_id")
        .bind(user)
        .bind(inv.get::<Uuid, _>("role_id"))
        .bind(inv.get::<Option<Uuid>, _>("party_id"))
        .execute(&mut *tx)
        .await?;
    // Limits decided when they were invited are in place from their first moment.
    let member: Uuid = sqlx::query_scalar("select id from memberships where user_id = $1 and tenant_id = $2").bind(user).bind(tenant).fetch_one(&mut *tx).await?;
    let limits: Vec<Uuid> = inv.get("branch_ids");
    for b in &limits {
        sqlx::query("insert into branch_access (membership_id, branch_id) values ($1,$2) on conflict do nothing").bind(member).bind(b).execute(&mut *tx).await?;
    }
    sqlx::query("update invites set accepted_at = now() where id = $1").bind(inv.get::<Uuid, _>("id")).execute(&mut *tx).await?;
    tx.commit().await?;
    // A password alone is not a sign-in for someone with two-factor on, however it arrived.
    if needs_second_factor {
        return Ok(Json(json!({"ok": true, "sign_in": true})).into_response());
    }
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
    let Some(origin) = state.cfg.public_origin.clone() else { return Ok(reply) };
    let user: Option<Uuid> = sqlx::query_scalar("select id from users where lower(email) = $1 and not disabled and password_hash not in ('!sso-only', '!directory')").bind(&email).fetch_optional(&state.pool).await?;
    // Someone who only signs in through their company's provider has no password to reset, or leavers could keep access.
    if let Some(user) = user {
        let token = new_token();
        sqlx::query("insert into password_resets (token_hash, user_id, expires_at) values ($1,$2, now() + interval '1 hour')")
            .bind(sha256_hex(&token))
            .bind(user)
            .execute(&state.pool)
            .await?;
        let body = format!("Use this link within an hour to choose a new Keelson password:\n\n{origin}/#/reset/{token}\n\nIf you did not ask for this, you can ignore this email.");
        // Someone in one company hears from that company's own address, where it has one. With several there is no
        // telling which they mean, so the server's address is used.
        let mut tx = db::user_tx(&state.pool, Some(user)).await?;
        let companies: Vec<Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1 and active order by created_at limit 2").bind(user).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let sent = match companies[..] {
            [only] => crate::mailbox::send(&state, only, "notices", &email, "Reset your Keelson password", body, None).await,
            _ if state.mailer.enabled() => state.mailer.send(&email, "Reset your Keelson password", body).await,
            _ => Ok(()),
        };
        if let Err(e) = sent {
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
    // The reset email reached them, which also proves the address.
    sqlx::query("update users set password_hash = $1, must_change_password = false, email_verified_at = coalesce(email_verified_at, now()) where id = $2").bind(hash).bind(user).execute(&mut *tx).await?;
    // Any other link they were sent stops working, as this one has.
    sqlx::query("update password_resets set used_at = now() where user_id = $1 and used_at is null").bind(user).execute(&mut *tx).await?;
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

#[cfg(test)]
mod tests {
    use super::{hash_password, verify_password, DUMMY_HASH};
    use argon2::password_hash::phc::PasswordHash;

    // Made by argon2 0.5.3, before the 0.6 upgrade: stored hashes must keep verifying.
    const OLD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$BwcHBwcHBwcHBwcHBwcHBw$QtWokZVbIQJlAODo2b15JBLNoZn1gcHDxAmsVx7qNDs";

    #[tokio::test]
    async fn old_and_new_password_hashes_verify() {
        assert!(verify_password("Old-Hash-Still-Works-1".into(), OLD_HASH.into()).await);
        assert!(!verify_password("Old-Hash-Still-Works-2".into(), OLD_HASH.into()).await);
        let h = hash_password("Fresh-Password-9".into()).await.unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert_ne!(h, hash_password("Fresh-Password-9".into()).await.unwrap(), "a fresh salt each time");
        assert!(verify_password("Fresh-Password-9".into(), h.clone()).await);
        assert!(!verify_password("fresh-password-9".into(), h).await);
        // Unknown accounts are checked against this so timing does not reveal them: it must parse.
        assert!(PasswordHash::new(DUMMY_HASH).is_ok());
    }
}
