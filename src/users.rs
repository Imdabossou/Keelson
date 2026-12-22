//! Managing who can use a company. A sign-in can belong to several companies, so anything that changes the person
//! themselves, their name, email, password or two-factor, is only open to a company that has them to itself.
//! Otherwise one company's administrator could take over someone's access to another.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// How many companies this person is in, which needs looking past this company's own view for a moment.
async fn companies_of(c: &mut PgConnection, ctx: &Ctx, user: Uuid) -> Result<i64> {
    sqlx::query("select set_config('app.user_id', $1, true), set_config('app.tenant_id', '', true)").bind(user.to_string()).execute(&mut *c).await?;
    let n: i64 = sqlx::query_scalar("select count(*) from memberships where user_id = $1").bind(user).fetch_one(&mut *c).await?;
    sqlx::query("select set_config('app.user_id', $1, true), set_config('app.tenant_id', $2, true)").bind(ctx.user_id.to_string()).bind(ctx.tenant_id.to_string()).execute(&mut *c).await?;
    Ok(n)
}

async fn member(c: &mut PgConnection, id: Uuid) -> Result<sqlx::postgres::PgRow> {
    sqlx::query("select m.user_id, m.active, u.name, u.email, u.password_hash in ('!sso-only', '!directory') as sso_only from memberships m join users u on u.id = m.user_id where m.id = $1 and m.tenant_id = app_tenant() for update of m").bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)
}

/// Changes to the person themselves are for whoever looks after every company they are in.
async fn only_here(st: &AppState, ctx: &Ctx, user: Uuid) -> Result<()> {
    if !crate::identity::controls_account(st, ctx, user).await? {
        return rule("This person also belongs to another company you don't administer, so only they can change their own account.");
    }
    Ok(())
}

