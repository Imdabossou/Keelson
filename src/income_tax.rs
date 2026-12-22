//! Making Tax Digital for Income Tax, for a sole trader's business. Each quarter it sends HMRC the income and
//! expenses so far this tax year, from 6 April, in HMRC's categories; each update replaces the one before.
//! Built from HMRC's published API definitions (Self Employment Business 5.0, Business Details 2.0, Obligations 3.0,
//! Individual Calculations 8.0), and tried against a stand-in, not HMRC itself.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use crate::hmrc::{access_token, base, with_client, with_headers_for};
use axum::Json;
use axum::extract::{Query, State};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use uuid::Uuid;

const SE_ACCEPT: &str = "application/vnd.hmrc.5.0+json";
const DETAILS_ACCEPT: &str = "application/vnd.hmrc.2.0+json";
const OBLIGATIONS_ACCEPT: &str = "application/vnd.hmrc.3.0+json";
const CALC_ACCEPT: &str = "application/vnd.hmrc.8.0+json";

/// Under this turnover a business may send its expenses as one figure (GOV.UK, quarterly updates).
pub const CONSOLIDATED_LIMIT: i64 = 90_000;

/// HMRC's expense categories, in the order of the self-employment pages of the tax return:
/// the name kept on an account, HMRC's name for it, and what it covers.
pub const EXPENSES: &[(&str, &str, &str)] = &[
    ("cost_of_goods", "costOfGoods", "Cost of goods bought for resale or used"),
    ("subcontractors", "paymentsToSubcontractors", "Payments to subcontractors"),
    ("wages_and_staff", "wagesAndStaffCosts", "Wages, salaries and other staff costs"),
    ("car_van_and_travel", "carVanTravelExpenses", "Car, van and travel expenses"),
    ("premises", "premisesRunningCosts", "Rent, rates, power and insurance"),
    ("repairs_and_maintenance", "maintenanceCosts", "Repairs and maintenance"),
    ("office_and_admin", "adminCosts", "Phone, stationery and other office costs"),
    ("entertainment", "businessEntertainmentCosts", "Business entertainment"),
    ("advertising", "advertisingCosts", "Advertising"),
    ("loan_interest", "interestOnBankOtherLoans", "Interest on bank and other loans"),
    ("bank_and_finance_charges", "financeCharges", "Bank, credit card and other financial charges"),
    ("bad_debts", "irrecoverableDebts", "Debts written off"),
    ("professional_fees", "professionalFees", "Accountancy, legal and other professional fees"),
    ("depreciation", "depreciation", "Depreciation, and gains or losses on selling assets"),
    ("other_expenses", "otherExpenses", "Other business expenses"),
];

pub fn label(category: &str) -> &'static str {
    match category {
        "turnover" => "Turnover",
        "other_income" => "Other business income",
        "not_reported" => "Left out: not trading income or expense",
        c => EXPENSES.iter().find(|(k, _, _)| *k == c).map(|(_, _, l)| *l).unwrap_or("Other business expenses"),
    }
}

fn money(d: Decimal) -> Value {
    Value::Number(serde_json::Number::from_str(&format!("{:.2}", d.round_dp(2))).unwrap_or_else(|_| 0.into()))
}

/// What one update adds up to, from the books.
#[derive(Debug, Default, PartialEq)]
pub struct Figures {
    pub turnover: Decimal,
    pub other: Decimal,
    /// Category to (amount, disallowable, account codes).
    pub expenses: BTreeMap<String, (Decimal, Decimal, Vec<String>)>,
    pub left_out: (Decimal, Vec<String>),
    pub turnover_accounts: Vec<String>,
    pub other_accounts: Vec<String>,
}

impl Figures {
    pub fn total_expenses(&self) -> Decimal {
        self.expenses.values().map(|x| x.0).sum()
    }
    pub fn total_disallowable(&self) -> Decimal {
        self.expenses.values().map(|x| x.1).sum()
    }
    pub fn profit(&self) -> Decimal {
        self.turnover + self.other - self.total_expenses() + self.total_disallowable()
    }
}

