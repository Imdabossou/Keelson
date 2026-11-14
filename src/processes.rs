//! Finance processes around the ledger: approvals, recurring documents, deferrals, expense claims and commissions.
use crate::actions;
use crate::calc::{next_occurrence, round_dp};
use crate::crud;
use crate::ctx::{self, Ctx};
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use crate::meta::Res;
use crate::AppState;
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use std::collections::BTreeMap;
use std::str::FromStr;
use uuid::Uuid;

// ---------- approvals

/// The actions that a company can require sign-off for, and what they apply to.
pub const GATED: &[(&str, &str)] = &[
    ("purchase_orders", "approve"),
    ("sales_orders", "confirm"),
    ("ap_bills", "release"),
    ("ar_invoices", "release"),
    ("ap_payments", "release"),
    ("journals", "post"),
    ("expense_claims", "release"),
    ("payment_runs", "release"),
    ("requisitions", "approve"),
    ("project_changes", "approve"),
    ("engineering_changes", "approve"),
];

fn dec(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        Value::String(s) => Decimal::from_str(s).ok(),
        _ => None,
    }
}

async fn base_amount(c: &mut PgConnection, ctx: &Ctx, r: &Res, id: Uuid, row: &Value) -> Result<Decimal> {
    if r.name == "journals" {
        return Ok(sqlx::query_scalar("select coalesce(sum(debit), 0)::numeric from journal_lines where journal_id = $1").bind(id).fetch_one(&mut *c).await?);
    }
    let amount = dec(&row["total"]).or_else(|| dec(&row["amount"])).unwrap_or_default();
    let currency = if r.name == "ap_payments" {
        sqlx::query_scalar("select currency from bank_accounts where id = $1::uuid").bind(row["bank_account_id"].as_str()).fetch_one(&mut *c).await?
    } else {
        row["currency"].as_str().unwrap_or(&ctx.base_currency).to_string()
    };
    if currency == ctx.base_currency {
        return Ok(amount);
    }
    let date = row["date"].as_str().and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).unwrap_or_else(|| chrono::Local::now().date_naive());
    let rate = gl::resolve_rate(c, ctx, &currency, date, dec(&row["rate"])).await?;
    Ok(round_dp(amount * rate, ctx.base_dp))
}

