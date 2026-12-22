//! Financial and operational reports. Each returns columns and rows, so the UI and CSV export are generic.
use crate::AppState;
use sqlx::AssertSqlSafe;
use crate::crud::{csv_response, csv_safe};
use crate::ctx::Ctx;
use crate::error::{AppError, Result};
use crate::meta;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

type Q = HashMap<String, String>;

fn col(key: &str, label: &str, kind: &str) -> Value {
    json!({"key": key, "label": label, "kind": kind})
}

fn p_date(q: &Q, k: &str, default: NaiveDate) -> Result<NaiveDate> {
    match q.get(k).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| AppError::BadRequest(format!("{k} must be a date, YYYY-MM-DD."))),
        None => Ok(default),
    }
}

fn p_uuid(q: &Q, k: &str) -> Result<Uuid> {
    q.get(k).and_then(|s| Uuid::parse_str(s).ok()).ok_or_else(|| AppError::Rule("Choose a value to run this report.".into()))
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

fn year_start() -> NaiveDate {
    NaiveDate::from_ymd_opt(today().year(), 1, 1).expect("valid")
}

/// The first day of the financial year a date falls in.
pub async fn financial_year_start(c: &mut PgConnection, on: NaiveDate) -> Result<NaiveDate> {
    let month: i32 = sqlx::query_scalar("select year_start_month from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    let year = if on.month() as i32 >= month { on.year() } else { on.year() - 1 };
    Ok(NaiveDate::from_ymd_opt(year, month as u32, 1).expect("a valid month"))
}

fn n(v: Decimal) -> Value {
    Value::Number(serde_json::Number::from_str(&v.to_string()).unwrap_or_else(|_| 0.into()))
}

async fn rows(c: &mut PgConnection, sql: &str) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(AssertSqlSafe(format!("select to_jsonb(x) from ({sql}) x"))).fetch_all(&mut *c).await?)
}

/// Reads a figure back out of a report row.
pub fn decimal(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(x) => Decimal::from_str(&x.to_string()).ok(),
        _ => None,
    }
}

const NOT_DRAFT: &str = "j.status <> 'draft'";

/// Code, name, type, report section and balance of an account.
type Balance = (String, String, String, String, Decimal);

async fn balances(c: &mut PgConnection, from: Option<NaiveDate>, to: NaiveDate) -> Result<Vec<Balance>> {
    balances_for(c, from, to, None, None, None).await
}

/// Balances by account. With a ledger, its posted adjustments are added to the company's own figures; they carry no
/// branch or cost centre, so they are left out when either is asked for.
async fn balances_for(c: &mut PgConnection, from: Option<NaiveDate>, to: NaiveDate, branch: Option<Uuid>, cost_center: Option<Uuid>, ledger: Option<Uuid>) -> Result<Vec<Balance>> {
    let r = sqlx::query(AssertSqlSafe(format!(
        "select a.code, a.name, a.type, coalesce(a.section, 'Other') as section, coalesce(sum(x.v), 0) as bal
         from accounts a join (
           select l.account_id, l.debit - l.credit as v from journal_lines l join journals j on j.id = l.journal_id
           where {NOT_DRAFT} and j.date <= $1 and ($2::date is null or j.date >= $2) and ($3::uuid is null or l.branch_id = $3) and ($4::uuid is null or l.cost_center_id = $4)
           union all
           select l.account_id, l.debit - l.credit from ledger_adjustment_lines l join ledger_adjustments d on d.id = l.adjustment_id
           where d.ledger_id = $5 and d.status <> 'draft' and d.date <= $1 and ($2::date is null or d.date >= $2) and $3::uuid is null and $4::uuid is null
         ) x on x.account_id = a.id
         group by a.code, a.name, a.type, a.section having sum(x.v) <> 0 order by a.code"
    )))
    .bind(to)
    .bind(from)
    .bind(branch)
    .bind(cost_center)
    .bind(ledger)
    .fetch_all(&mut *c)
    .await?;
    Ok(r.iter().map(|x| (x.get("code"), x.get("name"), x.get("type"), x.get("section"), x.get("bal"))).collect())
}

fn heading(t: &str) -> Value {
    json!({"name": t, "_style": "heading"})
}
fn total(t: &str, v: Decimal) -> Value {
    json!({"name": t, "amount": n(v), "_style": "total"})
}

async fn trial_balance(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let d = p_date(q, "as_of", today())?;
    let mut out = vec![];
    let (mut td, mut tc) = (Decimal::ZERO, Decimal::ZERO);
    for (code, name, ty, _, bal) in balances(c, None, d).await? {
        let (dr, cr) = if bal > Decimal::ZERO { (bal, Decimal::ZERO) } else { (Decimal::ZERO, -bal) };
        td += dr;
        tc += cr;
        out.push(json!({"code": code, "name": name, "type": ty, "debit": n(dr), "credit": n(cr)}));
    }
    out.push(json!({"name": "Total", "debit": n(td), "credit": n(tc), "_style": "total"}));
    Ok(json!({
        "columns": [col("code","Code","text"), col("name","Account","text"), col("type","Type","text"), col("debit","Debit","money"), col("credit","Credit","money")],
        "rows": out
    }))
}

/// Income statement rows in reading order, with income and expenses both shown as positive numbers.
fn pnl_rows(bal: &[Balance]) -> (Vec<Value>, Decimal) {
    let (rows, net) = pnl_table(&merge_balances(&[bal]), &["amount"]);
    (rows, net[0])
}

/// One account across several periods.
type Across = (String, String, String, String, Vec<Decimal>);

/// Lines up accounts from several periods. Each set is already in the database's order, so an account found only in
/// a later set goes in after the account it followed there, and the first period's order stands as it is.
fn merge_balances(sets: &[&[Balance]]) -> Vec<Across> {
    let mut out: Vec<Across> = vec![];
    for (i, set) in sets.iter().enumerate() {
        let mut at = 0;
        for (code, name, ty, section, b) in set.iter() {
            match out.iter().position(|x| &x.0 == code) {
                Some(p) => {
                    out[p].4[i] = *b;
                    at = p + 1;
                }
                None => {
                    let mut v = vec![Decimal::ZERO; sets.len()];
                    v[i] = *b;
                    out.insert(at, (code.clone(), name.clone(), ty.clone(), section.clone(), v));
                    at += 1;
                }
            }
        }
    }
    out
}

/// The income statement's rows, one money column per period under the given keys. With two, a third column shows
/// the change from the second to the first.
fn pnl_table(bal: &[Across], keys: &[&str]) -> (Vec<Value>, Vec<Decimal>) {
    let width = keys.len();
    let row = |name: &str, code: Option<&str>, v: &[Decimal], style: Option<&str>| -> Value {
        let mut o = serde_json::Map::new();
        if let Some(c) = code {
            o.insert("code".into(), json!(c));
        }
        o.insert("name".into(), json!(name));
        for (k, x) in keys.iter().zip(v) {
            o.insert((*k).into(), n(*x));
        }
        if width == 2 {
            o.insert("change".into(), n(v[0] - v[1]));
        }
        if let Some(st) = style {
            o.insert("_style".into(), json!(st));
        }
        Value::Object(o)
    };
    let group = |out: &mut Vec<Value>, title: &str, f: &dyn Fn(&str, &str) -> bool, sign: Decimal| -> Vec<Decimal> {
        let matching: Vec<_> = bal.iter().filter(|x| f(&x.2, &x.3)).collect();
        let mut t = vec![Decimal::ZERO; width];
        if matching.is_empty() {
            return t;
        }
        out.push(heading(title));
        for (code, name, _, _, b) in matching {
            let v: Vec<Decimal> = b.iter().map(|x| *x * sign).collect();
            for (a, x) in t.iter_mut().zip(&v) {
                *a += *x;
            }
            out.push(row(name, Some(code), &v, None));
        }
        out.push(row(&format!("Total {}", title.to_lowercase()), None, &t, Some("total")));
        t
    };
    let mut out = vec![];
    let income = group(&mut out, "Revenue", &|t, s| t == "income" && s == "Revenue", Decimal::NEGATIVE_ONE);
    let cos = group(&mut out, "Cost of sales", &|t, s| t == "expense" && s == "Cost of sales", Decimal::ONE);
    let gross: Vec<Decimal> = income.iter().zip(&cos).map(|(a, b)| a - b).collect();
    out.push(row("Gross profit", None, &gross, Some("total")));
    let over = group(&mut out, "Overheads", &|t, s| t == "expense" && s != "Cost of sales", Decimal::ONE);
    let other = group(&mut out, "Other income", &|t, s| t == "income" && s != "Revenue", Decimal::NEGATIVE_ONE);
    let net: Vec<Decimal> = (0..width).map(|i| gross[i] - over[i] + other[i]).collect();
    out.push(row("Net profit", None, &net, Some("total")));
    (out, net)
}

fn month_end(d: NaiveDate) -> bool {
    d.succ_opt().is_some_and(|x| x.day() == 1)
}

/// Moves a date back whole months. A month's last day stays the last day, so the end of February matches the end
/// of February, leap year or not.
fn months_back(d: NaiveDate, m: u32) -> NaiveDate {
    if month_end(d) {
        let first = NaiveDate::from_ymd_opt(d.year(), d.month(), 1).expect("valid");
        let start = first.checked_sub_months(chrono::Months::new(m)).expect("in range");
        start.checked_add_months(chrono::Months::new(1)).and_then(|x| x.pred_opt()).expect("in range")
    } else {
        d.checked_sub_months(chrono::Months::new(m)).expect("in range")
    }
}

/// The period to compare with. Last year is each date a year back. The previous period is as many whole months
/// just before, when the period is whole months, and otherwise as many days just before.
pub fn compare_period(kind: &str, from: NaiveDate, to: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    match kind {
        "same_period_last_year" => Some((months_back(from, 12), months_back(to, 12))),
        "previous_period" => {
            let before = from.pred_opt()?;
            if from.day() == 1 && month_end(to) {
                let months = (to.year() * 12 + to.month() as i32) - (from.year() * 12 + from.month() as i32) + 1;
                Some((months_back(from, months as u32), before))
            } else {
                let days = (to - from).num_days() + 1;
                Some((from - chrono::Duration::days(days), before))
            }
        }
        _ => None,
    }
}

fn span_label(from: NaiveDate, to: NaiveDate) -> String {
    format!("{} to {}", from.format("%-d %b %Y"), to.format("%-d %b %Y"))
}

/// Hours in each state between two dates. A state lasts until the next one, so a machine that went quiet before the
/// period started is counted from the start. Available time is running and at fault; idle means nobody wanted it.
async fn machine_utilisation(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "with bounds as (select ($1::date)::timestamp at time zone 'UTC' as a, ($2::date + 1)::timestamp at time zone 'UTC' as b),
              spans as (
                select e.machine_id, e.state, greatest(e.at, (select a from bounds)) as a,
                       least(coalesce(lead(e.at) over (partition by e.machine_id order by e.at, e.id), now()), (select b from bounds)) as b
                from machine_events e where e.state is not null and e.at < (select b from bounds)),
              hours as (
                select machine_id,
                  coalesce(sum(extract(epoch from b - a) / 3600) filter (where state = 'running'), 0)::numeric as running,
                  coalesce(sum(extract(epoch from b - a) / 3600) filter (where state = 'fault'), 0)::numeric as fault,
                  coalesce(sum(extract(epoch from b - a) / 3600) filter (where state = 'idle'), 0)::numeric as idle
                from spans where b > a group by machine_id),
              counts as (
                select machine_id, sum(good_qty) as good, sum(scrap_qty) as scrap from machine_events
                where at >= (select a from bounds) and at < (select b from bounds) group by machine_id)
         select to_jsonb(x) from (
           select m.code, m.name, round(coalesce(h.running, 0), 2) as running, round(coalesce(h.fault, 0), 2) as fault, round(coalesce(h.idle, 0), 2) as idle,
                  case when coalesce(h.running, 0) + coalesce(h.fault, 0) > 0 then round(100 * h.running / (h.running + h.fault), 2) end as availability,
                  coalesce(k.good, 0) as good, coalesce(k.scrap, 0) as scrap,
                  case when coalesce(k.good, 0) + coalesce(k.scrap, 0) > 0 then round(100 * k.good / (k.good + k.scrap), 2) end as yield
           from machines m left join hours h on h.machine_id = m.id left join counts k on k.machine_id = m.id
           order by m.code) x",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("code","Machine","text"), col("name","Name","text"), col("running","Running, hours","qty"), col("fault","At fault, hours","qty"), col("idle","Idle, hours","qty"), col("availability","Available, %","qty"), col("good","Good","qty"), col("scrap","Scrap","qty"), col("yield","Yield, %","qty")], "rows": rows}))
}

/// What HMRC's monthly return asks about each subcontractor, by the dates money moved: gross paid without VAT, the
/// materials in it, and what was held back. Everyone paid is listed, including those paid gross. Filing it is by hand.
pub async fn cis_rows(c: &mut PgConnection, from: NaiveDate, to: NaiveDate, only: Option<Uuid>) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "with moved as (
           select a.invoice_id, a.amount from applications a where a.side = 'ap' and a.payment_id is not null and a.date between $1 and $2
           union all select x.invoice_id, x.amount from invoice_adjustments x where x.kind = 'cis' and x.date between $1 and $2
         ), by_bill as (
           select m.invoice_id, sum(m.amount) as settled from moved m group by m.invoice_id
         )
         select to_jsonb(y) from (
           select b.code, b.name, b.cis_utr, b.cis_verification, b.cis_status,
                  round(sum(s.settled * i.subtotal / nullif(i.total, 0)), 2) as gross,
                  round(sum(s.settled * coalesce((select sum(l.amount) from invoice_lines l where l.invoice_id = i.id and l.is_materials), 0) / nullif(i.total, 0)), 2) as materials,
                  coalesce((select sum(x.amount) from invoice_adjustments x join invoices z on z.id = x.invoice_id where z.party_id = b.id and x.kind = 'cis' and x.date between $1 and $2), 0) as deducted
           from by_bill s join invoices i on i.id = s.invoice_id join business_accounts b on b.id = i.party_id
           where b.cis_status is not null and ($3::uuid is null or b.id = $3)
           group by b.id, b.code, b.name, b.cis_utr, b.cis_verification, b.cis_status order by b.code) y",
    )
    .bind(from)
    .bind(to)
    .bind(only)
    .fetch_all(&mut *c)
    .await?)
}

