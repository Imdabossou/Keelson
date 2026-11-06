//! Requests about a person's data: find everything held, hand a copy over, and erase it once it needn't be kept.
//! Financial records have to outlast the person's wish, so anyone with recent ones stays until the company's retention period ends.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::{Months, NaiveDate};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

const ERASED: &str = "Erased person";

pub async fn search(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let term = q.get("q").map(|s| s.trim().to_lowercase()).unwrap_or_default();
    if term.chars().count() < 3 {
        return rule("Enter at least three letters of a name or email address.");
    }
    let like = format!("%{}%", term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (
           select 'contact' as kind, id, name, email from contacts where name <> 'Erased person' and (lower(name) like $1 or lower(email) like $1)
           union all select 'lead', id, name, email from leads where name <> 'Erased person' and (lower(name) like $1 or lower(email) like $1)
           union all select 'account', id, name, email from business_accounts where name <> 'Erased person' and (lower(name) like $1 or lower(email) like $1)
           union all select 'employee', id, name, email from employees where name <> 'Erased person' and (lower(name) like $1 or lower(email) like $1)
         ) x order by kind, name limit 100",
    )
    .bind(&like)
    .fetch_all(&mut *tx)
    .await?;
    let mut out = vec![];
    for mut r in rows {
        let kind = r["kind"].as_str().unwrap_or("").to_string();
        let id: Uuid = r["id"].as_str().and_then(|s| s.parse().ok()).ok_or(AppError::NotFound)?;
        r["kept_until"] = json!(kept_until(&mut tx, &kind, id).await?);
        out.push(r);
    }
    gl::audit(&mut tx, &ctx, "privacy", None, "search", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": out})))
}

/// The last day this person's details have to stay because of records about them. None means they can go now.
async fn kept_until(c: &mut PgConnection, kind: &str, id: Uuid) -> Result<Option<NaiveDate>> {
    let last: Option<NaiveDate> = match kind {
        "account" => sqlx::query_scalar(
            "select greatest((select max(date) from invoices where party_id = $1), (select max(date) from payments where party_id = $1), (select max(date) from sales_orders where party_id = $1), (select max(date) from purchase_orders where party_id = $1), (select max(date) from shipments where party_id = $1), (select max(a.date) from invoice_adjustments a join invoices i on i.id = a.invoice_id where i.party_id = $1))",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?,
        "employee" => sqlx::query_scalar(
            "select greatest((select max(r.pay_date) from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = $1 and r.status <> 'draft'), (select max(date) from time_entries where employee_id = $1 and status <> 'draft'), (select max(end_date) from holiday_requests where employee_id = $1 and status = 'approved'), (select leave_date from employees where id = $1))",
        )
        .bind(id)
        .fetch_one(&mut *c)
        .await?,
        _ => None,
    };
    let years: i32 = sqlx::query_scalar("select retention_years from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    Ok(last.and_then(|d| d.checked_add_months(Months::new(years as u32 * 12))).filter(|d| *d >= chrono::Local::now().date_naive()))
}

async fn one(c: &mut PgConnection, sql: &str, id: Uuid) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(id).fetch_all(&mut *c).await?)
}

/// A copy of what is held about someone, in a form they can read and take elsewhere.
pub async fn export(ctx: Ctx, State(st): State<AppState>, Path((kind, id)): Path<(String, Uuid)>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let mut held = serde_json::Map::new();
    let sets: &[(&str, &str)] = match kind.as_str() {
        "contact" => &[("contact", "select to_jsonb(t) - 'tenant_id' from contacts t where id = $1"), ("cases", "select to_jsonb(t) - 'tenant_id' from cases t where contact_id = $1"), ("campaigns", "select to_jsonb(t) - 'tenant_id' from campaign_members t where contact_id = $1")],
        "lead" => &[("lead", "select to_jsonb(t) - 'tenant_id' from leads t where id = $1"), ("activities", "select to_jsonb(t) - 'tenant_id' from activities t where lead_id = $1"), ("campaigns", "select to_jsonb(t) - 'tenant_id' from campaign_members t where lead_id = $1")],
        "account" => &[
            ("account", "select to_jsonb(t) - 'tenant_id' from business_accounts t where id = $1"),
            ("contacts", "select to_jsonb(t) - 'tenant_id' from contacts t where account_id = $1"),
            ("delivery_addresses", "select to_jsonb(t) - 'tenant_id' from customer_sites t where party_id = $1"),
            ("documents", "select jsonb_build_object('number', number, 'date', date, 'total', total, 'status', status) from invoices where party_id = $1 order by date"),
            ("orders", "select jsonb_build_object('number', number, 'date', date, 'status', status) from sales_orders where party_id = $1 order by date"),
            ("payments", "select jsonb_build_object('number', number, 'date', date, 'amount', amount) from payments where party_id = $1 order by date"),
            ("cases", "select to_jsonb(t) - 'tenant_id' from cases t where account_id = $1"),
            ("activities", "select to_jsonb(t) - 'tenant_id' from activities t where account_id = $1"),
        ],
        "employee" => &[
            ("employee", "select to_jsonb(t) - 'tenant_id' from employees t where id = $1"),
            ("pay", "select jsonb_build_object('pay_date', r.pay_date, 'number', r.number, 'gross', l.gross, 'deductions', l.deductions, 'net', l.net, 'employer_cost', l.employer_cost) from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = $1 and r.status <> 'draft' order by r.pay_date"),
            ("time", "select to_jsonb(t) - 'tenant_id' from time_entries t where employee_id = $1 order by date"),
            ("holiday", "select to_jsonb(t) - 'tenant_id' from holiday_requests t where employee_id = $1 order by start_date"),
            ("holiday_adjustments", "select to_jsonb(t) - 'tenant_id' from holiday_adjustments t where employee_id = $1 order by date"),
            ("absences", "select to_jsonb(t) - 'tenant_id' from statutory_absences t where employee_id = $1 order by start_date"),
        ],
        _ => return rule("Choose a contact, lead, account or employee."),
    };
    for (name, sql) in sets {
        let rows = one(&mut tx, sql, id).await?;
        held.insert((*name).to_string(), Value::Array(rows));
    }
    let main = sets[0].0;
    if held[main].as_array().is_none_or(Vec::is_empty) {
        return Err(AppError::NotFound);
    }
    gl::audit(&mut tx, &ctx, "privacy", Some(id), "export", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"held": held, "exported_on": chrono::Local::now().date_naive()})))
}

