//! Generic list, read, create, update, delete, CSV import/export and notes, driven by `meta`.
use crate::AppState;
use sqlx::AssertSqlSafe;
use crate::ctx::Ctx;
use crate::db::Tx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use crate::meta::{self, Field, Res};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

pub fn res(name: &str) -> Result<&'static Res> {
    meta::find(name).ok_or(AppError::NotFound)
}

fn row_expr(r: &Res) -> String {
    let mut s = String::from("to_jsonb(t) - 'tenant_id'");
    for h in &r.hidden {
        s.push_str(&format!(" - '{h}'"));
    }
    s = format!("({s})");
    let labels = ref_labels(&r.fields, "t");
    if !labels.is_empty() {
        s.push_str(&format!(" || jsonb_build_object({labels})"));
    }
    for (name, sql) in &r.computed {
        s.push_str(&format!(" || jsonb_build_object('{name}', {sql})"));
    }
    if has_custom(r) {
        s.push_str(&format!(" || jsonb_build_object('custom', coalesce((select v.data from custom_values v where v.entity = '{}' and v.entity_id = t.id), '{{}}'::jsonb))", r.name));
    }
    s
}

fn has_custom(r: &Res) -> bool {
    !matches!(r.table, "currencies" | "custom_values")
}

#[derive(Clone)]
struct CustomField {
    name: String,
    label: String,
    kind: String,
    options: Vec<String>,
    required: bool,
}

async fn custom_defs(c: &mut PgConnection, r: &Res) -> Result<Vec<CustomField>> {
    let rows: Vec<(String, String, String, Option<String>, bool)> = sqlx::query_as("select name, label, kind, options, required from custom_fields where resource = $1 order by name").bind(r.name).fetch_all(&mut *c).await?;
    Ok(rows
        .into_iter()
        .map(|(name, label, kind, options, required)| CustomField { name, label, kind, required, options: options.unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() })
        .collect())
}