async fn cis_return(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let rows = cis_rows(c, p_date(q, "from", year_start())?, p_date(q, "to", today())?, None).await?;
    Ok(json!({"columns": [col("code","Code","text"), col("name","Subcontractor","text"), col("cis_utr","Tax reference","text"), col("cis_verification","Verification number","text"), col("cis_status","Status","text"), col("gross","Paid, without VAT","money"), col("materials","Materials","money"), col("deducted","Deducted","money")], "rows": rows}))
}

/// Lowest price is only marked among quotes in the same currency: comparing across them would need a rate nobody chose.
async fn rfq_comparison(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let rfq = p_uuid(q, "rfq_id")?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (select i.sku, coalesce(l.description, i.name) as item, l.qty, b.name as vendor, v.currency, l.unit_price, round(l.qty * l.unit_price, 2) as line_total, l.lead_days,
                case when l.unit_price = min(l.unit_price) over (partition by l.item_id, v.currency) then 'Lowest' else '' end as note
         from vendor_quote_lines l join vendor_quotes v on v.id = l.quote_id join items i on i.id = l.item_id join business_accounts b on b.id = v.party_id
         where v.rfq_id = $1 and v.status in ('received','accepted') order by i.sku, l.unit_price) x",
    )
    .bind(rfq)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("sku","SKU","text"), col("item","Item","text"), col("qty","Quantity","qty"), col("vendor","Vendor","text"), col("currency","Currency","text"), col("unit_price","Unit price","money"), col("line_total","Line total","money"), col("lead_days","Lead days","qty"), col("note","","text")], "rows": rows}))
}

async fn income_statement(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let this_year = financial_year_start(c, today()).await?;
    let from = p_date(q, "from", this_year)?;
    let to = p_date(q, "to", today())?;
    let branch = q.get("branch_id").and_then(|s| Uuid::parse_str(s).ok());
    let cost_center = q.get("cost_center_id").and_then(|s| Uuid::parse_str(s).ok());
    let ledger = q.get("ledger_id").and_then(|s| Uuid::parse_str(s).ok());
    if ledger.is_some() && (branch.is_some() || cost_center.is_some()) {
        return crate::error::rule("A ledger's adjustments have no branch or cost centre. Choose the ledger or the branch, not both.");
    }
    if to < from {
        return crate::error::rule("The end date is before the start date.");
    }
    let bal = balances_for(c, Some(from), to, branch, cost_center, ledger).await?;
    let compare = q.get("compare").map(String::as_str).unwrap_or("");
    let Some((then_from, then_to)) = compare_period(compare, from, to) else {
        if !compare.is_empty() {
            return crate::error::rule("Compare with the same period last year or the previous period.");
        }
        let (rows, _) = pnl_rows(&bal);
        return Ok(json!({"columns": [col("code","Code","text"), col("name","Account","text"), col("amount","Amount","money")], "rows": rows}));
    };
    // The same branch, cost centre and ledger, over the other period.
    let then = balances_for(c, Some(then_from), then_to, branch, cost_center, ledger).await?;
    let (rows, _) = pnl_table(&merge_balances(&[&bal, &then]), &["amount", "compare"]);
    Ok(json!({"columns": [col("code","Code","text"), col("name","Account","text"), col("amount",&span_label(from, to),"money"), col("compare",&span_label(then_from, then_to),"money"), col("change","Change","money")], "rows": rows}))
}

async fn balance_sheet(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let d = p_date(q, "as_of", today())?;
    let ledger = q.get("ledger_id").and_then(|s| Uuid::parse_str(s).ok());
    let bal = balances_for(c, None, d, None, None, ledger).await?;
    let began = financial_year_start(c, d).await?;
    let this_year: Decimal = balances_for(c, Some(began), d, None, None, ledger).await?.iter().filter(|x| x.2 == "income" || x.2 == "expense").map(|x| -x.4).sum();
    let mut out = vec![];
    let mut section = |title: &str, ty: &str, sign: Decimal| -> Decimal {
        let mut t = Decimal::ZERO;
        let m: Vec<_> = bal.iter().filter(|x| x.2 == ty).collect();
        out.push(heading(title));
        for (code, name, _, _, b) in m {
            t += *b * sign;
            out.push(json!({"code": code, "name": name, "amount": n(*b * sign)}));
        }
        t
    };
    let assets = section("Assets", "asset", Decimal::ONE);
    out.push(total("Total assets", assets));
    let mut section2 = |title: &str, ty: &str| -> Decimal {
        let mut t = Decimal::ZERO;
        out.push(heading(title));
        for (code, name, _, _, b) in bal.iter().filter(|x| x.2 == ty) {
            t -= *b;
            out.push(json!({"code": code, "name": name, "amount": n(-*b)}));
        }
        t
    };
    let liab = section2("Liabilities", "liability");
    let eq = section2("Equity", "equity");
    // Income and expense accounts are not closed out. What they have added up to is split at the start of the year.
    let earnings: Decimal = bal.iter().filter(|x| x.2 == "income" || x.2 == "expense").map(|x| -x.4).sum();
    out.push(json!({"name": "Profit from earlier years", "amount": n(earnings - this_year)}));
    out.push(json!({"name": "Profit this year", "amount": n(this_year)}));
    out.push(total("Total liabilities and equity", liab + eq + earnings));
    Ok(json!({"columns": [col("code","Code","text"), col("name","Account","text"), col("amount","Amount","money")], "rows": out}))
}

async fn cash_flow(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let open: Decimal = sqlx::query_scalar(AssertSqlSafe(format!(
        "select coalesce(sum(l.debit - l.credit),0) from journal_lines l join journals j on j.id = l.journal_id
         where {NOT_DRAFT} and j.date < $1 and l.account_id in (select account_id from bank_accounts)"
    )))
    .bind(from)
    .fetch_one(&mut *c)
    .await?;
    let lines = sqlx::query(AssertSqlSafe(format!(
        "select j.source, coalesce(sum(l.debit),0) as inflow, coalesce(sum(l.credit),0) as outflow
         from journal_lines l join journals j on j.id = l.journal_id
         where {NOT_DRAFT} and j.date between $1 and $2 and l.account_id in (select account_id from bank_accounts)
         group by j.source order by j.source"
    )))
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let label = |s: &str| match s {
        "ar_payments" => "Customer payments",
        "ap_payments" => "Vendor payments",
        "cash_txns" => "Cash transactions",
        "manual" => "Manual journals",
        "assets" => "Asset disposals",
        "pay_runs" => "Net pay",
        "expense_claims" => "Expense claims paid",
        "credit_refunds" => "Refunds of credit",
        "customer_returns" => "Customer returns",
        "bank_transfers" => "Transfers between accounts",
        "intercompany" => "Group companies",
        "opening" => "Opening balances",
        "fx_revaluations" => "Exchange revaluation",
        _ => "Other",
    };
    // One row a name, so everything without a name of its own is a single "Other", last.
    let mut rows: Vec<(&str, Decimal, Decimal)> = vec![];
    for l in &lines {
        let name = label(l.get("source"));
        let (i, o): (Decimal, Decimal) = (l.get("inflow"), l.get("outflow"));
        match rows.iter_mut().find(|r| r.0 == name) {
            Some(r) => {
                r.1 += i;
                r.2 += o;
            }
            None => rows.push((name, i, o)),
        }
    }
    rows.sort_by_key(|r| r.0 == "Other");
    let mut out = vec![json!({"name": "Opening cash", "inflow": null, "outflow": null, "net": n(open), "_style": "total"})];
    let mut net_all = Decimal::ZERO;
    for (name, i, o) in rows {
        net_all += i - o;
        out.push(json!({"name": name, "inflow": n(i), "outflow": n(o), "net": n(i - o)}));
    }
    out.push(json!({"name": "Closing cash", "net": n(open + net_all), "_style": "total"}));
    Ok(json!({"columns": [col("name","Source","text"), col("inflow","In","money"), col("outflow","Out","money"), col("net","Net","money")], "rows": out}))
}

async fn general_ledger(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let acct = p_uuid(q, "account_id")?;
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let open: Decimal = sqlx::query_scalar(AssertSqlSafe(format!(
        "select coalesce(sum(l.debit - l.credit),0) from journal_lines l join journals j on j.id = l.journal_id where {NOT_DRAFT} and l.account_id = $1 and j.date < $2"
    )))
    .bind(acct)
    .bind(from)
    .fetch_one(&mut *c)
    .await?;
    let lines = sqlx::query(AssertSqlSafe(format!(
        "select j.date::text as date, j.number, coalesce(l.description, j.description) as description, l.debit, l.credit
         from journal_lines l join journals j on j.id = l.journal_id
         where {NOT_DRAFT} and l.account_id = $1 and j.date between $2 and $3 order by j.date, j.number, l.line_no"
    )))
    .bind(acct)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let mut bal = open;
    let mut out = vec![json!({"description": "Opening balance", "balance": n(open), "_style": "total"})];
    for l in &lines {
        let (d, cr): (Decimal, Decimal) = (l.get("debit"), l.get("credit"));
        bal += d - cr;
        out.push(json!({"date": l.get::<String,_>("date"), "number": l.get::<String,_>("number"), "description": l.get::<Option<String>,_>("description"), "debit": n(d), "credit": n(cr), "balance": n(bal)}));
    }
    out.push(json!({"description": "Closing balance", "balance": n(bal), "_style": "total"}));
    Ok(json!({"columns": [col("date","Date","date"), col("number","Journal","text"), col("description","Description","text"), col("debit","Debit","money"), col("credit","Credit","money"), col("balance","Balance","money")], "rows": out}))
}

/// Budget against what happened, between two dates. A month's budget counts in full when the month starts within
/// the dates, so the year so far includes the month under way. The year's column is the whole financial year the
/// start date falls in.
async fn budget_vs_actual(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", financial_year_start(c, today()).await?)?;
    let to = p_date(q, "to", today())?;
    if to < from {
        return crate::error::rule("The end date is before the start date.");
    }
    let year = financial_year_start(c, from).await?.year();
    let r = sqlx::query(AssertSqlSafe(format!(
        "select a.code, a.name,
           coalesce(sum(m.amount) filter (where m.month_start >= date_trunc('month', $1::date)::date and m.month_start <= $2), 0) as budget,
           coalesce(sum(m.amount) filter (where b.year = $3), 0) as year_budget,
           coalesce((select sum(case when a.type = 'income' then l.credit - l.debit else l.debit - l.credit end)
             from journal_lines l join journals j on j.id = l.journal_id
             where l.account_id = a.id and {NOT_DRAFT} and j.date between $1 and $2), 0) as actual
         from budgets b join budget_months m on m.budget_id = b.id join accounts a on a.id = b.account_id
         where b.year = $3 or (m.month_start >= date_trunc('month', $1::date)::date and m.month_start <= $2)
         group by a.id, a.code, a.name, a.type order by a.code"
    )))
    .bind(from)
    .bind(to)
    .bind(year)
    .fetch_all(&mut *c)
    .await?;
    let out: Vec<Value> = r
        .iter()
        .map(|x| {
            let (b, a): (Decimal, Decimal) = (x.get("budget"), x.get("actual"));
            json!({"code": x.get::<String,_>("code"), "name": x.get::<String,_>("name"), "budget": n(b), "actual": n(a), "variance": n(a - b), "year_budget": n(x.get("year_budget"))})
        })
        .collect();
    Ok(json!({"columns": [col("code","Code","text"), col("name","Account","text"), col("budget","Budget","money"), col("actual","Actual","money"), col("variance","Variance","money"), col("year_budget","Budget for the year","money")], "rows": out}))
}