#[derive(Deserialize)]
pub struct Erase {
    pub confirm: bool,
}

/// Their address and what was sent to them come out of the record of emails. That something was sent stays.
async fn wipe_mail(c: &mut PgConnection, table: &str, filter: &str, id: Uuid) -> Result<()> {
    let sql = format!("update email_log set to_address = 'erased', subject = 'Erased', error = null where to_address <> 'erased' and lower(to_address) in (select lower(email) from {table} where {filter} and email is not null)");
    sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).execute(&mut *c).await?;
    Ok(())
}

async fn wipe_trail(c: &mut PgConnection, entities: &[&str], ids: &[Uuid]) -> Result<()> {
    sqlx::query("update audit_log set before = '{\"erased\": true}', after = '{\"erased\": true}' where entity = any($1) and entity_id = any($2) and (before is not null or after is not null)")
        .bind(entities)
        .bind(ids)
        .execute(&mut *c)
        .await?;
    sqlx::query("delete from notes where entity = any($1) and entity_id = any($2)").bind(entities).bind(ids).execute(&mut *c).await?;
    sqlx::query("delete from attachments where entity = any($1) and entity_id = any($2)").bind(entities).bind(ids).execute(&mut *c).await?;
    Ok(())
}

pub async fn erase(ctx: Ctx, State(st): State<AppState>, Path((kind, id)): Path<(String, Uuid)>, Json(b): Json<Erase>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if !b.confirm {
        return rule("Confirm this first: it can't be undone.");
    }
    let mut tx = ctx.begin(&st).await?;
    if let Some(until) = kept_until(&mut tx, &kind, id).await? {
        return rule(format!("Financial records about this person have to be kept until {}. Their details can go after that.", until.format("%-d %B %Y")));
    }
    let c: &mut PgConnection = &mut tx;
    let found = match kind.as_str() {
        "contact" => erase_contacts(c, "id = $1", id).await?,
        "lead" => {
            wipe_mail(c, "leads", "id = $1", id).await?;
            sqlx::query("update activities set notes = null where lead_id = $1").bind(id).execute(&mut *c).await?;
            sqlx::query("delete from campaign_members where lead_id = $1").bind(id).execute(&mut *c).await?;
            let n = sqlx::query("update leads set name = $2, company = null, email = null, phone = null, notes = null, do_not_contact = true, version = version + 1 where id = $1").bind(id).bind(ERASED).execute(&mut *c).await?.rows_affected();
            wipe_trail(c, &["leads"], &[id]).await?;
            n
        }
        "account" => {
            if sqlx::query_scalar::<_, bool>("select exists(select 1 from invoices where party_id = $1 and open_balance <> 0)").bind(id).fetch_one(&mut *c).await? {
                return rule("This account still has money open on it.");
            }
            wipe_mail(c, "business_accounts", "id = $1", id).await?;
            wipe_mail(c, "customer_sites", "party_id = $1", id).await?;
            erase_contacts(c, "account_id = $1", id).await?;
            sqlx::query("update customer_sites set name = $2, address = null, contact = null, phone = null, email = null, active = false, version = version + 1 where party_id = $1").bind(id).bind(ERASED).execute(&mut *c).await?;
            sqlx::query("update shipments set ship_name = null, ship_address = null where party_id = $1").bind(id).execute(&mut *c).await?;
            sqlx::query("update cases set description = null, resolution = null where account_id = $1").bind(id).execute(&mut *c).await?;
            sqlx::query("update activities set notes = null where account_id = $1").bind(id).execute(&mut *c).await?;
            let n = sqlx::query(
                "update business_accounts set name = $2, email = null, phone = null, address = null, tax_number = null, bank_name = null, sort_code = null, account_number = null, iban = null, bic = null,
                        bank_changed_by = null, bank_confirmed_by = null, latitude = null, longitude = null, cis_utr = null, cis_verification = null, active = false, version = version + 1 where id = $1",
            )
            .bind(id)
            .bind(ERASED)
            .execute(&mut *c)
            .await?
            .rows_affected();
            wipe_trail(c, &["customers", "vendors"], &[id]).await?;
            n
        }
        "employee" => {
            if sqlx::query_scalar::<_, bool>("select payroll_active and active from employees where id = $1").bind(id).fetch_optional(&mut *c).await?.unwrap_or(false) {
                return rule("Take this person off the payroll first.");
            }
            wipe_mail(c, "employees", "id = $1", id).await?;
            sqlx::query("update time_entries set notes = null where employee_id = $1").bind(id).execute(&mut *c).await?;
            sqlx::query("update holiday_requests set notes = null where employee_id = $1").bind(id).execute(&mut *c).await?;
            sqlx::query("delete from holiday_adjustments where employee_id = $1").bind(id).execute(&mut *c).await?;
            let n = sqlx::query(
                "update employees set name = $2, email = null, tax_code = null, tax_reference = null, date_of_birth = null, gender = null, address = null, postcode = null, active = false, payroll_active = false, version = version + 1 where id = $1",
            )
            .bind(id)
            .bind(ERASED)
            .execute(&mut *c)
            .await?
            .rows_affected();
            wipe_trail(c, &["employees", "payroll_employees"], &[id]).await?;
            n
        }
        _ => return rule("Choose a contact, lead, account or employee."),
    };
    if found == 0 {
        return Err(AppError::NotFound);
    }
    // That this happened is on record. Who it was about isn't.
    gl::audit(&mut tx, &ctx, "privacy", Some(id), "erased", None, Some(&json!({"kind": kind}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

async fn erase_contacts(c: &mut PgConnection, filter: &str, id: Uuid) -> Result<u64> {
    wipe_mail(c, "contacts", filter, id).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select id from contacts where {filter}"))).bind(id).fetch_all(&mut *c).await?;
    sqlx::query("delete from unsubscribe_tokens where contact_id = any($1)").bind(&ids).execute(&mut *c).await?;
    sqlx::query("delete from campaign_members where contact_id = any($1)").bind(&ids).execute(&mut *c).await?;
    let n = sqlx::query("update contacts set name = $2, title = null, email = null, phone = null, do_not_contact = true, version = version + 1 where id = any($1)").bind(&ids).bind(ERASED).execute(&mut *c).await?.rows_affected();
    wipe_trail(c, &["contacts"], &ids).await?;
    Ok(n)
}
