//! The system monitor and sign-in management, for administrators of one company. Nothing here sees past that company.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::sync::OnceLock;
use std::time::Instant;

static STARTED: OnceLock<Instant> = OnceLock::new();

/// Called when the server starts, so the monitor can say how long it has been up.
pub fn mark_started() {
    STARTED.get_or_init(Instant::now);
}

/// Waiting, failed and last-done counts for one queue of background work.
async fn queue(c: &mut PgConnection, name: &str, table: &str, column: &str, pending: &str, failed: &str) -> Result<Value> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select count(*) filter (where {column} = '{pending}') as waiting, count(*) filter (where {column} = '{failed}') as failed from {table}"
    )))
    .fetch_one(&mut *c)
    .await?;
    Ok(json!({"name": name, "waiting": row.get::<i64, _>("waiting"), "failed": row.get::<i64, _>("failed")}))
}

pub async fn status(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let began = Instant::now();
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("select 1").execute(&mut *tx).await?;
    let database_ms = began.elapsed().as_millis() as i64;
    let queues = vec![
        queue(&mut tx, "Webhooks", "webhook_deliveries", "status", "pending", "failed").await?,
        queue(&mut tx, "EDI files", "edi_messages", "send_status", "pending", "failed").await?,
        queue(&mut tx, "Tracking to shops", "shop_fulfilments", "status", "pending", "failed").await?,
        queue(&mut tx, "HMRC submissions", "rti_submissions", "status", "pending", "rejected").await?,
    ];
    let counts = sqlx::query(
        "select (select count(*) from memberships where active and party_id is null) as staff,
                (select count(*) from memberships where active and party_id is not null) as portal_users,
                (select count(*) from journals) as journals,
                (select count(*) from invoices) as invoices,
                (select count(*) from sales_orders) as sales_orders,
                (select count(*) from items) as items,
                (select count(*) from business_accounts) as accounts,
                (select count(*) from audit_log) as audit_entries,
                (select coalesce(sum(size_bytes), 0)::bigint from attachments) as file_bytes,
                (select count(*) from approval_requests where status = 'pending') as approvals_waiting",
    )
    .fetch_one(&mut *tx)
    .await?;
    let jobs: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('kind', kind, 'name', name, 'status', status, 'message', message, 'at', started_at) from job_runs order by started_at desc limit 25").fetch_all(&mut *tx).await?;
    let failed_sign_ins: i64 = sqlx::query_scalar("select count(*) from auth_events e where e.kind like '%fail%' and e.at > now() - interval '1 day' and e.user_id in (select user_id from memberships)").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": STARTED.get().map_or(0, |s| s.elapsed().as_secs()),
        "database_ms": database_ms,
        "background_work": st.cfg.admin_database_url.is_some(),
        "mail": st.mailer.enabled(),
        "queues": queues,
        "jobs": jobs,
        "failed_sign_ins": failed_sign_ins,
        "counts": {
            "staff": counts.get::<i64, _>("staff"),
            "portal_users": counts.get::<i64, _>("portal_users"),
            "journals": counts.get::<i64, _>("journals"),
            "invoices": counts.get::<i64, _>("invoices"),
            "sales_orders": counts.get::<i64, _>("sales_orders"),
            "items": counts.get::<i64, _>("items"),
            "accounts": counts.get::<i64, _>("accounts"),
            "audit_entries": counts.get::<i64, _>("audit_entries"),
            "file_bytes": counts.get::<i64, _>("file_bytes"),
            "approvals_waiting": counts.get::<i64, _>("approvals_waiting"),
        },
    })))
}

/// Everyone signed in to this company now. The token itself is never shown, only a short id that cannot be used to sign in.
pub async fn sessions(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let idle: Option<i32> = sqlx::query_scalar("select session_idle_minutes from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', left(encode(sha256(s.token_hash::bytea), 'hex'), 24), 'name', u.name, 'email', u.email, 'ip', s.ip, 'browser', s.user_agent, 'signed_in', s.created_at, 'last_seen', s.last_seen_at, 'expires', s.expires_at)
         from sessions s join users u on u.id = s.user_id join memberships m on m.user_id = s.user_id
         where s.active_tenant_id = $1 and s.expires_at > now() and m.active order by s.last_seen_at desc nulls last limit 500",
    )
    .bind(ctx.tenant_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows, "idle_minutes": idle})))
}

