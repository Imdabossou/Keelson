//! Who is calling: resolves a session cookie or API token to a user, tenant and permissions.
use crate::auth;
use crate::db::{self, Tx};
use crate::error::{AppError, Result};
use crate::AppState;
use axum::extract::FromRequestParts;
use axum::http::{HeaderMap, Method, request::Parts};
use sqlx::Row;
use uuid::Uuid;

pub const MUST_CHANGE: &str = "Choose your own password first.";

/// Starts this way so the web app knows to refresh the page rather than simply showing it.
pub const SWITCHED: &str = "This tab was showing another company. You switched in another tab, so it has been refreshed and nothing was changed.";

#[derive(Clone, Debug)]
pub struct Ctx {
    pub user_id: Uuid,
    pub user_name: String,
    pub tenant_id: Uuid,
    pub base_currency: String,
    /// Decimal places of the base currency.
    pub base_dp: u32,
    pub perms: Vec<String>,
    /// Trial finished: everything stays readable and exportable, but nothing can change.
    pub read_only: bool,
    /// Set for a customer portal sign-in: the one customer this person may see.
    pub party_id: Option<Uuid>,
    /// Set when this session came through single sign-on, which is trusted about this company alone.
    pub sso_locked: bool,
    /// Address ranges this company's staff may work from. Empty means anywhere.
    pub allowed_ips: Vec<String>,
    /// Branches this person is limited to. Empty means all of them.
    pub branches: Vec<Uuid>,
}

impl Ctx {
    /// The ledger covers the whole company, so someone limited to some branches does not get it, whatever their role.
    fn ledger_closed(&self, module: &str) -> bool {
        module == "gl" && !self.branches.is_empty()
    }

    /// A rule the role sets for one field of a screen: `field:items.cost=none` or `view`.
    pub fn field_right(&self, res: &str, field: &str) -> Option<&str> {
        self.screen_right("field", &format!("{res}.{field}"))
    }

    pub fn field_hidden(&self, res: &str, field: &str) -> bool {
        self.field_right(res, field) == Some("none")
    }

    /// Out of hours or off site: refused, whatever the credential. Customers in the portal come from anywhere.
    pub fn check_address(&self, state: &AppState, headers: &HeaderMap) -> Result<()> {
        if self.allowed_ips.is_empty() || self.party_id.is_some() {
            return Ok(());
        }
        if crate::system::address_allowed(&auth::client_ip(state, headers), &self.allowed_ips) {
            return Ok(());
        }
        Err(AppError::Forbidden("This company only allows access from its own network addresses.".into()))
    }

    /// A right set for one screen on the role, if any: `screen:items=none`, `view`, `edit` or `full`.
    fn screen_right(&self, kind: &str, name: &str) -> Option<&str> {
        let prefix = format!("{kind}:{name}=");
        self.perms.iter().find_map(|p| p.strip_prefix(prefix.as_str()))
    }

    /// Whether this person can use a screen. A right set for that screen beats the module's, except that it can only
    /// ever narrow an administration screen or a customer's portal access, never widen them.
    pub fn can_res(&self, r: &crate::meta::Res, op: &str) -> bool {
        if self.ledger_closed(r.module) {
            return false;
        }
        let module = self.can(&r.perm(op));
        let may_widen = r.module != "admin" && self.party_id.is_none();
        match self.screen_right("screen", r.name) {
            Some("none") => false,
            Some("view") => op == "read" && (module || may_widen),
            Some("edit") => matches!(op, "read" | "write") && (module || may_widen),
            Some("full") => module || may_widen,
            _ => module,
        }
    }

    pub fn need_res(&self, r: &crate::meta::Res, op: &str) -> Result<()> {
        if self.read_only && op != "read" {
            return Err(AppError::Forbidden("The trial for this company has ended, so it is read-only. Choose a plan to continue.".into()));
        }
        if self.can_res(r, op) {
            Ok(())
        } else {
            Err(AppError::Forbidden(format!("Your role does not allow this ({} on {}).", op, r.title)))
        }
    }

