//! Managed users: people who belong to the company. It proves it owns an email domain, then its administrators set
//! people up in advance, one at a time, from a file or from a directory, so they can sign in as soon as they need to
//! with their access already right. Anyone else stays a guest, who joins by invitation and keeps their own account.
use crate::AppState;
use crate::auth::{hash_password, new_token, sha256_hex};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

/// Nobody can own these, however they try: people's personal addresses are theirs.
const PUBLIC_DOMAINS: &[&str] = &[
    "gmail.com", "googlemail.com", "outlook.com", "hotmail.com", "hotmail.co.uk", "live.com", "live.co.uk", "msn.com", "yahoo.com", "yahoo.co.uk", "ymail.com", "icloud.com", "me.com",
    "mac.com", "aol.com", "proton.me", "protonmail.com", "gmx.com", "gmx.co.uk", "mail.com", "zoho.com", "yandex.com", "fastmail.com", "btinternet.com", "sky.com", "virginmedia.com",
    "talktalk.net", "example.com",
];

pub fn domain_of(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    (!local.is_empty() && domain.contains('.')).then(|| domain.to_ascii_lowercase())
}

/// Which company holds this address's domain, if any. Works before anyone has signed in.
pub async fn holder(c: &mut PgConnection, email: &str) -> Result<Option<Uuid>> {
    let Some(domain) = domain_of(email) else { return Ok(None) };
    Ok(sqlx::query_scalar("select company from managed_domains where domain = $1").bind(domain).fetch_optional(&mut *c).await?)
}

// ---------- domains

pub async fn domains(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', c.id, 'domain', c.domain, 'token', c.token, 'verified', c.verified_at is not null, 'people', (select count(*) from memberships m join users u on u.id = m.user_id where u.managed_by = app_tenant() and split_part(lower(u.email), '@', 2) = c.domain)) from domain_claims c order by c.domain",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows, "operator_verifies": st.cfg.self_hosted, "record": "_keelson"})))
}

#[derive(Deserialize)]
pub struct DomainBody {
    pub domain: String,
}