async fn tax_summary(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let r = sqlx::query(
        "select coalesce(t.code, '') as code, coalesce(t.name, 'No tax code') as name,
           coalesce(sum(l.net_base) filter (where l.side = 'ar'), 0)::numeric as sales_net,
           coalesce(sum(l.tax_base) filter (where l.side = 'ar' or l.reverse_charge), 0)::numeric as output_tax,
           coalesce(sum(l.net_base) filter (where l.side = 'ap'), 0)::numeric as purchases_net,
           coalesce(sum(l.tax_base) filter (where l.side = 'ap'), 0)::numeric as input_tax
         from invoice_tax_lines l left join tax_codes t on t.id = l.tax_code_id
         where l.date between $1 and $2 and not l.held group by t.code, t.name order by t.code nulls last",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let (mut o, mut i) = (Decimal::ZERO, Decimal::ZERO);
    let mut out: Vec<Value> = vec![];
    for x in &r {
        let (a, b, cc, d): (Decimal, Decimal, Decimal, Decimal) = (x.get("sales_net"), x.get("output_tax"), x.get("purchases_net"), x.get("input_tax"));
        o += b;
        i += d;
        out.push(json!({"code": x.get::<String,_>("code"), "name": x.get::<String,_>("name"), "sales_net": n(a), "output_tax": n(b), "purchases_net": n(cc), "input_tax": n(d)}));
    }
    out.push(json!({"name": "Total", "output_tax": n(o), "input_tax": n(i), "_style": "total"}));
    out.push(json!({"name": "Net tax due", "output_tax": n(o - i), "_style": "total"}));
    Ok(json!({"columns": [col("code","Code","text"), col("name","Tax","text"), col("sales_net","Sales, net","money"), col("output_tax","Output tax","money"), col("purchases_net","Purchases, net","money"), col("input_tax","Input tax","money")], "rows": out}))
}

async fn aging(c: &mut PgConnection, q: &Q, side: &str) -> Result<Value> {
    let d = p_date(q, "as_of", today())?;
    let r = sqlx::query(
        "with docs as (
           select i.party_id, coalesce(i.due_date, i.date) as due,
             case when i.doc_type = 'credit' then -1 else 1 end *
              (i.total_base
               + coalesce((select sum(f.adjustment) from fx_revaluation_lines f where f.invoice_id = i.id and f.date <= $2), 0)
               - coalesce((select sum(a.base_target) from applications a where a.invoice_id = i.id and a.date <= $2), 0)
               - coalesce((select sum(a.base) from invoice_adjustments a where a.invoice_id = i.id and a.date <= $2), 0)
               - coalesce((select sum(a.base_source) from applications a where a.credit_id = i.id and a.date <= $2), 0)
               - coalesce((select sum(coalesce(a.base_amount, a.amount)) from credit_refunds a where a.invoice_id = i.id and a.date <= $2 and (a.undone_on is null or a.undone_on > $2)), 0)) as open
           from invoices i where i.side = $1 and i.status = 'released' and i.date <= $2
           union all
           select p.party_id, p.date,
             -(round(p.amount * p.rate, (select app_base_dp()))
               + coalesce((select sum(f.adjustment) from fx_revaluation_lines f where f.payment_id = p.id and f.date <= $2), 0)
               - coalesce((select sum(a.base_source) from applications a where a.payment_id = p.id and a.date <= $2), 0))
           from payments p where p.side = $1 and p.status = 'released' and p.date <= $2
         )
         select b.code, b.name,
           coalesce(sum(open) filter (where $2 - due <= 0), 0) as current,
           coalesce(sum(open) filter (where $2 - due between 1 and 30), 0) as d30,
           coalesce(sum(open) filter (where $2 - due between 31 and 60), 0) as d60,
           coalesce(sum(open) filter (where $2 - due between 61 and 90), 0) as d90,
           coalesce(sum(open) filter (where $2 - due > 90), 0) as over90,
           coalesce(sum(open), 0) as total
         from docs join business_accounts b on b.id = docs.party_id
         group by b.code, b.name having sum(open) <> 0 order by b.code",
    )
    .bind(side)
    .bind(d)
    .fetch_all(&mut *c)
    .await?;
    let keys = ["current", "d30", "d60", "d90", "over90", "total"];
    let mut totals = [Decimal::ZERO; 6];
    let mut out = vec![];
    for x in &r {
        let mut row = json!({"code": x.get::<String,_>("code"), "name": x.get::<String,_>("name")});
        for (i, k) in keys.iter().enumerate() {
            let v: Decimal = x.get(*k);
            totals[i] += v;
            row[*k] = n(v);
        }
        out.push(row);
    }
    let mut t = json!({"name": "Total", "_style": "total"});
    for (i, k) in keys.iter().enumerate() {
        t[*k] = n(totals[i]);
    }
    out.push(t);
    Ok(json!({"columns": [col("code","Code","text"), col("name","Name","text"), col("current","Not yet due","money"), col("d30","1-30 days","money"), col("d60","31-60 days","money"), col("d90","61-90 days","money"), col("over90","Over 90 days","money"), col("total","Total","money")], "rows": out}))
}

/// What the invoice and bill lists show at the top. It runs the aged report itself, so the two can never disagree.
pub async fn outstanding(ctx: Ctx, State(st): State<AppState>, Path(res): Path<String>) -> Result<Json<Value>> {
    let side = match res.as_str() {
        "ar_invoices" => "ar",
        "ap_bills" => "ap",
        _ => return Err(AppError::NotFound),
    };
    let report = report_meta(&format!("{side}_aging"))?;
    if !ctx.can_report(report.name, report.module) {
        return Err(AppError::Forbidden("Your role does not allow this report.".into()));
    }
    ctx.need_res(crate::crud::res(&res)?, "read")?;
    if ctx.field_hidden(&res, "open_balance") {
        return Err(AppError::NotFound);
    }
    // Someone limited to some branches gets those branches' figures: the database holds them to it, as for any report.
    let mut tx = ctx.begin(&st).await?;
    let aged = aging(&mut tx, &Q::new(), side).await?;
    tx.commit().await?;
    let rows = aged["rows"].as_array().cloned().unwrap_or_default();
    let total = rows.last().cloned().unwrap_or_else(|| json!({}));
    let amount = |key: &str| Decimal::from_str(&total[key].to_string()).unwrap_or_default();
    let late = amount("total") - amount("current");
    Ok(Json(json!({"report": report.name, "current": total["current"], "d30": total["d30"], "d60": total["d60"], "d90": total["d90"], "over90": total["over90"], "total": total["total"], "late": n(late)})))
}

pub async fn customer_statement(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let party = p_uuid(q, "party_id")?;
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let r = sqlx::query(
        "select * from (
           select date, number, case when doc_type='credit' then 'Credit note' else 'Invoice' end as kind, case when doc_type='credit' then -total_base else total_base end as amount
           from invoices where side='ar' and status='released' and party_id=$1
           union all select date, number, 'Payment', -round(amount*rate, (select app_base_dp())) from payments where side='ar' and status='released' and party_id=$1
           union all select a.date, i.number, 'Exchange difference', a.fx_diff from applications a join invoices i on i.id = a.invoice_id where a.side='ar' and i.party_id=$1 and a.fx_diff <> 0
           union all select a.date, i.number, case a.kind when 'discount' then 'Settlement discount' when 'retention' then 'Retention held' when 'cis_suffered' then 'CIS held back' else 'Written off' end, -a.base from invoice_adjustments a join invoices i on i.id = a.invoice_id where i.side='ar' and i.party_id=$1
           union all select f.date, i.number, 'Revaluation', case when i.doc_type='credit' then -f.adjustment else f.adjustment end from fx_revaluation_lines f join invoices i on i.id = f.invoice_id where i.side='ar' and i.party_id=$1
           union all select f.date, p.number, 'Revaluation', -f.adjustment from fx_revaluation_lines f join payments p on p.id = f.payment_id where p.side='ar' and p.party_id=$1
           union all select r.date, i.number, 'Refund', coalesce(r.base_amount, r.amount) from credit_refunds r join invoices i on i.id = r.invoice_id where i.side='ar' and i.party_id=$1
           union all select r.undone_on, i.number, 'Refund undone', -coalesce(r.base_amount, r.amount) from credit_refunds r join invoices i on i.id = r.invoice_id where i.side='ar' and i.party_id=$1 and r.undone_on is not null
         ) x where date <= $3 order by date, number",
    )
    .bind(party)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let mut bal = Decimal::ZERO;
    let mut opening_done = false;
    let mut out = vec![];
    for x in &r {
        let date: NaiveDate = x.get("date");
        let a: Decimal = x.get("amount");
        if date >= from && !opening_done {
            out.push(json!({"kind": "Opening balance", "balance": n(bal), "_style": "total"}));
            opening_done = true;
        }
        bal += a;
        if date >= from {
            out.push(json!({"date": date.to_string(), "number": x.get::<String,_>("number"), "kind": x.get::<String,_>("kind"), "amount": n(a), "balance": n(bal)}));
        }
    }
    if !opening_done {
        out.push(json!({"kind": "Opening balance", "balance": n(bal), "_style": "total"}));
    }
    out.push(json!({"kind": "Closing balance", "balance": n(bal), "_style": "total"}));
    Ok(json!({"columns": [col("date","Date","date"), col("number","Number","text"), col("kind","Type","text"), col("amount","Amount","money"), col("balance","Balance","money")], "rows": out}))
}

/// A vendor's statement set against the bills on the books as they stood on the statement's date, so a payment made
/// since doesn't show as a difference; or as they stand today, if asked. Each line of the statement is matched to
/// the bills carrying the vendor's own invoice number; anything of ours they did not list comes after.
async fn vendor_statement_check(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let id = p_uuid(q, "statement_id")?;
    let s = sqlx::query("select party_id, date, closing_balance from vendor_statements where id = $1").bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    let party: Uuid = s.get("party_id");
    let as_of: NaiveDate = s.get("date");
    let theirs = sqlx::query("select reference, date, amount from vendor_statement_lines where statement_id = $1 order by line_no, id").bind(id).fetch_all(&mut *c).await?;
    // A credit note is money owed back, so it counts against what is owed.
    let now = q.get("today").is_some_and(|v| v == "true" || v == "1");
    // What was still open on a date is the total less everything set against it up to then, as the aged report works it out.
    let bills = sqlx::query(
        "select i.id, i.number, lower(regexp_replace(coalesce(i.reference, ''), '[^A-Za-z0-9]', '', 'g')) as ref, i.reference, i.date,
                case when i.doc_type = 'credit' then -1 else 1 end * case when $3 then i.open_balance else
                  i.total
                  - coalesce((select sum(a.amount) from applications a where a.invoice_id = i.id and a.date <= $2), 0)
                  - coalesce((select sum(a.amount) from invoice_adjustments a where a.invoice_id = i.id and a.date <= $2), 0)
                  - coalesce((select sum(a.amount) from applications a where a.credit_id = i.id and a.date <= $2), 0)
                  - coalesce((select sum(a.amount) from credit_refunds a where a.invoice_id = i.id and a.date <= $2 and (a.undone_on is null or a.undone_on > $2)), 0) end as open
         from invoices i where i.side = 'ap' and i.party_id = $1 and i.status = 'released' order by i.date, i.number",
    )
    .bind(party)
    .bind(as_of)
    .bind(now)
    .fetch_all(&mut *c)
    .await?;
    let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    let (mut they_total, mut we_total) = (Decimal::ZERO, Decimal::ZERO);
    let mut out = vec![];
    for t in &theirs {
        let reference: String = t.get("reference");
        // Matched on letters and digits alone, so INV-0042, inv 0042 and INV0042 are the same invoice.
        let key: String = reference.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        let they: Decimal = t.get("amount");
        they_total += they;
        let date = t.get::<Option<NaiveDate>, _>("date").map(|d| d.to_string());
        let found: Vec<_> = bills.iter().filter(|b| !key.is_empty() && b.get::<String, _>("ref") == key).collect();
        if found.is_empty() {
            out.push(json!({"reference": reference, "date": date, "they": n(they), "difference": n(they), "result": "Not on our books"}));
            continue;
        }
        // A line listed twice is only matched to our bill once: the second is theirs alone.
        if found.iter().all(|b| seen.contains(&b.get::<Uuid, _>("id"))) {
            out.push(json!({"reference": reference, "date": date, "they": n(they), "difference": n(they), "result": "Listed twice on the statement"}));
            continue;
        }
        let we: Decimal = found.iter().map(|b| b.get::<Decimal, _>("open")).sum();
        we_total += we;
        for b in &found {
            seen.insert(b.get("id"));
        }
        let result = if we == they { "Agrees" } else if we.is_zero() { "Paid or settled on our books" } else { "Amounts differ" };
        out.push(json!({"reference": reference, "date": date, "they": n(they), "bill": found.iter().map(|b| b.get::<String, _>("number")).collect::<Vec<_>>().join(", "), "we": n(we), "difference": n(they - we), "result": result}));
    }
    for b in bills.iter().filter(|b| !seen.contains(&b.get::<Uuid, _>("id")) && b.get::<NaiveDate, _>("date") <= as_of) {
        let we: Decimal = b.get("open");
        if we.is_zero() {
            continue;
        }
        we_total += we;
        out.push(json!({"reference": b.get::<Option<String>, _>("reference").unwrap_or_default(), "date": b.get::<NaiveDate, _>("date").to_string(), "bill": b.get::<String, _>("number"), "we": n(we), "difference": n(-we), "result": "Not on their statement"}));
    }
    out.push(json!({"reference": "Total", "they": n(they_total), "we": n(we_total), "difference": n(they_total - we_total), "result": if they_total == we_total { "Agrees" } else { "Does not agree" }, "_style": "total"}));
    // The balance is the last word: a statement that lists payments, or an amount brought forward, won't add up line by
    // line, but what they say is owed in all can still be set against what the books say is owed in all.
    if let Some(closing) = s.get::<Option<Decimal>, _>("closing_balance") {
        let owed: Decimal = bills.iter().filter(|b| b.get::<NaiveDate, _>("date") <= as_of).map(|b| b.get::<Decimal, _>("open")).sum();
        out.push(json!({"reference": "Balance the statement shows", "they": n(closing), "we": n(owed), "difference": n(closing - owed), "result": if closing == owed { "Agrees with what the books say is owed" } else { "Does not agree with what the books say is owed" }, "_style": "total"}));
        if closing != they_total {
            out.push(json!({"reference": "Lines entered", "they": n(they_total), "difference": n(closing - they_total), "result": "Do not add up to the statement's balance: it may list payments or a balance brought forward, or a line is missing"}));
        }
    }
    Ok(json!({"columns": [col("reference","Their invoice number","text"), col("date","Date","date"), col("they","They say","money"), col("bill","Our bill","text"), col("we","We say","money"), col("difference","Difference","money"), col("result","Result","text")], "rows": out}))
}

/// What is still to ship on sales orders, or still to arrive on purchase orders, in the order it is due: a line's
/// own date, else the order's, else the day the order was placed. Late means due before the date asked about.
async fn orders_due(c: &mut PgConnection, q: &Q, sales: bool) -> Result<Value> {
    let d = p_date(q, "as_of", today())?;
    let (orders, lines, done, extra) = if sales { ("sales_orders", "sales_order_lines", "shipped_qty", "and o.order_type = 'order'") } else { ("purchase_orders", "purchase_order_lines", "received_qty", "") };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "select coalesce(l.due_date, o.due_date, o.date) as due, o.number, b.name as party, i.sku, coalesce(i.name, l.description) as item, l.qty, l.{done} as done,
                round((l.qty - l.{done}) * coalesce(l.unit_price, 0) * (1 - coalesce({disc}, 0) / 100), ks_dp(o.currency)) as value, o.currency
         from {lines} l join {orders} o on o.id = l.order_id join business_accounts b on b.id = o.party_id left join items i on i.id = l.item_id
         where o.status = 'open' and l.qty > l.{done} {extra}
         order by 1, o.number, l.line_no",
        disc = if sales { "l.discount_percent" } else { "null::numeric" }
    )))
    .fetch_all(&mut *c)
    .await?;
    let mut out = vec![];
    let mut late = 0;
    for x in &rows {
        let (due, qty, done): (NaiveDate, Decimal, Decimal) = (x.get("due"), x.get("qty"), x.get("done"));
        let days = (d - due).num_days();
        if days > 0 {
            late += 1;
        }
        out.push(json!({"due": due.to_string(), "number": x.get::<String,_>("number"), "party": x.get::<String,_>("party"), "sku": x.get::<Option<String>,_>("sku"), "item": x.get::<Option<String>,_>("item"),
            "qty": n(qty), "done": n(done), "left": n(qty - done), "value": n(x.get::<Option<Decimal>,_>("value").unwrap_or_default()), "currency": x.get::<String,_>("currency"),
            "late": if days > 0 { Some(days) } else { None }}));
    }
    out.push(json!({"party": format!("{late} late of {}", rows.len()), "_style": "total"}));
    Ok(json!({"columns": [col("due", if sales { "Wanted by" } else { "Expected" }, "date"), col("number","Order","text"), col("party", if sales { "Customer" } else { "Vendor" }, "text"), col("sku","SKU","text"), col("item","Item","text"),
        col("qty","Ordered","qty"), col("done", if sales { "Shipped" } else { "Received" }, "qty"), col("left", if sales { "To ship" } else { "To come" }, "qty"), col("value","Value of what is left","money"), col("currency","Currency","text"), col("late","Days late","qty")], "rows": out}))
}