/// Saves a company's own fields, checked against how it defined them. Unknown names are refused rather than stored.
async fn save_custom(c: &mut PgConnection, r: &Res, id: Uuid, body: &Map<String, Value>, creating: bool) -> Result<()> {
    if !has_custom(r) {
        return Ok(());
    }
    let defs = custom_defs(c, r).await?;
    let incoming = match body.get("custom") {
        Some(Value::Object(m)) => m.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(_) => return Err(AppError::BadRequest("custom must be an object.".into())),
    };
    if defs.is_empty() && incoming.is_empty() {
        return Ok(());
    }
    let mut data = Map::new();
    for (k, v) in &incoming {
        let Some(d) = defs.iter().find(|d| d.name == *k) else { return rule(format!("There is no custom field called '{k}'.")) };
        let blank = v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty());
        if blank {
            if d.required {
                return rule(format!("{} is required.", d.label));
            }
            data.insert(k.clone(), Value::Null);
            continue;
        }
        let text = match v {
            Value::String(s) => s.clone(),
            o => o.to_string(),
        };
        let clean = match d.kind.as_str() {
            "number" => {
                if text.parse::<rust_decimal::Decimal>().is_err() {
                    return rule(format!("{} must be a number.", d.label));
                }
                json!(text)
            }
            "date" => {
                if chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d").is_err() {
                    return rule(format!("{} must be a date, YYYY-MM-DD.", d.label));
                }
                json!(text)
            }
            "bool" => json!(matches!(text.as_str(), "true" | "yes" | "1")),
            "enum" => {
                if !d.options.contains(&text) {
                    return rule(format!("{} must be one of: {}.", d.label, d.options.join(", ")));
                }
                json!(text)
            }
            _ => json!(text),
        };
        data.insert(k.clone(), clean);
    }
    if creating {
        for d in defs.iter().filter(|d| d.required) {
            if !data.get(&d.name).is_some_and(|v| !v.is_null()) {
                return rule(format!("{} is required.", d.label));
            }
        }
    }
    sqlx::query("insert into custom_values (entity, entity_id, data) values ($1,$2,$3) on conflict (tenant_id, entity, entity_id) do update set data = custom_values.data || excluded.data")
        .bind(r.name)
        .bind(id)
        .bind(Value::Object(data))
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Each reference column also returns `<col>__label`, the readable name of what it points to.
fn ref_labels(fields: &[Field], alias: &str) -> String {
    fields
        .iter()
        .filter_map(|f| {
            let t = target_sql(f.target?)?;
            let col = f.name;
            Some(format!("'{col}__label', (select {label} from {table} r where r.{key} = {alias}.{col})", label = t.0, table = t.1, key = t.2))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

const USER_OF_MEMBERSHIP: &str = "(select u.name || ' <' || u.email || '>' from users u where u.id = r.user_id)";

pub fn target_sql(target: &str) -> Option<(String, &'static str, &'static str)> {
    if target == "users_public" {
        return Some(("r.name || ' <' || r.email || '>'".into(), "users", "id"));
    }
    if target == "memberships" {
        return Some((USER_OF_MEMBERSHIP.into(), "memberships", "id"));
    }
    if target == "currencies" {
        return Some(("r.code".into(), "currencies", "code"));
    }
    let tr = meta::find(target)?;
    Some((qualify(tr.label_sql), tr.table, "id"))
}

/// Prefixes the bare columns of a label expression with the alias `r`.
fn qualify(label: &str) -> String {
    label
        .split(" || ")
        .map(|part| if part.starts_with('\'') { part.to_string() } else { format!("r.{part}") })
        .collect::<Vec<_>>()
        .join(" || ")
}

/// Someone limited to some branches only files documents under those, and never leaves one for the whole company.
fn check_branch(ctx: &Ctx, r: &Res, body: &mut Map<String, Value>, creating: bool) -> Result<()> {
    if ctx.branches.is_empty() || !r.fields.iter().any(|f| f.name == "branch_id") {
        return Ok(());
    }
    if !creating && !body.contains_key("branch_id") {
        return Ok(());
    }
    let chosen = body.get("branch_id").and_then(Value::as_str).filter(|s| !s.is_empty()).and_then(|s| Uuid::parse_str(s).ok());
    match chosen {
        Some(b) if ctx.branches.contains(&b) => Ok(()),
        Some(_) => rule("You can only file documents under your own branches."),
        None if ctx.branches.len() == 1 => {
            body.insert("branch_id".into(), json!(ctx.branches[0]));
            Ok(())
        }
        None => rule("Choose which of your branches this is for."),
    }
}

/// Takes out what this role may not see of a record's own fields.
pub fn redact(ctx: &Ctx, r: &Res, row: &mut Value) {
    if let Some(o) = row.as_object_mut() {
        for f in r.fields.iter().filter(|f| ctx.field_hidden(r.name, f.name)) {
            o.remove(f.name);
            o.remove(&format!("{}__label", f.name));
        }
        // A company's own fields take rules too, named `custom.` and the field.
        if let Some(Value::Object(custom)) = o.get_mut("custom") {
            custom.retain(|k, _| !ctx.field_hidden(r.name, &format!("custom.{k}")));
        }
        // Lines take a rule of their own, named for the screen and the line's field.
        if let (Some(l), Some(Value::Array(lines))) = (&r.lines, o.get_mut("lines")) {
            for f in l.fields.iter().filter(|f| ctx.field_hidden(r.name, f.name)) {
                for line in lines.iter_mut().filter_map(Value::as_object_mut) {
                    line.remove(f.name);
                    line.remove(&format!("{}__label", f.name));
                }
            }
        }
    }
}

/// Hidden fields can't be found out by filtering or sorting on them either.
fn drop_hidden_queries(ctx: &Ctx, r: &Res, q: &mut HashMap<String, String>) {
    let mut unsearched = vec![];
    for f in r.fields.iter().filter(|f| ctx.field_hidden(r.name, f.name)) {
        q.remove(&format!("filter.{}", f.name));
        q.remove(&format!("from.{}", f.name));
        q.remove(&format!("to.{}", f.name));
        q.remove(&format!("has.{}", f.name));
        q.remove(&format!("min.{}", f.name));
        q.remove(&format!("max.{}", f.name));
        q.remove(&format!("where.{}", f.name));
        if q.get("sort").is_some_and(|s| s == f.name) {
            q.remove("sort");
        }
        unsearched.push(f.name);
    }
    q.retain(|k, _| match k.split_once('.') {
        Some(("custom" | "cwhere" | "customhas", name)) => !ctx.field_hidden(r.name, &format!("custom.{name}")),
        _ => true,
    });
    // Set here whatever the caller sent, and it can only ever narrow a search.
    q.insert(UNSEARCHED.to_string(), unsearched.join(","));
}

const UNSEARCHED: &str = "search.skip";

/// A field this role may only read, or not see, keeps its value whatever is sent.
fn drop_closed_fields(ctx: &Ctx, r: &Res, body: &mut Map<String, Value>) {
    for f in &r.fields {
        if ctx.field_right(r.name, f.name).is_some() {
            body.remove(f.name);
        }
    }
    if let Some(Value::Object(custom)) = body.get_mut("custom") {
        custom.retain(|k, _| ctx.field_right(r.name, &format!("custom.{k}")).is_none());
    }
    // An existing line keeps what is not sent. A new line gets the usual value, as it would from the item.
    if let (Some(l), Some(Value::Array(lines))) = (&r.lines, body.get_mut("lines")) {
        for f in l.fields.iter().filter(|f| ctx.field_right(r.name, f.name).is_some()) {
            for line in lines.iter_mut().filter_map(Value::as_object_mut) {
                line.remove(f.name);
            }
        }
    }
}

pub fn fixed_where(r: &Res, alias: &str) -> String {
    r.fixed.iter().map(|(c, v)| format!(" and {alias}.{c}::text = '{v}'")).collect()
}

fn checked_order(r: &Res, sort: Option<&str>, dir: Option<&str>) -> String {
    if let Some(s) = sort
        && let Some(fld) = r.column(s) {
            let d = if dir == Some("desc") { "desc" } else { "asc" };
            return format!("t.{} {d} nulls last, t.id", fld.name);
        }
    let ord = r.order.split(',').map(|p| format!("t.{}", p.trim())).collect::<Vec<_>>().join(", ");
    format!("{ord}, t.{}", if r.table == "currencies" { "code" } else { "id" })
}

struct ListQuery {
    where_sql: String,
    binds: Vec<String>,
}

/// What a column shows, as SQL: its own value, the figure worked out for it, or the name of what it points to.
/// Only ever built from a screen's definition, never from what someone sent.
fn shown_sql(r: &Res, f: &Field) -> Option<String> {
    if let Some((_, sql)) = r.computed.iter().find(|c| c.0 == f.name) {
        return Some((*sql).to_string());
    }
    if let Some(target) = f.target {
        let t = target_sql(target)?;
        return Some(format!("(select {} from {} r where r.{} = t.{})", t.0, t.1, t.2, f.name));
    }
    Some(format!("t.{}", f.name))
}

fn like_text(v: &str) -> String {
    v.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// A test on text, whatever the case. Something empty counts as not containing or equalling anything.
fn text_test(sql: &str, op: &str, val: &str, binds: &mut Vec<String>) -> Option<String> {
    let shown = format!("coalesce(({sql})::text, '')");
    match op {
        "empty" => return Some(format!("{shown} = ''")),
        "not_empty" => return Some(format!("{shown} <> ''")),
        _ => {}
    }
    let v = like_text(val.trim());
    if v.is_empty() {
        return None;
    }
    let (pattern, not) = match op {
        "contains" => (format!("%{v}%"), ""),
        "not_contains" => (format!("%{v}%"), "not "),
        "eq" => (v, ""),
        "ne" => (v, "not "),
        "starts" => (format!("{v}%"), ""),
        "ends" => (format!("%{v}"), ""),
        _ => return None,
    };
    binds.push(pattern);
    Some(format!("{shown} {not}ilike ${}", binds.len()))
}

/// One test on one column, as chosen from the column's own menu: `where.<column>=<test>:<value>`.
/// The column and the test come from fixed lists, and the value is always bound, so nothing sent can reach the query's text.
/// A test that doesn't suit the column, or a value that isn't of its kind, is left out.
fn column_test(r: &Res, col: &str, v: &str, binds: &mut Vec<String>) -> Option<String> {
    let f = r.field(col)?;
    let sql = shown_sql(r, f)?;
    let (op, val) = v.split_once(':').unwrap_or((v, ""));
    let val = val.trim();
    if matches!(op, "in" | "not_in") {
        // One of the choices the column offers. These are compared with what is stored, not with the name shown.
        let fld = r.column(col)?;
        if val.is_empty() {
            return None;
        }
        binds.push(val.to_string());
        let any = format!("t.{}::text = any(string_to_array(${}, ','))", fld.name, binds.len());
        return Some(if op == "in" { any } else { format!("(t.{} is null or not ({any}))", fld.name) });
    }
    let cast = match f.kind {
        "money" | "qty" | "decimal" | "int" => Some("numeric"),
        "date" | "datetime" | "datetime_edit" => Some("date"),
        _ => None,
    };
    let Some(cast) = cast.filter(|_| !matches!(op, "empty" | "not_empty")) else {
        return text_test(&sql, op, val, binds);
    };
    let fits = |x: &str| if cast == "numeric" { x.parse::<rust_decimal::Decimal>().is_ok() } else { chrono::NaiveDate::parse_from_str(x, "%Y-%m-%d").is_ok() };
    // A time on a day is still that day.
    let shown = format!("({sql})::{cast}");
    if op == "between" {
        let (a, b) = val.split_once(',')?;
        let (a, b) = (a.trim(), b.trim());
        if !fits(a) || !fits(b) {
            return None;
        }
        binds.push(a.to_string());
        binds.push(b.to_string());
        return Some(format!("{shown} between ${}::{cast} and ${}::{cast}", binds.len() - 1, binds.len()));
    }
    let sign = match op {
        "eq" => "=",
        "ne" => "is distinct from",
        "gt" => ">",
        "ge" => ">=",
        "lt" => "<",
        "le" => "<=",
        _ => return None,
    };
    if !fits(val) {
        return None;
    }
    binds.push(val.to_string());
    Some(format!("{shown} {sign} ${}::{cast}", binds.len()))
}

fn build_where(r: &Res, q: &HashMap<String, String>) -> ListQuery {
    let mut w = format!("true{}", fixed_where(r, "t"));
    let mut binds: Vec<String> = vec![];
    if let Some(term) = q.get("q").map(|s| s.trim()).filter(|s| !s.is_empty())
        && !r.search.is_empty() {
            binds.push(format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
            let n = binds.len();
            let skip: Vec<&str> = q.get(UNSEARCHED).map(|s| s.split(',').collect()).unwrap_or_default();
            let ors = r.search.iter().filter(|c| !skip.contains(*c)).map(|c| format!("t.{c} ilike ${n}")).collect::<Vec<_>>().join(" or ");
            w.push_str(&format!(" and ({})", if ors.is_empty() { "false".to_string() } else { ors }));
        }
    for (k, v) in q {
        if let Some(col) = k.strip_prefix("filter.")
            && let Some(fld) = r.column(col) {
                binds.push(v.clone());
                w.push_str(&format!(" and t.{}::text = ${}", fld.name, binds.len()));
            }
        if let Some(col) = k.strip_prefix("where.")
            && let Some(test) = column_test(r, col, v, &mut binds)
        {
            w.push_str(&format!(" and ({test})"));
        }
        // Typed into a column: anywhere in what it shows, whatever the case.
        if let Some(col) = k.strip_prefix("has.")
            && let Some(sql) = r.field(col).and_then(|f| shown_sql(r, f))
            && !v.trim().is_empty()
        {
            binds.push(format!("%{}%", v.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
            w.push_str(&format!(" and ({sql})::text ilike ${}", binds.len()));
        }
        // A range on a number. Only a real number gets as far as the query.
        for (prefix, op) in [("min.", ">="), ("max.", "<=")] {
            if let Some(col) = k.strip_prefix(prefix)
                && let Some(sql) = r.field(col).filter(|f| matches!(f.kind, "money" | "qty" | "decimal" | "int")).and_then(|f| shown_sql(r, f))
                && v.trim().parse::<rust_decimal::Decimal>().is_ok()
            {
                binds.push(v.trim().to_string());
                w.push_str(&format!(" and ({sql})::numeric {op} ${}::numeric", binds.len()));
            }
        }
        // Date ranges: the value is compared as a date, so it can only ever be one.
        for (prefix, op) in [("from.", ">="), ("to.", "<=")] {
            if let Some(col) = k.strip_prefix(prefix)
                && let Some(fld) = r.column(col).filter(|f| matches!(f.kind, "date" | "datetime" | "datetime_edit"))
                && chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok()
            {
                binds.push(v.clone());
                // A time on the last day is still that day.
                w.push_str(&format!(" and t.{}::date {op} ${}::date", fld.name, binds.len()));
            }
        }
    }
    // Custom field filters bind both the name and the value, so neither can touch the query's text.
    if has_custom(r) {
        for (k, v) in q {
            if let Some(name) = k.strip_prefix("custom.") {
                binds.push(name.to_string());
                binds.push(v.clone());
                let (a, b) = (binds.len() - 1, binds.len());
                w.push_str(&format!(" and exists (select 1 from custom_values v where v.entity = '{}' and v.entity_id = t.id and v.data ->> ${a} = ${b})", r.name));
            }
            // The same menu of tests on a field the company added itself. Its name is bound too.
            if let Some(name) = k.strip_prefix("cwhere.") {
                let (op, val) = v.split_once(':').unwrap_or((v, ""));
                binds.push(name.to_string());
                let value = format!("select v.data ->> ${} from custom_values v where v.entity = '{}' and v.entity_id = t.id limit 1", binds.len(), r.name);
                match text_test(&value, op, val, &mut binds) {
                    Some(test) => w.push_str(&format!(" and ({test})")),
                    None => { binds.pop(); }
                }
            }
            if let Some(name) = k.strip_prefix("customhas.").filter(|_| !v.trim().is_empty()) {
                binds.push(name.to_string());
                binds.push(format!("%{}%", v.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
                let (a, b) = (binds.len() - 1, binds.len());
                w.push_str(&format!(" and exists (select 1 from custom_values v where v.entity = '{}' and v.entity_id = t.id and v.data ->> ${a} ilike ${b})", r.name));
            }
        }
    }
    ListQuery { where_sql: w, binds }
}

pub async fn list_rows(c: &mut PgConnection, r: &Res, q: &HashMap<String, String>, limit: i64, offset: i64) -> Result<(Vec<Value>, i64)> {
    let lq = build_where(r, q);
    let order = checked_order(r, q.get("sort").map(String::as_str), q.get("dir").map(String::as_str));
    let sql = format!("select {} from {} t where {} order by {order} limit {limit} offset {offset}", row_expr(r), r.table, lq.where_sql);
    let mut qry = sqlx::query_scalar::<_, Value>(AssertSqlSafe(sql.clone()));
    for b in &lq.binds {
        qry = qry.bind(b);
    }
    let rows = qry.fetch_all(&mut *c).await?;
    let count_sql = format!("select count(*) from {} t where {}", r.table, lq.where_sql);
    let mut cq = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql.clone()));
    for b in &lq.binds {
        cq = cq.bind(b);
    }
    let total = cq.fetch_one(&mut *c).await?;
    Ok((rows, total))
}

pub async fn list(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(mut q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "read")?;
    drop_hidden_queries(&ctx, r, &mut q);
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(50i64).clamp(1, 500);
    let offset = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0i64).max(0);
    let mut tx = ctx.begin(&st).await?;
    let (mut rows, total) = list_rows(&mut tx, r, &q, limit, offset).await?;
    tx.commit().await?;
    rows.iter_mut().for_each(|row| redact(&ctx, r, row));
    Ok(Json(json!({"rows": rows, "total": total})))
}

/// Whether this person may pick records of this kind in a list. Pickers on one module's screens need labels from
/// another's: shared master data is open to any role that can read something; documents and administration records
/// need their own module's read. Ask Keelson's drafts offer records by the same rule.
pub fn may_look_up(ctx: &Ctx, r: &Res) -> bool {
    let shared = r.number.is_none() && r.module != "admin";
    if shared {
        ctx.perms.iter().any(|p| p == "*" || (p != "portal.read" && (p.ends_with(".read") || p.ends_with(".*"))))
    } else {
        ctx.can_res(r, "read")
    }
}

/// The SQL for a record's name in a list, over the alias r.
pub fn label_expr(r: &Res) -> String {
    if r.name == "memberships" { USER_OF_MEMBERSHIP.to_string() } else { qualify(r.label_sql) }
}

pub async fn lookup(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let r = res(&name)?;
    if !may_look_up(&ctx, r) {
        ctx.need_res(r, "read")?;
        return Err(AppError::Forbidden("Your role does not allow this.".into()));
    }
    let key = if r.table == "currencies" { "code" } else { "id" };
    let label = label_expr(r);
    let term = q.get("q").map(|s| s.trim().to_string()).unwrap_or_default();
    let mut tx = ctx.begin(&st).await?;
    // An item's price and cost are in the company's own currency. A document in another asks for them in that, at its own
    // rate or the one on file for its date, worked out just as saving it would. With no rate they come back empty.
    let other = q.get("currency").filter(|c| r.table == "items" && **c != ctx.base_currency);
    let rate: Option<Decimal> = match other {
        Some(currency) => match q.get("rate").and_then(|v| v.parse().ok()).filter(|v| *v > Decimal::ZERO) {
            Some(own) => Some(own),
            None => {
                let on = q.get("on").and_then(|d| d.parse().ok()).unwrap_or_else(|| chrono::Local::now().date_naive());
                sqlx::query_scalar("select rate from exchange_rates where currency = $1 and rate_date <= $2 order by rate_date desc limit 1").bind(currency).bind(on).fetch_optional(&mut *tx).await?
            }
        },
        None => None,
    };
    let extra = |c: &&str| match (other, rate) {
        (Some(_), Some(rate)) if matches!(*c, "sale_price" | "last_cost") => format!(", '{c}', round(r.{c} / {rate}, 4)"),
        (Some(_), None) if matches!(*c, "sale_price" | "last_cost") => format!(", '{c}', null"),
        _ => format!(", '{c}', r.{c}"),
    };
    let extras: String = r.lookup_extra.iter().filter(|c| !ctx.field_hidden(r.name, c)).map(extra).collect();
    let amounts: &[&str] = if r.table == "invoices" { &["open_balance", "total"] } else { &[] };
    let open_extra: String = amounts.iter().filter(|c| !ctx.field_hidden(r.name, c)).map(|c| format!(", '{c}', r.{c}")).collect();
    let mut w = format!("true{}", fixed_where(r, "r"));
    if r.table == "invoices" && q.get("open").is_some_and(|v| v == "1") {
        w.push_str(" and r.status = 'released' and r.doc_type = 'invoice' and r.open_balance > 0");
    }
    if matches!(r.table, "invoices" | "customer_sites") {
        // Parsed as a uuid first, so only a well-formed id can reach the SQL text.
        if let Some(p) = q.get("party").and_then(|s| Uuid::parse_str(s).ok()) {
            w.push_str(&format!(" and r.party_id = '{p}'"));
        }
    }
    // One record, wanted by its id, for a form that has the id and needs the name.
    if let Some(id) = q.get("id").filter(|_| key == "id") {
        let Ok(id) = Uuid::parse_str(id) else { return Ok(Json(json!({"rows": []}))) };
        w.push_str(&format!(" and r.id = '{id}'"));
    }
    let pattern = format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    // An item's own code or barcode is that item, ahead of any that only contain it: A1 is not A10.
    let whole = (r.table == "items" && !term.is_empty()).then_some("(lower(r.sku) = lower($2) or coalesce(r.barcode = $2, false))");
    let search = match whole {
        _ if term.is_empty() => "true".to_string(),
        Some(own) => format!("(({label}) ilike $1 or {own})"),
        None => format!("({label}) ilike $1"),
    };
    let (exact, first) = whole.map(|own| (format!(", 'exact', {own}"), format!("{own} desc, "))).unwrap_or_default();
    let sql = format!(
        "select jsonb_build_object('id', r.{key}, 'label', {label}{extras}{open_extra}{exact}) from {table} r where {w} and {search}
         order by {first}{label} limit 20",
        table = r.table
    );
    let rows: Vec<Value> = if term.is_empty() {
        sqlx::query_scalar(AssertSqlSafe(sql.clone())).fetch_all(&mut *tx).await?
    } else {
        let found = sqlx::query_scalar(AssertSqlSafe(sql.clone())).bind(pattern);
        if whole.is_some() { found.bind(&term).fetch_all(&mut *tx).await? } else { found.fetch_all(&mut *tx).await? }
    };
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

pub async fn read_row(c: &mut PgConnection, r: &Res, id: Uuid) -> Result<Value> {
    let sql = format!("select {} from {} t where t.id = $1{}", row_expr(r), r.table, fixed_where(r, "t"));
    let mut row: Value = sqlx::query_scalar(AssertSqlSafe(sql.clone())).bind(id).fetch_one(&mut *c).await?;
    if let Some(l) = &r.lines {
        let mut expr = String::from("to_jsonb(t) - 'tenant_id'");
        let labels = ref_labels(&l.fields, "t");
        if !labels.is_empty() {
            expr = format!("({expr}) || jsonb_build_object({labels})");
        }
        let sql = format!("select {expr} from {} t where t.{} = $1 order by t.line_no, t.id", l.table, l.fk);
        let rows: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(sql.clone())).bind(id).fetch_all(&mut *c).await?;
        row["lines"] = Value::Array(rows);
    }
    Ok(row)
}

pub async fn get(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    let mut row = read_row(&mut tx, r, id).await?;
    tx.commit().await?;
    redact(&ctx, r, &mut row);
    Ok(Json(row))
}

/// Keeps only editable fields, turns blanks into nulls and checks required values.
fn clean(fields: &[Field], body: &Map<String, Value>, creating: bool) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for fld in fields {
        if fld.readonly {
            continue;
        }
        match body.get(fld.name) {
            Some(Value::String(s)) if s.trim().is_empty() => {
                if fld.required {
                    return rule(format!("{} is required.", fld.label));
                }
                out.insert(fld.name.to_string(), Value::Null);
            }
            Some(Value::Null) if fld.required => return rule(format!("{} is required.", fld.label)),
            Some(v) => {
                // The list on screen is enforced here too, since the API takes anything.
                if fld.kind == "enum" && !fld.options.is_empty() && !v.is_null() && !fld.options.contains(&v.as_str().map_or_else(|| v.to_string(), str::to_string).as_str()) {
                    return rule(format!("{} cannot be that. Choose from: {}.", fld.label, fld.options.join(", ")));
                }
                out.insert(fld.name.to_string(), v.clone());
            }
            None if creating && fld.required && fld.default.is_none() => {
                return rule(format!("{} is required.", fld.label));
            }
            None => {}
        }
    }
    Ok(out)
}

fn apply_defaults(r: &Res, ctx: &Ctx, obj: &mut Map<String, Value>) {
    for fld in &r.fields {
        if fld.readonly || obj.get(fld.name).is_some_and(|v| !v.is_null()) {
            continue;
        }
        match fld.default {
            Some("today") => {
                obj.insert(fld.name.to_string(), json!(chrono::Local::now().date_naive().to_string()));
            }
            Some("base") => {
                obj.insert(fld.name.to_string(), json!(ctx.base_currency));
            }
            Some("in_30_days") => {
                obj.insert(fld.name.to_string(), json!((chrono::Local::now().date_naive() + chrono::Duration::days(30)).to_string()));
            }
            // A screen's default holds for API callers too, not just people using the form.
            Some(d) if !matches!(d, "base" | "year_start" | "this_year" | "fy_now" | "company_tax" | "tax_year_now" | "tax_year_last" | "tax_month_now") => {
                let v = match d {
                    "true" => json!(true),
                    "false" => json!(false),
                    o => json!(o),
                };
                obj.insert(fld.name.to_string(), v);
            }
            _ => {}
        }
    }
    if r.field("currency").is_some() && !obj.get("currency").is_some_and(|v| !v.is_null()) {
        obj.insert("currency".into(), json!(ctx.base_currency));
    }
}

/// Fills the document currency from the party when none was given.
async fn party_currency(c: &mut PgConnection, ctx: &Ctx, r: &Res, obj: &mut Map<String, Value>, explicit: bool) -> Result<()> {
    if r.recalc.is_none() || explicit {
        return Ok(());
    }
    if let Some(p) = obj.get("party_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
        let cur: Option<Option<String>> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(p).fetch_optional(&mut *c).await?;
        obj.insert("currency".into(), json!(cur.flatten().unwrap_or_else(|| ctx.base_currency.clone())));
    }
    Ok(())
}

pub async fn insert_row(c: &mut PgConnection, table: &str, obj: &Map<String, Value>, extra: &[(&str, Value)]) -> Result<Uuid> {
    let mut m = obj.clone();
    for (k, v) in extra {
        m.insert((*k).to_string(), v.clone());
    }
    // Column names here always come from `meta`: `clean` only passes fields it defines.
    let cols = m.keys().cloned().collect::<Vec<_>>().join(", ");
    let sql = format!("insert into {table} ({cols}) select {cols} from jsonb_populate_record(null::{table}, $1) returning id");
    Ok(sqlx::query_scalar(AssertSqlSafe(sql.clone())).bind(Value::Object(m)).fetch_one(&mut *c).await?)
}

async fn save_lines(c: &mut PgConnection, r: &Res, id: Uuid, body: &Map<String, Value>) -> Result<()> {
    let (Some(l), Some(Value::Array(incoming))) = (&r.lines, body.get("lines")) else { return Ok(()) };
    let keep: Vec<Uuid> = incoming.iter().filter_map(|x| x.get("id").and_then(Value::as_str)).filter_map(|s| Uuid::parse_str(s).ok()).collect();
    sqlx::query(AssertSqlSafe(format!("delete from {} where {} = $1 and not (id = any($2))", l.table, l.fk))).bind(id).bind(&keep).execute(&mut *c).await?;
    for (i, line) in incoming.iter().enumerate() {
        let Value::Object(line) = line else { return Err(AppError::BadRequest("Each line must be an object.".into())) };
        let line_id = line.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let cleaned = clean(&l.fields, line, line_id.is_none()).map_err(|e| match e {
            AppError::Rule(m) => AppError::Rule(format!("Line {}: {m}", i + 1)),
            o => o,
        })?;
        match line_id {
            Some(lid) => {
                let mut sets = vec![format!("line_no = {}", i + 1)];
                if !cleaned.is_empty() {
                    let cols = cleaned.keys().cloned().collect::<Vec<_>>().join(", ");
                    sets.push(format!("({cols}) = (select {cols} from jsonb_populate_record(null::{}, $3))", l.table));
                }
                let sql = format!("update {} set {} where id = $1 and {} = $2", l.table, sets.join(", "), l.fk);
                let res = sqlx::query(AssertSqlSafe(sql.clone())).bind(lid).bind(id).bind(Value::Object(cleaned.clone())).execute(&mut *c).await;
                if res?.rows_affected() == 0 {
                    return Err(AppError::BadRequest(format!("Line {} no longer exists.", i + 1)));
                }
            }
            None => {
                if l.fixed {
                    return rule("Lines on this record are set for you and cannot be added here.");
                }
                insert_row(c, l.table, &cleaned, &[(l.fk, json!(id)), ("line_no", json!(i + 1))]).await?;
            }
        }
    }
    Ok(())
}

/// The rate a document's own currency is worth: its own if it has one, or the latest on file. Only a line that needs an
/// item's price has to have one.
async fn item_rate(c: &mut PgConnection, lines: &str, fk: &str, hdr: &str, id: Uuid) -> Result<Decimal> {
    let (currency, date, rate, needed): (String, chrono::NaiveDate, Option<Decimal>, bool) = sqlx::query_as(AssertSqlSafe(format!(
        "select h.currency, h.date,
                case when h.currency = (select base_currency from tenants where id = app_tenant()) then 1
                     else coalesce(nullif((to_jsonb(h) ->> 'rate')::numeric, 0), (select x.rate from exchange_rates x where x.currency = h.currency and x.rate_date <= h.date order by x.rate_date desc limit 1)) end,
                exists(select 1 from {lines} l join items i on i.id = l.item_id where l.{fk} = h.id and l.unit_price is null)
         from {hdr} h where h.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    match rate {
        Some(r) if r > Decimal::ZERO => Ok(r),
        _ if needed => rule(format!("There is no exchange rate for {currency} on or before {date}, so an item's usual price can't be worked out. Add one under Exchange rates, or enter the price.")),
        _ => Ok(Decimal::ONE),
    }
}

/// Sets the price on a customer's list for the lines `which` picks out, where the list has one.
fn list_price(lines: &str, fk: &str, hdr: &str, factor: &str, which: &str) -> String {
    format!(
        "update {lines} l set unit_price = coalesce((
           select x.price * {factor} from price_list_lines x join price_lists pl on pl.id = x.list_id
           where x.list_id = b.price_list_id and x.item_id = l.item_id and x.min_qty <= (l.qty * {factor}) and pl.active
             and (pl.currency is null or pl.currency = h.currency)
             and (pl.valid_from is null or pl.valid_from <= h.date) and (pl.valid_to is null or pl.valid_to >= h.date)
           order by x.min_qty desc limit 1), l.unit_price)
         from items i, {hdr} h, business_accounts b
         where l.{fk} = $1 and h.id = $1 and i.id = l.item_id and b.id = h.party_id and {which}"
    )
}

/// Defaults missing prices and tax from the item, works out each line, and totals the header.
pub async fn recalc(c: &mut PgConnection, r: &Res, id: Uuid) -> Result<()> {
    let Some(kind) = r.recalc else { return Ok(()) };
    if kind == "exp" {
        return crate::processes::recalc_claim(c, id).await;
    }
    if kind == "run" {
        return crate::payruns::recalc(c, id).await;
    }
    if kind == "req" {
        return crate::operations::recalc_requisition(c, id).await;
    }
    if kind == "bud" {
        return crate::processes::recalc_budget(c, id).await;
    }
    if kind == "cash" {
        return crate::actions::recalc_cash(c, id).await;
    }
    let (lines, fk, price, hdr) = match kind {
        "ar" => ("invoice_lines", "invoice_id", "sale_price", "invoices"),
        "ap" => ("invoice_lines", "invoice_id", "last_cost", "invoices"),
        "so" => ("sales_order_lines", "order_id", "sale_price", "sales_orders"),
        _ => ("purchase_order_lines", "order_id", "last_cost", "purchase_orders"),
    };
    // Items hold their price and cost in the company's own currency, so a document in another takes them at its rate.
    let rate = item_rate(c, lines, fk, hdr, id).await?;
    let own = |amount: String| if rate == Decimal::ONE { amount } else { format!("round({amount} / {rate}, 4)") };
    // Orders can be in any unit the item converts from. Stock always moves in its base unit.
    if matches!(kind, "so" | "po") {
        let unknown: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "select i.sku || ' has no conversion for ' || l.uom from {lines} l join items i on i.id = l.item_id
             where l.{fk} = $1 and l.uom is not null and l.uom <> i.uom and not exists (select 1 from item_uoms u where u.item_id = l.item_id and u.uom = l.uom) limit 1"
        )))
        .bind(id)
        .fetch_optional(&mut *c)
        .await?;
        if let Some(m) = unknown {
            return rule(format!("{m}. Add it under Units of measure."));
        }
        let usual = own(format!("i.{price} * coalesce((select u.factor from item_uoms u where u.item_id = l.item_id and u.uom = l.uom and l.uom <> i.uom), 1)"));
        sqlx::query(AssertSqlSafe(format!(
            "update {lines} l set uom = coalesce(l.uom, i.uom),
               uom_factor = coalesce((select u.factor from item_uoms u where u.item_id = l.item_id and u.uom = l.uom and l.uom <> i.uom), 1),
               unit_price = coalesce(l.unit_price, {usual})
             from items i where i.id = l.item_id and l.{fk} = $1"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
    }
    // A vendor's agreed price beats the last one paid, unless someone typed a different one.
    if kind == "po" {
        let usual = own("i.last_cost * l.uom_factor".into());
        sqlx::query(AssertSqlSafe(format!(
            "with best as (
               select l.id as line, v.price * l.uom_factor as price
               from purchase_order_lines l join purchase_orders h on h.id = l.order_id join items i on i.id = l.item_id
               cross join lateral (
                 select x.price from vendor_items x where x.party_id = h.party_id and x.item_id = l.item_id and x.price is not null
                   and x.min_qty <= l.qty * l.uom_factor and (x.currency is null or x.currency = h.currency) and (x.valid_to is null or x.valid_to >= h.date)
                 order by x.min_qty desc limit 1) v
               where l.order_id = $1 and (l.unit_price is null or l.unit_price = {usual}))
             update purchase_order_lines l set unit_price = best.price from best where l.id = best.line"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
    }
    let party = "(select party_id from {hdr} where id = $1)".replace("{hdr}", hdr);
    // A credit note gives back what was charged, so the customer's list only fills in a price nobody gave.
    if kind == "ar" {
        sqlx::query(AssertSqlSafe(list_price(lines, fk, hdr, "1", "l.unit_price is null and h.doc_type = 'credit'"))).bind(id).execute(&mut *c).await?;
    }
    let usual = own(format!("i.{price}"));
    // A rule for the party's tax zone beats the item's usual tax, unless someone chose a different code on the line.
    sqlx::query(AssertSqlSafe(format!(
        "update {lines} l set description = coalesce(l.description, i.name), unit_price = coalesce(l.unit_price, {usual}),
           tax_code_id = coalesce(
             case when l.tax_code_id is null or l.tax_code_id = i.tax_code_id then (
               select r.tax_code_id from business_accounts b join tax_zone_rules r on r.zone_id = b.tax_zone_id
               where b.id = {party} and (r.category is null or r.category = i.tax_category)
               order by r.category nulls last limit 1) end,
             l.tax_code_id, i.tax_code_id)
         from items i where i.id = l.item_id and l.{fk} = $1"
    )))
    .bind(id)
    .execute(&mut *c)
    .await?;
    // A balance brought across has no tax of its own: that was accounted for in the old system.
    let not_opening = if hdr == "invoices" { "and not (select opening from invoices where id = $1)" } else { "" };
    sqlx::query(AssertSqlSafe(format!(
        "update {lines} l set tax_code_id = b.tax_code_id from business_accounts b
         where l.{fk} = $1 and l.tax_code_id is null and b.id = {party} {not_opening}"
    )))
    .bind(id)
    .execute(&mut *c)
    .await?;
    // Selling prices: the customer's list beats the item's usual price, unless someone typed a different one.
    if matches!(kind, "ar" | "so") {
        let factor = if kind == "so" { "l.uom_factor" } else { "1" };
        // The price on a blanket order was agreed, so a list does not replace it, nor one already paid in a web shop. Nor does anything that has changed since
        // an order was confirmed: its invoice charges what the order said.
        let unlocked = if kind == "so" { "and l.blanket_line_id is null and not l.price_agreed" } else { "and l.so_line_id is null" };
        let agreed = if kind == "ar" { unlocked } else { "and not l.price_agreed" };
        let charges = if kind == "ar" { "and h.doc_type = 'invoice'" } else { "" };
        let base_qty = format!("(l.qty * {factor})");
        let usual = format!("(l.unit_price is null or l.unit_price = {}) {unlocked} {charges}", own(format!("i.sale_price * {factor}")));
        sqlx::query(AssertSqlSafe(list_price(lines, fk, hdr, factor, &usual))).bind(id).execute(&mut *c).await?;
        // A promotion's discount is reworked each time: it comes off if the line stops qualifying. One typed over it stays.
        sqlx::query(AssertSqlSafe(format!(
            "update {lines} l set promotion_id = null, discount_percent = case when l.discount_percent = p.discount_percent then null else l.discount_percent end
             from promotions p where l.{fk} = $1 and p.id = l.promotion_id"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
        // Credit notes give back what was charged, so no new offer applies to them.
        sqlx::query(AssertSqlSafe(format!(
            "with best as (
               select l.id as line, x.id as promotion, x.discount_percent as percent
               from {lines} l join {hdr} h on h.id = l.{fk} join business_accounts b on b.id = h.party_id
               cross join lateral (
                 select p.id, p.discount_percent from promotions p
                 where p.active and h.date between p.start_date and p.end_date and (p.item_id is null or p.item_id = l.item_id)
                   and (p.party_id is null or p.party_id = h.party_id) and p.min_qty <= {base_qty}
                   and (p.customer_class_id is null or p.customer_class_id = b.customer_class_id)
                   and (p.item_class_id is null or p.item_class_id = (select i.class_id from items i where i.id = l.item_id))
                 order by p.discount_percent desc, p.code limit 1) x
               where l.{fk} = $1 and l.discount_percent is null and x.discount_percent > b.discount_percent {charges} {unlocked})
             update {lines} l set discount_percent = best.percent, promotion_id = best.promotion from best where l.id = best.line"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "update {lines} l set discount_percent = b.discount_percent from {hdr} h, business_accounts b
             where l.{fk} = $1 and h.id = $1 and b.id = h.party_id and l.discount_percent is null and b.discount_percent > 0 {agreed}"
        )))
        .bind(id)
        .execute(&mut *c)
        .await?;
    }
    // Amounts round to the document's own currency: none for yen, three places for dinars.
    let dp = format!("(select ks_dp(currency) from {hdr} where id = $1)");
    let less = if matches!(kind, "ar" | "ap" | "so") { "(1 - coalesce(l.discount_percent, 0) / 100)" } else { "1" };
    sqlx::query(AssertSqlSafe(format!(
        "update {lines} l set amount = round(l.qty * coalesce(l.unit_price, 0) * {less}, {dp}),
           tax_amount = ks_line_tax(l.tax_code_id, round(l.qty * coalesce(l.unit_price, 0) * {less}, {dp}), {dp})
         where l.{fk} = $1"
    )))
    .bind(id)
    .execute(&mut *c)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "update {hdr} h set subtotal = s.a, tax_total = s.t, total = s.a + s.t
         from (select coalesce(sum(amount),0) a, coalesce(sum(tax_amount),0) t from {lines} where {fk} = $1) s where h.id = $1"
    )))
    .bind(id)
    .execute(&mut *c)
    .await?;
    Ok(())
}

fn body_map(v: Value) -> Result<Map<String, Value>> {
    match v {
        Value::Object(m) => Ok(m),
        _ => Err(AppError::BadRequest("Expected a JSON object.".into())),
    }
}

/// A new record in a class starts with whatever the class says, for anything not chosen. A form's usual tax is
/// only a starting point, so a class with its own tax beats it.
async fn apply_class(c: &mut PgConnection, r: &Res, body: &mut Map<String, Value>) -> Result<()> {
    let (column, table): (&str, &str) = match r.name {
        "customers" => ("customer_class_id", "customer_classes"),
        "vendors" => ("vendor_class_id", "vendor_classes"),
        "items" => ("class_id", "item_classes"),
        _ => return Ok(()),
    };
    let Some(class) = body.get(column).and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) else { return Ok(()) };
    let row: Option<Value> = sqlx::query_scalar(AssertSqlSafe(format!("select to_jsonb(t) from {table} t where t.id = $1"))).bind(class).fetch_optional(&mut *c).await?;
    let Some(Value::Object(row)) = row else { return rule("That class does not exist.") };
    let usual_tax: Option<Uuid> = sqlx::query_scalar("select default_tax_code_id from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    let usual_tax = usual_tax.map(|t| t.to_string());
    for (k, v) in row {
        if matches!(k.as_str(), "id" | "tenant_id" | "code" | "name" | "version") || v.is_null() {
            continue;
        }
        let unset = body.get(&k).is_none_or(|x| x.is_null() || x == "");
        let only_the_usual_tax = k == "tax_code_id" && body.get(&k).and_then(Value::as_str).map(str::to_string) == usual_tax;
        if unset || only_the_usual_tax {
            body.insert(k, v);
        }
    }
    Ok(())
}

pub async fn create_record(c: &mut PgConnection, ctx: &Ctx, r: &Res, mut body: Map<String, Value>) -> Result<Uuid> {
    drop_closed_fields(ctx, r, &mut body);
    apply_class(c, r, &mut body).await?;
    check_branch(ctx, r, &mut body, true)?;
    // A customer's usual delivery site, unless someone chose another.
    if r.table == "sales_orders" && body.get("ship_to_id").is_none_or(|v| v.is_null() || v == "") {
        let party = body.get("party_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        if let Some(party) = party {
            let usual: Option<Uuid> = sqlx::query_scalar("select id from customer_sites where party_id = $1 and is_default and active").bind(party).fetch_optional(&mut *c).await?;
            if let Some(site) = usual {
                body.insert("ship_to_id".into(), json!(site));
            }
        }
    }
    // With just the one warehouse there is nothing to ask. Otherwise it stays blank until someone chooses.
    if r.fields.iter().any(|f| f.name == "warehouse_id" && !f.readonly) && body.get("warehouse_id").is_none_or(|v| v.is_null() || v == "") {
        let only: Vec<Uuid> = sqlx::query_scalar("select id from warehouses limit 2").fetch_all(&mut *c).await?;
        if let [one] = only.as_slice() {
            body.insert("warehouse_id".into(), json!(one));
        }
    }
    let explicit_currency = body.get("currency").is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
    let mut obj = clean(&r.fields, &body, true)?;
    apply_defaults(r, ctx, &mut obj);
    party_currency(c, ctx, r, &mut obj, explicit_currency).await?;
    let mut extra: Vec<(&str, Value)> = r.fixed.iter().map(|(k, v)| (*k, parse_fixed(v))).collect();
    if let Some((key, prefix)) = r.number {
        extra.push(("number", json!(gl::next_number(c, key, prefix).await?)));
    }
    let id = insert_row(c, r.table, &obj, &extra).await?;
    save_lines(c, r, id, &body).await?;
    recalc(c, r, id).await?;
    save_custom(c, r, id, &body, true).await?;
    let after = read_row(c, r, id).await?;
    gl::audit(c, ctx, r.name, Some(id), "create", None, Some(&after)).await?;
    crate::tidy::assign(c, r, id).await?;
    Ok(id)
}

fn parse_fixed(v: &str) -> Value {
    match v {
        "true" => json!(true),
        "false" => json!(false),
        o => json!(o),
    }
}

pub async fn create(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Json(body): Json<Value>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "write")?;
    if !r.can_create {
        return rule(format!("{} are not created directly.", r.title));
    }
    if r.name == "roles" {
        check_rights(body.get("perms"))?;
    }
    let mut body = body_map(body)?;
    // A form Ask Keelson drafted says so, and the record's history keeps the words it was drafted from and the
    // doubts the person confirmed. The record itself is made exactly as one typed by hand.
    let drafted = body.remove("_drafted");
    let mut tx = ctx.begin(&st).await?;
    guard_admin_write(&ctx, r, &body)?;
    if r.name == "email_templates" && body.get("is_default") != Some(&Value::Bool(false)) && let Some(resource) = body.get("resource").and_then(Value::as_str) {
        crate::emailing::take_over_default(&mut tx, resource, None).await?;
    }
    let id = create_record(&mut tx, &ctx, r, body).await?;
    if let Some(d) = drafted.filter(Value::is_object) {
        let request: String = d["request"].as_str().unwrap_or("").chars().take(500).collect();
        let confirmed: Vec<String> = d["confirmed"].as_array().into_iter().flatten().filter_map(Value::as_str).take(40).map(|s| s.chars().take(300).collect()).collect();
        let changed: Vec<String> = d["changed"].as_array().into_iter().flatten().filter_map(Value::as_str).take(40).map(|s| s.chars().take(300).collect()).collect();
        gl::audit(&mut tx, &ctx, r.name, Some(id), "drafted by Ask Keelson", None, Some(&json!({"request": request, "confirmed": confirmed, "changed": changed}))).await?;
    }
    let mut row = if r.name == "email_templates" { crate::emailing::settle_template(&mut tx, r, id).await? } else { read_row(&mut tx, r, id).await? };
    let mail = crate::automation::on_change(&mut tx, &ctx, r.name, id, None, &row).await?;
    tx.commit().await?;
    crate::automation::send_all(&st, ctx.tenant_id, mail).await;
    redact(&ctx, r, &mut row);
    Ok(Json(row))
}

fn guard_admin_write(ctx: &Ctx, r: &Res, body: &Map<String, Value>) -> Result<()> {
    if r.name == "custom_reports" {
        crate::designer::validate_saved(ctx, body)?;
    }
    if r.name == "dashboards" {
        crate::designer::validate_dashboard(body)?;
    }
    if r.name == "roles"
        && let Some(Value::Array(p)) = body.get("perms")
            && p.iter().any(|x| !x.is_string()) {
                return rule("Permissions must be a list of names.");
            }
    Ok(())
}

/// Saving a role or user must never leave a company without an administrator.
/// A role's rights have to be ones that exist, however they arrive. A mistyped right would otherwise do nothing, silently.
fn check_rights(perms: Option<&Value>) -> Result<()> {
    let Some(rights) = perms else { return Ok(()) };
    let Some(rights) = rights.as_array() else { return rule("A role's rights must be a list.") };
    let area = |m: &str| crate::meta::MODULES.iter().any(|(k, _)| *k == m) || m == "portal";
    for right in rights {
        let p = right.as_str().unwrap_or_default();
        let ok = match p.split_once(':') {
            _ if p == "*" || p == "companies.create" => true,
            Some(("screen", rest)) => rest.split_once('=').is_some_and(|(s, l)| crate::meta::RESOURCES.iter().any(|r| r.name == s) && matches!(l, "none" | "view" | "edit" | "full")),
            Some(("report", rest)) => rest.split_once('=').is_some_and(|(s, l)| crate::meta::REPORTS.iter().any(|r| r.name == s) && matches!(l, "none" | "view")),
            Some(("field", rest)) => rest.split_once('=').is_some_and(|(s, l)| s.split_once('.').is_some_and(|(res, _)| crate::meta::RESOURCES.iter().any(|r| r.name == res)) && matches!(l, "none" | "view")),
            Some(_) => false,
            None => p.split_once('.').is_some_and(|(m, op)| area(m) && matches!(op, "read" | "write" | "post" | "delete" | "*")),
        };
        if !ok {
            return rule(format!("There is no such right as {p}."));
        }
    }
    Ok(())
}

pub async fn ensure_admin_remains(c: &mut PgConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from memberships m join roles r on r.id = m.role_id where m.active and ('*' = any(r.perms) or 'admin.*' = any(r.perms))",
    )
    .fetch_one(&mut *c)
    .await?;
    if n == 0 {
        return rule("A company needs at least one active administrator.");
    }
    Ok(())
}

pub async fn update(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>, Json(body): Json<Value>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "write")?;
    if !r.can_edit {
        return rule(format!("{} cannot be edited.", r.title));
    }
    let mut body = body_map(body)?;
    drop_closed_fields(&ctx, r, &mut body);
    check_branch(&ctx, r, &mut body, false)?;
    let mut tx = ctx.begin(&st).await?;
    guard_admin_write(&ctx, r, &body)?;
    // Lock first: a concurrent release must not slip between the status check and the write.
    let lock = format!("select to_jsonb(t) ->> 'status' from {} t where t.id = $1{} for update", r.table, fixed_where(r, "t"));
    let status: Option<String> = sqlx::query_scalar(AssertSqlSafe(lock.clone())).bind(id).fetch_one(&mut *tx).await?;
    if !r.edit_when.is_empty() && !status.as_deref().is_some_and(|s| r.edit_when.contains(&s)) {
        return rule(format!("This {} can no longer be edited.", r.singular.to_lowercase()));
    }
    let before = read_row(&mut tx, r, id).await?;
    if r.name == "roles" {
        check_rights(body.get("perms"))?;
        // The one role that can do everything stays that way, so a company can always get back in.
        let everything = before["perms"].as_array().is_some_and(|p| p.iter().any(|x| x == "*"));
        if before["builtin"] == true && everything && (body.get("perms").is_some_and(|p| p != &before["perms"]) || body.get("name").is_some_and(|n| n != &before["name"])) {
            return rule("This standard role can always do everything. To make something narrower, copy it.");
        }
    }
    if r.name == "email_templates" && body.get("is_default") == Some(&Value::Bool(true)) && let Some(resource) = body.get("resource").or(before.get("resource")).and_then(Value::as_str) {
        crate::emailing::take_over_default(&mut tx, resource, Some(id)).await?;
    }
    let obj = clean(&r.fields, &body, false)?;
    if r.name == "memberships" && obj.get("active") == Some(&Value::Bool(true)) && let Some(user) = before["user_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) {
        crate::tenants::seat_to_switch_on(&mut tx, &st, ctx.tenant_id, user).await?;
    }
    let version = body.get("version").and_then(Value::as_i64);
    // Any change at all moves the version on, since an approval is for one exact version.
    if !obj.is_empty() || version.is_some() || body.contains_key("lines") || body.contains_key("custom") {
        let cols = obj.keys().cloned().collect::<Vec<_>>().join(", ");
        let set = if obj.is_empty() { String::new() } else { format!("({cols}) = (select {cols} from jsonb_populate_record(null::{}, $3)), ", r.table) };
        let sql = format!("update {} set {set}version = version + 1 where id = $1 and ($2::int is null or version = $2)", r.table);
        let done = sqlx::query(AssertSqlSafe(sql.clone())).bind(id).bind(version.map(|v| v as i32)).bind(Value::Object(obj)).execute(&mut *tx).await?;
        if done.rows_affected() == 0 {
            return Err(AppError::Conflict("Someone else changed this record. Reload to see their changes.".into()));
        }
    }
    save_lines(&mut tx, r, id, &body).await?;
    recalc(&mut tx, r, id).await?;
    save_custom(&mut tx, r, id, &body, false).await?;
    if matches!(r.name, "memberships" | "roles") {
        ensure_admin_remains(&mut tx).await?;
    }
    let mut after = if r.name == "email_templates" { crate::emailing::settle_template(&mut tx, r, id).await? } else { read_row(&mut tx, r, id).await? };
    gl::audit(&mut tx, &ctx, r.name, Some(id), "update", Some(&before), Some(&after)).await?;
    let mail = crate::automation::on_change(&mut tx, &ctx, r.name, id, Some(&before), &after).await?;
    tx.commit().await?;
    crate::automation::send_all(&st, ctx.tenant_id, mail).await;
    redact(&ctx, r, &mut after);
    Ok(Json(after))
}

pub async fn delete(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "write")?;
    if !r.can_delete {
        return rule(format!("{} cannot be deleted.", r.title));
    }
    let mut tx = ctx.begin(&st).await?;
    // Lock first, as an edit does: a release must not slip between the status check and the delete.
    sqlx::query(AssertSqlSafe(format!("select 1 from {} t where t.id = $1{} for update", r.table, fixed_where(r, "t")))).bind(id).fetch_one(&mut *tx).await?;
    let before = read_row(&mut tx, r, id).await?;
    if r.name == "roles" {
        if before["builtin"] == true {
            return rule("Standard roles can't be deleted.");
        }
        let people: i64 = sqlx::query_scalar("select count(*) from memberships where role_id = $1").bind(id).fetch_one(&mut *tx).await?;
        let waiting: i64 = sqlx::query_scalar("select count(*) from invites where role_id = $1 and accepted_at is null").bind(id).fetch_one(&mut *tx).await?;
        if people + waiting > 0 {
            return rule(format!("{} people have this role. Give them another first.", people + waiting));
        }
    }
    let status = before.get("status").and_then(Value::as_str);
    if !r.delete_when.is_empty() && !status.is_some_and(|s| r.delete_when.contains(&s)) {
        return rule(format!("This {} can no longer be deleted.", r.singular.to_lowercase()));
    }
    if r.table == "invoices" {
        crate::subledger::free_sources(&mut tx, id).await?;
        // The period stays billed, as it does when a contract's bill is voided: deleting one is a choice not to charge it.
        sqlx::query("update contract_bills set invoice_id = null where invoice_id = $1").bind(id).execute(&mut *tx).await?;
    }
    sqlx::query(AssertSqlSafe(format!("delete from {} t where t.id = $1{}", r.table, fixed_where(r, "t")))).bind(id).execute(&mut *tx).await?;
    sqlx::query("delete from custom_values where entity = $1 and entity_id = $2").bind(r.name).bind(id).execute(&mut *tx).await?;
    // Nobody could reach its files again, and they would go on counting towards the company's storage.
    sqlx::query("delete from attachments where entity = $1 and entity_id = $2").bind(r.name).bind(id).execute(&mut *tx).await?;
    if matches!(r.name, "memberships" | "roles") {
        ensure_admin_remains(&mut tx).await?;
    }
    gl::audit(&mut tx, &ctx, r.name, Some(id), "delete", Some(&before), None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Starts a CSV field with a quote if it could be run as a spreadsheet formula when opened.
pub fn csv_safe(s: &str) -> String {
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) && s.parse::<f64>().is_err() { format!("'{s}") } else { s.to_string() }
}

fn csv_cell(row: &Value, fld: &Field) -> String {
    let label = format!("{}__label", fld.name);
    let v = row.get(&label).filter(|v| !v.is_null()).or_else(|| row.get(fld.name));
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => csv_safe(s),
        Some(Value::Number(n)) => trim_number(&n.to_string()),
        Some(o) => o.to_string(),
    }
}

/// Stored money has four places; a spreadsheet does not need 100.0000.
pub fn trim_number(s: &str) -> String {
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() }
}

pub fn csv_response(filename: &str, body: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}.csv\"")),
        ],
        body,
    )
        .into_response()
}