/// If a rule covers this document and nobody has approved this exact version, raises a request and says so.
/// None means carry on. Editing a document changes its version, so an approval cannot be spent on different figures.
pub async fn gate(c: &mut PgConnection, ctx: &Ctx, r: &Res, id: Uuid, action: &str, row: &Value) -> Result<Option<String>> {
    if !GATED.contains(&(r.name, action)) {
        return Ok(None);
    }
    let amount = base_amount(c, ctx, r, id, row).await?;
    // The highest band this amount reaches decides who signs, and in what order.
    let chain = sqlx::query("select step, role_id, (select name from roles x where x.id = a.role_id) as role_name from approval_rules a where resource = $1 and active and min_amount = (select max(min_amount) from approval_rules where resource = $1 and active and min_amount <= $2) order by step")
        .bind(r.name)
        .bind(amount)
        .fetch_all(&mut *c)
        .await?;
    let version = row["version"].as_i64().unwrap_or(0) as i32;
    for link in &chain {
        let step: i32 = link.get("step");
        let role_name: String = link.get("role_name");
        let existing: Option<String> = sqlx::query_scalar("select status from approval_requests where entity_id = $1 and action = $2 and doc_version = $3 and amount = $4 and step = $5 order by created_at desc limit 1")
            .bind(id)
            .bind(action)
            .bind(version)
            .bind(amount)
            .bind(step)
            .fetch_optional(&mut *c)
            .await?;
        match existing.as_deref() {
            Some("approved") => continue,
            Some("pending") => return Ok(Some(format!("Still waiting for approval from {role_name}."))),
            _ => {}
        }
        sqlx::query("update approval_requests set status = 'superseded' where entity_id = $1 and action = $2 and status = 'pending'").bind(id).bind(action).execute(&mut *c).await?;
        sqlx::query("insert into approval_requests (entity, entity_id, doc_number, action, doc_version, amount, role_id, requested_by, requested_by_name, step) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(r.name)
            .bind(id)
            .bind(row["number"].as_str())
            .bind(action)
            .bind(version)
            .bind(amount)
            .bind(link.get::<Uuid, _>("role_id"))
            .bind(ctx.user_id)
            .bind(&ctx.user_name)
            .bind(step)
            .execute(&mut *c)
            .await?;
        return Ok(Some(format!("Sent for approval to {role_name}. Run this again once it is approved.")));
    }
    Ok(None)
}

/// Decides a request. The person asking can never approve their own, even as an administrator.
pub async fn decide(c: &mut PgConnection, ctx: &Ctx, id: Uuid, approve: bool, comment: Option<&str>) -> Result<()> {
    if ctx.read_only {
        return Err(AppError::Forbidden("This company is read-only.".into()));
    }
    let row = sqlx::query("select status, requested_by, role_id, entity, entity_id, doc_number, action, doc_version, amount, step, requested_by_name from approval_requests where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if row.get::<String, _>("status") != "pending" {
        return rule("This request has already been decided.");
    }
    if row.get::<Uuid, _>("requested_by") == ctx.user_id {
        return rule("Someone else must decide this: you asked for it.");
    }
    let mine: Uuid = sqlx::query_scalar("select role_id from memberships where user_id = $1").bind(ctx.user_id).fetch_one(&mut *c).await?;
    let wanted: Uuid = row.get("role_id");
    // Someone covering for a person with the right role can decide, for the dates agreed. It says so on the record.
    let mut standing_in: Option<String> = None;
    if mine != wanted && !ctx.perms.iter().any(|p| p == "*") {
        standing_in = sqlx::query_scalar(
            "select u.name from approval_delegates d join memberships f on f.id = d.from_membership_id join memberships t on t.id = d.to_membership_id join users u on u.id = f.user_id
             where d.active and current_date between d.from_date and d.to_date and t.user_id = $1 and t.active and f.role_id = $2 and f.user_id <> $3 limit 1",
        )
        .bind(ctx.user_id)
        .bind(wanted)
        .bind(row.get::<Uuid, _>("requested_by"))
        .fetch_optional(&mut *c)
        .await?;
        if standing_in.is_none() {
            return Err(AppError::Forbidden("Your role cannot decide this request.".into()));
        }
    }
    // Two signatures have to come from two people, or the chain means nothing.
    let (entity_id, action, doc_version, amount, step): (Uuid, String, i32, Decimal, i32) = (row.get("entity_id"), row.get("action"), row.get("doc_version"), row.get("amount"), row.get("step"));
    let signed_before: bool = sqlx::query_scalar("select exists(select 1 from approval_requests where entity_id = $1 and action = $2 and doc_version = $3 and amount = $4 and step < $5 and status = 'approved' and decided_by = $6)")
        .bind(entity_id)
        .bind(&action)
        .bind(doc_version)
        .bind(amount)
        .bind(step)
        .bind(ctx.user_id)
        .fetch_one(&mut *c)
        .await?;
    if approve && signed_before {
        return rule("You have already approved an earlier step of this. Someone else must approve this one.");
    }
    sqlx::query("update approval_requests set status = $2, decided_by_name = $3, decided_by = $5, decided_at = now(), comment = $4, on_behalf_of = $6, version = version + 1 where id = $1")
        .bind(id)
        .bind(if approve { "approved" } else { "rejected" })
        .bind(&ctx.user_name)
        .bind(comment)
        .bind(ctx.user_id)
        .bind(&standing_in)
        .execute(&mut *c)
        .await?;
    // The next person's request goes straight into their queue.
    if approve {
        let entity: String = row.get("entity");
        let next: Option<(i32, Uuid)> = sqlx::query_as("select step, role_id from approval_rules where resource = $1 and active and step > $2 and min_amount = (select max(min_amount) from approval_rules where resource = $1 and active and min_amount <= $3) order by step limit 1")
            .bind(&entity)
            .bind(step)
            .bind(amount)
            .fetch_optional(&mut *c)
            .await?;
        if let Some((next_step, role)) = next {
            sqlx::query("insert into approval_requests (entity, entity_id, doc_number, action, doc_version, amount, role_id, requested_by, requested_by_name, step) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
                .bind(&entity)
                .bind(entity_id)
                .bind(row.get::<Option<String>, _>("doc_number"))
                .bind(&action)
                .bind(doc_version)
                .bind(amount)
                .bind(role)
                .bind(row.get::<Uuid, _>("requested_by"))
                .bind(row.get::<Option<String>, _>("requested_by_name"))
                .bind(next_step)
                .execute(&mut *c)
                .await?;
        }
    }
    Ok(())
}

// ---------- recurring documents

/// Saves a document as the pattern for a repeating series.
pub async fn make_recurring(c: &mut PgConnection, ctx: &Ctx, r: &Res, id: Uuid, p: &Value) -> Result<Uuid> {
    let first = p["next_date"].as_str().and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).ok_or_else(|| AppError::Rule("Choose the first date.".into()))?;
    let name = p["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| AppError::Rule("Name this series.".into()))?;
    let end = p["end_date"].as_str().filter(|s| !s.is_empty()).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
    let frequency = p["frequency"].as_str().filter(|f| matches!(*f, "weekly" | "monthly" | "quarterly" | "yearly")).unwrap_or("monthly");
    Ok(sqlx::query_scalar("insert into recurring_templates (name, resource, source_id, frequency, anchor_day, next_date, end_date, auto_release, created_by) values ($1,$2,$3,$4,$5,$6,$7,$8,$9) returning id")
        .bind(name)
        .bind(r.name)
        .bind(id)
        .bind(frequency)
        .bind(first.day() as i32)
        .bind(first)
        .bind(end)
        .bind(p["auto_release"].as_bool().unwrap_or(false))
        .bind(ctx.user_id)
        .fetch_one(&mut *c)
        .await?)
}

async fn generate_one(c: &mut PgConnection, ctx: &Ctx, res: &'static Res, source: Uuid, date: NaiveDate, auto: bool) -> Result<Uuid> {
    let new_id = actions::duplicate(c, ctx, res, source).await?;
    let table = res.table;
    sqlx::query(AssertSqlSafe(format!("update {table} set date = $2 where id = $1"))).bind(new_id).bind(date).execute(&mut *c).await?;
    if auto {
        let action = if res.name == "journals" { "post" } else { "release" };
        let row = crud::read_row(c, res, new_id).await?;
        // A rule requiring approval still applies: the document waits as a draft with a request raised.
        if gate(c, ctx, res, new_id, action, &row).await?.is_none() {
            actions::dispatch(c, ctx, res, new_id, action, &Value::Null).await?;
        }
    }
    Ok(new_id)
}

/// Raises every occurrence due by a date. Each stands alone: one that fails is recorded and stops only its own series.
pub async fn run_due(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate, only: Option<Uuid>) -> Result<String> {
    let due = sqlx::query("select id, resource, source_id, frequency, anchor_day, next_date, end_date, auto_release from recurring_templates where active and next_date <= $1 and ($2::uuid is null or id = $2) for update")
        .bind(through)
        .bind(only)
        .fetch_all(&mut *c)
        .await?;
    let (mut made, mut failed) = (0, 0);
    for t in &due {
        let id: Uuid = t.get("id");
        let res = crud::res(t.get("resource"))?;
        let mut next: NaiveDate = t.get("next_date");
        let end: Option<NaiveDate> = t.get("end_date");
        let frequency: String = t.get("frequency");
        let anchor: i32 = t.get("anchor_day");
        let mut error: Option<String> = None;
        let mut runs = 0;
        while next <= through && end.is_none_or(|e| next <= e) {
            let mut sp = Connection::begin(&mut *c).await?;
            match generate_one(&mut sp, ctx, res, t.get("source_id"), next, t.get("auto_release")).await {
                Ok(_) => {
                    sp.commit().await?;
                    runs += 1;
                    made += 1;
                    next = next_occurrence(next, &frequency, anchor);
                }
                Err(e) => {
                    sp.rollback().await?;
                    error = Some(e.to_string());
                    failed += 1;
                    break;
                }
            }
        }
        let finished = end.is_some_and(|e| next > e);
        sqlx::query("update recurring_templates set next_date = $2, runs = runs + $3, last_error = $4, active = active and not $5, version = version + 1 where id = $1")
            .bind(id)
            .bind(next)
            .bind(runs)
            .bind(&error)
            .bind(finished)
            .execute(&mut *c)
            .await?;
    }
    Ok(if failed > 0 { format!("Raised {made} documents. {failed} series stopped on a problem: see their last error.") } else { format!("Raised {made} documents.") })
}

/// Background pass across all companies. Needs the owner connection, because no one company's view can list them all.
pub async fn scheduler_tick(st: &AppState, owner: &PgPool) -> anyhow::Result<usize> {
    let today = chrono::Local::now().date_naive();
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as("select distinct tenant_id, created_by from recurring_templates where active and next_date <= $1").bind(today).fetch_all(owner).await?;
    let mut done = 0;
    for (tenant, user) in due {
        let name: Option<String> = sqlx::query_scalar("select name from users where id = $1").bind(user).fetch_optional(&st.pool).await?;
        let Some(name) = name else { continue };
        // Whoever set a series up must still be allowed to: leaving the company stops it.
        let Ok(c) = ctx::load(st, user, name, tenant).await else { continue };
        if c.read_only || !c.can("gl.post") {
            continue;
        }
        let mut tx = c.begin(st).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        match run_due(&mut tx, &c, today, None).await {
            Ok(_) => {
                tx.commit().await?;
                done += 1;
            }
            Err(e) => tracing::error!("scheduled documents failed for a company: {e}"),
        }
    }
    Ok(done)
}

// ---------- deferred revenue and prepaid costs

/// A line spread over months: the money sits on the balance sheet until each month takes its share.
#[allow(clippy::too_many_arguments)]
pub async fn create_deferral(c: &mut PgConnection, side: &str, invoice: Uuid, description: &str, target: Uuid, project: Option<Uuid>, branch: Option<Uuid>, base: Decimal, months: i32, start: NaiveDate) -> Result<()> {
    sqlx::query("insert into deferrals (side, invoice_id, description, account_id, project_id, branch_id, total_base, months, start_date) values ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(side)
        .bind(invoice)
        .bind(description)
        .bind(target)
        .bind(project)
        .bind(branch)
        .bind(base)
        .bind(months)
        .bind(start)
        .execute(&mut *c)
        .await?;
    Ok(())
}

fn month_end(y: i32, m: u32) -> NaiveDate {
    let next = if m == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, m + 1, 1) };
    next.expect("valid").pred_opt().expect("valid")
}

/// Takes each month's share up to a date. Safe to repeat: months already done are skipped.
pub async fn recognize(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate) -> Result<String> {
    let rows = sqlx::query("select id, side, description, account_id, project_id, branch_id, total_base, months, start_date, recognized, months_done from deferrals where status = 'active' order by start_date for update").fetch_all(&mut *c).await?;
    let revenue_holding = gl::default_account(c, "deferred_revenue").await?;
    let prepaid_holding = gl::default_account(c, "prepaid_expense").await?;
    let mut by_month: BTreeMap<NaiveDate, Vec<(Uuid, Decimal, Line, Line)>> = BTreeMap::new();
    for d in &rows {
        let (months, start, mut done): (i32, NaiveDate, i32) = (d.get("months"), d.get("start_date"), d.get("months_done"));
        let total: Decimal = d.get("total_base");
        let mut taken: Decimal = d.get("recognized");
        let is_ar = d.get::<String, _>("side") == "ar";
        while done < months {
            let index = start.month0() as i32 + done;
            let me = month_end(start.year() + index.div_euclid(12), index.rem_euclid(12) as u32 + 1);
            if me > through {
                break;
            }
            done += 1;
            let target = if done == months { total } else { round_dp(total * Decimal::from(done) / Decimal::from(months), ctx.base_dp) };
            let amount = target - taken;
            taken = target;
            let desc = d.get::<Option<String>, _>("description").unwrap_or_default();
            let (hold, sign) = if is_ar { (revenue_holding, Decimal::ONE) } else { (prepaid_holding, Decimal::NEGATIVE_ONE) };
            by_month.entry(me).or_default().push((
                d.get("id"),
                amount,
                Line::new(hold, sign * amount).desc(desc.clone()),
                Line::new(d.get("account_id"), -sign * amount).desc(desc).project(d.get("project_id")).branch(d.get("branch_id")),
            ));
        }
    }
    let (mut total, mut months_posted) = (Decimal::ZERO, 0);
    for (me, entries) in by_month {
        let lines: Vec<Line> = entries.iter().flat_map(|(_, _, a, b)| [a.clone(), b.clone()]).collect();
        let j = gl::post(c, ctx, Journal { date: me, description: format!("Deferred amounts for {}", me.format("%b %Y")), source: "deferrals", source_id: None, lines }).await?;
        for (id, amount, _, _) in entries {
            sqlx::query("insert into deferral_entries (deferral_id, period_end, amount, journal_id) values ($1,$2,$3,$4)").bind(id).bind(me).bind(amount).bind(j).execute(&mut *c).await?;
            sqlx::query("update deferrals set recognized = recognized + $2, months_done = months_done + 1, status = case when months_done + 1 >= months then 'complete' else status end, version = version + 1 where id = $1").bind(id).bind(amount).execute(&mut *c).await?;
            total += amount;
        }
        months_posted += 1;
    }
    Ok(format!("Recognised {} over {months_posted} months.", total.normalize()))
}

// ---------- budgets

/// Keeps a budget's twelve months in step with it. Spread evenly, each month is a twelfth of the year's amount, the
/// last month taking the pennies. Entered by month, the year's amount is what the months add up to. The months are
/// always those of the financial year the budget is for, so changing its year, or the company's year start, moves them.
pub async fn recalc_budget(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let b = sqlx::query("select year, amount, spread from budgets where id = $1").bind(id).fetch_one(&mut *c).await?;
    let year: i32 = b.get("year");
    if !(1990..=2200).contains(&year) {
        return rule("Enter a year between 1990 and 2200.");
    }
    let start_month: i32 = sqlx::query_scalar("select year_start_month from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    let start = NaiveDate::from_ymd_opt(year, start_month as u32, 1).expect("a valid month");
    let months: Vec<NaiveDate> = (0..12).map(|i| start.checked_add_months(chrono::Months::new(i)).expect("in range")).collect();
    let have: Vec<(NaiveDate, Decimal)> = sqlx::query_as("select month_start, amount from budget_months where budget_id = $1 order by month_start").bind(id).fetch_all(&mut *c).await?;
    let amounts: Vec<Decimal> = if b.get::<String, _>("spread") == "by_month" && !have.is_empty() {
        if have.iter().all(|(d, _)| months.contains(d)) {
            // Every month stays: one taken off comes back at nothing, so the year is always twelve months.
            for (i, month) in months.iter().enumerate().filter(|(_, m)| !have.iter().any(|(d, _)| d == *m)) {
                sqlx::query("insert into budget_months (budget_id, line_no, month_start, month_label, amount) values ($1,$2,$3,$4,0)")
                    .bind(id)
                    .bind(i as i32 + 1)
                    .bind(month)
                    .bind(month.format("%B %Y").to_string())
                    .execute(&mut *c)
                    .await?;
            }
            sqlx::query("update budget_months m set line_no = n.no from (select id, row_number() over (order by month_start)::int as no from budget_months where budget_id = $1) n where m.id = n.id")
                .bind(id)
                .execute(&mut *c)
                .await?;
            sqlx::query("update budgets set amount = (select coalesce(sum(amount), 0) from budget_months where budget_id = $1) where id = $1").bind(id).execute(&mut *c).await?;
            return Ok(());
        }
        // The year has moved: the amounts keep their order on the new year's months.
        have.iter().map(|(_, a)| *a).collect()
    } else {
        let total: Decimal = b.get("amount");
        let twelfth = round_dp(total / Decimal::from(12), 2);
        (0..12).map(|i| if i == 11 { total - twelfth * Decimal::from(11) } else { twelfth }).collect()
    };
    sqlx::query("delete from budget_months where budget_id = $1").bind(id).execute(&mut *c).await?;
    for (i, (month, amount)) in months.iter().zip(&amounts).enumerate() {
        sqlx::query("insert into budget_months (budget_id, line_no, month_start, month_label, amount) values ($1,$2,$3,$4,$5)")
            .bind(id)
            .bind(i as i32 + 1)
            .bind(month)
            .bind(month.format("%B %Y").to_string())
            .bind(amount)
            .execute(&mut *c)
            .await?;
    }
    let total: Decimal = amounts.iter().sum();
    sqlx::query("update budgets set amount = $2 where id = $1").bind(id).bind(total).execute(&mut *c).await?;
    Ok(())
}

// ---------- expense claims

pub async fn recalc_claim(c: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query("update expense_claim_lines set tax_amount = ks_line_tax(tax_code_id, amount, (select app_base_dp())) where claim_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query(
        "update expense_claims h set subtotal = s.a, tax_total = s.t, total = s.a + s.t
         from (select coalesce(sum(amount),0) a, coalesce(sum(tax_amount),0) t from expense_claim_lines where claim_id = $1) s where h.id = $1",
    )
    .bind(id)
    .execute(&mut *c)
    .await?;
    Ok(())
}

pub async fn release_claim(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select number, status, date, employee_id from expense_claims where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft claim can be released.");
    }
    recalc_claim(c, id).await?;
    let (number, date): (String, NaiveDate) = (h.get("number"), h.get("date"));
    let rows = sqlx::query("select account_id, description, amount, tax_code_id, project_id, cost_code_id from expense_claim_lines where claim_id = $1 order by line_no").bind(id).fetch_all(&mut *c).await?;
    if rows.is_empty() {
        return rule("Add at least one line before releasing.");
    }
    let owed = gl::default_account(c, "employee_expenses").await?;
    let mut lines = vec![];
    let mut total = Decimal::ZERO;
    for l in &rows {
        let amount: Decimal = l.get("amount");
        let code: Option<Uuid> = l.get("tax_code_id");
        let desc = l.get::<Option<String>, _>("description").unwrap_or_else(|| number.clone());
        let project: Option<Uuid> = l.get("project_id");
        gl::refuse_control(c, l.get("account_id")).await?;
        lines.push(Line::new(l.get("account_id"), amount).desc(desc.clone()).project(project).cost_code(l.get("cost_code_id")));
        total += amount;
        let parts = sqlx::query("select part_name, purchase_account, tax, reverse_charge from ks_tax_parts($1, $2, (select app_base_dp()))").bind(code).bind(amount).fetch_all(&mut *c).await?;
        let mut net = amount;
        for p in &parts {
            let tax: Decimal = p.get("tax");
            if !p.get::<bool, _>("reverse_charge") {
                let acct = match p.get::<Option<Uuid>, _>("purchase_account") {
                    Some(a) => a,
                    None => gl::default_account(c, "tax_input").await?,
                };
                lines.push(Line::new(acct, tax).desc(format!("Tax: {desc}")));
                total += tax;
                sqlx::query("insert into invoice_tax_lines (expense_claim_id, side, date, tax_code_id, component, net_base, tax_base) values ($1,'ap',$2,$3,$4,$5,$6)").bind(id).bind(date).bind(code).bind(p.get::<String, _>("part_name")).bind(net).bind(tax).execute(&mut *c).await?;
                net = Decimal::ZERO;
            }
        }
        if net != Decimal::ZERO {
            sqlx::query("insert into invoice_tax_lines (expense_claim_id, side, date, net_base) values ($1,'ap',$2,$3)").bind(id).bind(date).bind(net).execute(&mut *c).await?;
        }
    }
    lines.push(Line::new(owed, -total).desc(number.clone()));
    let j = gl::post(c, ctx, Journal { date, description: format!("Expense claim {number}"), source: "expense_claims", source_id: Some(id), lines }).await?;
    sqlx::query("update expense_claims set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

pub async fn pay_claim(c: &mut PgConnection, ctx: &Ctx, id: Uuid, bank: Uuid, date: NaiveDate) -> Result<()> {
    let h = sqlx::query("select number, status, total from expense_claims where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "released" {
        return rule("Release the claim before paying it.");
    }
    let (acct, currency) = bank_in_base(c, ctx, bank).await?;
    let (number, total): (String, Decimal) = (h.get("number"), h.get("total"));
    let lines = vec![
        Line::new(gl::default_account(c, "employee_expenses").await?, total).desc(number.clone()),
        Line::new(acct, -total).desc(number.clone()).txn(&currency, -total),
    ];
    let j = gl::post(c, ctx, Journal { date, description: format!("Pay expense claim {number}"), source: "expense_claims", source_id: Some(id), lines }).await?;
    sqlx::query("update expense_claims set status = 'paid', payment_journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn bank_in_base(c: &mut PgConnection, ctx: &Ctx, bank: Uuid) -> Result<(Uuid, String)> {
    let b = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let currency: String = b.get("currency");
    if currency != ctx.base_currency {
        return rule("Pay from a bank account in the company's base currency.");
    }
    Ok((b.get("account_id"), currency))
}

// ---------- commissions

/// Books commission when an invoice is released. A credit note takes it back.
pub async fn accrue_commission(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, salesperson: Option<Uuid>, date: NaiveDate, net_base: Decimal, number: &str) -> Result<()> {
    let Some(sp) = salesperson else { return Ok(()) };
    let rate: Decimal = sqlx::query_scalar("select commission_rate from employees where id = $1").bind(sp).fetch_one(&mut *c).await?;
    let amount = round_dp(net_base * rate / Decimal::ONE_HUNDRED, ctx.base_dp);
    if amount.is_zero() {
        return Ok(());
    }
    post_commission(c, ctx, invoice, sp, date, net_base, rate, amount, number).await
}

#[allow(clippy::too_many_arguments)]
async fn post_commission(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, sp: Uuid, date: NaiveDate, net: Decimal, rate: Decimal, amount: Decimal, number: &str) -> Result<()> {
    sqlx::query("insert into commission_entries (invoice_id, employee_id, date, net_base, rate, amount) values ($1,$2,$3,$4,$5,$6)").bind(invoice).bind(sp).bind(date).bind(net).bind(rate).bind(amount).execute(&mut *c).await?;
    let lines = vec![
        Line::new(gl::default_account(c, "commission_expense").await?, amount).desc(format!("Commission on {number}")),
        Line::new(gl::default_account(c, "commission_accrual").await?, -amount).desc(format!("Commission on {number}")),
    ];
    gl::post(c, ctx, Journal { date, description: format!("Commission on {number}"), source: "commission_entries", source_id: Some(invoice), lines }).await?;
    Ok(())
}

/// A voided invoice earns nothing, whether or not that commission has been paid: unpaid is cancelled, paid comes off the next settlement.
pub async fn reverse_commission(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, date: NaiveDate, number: &str) -> Result<()> {
    let rows = sqlx::query("select employee_id, rate, sum(net_base) as net, sum(amount) as amount from commission_entries where invoice_id = $1 group by employee_id, rate having sum(amount) <> 0").bind(invoice).fetch_all(&mut *c).await?;
    for r in &rows {
        post_commission(c, ctx, invoice, r.get("employee_id"), date, -r.get::<Decimal, _>("net"), r.get("rate"), -r.get::<Decimal, _>("amount"), number).await?;
    }
    Ok(())
}

/// Pays what each salesperson has earned up to a date. Anyone whose total is not positive is carried forward.
pub async fn settle_commissions(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate, bank: Uuid, pay_date: NaiveDate) -> Result<String> {
    let (acct, currency) = bank_in_base(c, ctx, bank).await?;
    let rows = sqlx::query("select employee_id, sum(amount) as amount from commission_entries where status = 'accrued' and date <= $1 group by employee_id having sum(amount) > 0").bind(through).fetch_all(&mut *c).await?;
    let accrual = gl::default_account(c, "commission_accrual").await?;
    let mut total = Decimal::ZERO;
    for r in &rows {
        let (emp, amount): (Uuid, Decimal) = (r.get("employee_id"), r.get("amount"));
        let lines = vec![Line::new(accrual, amount).desc("Commission paid"), Line::new(acct, -amount).desc("Commission paid").txn(&currency, -amount)];
        let j = gl::post(c, ctx, Journal { date: pay_date, description: "Commission paid".into(), source: "commission_entries", source_id: Some(emp), lines }).await?;
        sqlx::query("update commission_entries set status = 'paid', payment_journal_id = $3, version = version + 1 where employee_id = $1 and status = 'accrued' and date <= $2").bind(emp).bind(through).bind(j).execute(&mut *c).await?;
        total += amount;
    }
    Ok(format!("Paid {} to {} people.", total.normalize(), rows.len()))
}