/// Tax contractors held back from what they paid us, by tax month (the 6th to the 5th) and customer: the figures for
/// setting it against what the company owes HMRC, or reclaiming it. Deductions since taken back are left out.
async fn cis_suffered(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let rows = sqlx::query(
        "select (date_trunc('month', a.date - 5) + interval '5 days')::date as month, b.code, b.name, count(distinct a.invoice_id) as invoices, sum(a.base) as held
         from invoice_adjustments a join invoices i on i.id = a.invoice_id join business_accounts b on b.id = i.party_id
         where a.kind = 'cis_suffered' and a.date between $1 and $2
         group by 1, b.code, b.name having sum(a.base) <> 0 order by 1, b.code",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let mut out = vec![];
    let mut total = Decimal::ZERO;
    for x in &rows {
        let held: Decimal = x.get("held");
        total += held;
        out.push(json!({"month": x.get::<NaiveDate,_>("month").to_string(), "code": x.get::<String,_>("code"), "name": x.get::<String,_>("name"), "invoices": x.get::<i64,_>("invoices"), "held": n(held)}));
    }
    out.push(json!({"name": "Total", "held": n(total), "_style": "total"}));
    Ok(json!({"columns": [col("month","Tax month from","date"), col("code","Code","text"), col("name","Customer","text"), col("invoices","Invoices","qty"), col("held","Tax held back","money")], "rows": out}))
}

/// Goods and services received on a purchase order that no bill has yet been matched to, as at a date, with what the
/// ledger's own account for them says beside the total. It answers "they say we owe it: did we get it?", and at a
/// period end it is the list behind the accrual.
async fn received_not_billed(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let d = p_date(q, "as_of", today())?;
    let rows = sqlx::query(
        "select b.name as vendor, r.number as receipt, r.date, o.number as order_no, i.sku, i.name as item, rl.qty,
                coalesce(x.qty, 0) as billed, coalesce(rl.value, 0) - coalesce(x.value, 0) as value
         from receipt_lines rl join receipts r on r.id = rl.receipt_id join purchase_orders o on o.id = r.order_id
         join items i on i.id = rl.item_id join business_accounts b on b.id = r.party_id
         left join lateral (select sum(l.qty) as qty, sum(l.grni_amount) as value from invoice_lines l join invoices v on v.id = l.invoice_id
                            where l.receipt_line_id = rl.id and v.date <= $1
                              and (v.status = 'released' or (v.status = 'void' and exists (select 1 from journals u where u.reversal_of = v.journal_id and u.date > $1)))) x on true
         where r.status = 'released' and r.date <= $1 and (rl.qty > coalesce(x.qty, 0) or coalesce(rl.value, 0) <> coalesce(x.value, 0))
         order by b.name, r.date, r.number, rl.line_no",
    )
    .bind(d)
    .fetch_all(&mut *c)
    .await?;
    let mut out = vec![];
    let mut total = Decimal::ZERO;
    for x in &rows {
        let (qty, billed, value, date): (Decimal, Decimal, Decimal, NaiveDate) = (x.get("qty"), x.get("billed"), x.get("value"), x.get("date"));
        total += value;
        out.push(json!({"vendor": x.get::<String,_>("vendor"), "receipt": x.get::<String,_>("receipt"), "date": date.to_string(), "order_no": x.get::<String,_>("order_no"), "sku": x.get::<Option<String>,_>("sku"), "item": x.get::<String,_>("item"),
            "qty": n(qty), "billed": n(billed), "waiting": n(qty - billed), "value": n(value), "days": (d - date).num_days()}));
    }
    out.push(json!({"vendor": "Total", "value": n(total), "_style": "total"}));
    // The ledger's account for goods received not invoiced should say the same. If it doesn't, something was posted
    // to it by hand. A matched bill voided after the date asked for still counts as billed on that date.
    let account: Option<Uuid> = sqlx::query_scalar("select account_id from account_defaults where role = 'grni'").fetch_optional(&mut *c).await?;
    if let Some(account) = account {
        let ledger: Decimal = sqlx::query_scalar(AssertSqlSafe(format!("select coalesce(sum(l.credit - l.debit), 0) from journal_lines l join journals j on j.id = l.journal_id where {NOT_DRAFT} and l.account_id = $1 and j.date <= $2")))
            .bind(account)
            .bind(d)
            .fetch_one(&mut *c)
            .await?;
        out.push(json!({"vendor": "In the ledger", "value": n(ledger), "_style": "total"}));
        if ledger != total {
            out.push(json!({"vendor": "Difference", "item": "Look for a journal posted straight to the account", "value": n(ledger - total), "_style": "total"}));
        }
    }
    Ok(json!({"columns": [col("vendor","Vendor","text"), col("receipt","Receipt","text"), col("date","Received","date"), col("order_no","Order","text"), col("sku","SKU","text"), col("item","Item","text"),
        col("qty","Received","qty"), col("billed","Billed","qty"), col("waiting","Not yet billed","qty"), col("value","Value","money"), col("days","Days waiting","qty")], "rows": out}))
}

async fn bank_reconciliation(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let bank = p_uuid(q, "bank_account_id")?;
    let d = p_date(q, "as_of", today())?;
    let b = sqlx::query("select account_id, currency, (select base_currency from tenants where id = app_tenant()) as base from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let acct: Uuid = b.get("account_id");
    // In the bank's own currency, as its statement is. A revaluation moves no money, so it is not something to find on one.
    let amount = crate::gl::bank_line_amount(&b.get::<String, _>("currency"), &b.get::<String, _>("base"));
    let ledger: Decimal = sqlx::query_scalar(AssertSqlSafe(format!(
        "select coalesce(sum({amount}),0) from journal_lines l join journals j on j.id = l.journal_id where l.account_id = $1 and {NOT_DRAFT} and j.date <= $2"
    )))
    .bind(acct)
    .bind(d)
    .fetch_one(&mut *c)
    .await?;
    let unmatched_stmt = sqlx::query("select date, description, amount from bank_statement_lines where bank_account_id = $1 and status = 'unmatched' and date <= $2 order by date").bind(bank).bind(d).fetch_all(&mut *c).await?;
    let unmatched_ledger = sqlx::query(AssertSqlSafe(format!(
        "select j.date, j.number, coalesce(l.description, j.description) as description, {amount} as amount
         from journal_lines l join journals j on j.id = l.journal_id
         where l.account_id = $1 and {NOT_DRAFT} and j.date <= $2 and {amount} <> 0 and not exists (select 1 from bank_statement_lines s where s.matched_line_id = l.id)
         order by j.date, j.number"
    )))
    .bind(acct)
    .bind(d)
    .fetch_all(&mut *c)
    .await?;
    let mut out = vec![json!({"description": "Ledger balance", "amount": n(ledger), "_style": "total"}), json!({"description": "In the ledger, not yet on a statement", "_style": "heading"})];
    let mut sum_l = Decimal::ZERO;
    for x in &unmatched_ledger {
        let a: Decimal = x.get("amount");
        sum_l += a;
        out.push(json!({"date": x.get::<NaiveDate,_>("date").to_string(), "number": x.get::<String,_>("number"), "description": x.get::<Option<String>,_>("description"), "amount": n(a)}));
    }
    out.push(json!({"description": "On a statement, not yet in the ledger", "_style": "heading"}));
    let mut sum_s = Decimal::ZERO;
    for x in &unmatched_stmt {
        let a: Decimal = x.get("amount");
        sum_s += a;
        out.push(json!({"date": x.get::<NaiveDate,_>("date").to_string(), "description": x.get::<Option<String>,_>("description"), "amount": n(a)}));
    }
    out.push(json!({"description": "Expected statement balance", "amount": n(ledger - sum_l + sum_s), "_style": "total"}));
    Ok(json!({"columns": [col("date","Date","date"), col("number","Journal","text"), col("description","Description","text"), col("amount","Amount","money")], "rows": out}))
}

async fn simple(c: &mut PgConnection, name: &str, q: &Q) -> Result<Value> {
    let from = p_date(q, "from", year_start())?;
    let to = p_date(q, "to", today())?;
    let (cols, sql): (Vec<Value>, String) = match name {
        // Added up from what happened, so a movement backdated later is counted on the day it says.
        "stock_on_date" => {
            let on = p_date(q, "as_of", today())?;
            (
                vec![col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("qty","Quantity","qty"), col("value","Value","money")],
                format!("select i.sku, i.name, w.code as warehouse, sum(m.qty) as qty, sum(m.value) as value
                   from stock_moves m join items i on i.id = m.item_id join warehouses w on w.id = m.warehouse_id
                   where m.date <= '{on}' group by i.sku, i.name, w.code having sum(m.qty) <> 0 or sum(m.value) <> 0 order by i.sku, w.code"),
            )
        }
        // By the cost of what went out to be sold or used. Moving it between warehouses or correcting a count isn't use.
        "abc_analysis" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            (
                vec![col("class","Class","text"), col("sku","SKU","text"), col("name","Item","text"), col("used","Cost of use","money"), col("share","Share %","qty"), col("running","Running %","qty")],
                format!("with used as (
                     select m.item_id, sum(-m.value) as used from stock_moves m where m.qty < 0 and m.source in ('shipment','production_orders','service_orders') and m.date between '{from}' and '{to}' group by m.item_id having sum(-m.value) > 0),
                   ranked as (select u.*, sum(u.used) over () as total, coalesce(sum(u.used) over (order by u.used desc, u.item_id rows between unbounded preceding and 1 preceding), 0) as before from used u)
                   select case when r.before / r.total < 0.80 then 'A' when r.before / r.total < 0.95 then 'B' else 'C' end as class,
                          i.sku, i.name, r.used, round(100 * r.used / r.total, 2) as share, round(100 * (r.before + r.used) / r.total, 2) as running
                   from ranked r join items i on i.id = r.item_id order by r.used desc, i.sku"),
            )
        }
        "stock_turnover" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            let days = (to - from).num_days() + 1;
            (
                vec![col("sku","SKU","text"), col("name","Item","text"), col("opening","Opening value","money"), col("closing","Closing value","money"), col("used","Cost of use","money"), col("turns","Turns","qty"), col("days_cover","Days held","qty")],
                format!("with x as (
                     select m.item_id,
                            coalesce(sum(m.value) filter (where m.date < '{from}'), 0) as opening,
                            coalesce(sum(m.value) filter (where m.date <= '{to}'), 0) as closing,
                            coalesce(sum(-m.value) filter (where m.qty < 0 and m.source in ('shipment','production_orders','service_orders') and m.date between '{from}' and '{to}'), 0) as used
                     from stock_moves m group by m.item_id)
                   select i.sku, i.name, x.opening, x.closing, x.used,
                          case when x.opening + x.closing > 0 then round(x.used / ((x.opening + x.closing) / 2), 2) end as turns,
                          case when x.used > 0 then round(((x.opening + x.closing) / 2) / x.used * {days}, 0) end as days_cover
                   from x join items i on i.id = x.item_id where x.opening <> 0 or x.closing <> 0 or x.used <> 0 order by turns nulls first, i.sku"),
            )
        }
        "dead_stock" => {
            let days: i64 = q.get("days").and_then(|d| d.parse().ok()).filter(|d| (0..=36500).contains(d)).unwrap_or(180);
            let since = today() - chrono::Duration::days(days);
            (
                vec![col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("qty","Quantity","qty"), col("value","Value","money"), col("last_out","Last went out","date")],
                format!("select i.sku, i.name, w.code as warehouse, b.qty, b.value, l.last_out
                   from stock_balances b join items i on i.id = b.item_id join warehouses w on w.id = b.warehouse_id
                   left join lateral (select max(m.date) as last_out from stock_moves m where m.item_id = b.item_id and m.warehouse_id = b.warehouse_id and m.qty < 0) l on true
                   where b.qty > 0 and (l.last_out is null or l.last_out < '{since}')
                     and not exists (select 1 from stock_moves m where m.item_id = b.item_id and m.warehouse_id = b.warehouse_id and m.qty > 0 and m.date >= '{since}' and l.last_out is null)
                   order by b.value desc, i.sku"),
            )
        }
        "margin_by_item" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            (
                vec![col("sku","SKU","text"), col("name","Item","text"), col("net","Net sales","money"), col("cost","Cost of sales","money"), col("margin","Margin","money"), col("margin_percent","Margin %","qty")],
                format!("with sold as (
                     select l.item_id, sum((case when i.doc_type='credit' then -1 else 1 end) * round(l.amount * i.rate, (select app_base_dp()))) as net
                     from invoices i join invoice_lines l on l.invoice_id = i.id where i.side='ar' and i.status='released' and l.item_id is not null and i.date between '{from}' and '{to}' group by l.item_id),
                   -- The parts of a kit are a cost of the kit, which is what was sold. A cost corrected afterwards counts when it was corrected,
                   -- as it does in the ledger. Goods a vendor sent straight to the customer never were in stock, so their cost is on the receipt.
                   cost as (select z.item_id, sum(z.cost) as cost from (
                     select coalesce(m.kit_id, m.item_id) as item_id, -m.value as cost from stock_moves m where m.source in ('shipment','customer_returns') and m.date between '{from}' and '{to}'
                     union all select coalesce(m.kit_id, m.item_id), -a.value from stock_moves a join stock_moves m on m.id = a.adjusts_move_id
                       where m.source in ('shipment','customer_returns') and a.date between '{from}' and '{to}'
                     union all select rl.item_id, rl.value from receipt_lines rl join receipts r on r.id = rl.receipt_id join purchase_order_lines p on p.id = rl.order_line_id
                       where p.so_line_id is not null and r.status = 'released' and r.date between '{from}' and '{to}') z group by z.item_id)
                   select t.sku, t.name, coalesce(s.net, 0) as net, coalesce(c.cost, 0) as cost, coalesce(s.net, 0) - coalesce(c.cost, 0) as margin,
                          case when coalesce(s.net, 0) <> 0 then round(100 * (coalesce(s.net, 0) - coalesce(c.cost, 0)) / s.net, 1) end as margin_percent
                   from sold s full join cost c on c.item_id = s.item_id join items t on t.id = coalesce(s.item_id, c.item_id) order by margin desc, t.sku"),
            )
        }
        "sales_by_salesperson" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            (
                vec![col("name","Salesperson","text"), col("invoices","Invoices","qty"), col("net","Net sales","money")],
                format!("select coalesce(e.name, 'Nobody') as name, count(*) as invoices, sum((case when i.doc_type='credit' then -1 else 1 end) * round((i.total - i.tax_total) * i.rate, (select app_base_dp()))) as net
                   from invoices i left join employees e on e.id = i.salesperson_id where i.side='ar' and i.status='released' and i.date between '{from}' and '{to}' group by e.name order by net desc"),
            )
        }
        "purchases_by_vendor" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            (
                vec![col("code","Code","text"), col("name","Vendor","text"), col("bills","Bills","qty"), col("net","Net purchases","money")],
                format!("select b.code, b.name, count(*) as bills, sum((case when i.doc_type='credit' then -1 else 1 end) * round((i.total - i.tax_total) * i.rate, (select app_base_dp()))) as net
                   from invoices i join business_accounts b on b.id = i.party_id where i.side='ap' and i.status='released' and i.date between '{from}' and '{to}' group by b.code, b.name order by net desc"),
            )
        }
        // Who could take a job: holding what it needs on that day. What they have booked that day is beside it.
        "who_can_do" => {
            let (order, on) = (p_uuid(q, "order_id")?, p_date(q, "date", today())?);
            (
                vec![col("name","Technician","text"), col("skill","Holds","text"), col("expires_on","Until","date"), col("booked","Hours booked that day","qty")],
                format!("with job as (select o.required_skill_id as skill from service_orders o where o.id = '{order}')
                   select e.name, s.name as skill, h.expires_on,
                          coalesce((select round(sum(extract(epoch from a.ends_at - a.starts_at) / 3600)::numeric, 2) from service_appointments a where a.employee_id = e.id and a.status <> 'cancelled' and a.starts_at::date = '{on}'), 0) as booked
                   from employees e cross join job left join employee_skills h on h.employee_id = e.id and h.skill_id = job.skill left join skills s on s.id = job.skill
                   where e.active and e.is_technician and (job.skill is null or (h.id is not null and (h.expires_on is null or h.expires_on >= '{on}')))
                   order by booked, e.name"),
            )
        }
        "due_soon" => {
            let days: i64 = q.get("days").and_then(|d| d.parse().ok()).filter(|d| (0..=3650).contains(d)).unwrap_or(30);
            let until = today() + chrono::Duration::days(days);
            (
                vec![col("what","What","text"), col("who","Whose","text"), col("detail","Due for","text"), col("due","Due","date")],
                format!("select * from (
                     select 'Vehicle' as what, v.registration as who, 'MOT' as detail, v.mot_due as due from vehicles v where v.active and v.mot_due <= '{until}'
                     union all select 'Vehicle', v.registration, 'Service', v.service_due from vehicles v where v.active and v.service_due <= '{until}'
                     union all select 'Vehicle', v.registration, 'Insurance', v.insurance_due from vehicles v where v.active and v.insurance_due <= '{until}'
                     union all select 'Licence', e.name, s.name, h.expires_on from employee_skills h join employees e on e.id = h.employee_id join skills s on s.id = h.skill_id where e.active and h.expires_on <= '{until}'
                     union all select 'Maintenance', q.code || ' ' || q.name, t.name, m.next_due from maintenance_plans m join equipment q on q.id = m.equipment_id join service_templates t on t.id = m.template_id where m.active and m.next_due <= '{until}'
                   ) x order by due, what, who"),
            )
        }
        "stock_valuation" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("qty","Quantity","qty"), col("avg_cost","Average cost","money"), col("value","Value","money")],
            "select i.sku, i.name, w.code as warehouse, b.qty, case when b.qty > 0 then round(b.value / b.qty, 4) else 0 end as avg_cost, b.value
             from stock_balances b join items i on i.id = b.item_id join warehouses w on w.id = b.warehouse_id where b.qty <> 0 or b.value <> 0 order by i.sku, w.code".into(),
        ),
        "stock_availability" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("on_hand","On hand","qty"), col("promised","Promised to orders","qty"), col("free","Free","qty"), col("on_order","On order","qty")],
            "select i.sku, i.name, w.code as warehouse, coalesce(b.qty, 0) as on_hand,
                    coalesce((select sum(r.open_qty) from stock_reservations r where r.item_id = i.id and r.warehouse_id = w.id), 0) as promised,
                    coalesce(b.qty, 0) - coalesce((select sum(r.reserved) from stock_reservations r where r.item_id = i.id and r.warehouse_id = w.id), 0) as free,
                    coalesce((select sum((l.qty - l.received_qty) * l.uom_factor) from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = i.id and o.warehouse_id = w.id and o.status = 'open' and l.so_line_id is null), 0) as on_order
             from items i cross join warehouses w left join stock_balances b on b.item_id = i.id and b.warehouse_id = w.id
             where i.type = 'stock' and (coalesce(b.qty, 0) <> 0
               or exists (select 1 from stock_reservations r where r.item_id = i.id and r.warehouse_id = w.id)
               or exists (select 1 from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = i.id and o.warehouse_id = w.id and o.status = 'open' and l.qty > l.received_qty and l.so_line_id is null))
             order by i.sku, w.code".into(),
        ),
        "back_orders" => (
            vec![col("number","Order","text"), col("customer","Customer","text"), col("date","Ordered","date"), col("sku","SKU","text"), col("name","Item","text"), col("open_qty","Still to ship","qty"), col("reserved","Reserved","qty"), col("short","Short","qty")],
            "select o.number, b.name as customer, o.date, i.sku, i.name, r.open_qty, r.reserved, r.short
             from stock_reservations r join sales_orders o on o.id = r.order_id join business_accounts b on b.id = o.party_id join items i on i.id = r.item_id
             where r.short > 0 order by o.priority, o.date, o.number".into(),
        ),
        "reorder" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("on_hand","On hand","qty"), col("promised","Promised to orders","qty"), col("on_order","On order","qty"), col("in_production","In production","qty"), col("reorder_point","Reorder point","qty"), col("shortfall","Shortfall","qty")],
            "select * from (select i.sku, i.name, coalesce((select sum(qty) from stock_balances b where b.item_id = i.id),0) as on_hand,
               coalesce((select sum(r.open_qty) from stock_reservations r where r.item_id = i.id),0) as promised,
               coalesce((select sum((l.qty - l.received_qty) * l.uom_factor) from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and l.so_line_id is null),0) as on_order,
               coalesce((select sum(p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) from production_orders p join boms bm on bm.id = p.bom_id where bm.item_id = i.id and p.status = 'draft'),0) as in_production,
               i.reorder_point from items i where i.active and i.type = 'stock' and i.reorder_point > 0) y
             cross join lateral (select y.reorder_point - y.on_hand + y.promised - y.on_order - y.in_production as shortfall) z where z.shortfall > 0 order by y.sku".into(),
        ),
        "sales_by_customer" => (
            vec![col("code","Code","text"), col("name","Customer","text"), col("invoices","Invoices","qty"), col("net","Net sales","money")],
            format!("select b.code, b.name, count(distinct i.id) as invoices, sum((case when i.doc_type='credit' then -1 else 1 end) * round(l.amount * i.rate, (select app_base_dp()))) as net
             from invoices i join invoice_lines l on l.invoice_id = i.id join business_accounts b on b.id = i.party_id
             where i.side='ar' and i.status='released' and i.date between '{from}' and '{to}' group by b.code, b.name order by net desc"),
        ),
        "sales_by_item" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("qty","Quantity","qty"), col("net","Net sales","money")],
            format!("select coalesce(t.sku,'') as sku, coalesce(t.name, 'No item') as name, sum((case when i.doc_type='credit' then -1 else 1 end) * l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1)) as qty, sum((case when i.doc_type='credit' then -1 else 1 end) * round(l.amount * i.rate, (select app_base_dp()))) as net
             from invoices i join invoice_lines l on l.invoice_id = i.id left join items t on t.id = l.item_id
             where i.side='ar' and i.status='released' and i.date between '{from}' and '{to}' group by t.sku, t.name order by net desc"),
        ),
        "open_purchase_lines" => (
            vec![col("number","Order","text"), col("vendor","Vendor","text"), col("sku","SKU","text"), col("name","Item","text"), col("qty","Ordered","qty"), col("received_qty","Received","qty"), col("open","Open","qty")],
            "select o.number, b.name as vendor, i.sku, i.name, l.qty, l.received_qty, l.qty - l.received_qty as open
             from purchase_order_lines l join purchase_orders o on o.id = l.order_id join items i on i.id = l.item_id join business_accounts b on b.id = o.party_id
             where o.status = 'open' and l.qty > l.received_qty order by o.number, l.line_no".into(),
        ),
        // What a job has cost, what it's committed to, and where it looks like finishing, by cost code.
        "job_cost" => {
            let p = p_uuid(q, "project_id")?;
            (
                vec![col("code","Code","text"), col("name","Cost code","text"), col("budget","Budget","money"), col("changes","Changes","money"), col("revised","Revised budget","money"), col("actual","Actual","money"), col("committed","Committed","money"), col("to_complete","Still to come","money"), col("projected","Projected final","money"), col("variance","Over or under","money")],
                format!("with spent as (
                     select l.cost_code_id as code, sum(l.debit - l.credit) as actual from journal_lines l join journals j on j.id = l.journal_id join accounts a on a.id = l.account_id
                     where l.project_id = '{p}' and a.type = 'expense' and {NOT_DRAFT} group by l.cost_code_id),
                   promised as (
                     select pl.cost_code_id as code, sum(round((pl.qty - pl.received_qty) * coalesce(pl.unit_price, 0) * coalesce(o.rate, 1), (select app_base_dp()))) as committed
                     from purchase_order_lines pl join purchase_orders o on o.id = pl.order_id where o.project_id = '{p}' and o.status = 'open' and pl.qty > pl.received_qty group by pl.cost_code_id),
                   codes as (select cost_code_id as code from project_budgets where project_id = '{p}' union select code from spent union select code from promised),
                   x as (
                     select k.code, coalesce(b.budget_cost, 0) as budget, coalesce(b.changes_cost, 0) as changes, b.cost_to_complete, coalesce(s.actual, 0) as actual, coalesce(m.committed, 0) as committed
                     from codes k left join project_budgets b on b.cost_code_id = k.code and b.project_id = '{p}' left join spent s on s.code is not distinct from k.code left join promised m on m.code is not distinct from k.code),
                   y as (select x.*, x.budget + x.changes as revised, greatest(coalesce(x.cost_to_complete, x.budget + x.changes - x.actual), x.committed, 0) as to_complete from x)
                   select coalesce(c.code, '') as code, coalesce(c.name, 'No cost code') as name, y.budget, y.changes, y.revised, y.actual, y.committed, y.to_complete, y.actual + y.to_complete as projected, y.revised - y.actual - y.to_complete as variance
                   from y left join cost_codes c on c.id = y.code order by c.code nulls last"),
            )
        }
        "project_profitability" => (
            vec![col("code","Code","text"), col("name","Project","text"), col("hours","Hours","qty"), col("budget_hours","Budget hours","qty"), col("revenue","Revenue","money"), col("budget_revenue","Budget revenue","money"), col("cost","Cost","money"), col("budget_cost","Budget cost","money"), col("margin","Margin","money")],
            format!("select p.code, p.name, p.budget_hours, p.budget_revenue, p.budget_cost,
               coalesce((select sum(hours) from time_entries t where t.project_id = p.id and t.status in ('released','billed')),0) as hours,
               coalesce(g.revenue,0) as revenue, coalesce(g.cost,0) as cost, coalesce(g.revenue,0) - coalesce(g.cost,0) as margin
             from projects p left join lateral (
               select sum(l.credit - l.debit) filter (where a.type='income') as revenue, sum(l.debit - l.credit) filter (where a.type='expense') as cost
               from journal_lines l join journals j on j.id = l.journal_id join accounts a on a.id = l.account_id where l.project_id = p.id and {NOT_DRAFT}) g on true
             where not p.is_template order by p.code"),
        ),
        "pipeline" => (
            vec![col("stage","Stage","text"), col("deals","Deals","qty"), col("value","Value","money"), col("weighted","Weighted value","money")],
            "select stage, count(*) as deals, sum(amount) as value, round(sum(amount * probability / 100.0), 2) as weighted from opportunities
             group by stage order by array_position(array['prospect','qualified','proposal','negotiation','won','lost'], stage)".into(),
        ),
        "stock_by_location" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("bin","Bin","text"), col("lot","Lot or serial","text"), col("expires_on","Expires","date"), col("qty","Quantity","qty")],
            "select i.sku, i.name, w.code as warehouse, l.bin, l.lot, l.expires_on, l.qty from stock_locations l join items i on i.id = l.item_id join warehouses w on w.id = l.warehouse_id where l.qty > 0 order by i.sku, w.code, l.bin, l.lot".into(),
        ),
        "expiring_stock" => {
            let days: i32 = q.get("days").and_then(|s| s.parse().ok()).unwrap_or(90);
            (
                vec![col("expires_on","Expires","date"), col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("bin","Bin","text"), col("lot","Lot","text"), col("qty","Quantity","qty")],
                format!("select l.expires_on, i.sku, i.name, w.code as warehouse, l.bin, l.lot, l.qty from stock_locations l join items i on i.id = l.item_id join warehouses w on w.id = l.warehouse_id where l.qty > 0 and l.expires_on <= current_date + {days} order by l.expires_on"),
            )
        }
        "mrp" => (
            vec![col("sku","SKU","text"), col("name","Item","text"), col("on_hand","On hand","qty"), col("sales_demand","Sales demand","qty"), col("production_demand","Needed for production","qty"), col("on_order","On purchase orders","qty"), col("in_production","In production","qty"), col("shortfall","Shortfall","qty"), col("action","Suggested","text")],
            "select * from (select y.*, y.sales_demand + y.production_demand - y.on_hand - y.on_order - y.in_production as shortfall,
                 case when y.sales_demand + y.production_demand - y.on_hand - y.on_order - y.in_production <= 0 then 'Covered'
                      when exists (select 1 from boms b where b.item_id = y.item_id and b.active) then 'Make' else 'Buy' end as action
               from (select i.id as item_id, i.sku, i.name,
                 coalesce((select sum(b.qty) from stock_balances b where b.item_id = i.id), 0) as on_hand,
                 coalesce((select sum((l.qty - l.shipped_qty) * l.uom_factor) from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and not l.drop_ship), 0)
                 + coalesce((select sum((l.qty - l.shipped_qty) * l.uom_factor * k.qty) from sales_order_lines l join sales_orders o on o.id = l.order_id join kit_components k on k.kit_id = l.item_id where k.component_id = i.id and o.status = 'open' and not l.drop_ship), 0) as sales_demand,
                 coalesce((select sum(bl.qty * coalesce(ks_unit_factor(bl.item_id, bl.uom), 1) * (p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) / bm.output_qty) from production_orders p join boms bm on bm.id = p.bom_id join bom_lines bl on bl.bom_id = bm.id where bl.item_id = i.id and p.status = 'draft'), 0) as production_demand,
                 coalesce((select sum((l.qty - l.received_qty) * l.uom_factor) from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and l.so_line_id is null), 0) as on_order,
                 coalesce((select sum((p.qty - coalesce(p.good_qty, 0) - p.scrap_qty)) from production_orders p join boms bm on bm.id = p.bom_id where bm.item_id = i.id and p.status = 'draft'), 0) as in_production
               from items i where i.type = 'stock' and i.active) y) z
             where z.sales_demand + z.production_demand + z.on_order + z.in_production > 0 order by z.shortfall desc, z.sku".into(),
        ),
        "short_with_substitutes" => (
            vec![col("sku","Short item","text"), col("name","Name","text"), col("wanted","Wanted","qty"), col("on_hand","On hand","qty"), col("substitute","Substitute","text"), col("substitute_on_hand","Substitute on hand","qty")],
            "with wanted as (select l.item_id, sum((l.qty - l.shipped_qty) * l.uom_factor) as qty from sales_order_lines l join sales_orders o on o.id = l.order_id where o.status = 'open' and not l.drop_ship group by l.item_id),
                  held as (select item_id, sum(qty) as qty from stock_balances group by item_id)
             select i.sku, i.name, w.qty as wanted, coalesce(h.qty, 0) as on_hand, si.sku || ' ' || si.name as substitute, coalesce(sh.qty, 0) as substitute_on_hand
             from wanted w join items i on i.id = w.item_id left join held h on h.item_id = w.item_id
             join item_substitutes s on s.item_id = w.item_id join items si on si.id = s.substitute_id left join held sh on sh.item_id = s.substitute_id
             where w.qty > coalesce(h.qty, 0) order by i.sku, sh.qty desc nulls last".into(),
        ),
        "contract_renewals" => (
            vec![col("number","Contract","text"), col("customer","Customer","text"), col("end_date","Ends","date"), col("what","Then","text"), col("period_value","Charge per period","money"), col("currency","Currency","text")],
            "select k.number, b.name as customer, k.end_date, case when k.auto_renew then 'Renews' else 'Ends' end as what,
                    (select coalesce(sum(round(l.qty * l.unit_price, 2)), 0) from contract_lines l where l.contract_id = k.id) as period_value, k.currency
             from contracts k join business_accounts b on b.id = k.party_id where k.status = 'active' and k.end_date is not null order by k.end_date, k.number".into(),
        ),
        // Fixed charges only, in each contract's own currency: usage is not promised, and currencies do not add up.
        "recurring_revenue" => (
            vec![col("number","Contract","text"), col("customer","Customer","text"), col("currency","Currency","text"), col("monthly","Each month","money"), col("yearly","Each year","money")],
            "select k.number, b.name as customer, k.currency,
                    round(v.period / case k.frequency when 'quarterly' then 3 when 'yearly' then 12 else 1 end, 2) as monthly,
                    round(v.period * case k.frequency when 'quarterly' then 4 when 'yearly' then 1 else 12 end, 2) as yearly
             from contracts k join business_accounts b on b.id = k.party_id
             cross join lateral (select coalesce(sum(round(l.qty * l.unit_price, 2)), 0) as period from contract_lines l where l.contract_id = k.id) v
             where k.status = 'active' order by b.name, k.number".into(),
        ),
        "open_cases" => (
            vec![col("number","Case","text"), col("customer","Customer","text"), col("subject","Subject","text"), col("priority","Priority","text"), col("status","Status","text"), col("due_at","Due","date"), col("overdue","Late","text")],
            "select c.number, coalesce(b.name, '') as customer, c.subject, c.priority, c.status, c.due_at::date as due_at, case when c.due_at < now() then 'Late' else '' end as overdue
             from cases c left join business_accounts b on b.id = c.account_id where c.status in ('open','waiting')
             order by c.due_at".into(),
        ),
        "campaign_results" => (
            vec![col("code","Campaign","text"), col("name","Name","text"), col("members","Reached","qty"), col("responded","Responded","qty"), col("leads","Leads","qty"), col("opportunities","Opportunities","qty"), col("won","Won","money"), col("cost","Cost","money"), col("per_lead","Cost per lead","money")],
            "select c.code, c.name,
               (select count(*) from campaign_members m where m.campaign_id = c.id) as members,
               (select count(*) from campaign_members m where m.campaign_id = c.id and m.responded) as responded,
               (select count(*) from leads l where l.campaign_id = c.id) as leads,
               (select count(*) from opportunities o where o.campaign_id = c.id) as opportunities,
               (select coalesce(sum(o.amount), 0) from opportunities o where o.campaign_id = c.id and o.stage = 'won') as won,
               c.actual_cost as cost,
               round(c.actual_cost / nullif((select count(*) from leads l where l.campaign_id = c.id), 0), 2) as per_lead
             from campaigns c order by c.start_date desc nulls last, c.code".into(),
        ),
        "schedule_plan" => (
            vec![col("number","Order","text"), col("sku","Makes","text"), col("priority","Priority","qty"), col("due_date","Due","date"), col("start_date","Starts","date"), col("end_date","Ends","date"), col("late_days","Days late","qty")],
            "select m.number, i.sku, m.priority, m.due_date, m.start_date, m.end_date, case when m.end_date > m.due_date then m.end_date - m.due_date else 0 end as late_days
             from production_orders m join boms b on b.id = m.bom_id join items i on i.id = b.item_id where m.status = 'draft' order by m.start_date nulls last, m.number".into(),
        ),
        "stock_at_subcontractors" => (
            vec![col("warehouse","Held at","text"), col("vendor","Subcontractor","text"), col("sku","SKU","text"), col("name","Item","text"), col("qty","Quantity","qty"), col("value","Value","money")],
            "select w.code as warehouse, v.name as vendor, i.sku, i.name, b.qty, b.value from stock_balances b join warehouses w on w.id = b.warehouse_id join business_accounts v on v.id = w.subcontractor_id join items i on i.id = b.item_id where b.qty <> 0 order by v.name, i.sku".into(),
        ),
        "capacity_load" => (
            vec![col("date","Date","date"), col("work_center","Work center","text"), col("hours","Booked hours","qty"), col("capacity","Hours available","qty"), col("use_pct","Used %","qty")],
            "select l.date, w.code || ' ' || w.name as work_center, sum(l.hours) as hours, w.hours_per_day as capacity, round(sum(l.hours) * 100 / w.hours_per_day, 1) as use_pct
             from work_center_load l join work_centers w on w.id = l.work_center_id where l.date >= current_date group by l.date, w.code, w.name, w.hours_per_day order by l.date, w.code".into(),
        ),
        "payslips" => {
            let run = p_uuid(q, "run_id")?;
            (
                vec![col("employee","Employee","text"), col("item","Item","text"), col("amount","Amount","money")],
                format!("select * from (
                   select e.name as employee, -1 as ord, 'Of which overtime' as item, l.overtime_pay as amount, e.code from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = '{run}' and l.overtime_pay <> 0
                   union all select e.name, -1, 'Of which holiday pay', l.holiday_pay, e.code from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = '{run}' and l.holiday_pay <> 0
                   union all select e.name as employee, 0 as ord, 'Gross pay' as item, l.gross as amount, e.code from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = '{run}'
                   union all select e.name, 1, r.name, -a.amount, e.code from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join employees e on e.id = l.employee_id join payroll_rates r on r.id = a.rate_id where l.run_id = '{run}' and r.paid_by = 'employee'
                   union all select e.name, 2, 'Net pay', l.net, e.code from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = '{run}'
                   union all select e.name, 3, 'Employer paid: ' || r.name, a.amount, e.code from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join employees e on e.id = l.employee_id join payroll_rates r on r.id = a.rate_id where l.run_id = '{run}' and r.paid_by = 'employer'
                 ) x order by code, ord, item"),
            )
        }
        "payroll_summary" => {
            let start = p_date(q, "tax_year_start", crate::rti::tax_year_start(today()))?;
            (
                vec![col("code","Code","text"), col("name","Employee","text"), col("gross","Gross pay","money"), col("deductions","Deductions","money"), col("net","Net pay","money"), col("employer_cost","Employer costs","money")],
                format!("select e.code, e.name, sum(l.gross) as gross, sum(l.deductions) as deductions, sum(l.net) as net, sum(l.employer_cost) as employer_cost
                   from pay_run_lines l join pay_runs r on r.id = l.run_id join employees e on e.id = l.employee_id
                   where r.tax_year_start = '{start}' and r.status <> 'draft' group by e.code, e.name order by e.code"),
            )
        }
        "service_schedule" => (
            vec![col("starts_at","Starts","text"), col("ends_at","Ends","text"), col("technician","Technician","text"), col("number","Service order","text"), col("customer","Customer","text"), col("priority","Priority","text"), col("status","Status","text")],
            format!("select to_char(a.starts_at, 'YYYY-MM-DD HH24:MI') as starts_at, to_char(a.ends_at, 'YYYY-MM-DD HH24:MI') as ends_at, e.name as technician, o.number, b.name as customer, o.priority, a.status
             from service_appointments a join employees e on e.id = a.employee_id join service_orders o on o.id = a.order_id join business_accounts b on b.id = o.party_id
             where a.starts_at::date between '{from}' and '{to}' order by e.name, a.starts_at"),
        ),
        "deferred_schedule" => (
            vec![col("description","Description","text"), col("type","Type","text"), col("total_base","Total","money"), col("recognized","Recognised","money"), col("remaining","Still deferred","money"), col("months_left","Months left","qty")],
            "select description, case side when 'ar' then 'Revenue' else 'Cost' end as type, total_base, recognized, total_base - recognized as remaining, months - months_done as months_left from deferrals where status = 'active' order by start_date".into(),
        ),
        "p60" => {
            let start = p_date(q, "tax_year_start", crate::rti::tax_year_start(today()))?;
            (
                vec![col("code","Code","text"), col("name","Employee","text"), col("national_insurance","NI number","text"), col("tax_code","Tax code","text"), col("taxable","Taxable pay","money"), col("tax","Income tax","money"), col("employee_ni","Employee NI","money"), col("employer_ni","Employer NI","money"), col("loans","Student loans","money"), col("statutory","Statutory pay","money")],
                format!("select e.code, e.name, e.tax_reference as national_insurance, e.tax_code, sum(l.taxable_pay) as taxable, sum(l.statutory_pay) as statutory,
                     coalesce(sum((select sum(a.amount) from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = l.id and p.code like 'PAYE%')),0) as tax,
                     coalesce(sum((select sum(a.amount) from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = l.id and p.code like 'NI-EE%')),0) as employee_ni,
                     coalesce(sum((select sum(a.amount) from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = l.id and p.code like 'NI-ER%')),0) as employer_ni,
                     coalesce(sum((select sum(a.amount) from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = l.id and (p.code like 'SL-%' or p.code = 'PGL'))),0) as loans
                   from pay_run_lines l join pay_runs r on r.id = l.run_id join employees e on e.id = l.employee_id
                   where r.tax_year_start = '{start}' and r.status <> 'draft' group by e.code, e.name, e.tax_reference, e.tax_code order by e.code"),
            )
        }
        "pension_assessment" => {
            let d = p_date(q, "as_of", today())?;
            (
                vec![col("code","Code","text"), col("name","Employee","text"), col("age","Age","qty"), col("annual_pay","Annual pay","money"), col("category","Category","text"), col("in_scheme","In the pension","text"), col("action","What to do","text")],
                format!("select *, case when category = 'Eligible jobholder' and in_scheme = 'No' then 'Must be enrolled' when category = 'Entitled worker' and in_scheme = 'No' then 'May ask to join' when category = 'Non-eligible jobholder' and in_scheme = 'No' then 'May opt in' when category = 'Date of birth missing' then 'Add their date of birth' else 'No action' end as action
                   from (select e.code, e.name, extract(year from age('{d}'::date, e.date_of_birth))::int as age,
                     (case when e.pay_basis = 'salary' then e.annual_salary else e.hourly_wage * 1950 end) as annual_pay,
                     case when e.pension_member then 'Yes' else 'No' end as in_scheme,
                     case when e.date_of_birth is null then 'Date of birth missing'
                          when (case when e.pay_basis = 'salary' then e.annual_salary else e.hourly_wage * 1950 end) < 6240 then 'Entitled worker'
                          when (case when e.pay_basis = 'salary' then e.annual_salary else e.hourly_wage * 1950 end) >= 10000 and extract(year from age('{d}'::date, e.date_of_birth)) between 22 and 65 then 'Eligible jobholder'
                          else 'Non-eligible jobholder' end as category
                   from employees e where e.payroll_active and e.active) x order by code"),
            )
        }
        "tax_detail" => (
            vec![col("date","Date","date"), col("number","Document","text"), col("party","Customer or vendor","text"), col("component","Tax","text"), col("net_base","Net","money"), col("tax_base","Tax","money"), col("return_no","On return","text")],
            format!("select l.date, coalesce(i.number, x.number, k.number) as number, coalesce(b.name, case when k.id is not null then 'Bank transaction' else 'Expense claim' end) as party, coalesce(l.component, 'No tax') as component, l.net_base, l.tax_base, r.number as return_no
             from invoice_tax_lines l left join invoices i on i.id = l.invoice_id left join business_accounts b on b.id = i.party_id left join expense_claims x on x.id = l.expense_claim_id left join cash_txns k on k.id = l.cash_txn_id left join tax_returns r on r.id = l.return_id
             where l.date between '{from}' and '{to}' and not l.held order by l.date, 2"),
        ),
        "asset_register" => (
            vec![col("code","Code","text"), col("name","Asset","text"), col("class","Class","text"), col("acquired_on","Acquired","date"), col("cost","Cost","money"), col("accumulated","Depreciation","money"), col("book_value","Book value","money"), col("status","Status","text")],
            "select a.code, a.name, k.name as class, a.acquired_on, a.cost, a.accumulated, a.cost - a.accumulated as book_value, a.status from assets a join asset_classes k on k.id = a.class_id order by a.code".into(),
        ),
        _ => return Err(AppError::NotFound),
    };
    Ok(json!({"columns": cols, "rows": rows(c, &sql).await?}))
}

/// What came in and went out under one lot or serial number.
async fn lot_trace(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let lot = q.get("lot").cloned().unwrap_or_default();
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (
           select m.date, i.sku, i.name, w.code as warehouse, l.bin, l.lot, l.qty, m.source,
             coalesce((select number from shipments x where x.id = m.source_id), (select number from receipts x where x.id = m.source_id), (select number from stock_docs x where x.id = m.source_id),
                      (select number from production_orders x where x.id = m.source_id), (select number from customer_returns x where x.id = m.source_id), (select number from vendor_returns x where x.id = m.source_id),
                      (select number from service_orders x where x.id = m.source_id)) as number
           from stock_move_lots l join stock_moves m on m.id = l.move_id join items i on i.id = m.item_id join warehouses w on w.id = m.warehouse_id
           where l.lot = $1 order by m.created_at) x",
    )
    .bind(lot)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("date","Date","date"), col("sku","SKU","text"), col("name","Item","text"), col("warehouse","Warehouse","text"), col("bin","Bin","text"), col("lot","Lot or serial","text"), col("qty","Quantity","qty"), col("source","Document type","text"), col("number","Document","text")], "rows": rows}))
}

