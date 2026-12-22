//! SCIM 2.0: a company's identity provider, such as Entra or Okta, keeps its people here up to date by itself. People
//! it adds are managed, on a domain the company has proved it owns, and arrive through single sign-on with their role
//! already decided. It reaches nothing else: not guests, not other companies, not anyone's password.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result};
use crate::identity::{NewPerson, add_managed, holder};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

const USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
const LIST: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";
const ERROR: &str = "urn:ietf:params:scim:api:messages:2.0:Error";
const MAX_RESULTS: i64 = 200;

fn reply(status: StatusCode, body: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/scim+json")], body.to_string()).into_response()
}

fn problem(status: StatusCode, kind: Option<&str>, detail: &str) -> Response {
    let mut body = json!({"schemas": [ERROR], "detail": detail, "status": status.as_u16().to_string()});
    if let Some(k) = kind {
        body["scimType"] = json!(k);
    }
    reply(status, &body)
}

/// SCIM has its own shape for errors, which identity providers read, so ours are turned into it.
fn as_scim(e: AppError) -> Response {
    match e {
        AppError::Unauthorized => problem(StatusCode::UNAUTHORIZED, None, "That token isn't valid."),
        AppError::NotFound => problem(StatusCode::NOT_FOUND, None, "There is nothing with that id."),
        AppError::Forbidden(m) => problem(StatusCode::FORBIDDEN, None, &m),
        AppError::TooMany => problem(StatusCode::TOO_MANY_REQUESTS, None, "Too many requests."),
        AppError::Conflict(m) => problem(StatusCode::CONFLICT, Some("uniqueness"), &m),
        AppError::Rule(m) | AppError::BadRequest(m) => problem(StatusCode::BAD_REQUEST, Some("invalidValue"), &m),
        AppError::Internal(err) => {
            tracing::error!("scim: {err:#}");
            problem(StatusCode::INTERNAL_SERVER_ERROR, None, "Something went wrong.")
        }
    }
}

fn done(r: Result<Response>) -> Response {
    r.unwrap_or_else(as_scim)
}

/// The token says which company this is, and the company is what it acts as from here on.
async fn caller(st: &AppState, headers: &HeaderMap) -> Result<Ctx> {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).ok_or(AppError::Unauthorized)?;
    let hash = sha256_hex(token.trim());
    st.limiter.hit(&format!("scim:{hash}"), 1200, std::time::Duration::from_secs(60))?;
    let company: Option<Uuid> = sqlx::query_scalar("update scim_tokens set last_used_at = now() where token_hash = $1 returning company").bind(&hash).fetch_optional(&st.pool).await?;
    let company = company.ok_or(AppError::Unauthorized)?;
    ctx::system(st, company, "Identity provider").await
}

fn parse(body: &Bytes) -> Result<Value> {
    serde_json::from_slice(body).map_err(|_| AppError::BadRequest("That isn't valid JSON.".into()))
}

// ---------- reading a filter

/// The one form of filter identity providers rely on: `attribute eq "value"`.
fn eq_filter(q: &HashMap<String, String>) -> std::result::Result<Option<(String, String)>, ()> {
    let Some(f) = q.get("filter").map(|f| f.trim()).filter(|f| !f.is_empty()) else { return Ok(None) };
    let mut parts = f.splitn(3, char::is_whitespace);
    let (Some(attr), Some(op), Some(value)) = (parts.next(), parts.next(), parts.next()) else { return Err(()) };
    let value = value.trim();
    if !op.eq_ignore_ascii_case("eq") || value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return Err(());
    }
    Ok(Some((attr.to_ascii_lowercase(), value[1..value.len() - 1].replace("\\\"", "\""))))
}

fn bad_filter() -> Response {
    problem(StatusCode::BAD_REQUEST, Some("invalidFilter"), "Only filters of the form: attribute eq \"value\" are supported.")
}

fn paging(q: &HashMap<String, String>) -> (i64, i64) {
    let start = q.get("startIndex").and_then(|s| s.parse::<i64>().ok()).unwrap_or(1).max(1);
    let count = q.get("count").and_then(|s| s.parse::<i64>().ok()).unwrap_or(MAX_RESULTS).clamp(0, MAX_RESULTS);
    (start, count)
}

fn listing(total: i64, start: i64, resources: Vec<Value>) -> Value {
    json!({"schemas": [LIST], "totalResults": total, "startIndex": start, "itemsPerPage": resources.len(), "Resources": resources})
}

