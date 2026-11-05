//! Sending from a company's own mailbox through Microsoft 365 or Google, after someone signs in to that mailbox once.
//! Only what's needed to send is asked for, and tokens are stored encrypted.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::ctx::Ctx;
use crate::db;
use crate::error::{AppError, Result, rule};
use crate::gl;
use anyhow::{Context, anyhow, bail};
use axum::Json;
use axum::extract::{Query, State};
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

pub async fn get_settings(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row: Option<Value> = sqlx::query_scalar("select jsonb_build_object('provider', provider, 'client_id', client_id, 'directory', directory, 'address', address, 'status', status, 'last_error', last_error, 'connected_at', connected_at) from mailboxes").fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"mailbox": row, "callback_url": st.cfg.public_origin.as_ref().map(|b| format!("{b}/api/mailbox/callback"))})))
}

#[derive(Deserialize)]
pub struct Settings {
    pub provider: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub directory: Option<String>,
}

pub async fn put_settings(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if !matches!(b.provider.as_str(), "microsoft" | "google") {
        return rule("Choose Microsoft 365 or Google.");
    }
    if b.client_id.trim().is_empty() {
        return rule("Enter the client ID from your app registration.");
    }
    let directory = b.directory.as_deref().map(str::trim).filter(|d| !d.is_empty()).unwrap_or("organizations").to_string();
    // It becomes part of the sign-in address, so nothing else gets through.
    if !directory.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
        return rule("The directory is a tenant ID, a domain, or organizations.");
    }
    let secret = b.client_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| st.vault.encrypt(s)).transpose().map_err(|_| AppError::Rule("Set ENCRYPTION_KEY on the server to keep this secret.".into()))?;
    let mut tx = ctx.begin(&st).await?;
    let had: Option<(String, String)> = sqlx::query_as("select provider, client_id from mailboxes").fetch_optional(&mut *tx).await?;
    let same = had.as_ref().is_some_and(|(p, c)| *p == b.provider && *c == b.client_id.trim());
    if had.is_none() && secret.is_none() {
        return rule("Enter the client secret from your app registration.");
    }
    if had.is_some() && !same && secret.is_none() {
        return rule("A different app needs its own client secret.");
    }
    sqlx::query(
        "insert into mailboxes (provider, client_id, client_secret_enc, directory) values ($1,$2,coalesce($3,''),$4)
         on conflict (tenant_id) do update set provider = $1, client_id = $2, directory = $4, client_secret_enc = coalesce($3, mailboxes.client_secret_enc)",
    )
    .bind(&b.provider)
    .bind(b.client_id.trim())
    .bind(&secret)
    .bind(&directory)
    .execute(&mut *tx)
    .await?;
    // Tokens belong to the app that got them.
    if !same {
        sqlx::query("update mailboxes set address = null, refresh_token_enc = null, access_token_enc = null, access_expires_at = null, status = 'not_connected', connected_at = null").execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "mailboxes", Some(ctx.tenant_id), "settings", None, Some(&json!({"provider": b.provider, "client_id": b.client_id}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn connect(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let redirect = callback_url(&st)?;
    let mut tx = ctx.begin(&st).await?;
    let Some(row) = sqlx::query("select provider, client_id, directory from mailboxes").fetch_optional(&mut *tx).await? else {
        return rule("Save the app details first.");
    };
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    let (state, verifier) = (new_token(), new_token());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let stored = st.vault.encrypt(&verifier).map_err(|_| AppError::Rule("Set ENCRYPTION_KEY on the server first.".into()))?;
    sqlx::query("update mailboxes set oauth_state_hash = $1, oauth_verifier_enc = $2, oauth_expires_at = now() + interval '10 minutes', last_error = null").bind(sha256_hex(&state)).bind(stored).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut url = reqwest::Url::parse(&urls(&st, &provider, &directory).authorize).map_err(|e| AppError::Internal(e.into()))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", row.get("client_id")).append_pair("response_type", "code").append_pair("redirect_uri", &redirect).append_pair("state", &state).append_pair("code_challenge", &challenge).append_pair("code_challenge_method", "S256");
        if provider == "microsoft" {
            q.append_pair("scope", MS_SCOPES).append_pair("response_mode", "query").append_pair("prompt", "select_account");
        } else {
            // Without these, Google gives no lasting access, or only the first time.
            q.append_pair("scope", GOOGLE_SCOPES).append_pair("access_type", "offline").append_pair("prompt", "consent select_account");
        }
    }
    Ok(Json(json!({"url": url.to_string()})))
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

/// Where someone lands after signing in to the mailbox. Whatever happens they go back to the same screen, which says how it went.
pub async fn callback(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    ctx.need("admin.write")?;
    let back = Redirect::to("/#/settings").into_response();
    let mut tx = ctx.begin(&st).await?;
    let Some(row) = sqlx::query("select provider, client_id, client_secret_enc, directory, oauth_verifier_enc, oauth_state_hash, oauth_expires_at > now() as fresh from mailboxes for update").fetch_optional(&mut *tx).await? else {
        return rule("No mailbox is being connected.");
    };
    let given = q.get("state").map(|s| sha256_hex(s)).unwrap_or_default();
    if row.get::<Option<String>, _>("oauth_state_hash").as_deref() != Some(given.as_str()) || !row.get::<Option<bool>, _>("fresh").unwrap_or(false) {
        return rule("That sign-in has expired or wasn't started from here. Connect the mailbox again.");
    }
    sqlx::query("update mailboxes set oauth_state_hash = null, oauth_verifier_enc = null, oauth_expires_at = null").execute(&mut *tx).await?;
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    let outcome: anyhow::Result<(String, String, String, i64)> = async {
        if let Some(e) = q.get("error") {
            bail!("The sign-in was not completed: {e}.");
        }
        let code = q.get("code").context("The sign-in came back without a code.")?;
        let secret = st.vault.decrypt(row.get("client_secret_enc")).context("The client secret can't be read.")?;
        let verifier = st.vault.decrypt(&row.get::<Option<String>, _>("oauth_verifier_enc").unwrap_or_default()).context("The sign-in can't be finished.")?;
        let redirect = callback_url(&st).map_err(|e| anyhow!("{e}"))?;
        let client: String = row.get("client_id");
        let t = token_request(&st, &provider, &directory, &[("grant_type", "authorization_code"), ("client_id", &client), ("client_secret", &secret), ("code", code), ("redirect_uri", &redirect), ("code_verifier", &verifier)]).await.map_err(|e| anyhow!("The sign-in was refused: {e}."))?;
        let access = t["access_token"].as_str().context("No access came back.")?.to_string();
        let refresh = t["refresh_token"].as_str().context("No lasting access came back, so sending would stop within the hour.")?.to_string();
        let address = whoami(&st, &provider, &directory, &access).await.context("The mailbox's address could not be found")?;
        Ok((address, access, refresh, t["expires_in"].as_i64().unwrap_or(3000)))
    }
    .await;
    match outcome {
        Ok((address, access, refresh, seconds)) => {
            let enc = |s: &str| st.vault.encrypt(s).map_err(|_| AppError::Rule("Set ENCRYPTION_KEY on the server first.".into()));
            sqlx::query("update mailboxes set address = $1, access_token_enc = $2, refresh_token_enc = $3, access_expires_at = now() + make_interval(secs => $4), status = 'connected', connected_at = now(), last_error = null")
                .bind(&address)
                .bind(enc(&access)?)
                .bind(enc(&refresh)?)
                .bind(seconds as f64)
                .execute(&mut *tx)
                .await?;
            gl::audit(&mut tx, &ctx, "mailboxes", Some(ctx.tenant_id), "connected", None, Some(&json!({"address": address}))).await?;
        }
        Err(e) => {
            sqlx::query("update mailboxes set last_error = $1").bind(format!("{e:#}").chars().take(500).collect::<String>()).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(back)
}

pub async fn disconnect(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from mailboxes").execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "mailboxes", Some(ctx.tenant_id), "disconnected", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct TestMail {
    pub to: String,
}

pub async fn test(ctx: Ctx, State(st): State<AppState>, Json(b): Json<TestMail>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    send(&st, ctx.tenant_id, &b.to, "Test from Keelson", "This mailbox is connected and can send.".to_string(), None).await.map_err(|e| AppError::Rule(format!("{e:#}")))?;
    Ok(Json(json!({"ok": true})))
}

/// Whether a company can send mail, through its own mailbox or the server's. A mailbox that needs attention still counts,
/// so sending fails out loud rather than the screen pretending email isn't set up.
pub async fn enabled(st: &AppState, tenant: Uuid) -> bool {
    let own = async {
        let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.ok()?;
        sqlx::query_scalar::<_, bool>("select status <> 'not_connected' from mailboxes").fetch_optional(&mut *tx).await.ok()?
    };
    own.await.unwrap_or(false) || st.mailer.enabled()
}

struct Sender {
    provider: String,
    directory: String,
    address: String,
    access: String,
}

async fn sender(st: &AppState, tenant: Uuid, refresh_anyway: bool) -> anyhow::Result<Option<Sender>> {
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let row = sqlx::query("select provider, directory, client_id, client_secret_enc, address, refresh_token_enc, access_token_enc, status, coalesce(access_expires_at > now() + interval '1 minute', false) as fresh from mailboxes").fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let Some(row) = row else { return Ok(None) };
    match row.get::<String, _>("status").as_str() {
        "not_connected" => return Ok(None),
        "needs_reconnecting" => bail!("The company mailbox needs connecting again, under Administration."),
        _ => {}
    }
    let (provider, directory): (String, String) = (row.get("provider"), row.get("directory"));
    let address: String = row.get::<Option<String>, _>("address").unwrap_or_default();
    if row.get::<bool, _>("fresh") && !refresh_anyway {
        let access = st.vault.decrypt(&row.get::<Option<String>, _>("access_token_enc").unwrap_or_default()).context("the stored access can't be read")?;
        return Ok(Some(Sender { provider, directory, address, access }));
    }
    let secret = st.vault.decrypt(row.get("client_secret_enc")).context("the client secret can't be read")?;
    let refresh = st.vault.decrypt(&row.get::<Option<String>, _>("refresh_token_enc").unwrap_or_default()).context("the stored access can't be read")?;
    let client: String = row.get("client_id");
    let got = token_request(st, &provider, &directory, &[("grant_type", "refresh_token"), ("client_id", &client), ("client_secret", &secret), ("refresh_token", &refresh)]).await;
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    let t = match got {
        Ok(t) => t,
        Err(e) if e == "invalid_grant" || e == "interaction_required" || e == "consent_required" => {
            sqlx::query("update mailboxes set status = 'needs_reconnecting', access_token_enc = null, access_expires_at = null, last_error = 'The mailbox stopped allowing access. Connect it again.'").execute(&mut *tx).await?;
            tx.commit().await?;
            bail!("The company mailbox needs connecting again, under Administration.");
        }
        Err(e) => bail!("The mailbox's sign-in service refused: {e}."),
    };
    let access = t["access_token"].as_str().context("no access came back")?.to_string();
    // A new refresh token replaces the old one where one is given. Google doesn't always give one.
    let new_refresh = t["refresh_token"].as_str().map(|r| st.vault.encrypt(r)).transpose()?;
    sqlx::query("update mailboxes set access_token_enc = $1, access_expires_at = now() + make_interval(secs => $2), refresh_token_enc = coalesce($3, refresh_token_enc)")
        .bind(st.vault.encrypt(&access)?)
        .bind(t["expires_in"].as_i64().unwrap_or(3000) as f64)
        .bind(new_refresh)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(Sender { provider, directory, address, access }))
}

pub fn graph_body(to: &str, subject: &str, body: &str, attachment: Option<&(String, Vec<u8>)>) -> Value {
    let mut message = json!({"subject": subject, "body": {"contentType": "Text", "content": body}, "toRecipients": [{"emailAddress": {"address": to}}]});
    if let Some((name, bytes)) = attachment {
        message["attachments"] = json!([{"@odata.type": "#microsoft.graph.fileAttachment", "name": name, "contentType": mime_guess::from_path(name).first_or_octet_stream().essence_str(), "contentBytes": STANDARD.encode(bytes)}]);
    }
    json!({"message": message})
}

async fn deliver(st: &AppState, s: &Sender, to: &str, subject: &str, body: &str, attachment: Option<&(String, Vec<u8>)>) -> anyhow::Result<reqwest::Response> {
    let req = http().post(urls(st, &s.provider, &s.directory).send).bearer_auth(&s.access);
    let req = if s.provider == "microsoft" {
        req.json(&graph_body(to, subject, body, attachment))
    } else {
        let from = s.address.parse().context("the mailbox's address")?;
        let msg = crate::mail::build(from, to, subject, body.to_string(), attachment.cloned())?;
        req.json(&json!({"raw": URL_SAFE.encode(msg.formatted())}))
    };
    req.send().await.context("the mail service could not be reached")
}

/// Sends from the company's mailbox if it has one, or the server's if not. A connected mailbox that can't send is an error:
/// quietly using another address could put a company's invoices in the wrong hands or the customer's spam folder.
pub async fn send(st: &AppState, tenant: Uuid, to: &str, subject: &str, body: String, attachment: Option<(String, Vec<u8>)>) -> anyhow::Result<()> {
    let Some(s) = sender(st, tenant, false).await? else {
        return st.mailer.send_with(to, subject, body, attachment).await;
    };
    let mut r = deliver(st, &s, to, subject, &body, attachment.as_ref()).await?;
    // Access can be withdrawn before its time is up. Getting fresh access once settles whether that's all it was.
    if r.status() == reqwest::StatusCode::UNAUTHORIZED
        && let Some(again) = sender(st, tenant, true).await?
    {
        r = deliver(st, &again, to, subject, &body, attachment.as_ref()).await?;
    }
    if r.status().is_success() {
        return Ok(());
    }
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    let why = v["error"]["message"].as_str().unwrap_or("").chars().take(300).collect::<String>();
    let mut tx = db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow!("{e}"))?;
    sqlx::query("update mailboxes set last_error = $1").bind(format!("Sending failed: {status} {why}")).execute(&mut *tx).await?;
    tx.commit().await?;
    bail!("The company mailbox wouldn't send this: {status} {why}");
}