    /// An action on a screen: needs the action's own right, unless the screen's right says otherwise.
    pub fn need_action(&self, r: &crate::meta::Res, action_perm: &str) -> Result<()> {
        let may_widen = r.module != "admin" && self.party_id.is_none();
        match self.screen_right("screen", r.name) {
            Some("none" | "view" | "edit") => Err(AppError::Forbidden(format!("Your role does not allow actions on {}.", r.title))),
            Some("full") if may_widen => {
                if self.read_only {
                    return Err(AppError::Forbidden("The trial for this company has ended, so it is read-only. Choose a plan to continue.".into()));
                }
                Ok(())
            }
            _ => self.need(action_perm),
        }
    }

    pub fn can_report(&self, name: &str, module: &str) -> bool {
        // The one ledger report that can be cut by branch stays open to them, and is run for their branch.
        if name == "income_statement" && !self.branches.is_empty() {
            return self.perms.iter().any(|p| matches!(p.as_str(), "*" | "gl.read" | "gl.*"));
        }
        if self.ledger_closed(module) {
            return false;
        }
        // These add up every bank account, including ones this person cannot see.
        if !self.branches.is_empty() && matches!(name, "cash_forecast" | "bank_reconciliation") {
            return false;
        }
        match self.screen_right("report", name) {
            Some("none") => false,
            Some(_) if module != "admin" && self.party_id.is_none() => true,
            _ => self.can(&format!("{module}.read")),
        }
    }

    pub fn can(&self, perm: &str) -> bool {
        let module = perm.split('.').next().unwrap_or(perm);
        if self.ledger_closed(module) {
            return false;
        }
        self.perms.iter().any(|p| p == "*" || p == perm || *p == format!("{module}.*"))
    }

    pub fn need(&self, perm: &str) -> Result<()> {
        if self.read_only && !perm.ends_with(".read") {
            return Err(AppError::Forbidden("The trial for this company has ended, so it is read-only. Choose a plan to continue.".into()));
        }
        if self.can(perm) {
            Ok(())
        } else {
            Err(AppError::Forbidden(format!("Your role does not allow this ({perm}).")))
        }
    }

    pub async fn begin(&self, state: &AppState) -> Result<Tx> {
        db::tenant_tx(&state.pool, self.tenant_id, self.user_id).await
    }
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(axum::http::header::COOKIE)?.to_str().ok()?.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

pub fn session_token(headers: &HeaderMap) -> Option<String> {
    cookie(headers, auth::COOKIE)
}

/// Cookie-authenticated writes must come from our own origin.
pub fn check_origin(state: &AppState, method: &Method, headers: &HeaderMap) -> Result<()> {
    if method.is_safe() {
        return Ok(());
    }
    if headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("cross-site") {
        return Err(AppError::Forbidden("Cross-site request refused.".into()));
    }
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else { return Ok(()) };
    if let Some(public) = &state.cfg.public_origin
        && origin == public {
            return Ok(());
        }
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_host = origin.split_once("://").map(|x| x.1).unwrap_or(origin);
    if origin_host == host {
        Ok(())
    } else {
        Err(AppError::Forbidden("Cross-site request refused.".into()))
    }
}

/// Acting for an outside system that has proved itself by signature, such as a card payment or a web shop.
/// Only ever used after that check. Refuses if the company is suspended or read-only.
pub async fn system(state: &AppState, tenant_id: Uuid, name: &str) -> Result<Ctx> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant_id.to_string()).execute(&mut *tx).await?;
    let row = sqlx::query("select base_currency, ks_dp(base_currency) as dp, status, plan_code, trial_ends_at < now() as trial_over, subscription_status from tenants where id = $1").bind(tenant_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    tx.commit().await?;
    let lapsed = !state.cfg.self_hosted && ((row.get::<String, _>("plan_code") == "trial" && row.get::<Option<bool>, _>("trial_over").unwrap_or(false) && row.get::<Option<String>, _>("subscription_status").is_none())
        || matches!(row.get::<Option<String>, _>("subscription_status").as_deref(), Some("canceled" | "unpaid")));
    if row.get::<String, _>("status") != "active" || lapsed {
        return Err(AppError::Forbidden("This company is not accepting this at the moment.".into()));
    }
    Ok(Ctx {
        user_id: Uuid::nil(),
        user_name: name.to_string(),
        tenant_id,
        base_currency: row.get("base_currency"),
        base_dp: row.get::<i32, _>("dp") as u32,
        perms: vec!["*".into()],
        read_only: false,
        party_id: None,
        sso_locked: false,
        allowed_ips: vec![],
        branches: vec![],
    })
}

