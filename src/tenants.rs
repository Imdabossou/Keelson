//! Companies a person works across. Each company is sealed off by the database; what lives here is telling a test
//! company from a real one, and letting someone who administers several decide who gets into which. Every change
//! is made as that person in the company it affects, with that company's own rules for who may do what.
use crate::AppState;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::{db, gl};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::BTreeMap;
use uuid::Uuid;

/// What a test company says when something would have left the building.
pub const NOT_SENT: &str = "This is a test company, so nothing is sent outside Keelson.";

/// A company whose kind can't be read counts as a test company: better something unsent than sent by mistake.
pub async fn is_test(st: &AppState, tenant: Uuid) -> bool {
    let read = async {
        let mut tx = st.pool.begin().await?;
        sqlx::query("select set_config('app.tenant_id', $1, true)").bind(tenant.to_string()).execute(&mut *tx).await?;
        let kind: String = sqlx::query_scalar("select kind from tenants where id = $1").bind(tenant).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok::<String, sqlx::Error>(kind)
    };
    read.await.map(|k| k == "test").unwrap_or(true)
}

/// Someone may start a new company if they have none yet, or can administer one, or a role says so.
/// A customer in a portal can't, and neither can staff unless their company lets them.
pub async fn can_create_company(st: &AppState, user: Uuid, sso: Option<Uuid>) -> Result<bool> {
    if sso.is_some() {
        return Ok(false);
    }
    let mut tx = db::user_tx(&st.pool, Some(user)).await?;
    let companies: Vec<Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1 and active").bind(user).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    if companies.is_empty() {
        return Ok(true);
    }
    for company in companies {
        let mut tx = db::tenant_tx(&st.pool, company, user).await?;
        let row = sqlx::query("select r.perms, m.party_id from memberships m join roles r on r.id = m.role_id where m.user_id = $1 and m.active").bind(user).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let Some(row) = row else { continue };
        if row.get::<Option<Uuid>, _>("party_id").is_some() {
            continue;
        }
        let perms: Vec<String> = row.get("perms");
        if perms.iter().any(|p| matches!(p.as_str(), "*" | "admin.*" | "admin.write" | "companies.create")) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The companies this person can see access for, each as they are in that company, from where they are now.
/// One that refuses them, because of its address limits, a lapsed plan or their role, is simply left out.
async fn administered(st: &AppState, headers: &HeaderMap) -> Result<Vec<(Ctx, String, String)>> {
    ctx::check_origin(st, &Method::POST, headers)?;
    let su = ctx::session_user(st, headers).await?;
    su.need_full_session()?;
    let mut tx = db::user_tx(&st.pool, Some(su.user_id)).await?;
    let rows = sqlx::query(
        "select t.id, t.name, t.kind from memberships m join tenants t on t.id = m.tenant_id
         where m.user_id = $1 and m.active and m.party_id is null and ($2::uuid is null or t.id = $2) order by t.name",
    )
    .bind(su.user_id)
    .bind(su.sso_tenant)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut out = vec![];
    for r in rows {
        let Ok(c) = ctx::load(st, su.user_id, su.name.clone(), r.get("id")).await else { continue };
        if c.check_address(st, headers).is_ok() && c.can("admin.read") {
            out.push((c, r.get("name"), r.get("kind")));
        }
    }
    Ok(out)
}

/// Who can get into which of the companies this person administers.
pub async fn access(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<Value>> {
    let companies = administered(&st, &headers).await?;
    if companies.is_empty() {
        return Err(AppError::Forbidden("Your role does not allow this.".into()));
    }
    let mut people: BTreeMap<Uuid, Value> = BTreeMap::new();
    let mut list = vec![];
    for (c, name, kind) in &companies {
        let mut tx = c.begin(&st).await?;
        let roles = sqlx::query("select id, name from roles order by name").fetch_all(&mut *tx).await?;
        let members = sqlx::query(
            "select m.user_id, m.role_id, r.name as role, m.active, u.name, u.email from memberships m join roles r on r.id = m.role_id join users u on u.id = m.user_id where m.party_id is null",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for m in members {
            let user: Uuid = m.get("user_id");
            let person = people.entry(user).or_insert_with(|| json!({"id": user, "name": m.get::<String, _>("name"), "email": m.get::<String, _>("email"), "access": {}, "you": user == c.user_id}));
            person["access"][c.tenant_id.to_string()] = json!({"role_id": m.get::<Uuid, _>("role_id"), "role": m.get::<String, _>("role"), "active": m.get::<bool, _>("active")});
        }
        list.push(json!({
            "id": c.tenant_id, "name": name, "kind": kind, "can_edit": c.can("admin.write") && !c.read_only,
            "roles": roles.iter().map(|r| json!({"id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name")})).collect::<Vec<_>>(),
        }));
    }
    let mut people: Vec<Value> = people.into_values().collect();
    people.sort_by_key(|p| p["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(Json(json!({"companies": list, "people": people})))
}

#[derive(Deserialize)]
pub struct AccessChange {
    pub user_id: Uuid,
    pub tenant_id: Uuid,
    /// None takes them out of that company.
    pub role_id: Option<Uuid>,
}

/// Is this someone already in a company this administrator looks after? Without this, anyone who could guess a
/// user's id could pull them into a company with no invitation.
async fn known_to(st: &AppState, companies: &[(Ctx, String, String)], user: Uuid) -> Result<bool> {
    for (c, _, _) in companies {
        let mut tx = c.begin(st).await?;
        let found: bool = sqlx::query_scalar("select exists(select 1 from memberships where user_id = $1 and party_id is null)").bind(user).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn seats_left(c: &mut PgConnection, st: &AppState, tenant: Uuid) -> Result<()> {
    let (used, max): (i64, i32) = sqlx::query_as(
        "select (select count(*) from memberships where active and party_id is null), p.max_users from tenants t join plans p on p.code = t.plan_code where t.id = $1",
    )
    .bind(tenant)
    .fetch_one(&mut *c)
    .await?;
    if used >= i64::from(max) && !st.cfg.self_hosted {
        return rule(format!("That company's plan allows {max} users. Upgrade it or remove someone first."));
    }
    Ok(())
}

/// Switching someone back on takes a seat, just as adding them does. Portal customers don't use one.
pub async fn seat_to_switch_on(c: &mut PgConnection, st: &AppState, tenant: Uuid, user: Uuid) -> Result<()> {
    let off: bool = sqlx::query_scalar("select exists(select 1 from memberships where tenant_id = $1 and user_id = $2 and not active and party_id is null)").bind(tenant).bind(user).fetch_one(&mut *c).await?;
    if off { seats_left(c, st, tenant).await } else { Ok(()) }
}

pub async fn set_access(State(st): State<AppState>, headers: HeaderMap, Json(b): Json<AccessChange>) -> Result<Json<Value>> {
    let companies = administered(&st, &headers).await?;
    let Some((c, _, _)) = companies.iter().find(|(c, _, _)| c.tenant_id == b.tenant_id) else { return Err(AppError::NotFound) };
    c.need("admin.write")?;
    if !known_to(&st, &companies, b.user_id).await? {
        return Err(AppError::NotFound);
    }
    let mut tx = c.begin(&st).await?;
    let current = sqlx::query("select id, party_id, role_id from memberships where user_id = $1").bind(b.user_id).fetch_optional(&mut *tx).await?;
    if current.as_ref().is_some_and(|m| m.get::<Option<Uuid>, _>("party_id").is_some()) {
        return rule("That person is a portal customer in this company, which is managed on their customer record.");
    }
    match (b.role_id, current) {
        (Some(role), Some(m)) => {
            let known: bool = sqlx::query_scalar("select exists(select 1 from roles where id = $1)").bind(role).fetch_one(&mut *tx).await?;
            if !known {
                return rule("That role isn't in this company.");
            }
            sqlx::query("update memberships set role_id = $2 where id = $1").bind(m.get::<Uuid, _>("id")).bind(role).execute(&mut *tx).await?;
            crate::crud::ensure_admin_remains(&mut tx).await?;
            gl::audit(&mut tx, c, "memberships", Some(m.get("id")), "change access", None, Some(&json!({"user": b.user_id, "role": role}))).await?;
        }
        (Some(role), None) => {
            let known: bool = sqlx::query_scalar("select exists(select 1 from roles where id = $1)").bind(role).fetch_one(&mut *tx).await?;
            if !known {
                return rule("That role isn't in this company.");
            }
            seats_left(&mut tx, &st, c.tenant_id).await?;
            let id: Uuid = sqlx::query_scalar("insert into memberships (user_id, role_id) values ($1,$2) returning id").bind(b.user_id).bind(role).fetch_one(&mut *tx).await?;
            gl::audit(&mut tx, c, "memberships", Some(id), "give access", None, Some(&json!({"user": b.user_id, "role": role}))).await?;
        }
        (None, Some(m)) => {
            if b.user_id == c.user_id {
                return rule("You can't take yourself out. Ask another administrator.");
            }
            let id: Uuid = m.get("id");
            crate::users::leave_company(&mut tx, c, id, b.user_id).await?;
            gl::audit(&mut tx, c, "memberships", Some(id), "take away access", None, Some(&json!({"user": b.user_id}))).await?;
        }
        (None, None) => {}
    }
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_message_says_nothing_went_out() {
        assert!(super::NOT_SENT.contains("test company"));
    }
}