pub async fn export_csv(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(mut q): Query<HashMap<String, String>>) -> Result<Response> {
    let r = res(&name)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    drop_hidden_queries(&ctx, r, &mut q);
    let (rows, _) = list_rows(&mut tx, r, &q, 100_000, 0).await?;
    let mut defs = if has_custom(r) { custom_defs(&mut tx, r).await? } else { vec![] };
    defs.retain(|d| !ctx.field_hidden(r.name, &format!("custom.{}", d.name)));
    tx.commit().await?;
    let mut w = csv::Writer::from_writer(vec![]);
    let shown: Vec<&Field> = r.fields.iter().filter(|f| !ctx.field_hidden(r.name, f.name)).collect();
    let headers: Vec<&str> = shown.iter().map(|f| f.label).chain(defs.iter().map(|d| d.label.as_str())).collect();
    w.write_record(&headers).map_err(anyhow::Error::from)?;
    for row in &rows {
        let mut cells: Vec<String> = shown.iter().map(|f| csv_cell(row, f)).collect();
        cells.extend(defs.iter().map(|d| match &row["custom"][&d.name] {
            Value::Null => String::new(),
            Value::String(s) => csv_safe(s),
            o => o.to_string(),
        }));
        w.write_record(&cells).map_err(anyhow::Error::from)?;
    }
    let body = w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?;
    Ok(csv_response(r.name, body))
}