/// What is due to HMRC each tax month, after reclaims and the Employment Allowance.
async fn p32(c: &mut PgConnection, q: &Q) -> Result<Value> {
    let start = p_date(q, "tax_year_start", crate::rti::tax_year_start(today()))?;
    let t = sqlx::query("select small_employer, employment_allowance, cis_against_paye from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    let offsets_cis: bool = t.get("cis_against_paye");
    let pct = crate::rti::recovery_percent(t.get("small_employer")) / Decimal::ONE_HUNDRED;
    // GOV.UK: the Employment Allowance is 10,500 for 2026 to 2027, set against employer NI until used up.
    let mut allowance_left = if t.get::<bool, _>("employment_allowance") { Decimal::from(10500) } else { Decimal::ZERO };
    let mut out = vec![];
    let mut grand = Decimal::ZERO;
    for month in 1..=12 {
        let end = crate::rti::month_end_for(start, month);
        let first = crate::rti::month_end_for(start, month - 1).succ_opt().expect("valid");
        let row = sqlx::query(
            "select coalesce(sum(a.amount) filter (where p.code like 'PAYE%'), 0)::numeric as tax,
                    coalesce(sum(a.amount) filter (where p.code like 'NI-EE%'), 0)::numeric as ee,
                    coalesce(sum(a.amount) filter (where p.code like 'NI-ER%'), 0)::numeric as er,
                    coalesce(sum(a.amount) filter (where p.code like 'SL-%' or p.code = 'PGL'), 0)::numeric as loans
             from pay_run_amounts a join payroll_rates p on p.id = a.rate_id join pay_run_lines l on l.id = a.line_id join pay_runs r on r.id = l.run_id
             where r.tax_year_start = $1 and r.status <> 'draft' and r.pay_date between $2 and $3",
        )
        .bind(start)
        .bind(first)
        .bind(end)
        .fetch_one(&mut *c)
        .await?;
        let stat: Decimal = sqlx::query_scalar(
            "select coalesce(sum(s.amount), 0)::numeric from pay_run_statutory s join statutory_rates k on k.kind = s.kind join pay_run_lines l on l.id = s.line_id join pay_runs r on r.id = l.run_id
             where k.recoverable and r.tax_year_start = $1 and r.status <> 'draft' and r.pay_date between $2 and $3",
        )
        .bind(start)
        .bind(first)
        .bind(end)
        .fetch_one(&mut *c)
        .await?;
        let (tax, ee, er, loans): (Decimal, Decimal, Decimal, Decimal) = (row.get("tax"), row.get("ee"), row.get("er"), row.get("loans"));
        let levy: Decimal = sqlx::query_scalar("select coalesce(sum(levy_amount), 0)::numeric from pay_runs where tax_year_start = $1 and status <> 'draft' and pay_date between $2 and $3").bind(start).bind(first).bind(end).fetch_one(&mut *c).await?;
        let used = allowance_left.min(er);
        allowance_left -= used;
        let reclaimed = crate::calc::round_dp(stat * pct, 2);
        // What customers held back under CIS in the month comes off, for a limited company that claims it this way.
        let cis: Decimal = if offsets_cis { sqlx::query_scalar("select coalesce(sum(base), 0)::numeric from invoice_adjustments where kind = 'cis_suffered' and date between $1 and $2").bind(first).bind(end).fetch_one(&mut *c).await? } else { Decimal::ZERO };
        let due = tax + ee + er + loans + levy - reclaimed - used - cis;
        grand += due;
        out.push(json!({"month": month, "due_by": format!("{}", crate::rti::month_end_for(start, month) + chrono::Duration::days(17)), "levy": n(levy), "tax": n(tax), "employee_ni": n(ee), "employer_ni": n(er), "loans": n(loans), "reclaimed": n(reclaimed), "allowance": n(used), "cis": n(cis), "due": n(due)}));
    }
    out.push(json!({"due_by": "Total", "due": n(grand), "_style": "total"}));
    Ok(json!({"columns": [col("month","Tax month","qty"), col("due_by","Pay by, electronically","text"), col("tax","Income tax","money"), col("employee_ni","Employee NI","money"), col("employer_ni","Employer NI","money"), col("loans","Student loans","money"), col("levy","Apprenticeship Levy","money"), col("reclaimed","Reclaimed","money"), col("allowance","Employment Allowance","money"), col("cis","CIS held back by customers","money"), col("due","Due","money")], "rows": out}))
}

/// Thirteen weeks of money in and out, from what customers and vendors are due to pay and be paid.
async fn cash_forecast(c: &mut PgConnection) -> Result<Value> {
    let today = today();
    let mut bal: Decimal = sqlx::query_scalar("select coalesce(sum(l.debit - l.credit),0)::numeric from journal_lines l join journals j on j.id = l.journal_id where j.status <> 'draft' and j.date <= current_date and l.account_id in (select account_id from bank_accounts)").fetch_one(&mut *c).await?;
    let mut out = vec![json!({"week": "Cash now", "closing": n(bal), "_style": "total"})];
    for w in 0..13 {
        let from = today + chrono::Duration::days(w * 7);
        let to = from + chrono::Duration::days(6);
        // The first week carries everything already overdue.
        let floor = if w == 0 { NaiveDate::from_ymd_opt(1900, 1, 1).expect("valid") } else { from };
        let row = sqlx::query(
            "select coalesce(sum(open_base) filter (where side = 'ar'),0)::numeric as money_in, coalesce(sum(open_base) filter (where side = 'ap'),0)::numeric as money_out
             from invoices where status = 'released' and doc_type = 'invoice' and open_balance > 0 and coalesce(due_date, date) between $1 and $2",
        )
        .bind(floor)
        .bind(to)
        .fetch_one(&mut *c)
        .await?;
        let (i, o): (Decimal, Decimal) = (row.get("money_in"), row.get("money_out"));
        bal += i - o;
        out.push(json!({"week": from.to_string(), "money_in": n(i), "money_out": n(o), "closing": n(bal)}));
    }
    Ok(json!({"columns": [col("week","Week starting","text"), col("money_in","Due from customers","money"), col("money_out","Due to vendors","money"), col("closing","Cash at end of week","money")], "rows": out}))
}

pub async fn build(c: &mut PgConnection, name: &str, q: &Q) -> Result<Value> {
    match name {
        "cash_forecast" => cash_forecast(c).await,
        "p32" => p32(c, q).await,
        "lot_trace" => lot_trace(c, q).await,
        "rfq_comparison" => rfq_comparison(c, q).await,
        "cis_return" => cis_return(c, q).await,
        "cis_suffered" => cis_suffered(c, q).await,
        "ledger_trial_balance" => crate::books::ledger_trial_balance(c, p_uuid(q, "ledger_id")?, p_date(q, "as_of", today())?).await,
        "asset_book_register" => crate::books::book_register(c, p_uuid(q, "book_id")?, p_date(q, "as_of", today())?).await,
        "branch_balances" => crate::books::branch_balances(c, p_date(q, "as_of", today())?).await,
        "bom_costs" => crate::planning::bom_costs(c).await,
        "where_used" => crate::planning::where_used(c, p_uuid(q, "item_id")?).await,
        "capable_to_promise" => {
            let qty = q.get("qty").and_then(|s| s.trim().parse::<Decimal>().ok()).unwrap_or(Decimal::ONE);
            crate::promise::capable_to_promise(c, p_uuid(q, "item_id")?, qty, p_date(q, "from", today())?).await
        }
        "master_schedule" => {
            let months = q.get("months").and_then(|m| m.parse().ok()).filter(|m| (1..=36).contains(m)).unwrap_or(6);
            crate::planning::master_schedule(c, p_date(q, "from", today())?, months).await
        }
        "possible_duplicates" => {
            let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select to_jsonb(x) from ({}) x", crate::tidy::DUPLICATES_SQL))).fetch_all(&mut *c).await?;
            Ok(json!({"columns": [col("kind","What","text"), col("matched_on","Why","text"), col("match","Looks like","text"), col("records","Records","qty")], "rows": rows}))
        }
        "by_reason" => {
            let (from, to) = (p_date(q, "from", year_start())?, p_date(q, "to", today())?);
            let rows: Vec<Value> = sqlx::query_scalar(
                "select to_jsonb(x) from (
                   select r.code, r.name, r.applies_to, count(distinct d.id) as documents, coalesce(sum(abs(m.value)), 0) as value
                   from reason_codes r join stock_docs d on d.reason_code_id = r.id and d.status = 'released' and d.date between $1 and $2 left join stock_moves m on m.source = 'stock_docs' and m.source_id = d.id group by r.code, r.name, r.applies_to
                   union all select r.code, r.name, r.applies_to, count(*), coalesce(sum(a.base), 0) from reason_codes r join invoice_adjustments a on a.reason_code_id = r.id and a.date between $1 and $2 group by r.code, r.name, r.applies_to
                   union all select r.code, r.name, r.applies_to, count(*), coalesce(sum(i.total_base), 0) from reason_codes r join invoices i on i.reason_code_id = r.id and i.doc_type = 'credit' and i.status <> 'draft' and i.date between $1 and $2 group by r.code, r.name, r.applies_to
                   order by 1) x",
            )
            .bind(from)
            .bind(to)
            .fetch_all(&mut *c)
            .await?;
            Ok(json!({"columns": [col("code","Code","text"), col("name","Reason","text"), col("applies_to","Used for","text"), col("documents","Documents","qty"), col("value","Value","money")], "rows": rows}))
        }
        "holiday_balances" => {
            let rows = crate::people::holiday_rows(c, p_date(q, "as_of", today())?, None).await?;
            Ok(json!({"columns": [col("code","Code","text"), col("name","Employee","text"), col("unit","In","text"), col("earned","Earned this year","qty"), col("adjusted","Adjusted","qty"), col("taken","Taken","qty"), col("booked","Booked","qty"), col("left","Left","qty")], "rows": rows}))
        }
        "machine_utilisation" => machine_utilisation(c, q).await,
        "trial_balance" => trial_balance(c, q).await,
        "income_statement" => income_statement(c, q).await,
        "balance_sheet" => balance_sheet(c, q).await,
        "cash_flow" => cash_flow(c, q).await,
        "general_ledger" => general_ledger(c, q).await,
        "budget_vs_actual" => budget_vs_actual(c, q).await,
        "tax_summary" => tax_summary(c, q).await,
        "ar_aging" => aging(c, q, "ar").await,
        "ap_aging" => aging(c, q, "ap").await,
        "received_not_billed" => received_not_billed(c, q).await,
        "orders_due" => orders_due(c, q, true).await,
        "purchases_due" => orders_due(c, q, false).await,
        "customer_statement" => customer_statement(c, q).await,
        "vendor_statement_check" => vendor_statement_check(c, q).await,
        "bank_reconciliation" => bank_reconciliation(c, q).await,
        o => simple(c, o, q).await,
    }
}

