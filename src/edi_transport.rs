//! Moves EDI files to and from trading partners: SFTP both ways, HTTPS both ways, and signed AS2 out.
//! Files queue in the transaction that made them, so a rolled back document sends nothing, and each attempt commits by itself.
use crate::AppState;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::net;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

const MAX_TRIES: i32 = 8;
const MAX_FILE: u64 = 10 * 1024 * 1024;

struct PinnedKey {
    pin: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl russh::client::Handler for PinnedKey {
    type Error = russh::Error;

    /// Only the key someone wrote down is accepted. Trusting whatever answers would hand the files to anyone in the way.
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let fingerprint = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256).to_string(),
        };
        let accepted = self.pin.as_deref().map(str::trim) == Some(fingerprint.as_str());
        *self.seen.lock().expect("not poisoned") = Some(fingerprint);
        Ok(accepted)
    }
}

/// A partner's address is chosen by a customer, so it gets the same check as any other: no reaching into private networks.
async fn resolve(st: &AppState, host: &str, port: u16) -> std::result::Result<std::net::SocketAddr, String> {
    let addrs: Vec<_> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host, port))).await.map_err(|_| "Its host name took too long to look up.".to_string())?.map_err(|_| "Its host name does not resolve.".to_string())?.collect();
    let first = *addrs.first().ok_or("Its host name does not resolve.")?;
    if !st.cfg.allow_private_urls && addrs.iter().any(|a| !net::is_public_ip(a.ip())) {
        return Err("That address cannot be used: it points at a private network.".to_string());
    }
    Ok(first)
}

pub struct SftpTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pin: Option<String>,
    pub secret: String,
}

