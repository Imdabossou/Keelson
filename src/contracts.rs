//! Service contracts: fixed charges on a schedule, usage on top, renewals, and cancelling part way through.
//! Every charge and credit is an ordinary invoice or credit note, so the ledger only ever hears from the sales ledger.
use crate::calc::{next_occurrence, round_dp};
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use crate::{actions, crud, processes};
use chrono::{Datelike, Duration, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

fn period_end(start: NaiveDate, frequency: &str, anchor: i32) -> NaiveDate {
    next_occurrence(start, frequency, anchor) - Duration::days(1)
}

/// A term has to be whole billing periods, or the last one would have nothing clear to bill.
fn falls_on_period_end(start: NaiveDate, end: NaiveDate, frequency: &str, anchor: i32) -> bool {
    let mut at = start;
    while at <= end {
        let close = period_end(at, frequency, anchor);
        if close == end {
            return true;
        }
        at = close + Duration::days(1);
    }
    false
}

fn first_bill(billed_to: NaiveDate, billing: &str, frequency: &str, anchor: i32) -> NaiveDate {
    if billing == "advance" { billed_to } else { next_occurrence(billed_to, frequency, anchor) }
}

pub async fn activate(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let r = sqlx::query("select status, start_date, end_date, frequency, billing, defer_revenue from contracts where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "draft" {
        return rule("Only a draft contract can start.");
    }
    let lines: i64 = sqlx::query_scalar("select count(*) from contract_lines where contract_id = $1").bind(id).fetch_one(&mut *c).await?;
    if lines == 0 {
        return rule("Add at least one line first.");
    }
    let (start, frequency): (NaiveDate, String) = (r.get("start_date"), r.get("frequency"));
    let anchor = start.day() as i32;
    if let Some(end) = r.get::<Option<NaiveDate>, _>("end_date")
        && !falls_on_period_end(start, end, &frequency, anchor)
    {
        return rule(format!("A term has to be whole billing periods. A period ends on {}.", period_end(start, &frequency, anchor)));
    }
    if r.get::<bool, _>("defer_revenue") && r.get::<String, _>("billing") != "advance" {
        return rule("Only charges billed in advance have anything to spread. Billed in arrears, the service has already been given.");
    }
    sqlx::query("update contracts set status = 'active', billed_to = start_date, next_bill_date = $2, last_error = null, version = version + 1 where id = $1")
        .bind(id)
        .bind(first_bill(start, r.get("billing"), &frequency, anchor))
        .execute(&mut *c)
        .await?;
    Ok(())
}

fn period_months(frequency: &str) -> i32 {
    match frequency {
        "quarterly" => 3,
        "yearly" => 12,
        _ => 1,
    }
}

/// Raises the document, then releases it if the contract says so. A rule requiring approval still applies.
async fn raise(c: &mut PgConnection, ctx: &Ctx, body: Map<String, Value>, release: bool) -> Result<Uuid> {
    let res = crud::res("ar_invoices")?;
    let id = crud::create_record(c, ctx, res, body).await?;
    if release {
        let row = crud::read_row(c, res, id).await?;
        if processes::gate(c, ctx, res, id, "release", &row).await?.is_none() {
            Box::pin(actions::dispatch(c, ctx, res, id, "release", &Value::Null)).await?;
        }
    }
    Ok(id)
}

fn invoice_body(k: &sqlx::postgres::PgRow, date: NaiveDate, doc_type: &str, lines: Vec<Value>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("party_id".into(), json!(k.get::<Uuid, _>("party_id")));
    m.insert("currency".into(), json!(k.get::<String, _>("currency")));
    m.insert("branch_id".into(), json!(k.get::<Option<Uuid>, _>("branch_id")));
    m.insert("date".into(), json!(date));
    m.insert("doc_type".into(), json!(doc_type));
    m.insert("reference".into(), json!(k.get::<String, _>("number")));
    m.insert("lines".into(), Value::Array(lines));
    m
}

const CONTRACT: &str = "select id, number, party_id, currency, branch_id, status, start_date, end_date, frequency, billing, auto_release, defer_revenue, auto_renew, renewal_periods, uplift_percent, notice_days, noticed_end, billed_to, next_bill_date from contracts where id = $1 for update";

/// Unbilled usage up to a date, against what each line includes. The usage is marked either way, so it is never counted twice.
async fn usage_lines(c: &mut PgConnection, contract: Uuid, before: NaiveDate) -> Result<(Vec<Value>, Vec<Uuid>)> {
    let rows = sqlx::query(
        "select l.item_id, l.tax_code_id, l.usage_price, l.included_usage, coalesce(l.description, i.name) as name, sum(u.qty) as used, array_agg(u.id) as ids
         from contract_lines l join items i on i.id = l.item_id
         join contract_usage u on u.contract_id = l.contract_id and u.item_id = l.item_id and u.bill_id is null and u.date < $2
         where l.contract_id = $1 and l.usage_price is not null
         group by l.item_id, l.tax_code_id, l.usage_price, l.included_usage, l.description, i.name, l.line_no order by l.line_no",
    )
    .bind(contract)
    .bind(before)
    .fetch_all(&mut *c)
    .await?;
    let (mut lines, mut ids) = (vec![], vec![]);
    for r in rows {
        ids.extend(r.get::<Vec<Uuid>, _>("ids"));
        let (used, included): (Decimal, Decimal) = (r.get("used"), r.get("included_usage"));
        let over = used - included;
        if over > Decimal::ZERO {
            lines.push(json!({"item_id": r.get::<Uuid, _>("item_id"), "tax_code_id": r.get::<Option<Uuid>, _>("tax_code_id"), "qty": over, "unit_price": r.get::<Decimal, _>("usage_price"),
                "description": format!("Usage: {}, {} used, {} included", r.get::<String, _>("name"), used.normalize(), included.normalize())}));
        }
    }
    Ok((lines, ids))
}

/// Bills one period. Its charges stop at the fraction given, for a period cut short.
async fn bill_period(c: &mut PgConnection, ctx: &Ctx, k: &sqlx::postgres::PgRow, on: NaiveDate, start: NaiveDate, end: NaiveDate, part: Option<Decimal>) -> Result<()> {
    let id: Uuid = k.get("id");
    let frequency: String = k.get("frequency");
    let defer = k.get::<bool, _>("defer_revenue");
    let label = format!("{} to {}", start.format("%-d %b %Y"), end.format("%-d %b %Y"));
    let fixed = sqlx::query("select l.item_id, l.tax_code_id, l.qty, l.unit_price, coalesce(l.description, i.name) as name from contract_lines l join items i on i.id = l.item_id where l.contract_id = $1 and l.qty > 0 and l.unit_price > 0 order by l.line_no")
        .bind(id)
        .fetch_all(&mut *c)
        .await?;
    let bill: Uuid = sqlx::query_scalar("insert into contract_bills (contract_id, period_start, period_end) values ($1,$2,$3) returning id").bind(id).bind(start).bind(end).fetch_one(&mut *c).await?;
    let (mut lines, mut kept) = (vec![], vec![]);
    for l in &fixed {
        let (qty, price): (Decimal, Decimal) = (l.get("qty"), l.get("unit_price"));
        let description = format!("{}, {label}", l.get::<String, _>("name"));
        let unit = match part {
            Some(share) => (price * share).round_dp(4),
            None => price,
        };
        let mut line = json!({"item_id": l.get::<Uuid, _>("item_id"), "tax_code_id": l.get::<Option<Uuid>, _>("tax_code_id"), "qty": qty, "unit_price": unit, "description": description});
        if defer {
            line["defer_months"] = json!(period_months(&frequency));
            line["defer_start"] = json!(start);
        }
        let charge: Uuid = sqlx::query_scalar("insert into contract_bill_lines (bill_id, description, item_id, tax_code_id, net) values ($1,$2,$3,$4,$5) returning id")
            .bind(bill)
            .bind(&description)
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Option<Uuid>, _>("tax_code_id"))
            .bind(qty * unit)
            .fetch_one(&mut *c)
            .await?;
        kept.push(charge);
        lines.push(line);
    }
    let (usage, ids) = usage_lines(c, id, on).await?;
    lines.extend(usage);
    let invoice = if lines.is_empty() { None } else { Some(raise(c, ctx, invoice_body(k, on, "invoice", lines), k.get("auto_release")).await?) };
    sqlx::query("update contract_bills set invoice_id = $2 where id = $1").bind(bill).bind(invoice).execute(&mut *c).await?;
    // What a cancellation credits is what was charged, after any discount the customer has. These lines came first.
    for (i, charge) in kept.iter().enumerate() {
        sqlx::query("update contract_bill_lines b set net = l.amount from invoice_lines l where b.id = $1 and l.invoice_id = $2 and l.line_no = $3").bind(charge).bind(invoice).bind(i as i32 + 1).execute(&mut *c).await?;
    }
    mark_usage(c, &ids, bill).await
}