// ---------- people

const PERSON: &str = "select u.id, u.email, u.name, u.scim_external_id, m.active from users u join memberships m on m.user_id = u.id where u.managed_by = $1 and m.party_id is null";

fn person_json(r: &sqlx::postgres::PgRow) -> Value {
    let (id, email, name): (Uuid, String, String) = (r.get("id"), r.get("email"), r.get("name"));
    let (given, family) = name.split_once(' ').map_or((name.as_str(), ""), |(g, f)| (g, f));
    json!({
        "schemas": [USER], "id": id, "externalId": r.get::<Option<String>, _>("scim_external_id"), "userName": email, "displayName": name,
        "name": {"formatted": name, "givenName": given, "familyName": family},
        "emails": [{"value": email, "primary": true, "type": "work"}],
        "active": r.get::<bool, _>("active"),
        "meta": {"resourceType": "User", "location": format!("/api/scim/v2/Users/{id}")},
    })
}

async fn read_person(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<sqlx::postgres::PgRow> {
    sqlx::query(sqlx::AssertSqlSafe(format!("{PERSON} and u.id = $2"))).bind(ctx.tenant_id).bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)
}

fn text_of(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
}

/// Some identity providers send true, others "True".
fn flag_of(v: &Value) -> Option<bool> {
    v.as_bool().or_else(|| v.as_str().and_then(|s| s.to_ascii_lowercase().parse().ok()))
}

fn email_in(body: &Value) -> Option<String> {
    text_of(&body["userName"]).or_else(|| {
        let list = body["emails"].as_array()?;
        list.iter().find(|e| e["primary"] == true).or(list.first()).and_then(|e| text_of(&e["value"]))
    }).map(|e| e.to_lowercase())
}

fn name_in(body: &Value) -> Option<String> {
    text_of(&body["displayName"]).or_else(|| text_of(&body["name"]["formatted"])).or_else(|| {
        let joined = format!("{} {}", body["name"]["givenName"].as_str().unwrap_or(""), body["name"]["familyName"].as_str().unwrap_or(""));
        text_of(&json!(joined))
    })
}

/// A person's details as they should now be. Only what is set changes.
#[derive(Default)]
struct Changes {
    email: Option<String>,
    name: Option<String>,
    given: Option<String>,
    family: Option<String>,
    active: Option<bool>,
    external: Option<Option<String>>,
}

async fn apply(c: &mut PgConnection, st: &AppState, ctx: &Ctx, user: Uuid, ch: Changes) -> Result<()> {
    if let Some(email) = &ch.email {
        if holder(&mut *c, email).await? != Some(ctx.tenant_id) {
            return Err(AppError::Rule(format!("{email} isn't on a domain this company has proved it owns.")));
        }
        let taken: bool = sqlx::query_scalar("select exists(select 1 from users where lower(email) = $1 and id <> $2)").bind(email).bind(user).fetch_one(&mut *c).await?;
        if taken {
            return Err(AppError::Conflict(format!("{email} already has an account.")));
        }
        let moved = sqlx::query("update users set email = $2 where id = $1 and lower(email) <> $2").bind(user).bind(email).execute(&mut *c).await?;
        // Whoever was signed in as the old address has to sign in again.
        if moved.rows_affected() > 0 {
            sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *c).await?;
        }
    }
    let mut name = ch.name;
    if ch.given.is_some() || ch.family.is_some() {
        let now: String = sqlx::query_scalar("select name from users where id = $1").bind(user).fetch_one(&mut *c).await?;
        let (g, f) = now.split_once(' ').map_or((now.as_str(), ""), |(g, f)| (g, f));
        name = Some(format!("{} {}", ch.given.as_deref().unwrap_or(g), ch.family.as_deref().unwrap_or(f)).trim().to_string());
    }
    if let Some(n) = name {
        sqlx::query("update users set name = $2 where id = $1").bind(user).bind(n).execute(&mut *c).await?;
    }
    if let Some(ext) = ch.external {
        sqlx::query("update users set scim_external_id = $2 where id = $1").bind(user).bind(ext).execute(&mut *c).await?;
    }
    if let Some(on) = ch.active {
        if on {
            crate::tenants::seat_to_switch_on(&mut *c, st, ctx.tenant_id, user).await?;
        }
        sqlx::query("update memberships set active = $2 where user_id = $1").bind(user).bind(on).execute(&mut *c).await?;
        if !on {
            // Out straight away, not when their session happens to run out.
            sqlx::query("delete from sessions where user_id = $1").bind(user).execute(&mut *c).await?;
            crate::crud::ensure_admin_remains(&mut *c).await.map_err(|_| AppError::Conflict("That would leave this company with no administrator.".into()))?;
        }
    }
    Ok(())
}