fn report_meta(name: &str) -> Result<&'static meta::Report> {
    meta::REPORTS.iter().find(|r| r.name == name).ok_or(AppError::NotFound)
}

/// A report that can be cut by branch is always cut, for someone limited to some.
fn for_their_branches(ctx: &Ctx, report: &str, mut q: Q) -> Result<Q> {
    if ctx.branches.is_empty() || report != "income_statement" {
        return Ok(q);
    }
    match q.get("branch_id").and_then(|s| Uuid::parse_str(s).ok()) {
        Some(b) if ctx.branches.contains(&b) => Ok(q),
        Some(_) => Err(AppError::Forbidden("That is not one of your branches.".into())),
        None if ctx.branches.len() == 1 => {
            q.insert("branch_id".to_string(), ctx.branches[0].to_string());
            Ok(q)
        }
        None => Err(AppError::Rule("Choose which of your branches to report on.".into())),
    }
}

pub async fn run(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<Q>) -> Result<Json<Value>> {
    let m = report_meta(&name)?;
    if !ctx.can_report(m.name, m.module) {
        return Err(AppError::Forbidden("Your role does not allow this report.".into()));
    }
    let q = for_their_branches(&ctx, m.name, q)?;
    let mut tx = ctx.begin(&st).await?;
    let out = build(&mut tx, &name, &q).await?;
    tx.commit().await?;
    Ok(Json(out))
}