/// User from the session alone, with no company needed yet.
pub struct SessionUser {
    pub must_change_password: bool,
    pub user_id: Uuid,
    pub name: String,
    pub email: String,
    pub active_tenant: Option<Uuid>,
    pub token_hash: String,
    /// The one company a single sign-on session is locked to.
    pub sso_tenant: Option<Uuid>,
}

impl SessionUser {
    /// Refuses account-wide changes from a session vouched for by one company's identity provider.
    pub fn need_full_session(&self) -> Result<()> {
        if self.sso_tenant.is_some() {
            return Err(AppError::Forbidden("This is managed by your company's single sign-on.".into()));
        }
        self.need_own_password()
    }

    /// Someone given a password by an administrator chooses their own before anything else.
    pub fn need_own_password(&self) -> Result<()> {
        if self.must_change_password {
            return Err(AppError::Forbidden(MUST_CHANGE.into()));
        }
        Ok(())
    }
}

pub async fn session_user(state: &AppState, headers: &HeaderMap) -> Result<SessionUser> {
    let token = session_token(headers).ok_or(AppError::Unauthorized)?;
    let hash = auth::sha256_hex(&token);
    let row = sqlx::query(
        "select s.user_id, s.active_tenant_id, s.sso_tenant_id, u.name, u.email, u.must_change_password, extract(epoch from now() - s.last_seen_at)::bigint as idle_seconds from sessions s join users u on u.id = s.user_id
         where s.token_hash = $1 and s.expires_at > now() and not u.disabled",
    )
    .bind(&hash)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let idle_seconds: Option<i64> = row.get("idle_seconds");
    let active_tenant: Option<Uuid> = row.get::<Option<Uuid>, _>("sso_tenant_id").or(row.get("active_tenant_id"));
    // Written at most once a minute, so ordinary work does not write on every call.
    if idle_seconds.is_none_or(|i| i >= 60) {
        // Left alone too long, by this company's own limit: this sign-in is over. Checked before the time is moved on,
        // and here rather than where a company's records are read, or just reloading the page would start it again.
        if let (Some(tenant), Some(seconds)) = (active_tenant, idle_seconds) {
            let mut tx = db::tenant_tx(&state.pool, tenant, row.get("user_id")).await?;
            let limit: Option<Option<i32>> = sqlx::query_scalar("select session_idle_minutes from tenants where id = $1").bind(tenant).fetch_optional(&mut *tx).await?;
            tx.commit().await?;
            if limit.flatten().is_some_and(|minutes| seconds > i64::from(minutes) * 60) {
                sqlx::query("delete from sessions where token_hash = $1").bind(&hash).execute(&state.pool).await?;
                return Err(AppError::Unauthorized);
            }
        }
        let ip = auth::client_ip(state, headers);
        let browser: String = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").chars().take(200).collect();
        sqlx::query("update sessions set last_seen_at = now(), ip = $2, user_agent = $3 where token_hash = $1").bind(&hash).bind(ip).bind(browser).execute(&state.pool).await?;
    }
    Ok(SessionUser {
        user_id: row.get("user_id"),
        name: row.get("name"),
        email: row.get("email"),
        active_tenant,
        sso_tenant: row.get("sso_tenant_id"),
        must_change_password: row.get("must_change_password"),
        token_hash: hash,
    })
}

pub async fn load(state: &AppState, user_id: Uuid, name: String, tenant_id: Uuid) -> Result<Ctx> {
    load_with(state, user_id, name, tenant_id, false).await
}