/// Adds up each income and expense account's movement between two dates into HMRC's categories.
/// Journals still in draft are left out, as they are from every report.
pub async fn figures(c: &mut PgConnection, from: chrono::NaiveDate, to: chrono::NaiveDate) -> Result<Figures> {
    let rows = sqlx::query(
        "select a.code, a.type, coalesce(a.income_tax_category, income_tax_guess(a.type, a.section, a.name)) as cat,
                a.income_tax_disallowable as pct, sum(l.debit - l.credit) as v
         from journal_lines l join journals j on j.id = l.journal_id join accounts a on a.id = l.account_id
         where j.status <> 'draft' and j.date between $1 and $2 and a.type in ('income', 'expense')
         group by a.code, a.type, cat, pct having sum(l.debit - l.credit) <> 0 order by a.code",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *c)
    .await?;
    let mut f = Figures::default();
    for r in rows {
        let (code, kind, cat, pct, v): (String, String, String, Decimal, Decimal) = (r.get("code"), r.get("type"), r.get("cat"), r.get("pct"), r.get("v"));
        match cat.as_str() {
            "not_reported" => {
                f.left_out.0 += if kind == "income" { -v } else { v };
                f.left_out.1.push(code);
            }
            "turnover" => {
                f.turnover += -v;
                f.turnover_accounts.push(code);
            }
            "other_income" => {
                f.other += -v;
                f.other_accounts.push(code);
            }
            exp => {
                let e = f.expenses.entry(exp.to_string()).or_default();
                e.0 += v;
                e.1 += (v * pct / Decimal::from(100)).round_dp(2);
                e.2.push(code);
            }
        }
    }
    f.turnover = f.turnover.round_dp(2);
    f.other = f.other.round_dp(2);
    // HMRC takes no income below nothing: other income that came to a loss, such as exchange losses, is an expense.
    if f.other < Decimal::ZERO {
        let e = f.expenses.entry("other_expenses".into()).or_default();
        e.0 += -f.other;
        e.2.append(&mut f.other_accounts);
        f.other = Decimal::ZERO;
    }
    for e in f.expenses.values_mut() {
        e.0 = e.0.round_dp(2);
    }
    Ok(f)
}

/// The body HMRC's cumulative period summary takes. Every category is sent, at nothing if need be,
/// as HMRC asks for values for income and expenses even when they are zero.
pub fn body(f: &Figures, from: chrono::NaiveDate, to: chrono::NaiveDate, consolidated: bool) -> Value {
    let mut out = json!({
        "periodDates": {"periodStartDate": from.to_string(), "periodEndDate": to.to_string()},
        "periodIncome": {"turnover": money(f.turnover), "other": money(f.other)},
    });
    if consolidated {
        out["periodExpenses"] = json!({"consolidatedExpenses": money(f.total_expenses() - f.total_disallowable())});
    } else {
        let (mut exp, mut dis) = (Map::new(), Map::new());
        for (k, hmrc, _) in EXPENSES {
            let (a, d) = f.expenses.get(*k).map(|x| (x.0, x.1)).unwrap_or_default();
            exp.insert((*hmrc).to_string(), money(a));
            dis.insert(format!("{hmrc}Disallowable"), money(d));
        }
        out["periodExpenses"] = Value::Object(exp);
        out["periodDisallowableExpenses"] = Value::Object(dis);
    }
    out
}

/// HMRC's standard quarters end on 5 July, 5 October, 5 January and 5 April, and an update must end on one.
pub fn is_quarter_end(d: chrono::NaiveDate) -> bool {
    use chrono::Datelike;
    d.day() == 5 && matches!(d.month(), 1 | 4 | 7 | 10)
}

/// Works out an update from the books. Only a draft changes.
pub async fn calculate(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let row = sqlx::query("select status, period_start, period_end, consolidated from income_tax_updates where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if row.get::<String, _>("status") != "draft" {
        return rule("Only a draft update can be worked out again.");
    }
    let (from, to, consolidated): (chrono::NaiveDate, chrono::NaiveDate, bool) = (row.get("period_start"), row.get("period_end"), row.get("consolidated"));
    if !is_quarter_end(to) {
        return rule("An update ends on the last day of a quarter: 5 July, 5 October, 5 January or 5 April.");
    }
    let f = figures(c, from, to).await?;
    if f.turnover < Decimal::ZERO {
        return rule("Turnover so far this tax year comes to less than nothing. Check the accounts counted as turnover in the chart of accounts.");
    }
    if consolidated && f.turnover > Decimal::from(CONSOLIDATED_LIMIT) {
        return rule(format!("Turnover so far is over £{CONSOLIDATED_LIMIT}, so HMRC needs each kind of expense. Untick Expenses as one figure."));
    }
    sqlx::query("delete from income_tax_update_lines where update_id = $1").bind(id).execute(&mut *c).await?;
    let mut lines: Vec<(&str, Decimal, Decimal, String)> = vec![("turnover", f.turnover, Decimal::ZERO, f.turnover_accounts.join(", ")), ("other_income", f.other, Decimal::ZERO, f.other_accounts.join(", "))];
    for (k, _, _) in EXPENSES {
        if let Some((a, d, codes)) = f.expenses.get(*k) {
            lines.push((k, *a, *d, codes.join(", ")));
        }
    }
    if !f.left_out.1.is_empty() {
        lines.push(("not_reported", f.left_out.0.round_dp(2), Decimal::ZERO, f.left_out.1.join(", ")));
    }
    for (n, (cat, amount, dis, codes)) in lines.into_iter().enumerate() {
        sqlx::query("insert into income_tax_update_lines (update_id, line_no, category, label, amount, disallowable, accounts) values ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id)
            .bind(n as i32 + 1)
            .bind(cat)
            .bind(label(cat))
            .bind(amount)
            .bind(dis)
            .bind(codes)
            .execute(&mut *c)
            .await?;
    }
    sqlx::query("update income_tax_updates set turnover = $2, other_income = $3, expenses = $4, disallowable = $5, profit = $6, figures = $7, version = version + 1 where id = $1")
        .bind(id)
        .bind(f.turnover)
        .bind(f.other)
        .bind(f.total_expenses())
        .bind(f.total_disallowable())
        .bind(f.profit())
        .bind(body(&f, from, to, consolidated))
        .execute(&mut *c)
        .await?;
    Ok(())
}

async fn taxpayer(ctx: &Ctx, st: &AppState) -> Result<(String, String)> {
    let mut tx = ctx.begin(st).await?;
    let row = sqlx::query("select nino, itsa_business_id from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let nino: Option<String> = row.get("nino");
    let business: Option<String> = row.get("itsa_business_id");
    match (nino, business) {
        (Some(n), Some(b)) => Ok((n, b)),
        (None, _) => rule("Enter the owner's National Insurance number under Settings, Tax filing, first."),
        (_, None) => rule("Choose the business HMRC knows this as under Settings, Tax filing, first."),
    }
}

/// HMRC's answer to a refusal, as one sentence a person can act on.
fn refusal(answer: &Value) -> String {
    let mut parts: Vec<String> = vec![];
    if let Some(m) = answer["message"].as_str() {
        parts.push(m.trim_end_matches('.').to_string());
    }
    if let Some(list) = answer["errors"].as_array() {
        parts.extend(list.iter().filter_map(|e| e["message"].as_str()).map(|m| m.trim_end_matches('.').to_string()));
    }
    if parts.is_empty() { "no reason given".into() } else { parts.join("; ") }
}

fn scope_hint(code: reqwest::StatusCode) -> &'static str {
    if code == reqwest::StatusCode::UNAUTHORIZED || code == reqwest::StatusCode::FORBIDDEN { " If HMRC was connected before Income Tax was added, connect again under Settings." } else { "" }
}

/// Sends a final update. HMRC answers before anything changes here, so a refusal leaves it ready to send again.
pub async fn send(ctx: &Ctx, st: &AppState, id: Uuid, client: &Value, ip: &str) -> Result<Json<Value>> {
    if crate::tenants::is_test(st, ctx.tenant_id).await {
        return rule(crate::tenants::NOT_SENT);
    }
    let r = crud::res("income_tax_updates")?;
    let (nino, business) = taxpayer(ctx, st).await?;
    let token = access_token(ctx, st).await?;
    let mut tx = ctx.begin(st).await?;
    let row = sqlx::query("select status, tax_year, figures from income_tax_updates where id = $1 for update").bind(id).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("status") != "final" {
        return rule("Finalise the update before sending it.");
    }
    let (year, body): (String, Option<Value>) = (row.get("tax_year"), row.get("figures"));
    let body = body.ok_or_else(|| AppError::Rule("Work the update out before sending it.".into()))?;
    let url = format!("{}/individuals/business/self-employment/{nino}/{business}/cumulative/{year}", base(st));
    let res = with_client(with_headers_for(crate::net::http().put(url).json(&body), &token, ctx, SE_ACCEPT), client, ip).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let code = res.status();
    let reference = res.headers().get("X-CorrelationId").and_then(|v| v.to_str().ok()).map(str::to_string);
    if !code.is_success() {
        let answer: Value = res.json().await.unwrap_or(Value::Null);
        tracing::warn!("hmrc refused an income tax update: {code} {answer}");
        return rule(format!("HMRC did not accept this update: {}.{}", refusal(&answer), scope_hint(code)));
    }
    let reference = reference.unwrap_or_else(|| "accepted".into());
    sqlx::query("update income_tax_updates set status = 'sent', sent_at = now(), filing_reference = $2, version = version + 1 where id = $1").bind(id).bind(&reference).execute(&mut *tx).await?;
    let mut after = crud::read_row(&mut tx, r, id).await?;
    gl::audit(&mut tx, ctx, r.name, Some(id), "send to HMRC", None, Some(&json!({"reference": reference}))).await?;
    tx.commit().await?;
    crud::redact(ctx, r, &mut after);
    Ok(Json(json!({"record": after, "redirect": null, "message": "HMRC accepted the update."})))
}

/// Asks HMRC to work out the tax so far this year from what it holds, and reads the answer back.
/// HMRC says to wait at least five seconds before asking for it, and answers "not found" until it is ready.
pub async fn estimate(ctx: &Ctx, st: &AppState, id: Uuid, client: &Value, ip: &str) -> Result<Json<Value>> {
    let (nino, _) = taxpayer(ctx, st).await?;
    let mut tx = ctx.begin(st).await?;
    let year: String = sqlx::query_scalar("select tax_year from income_tax_updates where id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let token = access_token(ctx, st).await?;
    let http = crate::net::http();
    let res = with_client(with_headers_for(http.post(format!("{}/individuals/calculations/{nino}/self-assessment/{year}/trigger/in-year", base(st))), &token, ctx, CALC_ACCEPT), client, ip).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let code = res.status();
    let answer: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        return rule(format!("HMRC did not work out an estimate: {}.{}", refusal(&answer), scope_hint(code)));
    }
    let calc = answer["calculationId"].as_str().ok_or_else(|| AppError::Rule("HMRC did not say which calculation to read.".into()))?.to_string();
    let wait = st.cfg.hmrc_calc_wait_ms.unwrap_or(5000);
    for attempt in 0..6 {
        tokio::time::sleep(std::time::Duration::from_millis(if attempt == 0 { wait } else { wait / 2 })).await;
        let res = with_client(with_headers_for(http.get(format!("{}/individuals/calculations/{nino}/self-assessment/{year}/{calc}", base(st))), &token, ctx, CALC_ACCEPT), client, ip).send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        let code = res.status();
        let v: Value = res.json().await.unwrap_or(Value::Null);
        if !code.is_success() {
            return rule(format!("HMRC did not return the estimate: {}.", refusal(&v)));
        }
        return Ok(Json(json!({"message": estimate_message(&year, &v)})));
    }
    rule("HMRC has not finished working out the estimate. Try again in a minute.")
}

/// The figures a person needs from HMRC's calculation, in words, with HMRC's own warnings.
pub fn estimate_message(year: &str, v: &Value) -> String {
    let t = &v["calculation"]["taxCalculation"];
    let fmt = |x: &Value| x.as_f64().map(|n| format!("£{n:.2}"));
    let mut out = format!("HMRC's estimate for {year}, from what it holds so far:");
    for (what, val) in [
        ("profit from self-employment", fmt(&v["calculation"]["incomeSummaryTotals"]["totalSelfEmploymentProfit"])),
        ("taxable income", fmt(&t["incomeTax"]["totalTaxableIncome"])),
        ("Income Tax", fmt(&t["incomeTax"]["totalIncomeTaxDue"])),
        ("Class 4 National Insurance", fmt(&t["nics"]["class4Nics"]["totalAmount"])),
        ("Income Tax and National Insurance in all", fmt(&t["totalIncomeTaxAndNicsDue"])),
    ] {
        if let Some(val) = val {
            out.push_str(&format!(" {what} {val};"));
        }
    }
    out = out.trim_end_matches(';').to_string() + ".";
    for kind in ["errors", "warnings"] {
        for m in v["messages"][kind].as_array().into_iter().flatten() {
            if let Some(text) = m["text"].as_str() {
                out.push_str(&format!(" HMRC says: {}", text.trim()));
                if !text.trim().ends_with('.') {
                    out.push('.');
                }
            }
        }
    }
    out.push_str(" It is an estimate, not a bill: it changes with each update and with anything else HMRC learns.");
    out
}

#[derive(Deserialize)]
pub struct Settings {
    pub nino: Option<String>,
    pub business_id: Option<String>,
}

pub async fn settings(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Settings>) -> Result<Json<Value>> {
    ctx.need("gl.post")?;
    let nino = b.nino.map(|s| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase()).filter(|s| !s.is_empty());
    if nino.as_deref().is_some_and(|n| !crate::rti::valid_nino(n)) {
        return rule("That is not a valid National Insurance number: two letters, six numbers and A, B, C or D.");
    }
    let business = b.business_id.map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty());
    if let Some(id) = &business {
        let ok = id.is_ascii() && id.len() == 15 && id.starts_with('X') && &id[2..4] == "IS" && id[4..].chars().all(|c| c.is_ascii_digit()) && id.as_bytes()[1].is_ascii_alphanumeric();
        if !ok {
            return rule("HMRC's business IDs look like XAIS12345678901. Use Find my business to fill it in.");
        }
    }
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set nino = $2, itsa_business_id = $3 where id = $1").bind(ctx.tenant_id).bind(&nino).bind(&business).execute(&mut *tx).await?;
    gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "set Income Tax details", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"nino": nino, "business_id": business})))
}