pub async fn add_domain(ctx: Ctx, State(st): State<AppState>, Json(b): Json<DomainBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let domain = b.domain.trim().trim_start_matches('@').to_ascii_lowercase();
    let good = domain.len() <= 253 && domain.contains('.') && domain.split('.').all(|p| !p.is_empty() && !p.starts_with('-') && !p.ends_with('-') && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if !good {
        return rule("Enter a domain like yourcompany.com.");
    }
    if PUBLIC_DOMAINS.contains(&domain.as_str()) {
        return rule("That is a public email service, so nobody can manage its addresses. People on it join as guests.");
    }
    let mut tx = ctx.begin(&st).await?;
    let id: Option<Uuid> = sqlx::query_scalar("insert into domain_claims (domain, token) values ($1,$2) on conflict (tenant_id, domain) do nothing returning id").bind(&domain).bind(new_token()).fetch_optional(&mut *tx).await?;
    let Some(id) = id else { return rule("You have already added that domain.") };
    gl::audit(&mut tx, &ctx, "domain_claims", Some(id), "added", None, Some(&json!({"domain": domain}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": id})))
}

/// Looks up the domain's proof in public DNS, through a DNS over HTTPS service.
async fn published(st: &AppState, domain: &str, token: &str) -> bool {
    let base = st.cfg.dns_api_base.as_deref().unwrap_or("https://cloudflare-dns.com/dns-query");
    let Ok(res) = crate::net::http().get(base).query(&[("name", format!("_keelson.{domain}")), ("type", "TXT".to_string())]).header("accept", "application/dns-json").timeout(Duration::from_secs(10)).send().await else {
        return false;
    };
    let Ok(body) = res.json::<Value>().await else { return false };
    let wanted = format!("keelson-verify={token}");
    body["Answer"].as_array().is_some_and(|a| a.iter().any(|r| r["data"].as_str().is_some_and(|d| d.trim_matches('"') == wanted)))
}

pub async fn verify_domain(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select domain, token from domain_claims where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let (domain, token): (String, String) = (row.get("domain"), row.get("token"));
    // Someone running their own server is already trusted with everything on it.
    if !st.cfg.self_hosted && !published(&st, &domain, &token).await {
        return rule(format!("That record isn't showing yet. Add a TXT record for _keelson.{domain} with the value keelson-verify={token}, then try again. New records can take a while to appear."));
    }
    let mut tx = ctx.begin(&st).await?;
    let held = sqlx::query("insert into managed_domains (domain, company) values ($1,$2) on conflict (domain) do nothing").bind(&domain).bind(ctx.tenant_id).execute(&mut *tx).await?;
    if held.rows_affected() == 0 {
        let ours: bool = sqlx::query_scalar("select company = $2 from managed_domains where domain = $1").bind(&domain).bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        if !ours {
            return rule("Another company already holds that domain.");
        }
    }
    sqlx::query("update domain_claims set verified_at = now() where id = $1").bind(id).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "domain_claims", Some(id), "verified", None, Some(&json!({"domain": domain}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn remove_domain(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let domain: String = sqlx::query_scalar("select domain from domain_claims where id = $1").bind(id).fetch_one(&mut *tx).await?;
    let people: i64 = sqlx::query_scalar("select count(*) from users where managed_by = $1 and split_part(lower(email), '@', 2) = $2").bind(ctx.tenant_id).bind(&domain).fetch_one(&mut *tx).await?;
    if people > 0 {
        return rule(format!("{people} managed people are on that domain. Remove them first."));
    }
    sqlx::query("delete from managed_domains where domain = $1 and company = $2").bind(&domain).bind(ctx.tenant_id).execute(&mut *tx).await?;
    sqlx::query("delete from domain_claims where id = $1").bind(id).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "domain_claims", Some(id), "removed", None, Some(&json!({"domain": domain}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

// ---------- setting someone up in advance

/// Whether this administrator looks after every company this person is in. If not, the person has a life elsewhere,
/// and resetting their password here would open that up too.
pub async fn controls_account(st: &AppState, ctx: &Ctx, user: Uuid) -> Result<bool> {
    let mut tx = crate::db::user_tx(&st.pool, Some(user)).await?;
    let theirs: Vec<Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1").bind(user).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    for company in theirs {
        if company == ctx.tenant_id {
            continue;
        }
        let mut tx = crate::db::tenant_tx(&st.pool, company, ctx.user_id).await?;
        let perms: Option<Vec<String>> = sqlx::query_scalar("select r.perms from memberships m join roles r on r.id = m.role_id where m.user_id = $1 and m.active").bind(ctx.user_id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        if !perms.is_some_and(|p| p.iter().any(|x| matches!(x.as_str(), "*" | "admin.*" | "admin.write"))) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub struct NewPerson<'a> {
    pub email: &'a str,
    pub name: &'a str,
    pub role: Uuid,
    pub branches: &'a [Uuid],
    pub source: &'a str,
    pub hash: &'a str,
    pub must_change: bool,
    pub dn: Option<&'a str>,
}

/// Adds a person who already has their access decided. Everything checks out first, so nothing is left half done.
pub async fn add_managed(c: &mut PgConnection, st: &AppState, ctx: &Ctx, p: NewPerson<'_>) -> Result<(Uuid, Uuid)> {
    let NewPerson { email, name, role, branches, source, hash, must_change, dn } = p;
    if holder(&mut *c, email).await? != Some(ctx.tenant_id) {
        return rule(format!("{email} isn't on a domain this company has proved it owns. Invite them as a guest instead."));
    }
    let existing: Option<(Uuid, Option<Uuid>)> = sqlx::query_as("select id, managed_by from users where lower(email) = $1").bind(email).fetch_optional(&mut *c).await?;
    if existing.is_some() {
        return rule(format!("{email} already has an account. Invite them to join with it."));
    }
    crate::tenants::seats_left(&mut *c, st, ctx.tenant_id).await?;
    let known: bool = sqlx::query_scalar("select exists(select 1 from roles where id = $1)").bind(role).fetch_one(&mut *c).await?;
    if !known {
        return rule("Choose one of this company's roles.");
    }
    let user: Uuid = sqlx::query_scalar("insert into users (email, name, password_hash, email_verified_at, managed_by, auth_source, must_change_password, ldap_dn) values ($1,$2,$3,now(),$4,$5,$6,$7) returning id")
        .bind(email)
        .bind(name)
        .bind(hash)
        .bind(ctx.tenant_id)
        .bind(source)
        .bind(must_change)
        .bind(dn)
        .fetch_one(&mut *c)
        .await?;
    let member: Uuid = sqlx::query_scalar("insert into memberships (user_id, role_id) values ($1,$2) returning id").bind(user).bind(role).fetch_one(&mut *c).await?;
    for b in branches {
        sqlx::query("insert into branch_access (membership_id, branch_id) values ($1,$2)").bind(member).bind(b).execute(&mut *c).await?;
    }
    gl::audit(&mut *c, ctx, "memberships", Some(member), "add managed user", None, Some(&json!({"email": email, "role": role, "signs_in_with": source}))).await?;
    Ok((user, member))
}

async fn welcome_link(c: &mut PgConnection, user: Uuid) -> Result<String> {
    let token = new_token();
    sqlx::query("insert into password_resets (token_hash, user_id, expires_at) values ($1,$2, now() + interval '7 days')").bind(sha256_hex(&token)).bind(user).execute(&mut *c).await?;
    Ok(format!("/#/reset/{token}"))
}

async fn send_welcome(st: &AppState, ctx: &Ctx, email: &str, path: &str) -> bool {
    let Some(origin) = st.cfg.public_origin.as_ref() else { return false };
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return false;
    }
    let body = format!("{} has set up a Keelson account for you. Use this link within 7 days to choose your password:\n\n{origin}{path}\n", ctx.user_name);
    crate::mailbox::send(st, ctx.tenant_id, "notices", email, "Your Keelson account", body, None).await.is_ok()
}

#[derive(Deserialize)]
pub struct NewManaged {
    pub email: String,
    pub name: String,
    pub role_id: Uuid,
    #[serde(default)]
    pub branch_ids: Vec<Uuid>,
    /// `link`, `password` or `sso`.
    pub sign_in: String,
    pub password: Option<String>,
}

pub async fn create(ctx: Ctx, State(st): State<AppState>, Json(b): Json<NewManaged>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let email = b.email.trim().to_lowercase();
    let name = b.name.trim();
    if name.is_empty() {
        return rule("Enter their name.");
    }
    let (source, hash, must_change) = match b.sign_in.as_str() {
        "password" => {
            let p = b.password.clone().unwrap_or_default();
            crate::auth::check_password_rules(&p)?;
            ("password", hash_password(p).await?, true)
        }
        "link" => ("password", "!no-password".to_string(), false),
        "sso" => ("sso", "!sso-only".to_string(), false),
        _ => return rule("Choose how they will sign in."),
    };
    let mut tx = ctx.begin(&st).await?;
    if source == "sso" {
        let ready: bool = sqlx::query_scalar("select exists(select 1 from sso_configs where enabled)").fetch_one(&mut *tx).await?;
        if !ready {
            return rule("Single sign-on isn't set up for this company yet.");
        }
    }
    let (user, member) = add_managed(&mut tx, &st, &ctx, NewPerson { email: &email, name, role: b.role_id, branches: &b.branch_ids, source, hash: &hash, must_change, dn: None }).await?;
    let path = if b.sign_in == "link" { Some(welcome_link(&mut tx, user).await?) } else { None };
    tx.commit().await?;
    let emailed = match &path {
        Some(p) => send_welcome(&st, &ctx, &email, p).await,
        None => false,
    };
    Ok(Json(json!({"id": member, "path": path, "emailed": emailed})))
}

#[derive(Deserialize)]
pub struct SetPassword {
    pub password: String,
}

/// An administrator sets a managed person's password by hand, and the person chooses their own at next sign-in.
pub async fn set_password(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<SetPassword>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    crate::auth::check_password_rules(&b.password)?;
    let mut tx = ctx.begin(&st).await?;
    let m = sqlx::query("select u.id, u.managed_by, u.auth_source from memberships m join users u on u.id = m.user_id where m.id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let user: Uuid = m.get("id");
    if m.get::<Option<Uuid>, _>("managed_by") != Some(ctx.tenant_id) {
        return rule("Only a managed person's password can be set here. A guest looks after their own account.");
    }
    if m.get::<String, _>("auth_source") != "password" {
        return rule("This person signs in through your company's directory or single sign-on, so their password is kept there.");
    }
    if user == ctx.user_id {
        return rule("Change your own password in Settings.");
    }
    if !controls_account(&st, &ctx, user).await? {
        return rule("This person also belongs to a company you don't administer, so only they can change their password.");
    }
    let hash = hash_password(b.password).await?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update users set password_hash = $2, must_change_password = true where id = $1").bind(user).bind(hash).execute(&mut *tx).await?;
    // Whoever was signed in with the old one is out.
    sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "memberships", Some(id), "set password", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

// ---------- importing from a file

#[derive(Deserialize)]
pub struct ImportBody {
    pub csv: String,
    /// `link` or `sso`.
    pub sign_in: String,
    /// Otherwise only says what would happen.
    #[serde(default)]
    pub commit: bool,
}

pub async fn import(ctx: Ctx, State(st): State<AppState>, Json(b): Json<ImportBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (source, hash) = match b.sign_in.as_str() {
        "link" => ("password", "!no-password"),
        "sso" => ("sso", "!sso-only"),
        _ => return rule("Choose how they will sign in."),
    };
    let mut rd = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(b.csv.as_bytes());
    let heads: Vec<String> = rd.headers().map_err(|_| AppError::Rule("That file couldn't be read.".into()))?.iter().map(|h| h.to_lowercase()).collect();
    let col = |n: &str| heads.iter().position(|h| h == n);
    let (Some(e_col), Some(n_col), Some(r_col)) = (col("email"), col("name"), col("role")) else {
        return rule("The first line must name the columns: email, name, role, and if you like, branches.");
    };
    let b_col = col("branches");
    let mut tx = ctx.begin(&st).await?;
    if source == "sso" {
        let ready: bool = sqlx::query_scalar("select exists(select 1 from sso_configs where enabled)").fetch_one(&mut *tx).await?;
        if !ready {
            return rule("Single sign-on isn't set up for this company yet.");
        }
    }
    let roles: HashMap<String, Uuid> = sqlx::query_as::<_, (String, Uuid)>("select lower(name), id from roles").fetch_all(&mut *tx).await?.into_iter().collect();
    let branches: HashMap<String, Uuid> = sqlx::query_as::<_, (String, Uuid)>("select lower(code), id from branches").fetch_all(&mut *tx).await?.into_iter().collect();
    let mut rows = vec![];
    let mut links = vec![];
    let mut errors = 0;
    let mut seen = std::collections::HashSet::new();
    for (i, rec) in rd.records().enumerate() {
        let line = i + 2;
        let Ok(rec) = rec else {
            errors += 1;
            rows.push(json!({"line": line, "error": "This line couldn't be read."}));
            continue;
        };
        if rows.len() >= 5000 {
            return rule("Import up to 5000 people at a time.");
        }
        let cell = |c: usize| rec.get(c).unwrap_or("").to_string();
        let (email, name, role_name) = (cell(e_col).to_lowercase(), cell(n_col), cell(r_col));
        let mut problem = None;
        let role = roles.get(&role_name.to_lowercase()).copied();
        if domain_of(&email).is_none() {
            problem = Some("That isn't an email address.".to_string());
        } else if !seen.insert(email.clone()) {
            problem = Some("This address is in the file twice.".to_string());
        } else if name.is_empty() {
            problem = Some("There is no name.".to_string());
        } else if role.is_none() {
            problem = Some(format!("There is no role called {role_name}."));
        } else if holder(&mut tx, &email).await? != Some(ctx.tenant_id) {
            problem = Some("Not on a domain this company has proved it owns. Invite them as a guest.".to_string());
        }
        let mut limits = vec![];
        if let Some(c) = b_col {
            for code in cell(c).split(';').map(str::trim).filter(|s| !s.is_empty()) {
                match branches.get(&code.to_lowercase()) {
                    Some(id) => limits.push(*id),
                    None => problem = Some(format!("There is no branch {code}.")),
                }
            }
        }
        let existing: Option<(Uuid, Option<Uuid>)> = if problem.is_none() { sqlx::query_as("select id, managed_by from users where lower(email) = $1").bind(&email).fetch_optional(&mut *tx).await? } else { None };
        let mut action = "add";
        if let Some((user, managed)) = existing {
            let mine: Option<Uuid> = sqlx::query_scalar("select role_id from memberships where user_id = $1").bind(user).fetch_optional(&mut *tx).await?;
            match (mine, managed == Some(ctx.tenant_id)) {
                (Some(current), true) if Some(current) == role => action = "same",
                (Some(_), true) => action = "change_role",
                _ => problem = Some("Already has an account of their own. Invite them to join with it.".to_string()),
            }
        }
        if let Some(why) = problem {
            errors += 1;
            rows.push(json!({"line": line, "email": email, "name": name, "role": role_name, "error": why}));
            continue;
        }
        rows.push(json!({"line": line, "email": email, "name": name, "role": role_name, "action": action}));
        if b.commit {
            let role = role.unwrap_or_default();
            match action {
                "add" => {
                    let (user, _) = add_managed(&mut tx, &st, &ctx, NewPerson { email: &email, name: &name, role, branches: &limits, source, hash, must_change: false, dn: None }).await?;
                    if source == "password" {
                        links.push((email.clone(), welcome_link(&mut tx, user).await?));
                    }
                }
                "change_role" => {
                    sqlx::query("update memberships set role_id = $2 where user_id = (select id from users where lower(email) = $1)").bind(&email).bind(role).execute(&mut *tx).await?;
                    crate::crud::ensure_admin_remains(&mut tx).await?;
                }
                _ => {}
            }
        }
    }
    if errors > 0 && b.commit {
        return Err(AppError::Rule(format!("{errors} lines have a problem, so nobody was added. Fix them and try again.")));
    }
    tx.commit().await?;
    let mut sent = vec![];
    for (email, path) in &links {
        sent.push(json!({"email": email, "path": path, "emailed": send_welcome(&st, &ctx, email, path).await}));
    }
    Ok(Json(json!({"rows": rows, "errors": errors, "committed": b.commit, "links": sent})))
}

// ---------- importing from a directory

#[derive(Deserialize)]
pub struct LdapBody {
    pub url: String,
    pub bind_dn: String,
    /// Left out keeps the one stored.
    pub bind_password: Option<String>,
    pub base_dn: String,
    pub user_filter: Option<String>,
    pub attr_email: Option<String>,
    pub attr_name: Option<String>,
    pub attr_group: Option<String>,
    pub default_role_id: Option<Uuid>,
    /// How often to bring the directory across by itself: 1, 6 or 24 hours, or never.
    pub sync_hours: Option<i32>,
    #[serde(default)]
    pub sync_switch_off: bool,
    #[serde(default)]
    pub maps: Vec<RoleMap>,
}

#[derive(Deserialize)]
pub struct RoleMap {
    pub group_dn: String,
    pub role_id: Uuid,
}

fn check_url(st: &AppState, url: &str) -> Result<()> {
    let Ok(parsed) = reqwest::Url::parse(url) else { return rule("Enter the directory's address, like ldaps://directory.yourcompany.com.") };
    let trusted_network = st.cfg.allow_private_urls || st.cfg.self_hosted;
    match parsed.scheme() {
        "ldaps" => {}
        "ldap" if trusted_network => {}
        "ldap" => return rule("Use ldaps://, so passwords aren't sent in the clear."),
        _ => return rule("Enter the directory's address, like ldaps://directory.yourcompany.com."),
    }
    let Some(host) = parsed.host_str() else { return rule("Enter the directory's address, like ldaps://directory.yourcompany.com.") };
    if !trusted_network && let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() && !crate::net::is_public_ip(ip) {
        return rule("That address isn't reachable from here.");
    }
    Ok(())
}

pub async fn ldap_get(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let row = sqlx::query("select url, bind_dn, base_dn, user_filter, attr_email, attr_name, attr_group, default_role_id, last_import_at, sync_hours, sync_switch_off, last_sync_at, last_sync_result from ldap_configs").fetch_optional(&mut *tx).await?;
    let maps: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('group_dn', group_dn, 'role_id', role_id) from ldap_role_maps order by group_dn").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"config": row.map(|r| json!({
        "url": r.get::<String, _>("url"), "bind_dn": r.get::<String, _>("bind_dn"), "base_dn": r.get::<String, _>("base_dn"), "user_filter": r.get::<String, _>("user_filter"),
        "attr_email": r.get::<String, _>("attr_email"), "attr_name": r.get::<String, _>("attr_name"), "attr_group": r.get::<String, _>("attr_group"),
        "default_role_id": r.get::<Option<Uuid>, _>("default_role_id"), "last_import_at": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_import_at"),
        "sync_hours": r.get::<Option<i32>, _>("sync_hours"), "sync_switch_off": r.get::<bool, _>("sync_switch_off"),
        "last_sync_at": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_sync_at"), "last_sync_result": r.get::<Option<String>, _>("last_sync_result"),
    })), "maps": maps})))
}

pub async fn ldap_put(ctx: Ctx, State(st): State<AppState>, Json(b): Json<LdapBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    check_url(&st, b.url.trim())?;
    if b.sync_hours.is_some_and(|h| ![1, 6, 24].contains(&h)) {
        return rule("Choose how often from the list.");
    }
    if b.bind_dn.trim().is_empty() || b.base_dn.trim().is_empty() {
        return rule("Enter the account to connect with and where to look for people.");
    }
    let mut tx = ctx.begin(&st).await?;
    let stored: Option<(String, String)> = sqlx::query_as("select url, bind_password_enc from ldap_configs").fetch_optional(&mut *tx).await?;
    let secret = match b.bind_password.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => st.vault.encrypt(p).map_err(|_| AppError::Rule("Set ENCRYPTION_KEY on the server to keep this secret.".into()))?,
        None => match stored {
            Some((url, s)) if url == b.url.trim() => s,
            // Otherwise anyone who can change the address could have the saved password sent to a server of their own.
            Some(_) => return rule("The address has changed, so enter the password again."),
            None => return rule("Enter the password for the account to connect with."),
        },
    };
    sqlx::query(
        "insert into ldap_configs (url, bind_dn, bind_password_enc, base_dn, user_filter, attr_email, attr_name, attr_group, default_role_id, sync_hours, sync_switch_off) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
         on conflict (tenant_id) do update set url = $1, bind_dn = $2, bind_password_enc = $3, base_dn = $4, user_filter = $5, attr_email = $6, attr_name = $7, attr_group = $8, default_role_id = $9, sync_hours = $10, sync_switch_off = $11",
    )
    .bind(b.url.trim())
    .bind(b.bind_dn.trim())
    .bind(secret)
    .bind(b.base_dn.trim())
    .bind(b.user_filter.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("(objectClass=person)"))
    .bind(b.attr_email.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("mail"))
    .bind(b.attr_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("cn"))
    .bind(b.attr_group.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("memberOf"))
    .bind(b.default_role_id)
    .bind(b.sync_hours)
    .bind(b.sync_switch_off)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from ldap_role_maps").execute(&mut *tx).await?;
    for m in &b.maps {
        sqlx::query("insert into ldap_role_maps (group_dn, role_id) values ($1,$2)").bind(m.group_dn.trim()).bind(m.role_id).execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "ldap_configs", Some(ctx.tenant_id), "changed", None, Some(&json!({"url": b.url.trim()}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

struct Person {
    dn: String,
    email: String,
    name: String,
    groups: Vec<String>,
}

/// A company chooses its directory's address, so on a shared service the name must not lead into the host's own
/// network: the answer is looked up and refused if any of it is private, as for every other outgoing connection.
async fn connect(st: &AppState, url: &str) -> std::result::Result<ldap3::Ldap, String> {
    if !(st.cfg.allow_private_urls || st.cfg.self_hosted) {
        let parsed = reqwest::Url::parse(url).map_err(|_| "The directory's address can't be read.".to_string())?;
        let host = parsed.host_str().ok_or("The directory's address has no host.")?.trim_matches(['[', ']']).to_string();
        let port = parsed.port().unwrap_or(if parsed.scheme() == "ldaps" { 636 } else { 389 });
        let addrs: Vec<std::net::SocketAddr> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((host.as_str(), port)))
            .await
            .map_err(|_| "The directory's name took too long to look up.".to_string())?
            .map_err(|_| "The directory's name does not resolve.".to_string())?
            .collect();
        if addrs.is_empty() || addrs.iter().any(|a| !crate::net::is_public_ip(a.ip())) {
            return Err("That address isn't reachable from here.".to_string());
        }
    }
    let settings = LdapConnSettings::new().set_conn_timeout(Duration::from_secs(10));
    let (conn, ldap) = LdapConnAsync::with_settings(settings, url).await.map_err(|e| format!("Couldn't reach the directory: {e}"))?;
    ldap3::drive!(conn);
    Ok(ldap)
}

async fn read_directory(st: &AppState, cfg: &sqlx::postgres::PgRow) -> std::result::Result<Vec<Person>, String> {
    let password = st.vault.decrypt(&cfg.get::<String, _>("bind_password_enc")).map_err(|_| "The stored password couldn't be read. Enter it again.".to_string())?;
    let mut ldap = connect(st, &cfg.get::<String, _>("url")).await?;
    ldap.with_timeout(Duration::from_secs(30)).simple_bind(&cfg.get::<String, _>("bind_dn"), &password).await.and_then(ldap3::LdapResult::success).map_err(|_| "The directory didn't accept that account and password.".to_string())?;
    let (a_email, a_name, a_group): (String, String, String) = (cfg.get("attr_email"), cfg.get("attr_name"), cfg.get("attr_group"));
    let (found, _) = ldap
        .with_timeout(Duration::from_secs(60))
        .search(&cfg.get::<String, _>("base_dn"), Scope::Subtree, &cfg.get::<String, _>("user_filter"), vec![a_email.as_str(), a_name.as_str(), a_group.as_str()])
        .await
        .and_then(ldap3::SearchResult::success)
        .map_err(|e| format!("The directory search failed: {e}"))?;
    let mut people = vec![];
    for e in found {
        let e = SearchEntry::construct(e);
        let one = |k: &str| e.attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v.first().cloned());
        let Some(email) = one(&a_email) else { continue };
        people.push(Person {
            name: one(&a_name).unwrap_or_else(|| email.clone()),
            email: email.trim().to_lowercase(),
            groups: e.attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(&a_group)).map(|(_, v)| v.clone()).unwrap_or_default(),
            dn: e.dn,
        });
    }
    let _ = ldap.unbind().await;
    Ok(people)
}

fn worth_asking(dn: &str, password: &str) -> bool {
    !password.is_empty() && !dn.is_empty()
}

/// Asks the directory whether this password is right for this person. An empty password is refused here: directories
/// treat a bind with no password as anonymous, and report success.
pub async fn check_directory_password(st: &AppState, company: Uuid, dn: &str, password: &str) -> bool {
    if !worth_asking(dn, password) {
        return false;
    }
    let row = async {
        let mut tx = st.pool.begin().await?;
        sqlx::query("select set_config('app.tenant_id', $1, true)").bind(company.to_string()).execute(&mut *tx).await?;
        let url: Option<String> = sqlx::query_scalar("select url from ldap_configs where enabled").fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok::<Option<String>, sqlx::Error>(url)
    };
    let Ok(Some(url)) = row.await else { return false };
    let Ok(mut ldap) = connect(st, &url).await else { return false };
    let ok = ldap.with_timeout(Duration::from_secs(15)).simple_bind(dn, password).await.and_then(ldap3::LdapResult::success).is_ok();
    let _ = ldap.unbind().await;
    ok
}

/// Which role the directory's groups say, by the company's mapping, or its default.
fn role_for(person: &Person, maps: &[(String, Uuid)], default: Option<Uuid>) -> Option<Uuid> {
    maps.iter().find(|(g, _)| person.groups.iter().any(|p| p.eq_ignore_ascii_case(g))).map(|(_, r)| *r).or(default)
}

async fn load_config(st: &AppState, ctx: &Ctx) -> Result<(sqlx::postgres::PgRow, Vec<(String, Uuid)>)> {
    let mut tx = ctx.begin(st).await?;
    let cfg = sqlx::query("select url, bind_dn, bind_password_enc, base_dn, user_filter, attr_email, attr_name, attr_group, default_role_id, sync_switch_off from ldap_configs").fetch_optional(&mut *tx).await?;
    let maps = sqlx::query_as::<_, (String, Uuid)>("select group_dn, role_id from ldap_role_maps").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let Some(cfg) = cfg else { return rule("Set up the directory first.") };
    Ok((cfg, maps))
}

/// What an import would do. Nothing changes until it is confirmed, and anyone without a role is pointed out.
pub async fn ldap_preview(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (cfg, maps) = load_config(&st, &ctx).await?;
    let default: Option<Uuid> = cfg.get("default_role_id");
    let people = read_directory(&st, &cfg).await.map_err(AppError::Rule)?;
    let mut tx = ctx.begin(&st).await?;
    let mut rows = vec![];
    let mut seen = vec![];
    for p in &people {
        let role = role_for(p, &maps, default);
        let (action, note) = if holder(&mut tx, &p.email).await? != Some(ctx.tenant_id) {
            ("skip", Some("Not on a domain this company has proved it owns."))
        } else {
            let existing: Option<(Uuid, Option<Uuid>, String, Option<String>)> = sqlx::query_as("select id, managed_by, auth_source, ldap_dn from users where lower(email) = $1").bind(&p.email).fetch_optional(&mut *tx).await?;
            match existing {
                None => ("add", None),
                Some((id, managed, ..)) if managed == Some(ctx.tenant_id) => {
                    seen.push(id);
                    let current: Option<Uuid> = sqlx::query_scalar("select role_id from memberships where user_id = $1").bind(id).fetch_optional(&mut *tx).await?;
                    if role.is_some() && current != role { ("change_role", None) } else { ("same", None) }
                }
                Some(_) => ("skip", Some("Already has an account of their own. Invite them to join with it.")),
            }
        };
        rows.push(json!({"dn": p.dn, "email": p.email, "name": p.name, "groups": p.groups, "role_id": role, "action": action, "note": note}));
    }
    let gone: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('user_id', u.id, 'name', u.name, 'email', u.email) from users u join memberships m on m.user_id = u.id where u.managed_by = $1 and u.auth_source = 'ldap' and m.active and not (u.id = any($2)) order by u.name",
    )
    .bind(ctx.tenant_id)
    .bind(&seen)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows, "gone": gone})))
}