async fn mark_usage(c: &mut PgConnection, ids: &[Uuid], bill: Uuid) -> Result<()> {
    sqlx::query("update contract_usage set bill_id = $2 where id = any($1)").bind(ids).bind(bill).execute(&mut *c).await?;
    Ok(())
}

/// Bills what is left of the usage when a contract stops, on a bill of its own. Returns how many bills it raised.
async fn last_usage(c: &mut PgConnection, ctx: &Ctx, k: &sqlx::postgres::PgRow, on: NaiveDate) -> Result<i32> {
    let id: Uuid = k.get("id");
    let (usage, ids) = usage_lines(c, id, on + Duration::days(1)).await?;
    if ids.is_empty() {
        return Ok(0);
    }
    let raised = !usage.is_empty();
    let invoice = if raised { Some(raise(c, ctx, invoice_body(k, on, "invoice", usage), k.get("auto_release")).await?) } else { None };
    let bill: Uuid = sqlx::query_scalar(
        "insert into contract_bills (contract_id, period_start, period_end, invoice_id) values ($1,$2,$2,$3)
         on conflict (tenant_id, contract_id, period_start) do update set period_end = contract_bills.period_end returning id",
    )
    .bind(id)
    .bind(on)
    .bind(invoice)
    .fetch_one(&mut *c)
    .await?;
    mark_usage(c, &ids, bill).await?;
    Ok(raised as i32)
}