async fn load_with(state: &AppState, user_id: Uuid, name: String, tenant_id: Uuid, sso: bool) -> Result<Ctx> {
    let mut tx = db::tenant_tx(&state.pool, tenant_id, user_id).await?;
    let row = sqlx::query(
        "select r.perms, t.allowed_ips, (select coalesce(array_agg(a.branch_id), '{}') from branch_access a where a.membership_id = m.id) as branches, t.base_currency, t.status, t.plan_code, t.trial_ends_at < now() as trial_over, ks_dp(t.base_currency) as dp, t.require_2fa,
                (select u.totp_enabled from users u where u.id = m.user_id) as has_2fa, m.party_id, t.subscription_status
         from memberships m join roles r on r.id = m.role_id join tenants t on t.id = m.tenant_id
         where m.user_id = $1 and m.active",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::Forbidden("You are not a member of this company.".into()))?;
    tx.commit().await?;
    if row.get::<String, _>("status") != "active" {
        return Err(AppError::Forbidden("This company is suspended.".into()));
    }
    // A single sign-on session has met the identity provider's own rules instead.
    if !sso && row.get::<bool, _>("require_2fa") && !row.get::<bool, _>("has_2fa") {
        return Err(AppError::Forbidden("This company requires two-factor sign-in. Turn it on under Settings to continue.".into()));
    }
    let plan: String = row.get("plan_code");
    Ok(Ctx {
        user_id,
        user_name: name,
        tenant_id,
        base_currency: row.get("base_currency"),
        base_dp: row.get::<i32, _>("dp") as u32,
        perms: row.get("perms"),
        read_only: !state.cfg.self_hosted
            && ((plan == "trial" && row.get::<Option<bool>, _>("trial_over").unwrap_or(false) && row.get::<Option<String>, _>("subscription_status").is_none())
                || matches!(row.get::<Option<String>, _>("subscription_status").as_deref(), Some("canceled" | "unpaid"))),
        party_id: row.get("party_id"),
        sso_locked: sso,
        allowed_ips: row.get("allowed_ips"),
        branches: row.get("branches"),
    })
}

impl FromRequestParts<AppState> for Ctx {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self> {
        let bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_string);
        if let Some(token) = bearer {
            let hash = auth::sha256_hex(&token);
            let mut tx = state.pool.begin().await?;
            sqlx::query("select set_config('app.lookup_hash', $1, true)").bind(&hash).execute(&mut *tx).await?;
            let row = sqlx::query("select tenant_id, user_id from api_tokens where token_hash = $1")
                .bind(&hash)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AppError::Unauthorized)?;
            let (tenant, user): (Uuid, Uuid) = (row.get("tenant_id"), row.get("user_id"));
            // Recorded at most once a minute, so a busy integration does not write on every call.
            sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.to_string()).execute(&mut *tx).await?;
            sqlx::query("update api_tokens set last_used_at = now() where token_hash = $1 and (last_used_at is null or last_used_at < now() - interval '1 minute')").bind(&hash).execute(&mut *tx).await?;
            tx.commit().await?;
            let name: Option<String> = sqlx::query_scalar("select name from users where id = $1 and not disabled")
                .bind(user)
                .fetch_optional(&state.pool)
                .await?;
            let name = name.ok_or(AppError::Unauthorized)?;
            let c = load(state, user, name, tenant).await?;
            c.check_address(state, &parts.headers)?;
            return Ok(c);
        }
        check_origin(state, &parts.method, &parts.headers)?;
        let su = session_user(state, &parts.headers).await?;
        su.need_own_password()?;
        let tenant = su.active_tenant.ok_or_else(|| AppError::Forbidden("Choose a company first.".into()))?;
        // A tab says which company it is showing. If another tab has since moved this sign-in on, nothing here
        // should land in a company the person isn't looking at.
        let shown = parts.headers.get("x-company").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<Uuid>().ok());
        if shown.is_some_and(|s| s != tenant) {
            return Err(AppError::Conflict(SWITCHED.into()));
        }
        let c = load_with(state, su.user_id, su.name, tenant, su.sso_tenant.is_some()).await?;
        c.check_address(state, &parts.headers)?;
        Ok(c)
    }
}