async fn default_role(c: &mut PgConnection) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar::<_, Option<Uuid>>("select default_role_id from scim_settings").fetch_optional(&mut *c).await?.flatten())
}

pub async fn users_list(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let found = async {
        let ctx = caller(&st, &headers).await?;
        let filter = match eq_filter(&q) {
            Ok(f) => f,
            Err(()) => return Ok(bad_filter()),
        };
        let (start, count) = paging(&q);
        let (condition, value) = match &filter {
            None => ("true", String::new()),
            Some((a, v)) if a == "username" || a == "emails.value" || a == "emails" => ("lower(u.email) = lower($2)", v.clone()),
            Some((a, v)) if a == "externalid" => ("u.scim_external_id = $2", v.clone()),
            Some(_) => return Ok(problem(StatusCode::BAD_REQUEST, Some("invalidFilter"), "That attribute can't be filtered on.")),
        };
        let mut tx = ctx.begin(&st).await?;
        let bind_value = filter.is_some();
        let sql = format!("{PERSON} and {condition} order by u.email");
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(ctx.tenant_id);
        if bind_value {
            query = query.bind(&value);
        }
        let rows = query.fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let total = rows.len() as i64;
        let page = rows.iter().skip(usize::try_from(start - 1).unwrap_or(0)).take(usize::try_from(count).unwrap_or(0)).map(person_json).collect();
        Ok(reply(StatusCode::OK, &listing(total, start, page)))
    };
    done(found.await)
}

pub async fn users_get(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Response {
    let found = async {
        let ctx = caller(&st, &headers).await?;
        let mut tx = ctx.begin(&st).await?;
        let r = read_person(&mut tx, &ctx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &person_json(&r)))
    };
    done(found.await)
}

pub async fn users_create(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let Some(email) = email_in(&b) else { return Err(AppError::Rule("userName is required.".into())) };
        let name = name_in(&b).unwrap_or_else(|| email.clone());
        let mut tx = ctx.begin(&st).await?;
        let exists: bool = sqlx::query_scalar("select exists(select 1 from users where lower(email) = $1)").bind(&email).fetch_one(&mut *tx).await?;
        if exists {
            return Err(AppError::Conflict(format!("{email} already has an account.")));
        }
        let Some(role) = default_role(&mut tx).await? else {
            return Err(AppError::Rule("Choose the role for new people under Sign-in and directory first.".into()));
        };
        let (user, _) = add_managed(&mut tx, &st, &ctx, NewPerson { email: &email, name: &name, role, branches: &[], source: "sso", hash: "!sso-only", must_change: false, dn: None }).await?;
        let ch = Changes { external: Some(text_of(&b["externalId"])), active: b.get("active").and_then(flag_of).filter(|on| !on), ..Changes::default() };
        apply(&mut tx, &st, &ctx, user, ch).await?;
        let r = read_person(&mut tx, &ctx, user).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::CREATED, &person_json(&r)))
    };
    done(made.await)
}

pub async fn users_replace(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let mut tx = ctx.begin(&st).await?;
        read_person(&mut tx, &ctx, id).await?;
        let ch = Changes { email: email_in(&b), name: name_in(&b), active: b.get("active").and_then(flag_of), external: b.get("externalId").map(text_of), ..Changes::default() };
        apply(&mut tx, &st, &ctx, id, ch).await?;
        let r = read_person(&mut tx, &ctx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &person_json(&r)))
    };
    done(made.await)
}