#[derive(Deserialize)]
pub struct LdapImport {
    /// Directory names of the people to bring in or update, with the role each gets.
    pub people: Vec<LdapPick>,
    /// People no longer in the directory, to switch off.
    #[serde(default)]
    pub switch_off: Vec<Uuid>,
}

#[derive(Deserialize)]
pub struct LdapPick {
    pub dn: String,
    pub role_id: Uuid,
}

pub async fn ldap_import(ctx: Ctx, State(st): State<AppState>, Json(b): Json<LdapImport>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let (cfg, _) = load_config(&st, &ctx).await?;
    // Read again rather than trusting what was sent back: the directory says who these people are.
    let people = read_directory(&st, &cfg).await.map_err(AppError::Rule)?;
    let mut tx = ctx.begin(&st).await?;
    let (mut added, mut changed) = (0, 0);
    for pick in &b.people {
        let Some(p) = people.iter().find(|p| p.dn == pick.dn) else {
            return rule(format!("{} isn't in the directory any more.", pick.dn));
        };
        let existing: Option<(Uuid, Option<Uuid>)> = sqlx::query_as("select id, managed_by from users where lower(email) = $1").bind(&p.email).fetch_optional(&mut *tx).await?;
        match existing {
            None => {
                add_managed(&mut tx, &st, &ctx, NewPerson { email: &p.email, name: &p.name, role: pick.role_id, branches: &[], source: "ldap", hash: "!directory", must_change: false, dn: Some(&p.dn) }).await?;
                added += 1;
            }
            Some((id, managed)) if managed == Some(ctx.tenant_id) => {
                let known: bool = sqlx::query_scalar("select exists(select 1 from roles where id = $1)").bind(pick.role_id).fetch_one(&mut *tx).await?;
                if !known {
                    return rule("Choose one of this company's roles.");
                }
                sqlx::query("update users set name = $2, ldap_dn = $3, auth_source = 'ldap', password_hash = '!directory' where id = $1").bind(id).bind(&p.name).bind(&p.dn).execute(&mut *tx).await?;
                crate::tenants::seat_to_switch_on(&mut tx, &st, ctx.tenant_id, id).await?;
                sqlx::query("update memberships set role_id = $2, active = true where user_id = $1").bind(id).bind(pick.role_id).execute(&mut *tx).await?;
                changed += 1;
            }
            Some(_) => return rule(format!("{} already has an account of their own. Invite them to join with it.", p.email)),
        }
    }
    let mut off = 0;
    for user in &b.switch_off {
        if *user == ctx.user_id {
            return rule("You can't switch off your own access.");
        }
        let done = sqlx::query("update memberships m set active = false from users u where u.id = m.user_id and m.user_id = $1 and u.managed_by = $2 and u.auth_source = 'ldap'").bind(user).bind(ctx.tenant_id).execute(&mut *tx).await?;
        off += done.rows_affected();
        sqlx::query("update sessions set active_tenant_id = null where user_id = $1 and active_tenant_id = $2").bind(user).bind(ctx.tenant_id).execute(&mut *tx).await?;
    }
    crate::crud::ensure_admin_remains(&mut tx).await?;
    sqlx::query("update ldap_configs set last_import_at = now()").execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "ldap_configs", Some(ctx.tenant_id), "import", None, Some(&json!({"added": added, "updated": changed, "switched_off": off}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"added": added, "updated": changed, "switched_off": off})))
}

