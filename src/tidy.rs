//! Keeping records in order: who a new record goes to, and whether it's already on file.
use crate::AppState;
use crate::automation;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::meta::Res;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// A new case, lead or opportunity goes to whoever the first matching rule says, taking turns if several people are on it.
/// Someone already chosen stays chosen.
pub async fn assign(c: &mut PgConnection, r: &Res, id: Uuid) -> Result<()> {
    if !matches!(r.table, "cases" | "leads" | "opportunities") {
        return Ok(());
    }
    let row = crud::read_row(c, r, id).await?;
    if !row["assigned_to"].is_null() {
        return Ok(());
    }
    let rules = sqlx::query("select id, field, op, value, turn from assignment_rules where resource = $1 and active order by priority, id for update").bind(r.table).fetch_all(&mut *c).await?;
    for rule in &rules {
        let (field, value): (Option<String>, Option<String>) = (rule.get("field"), rule.get("value"));
        if field.is_some() && !automation::matches(&row, field.as_deref(), rule.get::<String, _>("op").as_str(), value.as_deref()) {
            continue;
        }
        let people: Vec<Uuid> = sqlx::query_scalar("select l.employee_id from assignment_rule_people l join employees e on e.id = l.employee_id where l.rule_id = $1 and e.active order by l.line_no, l.id").bind(rule.get::<Uuid, _>("id")).fetch_all(&mut *c).await?;
        if people.is_empty() {
            continue;
        }
        let turn: i32 = rule.get("turn");
        let who = people[turn.rem_euclid(people.len() as i32) as usize];
        sqlx::query("update assignment_rules set turn = turn + 1 where id = $1").bind(rule.get::<Uuid, _>("id")).execute(&mut *c).await?;
        sqlx::query(sqlx::AssertSqlSafe(format!("update {} set assigned_to = $2 where id = $1", r.table))).bind(id).bind(who).execute(&mut *c).await?;
        return Ok(());
    }
    Ok(())
}

/// Anything already on file that looks like the same one. It only ever warns: two people really can share a name.
pub async fn similar(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let r = crud::res(&name)?;
    ctx.need_res(r, "read")?;
    if !matches!(r.table, "business_accounts" | "contacts" | "leads") {
        return Ok(Json(json!({"rows": []})));
    }
    let get = |k: &str| q.get(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (who, email, phone) = (get("name"), get("email"), get("phone"));
    let mut tx = ctx.begin(&st).await?;
    let sql = format!(
        "select id, name, email from {} r where true{} and (ks_norm_name(r.name) = ks_norm_name($1) and ks_norm_name($1) <> '' or lower(r.email) = lower($2) or (length(ks_norm_phone($3)) >= 7 and ks_norm_phone(r.phone) = ks_norm_phone($3))) order by name limit 5",
        r.table,
        crud::fixed_where(r, "r")
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(who).bind(email).bind(phone).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let rows: Vec<Value> = rows.iter().map(|x| json!({"id": x.get::<Uuid, _>("id"), "name": x.get::<String, _>("name"), "email": x.get::<Option<String>, _>("email")})).collect();
    Ok(Json(json!({"rows": rows})))
}

pub const DUPLICATES_SQL: &str = "with people as (
    select 'Customer or vendor' as kind, name, email, ks_norm_name(name) as n from business_accounts where name <> 'Erased person'
    union all select 'Contact', name, email, ks_norm_name(name) from contacts where name <> 'Erased person'
    union all select 'Lead', name, email, ks_norm_name(name) from leads where name <> 'Erased person')
  select kind, 'Same name' as matched_on, min(name) as match, count(*) as records from people where n <> '' group by kind, n having count(*) > 1
  union all select kind, 'Same email', min(lower(email)), count(*) from people where email is not null and email <> '' group by kind, lower(email) having count(*) > 1
  order by 1, 3";