pub async fn export_pdf(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<Q>) -> Result<Response> {
    let m = report_meta(&name)?;
    if !ctx.can_report(m.name, m.module) {
        return Err(AppError::Forbidden("Your role does not allow this report.".into()));
    }
    let q = for_their_branches(&ctx, m.name, q)?;
    let mut tx = ctx.begin(&st).await?;
    let out = build(&mut tx, &name, &q).await?;
    let table = crate::data_io::Table {
        columns: out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), c["kind"].as_str().unwrap_or("text").to_string())).collect(),
        rows: out["rows"].as_array().cloned().unwrap_or_default(),
    };
    let day = |k: &str| q.get(k).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).map(crate::documents::fmt_date);
    let period = match (day("from"), day("to"), day("as_of")) {
        (Some(a), Some(b), _) => Some(format!("{a} to {b}")),
        (_, _, Some(d)) => Some(format!("As of {d}")),
        _ => None,
    };
    let bytes = crate::documents::report_pdf(&mut tx, ctx.tenant_id, m.title, period, &table).await?;
    tx.commit().await?;
    Ok(axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, "application/pdf".to_string()), (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}.pdf\""))], bytes)))
}

pub async fn export_xlsx(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<Q>) -> Result<Response> {
    let m = report_meta(&name)?;
    if !ctx.can_report(m.name, m.module) {
        return Err(AppError::Forbidden("Your role does not allow this report.".into()));
    }
    let q = for_their_branches(&ctx, m.name, q)?;
    let mut tx = ctx.begin(&st).await?;
    let out = build(&mut tx, &name, &q).await?;
    tx.commit().await?;
    let table = crate::data_io::Table {
        columns: out["columns"].as_array().into_iter().flatten().map(|c| (c["key"].as_str().unwrap_or("").to_string(), c["label"].as_str().unwrap_or("").to_string(), c["kind"].as_str().unwrap_or("text").to_string())).collect(),
        rows: out["rows"].as_array().cloned().unwrap_or_default(),
    };
    let bytes = crate::data_io::to_xlsx(&table)?;
    Ok(axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string()), (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}.xlsx\""))], bytes)))
}