/// One change from a PATCH. Identity providers differ on capitals and on whether the path is in the value.
fn person_op(ch: &mut Changes, path: &str, value: &Value) -> Result<()> {
    let bad = || AppError::Rule("That value can't be used.".into());
    match path.to_ascii_lowercase().as_str() {
        "active" => ch.active = Some(flag_of(value).ok_or_else(bad)?),
        "username" => ch.email = Some(text_of(value).ok_or_else(bad)?.to_lowercase()),
        "displayname" | "name.formatted" => ch.name = Some(text_of(value).ok_or_else(bad)?),
        "name.givenname" => ch.given = Some(text_of(value).ok_or_else(bad)?),
        "name.familyname" => ch.family = Some(text_of(value).ok_or_else(bad)?),
        "externalid" => ch.external = Some(text_of(value)),
        p if p.starts_with("emails") => {
            let v = value.as_array().and_then(|l| l.first()).map_or(value, |f| &f["value"]);
            ch.email = Some(text_of(v).ok_or_else(bad)?.to_lowercase());
        }
        "name" => {
            if let Some(g) = text_of(&value["givenName"]) { ch.given = Some(g); }
            if let Some(f) = text_of(&value["familyName"]) { ch.family = Some(f); }
            if let Some(n) = text_of(&value["formatted"]) { ch.name = Some(n); }
        }
        // Anything else an identity provider sends, such as a job title, isn't kept here.
        _ => {}
    }
    Ok(())
}

pub async fn users_patch(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let Some(ops) = b["Operations"].as_array() else { return Err(AppError::Rule("Operations is required.".into())) };
        let mut ch = Changes::default();
        for op in ops {
            let kind = op["op"].as_str().unwrap_or("").to_ascii_lowercase();
            if kind != "replace" && kind != "add" {
                continue;
            }
            match op["path"].as_str() {
                Some(path) => person_op(&mut ch, path, &op["value"])?,
                None => {
                    if let Some(fields) = op["value"].as_object() {
                        for (k, v) in fields {
                            person_op(&mut ch, k, v)?;
                        }
                    }
                }
            }
        }
        let mut tx = ctx.begin(&st).await?;
        read_person(&mut tx, &ctx, id).await?;
        apply(&mut tx, &st, &ctx, id, ch).await?;
        let r = read_person(&mut tx, &ctx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &person_json(&r)))
    };
    done(made.await)
}

pub async fn users_delete(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let mut tx = ctx.begin(&st).await?;
        read_person(&mut tx, &ctx, id).await?;
        let member: Uuid = sqlx::query_scalar("select id from memberships where user_id = $1").bind(id).fetch_one(&mut *tx).await?;
        crate::users::leave_or_close(&mut tx, &ctx, member, id).await.map_err(|_| AppError::Conflict("That would leave this company with no administrator.".into()))?;
        crate::gl::audit(&mut tx, &ctx, "memberships", Some(member), "removed by identity provider", None, Some(&json!({"user": id}))).await?;
        tx.commit().await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    done(made.await)
}

// ---------- groups, which decide roles

fn group_json(id: Uuid, name: &str, external: Option<String>, members: Vec<(Uuid, String)>) -> Value {
    json!({
        "schemas": [GROUP], "id": id, "displayName": name, "externalId": external,
        "members": members.iter().map(|(u, n)| json!({"value": u, "display": n})).collect::<Vec<_>>(),
        "meta": {"resourceType": "Group", "location": format!("/api/scim/v2/Groups/{id}")},
    })
}

async fn read_group(c: &mut PgConnection, id: Uuid) -> Result<Value> {
    let g = sqlx::query("select display_name, external_id from scim_groups where id = $1").bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    let members: Vec<(Uuid, String)> = sqlx::query_as("select u.id, u.name from scim_group_members m join users u on u.id = m.user_id where m.group_id = $1 order by u.name").bind(id).fetch_all(&mut *c).await?;
    Ok(group_json(id, &g.get::<String, _>("display_name"), g.get("external_id"), members))
}

