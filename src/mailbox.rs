//! Sending from a company's own mailboxes: Microsoft 365 or Google after someone signs in to each one once, or any other provider over SMTP.
//! A company can have several, and each kind of email can go from its own. Only what's needed to send is asked for, and everything is stored encrypted.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::ctx::Ctx;
use crate::db;
use crate::error::{AppError, Result, rule};
use crate::gl;
use anyhow::{Context, anyhow, bail};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

const MS_SCOPES: &str = "offline_access https://graph.microsoft.com/Mail.Send https://graph.microsoft.com/User.Read";
const GOOGLE_SCOPES: &str = "openid email https://www.googleapis.com/auth/gmail.send";

struct Urls {
    authorize: String,
    token: String,
    whoami: String,
    send: String,
}

/// The providers' published addresses. Only a test's own configuration can point them anywhere else.
fn urls(st: &AppState, provider: &str, directory: &str) -> Urls {
    if let Some(base) = &st.cfg.mail_api_base {
        return Urls { authorize: format!("{base}/{provider}/authorize"), token: format!("{base}/{provider}/token"), whoami: format!("{base}/{provider}/whoami"), send: format!("{base}/{provider}/send") };
    }
    if provider == "microsoft" {
        Urls {
            authorize: format!("https://login.microsoftonline.com/{directory}/oauth2/v2.0/authorize"),
            token: format!("https://login.microsoftonline.com/{directory}/oauth2/v2.0/token"),
            whoami: "https://graph.microsoft.com/v1.0/me".into(),
            send: "https://graph.microsoft.com/v1.0/me/sendMail".into(),
        }
    } else {
        Urls {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            whoami: "https://openidconnect.googleapis.com/v1/userinfo".into(),
            send: "https://gmail.googleapis.com/gmail/v1/users/me/messages/send".into(),
        }
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).redirect(reqwest::redirect::Policy::none()).build().unwrap_or_default()
}

fn callback_url(st: &AppState) -> Result<String> {
    let base = st.cfg.public_origin.clone().ok_or_else(|| AppError::Rule("Connecting a mailbox needs PUBLIC_ORIGIN to be set on the server.".into()))?;
    Ok(format!("{base}/api/mailbox/callback"))
}

async fn token_request(st: &AppState, provider: &str, directory: &str, form: &[(&str, &str)]) -> std::result::Result<Value, String> {
    let r = http().post(urls(st, provider, directory).token).form(form).send().await.map_err(|_| "The sign-in service could not be reached.".to_string())?;
    let status = r.status();
    let body: Value = r.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    Err(body["error"].as_str().unwrap_or("error").to_string())
}

async fn whoami(st: &AppState, provider: &str, directory: &str, access: &str) -> anyhow::Result<String> {
    let v: Value = http().get(urls(st, provider, directory).whoami).bearer_auth(access).send().await?.error_for_status()?.json().await?;
    let address = if provider == "microsoft" { v["mail"].as_str().or(v["userPrincipalName"].as_str()) } else { v["email"].as_str() };
    address.map(str::to_string).filter(|a| a.contains('@')).ok_or_else(|| anyhow!("no address came back for this account"))
}


pub async fn list(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let accounts: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'name', name, 'provider', provider, 'client_id', client_id, 'directory', directory, 'address', address, 'status', status, 'last_error', last_error, 'connected_at', connected_at, 'is_default', is_default, 'smtp_host', smtp_host, 'smtp_port', smtp_port, 'smtp_user', smtp_user) from mailboxes order by is_default desc, name").fetch_all(&mut *tx).await?;
    let routes: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('task', task, 'mailbox_id', mailbox_id) from email_routes").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let tasks: Vec<Value> = crate::emailing::TASKS.iter().map(|(k, l)| json!({"key": k, "label": l})).collect();
    Ok(Json(json!({"accounts": accounts, "routes": routes, "tasks": tasks, "server_mail": st.mailer.enabled(), "callback_url": st.cfg.public_origin.as_ref().map(|b| format!("{b}/api/mailbox/callback"))})))
}

#[derive(Deserialize)]
pub struct Settings {
    pub name: String,
    pub provider: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub directory: Option<String>,
    pub address: Option<String>,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<i32>,
    pub smtp_user: Option<String>,
    pub smtp_password: Option<String>,
}