/// Finds the id of a referenced record from what people put in a spreadsheet: its code, or its id.
async fn resolve_ref(tx: &mut Tx, target: &str, text: &str) -> Result<Value> {
    if target == "currencies" {
        return Ok(json!(text.to_uppercase()));
    }
    if Uuid::parse_str(text).is_ok() {
        return Ok(json!(text));
    }
    let tr = res(target)?;
    let code = ["code", "sku", "number", "name"].into_iter().find(|c| tr.field(c).is_some()).ok_or(AppError::NotFound)?;
    let sql = format!("select id from {} t where t.{code} = $1{}", tr.table, fixed_where(tr, "t"));
    let found: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(sql.clone())).bind(text).fetch_optional(&mut **tx).await?;
    match found {
        Some(i) => Ok(json!(i)),
        None => rule(format!("No {} with {code} '{text}'.", tr.singular.to_lowercase())),
    }
}

/// All-or-nothing CSV import. A single bad row rejects the whole file and names the row.
pub async fn import_csv(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, body: String) -> Result<Json<Value>> {
    let r = res(&name)?;
    let count = import_text(&ctx, &st, r, body).await?;
    Ok(Json(json!({"imported": count})))
}

/// All or nothing: one bad row stops the whole file, and says which row.
pub async fn import_text(ctx: &Ctx, st: &AppState, r: &'static Res, body: String) -> Result<i64> {
    ctx.need_res(r, "write")?;
    if !r.importable {
        return rule(format!("{} cannot be imported.", r.title));
    }
    let mut rd = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(body.as_bytes());
    let headers = rd.headers().map_err(|e| AppError::BadRequest(format!("Could not read the CSV header: {e}")))?.clone();
    let cols: Vec<Option<&Field>> = headers
        .iter()
        .map(|h| r.fields.iter().find(|f| f.name.eq_ignore_ascii_case(h) || f.label.eq_ignore_ascii_case(h)))
        .collect();
    let mut tx = ctx.begin(st).await?;
    let defs = custom_defs(&mut tx, r).await?;
    let custom_cols: Vec<Option<String>> = headers.iter().map(|h| defs.iter().find(|d| d.name.eq_ignore_ascii_case(h) || d.label.eq_ignore_ascii_case(h)).map(|d| d.name.clone())).collect();
    let mut count = 0i64;
    for (i, rec) in rd.records().enumerate() {
        let row_no = i + 2;
        let rec = rec.map_err(|e| AppError::BadRequest(format!("Row {row_no}: {e}")))?;
        let mut m = Map::new();
        for (cell, fld) in rec.iter().zip(cols.iter()) {
            let Some(fld) = fld else { continue };
            if cell.is_empty() || fld.readonly {
                continue;
            }
            let v = match fld.kind {
                "ref" => resolve_ref(&mut tx, fld.target.unwrap_or_default(), cell).await.map_err(|e| prefix_row(e, row_no))?,
                "bool" => json!(matches!(cell.to_ascii_lowercase().as_str(), "true" | "yes" | "1" | "y")),
                _ => json!(cell),
            };
            m.insert(fld.name.to_string(), v);
        }
        // A file is the form in bulk, so a row that says nothing about tax takes the company's usual tax, as the form
        // would show it. Without it, a line with no item to an imported customer would carry no VAT at all.
        for fld in r.fields.iter().filter(|f| f.default == Some("company_tax") && !f.readonly) {
            if !m.contains_key(fld.name) {
                let usual: Option<Uuid> = sqlx::query_scalar("select default_tax_code_id from tenants where id = app_tenant()").fetch_one(&mut *tx).await?;
                if let Some(code) = usual {
                    m.insert(fld.name.to_string(), json!(code));
                }
            }
        }
        let custom: Map<String, Value> = rec.iter().zip(custom_cols.iter()).filter_map(|(cell, c)| c.as_ref().filter(|_| !cell.is_empty()).map(|c| (c.clone(), json!(cell)))).collect();
        if !custom.is_empty() {
            m.insert("custom".into(), Value::Object(custom));
        }
        create_record(&mut tx, ctx, r, m).await.map_err(|e| prefix_row(e, row_no))?;
        count += 1;
    }
    tx.commit().await?;
    Ok(count)
}