pub async fn export(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<Q>) -> Result<Response> {
    let m = report_meta(&name)?;
    if !ctx.can_report(m.name, m.module) {
        return Err(AppError::Forbidden("Your role does not allow this report.".into()));
    }
    let q = for_their_branches(&ctx, m.name, q)?;
    let mut tx = ctx.begin(&st).await?;
    let out = build(&mut tx, &name, &q).await?;
    tx.commit().await?;
    let cols = out["columns"].as_array().cloned().unwrap_or_default();
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(cols.iter().map(|c| c["label"].as_str().unwrap_or(""))).map_err(anyhow::Error::from)?;
    for r in out["rows"].as_array().cloned().unwrap_or_default() {
        w.write_record(cols.iter().map(|c| match &r[c["key"].as_str().unwrap_or("")] {
            Value::Null => String::new(),
            Value::String(s) => csv_safe(s),
            o => o.to_string(),
        }))
        .map_err(anyhow::Error::from)?;
    }
    let body = w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?;
    Ok(csv_response(&name, body))
}

/// The home screen. Only shows what the caller's role can read.
pub async fn dashboard(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    let mut tx = ctx.begin(&st).await?;
    let mut tiles = vec![];
    let scalar = |sql: &'static str| sqlx::query_scalar::<_, Decimal>(sql);
    if ctx.can("gl.read") {
        let cash = scalar("select coalesce(sum(l.debit - l.credit),0) from journal_lines l join journals j on j.id = l.journal_id where j.status <> 'draft' and l.account_id in (select account_id from bank_accounts)").fetch_one(&mut *tx).await?;
        tiles.push(json!({"label": "Cash at bank", "value": n(cash), "kind": "money", "link": "cash_txns"}));
    }
    // What someone's role hides on the documents themselves is not given away in a total.
    let owed_shown = ctx.can("ar.read") && !ctx.field_hidden("ar_invoices", "open_balance");
    if owed_shown {
        let ar = scalar("select coalesce(sum(case doc_type when 'credit' then -open_base else open_base end),0) from invoices where side='ar' and status='released'").fetch_one(&mut *tx).await?;
        let over = scalar("select coalesce(sum(open_base),0) from invoices where side='ar' and status='released' and doc_type='invoice' and due_date < current_date").fetch_one(&mut *tx).await?;
        tiles.push(json!({"label": "Owed by customers", "value": n(ar), "kind": "money", "link": "ar_invoices"}));
        tiles.push(json!({"label": "Overdue", "value": n(over), "kind": "money", "link": "ar_invoices", "alert": over > Decimal::ZERO}));
    }
    if ctx.can("ap.read") && !ctx.field_hidden("ap_bills", "open_balance") {
        let ap = scalar("select coalesce(sum(case doc_type when 'credit' then -open_base else open_base end),0) from invoices where side='ap' and status='released'").fetch_one(&mut *tx).await?;
        tiles.push(json!({"label": "Owed to vendors", "value": n(ap), "kind": "money", "link": "ap_bills"}));
    }
    if ctx.can("inventory.read") {
        let v = scalar("select coalesce(sum(value),0) from stock_balances").fetch_one(&mut *tx).await?;
        tiles.push(json!({"label": "Stock value", "value": n(v), "kind": "money", "link": "items"}));
    }
    if ctx.can("sales.read") && !ctx.field_hidden("sales_orders", "total") {
        let v = scalar(
            // An order has no rate of its own, so one in another currency is taken at the latest.
            "select coalesce(sum(round(o.total * case when o.currency = t.base_currency then 1 else (select x.rate from exchange_rates x where x.currency = o.currency and x.rate_date <= current_date order by x.rate_date desc limit 1) end, app_base_dp())), 0)
             from sales_orders o join tenants t on t.id = app_tenant() where o.status = 'open'",
        ).fetch_one(&mut *tx).await?;
        let left_out: i64 = sqlx::query_scalar(
            "select count(*) from sales_orders o join tenants t on t.id = app_tenant() where o.status = 'open' and o.currency <> t.base_currency
               and not exists (select 1 from exchange_rates x where x.currency = o.currency and x.rate_date <= current_date)",
        ).fetch_one(&mut *tx).await?;
        let note = (left_out > 0).then(|| format!("{left_out} more with no exchange rate"));
        tiles.push(json!({"label": "Open sales orders", "value": n(v), "kind": "money", "link": "sales_orders", "note": note}));
    }
    if ctx.can("approvals.read") {
        let v: i64 = sqlx::query_scalar("select count(*) from approval_requests where status = 'pending'").fetch_one(&mut *tx).await?;
        if v > 0 {
            tiles.push(json!({"label": "Waiting for approval", "value": v, "kind": "count", "link": "approval_requests"}));
        }
    }
    let mut chart = Value::Null;
    if ctx.can("gl.read") {
        let rows: Vec<Value> = sqlx::query_scalar(
            // One pass over the year's lines, by month: asking month by month read the whole ledger twenty-four times.
            "with months as (select generate_series(date_trunc('month', current_date) - interval '11 months', date_trunc('month', current_date), interval '1 month')::date as m),
             sums as (
               select date_trunc('month', j.date)::date as m,
                 sum(l.credit - l.debit) filter (where a.type = 'income' and a.section = 'Revenue') as revenue,
                 sum(l.debit - l.credit) filter (where a.type = 'expense') as expenses
               from journal_lines l join journals j on j.id = l.journal_id join accounts a on a.id = l.account_id
               where j.status <> 'draft' and j.date >= date_trunc('month', current_date) - interval '11 months' and j.date < date_trunc('month', current_date) + interval '1 month'
               group by 1)
             select jsonb_build_object('month', to_char(months.m,'YYYY-MM'), 'revenue', coalesce(sums.revenue, 0), 'expenses', coalesce(sums.expenses, 0))
             from months left join sums on sums.m = months.m order by months.m",
        )
        .fetch_all(&mut *tx)
        .await?;
        chart = Value::Array(rows);
    }
    let mut overdue: Vec<Value> = vec![];
    if owed_shown {
        overdue = sqlx::query_scalar(
            "select jsonb_build_object('id', i.id, 'number', i.number, 'customer', b.name, 'due', i.due_date, 'open', i.open_balance, 'currency', i.currency)
             from invoices i join business_accounts b on b.id = i.party_id
             where i.side='ar' and i.status='released' and i.doc_type='invoice' and i.open_balance > 0 and i.due_date < current_date order by i.due_date limit 8",
        )
        .fetch_all(&mut *tx)
        .await?;
    }
    let mut activities: Vec<Value> = vec![];
    if ctx.can("crm.read") {
        activities = sqlx::query_scalar("select jsonb_build_object('id', id, 'subject', subject, 'type', type, 'due', due_date) from activities where not done order by due_date nulls last limit 6").fetch_all(&mut *tx).await?;
    }
    let layout: Option<Value> = sqlx::query_scalar(
        "select coalesce((select widgets from dashboard_layouts where user_id = $1), (select l.widgets from role_layouts l join memberships m on m.role_id = l.role_id where m.user_id = $1))",
    )
    .bind(ctx.user_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"tiles": tiles, "chart": chart, "overdue": overdue, "activities": activities, "layout": layout})))
}

fn check_widgets(widgets: &[String]) -> Result<()> {
    if widgets.len() > 30 {
        return crate::error::rule("That is more panels than a home screen can hold.");
    }
    for w in widgets {
        let known = matches!(w.as_str(), "tiles" | "chart" | "overdue" | "activities") || w.strip_prefix("report:").is_some_and(|id| Uuid::parse_str(id).is_ok());
        if !known {
            return crate::error::rule(format!("{w} is not a panel."));
        }
    }
    Ok(())
}

/// Each person arranges their own home screen. Only known panels and saved reports are kept.
pub async fn save_layout(ctx: Ctx, State(st): State<AppState>, Json(widgets): Json<Vec<String>>) -> Result<Json<Value>> {
    check_widgets(&widgets)?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("insert into dashboard_layouts (user_id, widgets) values ($1,$2) on conflict (tenant_id, user_id) do update set widgets = $2").bind(ctx.user_id).bind(json!(widgets)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"layout": widgets})))
}

#[derive(serde::Deserialize)]
pub struct RoleLayout {
    pub role_id: Uuid,
    pub widgets: Vec<String>,
}

/// What everyone in a role sees until they arrange their own.
pub async fn save_role_layout(ctx: Ctx, State(st): State<AppState>, Json(b): Json<RoleLayout>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    check_widgets(&b.widgets)?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("insert into role_layouts (role_id, widgets) values ($1,$2) on conflict (tenant_id, role_id) do update set widgets = $2").bind(b.role_id).bind(json!(b.widgets)).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "roles", Some(b.role_id), "home screen", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod comparing {
    use super::compare_period;
    use chrono::NaiveDate;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn both(kind: &str, from: &str, to: &str) -> (String, String) {
        let (a, b) = compare_period(kind, d(from), d(to)).unwrap();
        (a.to_string(), b.to_string())
    }

    #[test]
    fn last_year_keeps_month_ends_at_month_ends() {
        let ly = "same_period_last_year";
        assert_eq!(both(ly, "2026-04-01", "2027-03-31"), ("2025-04-01".into(), "2026-03-31".into()));
        // A leap February compares with the whole of the February before, and the other way round.
        assert_eq!(both(ly, "2028-02-01", "2028-02-29"), ("2027-02-01".into(), "2027-02-28".into()));
        assert_eq!(both(ly, "2029-02-01", "2029-02-28"), ("2028-02-01".into(), "2028-02-29".into()));
        // A date that is not a month end moves as it is.
        assert_eq!(both(ly, "2026-03-10", "2026-11-14"), ("2025-03-10".into(), "2025-11-14".into()));
    }

    #[test]
    fn previous_period_is_whole_months_or_the_same_days() {
        let pp = "previous_period";
        assert_eq!(both(pp, "2026-03-01", "2026-03-31"), ("2026-02-01".into(), "2026-02-28".into()));
        // A quarter: the three months before.
        assert_eq!(both(pp, "2026-04-01", "2026-06-30"), ("2026-01-01".into(), "2026-03-31".into()));
        // Across a year end.
        assert_eq!(both(pp, "2026-01-01", "2026-12-31"), ("2025-01-01".into(), "2025-12-31".into()));
        // Ten days, 10th to 19th: the ten before, 31 Dec to 9 Jan.
        assert_eq!(both(pp, "2026-01-10", "2026-01-19"), ("2025-12-31".into(), "2026-01-09".into()));
        // The year so far is not whole months, so it is the same number of days, 1 Apr to 14 Nov being 228.
        assert_eq!(both(pp, "2026-04-01", "2026-11-14"), ("2025-08-16".into(), "2026-03-31".into()));
        assert!(compare_period("", d("2026-01-01"), d("2026-01-31")).is_none());
    }
}