fn encrypt(st: &AppState, s: &str) -> Result<String> {
    st.vault.encrypt(s).map_err(|_| AppError::Rule("Set ENCRYPTION_KEY on the server to keep this secret.".into()))
}

fn clean(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Saves an account. Sign-in details can be left blank when editing to keep what's there.
async fn save(ctx: &Ctx, st: &AppState, id: Option<Uuid>, b: &Settings) -> Result<Uuid> {
    ctx.need("admin.write")?;
    let name = b.name.trim();
    if name.is_empty() {
        return rule("Name this account, such as Invoices.");
    }
    if !matches!(b.provider.as_str(), "microsoft" | "google" | "smtp") {
        return rule("Choose Microsoft 365, Google or SMTP.");
    }
    let directory = clean(&b.directory).unwrap_or_else(|| "organizations".to_string());
    // It becomes part of the sign-in address, so nothing else gets through.
    if !directory.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
        return rule("The directory is a tenant ID, a domain, or organizations.");
    }
    let secret = clean(&b.client_secret).map(|s| encrypt(st, &s)).transpose()?;
    let password = clean(&b.smtp_password).map(|s| encrypt(st, &s)).transpose()?;
    let mut tx = ctx.begin(st).await?;
    let had = match id {
        Some(i) => Some(sqlx::query("select provider, client_id, smtp_host, address, client_secret_enc, smtp_password_enc from mailboxes where id = $1 for update").bind(i).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?),
        None => None,
    };
    let smtp = b.provider == "smtp";
    let address = clean(&b.address);
    if smtp {
        let Some(a) = &address else { return rule("Enter the address mail comes from.") };
        if !a.contains('@') {
            return rule("Enter a valid email address.");
        }
        if clean(&b.smtp_host).is_none() {
            return rule("Enter the mail server's name.");
        }
        if password.is_none() && had.as_ref().is_none_or(|h| h.get::<Option<String>, _>("smtp_password_enc").is_none()) {
            return rule("Enter the password for this mailbox.");
        }
        // The saved password belongs to the server it was given for, and must not be handed to another.
        let moved = had.as_ref().is_some_and(|h| h.get::<Option<String>, _>("smtp_host").unwrap_or_default().to_lowercase() != clean(&b.smtp_host).unwrap_or_default().to_lowercase());
        if password.is_none() && moved {
            return rule("Enter the password again, as the mail server has changed.");
        }
    } else {
        if clean(&b.client_id).is_none() {
            return rule("Enter the client ID from your app registration.");
        }
        if secret.is_none() && had.as_ref().is_none_or(|h| h.get::<Option<String>, _>("client_secret_enc").is_none() || h.get::<String, _>("provider") != b.provider || h.get::<Option<String>, _>("client_id") != clean(&b.client_id)) {
            return rule("Enter the client secret from your app registration.");
        }
    }
    // Tokens belong to the app that got them, and to the mailbox they were signed in for.
    let changed = had.as_ref().is_some_and(|h| h.get::<String, _>("provider") != b.provider || (!smtp && h.get::<Option<String>, _>("client_id") != clean(&b.client_id)));
    let saved: Uuid = sqlx::query_scalar(
        "insert into mailboxes (id, name, provider, client_id, client_secret_enc, directory, address, smtp_host, smtp_port, smtp_user, smtp_password_enc, status, is_default)
         values (coalesce($1, gen_random_uuid()), $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, not exists (select 1 from mailboxes))
         on conflict (tenant_id, id) do update set name = $2, provider = $3, client_id = $4, client_secret_enc = coalesce($5, mailboxes.client_secret_enc), directory = $6,
           address = case when $3 = 'smtp' then $7 else mailboxes.address end, smtp_host = $8, smtp_port = $9, smtp_user = $10, smtp_password_enc = coalesce($11, mailboxes.smtp_password_enc),
           status = case when $3 = 'smtp' then 'connected' else mailboxes.status end, version = mailboxes.version + 1
         returning id",
    )
    .bind(id)
    .bind(name)
    .bind(&b.provider)
    .bind(clean(&b.client_id).filter(|_| !smtp))
    .bind(secret.filter(|_| !smtp))
    .bind(&directory)
    .bind(address.as_deref().filter(|_| smtp))
    .bind(clean(&b.smtp_host).filter(|_| smtp))
    .bind(b.smtp_port.filter(|_| smtp))
    .bind(clean(&b.smtp_user).filter(|_| smtp))
    .bind(password.filter(|_| smtp))
    .bind(if smtp { "connected" } else { "not_connected" })
    .fetch_one(&mut *tx)
    .await?;
    if changed {
        sqlx::query("update mailboxes set address = case when provider = 'smtp' then address end, refresh_token_enc = null, access_token_enc = null, access_expires_at = null, status = case when provider = 'smtp' then 'connected' else 'not_connected' end, connected_at = null where id = $1").bind(saved).execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, ctx, "mailboxes", Some(saved), "settings", None, Some(&json!({"name": name, "provider": b.provider}))).await?;
    tx.commit().await?;
    Ok(saved)
}