// ---------- keeping up with the directory by itself

/// Beyond this, something looks wrong with the directory or the settings, not the people, so nobody is switched off.
const MOST_TO_SWITCH_OFF_PERCENT: usize = 25;

/// Brings the directory across without being asked. People the directory has groups for follow those groups, and new
/// people need a role from a group or the default, or they wait to be brought in by hand. Nobody is taken from an
/// administrator's hands: it only switches back on those it switched off itself.
pub async fn sync_one(st: &AppState, company: Uuid) -> Result<String> {
    let ctx = crate::ctx::system(st, company, "Directory sync").await?;
    let (cfg, maps) = load_config(st, &ctx).await?;
    let default: Option<Uuid> = cfg.get("default_role_id");
    let switch_off: bool = cfg.get("sync_switch_off");
    let people = read_directory(st, &cfg).await.map_err(AppError::Rule)?;
    let mut tx = ctx.begin(st).await?;
    let current: Vec<(Uuid, String)> = sqlx::query_as("select u.id, lower(u.email) from users u join memberships m on m.user_id = u.id where u.managed_by = $1 and u.auth_source = 'ldap'").bind(company).fetch_all(&mut *tx).await?;
    // A directory that suddenly has nobody in it is a fault, not everyone leaving at once.
    if people.is_empty() && !current.is_empty() {
        return rule("The directory returned nobody, so nothing was changed. Check its settings.");
    }
    let (mut added, mut changed, mut waiting, mut back, mut no_seat) = (0, 0, 0, 0, 0);
    let mut here = vec![];
    for p in &people {
        if holder(&mut tx, &p.email).await? != Some(company) {
            continue;
        }
        let existing: Option<(Uuid, Option<Uuid>, String, bool)> = sqlx::query_as("select id, managed_by, auth_source, directory_switched_off from users where lower(email) = $1").bind(&p.email).fetch_optional(&mut *tx).await?;
        match existing {
            None => {
                let Some(role) = role_for(p, &maps, default) else {
                    waiting += 1;
                    continue;
                };
                // Someone new with nowhere to sit waits. The rest still goes ahead, above all switching off who has left.
                match crate::tenants::seats_left(&mut tx, st, company).await {
                    Ok(()) => {}
                    Err(AppError::Rule(_)) => {
                        no_seat += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                let (id, _) = add_managed(&mut tx, st, &ctx, NewPerson { email: &p.email, name: &p.name, role, branches: &[], source: "ldap", hash: "!directory", must_change: false, dn: Some(&p.dn) }).await?;
                // As much in the directory as anyone already here, or they would be switched off below as they arrived.
                here.push(id);
                added += 1;
            }
            Some((id, managed, source, was_off)) if managed == Some(company) && source == "ldap" => {
                here.push(id);
                sqlx::query("update users set name = $2, ldap_dn = $3 where id = $1").bind(id).bind(&p.name).bind(&p.dn).execute(&mut *tx).await?;
                // Only a group moves someone's role here, so a role an administrator chose isn't undone by the default.
                if let Some(role) = role_for(p, &maps, None) {
                    let moved = sqlx::query("update memberships set role_id = $2 where user_id = $1 and role_id <> $2").bind(id).bind(role).execute(&mut *tx).await?;
                    changed += moved.rows_affected();
                }
                if was_off {
                    match crate::tenants::seat_to_switch_on(&mut tx, st, company, id).await {
                        Ok(()) => {}
                        Err(AppError::Rule(_)) => {
                            no_seat += 1;
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                    sqlx::query("update memberships set active = true where user_id = $1").bind(id).execute(&mut *tx).await?;
                    sqlx::query("update users set directory_switched_off = false where id = $1").bind(id).execute(&mut *tx).await?;
                    back += 1;
                }
            }
            Some(_) => {}
        }
    }
    let gone: Vec<Uuid> = sqlx::query_scalar("select u.id from users u join memberships m on m.user_id = u.id where u.managed_by = $1 and u.auth_source = 'ldap' and m.active and not (u.id = any($2))").bind(company).bind(&here).fetch_all(&mut *tx).await?;
    let mut off = 0;
    let mut held_back = 0;
    if switch_off && !gone.is_empty() {
        if gone.len() >= 3 && gone.len() * 100 > current.len() * MOST_TO_SWITCH_OFF_PERCENT {
            held_back = gone.len();
        } else {
            for user in &gone {
                sqlx::query("update memberships set active = false where user_id = $1").bind(user).execute(&mut *tx).await?;
                sqlx::query("update users set directory_switched_off = true where id = $1").bind(user).execute(&mut *tx).await?;
                sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *tx).await?;
                off += 1;
            }
        }
    }
    crate::crud::ensure_admin_remains(&mut tx).await?;
    gl::audit(&mut tx, &ctx, "ldap_configs", Some(company), "sync", None, Some(&json!({"added": added, "changed": changed, "switched_off": off, "back_on": back, "waiting_for_a_role": waiting, "held_back": held_back}))).await?;
    tx.commit().await?;
    let mut words = format!("{added} added, {changed} roles changed, {off} switched off, {back} switched back on.");
    if waiting > 0 {
        words.push_str(&format!(" {waiting} waiting for a role: bring them in by hand or set a default."));
    }
    if no_seat > 0 {
        words.push_str(&format!(" {no_seat} waiting for a free seat: your plan is full."));
    }
    if held_back > 0 {
        words.push_str(&format!(" {held_back} people have gone from the directory, which is too many to be right, so nobody was switched off. Check the settings, or switch them off by hand."));
    }
    Ok(words)
}

/// Run by the server every so often: each company's directory, when it is due. One failing doesn't hold up the others.
pub async fn sync_due(st: &AppState, owner: &sqlx::PgPool) -> anyhow::Result<usize> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "update ldap_configs set last_sync_at = now() where enabled and sync_hours is not null and (last_sync_at is null or last_sync_at + make_interval(hours => sync_hours) <= now()) returning tenant_id",
    )
    .fetch_all(owner)
    .await?;
    for company in &due {
        let result = sync_one(st, *company).await.unwrap_or_else(|e| format!("Failed: {e}"));
        sqlx::query("update ldap_configs set last_sync_result = $2 where tenant_id = $1").bind(company).bind(result).execute(owner).await?;
    }
    Ok(due.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_password_never_reaches_a_directory() {
        // Many directories answer a bind with no password as a successful anonymous one.
        assert!(!worth_asking("uid=a,dc=x", ""));
        assert!(!worth_asking("", "secret"));
        assert!(worth_asking("uid=a,dc=x", "secret"));
    }

    #[test]
    fn domains_come_from_addresses() {
        assert_eq!(domain_of("Pat@YourCompany.COM").as_deref(), Some("yourcompany.com"));
        assert_eq!(domain_of("a@b@corp.com").as_deref(), Some("corp.com"));
        for bad in ["nope", "@corp.com", "a@localhost", ""] {
            assert_eq!(domain_of(bad), None, "{bad}");
        }
    }
}