/// Ends one sign-in. Only one of this company's own.
pub async fn end_session(ctx: Ctx, State(st): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if id.len() != 24 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::NotFound);
    }
    let mut tx = ctx.begin(&st).await?;
    let done = sqlx::query(
        "delete from sessions s using memberships m where m.user_id = s.user_id and s.active_tenant_id = $1 and left(encode(sha256(s.token_hash::bytea), 'hex'), 24) = $2",
    )
    .bind(ctx.tenant_id)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    crate::gl::audit(&mut tx, &ctx, "sessions", None, "end session", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct IdleLimit {
    pub minutes: Option<i32>,
}

pub async fn set_idle(ctx: Ctx, State(st): State<AppState>, Json(b): Json<IdleLimit>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if b.minutes.is_some_and(|m| !(5..=10080).contains(&m)) {
        return rule("Choose between 5 minutes and a week, or leave it blank for no limit.");
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set session_idle_minutes = $2 where id = $1").bind(ctx.tenant_id).bind(b.minutes).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "idle limit", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Whether one address falls in one range: a plain address, or an address and a prefix length.
pub fn in_range(ip: std::net::IpAddr, range: &str) -> bool {
    use std::net::IpAddr;
    let (base, bits) = match range.trim().split_once('/') {
        Some((b, n)) => (b, n.parse::<u32>().ok()),
        None => (range.trim(), None),
    };
    let Ok(base) = base.parse::<IpAddr>() else { return false };
    match (ip.to_canonical(), base.to_canonical()) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let n = if range.contains('/') { match bits { Some(n) if n <= 32 => n, _ => return false } } else { 32 };
            let mask = if n == 0 { 0 } else { u32::MAX << (32 - n) };
            u32::from(a) & mask == u32::from(b) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let n = if range.contains('/') { match bits { Some(n) if n <= 128 => n, _ => return false } } else { 128 };
            let mask = if n == 0 { 0 } else { u128::MAX << (128 - n) };
            u128::from(a) & mask == u128::from(b) & mask
        }
        _ => false,
    }
}

/// An address that cannot be read matches nothing, so a limit fails shut.
pub fn address_allowed(address: &str, ranges: &[String]) -> bool {
    address.parse().is_ok_and(|ip| ranges.iter().any(|r| in_range(ip, r)))
}

fn range_is_valid(range: &str) -> bool {
    let (base, bits) = match range.split_once('/') {
        Some((b, n)) => (b, Some(n)),
        None => (range, None),
    };
    let Ok(ip) = base.parse::<std::net::IpAddr>() else { return false };
    bits.is_none_or(|n| n.parse::<u32>().is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 }))
}

pub async fn allowed_addresses(ctx: Ctx, State(st): State<AppState>, headers: axum::http::HeaderMap) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    Ok(Json(json!({"ranges": ctx.allowed_ips, "you": crate::auth::client_ip(&st, &headers)})))
}

#[derive(Deserialize)]
pub struct AddressList {
    pub ranges: Vec<String>,
}