pub async fn create(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    let id = save(&ctx, &st, None, &b).await?;
    Ok(Json(json!({"id": id})))
}

pub async fn update(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    save(&ctx, &st, Some(id), &b).await?;
    Ok(Json(json!({"id": id})))
}

pub async fn connect(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let redirect = callback_url(&st)?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select provider, client_id, directory from mailboxes where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    if provider == "smtp" {
        return rule("An SMTP account doesn't need signing in to.");
    }
    let (state, verifier) = (new_token(), new_token());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let stored = encrypt(&st, &verifier)?;
    sqlx::query("update mailboxes set oauth_state_hash = $2, oauth_verifier_enc = $3, oauth_expires_at = now() + interval '10 minutes', last_error = null where id = $1").bind(id).bind(sha256_hex(&state)).bind(stored).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut url = reqwest::Url::parse(&urls(&st, &provider, &directory).authorize).map_err(|e| AppError::Internal(e.into()))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", row.get::<Option<&str>, _>("client_id").unwrap_or("")).append_pair("response_type", "code").append_pair("redirect_uri", &redirect).append_pair("state", &state).append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256");
        if provider == "microsoft" {
            q.append_pair("scope", MS_SCOPES).append_pair("response_mode", "query").append_pair("prompt", "select_account");
        } else {
            // Without these, Google gives no lasting access, or only the first time.
            q.append_pair("scope", GOOGLE_SCOPES).append_pair("access_type", "offline").append_pair("prompt", "consent select_account");
        }
    }
    Ok(Json(json!({"url": url.to_string()})))
}