async fn open_sftp(st: &AppState, t: &SftpTarget) -> std::result::Result<(russh::client::Handle<PinnedKey>, SftpSession), String> {
    let addr = resolve(st, &t.host, t.port).await?;
    let config = russh::client::Config { inactivity_timeout: Some(Duration::from_secs(60)), ..Default::default() };
    let handler = PinnedKey { pin: t.pin.clone(), seen: Arc::default() };
    let seen = handler.seen.clone();
    let connect = russh::client::connect(Arc::new(config), addr, handler);
    let mut session = match tokio::time::timeout(Duration::from_secs(20), connect).await {
        Err(_) => return Err("The server took too long to answer.".to_string()),
        Ok(Err(_)) => {
            let found = seen.lock().expect("not poisoned").clone();
            return Err(match found {
                Some(f) => format!("The server's key is {f}, which is not the key saved for this partner. Connection refused."),
                None => "The server could not be reached.".to_string(),
            });
        }
        Ok(Ok(s)) => s,
    };
    let signed_in = if t.secret.contains("BEGIN") {
        let key = russh::keys::decode_secret_key(&t.secret, None).map_err(|_| "The saved private key cannot be read.".to_string())?;
        let hash = session.best_supported_rsa_hash().await.map_err(|_| "Signing in failed.".to_string())?.flatten();
        session.authenticate_publickey(&t.user, russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await
    } else {
        session.authenticate_password(&t.user, &t.secret).await
    }
    .map_err(|_| "Signing in failed.".to_string())?;
    if !signed_in.success() {
        return Err("The server refused the sign-in details.".to_string());
    }
    let channel = session.channel_open_session().await.map_err(|_| "The server refused a session.".to_string())?;
    channel.request_subsystem(true, "sftp").await.map_err(|_| "The server does not offer SFTP.".to_string())?;
    let sftp = SftpSession::new(channel.into_stream()).await.map_err(|_| "The server does not offer SFTP.".to_string())?;
    Ok((session, sftp))
}

/// Puts a whole file in place: written under a temporary name and then renamed, so nobody watching the folder picks up half of it.
pub async fn put_file(st: &AppState, t: &SftpTarget, dir: Option<&str>, name: &str, bytes: &[u8]) -> std::result::Result<(), String> {
    if t.host.trim().is_empty() {
        return Err("Enter the SFTP host.".to_string());
    }
    let (_session, sftp) = open_sftp(st, t).await?;
    let part = join(dir, &format!("{name}.part"));
    let done = join(dir, name);
    let mut file = sftp.create(&part).await.map_err(|e| format!("The file could not be created: {e}."))?;
    tokio::io::AsyncWriteExt::write_all(&mut file, bytes).await.map_err(|e| format!("The file could not be written: {e}."))?;
    tokio::io::AsyncWriteExt::shutdown(&mut file).await.map_err(|e| format!("The file could not be finished: {e}."))?;
    sftp.rename(&part, &done).await.map_err(|e| format!("The file could not be renamed: {e}."))?;
    let _ = sftp.close().await;
    Ok(())
}

/// Posts a file to an address a company chose, signed when there is a secret to sign with.
pub async fn post_file(st: &AppState, url: &str, media: &str, secret: Option<&str>, name: &str, bytes: Vec<u8>) -> std::result::Result<(), String> {
    let (client, parsed) = net::safe_client(url, st.cfg.allow_private_urls).await.map_err(|e| e.to_string())?;
    let mut req = client.post(parsed).header("content-type", media).header("user-agent", "Keelson").header("x-keelson-file", name);
    if let Some(s) = secret {
        req = req.header("x-keelson-signature", signature(s, &bytes));
    }
    let res = req.body(bytes).send().await.map_err(|_| "The address could not be reached.".to_string())?;
    if res.status().is_success() { Ok(()) } else { Err(format!("The address answered {}.", res.status().as_u16())) }
}

/// What the server presents, for a person to check with the partner and save.
pub async fn read_host_key(st: &AppState, host: &str, port: u16) -> std::result::Result<String, String> {
    let addr = resolve(st, host, port).await?;
    let handler = PinnedKey { pin: None, seen: Arc::default() };
    let seen = handler.seen.clone();
    let _ = tokio::time::timeout(Duration::from_secs(20), russh::client::connect(Arc::new(russh::client::Config::default()), addr, handler)).await;
    let found = seen.lock().expect("not poisoned").clone();
    found.ok_or_else(|| "The server did not present a key.".to_string())
}

fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn file_name(kind: &str, reference: &str, id: Uuid, standard: &str) -> String {
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(30).collect::<String>();
    format!("{}-{}-{}.{}", clean(kind), clean(reference), &id.simple().to_string()[..8], if standard == "x12" { "x12" } else { "edi" })
}

fn join(dir: Option<&str>, name: &str) -> String {
    match dir.map(|d| d.trim().trim_end_matches('/')).filter(|d| !d.is_empty()) {
        Some(d) => format!("{d}/{name}"),
        None => name.to_string(),
    }
}

fn secret_of(st: &AppState, enc: Option<String>) -> std::result::Result<String, String> {
    let enc = enc.ok_or("This partner has no saved password or key.")?;
    st.vault.decrypt(&enc).map_err(|_| "The saved password or key cannot be read.".to_string())
}

fn target(st: &AppState, d: &sqlx::postgres::PgRow) -> std::result::Result<SftpTarget, String> {
    Ok(SftpTarget {
        host: d.get::<Option<String>, _>("sftp_host").filter(|h| !h.trim().is_empty()).ok_or("This partner has no SFTP host.")?,
        port: d.get::<i32, _>("sftp_port") as u16,
        user: d.get::<Option<String>, _>("sftp_user").ok_or("This partner has no SFTP user.")?,
        pin: d.get("sftp_host_key"),
        secret: secret_of(st, d.get("secret_enc"))?,
    })
}

async fn deliver(st: &AppState, d: &sqlx::postgres::PgRow) -> std::result::Result<(), String> {
    let id: Uuid = d.get("id");
    let (standard, content): (String, String) = (d.get("standard"), d.get("content"));
    let name = file_name(d.get::<Option<String>, _>("doc_type").as_deref().unwrap_or("edi"), d.get::<Option<String>, _>("reference").as_deref().unwrap_or(""), id, &standard);
    let media = if standard == "x12" { "application/edi-x12" } else { "application/edifact" };
    match d.get::<Option<String>, _>("transport").ok_or("There is no trading partner with this code and standard any more.")?.as_str() {
        "sftp" => {
            let t = target(st, d)?;
            let dir: Option<String> = d.get("out_dir");
            put_file(st, &t, dir.as_deref(), &name, content.as_bytes()).await
        }
        kind @ ("https" | "as2") => {
            let url = d.get::<Option<String>, _>("url").ok_or("This partner has no address.")?;
            let (client, parsed) = net::safe_client(&url, st.cfg.allow_private_urls).await.map_err(|e| e.to_string())?;
            let mut req = client.post(parsed).header("user-agent", "Keelson-EDI");
            if kind == "as2" {
                let (from, to): (Option<String>, Option<String>) = (d.get("as2_from"), d.get("as2_to"));
                let (Some(from), Some(to)) = (from, to) else { return Err("This partner needs both AS2 identifiers.".to_string()) };
                req = req
                    .header("AS2-Version", "1.2")
                    .header("AS2-From", from.clone())
                    .header("AS2-To", to)
                    .header("Message-ID", format!("<{id}@keelson>"))
                    .header("Subject", name.clone())
                    .header("Disposition-Notification-To", from);
                // Signed when a certificate is saved, which nearly every real partner will insist on.
                if let Some(cert) = d.get::<Option<String>, _>("as2_certificate").filter(|c| !c.trim().is_empty()) {
                    let key = secret_of(st, d.get("secret_enc"))?;
                    let (kind, body) = crate::as2::sign(media, &content, &cert, &key, chrono::Utc::now())?;
                    req = req.header("content-type", kind).header("Disposition-Notification-Options", "signed-receipt-protocol=optional,pkcs7-signature; signed-receipt-micalg=optional,sha-256");
                    let res = req.body(body).send().await.map_err(|_| "The address could not be reached.".to_string())?;
                    return read_as2_answer(res).await;
                }
                req = req.header("content-type", media);
            } else if let Some(enc) = d.get::<Option<String>, _>("secret_enc") {
                let secret = st.vault.decrypt(&enc).map_err(|_| "The saved secret cannot be read.".to_string())?;
                req = req.header("content-type", media).header("x-keelson-signature", signature(&secret, content.as_bytes()));
            } else {
                req = req.header("content-type", media);
            }
            let res = req.body(content).send().await.map_err(|_| "The address could not be reached.".to_string())?;
            if !res.status().is_success() {
                return Err(format!("The address answered {}.", res.status().as_u16()));
            }
            if kind == "as2" {
                return read_as2_answer(res).await;
            }
            Ok(())
        }
        _ => Err("This partner has no way to send files.".to_string()),
    }
}

/// A partner can answer 200 and still refuse the message in its receipt.
async fn read_as2_answer(res: reqwest::Response) -> std::result::Result<(), String> {
    let code = res.status();
    if !code.is_success() {
        return Err(format!("The address answered {}.", code.as_u16()));
    }
    let receipt = res.text().await.unwrap_or_default();
    let line = receipt.lines().find(|l| l.to_ascii_lowercase().starts_with("disposition:")).unwrap_or("");
    if line.to_ascii_lowercase().contains("failed") || line.to_ascii_lowercase().contains("error") {
        return Err(format!("The partner's receipt says: {}", line.trim()));
    }
    Ok(())
}

/// One sending pass across all companies.
pub async fn send_due(st: &AppState, owner: &PgPool) -> anyhow::Result<usize> {
    let tenants: Vec<Uuid> = sqlx::query_scalar("select distinct tenant_id from edi_messages where send_status = 'pending' and next_at <= now()").fetch_all(owner).await?;
    let mut sent = 0;
    for tenant in tenants {
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        // Claimed by pushing the next try forward, so a second server leaves them alone.
        let ids: Vec<Uuid> = sqlx::query_scalar("update edi_messages set next_at = now() + interval '5 minutes', attempts = attempts + 1 where id in (select id from edi_messages where send_status = 'pending' and next_at <= now() order by created_at limit 50 for update skip locked) returning id").fetch_all(&mut *tx).await?;
        let due = sqlx::query(
            "select m.id, m.attempts, m.standard, m.doc_type, m.reference, m.content, p.transport, p.url, p.as2_from, p.as2_to, p.as2_certificate, p.sftp_host, p.sftp_port, p.sftp_user, p.sftp_host_key, p.out_dir, p.secret_enc
             from edi_messages m left join edi_partners p on p.standard = m.standard and p.partner_code = m.partner_code where m.id = any($1)",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for d in due {
            let id: Uuid = d.get("id");
            let attempts: i32 = d.get("attempts");
            let outcome = if crate::tenants::is_test(st, tenant).await { Err(crate::tenants::NOT_SENT.to_string()) } else { deliver(st, &d).await };
            let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            match outcome {
                Ok(()) => {
                    sqlx::query("update edi_messages set send_status = 'sent', send_error = null where id = $1").bind(id).execute(&mut *tx).await?;
                    sent += 1;
                }
                Err(why) => {
                    let status = if attempts >= MAX_TRIES { "failed" } else { "pending" };
                    sqlx::query("update edi_messages set send_status = $2, send_error = $3, next_at = now() + make_interval(mins => $4) where id = $1").bind(id).bind(status).bind(why).bind(attempts * attempts).execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
        }
    }
    Ok(sent)
}

/// Collects files a partner has left. Each is processed and committed before it is removed, so a failure part way loses nothing,
/// and an order seen twice is refused as already here.
pub async fn collect(st: &AppState, tenant: Uuid, partner: Uuid) -> std::result::Result<usize, String> {
    let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| e.to_string())?;
    let d = sqlx::query("select id, transport, sftp_host, sftp_port, sftp_user, sftp_host_key, in_dir, secret_enc from edi_partners where id = $1").bind(partner).fetch_one(&mut *tx).await.map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    let t = target(st, &d)?;
    let dir: Option<String> = d.get("in_dir");
    let (_session, sftp) = open_sftp(st, &t).await?;
    let listing = sftp.read_dir(dir.clone().filter(|x| !x.trim().is_empty()).unwrap_or_else(|| ".".to_string())).await.map_err(|e| format!("The folder could not be read: {e}."))?;
    let c = ctx::system(st, tenant, "EDI").await.map_err(|e| e.to_string())?;
    let mut done = 0;
    // A file that can't be taken is left where it is and reported, and the rest still come in.
    let mut problem = None;
    let waiting = listing.filter(|e| !e.file_name().starts_with('.') && !e.file_name().ends_with(".part") && e.metadata().is_regular());
    for entry in waiting.take(200) {
        if done >= 50 {
            break;
        }
        let name = entry.file_name();
        if entry.metadata().size.unwrap_or(0) > MAX_FILE {
            problem.get_or_insert(format!("{name} is too large to read."));
            continue;
        }
        let path = join(dir.as_deref(), &name);
        let bytes = match sftp.read(&path).await {
            Ok(b) => b,
            Err(e) => {
                problem.get_or_insert(format!("{name} could not be read: {e}."));
                continue;
            }
        };
        if let Err(e) = receive_text(st, &c, &readable(&bytes)).await {
            problem.get_or_insert(format!("{name}: {e}"));
            continue;
        }
        sftp.remove_file(&path).await.map_err(|e| format!("{name} was read but could not be removed: {e}."))?;
        done += 1;
    }
    let _ = sftp.close().await;
    problem.map_or(Ok(done), Err)
}

/// The database can't hold a null character in text, and no EDI file has a use for one.
fn readable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\0', "")
}

async fn receive_text(st: &AppState, c: &Ctx, text: &str) -> Result<String> {
    let mut tx = c.begin(st).await?;
    // Something unrecognisable is recorded rather than lost, and does not stop the rest of the folder.
    let message = match crate::edi::receive(&mut tx, c, text).await {
        Ok(m) => m,
        Err(AppError::Rule(m)) => {
            drop(tx);
            let mut tx = c.begin(st).await?;
            sqlx::query("insert into edi_messages (direction, standard, doc_type, status, error, content) values ('in','unknown','file','refused',$1,$2)").bind(&m).bind(text).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(m);
        }
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(message)
}

/// One collecting pass across all companies, at most every five minutes for each partner.
pub async fn collect_due(st: &AppState, owner: &PgPool) -> anyhow::Result<usize> {
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as("select tenant_id, id from edi_partners where transport = 'sftp' and in_dir is not null and (polled_at is null or polled_at < now() - interval '5 minutes')").fetch_all(owner).await?;
    let mut total = 0;
    for (tenant, partner) in due {
        let outcome = collect(st, tenant, partner).await;
        let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        let problem = outcome.as_ref().err().cloned();
        sqlx::query("update edi_partners set polled_at = now(), poll_error = $2 where id = $1").bind(partner).bind(problem).execute(&mut *tx).await?;
        tx.commit().await?;
        total += outcome.unwrap_or(0);
    }
    Ok(total)
}

/// A partner posting a file to us. Closed until a secret is set, and each file must be signed with it.
pub async fn inbound(State(st): State<AppState>, Path((tenant, partner)): Path<(Uuid, Uuid)>, headers: HeaderMap, body: Bytes) -> Result<(StatusCode, Json<Value>)> {
    if body.len() as u64 > MAX_FILE {
        return Err(AppError::BadRequest("That file is too large.".into()));
    }
    let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await?;
    let enc: Option<Option<String>> = sqlx::query_scalar("select secret_enc from edi_partners where id = $1").bind(partner).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let Some(Some(enc)) = enc else { return Err(AppError::NotFound) };
    let secret = st.vault.decrypt(&enc).map_err(|_| AppError::NotFound)?;
    let given = headers.get("x-keelson-signature").and_then(|v| v.to_str().ok()).and_then(|s| hex::decode(s).ok()).unwrap_or_default();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(&body);
    if mac.verify_slice(&given).is_err() {
        return Err(AppError::Unauthorized);
    }
    let c = ctx::system(&st, tenant, "EDI").await?;
    let message = receive_text(&st, &c, &readable(&body)).await?;
    Ok((StatusCode::OK, Json(json!({"message": message}))))
}

pub async fn set_secret(ctx: &Ctx, st: &AppState, id: Uuid, secret: &str) -> Result<Value> {
    if secret.is_empty() {
        return rule("Enter the password or key.");
    }
    let enc = st.vault.encrypt(secret)?;
    let mut tx = ctx.begin(st).await?;
    let done = sqlx::query("update edi_partners set secret_enc = $2, version = version + 1 where id = $1").bind(id).bind(enc).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    crate::gl::audit(&mut tx, ctx, "edi_partners", Some(id), "set secret", None, None).await?;
    tx.commit().await?;
    Ok(json!({"message": "Saved."}))
}

pub async fn host_key_action(ctx: &Ctx, st: &AppState, id: Uuid) -> Result<Value> {
    let mut tx = ctx.begin(st).await?;
    let d = sqlx::query("select sftp_host, sftp_port from edi_partners where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let host: Option<String> = d.get("sftp_host");
    let Some(host) = host else { return rule("Enter the SFTP host first.") };
    let found = read_host_key(st, &host, d.get::<i32, _>("sftp_port") as u16).await.map_err(AppError::Rule)?;
    Ok(json!({"message": format!("The server presents {found}. Check this with the partner, by a route you already trust, before saving it as the host key.")}))
}

#[cfg(test)]
mod tests {
    /// An update of the SSH library can switch these off without a word, and a partner's server then can't be reached.
    #[test]
    fn the_ways_partners_servers_are_spoken_to_are_all_there() {
        let p = russh::Preferred::DEFAULT;
        let ciphers: Vec<&str> = p.cipher.iter().map(|c| c.as_ref()).collect();
        assert_eq!(ciphers, ["chacha20-poly1305@openssh.com", "aes256-gcm@openssh.com", "aes256-ctr", "aes192-ctr", "aes128-ctr"]);
        let exchanges: Vec<&str> = p.kex.iter().map(|k| k.as_ref()).collect();
        for k in ["mlkem768x25519-sha256", "curve25519-sha256", "diffie-hellman-group-exchange-sha256", "diffie-hellman-group16-sha512", "diffie-hellman-group14-sha256"] {
            assert!(exchanges.contains(&k), "{k}: {exchanges:?}");
        }
        let keys: Vec<String> = p.key.iter().map(|k| k.to_string()).collect();
        for k in ["ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"] {
            assert!(keys.iter().any(|x| x == k), "{k}: {keys:?}");
        }
    }
}