pub async fn set_allowed_addresses(ctx: Ctx, State(st): State<AppState>, headers: axum::http::HeaderMap, Json(b): Json<AddressList>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let ranges: Vec<String> = b.ranges.iter().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
    if ranges.len() > 200 {
        return rule("That is too many ranges. Use wider ones.");
    }
    if let Some(bad) = ranges.iter().find(|r| !range_is_valid(r)) {
        return rule(format!("{bad} is not an address or range. Write it like 203.0.113.7 or 203.0.113.0/24."));
    }
    // The one way to lock a whole company out is to save a list without yourself on it.
    let you = crate::auth::client_ip(&st, &headers);
    if !ranges.is_empty() && !address_allowed(&you, &ranges) {
        return rule(if you.parse::<std::net::IpAddr>().is_ok() {
            format!("Your own address, {you}, is not on that list, so saving it would lock you out. Add it first.")
        } else {
            "This server cannot see visitors' addresses, so a limit would lock everyone out. It has to run behind a proxy with TRUST_PROXY on.".to_string()
        });
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set allowed_ips = $2 where id = $1").bind(ctx.tenant_id).bind(&ranges).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "address limit", None, Some(&json!({"ranges": ranges}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Records one piece of background work, so a person can see it ran or why it did not.
pub async fn record_job(c: &mut PgConnection, kind: &str, name: &str, outcome: std::result::Result<String, String>) -> Result<()> {
    let (status, message) = match outcome {
        Ok(m) => ("ok", m),
        Err(m) => ("failed", m),
    };
    sqlx::query("insert into job_runs (kind, name, status, message) values ($1,$2,$3,$4)").bind(kind).bind(name).bind(status).bind(message).execute(&mut *c).await?;
    Ok(())
}

// ---------- the machine itself

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn number(path: &str) -> Option<u64> {
    read(path)?.trim().parse().ok()
}

/// The machine's CPU, as busy and idle time since it started.
fn cpu_times() -> Option<(u64, u64)> {
    let line = read("/proc/stat")?.lines().next()?.to_string();
    let v: Vec<u64> = line.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    let idle = v.get(3)? + v.get(4).unwrap_or(&0);
    Some((v.iter().take(8).sum(), idle))
}

fn meminfo(key: &str, text: &str) -> Option<u64> {
    text.lines().find(|l| l.starts_with(key))?.split_whitespace().nth(1)?.parse::<u64>().ok().map(|kb| kb * 1024)
}

fn disk(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid C string and a zeroed struct for the kernel to fill.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let block = s.f_frsize as u64;
    Some((s.f_blocks as u64 * block, s.f_bavail as u64 * block))
}

/// Each graphics card the kernel describes. AMD cards report their memory, how busy they are, heat and power; NVIDIA's
/// driver keeps those to its own tools, so an NVIDIA card is listed without them.
fn cards() -> Vec<Value> {
    let mut out = vec![];
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else { return out };
    let mut names: Vec<String> = dir.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("card") && n[4..].chars().all(|c| c.is_ascii_digit())).collect();
    names.sort();
    for n in names {
        let d = format!("/sys/class/drm/{n}/device");
        let vendor = read(&format!("{d}/vendor")).unwrap_or_default();
        let maker = match vendor.trim() {
            "0x1002" => "AMD",
            "0x10de" => "NVIDIA",
            "0x8086" => "Intel",
            _ => continue,
        };
        let total = number(&format!("{d}/mem_info_vram_total"));
        let hwmon = std::fs::read_dir(format!("{d}/hwmon")).ok().and_then(|mut r| r.next()).and_then(|e| e.ok()).map(|e| e.path().to_string_lossy().into_owned());
        let hw = |f: &str| hwmon.as_ref().and_then(|h| number(&format!("{h}/{f}")));
        out.push(json!({
            "maker": maker,
            // A card with under 2 GB of its own is the processor's built-in graphics, borrowing system memory.
            "built_in": total.is_some_and(|t| t < 2 << 30),
            "memory_total": total,
            "memory_used": number(&format!("{d}/mem_info_vram_used")),
            "busy": number(&format!("{d}/gpu_busy_percent")),
            "temperature": hw("temp1_input").map(|m| m / 1000),
            "watts": hw("power1_average").or_else(|| hw("power1_input")).map(|u| (u as f64 / 1e6 * 10.0).round() / 10.0),
        }));
    }
    out
}

/// The machine Keelson runs on: processor, memory, disk and graphics cards. Only on someone's own server: on a shared
/// one, a company has no business seeing the host.
pub async fn machine(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    if !st.cfg.self_hosted {
        return Err(AppError::NotFound);
    }
    let before = cpu_times();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let after = cpu_times();
    let cpu = match (before, after) {
        (Some((t0, i0)), Some((t1, i1))) if t1 > t0 => Some(((1.0 - (i1 - i0) as f64 / (t1 - t0) as f64) * 1000.0).round() / 10.0),
        _ => None,
    };
    let cores = read("/proc/stat").map(|s| s.lines().filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit)).count());
    let load: Vec<f64> = read("/proc/loadavg").map(|s| s.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect()).unwrap_or_default();
    let mem = read("/proc/meminfo").unwrap_or_default();
    let total = meminfo("MemTotal:", &mem);
    let available = meminfo("MemAvailable:", &mem);
    let own = read("/proc/self/status").and_then(|s| meminfo("VmRSS:", &s));
    // Where the models go if there is a folder for them, otherwise the disk Keelson itself is on.
    let disk = st.cfg.ai_models_dir.as_deref().and_then(disk).or_else(|| disk("/"));
    let mut tx = ctx.begin(&st).await?;
    let database: i64 = sqlx::query_scalar("select pg_database_size(current_database())").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    // Whether the assistant's model is on the card now, or asleep until the next question.
    let model = crate::assistant::engine_state(&st).await;
    Ok(Json(json!({
        "cpu": {"percent": cpu, "cores": cores, "load": load},
        "memory": {"total": total, "used": total.zip(available).map(|(t, a)| t - a), "keelson": own},
        "disk": disk.map(|(t, f)| json!({"total": t, "free": f})),
        "database": database,
        "cards": cards(),
        "assistant": model,
    })))
}

#[cfg(test)]
mod address_tests {
    use super::*;
    fn has(ip: &str, range: &str) -> bool {
        in_range(ip.parse().unwrap(), range)
    }
    #[test]
    fn ranges_match_what_they_say() {
        assert!(has("203.0.113.7", "203.0.113.7"));
        assert!(!has("203.0.113.8", "203.0.113.7"));
        assert!(has("203.0.113.255", "203.0.113.0/24"));
        assert!(!has("203.0.114.0", "203.0.113.0/24"));
        assert!(has("203.0.113.1", "203.0.113.0/31"));
        assert!(!has("203.0.113.2", "203.0.113.0/31"));
        assert!(has("203.0.113.1", "203.0.113.0/30"));
        assert!(has("8.8.8.8", "0.0.0.0/0"));
        assert!(has("2001:db8::1", "2001:db8::/32"));
        assert!(!has("2001:db9::1", "2001:db8::/32"));
        assert!(has("::ffff:203.0.113.7", "203.0.113.0/24"), "a v4 address carried in v6 is the same address");
        assert!(!has("203.0.113.7", "2001:db8::/32"));
        assert!(!has("203.0.113.7", "203.0.113.0/33"), "a nonsense range matches nothing");
        assert!(!has("203.0.113.7", "rubbish"));
        assert!(!address_allowed("direct", &["0.0.0.0/0".to_string()]), "an unreadable address never passes");
        assert!(range_is_valid("10.0.0.0/8") && range_is_valid("2001:db8::/32") && range_is_valid("10.0.0.1"));
        assert!(!range_is_valid("10.0.0.0/33") && !range_is_valid("10.0.0") && !range_is_valid("10.0.0.0/x"));
    }
}