/// A person's role follows their groups, where a group has a role. Someone taken out of the last such group drops to
/// the usual role, so leaving a group of administrators really does take that away. People in no mapped group, and
/// not just removed from one, keep whatever an administrator gave them.
async fn settle_role(c: &mut PgConnection, ctx: &Ctx, user: Uuid, just_left: bool) -> Result<()> {
    let mapped: Option<Uuid> = sqlx::query_scalar(
        "select r.role_id from scim_group_members m join scim_groups g on g.id = m.group_id join scim_role_maps r on lower(r.group_name) = lower(g.display_name) where m.user_id = $1 order by g.display_name limit 1",
    )
    .bind(user)
    .fetch_optional(&mut *c)
    .await?;
    if mapped.is_some() {
        sqlx::query("update scim_group_members m set gave_role = true from scim_groups g join scim_role_maps r on lower(r.group_name) = lower(g.display_name) where m.user_id = $1 and g.id = m.group_id and not m.gave_role").bind(user).execute(&mut *c).await?;
    }
    let role = match mapped {
        Some(r) => Some(r),
        None if just_left => default_role(&mut *c).await?,
        None => None,
    };
    if let Some(role) = role {
        let changed = sqlx::query("update memberships set role_id = $2 where user_id = $1 and role_id <> $2").bind(user).bind(role).execute(&mut *c).await?;
        if changed.rows_affected() > 0 {
            crate::crud::ensure_admin_remains(&mut *c).await.map_err(|_| AppError::Conflict("That would leave this company with no administrator.".into()))?;
            crate::gl::audit(&mut *c, ctx, "memberships", None, "role set by identity provider group", None, Some(&json!({"user": user, "role": role}))).await?;
        }
    }
    Ok(())
}

fn members_in(v: &Value) -> Vec<Uuid> {
    let list = v.as_array().map_or_else(|| vec![v], |l| l.iter().collect());
    list.iter().filter_map(|m| m["value"].as_str().and_then(|s| s.parse().ok())).collect()
}

async fn add_members(c: &mut PgConnection, ctx: &Ctx, group: Uuid, members: &[Uuid]) -> Result<()> {
    for u in members {
        let ours: bool = sqlx::query_scalar("select exists(select 1 from users u join memberships m on m.user_id = u.id where u.id = $1 and u.managed_by = $2)").bind(u).bind(ctx.tenant_id).fetch_one(&mut *c).await?;
        if !ours {
            return Err(AppError::Rule(format!("{u} isn't one of this company's managed people.")));
        }
        sqlx::query("insert into scim_group_members (group_id, user_id) values ($1,$2) on conflict do nothing").bind(group).bind(u).execute(&mut *c).await?;
        settle_role(&mut *c, ctx, *u, false).await?;
    }
    Ok(())
}

async fn remove_members(c: &mut PgConnection, ctx: &Ctx, group: Uuid, members: &[Uuid]) -> Result<()> {
    // A group that never gave a role has none to take away. One that did may have been renamed since, or had its role unset.
    let gives_role: bool = sqlx::query_scalar("select exists(select 1 from scim_groups g join scim_role_maps r on lower(r.group_name) = lower(g.display_name) where g.id = $1)").bind(group).fetch_one(&mut *c).await?;
    for u in members {
        let gone: Option<bool> = sqlx::query_scalar("delete from scim_group_members where group_id = $1 and user_id = $2 returning gave_role").bind(group).bind(u).fetch_optional(&mut *c).await?;
        if let Some(gave_role) = gone {
            settle_role(&mut *c, ctx, *u, gives_role || gave_role).await?;
        }
    }
    Ok(())
}

async fn member_ids(c: &mut PgConnection, group: Uuid) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar("select user_id from scim_group_members where group_id = $1").bind(group).fetch_all(&mut *c).await?)
}

pub async fn groups_list(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let found = async {
        let ctx = caller(&st, &headers).await?;
        let filter = match eq_filter(&q) {
            Ok(f) => f,
            Err(()) => return Ok(bad_filter()),
        };
        let (start, count) = paging(&q);
        let mut tx = ctx.begin(&st).await?;
        let ids: Vec<Uuid> = match &filter {
            None => sqlx::query_scalar("select id from scim_groups order by lower(display_name)").fetch_all(&mut *tx).await?,
            Some((a, v)) if a == "displayname" => sqlx::query_scalar("select id from scim_groups where lower(display_name) = lower($1)").bind(v).fetch_all(&mut *tx).await?,
            Some((a, v)) if a == "externalid" => sqlx::query_scalar("select id from scim_groups where external_id = $1").bind(v).fetch_all(&mut *tx).await?,
            Some(_) => return Ok(problem(StatusCode::BAD_REQUEST, Some("invalidFilter"), "That attribute can't be filtered on.")),
        };
        let mut page = vec![];
        for id in ids.iter().skip(usize::try_from(start - 1).unwrap_or(0)).take(usize::try_from(count).unwrap_or(0)) {
            page.push(read_group(&mut tx, *id).await?);
        }
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &listing(ids.len() as i64, start, page)))
    };
    done(found.await)
}