async fn nino_only(ctx: &Ctx, st: &AppState) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let n: Option<String> = sqlx::query_scalar("select nino from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    n.ok_or_else(|| AppError::Rule("Enter and save the owner's National Insurance number first.".into()))
}

/// The sole-trader businesses HMRC holds for the owner, to choose which one this company is.
pub async fn businesses(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("gl.read")?;
    let nino = nino_only(&ctx, &st).await?;
    let token = access_token(&ctx, &st).await?;
    let res = with_client(with_headers_for(crate::net::http().get(format!("{}/individuals/business/details/{nino}/list", base(&st))), &token, &ctx, DETAILS_ACCEPT), &Value::Null, "direct").send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        return rule(format!("HMRC did not list the businesses: {}.{}", refusal(&v), scope_hint(code)));
    }
    let list: Vec<Value> = v["listOfBusinesses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["typeOfBusiness"] == "self-employment")
        .map(|b| json!({"business_id": b["businessId"], "name": b["tradingName"].as_str().unwrap_or("Self-employment")}))
        .collect();
    Ok(Json(json!({"businesses": list})))
}

/// The quarterly updates HMRC expects for the chosen business, and which it has.
pub async fn obligations(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("gl.read")?;
    let (nino, business) = taxpayer(&ctx, &st).await?;
    let token = access_token(&ctx, &st).await?;
    let mut query = vec![("typeOfBusiness", "self-employment".to_string()), ("businessId", business)];
    if let (Some(f), Some(t)) = (q.get("from"), q.get("to")) {
        query.push(("fromDate", f.clone()));
        query.push(("toDate", t.clone()));
    }
    let res = with_client(with_headers_for(crate::net::http().get(format!("{}/obligations/details/{nino}/income-and-expenditure", base(&st))).query(&query), &token, &ctx, OBLIGATIONS_ACCEPT), &Value::Null, "direct").send().await.map_err(|e| anyhow::anyhow!("hmrc: {e}"))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        return rule(format!("HMRC did not return the updates due: {}.{}", refusal(&v), scope_hint(code)));
    }
    let due: Vec<Value> = v["obligations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|o| o["obligationDetails"].as_array().cloned().unwrap_or_default())
        .map(|d| json!({"from": d["periodStartDate"], "to": d["periodEndDate"], "due": d["dueDate"], "status": d["status"], "received": d["receivedDate"]}))
        .collect();
    Ok(Json(json!({"obligations": due})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn the_body_sends_every_category_and_takes_out_what_is_disallowed() {
        let mut f = Figures { turnover: d("12000"), other: d("15.50"), ..Default::default() };
        f.expenses.insert("depreciation".into(), (d("300"), d("300"), vec!["7000".into()]));
        f.expenses.insert("office_and_admin".into(), (d("120.40"), d("0"), vec!["6300".into()]));
        let (from, to) = (NaiveDate::from_ymd_opt(2026, 4, 6).unwrap(), NaiveDate::from_ymd_opt(2026, 7, 5).unwrap());
        let b = body(&f, from, to, false);
        assert_eq!(b["periodDates"]["periodStartDate"], "2026-04-06");
        assert_eq!(b["periodIncome"]["turnover"].to_string(), "12000.00", "pounds and pence");
        assert_eq!(b["periodExpenses"].as_object().unwrap().len(), 15);
        assert_eq!(b["periodDisallowableExpenses"].as_object().unwrap().len(), 15);
        assert_eq!(b["periodExpenses"]["depreciation"].to_string(), "300.00");
        assert_eq!(b["periodDisallowableExpenses"]["depreciationDisallowable"].to_string(), "300.00");
        assert_eq!(b["periodExpenses"]["costOfGoods"].to_string(), "0.00");
        // 12000 + 15.50 - 420.40 + 300 disallowed
        assert_eq!(f.profit(), d("11895.10"));
        // One figure: only what tax allows.
        let c = body(&f, from, to, true);
        assert_eq!(c["periodExpenses"].to_string(), r#"{"consolidatedExpenses":120.40}"#);
        assert!(c.get("periodDisallowableExpenses").is_none());
    }

    #[test]
    fn the_estimate_reads_hmrcs_figures_and_warnings() {
        let v = json!({"calculation": {"incomeSummaryTotals": {"totalSelfEmploymentProfit": 11895},
            "taxCalculation": {"totalIncomeTaxAndNicsDue": 340.5, "incomeTax": {"totalTaxableIncome": 0, "totalIncomeTaxDue": 0}, "nics": {"class4Nics": {"totalAmount": 340.5}}}},
            "messages": {"warnings": [{"id": "C55001", "text": "Something to check"}]}});
        let m = estimate_message("2026-27", &v);
        assert!(m.contains("profit from self-employment £11895.00"), "{m}");
        assert!(m.contains("Income Tax and National Insurance in all £340.50"), "{m}");
        assert!(m.contains("HMRC says: Something to check."), "{m}");
    }
}