/// Moves the end date on by the agreed number of periods, with the agreed rise in price.
pub async fn renew(c: &mut PgConnection, id: Uuid) -> Result<NaiveDate> {
    let k = sqlx::query(CONTRACT).bind(id).fetch_one(&mut *c).await?;
    if k.get::<String, _>("status") != "active" {
        return rule("Only a running contract can renew.");
    }
    let Some(end) = k.get::<Option<NaiveDate>, _>("end_date") else {
        return rule("This contract has no end date, so it has nothing to renew.");
    };
    let start: NaiveDate = k.get("start_date");
    let frequency: String = k.get("frequency");
    let mut at = end + Duration::days(1);
    let mut new_end = end;
    for _ in 0..k.get::<i32, _>("renewal_periods") {
        new_end = period_end(at, &frequency, start.day() as i32);
        at = new_end + Duration::days(1);
    }
    let factor = Decimal::ONE + k.get::<Decimal, _>("uplift_percent") / Decimal::ONE_HUNDRED;
    sqlx::query("update contract_lines set unit_price = round(unit_price * $2, 4), usage_price = round(usage_price * $2, 4) where contract_id = $1").bind(id).bind(factor).execute(&mut *c).await?;
    sqlx::query("update contracts set end_date = $2, version = version + 1 where id = $1").bind(id).bind(new_end).execute(&mut *c).await?;
    Ok(new_end)
}