pub async fn groups_get(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Response {
    let found = async {
        let ctx = caller(&st, &headers).await?;
        let mut tx = ctx.begin(&st).await?;
        let g = read_group(&mut tx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &g))
    };
    done(found.await)
}

pub async fn groups_create(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let Some(name) = text_of(&b["displayName"]) else { return Err(AppError::Rule("displayName is required.".into())) };
        let mut tx = ctx.begin(&st).await?;
        let id: Option<Uuid> = sqlx::query_scalar("insert into scim_groups (display_name, external_id) values ($1,$2) on conflict (tenant_id, lower(display_name)) do nothing returning id").bind(&name).bind(text_of(&b["externalId"])).fetch_optional(&mut *tx).await?;
        let Some(id) = id else { return Err(AppError::Conflict(format!("There is already a group called {name}."))) };
        add_members(&mut tx, &ctx, id, &members_in(&b["members"])).await?;
        let g = read_group(&mut tx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::CREATED, &g))
    };
    done(made.await)
}

pub async fn groups_replace(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let mut tx = ctx.begin(&st).await?;
        read_group(&mut tx, id).await?;
        if let Some(name) = text_of(&b["displayName"]) {
            sqlx::query("update scim_groups set display_name = $2, external_id = $3 where id = $1").bind(id).bind(name).bind(text_of(&b["externalId"])).execute(&mut *tx).await?;
        }
        let wanted = members_in(&b["members"]);
        let leaving: Vec<Uuid> = member_ids(&mut tx, id).await?.into_iter().filter(|u| !wanted.contains(u)).collect();
        add_members(&mut tx, &ctx, id, &wanted).await?;
        remove_members(&mut tx, &ctx, id, &leaving).await?;
        let g = read_group(&mut tx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &g))
    };
    done(made.await)
}

pub async fn groups_patch(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>, body: Bytes) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let b = parse(&body)?;
        let Some(ops) = b["Operations"].as_array() else { return Err(AppError::Rule("Operations is required.".into())) };
        let mut tx = ctx.begin(&st).await?;
        read_group(&mut tx, id).await?;
        for op in ops {
            let kind = op["op"].as_str().unwrap_or("").to_ascii_lowercase();
            let path = op["path"].as_str().unwrap_or("");
            let lower = path.to_ascii_lowercase();
            if lower.starts_with("members") {
                // Okta and others can name one person inside the path: members[value eq "id"].
                let named: Vec<Uuid> = path.split('"').nth(1).and_then(|s| s.parse().ok()).into_iter().collect();
                let from_value = members_in(&op["value"]);
                let who = if named.is_empty() { from_value } else { named };
                match kind.as_str() {
                    "add" => add_members(&mut tx, &ctx, id, &who).await?,
                    "remove" if lower == "members" && who.is_empty() => {
                        let all = member_ids(&mut tx, id).await?;
                        remove_members(&mut tx, &ctx, id, &all).await?;
                    }
                    "remove" => remove_members(&mut tx, &ctx, id, &who).await?,
                    "replace" => {
                        let leaving: Vec<Uuid> = member_ids(&mut tx, id).await?.into_iter().filter(|u| !who.contains(u)).collect();
                        add_members(&mut tx, &ctx, id, &who).await?;
                        remove_members(&mut tx, &ctx, id, &leaving).await?;
                    }
                    _ => {}
                }
            } else if lower == "displayname" || (path.is_empty() && op["value"].get("displayName").is_some()) {
                let name = if lower == "displayname" { text_of(&op["value"]) } else { text_of(&op["value"]["displayName"]) };
                if let Some(n) = name {
                    sqlx::query("update scim_groups set display_name = $2 where id = $1").bind(id).bind(n).execute(&mut *tx).await?;
                }
            } else if lower == "externalid" {
                sqlx::query("update scim_groups set external_id = $2 where id = $1").bind(id).bind(text_of(&op["value"])).execute(&mut *tx).await?;
            }
        }
        let g = read_group(&mut tx, id).await?;
        tx.commit().await?;
        Ok(reply(StatusCode::OK, &g))
    };
    done(made.await)
}