fn prefix_row(e: AppError, row: usize) -> AppError {
    match e {
        AppError::Rule(m) => AppError::Rule(format!("Row {row}: {m}")),
        AppError::Conflict(m) => AppError::Conflict(format!("Row {row}: {m}")),
        AppError::BadRequest(m) => AppError::BadRequest(format!("Row {row}: {m}")),
        o => o,
    }
}

pub async fn history(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('at', at, 'who', user_name, 'action', action) from audit_log where entity = $1 and entity_id = $2 order by at desc limit 100",
    )
    .bind(r.name)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let notes: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('at', created_at, 'who', author, 'body', body) from notes where entity = $1 and entity_id = $2 order by created_at desc limit 100",
    )
    .bind(r.name)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"history": rows, "notes": notes})))
}

pub async fn add_note(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>, Json(body): Json<Value>) -> Result<Json<Value>> {
    let r = res(&name)?;
    ctx.need_res(r, "write")?;
    let text = body.get("body").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let Some(text) = text else { return rule("Write something first.") };
    let mut tx = ctx.begin(&st).await?;
    read_row(&mut tx, r, id).await?;
    sqlx::query("insert into notes (entity, entity_id, body, author) values ($1,$2,$3,$4)")
        .bind(r.name)
        .bind(id)
        .bind(text)
        .bind(&ctx.user_name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Everything a company has stored, as one JSON file. Customers can always leave with their data.
pub async fn export_all(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut out = Map::new();
    let mut tx = ctx.begin(&st).await?;
    let mut seen = std::collections::HashSet::new();
    for r in meta::RESOURCES.iter() {
        if r.table == "currencies" || !seen.insert(r.table) {
            continue;
        }
        let mut hidden = String::from("to_jsonb(t)");
        // A company's export holds everything of theirs, but never secrets or their hashes.
        for h in r.hidden.iter().filter(|h| h.ends_with("_enc") || h.ends_with("_hash")) {
            hidden = format!("({hidden} - '{h}')");
        }
        let rows: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!("select {hidden} from {} t", r.table))).fetch_all(&mut *tx).await?;
        out.insert(r.table.to_string(), Value::Array(rows));
        if let Some(l) = &r.lines
            && seen.insert(l.table) {
                let rows: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!("select to_jsonb(t) from {} t", l.table))).fetch_all(&mut *tx).await?;
                out.insert(l.table.to_string(), Value::Array(rows));
            }
    }
    for table in ["credit_refunds", "contract_bills", "contract_bill_lines", "pos_sales", "pos_refunds", "pos_refund_lines", "invoice_adjustments", "allocation_runs", "applications", "depreciation_entries", "stock_balances", "numbering", "notes", "fx_revaluation_lines", "invoice_tax_lines", "stock_locations", "stock_move_lots", "stock_layers", "deferral_entries", "pay_run_amounts", "pay_run_statutory", "custom_values"] {
        let rows: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!("select to_jsonb(t) from {table} t"))).fetch_all(&mut *tx).await?;
        out.insert(table.to_string(), Value::Array(rows));
    }
    tx.commit().await?;
    Ok(Json(Value::Object(out)))
}