/// One contract's work due by a date: notice of its end, its bills, then renewing or ending it.
async fn run_one(c: &mut PgConnection, ctx: &Ctx, id: Uuid, through: NaiveDate) -> Result<i32> {
    let mut made = 0;
    loop {
        let k = sqlx::query(CONTRACT).bind(id).fetch_one(&mut *c).await?;
        if k.get::<String, _>("status") != "active" {
            return Ok(made);
        }
        let (start, frequency, billing): (NaiveDate, String, String) = (k.get("start_date"), k.get("frequency"), k.get("billing"));
        let anchor = start.day() as i32;
        let end: Option<NaiveDate> = k.get("end_date");
        if let Some(e) = end
            && k.get::<Option<NaiveDate>, _>("noticed_end") != Some(e)
            && e - Duration::days(k.get::<i32, _>("notice_days") as i64) <= through
        {
            sqlx::query("insert into activities (type, subject, due_date) values ('task', $1, $2)")
                .bind(format!("Contract {} {} on {e}", k.get::<String, _>("number"), if k.get::<bool, _>("auto_renew") { "renews" } else { "ends" }))
                .bind(e)
                .execute(&mut *c)
                .await?;
            sqlx::query("update contracts set noticed_end = $2 where id = $1").bind(id).bind(e).execute(&mut *c).await?;
        }
        let billed_to: NaiveDate = k.get("billed_to");
        if let Some(e) = end
            && billed_to > e
        {
            if through <= e {
                return Ok(made);
            }
            if k.get::<bool, _>("auto_renew") {
                renew(c, id).await?;
                continue;
            }
            // Anything used in the last days of the term still gets billed.
            made += last_usage(c, ctx, &k, through).await?;
            sqlx::query("update contracts set status = 'ended', next_bill_date = null, version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
            return Ok(made);
        }
        let on: NaiveDate = k.get("next_bill_date");
        if on > through {
            return Ok(made);
        }
        let close = period_end(billed_to, &frequency, anchor);
        bill_period(c, ctx, &k, on, billed_to, close, None).await?;
        let next_start = close + Duration::days(1);
        sqlx::query("update contracts set billed_to = $2, next_bill_date = $3, last_error = null, version = version + 1 where id = $1")
            .bind(id)
            .bind(next_start)
            .bind(first_bill(next_start, &billing, &frequency, anchor))
            .execute(&mut *c)
            .await?;
        made += 1;
    }
}

/// Each contract stands alone: one that fails is recorded and the rest carry on.
pub async fn run_due(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate, only: Option<Uuid>) -> Result<String> {
    let ids: Vec<Uuid> = sqlx::query_scalar("select id from contracts where status = 'active' and ($1::uuid is null or id = $1) order by number").bind(only).fetch_all(&mut *c).await?;
    let (mut made, mut failed) = (0, 0);
    for id in ids {
        let mut sp = Connection::begin(&mut *c).await?;
        match run_one(&mut sp, ctx, id, through).await {
            Ok(n) => {
                sp.commit().await?;
                made += n;
            }
            Err(e) => {
                sp.rollback().await?;
                failed += 1;
                sqlx::query("update contracts set last_error = $2 where id = $1").bind(id).bind(e.to_string()).execute(&mut *c).await?;
            }
        }
    }
    Ok(if failed > 0 { format!("Raised {made} bills. {failed} contracts stopped on a problem: see their last problem.") } else { format!("Raised {made} bills.") })
}

fn days_between(a: NaiveDate, b: NaiveDate) -> Decimal {
    Decimal::from((b - a).num_days() + 1)
}

/// The share of a period after the last day of service, taken from the bill it was charged on.
fn unused_share(start: NaiveDate, end: NaiveDate, last_day: NaiveDate) -> Decimal {
    if last_day >= end {
        Decimal::ZERO
    } else if last_day < start {
        Decimal::ONE
    } else {
        days_between(last_day + Duration::days(1), end) / days_between(start, end)
    }
}

/// How much of a spread amount belongs to the months up to the last day of service, month by month as recognition does it.
fn months_earned(start: NaiveDate, last_day: NaiveDate) -> i32 {
    if last_day < start {
        return 0;
    }
    let spanned = (last_day.year() - start.year()) * 12 + last_day.month0() as i32 - start.month0() as i32;
    let next = last_day + Duration::days(1);
    spanned + if next.month() != last_day.month() { 1 } else { 0 }
}

/// Stops a contract after a last day of service. Advance charges for the rest come back as a credit note if asked;
/// a period billed in arrears is billed up to that day.
pub async fn cancel(c: &mut PgConnection, ctx: &Ctx, id: Uuid, last_day: NaiveDate, credit: bool) -> Result<()> {
    let k = sqlx::query(CONTRACT).bind(id).fetch_one(&mut *c).await?;
    if k.get::<String, _>("status") != "active" {
        return rule("Only a running contract can be cancelled.");
    }
    let start: NaiveDate = k.get("start_date");
    if last_day < start {
        return rule("The last day cannot be before the contract started.");
    }
    let (billed_to, frequency, billing): (NaiveDate, String, String) = (k.get("billed_to"), k.get("frequency"), k.get("billing"));
    if billing == "arrears" {
        // Whole periods not yet billed go first, then the part of the last one.
        let mut from = billed_to;
        while from <= last_day {
            let close = period_end(from, &frequency, start.day() as i32);
            let part = if close <= last_day { None } else { Some(Decimal::ONE - unused_share(from, close, last_day)) };
            bill_period(c, ctx, &k, last_day, from, close.min(last_day), part).await?;
            from = close + Duration::days(1);
        }
    } else if credit {
        credit_unused(c, ctx, &k, last_day).await?;
    }
    last_usage(c, ctx, &k, last_day).await?;
    sqlx::query("update contracts set status = 'cancelled', cancelled_on = $2, next_bill_date = null, version = version + 1 where id = $1").bind(id).bind(last_day).execute(&mut *c).await?;
    Ok(())
}

async fn credit_unused(c: &mut PgConnection, ctx: &Ctx, k: &sqlx::postgres::PgRow, last_day: NaiveDate) -> Result<()> {
    let id: Uuid = k.get("id");
    let bills = sqlx::query("select b.id, b.period_start, b.period_end, b.invoice_id, i.status as invoice_status from contract_bills b left join invoices i on i.id = b.invoice_id where b.contract_id = $1 and b.period_end > $2 order by b.period_start")
        .bind(id)
        .bind(last_day)
        .fetch_all(&mut *c)
        .await?;
    let defer = k.get::<bool, _>("defer_revenue");
    if defer && k.get::<String, _>("currency") != ctx.base_currency {
        return rule("A spread charge in another currency cannot be credited here, as the rate has moved. Cancel without a credit and credit it by hand.");
    }
    let holding = if defer { Some(crate::gl::default_account(c, "deferred_revenue").await?) } else { None };
    let mut lines = vec![];
    for b in &bills {
        let Some(invoice) = b.get::<Option<Uuid>, _>("invoice_id") else { continue };
        match b.get::<Option<String>, _>("invoice_status").as_deref() {
            Some("draft") => return rule("A bill for that period is still a draft. Release it or delete it first."),
            // Taken back already, so there is nothing left to credit.
            Some("void") => continue,
            _ => {}
        }
        let (from, to): (NaiveDate, NaiveDate) = (b.get("period_start"), b.get("period_end"));
        let share = unused_share(from, to, last_day);
        let charges = sqlx::query("select description, item_id, tax_code_id, net from contract_bill_lines where bill_id = $1").bind(b.get::<Uuid, _>("id")).fetch_all(&mut *c).await?;
        for l in charges {
            let description: String = l.get("description");
            let net: Decimal = l.get("net");
            let mut line = json!({"item_id": l.get::<Uuid, _>("item_id"), "tax_code_id": l.get::<Option<Uuid>, _>("tax_code_id"), "qty": 1, "discount_percent": 0, "description": format!("Credit for unused service: {description}")});
            if let Some(hold) = holding {
                // Earned months stay; what is left of the spread goes back to the customer, not to revenue.
                let d = sqlx::query("select id, total_base, months, months_done, recognized from deferrals where invoice_id = $1 and description = $2 and status <> 'cancelled' for update")
                    .bind(invoice)
                    .bind(&description)
                    .fetch_one(&mut *c)
                    .await?;
                let (total, months): (Decimal, i32) = (d.get("total_base"), d.get("months"));
                let earned = months_earned(from, last_day).min(months);
                if d.get::<i32, _>("months_done") > earned {
                    return rule("Revenue has already been recognised past that date, so it would have to be reversed by hand. Choose a later last day.");
                }
                let kept = round_dp(total * Decimal::from(earned) / Decimal::from(months), ctx.base_dp);
                let back = total - kept;
                if back <= Decimal::ZERO {
                    continue;
                }
                sqlx::query("update deferrals set total_base = $2, months = greatest($3, 1), status = case when $3 = 0 then 'cancelled' when months_done >= $3 then 'complete' else status end where id = $1")
                    .bind(d.get::<Uuid, _>("id"))
                    .bind(kept)
                    .bind(earned)
                    .execute(&mut *c)
                    .await?;
                line["unit_price"] = json!(back);
                line["account_id"] = json!(hold);
            } else {
                let back = round_dp(net * share, ctx.base_dp);
                if back <= Decimal::ZERO {
                    continue;
                }
                line["unit_price"] = json!(back);
            }
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return Ok(());
    }
    raise(c, ctx, invoice_body(k, last_day, "credit", lines), k.get("auto_release")).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dt(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn terms_and_shares() {
        assert!(falls_on_period_end(dt(2027, 1, 15), dt(2028, 1, 14), "monthly", 15));
        assert!(!falls_on_period_end(dt(2027, 1, 15), dt(2028, 1, 15), "monthly", 15));
        assert!(falls_on_period_end(dt(2027, 1, 1), dt(2027, 3, 31), "quarterly", 1));
        assert!(!falls_on_period_end(dt(2027, 1, 1), dt(2027, 2, 28), "quarterly", 1));
        // 31 days in January, last day the 10th, so 21 of 31 are unused.
        assert_eq!(unused_share(dt(2027, 1, 1), dt(2027, 1, 31), dt(2027, 1, 10)), Decimal::from(21) / Decimal::from(31));
        assert_eq!(unused_share(dt(2027, 1, 1), dt(2027, 1, 31), dt(2027, 1, 31)), Decimal::ZERO);
        assert_eq!(unused_share(dt(2027, 2, 1), dt(2027, 2, 28), dt(2027, 1, 31)), Decimal::ONE);
        // A month counts as earned only once it is over, as recognition takes it at month end.
        assert_eq!(months_earned(dt(2027, 1, 1), dt(2027, 3, 31)), 3);
        assert_eq!(months_earned(dt(2027, 1, 1), dt(2027, 3, 15)), 2);
        assert_eq!(months_earned(dt(2027, 1, 1), dt(2027, 1, 15)), 0);
        assert_eq!(months_earned(dt(2027, 11, 1), dt(2028, 1, 31)), 3);
    }
}