pub async fn groups_delete(State(st): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Response {
    let made = async {
        let ctx = caller(&st, &headers).await?;
        let mut tx = ctx.begin(&st).await?;
        read_group(&mut tx, id).await?;
        let all = member_ids(&mut tx, id).await?;
        remove_members(&mut tx, &ctx, id, &all).await?;
        sqlx::query("delete from scim_groups where id = $1").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    };
    done(made.await)
}

// ---------- what identity providers ask about the service

pub async fn service_config() -> Response {
    reply(StatusCode::OK, &json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
        "patch": {"supported": true}, "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
        "filter": {"supported": true, "maxResults": MAX_RESULTS}, "changePassword": {"supported": false},
        "sort": {"supported": false}, "etag": {"supported": false},
        "authenticationSchemes": [{"type": "oauthbearertoken", "name": "Bearer token", "description": "The token from Sign-in and directory."}],
    }))
}

pub async fn resource_types() -> Response {
    let types = vec![
        json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"], "id": "User", "name": "User", "endpoint": "/Users", "schema": USER}),
        json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"], "id": "Group", "name": "Group", "endpoint": "/Groups", "schema": GROUP}),
    ];
    reply(StatusCode::OK, &listing(2, 1, types))
}

pub async fn schemas() -> Response {
    let attr = |name: &str, required: bool| json!({"name": name, "type": "string", "multiValued": false, "required": required, "mutability": "readWrite", "returned": "default"});
    let list = vec![
        json!({"id": USER, "name": "User", "attributes": [attr("userName", true), attr("displayName", false), attr("externalId", false), {"name": "active", "type": "boolean", "multiValued": false, "required": false, "mutability": "readWrite", "returned": "default"}]}),
        json!({"id": GROUP, "name": "Group", "attributes": [attr("displayName", true), attr("externalId", false)]}),
    ];
    reply(StatusCode::OK, &listing(2, 1, list))
}

// ---------- the administrator's side

pub async fn settings_get(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let token = sqlx::query("select created_at, last_used_at from scim_tokens where company = $1").bind(ctx.tenant_id).fetch_optional(&mut *tx).await?;
    let role = default_role(&mut tx).await?;
    let maps: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('group_name', group_name, 'role_id', role_id) from scim_role_maps order by group_name").fetch_all(&mut *tx).await?;
    let groups: Vec<String> = sqlx::query_scalar("select display_name from scim_groups order by lower(display_name)").fetch_all(&mut *tx).await?;
    let sso: bool = sqlx::query_scalar("select exists(select 1 from sso_configs where enabled)").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({
        "has_token": token.is_some(), "created_at": token.as_ref().map(|r| r.get::<chrono::DateTime<chrono::Utc>, _>("created_at")),
        "last_used_at": token.as_ref().and_then(|r| r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_used_at")),
        "default_role_id": role, "maps": maps, "groups": groups, "sso_ready": sso, "path": "/api/scim/v2",
    })))
}

#[derive(Deserialize)]
pub struct SettingsBody {
    pub default_role_id: Option<Uuid>,
    #[serde(default)]
    pub maps: Vec<MapBody>,
}

#[derive(Deserialize)]
pub struct MapBody {
    pub group_name: String,
    pub role_id: Uuid,
}

pub async fn settings_put(ctx: Ctx, State(st): State<AppState>, Json(b): Json<SettingsBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("insert into scim_settings (default_role_id) values ($1) on conflict (tenant_id) do update set default_role_id = $1").bind(b.default_role_id).execute(&mut *tx).await?;
    sqlx::query("delete from scim_role_maps").execute(&mut *tx).await?;
    for m in &b.maps {
        let name = m.group_name.trim();
        if name.is_empty() {
            return Err(AppError::Rule("Enter the name of each group.".into()));
        }
        sqlx::query("insert into scim_role_maps (group_name, role_id) values ($1,$2)").bind(name).bind(m.role_id).execute(&mut *tx).await?;
    }
    crate::gl::audit(&mut tx, &ctx, "scim_settings", Some(ctx.tenant_id), "changed", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// A new token, shown once. Any earlier one stops working.
pub async fn token_new(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let token = new_token();
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from scim_tokens where company = $1").bind(ctx.tenant_id).execute(&mut *tx).await?;
    sqlx::query("insert into scim_tokens (token_hash, company) values ($1,$2)").bind(sha256_hex(&token)).bind(ctx.tenant_id).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "scim_tokens", Some(ctx.tenant_id), "new token", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"token": token})))
}

pub async fn token_revoke(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from scim_tokens where company = $1").bind(ctx.tenant_id).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "scim_tokens", Some(ctx.tenant_id), "token revoked", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}