pub async fn list(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let people = sqlx::query(
        "select m.id, m.user_id, m.role_id, m.active, m.party_id, m.created_at, u.name, u.email, u.totp_enabled, u.managed_by = app_tenant() as managed, u.auth_source, r.name as role, b.name as customer,
                (select max(s.last_seen_at) from sessions s where s.user_id = u.id) as last_seen
         from memberships m join users u on u.id = m.user_id join roles r on r.id = m.role_id left join business_accounts b on b.id = m.party_id
         where m.tenant_id = app_tenant() order by (m.party_id is not null), lower(u.name)",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut rows = vec![];
    for p in &people {
        let user: Uuid = p.get("user_id");
        let shared = companies_of(&mut tx, &ctx, user).await? > 1 && !crate::identity::controls_account(&st, &ctx, user).await?;
        rows.push(json!({"managed": p.get::<Option<bool>, _>("managed").unwrap_or(false), "signs_in_with": p.get::<String, _>("auth_source"), "id": p.get::<Uuid, _>("id"), "user_id": user, "name": p.get::<String, _>("name"), "email": p.get::<String, _>("email"), "role_id": p.get::<Uuid, _>("role_id"), "role": p.get::<String, _>("role"), "active": p.get::<bool, _>("active"), "customer": p.get::<Option<String>, _>("customer"), "two_factor": p.get::<bool, _>("totp_enabled"), "last_seen": p.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_seen"), "shared": shared, "you": user == ctx.user_id}));
    }
    let invites: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', i.id, 'email', i.email, 'name', i.name, 'role', r.name, 'expires_at', i.expires_at, 'customer', b.name, 'role_id', i.role_id, 'branch_ids', i.branch_ids) from invites i join roles r on r.id = i.role_id left join business_accounts b on b.id = i.party_id where i.accepted_at is null and i.expires_at > now() order by i.email",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"people": rows, "invites": invites})))
}

#[derive(Deserialize)]
pub struct Edit {
    pub name: Option<String>,
    pub email: Option<String>,
    pub role_id: Option<Uuid>,
    pub active: Option<bool>,
}

pub async fn edit(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<Edit>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let m = member(&mut tx, id).await?;
    let user: Uuid = m.get("user_id");
    if user == ctx.user_id && b.active == Some(false) {
        return rule("You can't switch off your own access.");
    }
    if let Some(role) = b.role_id {
        let known: bool = sqlx::query_scalar("select exists(select 1 from roles where id = $1)").bind(role).fetch_one(&mut *tx).await?;
        if !known {
            return rule("Choose one of this company's roles.");
        }
        sqlx::query("update memberships set role_id = $2, version = version + 1 where id = $1").bind(id).bind(role).execute(&mut *tx).await?;
    }
    if let Some(on) = b.active {
        if on {
            crate::tenants::seat_to_switch_on(&mut tx, &st, ctx.tenant_id, user).await?;
        }
        sqlx::query("update memberships set active = $2, version = version + 1 where id = $1").bind(id).bind(on).execute(&mut *tx).await?;
    }
    let name = b.name.as_deref().map(str::trim);
    let email = b.email.as_deref().map(|e| e.trim().to_lowercase());
    let renames = name.is_some_and(|n| n != m.get::<String, _>("name"));
    let moves = email.as_deref().is_some_and(|e| e != m.get::<String, _>("email").to_lowercase());
    if renames || moves {
        only_here(&st, &ctx, user).await?;
    }
    if renames {
        let n = name.unwrap_or_default();
        if n.is_empty() {
            return rule("Enter their name.");
        }
        sqlx::query("update users set name = $2 where id = $1").bind(user).bind(n).execute(&mut *tx).await?;
    }
    if moves {
        let e = email.as_deref().unwrap_or_default();
        if !e.contains('@') || e.contains(char::is_whitespace) {
            return rule("Enter a valid email address.");
        }
        let taken: bool = sqlx::query_scalar("select exists(select 1 from users where lower(email) = $1 and id <> $2)").bind(e).bind(user).fetch_one(&mut *tx).await?;
        if taken {
            return rule("Someone already has an account with that email address.");
        }
        sqlx::query("update users set email = $2 where id = $1").bind(user).bind(e).execute(&mut *tx).await?;
        // Whoever was signed in as the old address has to sign in again.
        sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *tx).await?;
    }
    crate::crud::ensure_admin_remains(&mut tx).await?;
    gl::audit(&mut tx, &ctx, "memberships", Some(id), "edit user", None, Some(&json!({"role_id": b.role_id, "active": b.active, "renamed": renames, "email_changed": moves}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Takes someone out of this company. If it was the only one they were in, the account goes too.
/// What they did stays on record: documents and the audit trail keep the name they had at the time.
pub async fn delete(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let m = member(&mut tx, id).await?;
    let user: Uuid = m.get("user_id");
    if user == ctx.user_id {
        return rule("You can't remove yourself. Ask another administrator.");
    }
    let last = companies_of(&mut tx, &ctx, user).await? <= 1;
    remove_membership(&mut tx, id, user).await?;
    if last {
        sqlx::query("delete from users where id = $1").bind(user).execute(&mut *tx).await?;
    } else {
        sqlx::query("update sessions set active_tenant_id = null where user_id = $1 and active_tenant_id = $2").bind(user).bind(ctx.tenant_id).execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "memberships", Some(id), "remove user", None, Some(&json!({"name": m.get::<String, _>("name"), "account_deleted": last}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true, "account_deleted": last})))
}

async fn remove_membership(c: &mut PgConnection, id: Uuid, user: Uuid) -> Result<()> {
    sqlx::query("delete from branch_access where membership_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query("delete from approval_delegates where from_membership_id = $1 or to_membership_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query("delete from user_favourites where user_id = $1").bind(user).execute(&mut *c).await?;
    sqlx::query("delete from api_tokens where user_id = $1").bind(user).execute(&mut *c).await?;
    sqlx::query("delete from memberships where id = $1").bind(id).execute(&mut *c).await?;
    crate::crud::ensure_admin_remains(&mut *c).await
}

/// Takes someone out of this company, closing their account if it was their only one.
pub async fn leave_or_close(c: &mut PgConnection, ctx: &Ctx, id: Uuid, user: Uuid) -> Result<()> {
    let last = companies_of(&mut *c, ctx, user).await? <= 1;
    remove_membership(&mut *c, id, user).await?;
    if last {
        sqlx::query("delete from users where id = $1").bind(user).execute(&mut *c).await?;
    } else {
        sqlx::query("update sessions set active_tenant_id = null where user_id = $1 and active_tenant_id = $2").bind(user).bind(ctx.tenant_id).execute(&mut *c).await?;
    }
    Ok(())
}

/// Takes someone out of one company while they stay in others. Their only company goes through the Users page,
/// which also closes the account.
pub async fn leave_company(c: &mut PgConnection, ctx: &Ctx, id: Uuid, user: Uuid) -> Result<()> {
    if companies_of(&mut *c, ctx, user).await? <= 1 {
        return rule("This is their only company. To remove them altogether, use the Users page.");
    }
    remove_membership(&mut *c, id, user).await?;
    sqlx::query("update sessions set active_tenant_id = null where user_id = $1 and active_tenant_id = $2").bind(user).bind(ctx.tenant_id).execute(&mut *c).await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct EditInvite {
    pub role_id: Uuid,
    pub name: Option<String>,
    pub branch_ids: Vec<Uuid>,
}

/// What someone will get can be changed right up until they accept.
pub async fn edit_invite(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<EditInvite>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let done = sqlx::query("update invites set role_id = $2, name = $3, branch_ids = $4 where id = $1 and accepted_at is null").bind(id).bind(b.role_id).bind(b.name.as_deref().map(str::trim).filter(|n| !n.is_empty())).bind(&b.branch_ids).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(crate::error::AppError::NotFound);
    }
    gl::audit(&mut tx, &ctx, "invites", Some(id), "edit", None, Some(&json!({"role_id": b.role_id}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// A link for them to choose a new password, emailed if mail is set up. It's for them, so nobody sees their password.
pub async fn reset_password(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let m = member(&mut tx, id).await?;
    let user: Uuid = m.get("user_id");
    only_here(&st, &ctx, user).await?;
    if m.get::<bool, _>("sso_only") {
        return rule("This person signs in through your company's identity provider, so there's no password here to reset.");
    }
    let token = new_token();
    sqlx::query("insert into password_resets (token_hash, user_id, expires_at) values ($1,$2, now() + interval '1 hour')").bind(sha256_hex(&token)).bind(user).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "memberships", Some(id), "password reset", None, None).await?;
    tx.commit().await?;
    let path = format!("/#/reset/{token}");
    let email: String = m.get("email");
    let mut emailed = false;
    let can_mail = crate::mailbox::enabled(&st, ctx.tenant_id).await;
    if let Some(origin) = st.cfg.public_origin.as_ref().filter(|_| can_mail) {
        let body = format!("{} has asked for your Keelson password to be reset. Use this link within an hour to choose a new one:\n\n{origin}{path}", ctx.user_name);
        match crate::mailbox::send(&st, ctx.tenant_id, "notices", &email, "Reset your Keelson password", body, None).await {
            Ok(()) => emailed = true,
            Err(e) => tracing::error!("reset email failed: {e:#}"),
        }
    }
    Ok(Json(json!({"path": path, "emailed": emailed})))
}

/// For someone who has lost their authenticator. They sign in again and can set it up afresh.
pub async fn reset_two_factor(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let m = member(&mut tx, id).await?;
    let user: Uuid = m.get("user_id");
    only_here(&st, &ctx, user).await?;
    sqlx::query("update users set totp_enabled = false, totp_secret_enc = null, totp_last_step = null where id = $1").bind(user).execute(&mut *tx).await?;
    sqlx::query("delete from recovery_codes where user_id = $1").bind(user).execute(&mut *tx).await?;
    sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "memberships", Some(id), "two-factor reset", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn cancel_invite(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    let n = sqlx::query("delete from invites where id = $1 and accepted_at is null").bind(id).execute(&mut *tx).await?.rows_affected();
    if n == 0 {
        return Err(AppError::NotFound);
    }
    gl::audit(&mut tx, &ctx, "invites", Some(id), "cancel", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// The pages this person keeps to hand.
pub async fn favourites(c: &mut PgConnection, user: Uuid) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar("select jsonb_build_object('path', path, 'label', label) from user_favourites where user_id = $1 order by line_no, label").bind(user).fetch_all(&mut *c).await?)
}

#[derive(Deserialize)]
pub struct Favourite {
    pub path: String,
    pub label: String,
}

/// Only pages inside the app can be pinned: a pin is a link the app will show, so it can't be allowed to go anywhere else.
fn safe_path(p: &str) -> bool {
    p.starts_with("#/") && p.len() <= 200 && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '/' | '-' | '_'))
}

pub async fn save_favourites(ctx: Ctx, State(st): State<AppState>, Json(list): Json<Vec<Favourite>>) -> Result<Json<Value>> {
    if list.len() > 50 {
        return rule("That's a lot of favourites. Keep it to 50.");
    }
    if list.iter().any(|f| !safe_path(&f.path) || f.label.trim().is_empty() || f.label.chars().count() > 120) {
        return rule("That page can't be pinned.");
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from user_favourites where user_id = $1").bind(ctx.user_id).execute(&mut *tx).await?;
    for (i, f) in list.iter().enumerate() {
        sqlx::query("insert into user_favourites (user_id, path, label, line_no) values ($1,$2,$3,$4) on conflict (tenant_id, user_id, path) do nothing").bind(ctx.user_id).bind(&f.path).bind(f.label.trim()).bind(i as i32).execute(&mut *tx).await?;
    }
    let saved = favourites(&mut tx, ctx.user_id).await?;
    tx.commit().await?;
    Ok(Json(json!({"favourites": saved})))
}

/// How wide this person likes the columns, list by list.
pub async fn list_widths(c: &mut PgConnection, user: Uuid) -> Result<Value> {
    Ok(sqlx::query_scalar::<_, Value>("select coalesce(jsonb_object_agg(resource, widths), '{}') from user_list_widths where user_id = $1").bind(user).fetch_one(&mut *c).await?)
}

/// Saves one table's column widths for this person. An empty list goes back to fitting the page.
pub async fn save_list_widths(ctx: Ctx, State(st): State<AppState>, Path(resource): Path<String>, Json(b): Json<serde_json::Map<String, Value>>) -> Result<Json<Value>> {
    // A list is saved under its screen's name, and any other table under the page it is on.
    if resource.is_empty() || resource.len() > 120 || !resource.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-')) {
        return rule("Those column widths can't be saved.");
    }
    if b.len() > 100 || b.iter().any(|(k, v)| k.len() > 80 || !v.as_i64().is_some_and(|w| (40..=2000).contains(&w))) {
        return rule("Those column widths can't be saved.");
    }
    let mut tx = ctx.begin(&st).await?;
    if b.is_empty() {
        sqlx::query("delete from user_list_widths where user_id = $1 and resource = $2").bind(ctx.user_id).bind(&resource).execute(&mut *tx).await?;
    } else {
        let kept: i64 = sqlx::query_scalar("select count(*) from user_list_widths where user_id = $1 and resource <> $2").bind(ctx.user_id).bind(&resource).fetch_one(&mut *tx).await?;
        if kept >= 500 {
            return rule("Those column widths can't be saved.");
        }
        sqlx::query("insert into user_list_widths (user_id, resource, widths) values ($1,$2,$3) on conflict (tenant_id, user_id, resource) do update set widths = $3").bind(ctx.user_id).bind(&resource).bind(Value::Object(b)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pins_stay_inside_the_app() {
        assert!(safe_path("#/r/customers"));
        assert!(safe_path("#/report/job_cost"));
        for bad in ["javascript:alert(1)", "https://evil.example", "//evil.example", "#/r/x?y=1", "#/<img>", ""] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