/// Where someone lands after signing in to the mailbox. Whatever happens they go back to the same screen, which says how it went.
pub async fn callback(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    ctx.need("admin.write")?;
    let back = Redirect::to("/#/email-accounts").into_response();
    let mut tx = ctx.begin(&st).await?;
    let given = q.get("state").map(|s| sha256_hex(s)).unwrap_or_default();
    let Some(row) = sqlx::query("select id, provider, client_id, client_secret_enc, directory, oauth_verifier_enc, oauth_expires_at > now() as fresh from mailboxes where oauth_state_hash = $1 for update").bind(&given).fetch_optional(&mut *tx).await? else {
        return rule("That sign-in has expired or wasn't started from here. Connect the mailbox again.");
    };
    if !row.get::<Option<bool>, _>("fresh").unwrap_or(false) {
        return rule("That sign-in has expired or wasn't started from here. Connect the mailbox again.");
    }
    let id: Uuid = row.get("id");
    sqlx::query("update mailboxes set oauth_state_hash = null, oauth_verifier_enc = null, oauth_expires_at = null where id = $1").bind(id).execute(&mut *tx).await?;
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    let outcome: anyhow::Result<(String, String, String, i64)> = async {
        if let Some(e) = q.get("error") {
            bail!("The sign-in was not completed: {e}.");
        }
        let code = q.get("code").context("The sign-in came back without a code.")?;
        let secret = st.vault.decrypt(&row.get::<Option<String>, _>("client_secret_enc").unwrap_or_default()).context("The client secret can't be read.")?;
        let verifier = st.vault.decrypt(&row.get::<Option<String>, _>("oauth_verifier_enc").unwrap_or_default()).context("The sign-in can't be finished.")?;
        let redirect = callback_url(&st).map_err(|e| anyhow!("{e}"))?;
        let client: String = row.get::<Option<String>, _>("client_id").unwrap_or_default();
        let t = token_request(&st, &provider, &directory, &[("grant_type", "authorization_code"), ("client_id", &client), ("client_secret", &secret), ("code", code), ("redirect_uri", &redirect), ("code_verifier", &verifier)]).await.map_err(|e| anyhow!("The sign-in was refused: {e}."))?;
        let access = t["access_token"].as_str().context("No access came back.")?.to_string();
        let refresh = t["refresh_token"].as_str().context("No lasting access came back, so sending would stop within the hour.")?.to_string();
        let address = whoami(&st, &provider, &directory, &access).await.context("The mailbox's address could not be found")?;
        Ok((address, access, refresh, t["expires_in"].as_i64().unwrap_or(3000)))
    }
    .await;
    match outcome {
        Ok((address, access, refresh, seconds)) => {
            sqlx::query("update mailboxes set address = $2, access_token_enc = $3, refresh_token_enc = $4, access_expires_at = now() + make_interval(secs => $5), status = 'connected', connected_at = now(), last_error = null where id = $1")
                .bind(id)
                .bind(&address)
                .bind(encrypt(&st, &access)?)
                .bind(encrypt(&st, &refresh)?)
                .bind(seconds as f64)
                .execute(&mut *tx)
                .await?;
            gl::audit(&mut tx, &ctx, "mailboxes", Some(id), "connected", None, Some(&json!({"address": address}))).await?;
        }
        Err(e) => {
            sqlx::query("update mailboxes set last_error = $2 where id = $1").bind(id).bind(format!("{e:#}").chars().take(500).collect::<String>()).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(back)
}

/// Removing an account sends what went from it back to the default. If it was the default, another connected account takes over.
pub async fn remove(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let n = sqlx::query("delete from mailboxes where id = $1").bind(id).execute(&mut *tx).await?.rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    let has_default: bool = sqlx::query_scalar("select exists(select 1 from mailboxes where is_default)").fetch_one(&mut *tx).await?;
    if !has_default {
        sqlx::query("update mailboxes set is_default = true where id = (select id from mailboxes order by (status = 'connected') desc, name limit 1)").execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "mailboxes", Some(id), "removed", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn make_default(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let known: bool = sqlx::query_scalar("select exists(select 1 from mailboxes where id = $1)").bind(id).fetch_one(&mut *tx).await?;
    if !known {
        return Err(AppError::NotFound);
    }
    sqlx::query("update mailboxes set is_default = false where is_default").execute(&mut *tx).await?;
    sqlx::query("update mailboxes set is_default = true where id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct Route {
    pub task: String,
    pub mailbox_id: Option<Uuid>,
}

/// Which account a kind of email goes from. Blank means the default.
pub async fn set_route(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Route>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if !crate::emailing::TASKS.iter().any(|(k, _)| *k == b.task) {
        return rule("Choose a kind of email from the list.");
    }
    let mut tx = ctx.begin(&st).await?;
    match b.mailbox_id {
        Some(m) => {
            let known: bool = sqlx::query_scalar("select exists(select 1 from mailboxes where id = $1)").bind(m).fetch_one(&mut *tx).await?;
            if !known {
                return rule("Choose one of this company's accounts.");
            }
            sqlx::query("insert into email_routes (task, mailbox_id) values ($1,$2) on conflict (tenant_id, task) do update set mailbox_id = $2").bind(&b.task).bind(m).execute(&mut *tx).await?;
        }
        None => {
            sqlx::query("delete from email_routes where task = $1").bind(&b.task).execute(&mut *tx).await?;
        }
    }
    gl::audit(&mut tx, &ctx, "email_routes", None, "route", None, Some(&json!({"task": b.task, "mailbox_id": b.mailbox_id}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct TestMail {
    pub to: String,
}

pub async fn test(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<TestMail>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let known: bool = sqlx::query_scalar("select exists(select 1 from mailboxes where id = $1)").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    if !known {
        return Err(AppError::NotFound);
    }
    let body = "This account is connected and can send.".to_string();
    send_from(&st, ctx.tenant_id, id, "notices", &b.to, "Test from Keelson", body.into(), None).await.map_err(|e| AppError::Rule(format!("{e:#}")))?;
    Ok(Json(json!({"ok": true})))
}

/// Whether a company can send mail, through a mailbox of its own or the server's. One that needs attention still counts,
/// so sending fails out loud rather than the screen pretending email isn't set up.
pub async fn enabled(st: &AppState, tenant: Uuid) -> bool {
    let own = async {
        let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.ok()?;
        sqlx::query_scalar::<_, bool>("select exists(select 1 from mailboxes where status <> 'not_connected')").fetch_one(&mut *tx).await.ok()
    };
    own.await.unwrap_or(false) || st.mailer.enabled()
}

struct Sender {
    provider: String,
    directory: String,
    address: String,
    access: String,
}

async fn sender(st: &AppState, tenant: Uuid, id: Uuid, refresh_anyway: bool) -> anyhow::Result<Sender> {
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let row = sqlx::query("select name, provider, directory, client_id, client_secret_enc, address, refresh_token_enc, access_token_enc, status, coalesce(access_expires_at > now() + interval '1 minute', false) as fresh from mailboxes where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let name: String = row.get("name");
    match row.get::<String, _>("status").as_str() {
        "not_connected" => bail!("The {name} email account hasn't been connected yet, under Email accounts."),
        "needs_reconnecting" => bail!("The {name} email account needs connecting again, under Email accounts."),
        _ => {}
    }
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    let address: String = row.get::<Option<String>, _>("address").unwrap_or_default();
    if row.get::<bool, _>("fresh") && !refresh_anyway {
        let access = st.vault.decrypt(&row.get::<Option<String>, _>("access_token_enc").unwrap_or_default()).context("the stored access can't be read")?;
        return Ok(Sender { provider, directory, address, access });
    }
    let secret = st.vault.decrypt(&row.get::<Option<String>, _>("client_secret_enc").unwrap_or_default()).context("the client secret can't be read")?;
    let refresh = st.vault.decrypt(&row.get::<Option<String>, _>("refresh_token_enc").unwrap_or_default()).context("the stored access can't be read")?;
    let client: String = row.get::<Option<String>, _>("client_id").unwrap_or_default();
    let got = token_request(st, &provider, &directory, &[("grant_type", "refresh_token"), ("client_id", &client), ("client_secret", &secret), ("refresh_token", &refresh)]).await;
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let t = match got {
        Ok(t) => t,
        Err(e) if e == "invalid_grant" || e == "interaction_required" || e == "consent_required" => {
            sqlx::query("update mailboxes set status = 'needs_reconnecting', access_token_enc = null, access_expires_at = null, last_error = 'The mailbox stopped allowing access. Connect it again.' where id = $1").bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            bail!("The {name} email account needs connecting again, under Email accounts.");
        }
        Err(e) => bail!("The mailbox's sign-in service refused: {e}."),
    };
    let access = t["access_token"].as_str().context("no access came back")?.to_string();
    // A new refresh token replaces the old one where one is given. Google doesn't always give one.
    let new_refresh = t["refresh_token"].as_str().map(|r| st.vault.encrypt(r)).transpose()?;
    sqlx::query("update mailboxes set access_token_enc = $2, access_expires_at = now() + make_interval(secs => $3), refresh_token_enc = coalesce($4, refresh_token_enc) where id = $1")
        .bind(id)
        .bind(st.vault.encrypt(&access)?)
        .bind(t["expires_in"].as_i64().unwrap_or(3000) as f64)
        .bind(new_refresh)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Sender { provider, directory, address, access })
}

pub fn graph_body(to: &str, subject: &str, body: &str, page: Option<&crate::mail::Page>, attachment: Option<&(String, Vec<u8>)>) -> Value {
    // Graph takes one body, not both: the page when emails are formatted, otherwise the text.
    let mut message = json!({"subject": subject, "body": {"contentType": if page.is_some() { "HTML" } else { "Text" }, "content": page.map_or(body, |p| p.html.as_str())}, "toRecipients": [{"emailAddress": {"address": to}}]});
    let mut files = vec![];
    if let Some(jpeg) = page.and_then(|p| p.logo.as_ref()) {
        files.push(json!({"@odata.type": "#microsoft.graph.fileAttachment", "name": "logo.jpg", "contentType": "image/jpeg", "contentBytes": STANDARD.encode(jpeg), "contentId": crate::mail::LOGO_ID, "isInline": true}));
    }
    if let Some((name, bytes)) = attachment {
        files.push(json!({"@odata.type": "#microsoft.graph.fileAttachment", "name": name, "contentType": mime_guess::from_path(name).first_or_octet_stream().essence_str(), "contentBytes": STANDARD.encode(bytes)}));
    }
    if !files.is_empty() {
        message["attachments"] = Value::Array(files);
    }
    json!({"message": message})
}

async fn deliver(st: &AppState, s: &Sender, to: &str, subject: &str, body: &str, html: Option<&crate::mail::Page>, attachment: Option<&(String, Vec<u8>)>) -> anyhow::Result<reqwest::Response> {
    let req = http().post(urls(st, &s.provider, &s.directory).send).bearer_auth(&s.access);
    let req = if s.provider == "microsoft" {
        req.json(&graph_body(to, subject, body, html, attachment))
    } else {
        let from = s.address.parse().context("the mailbox's address")?;
        let msg = crate::mail::build(from, to, subject, body.to_string(), html.cloned(), attachment.cloned())?;
        req.json(&json!({"raw": URL_SAFE.encode(msg.formatted())}))
    };
    req.send().await.context("the mail service could not be reached")
}

/// Over SMTP to the company's own server. It's an address someone typed, so it has to be a public one, and encryption isn't optional.
#[allow(clippy::too_many_arguments)]
async fn send_smtp(st: &AppState, tenant: Uuid, id: Uuid, to: &str, subject: &str, body: String, html: Option<crate::mail::Page>, attachment: Option<(String, Vec<u8>)>) -> anyhow::Result<String> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::transport::smtp::client::{Tls, TlsParameters};
    use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let row = sqlx::query("select address, smtp_host, smtp_port, smtp_user, smtp_password_enc from mailboxes where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let address: String = row.get::<Option<String>, _>("address").context("no address is set")?;
    let host: String = row.get::<Option<String>, _>("smtp_host").context("no mail server is set")?;
    let port = row.get::<Option<i32>, _>("smtp_port").unwrap_or(587) as u16;
    let found: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), port)).await.context("the mail server's name can't be found")?.collect();
    if !st.cfg.allow_private_urls && found.iter().any(|a| !crate::net::is_public_ip(a.ip())) {
        bail!("That mail server isn't on the public internet.");
    }
    let ip = found.first().context("the mail server's name can't be found")?.ip().to_string();
    let msg = crate::mail::build(address.parse().context("the mailbox's address")?, to, subject, body, html, attachment)?;
    let password = st.vault.decrypt(&row.get::<Option<String>, _>("smtp_password_enc").unwrap_or_default()).context("the password can't be read")?;
    let user = row.get::<Option<String>, _>("smtp_user").unwrap_or_else(|| address.clone());
    // Connects to the address that was checked, while still proving the server is who it says it is.
    let tls = if st.cfg.mail_api_base.is_some() {
        Tls::None
    } else {
        let p = TlsParameters::new(host.clone()).context("the mail server's name isn't usable")?;
        if port == 465 { Tls::Wrapper(p) } else { Tls::Required(p) }
    };
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(ip).port(port).tls(tls).credentials(Credentials::new(user, password)).timeout(Some(Duration::from_secs(30))).build();
    transport.send(msg).await.context("the mail server refused this")?;
    Ok(address)
}

async fn log(st: &AppState, tenant: Uuid, task: &str, from: Option<&str>, to: &str, subject: &str, error: Option<String>) {
    let Ok(mut tx) = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await else { return };
    let done = sqlx::query("insert into email_log (task, from_address, to_address, subject, status, error) values ($1,$2,$3,$4,$5,$6)").bind(task).bind(from).bind(to).bind(subject).bind(if error.is_some() { "failed" } else { "sent" }).bind(error.map(|e| e.chars().take(500).collect::<String>())).execute(&mut *tx).await;
    if done.is_ok() {
        let _ = tx.commit().await;
    }
}

/// The account for this kind of email: the one chosen for it, or the default. None means the company has none of its own in use.
async fn account_for(st: &AppState, tenant: Uuid, task: &str) -> anyhow::Result<Option<Uuid>> {
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let chosen: Option<Uuid> = sqlx::query_scalar("select mailbox_id from email_routes where task = $1").bind(task).fetch_optional(&mut *tx).await?;
    if chosen.is_some() {
        return Ok(chosen);
    }
    Ok(sqlx::query_scalar("select id from mailboxes where is_default and status <> 'not_connected'").fetch_optional(&mut *tx).await?)
}

/// Sends from the account for this kind of email, or the server's if the company has none. An account that can't send is an error:
/// quietly using another address could put a company's invoices in the wrong hands or the customer's spam folder.
/// What to tell someone when a message didn't go: a test company says so, and anything else stays general.
pub fn refusal(e: &anyhow::Error) -> String {
    if e.to_string() == crate::tenants::NOT_SENT { crate::tenants::NOT_SENT.to_string() } else { "The mail server did not accept this message. Check the address and try again.".to_string() }
}

/// The message laid out as a page, unless it is one to send as plain text. Each template says which it is.
async fn formatted(st: &AppState, tenant: Uuid, body: &crate::mail::Body) -> anyhow::Result<Option<crate::mail::Page>> {
    let Some(inner) = body.inner() else { return Ok(None) };
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let (name, logo): (String, Option<Vec<u8>>) = sqlx::query_as("select name, logo_jpeg from tenants where id = $1").bind(tenant).fetch_one(&mut *tx).await?;
    Ok(Some(crate::mail::Page { html: crate::mail::page_of(&inner, &name, logo.is_some()), logo }))
}

pub async fn send(st: &AppState, tenant: Uuid, task: &str, to: &str, subject: &str, body: impl Into<crate::mail::Body>, attachment: Option<(String, Vec<u8>)>) -> anyhow::Result<()> {
    let body: crate::mail::Body = body.into();
    // Invitations and password resets are for the people using the company. Everything else would reach customers
    // and suppliers, who must never hear from a test company.
    if task != "notices" && crate::tenants::is_test(st, tenant).await {
        log(st, tenant, task, None, to, subject, Some(crate::tenants::NOT_SENT.to_string())).await;
        anyhow::bail!(crate::tenants::NOT_SENT);
    }
    match account_for(st, tenant, task).await? {
        Some(id) => send_from(st, tenant, id, task, to, subject, body, attachment).await,
        None => {
            let html = formatted(st, tenant, &body).await?;
            let sent = st.mailer.send_with(to, subject, body.text, html, attachment).await;
            log(st, tenant, task, None, to, subject, sent.as_ref().err().map(|e| format!("{e:#}"))).await;
            sent
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_from(st: &AppState, tenant: Uuid, id: Uuid, task: &str, to: &str, subject: &str, body: crate::mail::Body, attachment: Option<(String, Vec<u8>)>) -> anyhow::Result<()> {
    let outcome = send_through(st, tenant, id, to, subject, body, attachment).await;
    let from = {
        let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
        sqlx::query_scalar::<_, Option<String>>("select address from mailboxes where id = $1").bind(id).fetch_optional(&mut *tx).await?.flatten()
    };
    log(st, tenant, task, from.as_deref(), to, subject, outcome.as_ref().err().map(|e| format!("{e:#}"))).await;
    if let Err(e) = &outcome {
        let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|x| anyhow!("{x}"))?;
        sqlx::query("update mailboxes set last_error = $2 where id = $1").bind(id).bind(format!("{e:#}").chars().take(500).collect::<String>()).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    outcome
}

async fn send_through(st: &AppState, tenant: Uuid, id: Uuid, to: &str, subject: &str, body: crate::mail::Body, attachment: Option<(String, Vec<u8>)>) -> anyhow::Result<()> {
    let provider: String = {
        let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
        sqlx::query_scalar("select provider from mailboxes where id = $1").bind(id).fetch_one(&mut *tx).await?
    };
    let html = formatted(st, tenant, &body).await?;
    let body = body.text;
    if provider == "smtp" {
        send_smtp(st, tenant, id, to, subject, body, html, attachment).await?;
        return Ok(());
    }
    let s = sender(st, tenant, id, false).await?;
    let mut r = deliver(st, &s, to, subject, &body, html.as_ref(), attachment.as_ref()).await?;
    // Access can be withdrawn before its time is up. Getting fresh access once settles whether that's all it was.
    if r.status() == reqwest::StatusCode::UNAUTHORIZED {
        let again = sender(st, tenant, id, true).await?;
        r = deliver(st, &again, to, subject, &body, html.as_ref(), attachment.as_ref()).await?;
    }
    if r.status().is_success() {
        return Ok(());
    }
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    let why = v["error"]["message"].as_str().unwrap_or("").chars().take(300).collect::<String>();
    bail!("The company mailbox wouldn't send this: {status} {why}");
}
