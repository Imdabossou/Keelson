//! Getting around: everything connected to a record, and finding any record from one box.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::meta::{self, Res};
use axum::Json;
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// Links the screens do not show as a field. Each gives the rows of `.1` connected to a record of `.0`, with `$1` its id.
const LINKS_BY_HAND: &[(&str, &str, &str)] = &[
    ("sales_orders", "ar_invoices", "t.source_order_id = $1"),
    ("purchase_orders", "ap_bills", "t.source_order_id = $1"),
    ("ar_invoices", "ar_payments", "t.id in (select a.payment_id from applications a where a.invoice_id = $1 and not a.reversed)"),
    ("ap_bills", "ap_payments", "t.id in (select a.payment_id from applications a where a.invoice_id = $1 and not a.reversed)"),
    ("ar_payments", "ar_invoices", "t.id in (select a.invoice_id from applications a where a.payment_id = $1 and not a.reversed)"),
    ("ap_payments", "ap_bills", "t.id in (select a.invoice_id from applications a where a.payment_id = $1 and not a.reversed)"),
    ("contracts", "ar_invoices", "t.id in (select b.invoice_id from contract_bills b where b.contract_id = $1)"),
    ("ar_invoices", "sales_orders", "t.id = (select i.source_order_id from invoices i where i.id = $1)"),
    ("ap_bills", "purchase_orders", "t.id = (select i.source_order_id from invoices i where i.id = $1)"),
    ("ar_invoices", "shipments", "t.order_id = (select i.source_order_id from invoices i where i.id = $1)"),
    ("ar_invoices", "contracts", "t.id in (select b.contract_id from contract_bills b where b.invoice_id = $1)"),
];

fn label_of(r: &Res) -> String {
    r.label_sql.split(" || ").map(|p| if p.starts_with('\'') { p.to_string() } else { format!("t.{p}") }).collect::<Vec<_>>().join(" || ")
}

/// Only records that are events in a business's life: pointing at a tax code does not make an invoice related to it.
fn is_document(r: &Res) -> bool {
    r.number.is_some() || r.fields.iter().any(|f| f.name == "status") || matches!(r.name, "contacts" | "activities" | "cases" | "opportunities" | "customer_sites")
}

async fn group(c: &mut PgConnection, r: &Res, condition: &str, id: Uuid) -> Result<Option<Value>> {
    let scope = crud::fixed_where(r, "t");
    let has_status = r.fields.iter().any(|f| f.name == "status");
    let status = if has_status { "t.status" } else { "null" };
    let total: i64 = sqlx::query_scalar(AssertSqlSafe(format!("select count(*) from {} t where ({condition}){scope}", r.table))).bind(id).fetch_one(&mut *c).await?;
    if total == 0 {
        return Ok(None);
    }
    let rows: Vec<Value> = sqlx::query_scalar(AssertSqlSafe(format!(
        "select jsonb_build_object('id', t.id, 'label', {label}, 'status', {status}) from {table} t where ({condition}){scope} order by {order} limit 5",
        label = label_of(r),
        table = r.table,
        order = r.order.split(',').map(|p| format!("t.{}", p.trim())).collect::<Vec<_>>().join(", "),
    )))
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    Ok(Some(json!({"res": r.name, "title": r.title, "total": total, "rows": rows})))
}

/// What is connected to a record, limited to the screens this person can open.
pub async fn related(ctx: Ctx, State(st): State<AppState>, Path((name, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    let parent = crud::res(&name)?;
    ctx.need_res(parent, "read")?;
    let mut tx = ctx.begin(&st).await?;
    crud::read_row(&mut tx, parent, id).await?;
    let mut groups = vec![];
    let mut seen = vec![];
    for (from, to, condition) in LINKS_BY_HAND.iter().filter(|l| l.0 == name) {
        let r = crud::res(to)?;
        debug_assert_eq!(*from, name);
        if ctx.can_res(r, "read") && !seen.contains(&r.name) {
            seen.push(r.name);
            if let Some(g) = group(&mut tx, r, condition, id).await? {
                groups.push(g);
            }
        }
    }
    for r in meta::RESOURCES.iter().filter(|r| r.nav && is_document(r) && ctx.can_res(r, "read") && !seen.contains(&r.name)) {
        let refs: Vec<String> = r.fields.iter().filter(|f| f.target == Some(name.as_str()) && !ctx.field_hidden(r.name, f.name)).map(|f| format!("t.{} = $1", f.name)).collect();
        if refs.is_empty() {
            continue;
        }
        if let Some(g) = group(&mut tx, r, &refs.join(" or "), id).await? {
            groups.push(g);
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"groups": groups})))
}

/// Finds records across every screen this person can open, by what each screen searches on.
pub async fn search(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    let term = q.get("q").map(|s| s.trim()).unwrap_or("");
    if term.chars().count() < 2 {
        return Ok(Json(json!({"rows": []})));
    }
    let pattern = format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut tx = ctx.begin(&st).await?;
    let mut rows = vec![];
    for r in meta::RESOURCES.iter().filter(|r| r.nav && !r.search.is_empty() && r.module != "admin" && ctx.can_res(r, "read")) {
        let cols: Vec<String> = r.search.iter().filter(|c| !ctx.field_hidden(r.name, c)).map(|c| format!("t.{c}::text ilike $1")).collect();
        if cols.is_empty() {
            continue;
        }
        let sql = format!("select t.id, {label} as label from {table} t where ({cols}){scope} order by {order} limit 4",
            label = label_of(r), table = r.table, cols = cols.join(" or "), scope = crud::fixed_where(r, "t"),
            order = r.order.split(',').map(|p| format!("t.{}", p.trim())).collect::<Vec<_>>().join(", "));
        for row in sqlx::query(AssertSqlSafe(sql)).bind(&pattern).fetch_all(&mut *tx).await? {
            rows.push(json!({"res": r.name, "title": r.singular, "id": row.get::<Uuid, _>("id"), "label": row.get::<Option<String>, _>("label")}));
        }
        if rows.len() >= 30 {
            break;
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}
