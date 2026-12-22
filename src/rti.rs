//! HMRC Real Time Information: the Full Payment Submission and Employer Payment Summary, built to the 2026 to 2027
//! schemas (tests/hmrc holds HMRC's own, and every file is validated against them), and the Transaction Engine
//! conversation that submits them: submit, poll, then delete. That conversation has only met a stand-in.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use sqlx::Row;
use std::collections::HashMap;
use std::fmt::Write as _;
use uuid::Uuid;

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// "26-27" for any date in the UK tax year running 6 April 2026 to 5 April 2027.
pub fn tax_year_label(date: NaiveDate) -> String {
    let start = tax_year_start(date).year();
    format!("{:02}-{:02}", start % 100, (start + 1) % 100)
}

pub fn tax_year_start(date: NaiveDate) -> NaiveDate {
    let this = NaiveDate::from_ymd_opt(date.year(), 4, 6).expect("valid");
    if date >= this { this } else { NaiveDate::from_ymd_opt(date.year() - 1, 4, 6).expect("valid") }
}

/// Tax months run from the 6th: 6 April to 5 May is month 1.
pub fn tax_month(date: NaiveDate) -> i32 {
    let (m, d) = (date.month() as i32, date.day() as i32);
    let n = if d >= 6 { m - 3 } else { m - 4 };
    n.rem_euclid(12).max(0) + if n.rem_euclid(12) == 0 { 12 } else { 0 }
}

pub fn valid_nino(s: &str) -> bool {
    let n: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
    let b = n.as_bytes();
    if b.len() != 9 {
        return false;
    }
    let bad_first = b"DFIQUV";
    let bad_second = b"DFIOQUV";
    b[0].is_ascii_uppercase() && b[1].is_ascii_uppercase() && !bad_first.contains(&b[0]) && !bad_second.contains(&b[1])
        && !matches!(&n[..2], "BG" | "GB" | "NK" | "KN" | "TN" | "NT" | "ZZ")
        && b[2..8].iter().all(u8::is_ascii_digit)
        && matches!(b[8], b'A' | b'B' | b'C' | b'D')
}

fn money(d: Decimal) -> String {
    format!("{:.2}", d.round_dp(2))
}

/// A Unique Taxpayer Reference: ten digits, the first a check on the other nine, as HMRC's own rules test it.
pub fn valid_utr(utr: &str) -> bool {
    let d: Vec<u32> = utr.chars().filter_map(|c| c.to_digit(10)).collect();
    if utr.len() != 10 || d.len() != 10 {
        return false;
    }
    let sum: u32 = [6, 7, 8, 9, 10, 5, 4, 3, 2].iter().zip(&d[1..]).map(|(w, x)| w * x).sum();
    let r = 11 - sum % 11;
    d[0] == if r > 9 { r - 9 } else { r }
}

fn employer_refs(row: &sqlx::postgres::PgRow) -> Result<(String, String, String)> {
    let paye: Option<String> = row.get("paye_reference");
    let ao: Option<String> = row.get("accounts_office_ref");
    let paye = paye.filter(|s| s.contains('/')).ok_or_else(|| AppError::Rule("Enter the employer PAYE reference, like 123/AB456, under Settings.".into()))?;
    let ao = ao.filter(|s| !s.trim().is_empty()).ok_or_else(|| AppError::Rule("Enter the Accounts Office reference under Settings.".into()))?;
    let (office, reference) = paye.split_once('/').expect("checked above");
    Ok((office.trim().to_string(), reference.trim().to_string(), ao.trim().to_string()))
}

fn pay_freq(periods: i32) -> &'static str {
    match periods {
        52 => "W1",
        26 => "W2",
        13 => "W4",
        _ => "M1",
    }
}

fn xml_file(name: String, body: String) -> Response {
    ([(header::CONTENT_TYPE, "application/xml; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], body).into_response()
}

/// Text for XML we hash. Only what canonical XML itself escapes is escaped, so the text we write is already in the form the IRmark is taken over.
fn ct(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// HMRC's receipt mark: SHA-1 of the canonical Body, with the envelope's namespace inherited and the IRmark itself left out, in base 64.
pub fn irmark_of(canonical: &str) -> String {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    base64::engine::general_purpose::STANDARD.encode(Sha1::digest(canonical.as_bytes()))
}

const ENVELOPE_NS: &str = "http://www.govtalk.gov.uk/CM/envelope";
const IRMARK_SLOT: &str = "\u{1}IRMARK\u{1}";

/// Puts the mark into a finished IRenvelope that has a slot for it.
fn stamp(ir: &str) -> (String, String) {
    let without = ir.replace(IRMARK_SLOT, "");
    let mark = irmark_of(&format!("<Body xmlns=\"{ENVELOPE_NS}\">{without}</Body>"));
    (ir.replace(IRMARK_SLOT, &format!("<IRmark Type=\"generic\">{mark}</IRmark>")), mark)
}

/// The code for anything paid once someone's leaving date has gone to HMRC: no allowance, and that payment by itself.
/// A Scottish or Welsh taxpayer stays one.
pub fn code_after_leaving(code: Option<&str>) -> String {
    let regime = code.and_then(|c| split_tax_code(c).1).map(String::from).unwrap_or_default();
    format!("{regime}0T M1")
}

/// The leaving date to send with this pay, if this is their last. Someone leaving later still has pay to come, and HMRC
/// would close their record now. Unless they have been taken off payroll already: then this is their last, and HMRC
/// takes a leaving date up to 30 days ahead.
pub fn leaving_with(leave: Option<NaiveDate>, more_to_come: bool, year: NaiveDate, period: i32, periods: i32, pay_date: NaiveDate) -> Option<NaiveDate> {
    let end = period_end(year, period, periods);
    let last = if more_to_come { end } else { pay_date.min(chrono::Local::now().date_naive()) + chrono::Duration::days(30) };
    leave.filter(|d| *d <= pay_date.max(end).max(last))
}

/// Splits a tax code into what HMRC holds apart: S1257L W1 is 1257L, Scottish, not cumulative.
pub fn split_tax_code(raw: &str) -> (String, Option<char>, bool) {
    let mut code: String = raw.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_uppercase();
    let mut non_cumulative = false;
    for suffix in ["W1", "M1", "X"] {
        if code.len() > suffix.len() && code.ends_with(suffix) {
            code.truncate(code.len() - suffix.len());
            non_cumulative = true;
            break;
        }
    }
    let regime = match code.chars().next() {
        Some(r @ ('S' | 'C')) if code.len() > 1 => Some(r),
        _ => None,
    };
    if regime.is_some() {
        code.remove(0);
    }
    (code, regime, non_cumulative)
}

/// Where a period's pay falls against the National Insurance limits: at the lower limit, on to the primary threshold, on to the upper limit.
pub fn earnings_bands(pay: Decimal, lel: Decimal, pt: Decimal, uel: Decimal) -> (Decimal, Decimal, Decimal) {
    if pay < lel {
        return (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    }
    (lel, pay.min(pt) - lel, (pay.min(uel) - pt).max(Decimal::ZERO))
}

/// £129 a week, as a yearly figure, from GOV.UK's 2026 to 2027 table. The others come from the rates loaded.
const LOWER_EARNINGS_LIMIT: i64 = 6708;

fn limit(annual: Decimal, periods: i32) -> Decimal {
    (annual / Decimal::from(periods)).round_dp(0)
}

/// HMRC counts in tax weeks however often people are paid: the third fortnight is week 6.
pub fn tax_week(period: i32, periods: i32) -> i32 {
    period * (52 / periods.max(1))
}

/// The payday left over when 52 weeks of them don't quite fill a tax year. HMRC calls it week 53, 54 or 56, and has its
/// tax worked out by itself.
pub fn is_extra_period(period: i32, periods: i32) -> bool {
    periods != 12 && period == periods + 1
}

/// The pay period a date falls in, for a UK tax year.
pub fn period_of(date: NaiveDate, periods: i32) -> i32 {
    if periods == 12 {
        return tax_month(date);
    }
    let week = (date - tax_year_start(date)).num_days() as i32 / 7 + 1;
    (week - 1) / (52 / periods.max(1)) + 1
}

/// The last day of a pay period, counted from the start of the tax year.
fn period_end(year: NaiveDate, period: i32, periods: i32) -> NaiveDate {
    let next = if periods == 12 { year.checked_add_months(chrono::Months::new(period.max(0) as u32)) } else { year.checked_add_signed(chrono::Duration::days((365 / periods.max(1) * period) as i64)) };
    next.and_then(|d| d.pred_opt()).unwrap_or(year)
}

/// The IRenvelope for a released pay run, with its IRmark, or the list of what stops it being built.
async fn build_fps(c: &mut sqlx::PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, String, String, String, String, String)> {
    let t = sqlx::query("select paye_reference, accounts_office_ref from tenants where id = $1").bind(tenant).fetch_one(&mut *c).await?;
    let (office, reference, ao) = employer_refs(&t)?;
    let r = sqlx::query("select number, status, pay_date, period_no, periods_per_year, tax_year_start from pay_runs where id = $1").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") == "draft" {
        return rule("Release the pay run first.");
    }
    let accepted: bool = sqlx::query_scalar("select exists(select 1 from rti_submissions where run_id = $1 and status = 'accepted' and not test)").bind(id).fetch_one(&mut *c).await?;
    let (pay_date, period, periods, year): (NaiveDate, i32, i32, NaiveDate) = (r.get("pay_date"), r.get("period_no"), r.get("periods_per_year"), r.get("tax_year_start"));
    // HMRC goes by the date. Better to say so here than to have the file turned away or the tax put in the wrong month.
    if periods == 12 {
        let month_of_date = tax_month(pay_date);
        if month_of_date != period {
            return rule(format!("A pay date of {pay_date} falls in tax month {month_of_date}, but this run says month {period}."));
        }
    }
    let bands = sqlx::query("select b.from_annual, b.to_annual from payroll_rate_bands b join payroll_rates r on r.id = b.rate_id where r.code = 'NI-EE' order by b.line_no limit 1").fetch_optional(&mut *c).await?;
    let Some(bands) = bands else { return rule("Load the UK rates under Taxes and deductions first.") };
    let (pt_annual, uel_annual): (Decimal, Option<Decimal>) = (bands.get("from_annual"), bands.get("to_annual"));
    let uel_annual = uel_annual.unwrap_or(pt_annual);
    let lel_annual = Decimal::from(LOWER_EARNINGS_LIMIT);
    let lines = sqlx::query(
        "select l.id, l.employee_id, l.hours, l.gross, l.taxable_pay, l.left_on, l.after_leaving, e.payroll_active and e.active as more_to_come, e.ni_category, e.director, e.director_from, e.hours_band, e.starter_declaration, e.student_loan_plan, e.postgraduate_loan, e.code, e.name, e.tax_reference, e.date_of_birth, e.gender, e.tax_code, e.start_date, e.leave_date, e.address, e.postcode
         from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 order by e.code",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let mut missing = vec![];
    let label = tax_year_label(pay_date);
    let mut x = format!("<IRenvelope xmlns=\"http://www.govtalk.gov.uk/taxation/PAYE/RTI/FullPaymentSubmission/{label}/1\">");
    write!(x, "<IRheader><Keys><Key Type=\"TaxOfficeNumber\">{}</Key><Key Type=\"TaxOfficeReference\">{}</Key></Keys><PeriodEnd>{pay_date}</PeriodEnd><DefaultCurrency>GBP</DefaultCurrency>{IRMARK_SLOT}<Sender>Employer</Sender></IRheader>", ct(&office), ct(&reference)).ok();
    write!(x, "<FullPaymentSubmission><EmpRefs><OfficeNo>{}</OfficeNo><PayeRef>{}</PayeRef><AORef>{}</AORef></EmpRefs><RelatedTaxYear>{label}</RelatedTaxYear>", ct(&office), ct(&reference), ct(&ao)).ok();
    for l in &lines {
        let name: String = l.get("name");
        let employee: Uuid = l.get("employee_id");
        let nino: Option<String> = l.get("tax_reference");
        let dob: Option<NaiveDate> = l.get("date_of_birth");
        let gender: Option<String> = l.get("gender");
        let after_leaving: bool = l.get("after_leaving");
        let code: Option<String> = if after_leaving { Some(code_after_leaving(l.get::<Option<String>, _>("tax_code").as_deref())) } else { l.get("tax_code") };
        let start: Option<NaiveDate> = l.get("start_date");
        let leave: Option<NaiveDate> = l.get("leave_date");
        if !nino.as_deref().is_some_and(valid_nino) {
            missing.push(format!("{name}: a valid National Insurance number"));
        }
        if dob.is_none() {
            missing.push(format!("{name}: date of birth"));
        }
        if gender.is_none() {
            missing.push(format!("{name}: gender as held by HMRC"));
        }
        if code.is_none() {
            missing.push(format!("{name}: tax code"));
        }
        let (fore, sur) = name.rsplit_once(' ').unwrap_or(("", &name));
        let amounts = sqlx::query("select r.code, a.amount from pay_run_amounts a join payroll_rates r on r.id = a.rate_id where a.line_id = $1").bind(l.get::<Uuid, _>("id")).fetch_all(&mut *c).await?;
        let amt = |want: &str| amounts.iter().filter(|a| a.get::<String, _>("code").starts_with(want)).map(|a| a.get::<Decimal, _>("amount")).sum::<Decimal>();
        // Everything so far this tax year, up to and including this run.
        let history = sqlx::query(
            "select r.id, r.periods_per_year, l.gross, l.taxable_pay from pay_run_lines l join pay_runs r on r.id = l.run_id
             where l.employee_id = $1 and r.tax_year_start = $2 and r.status <> 'draft' and r.pay_date <= $3 order by r.pay_date",
        )
        .bind(employee)
        .bind(year)
        .bind(pay_date)
        .fetch_all(&mut *c)
        .await?;
        let ytd_amounts = sqlx::query(
            "select p.code, sum(a.amount)::numeric as amount from pay_run_amounts a join pay_run_lines x on x.id = a.line_id join pay_runs q on q.id = x.run_id join payroll_rates p on p.id = a.rate_id
             where x.employee_id = $1 and q.tax_year_start = $2 and q.status <> 'draft' and q.pay_date <= $3 group by p.code",
        )
        .bind(employee)
        .bind(year)
        .bind(pay_date)
        .fetch_all(&mut *c)
        .await?;
        let ytd = |want: &str| ytd_amounts.iter().filter(|a| a.get::<String, _>("code").starts_with(want)).map(|a| a.get::<Decimal, _>("amount")).sum::<Decimal>();
        let statutory = sqlx::query(
            "select s.kind, sum(s.amount)::numeric as amount from pay_run_statutory s join pay_run_lines x on x.id = s.line_id join pay_runs q on q.id = x.run_id
             where x.employee_id = $1 and q.tax_year_start = $2 and q.status <> 'draft' and q.pay_date <= $3 group by s.kind",
        )
        .bind(employee)
        .bind(year)
        .bind(pay_date)
        .fetch_all(&mut *c)
        .await?;
        let stat = |k: &str| statutory.iter().find(|s| s.get::<String, _>("kind") == k).map_or(Decimal::ZERO, |s| s.get::<Decimal, _>("amount"));
        let taxable_ytd: Decimal = history.iter().map(|h| h.get::<Decimal, _>("taxable_pay")).sum();
        let gross_ytd: Decimal = history.iter().map(|h| h.get::<Decimal, _>("gross")).sum();
        let director: bool = l.get("director");
        // Directors on the annual method measure the year's pay against the year's limits; everyone else, each period against its own.
        let (mut at_lel, mut to_pt, mut to_uel) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        if director {
            (at_lel, to_pt, to_uel) = earnings_bands(gross_ytd, lel_annual, pt_annual, uel_annual);
        } else {
            for h in &history {
                // Someone moved from monthly to weekly pay keeps the limits each payment was made under.
                let of: i32 = h.get("periods_per_year");
                let (a, b, u) = earnings_bands(h.get("gross"), limit(lel_annual, of), limit(pt_annual, of), limit(uel_annual, of));
                at_lel += a;
                to_pt += b;
                to_uel += u;
            }
        }
        // Letter X means no National Insurance record for this pay, so HMRC wants nothing against the limits.
        if l.get::<String, _>("ni_category") == "X" {
            (at_lel, to_pt, to_uel) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        }
        write!(x, "<Employee><EmployeeDetails><NINO>{}</NINO><Name>", ct(&nino.clone().unwrap_or_default().replace(' ', "").to_uppercase())).ok();
        if !fore.is_empty() {
            write!(x, "<Fore>{}</Fore>", ct(fore)).ok();
        }
        write!(x, "<Sur>{}</Sur></Name>", ct(sur)).ok();
        let address: Vec<String> = l.get::<Option<String>, _>("address").unwrap_or_default().lines().map(|a| a.trim().chars().take(35).collect::<String>()).filter(|a| !a.is_empty()).take(4).collect();
        let postcode = l.get::<Option<String>, _>("postcode").filter(|p| !p.trim().is_empty());
        if !address.is_empty() {
            x.push_str("<Address>");
            for a in &address {
                write!(x, "<Line>{}</Line>", ct(a)).ok();
            }
            if let Some(p) = &postcode {
                write!(x, "<UKPostcode>{}</UKPostcode>", ct(p.trim())).ok();
            }
            x.push_str("</Address>");
        }
        write!(x, "<BirthDate>{}</BirthDate><Gender>{}</Gender></EmployeeDetails><Employment>", dob.map(|d| d.to_string()).unwrap_or_default(), ct(&gender.clone().unwrap_or_default())).ok();
        if director {
            x.push_str("<DirectorsNIC>AN</DirectorsNIC>");
            if let Some(from) = l.get::<Option<NaiveDate>, _>("director_from").filter(|d| *d >= year) {
                write!(x, "<TaxWkOfApptOfDirector>{}</TaxWkOfApptOfDirector>", (from - year).num_days() / 7 + 1).ok();
            }
        }
        if let Some(s) = start.filter(|s| *s >= year) {
            write!(x, "<Starter><StartDate>{s}</StartDate>").ok();
            if let Some(d) = l.get::<Option<String>, _>("starter_declaration") {
                write!(x, "<StartDec>{}</StartDec>", ct(&d)).ok();
            } else {
                missing.push(format!("{name}: the starter declaration, A, B or C"));
            }
            let plan: Option<String> = l.get("student_loan_plan");
            if plan.is_some() {
                x.push_str("<StudentLoan>yes</StudentLoan>");
            }
            if l.get::<bool, _>("postgraduate_loan") {
                x.push_str("<PostgradLoan>yes</PostgradLoan>");
            }
            x.push_str("</Starter>");
        }
        write!(x, "<PayId>{}</PayId>", ct(&l.get::<String, _>("code"))).ok();
        // Pay after that goes out under the leaving date HMRC already has.
        let left = if after_leaving { l.get("left_on") } else { leaving_with(leave, l.get("more_to_come"), year, period, periods, pay_date) };
        if !after_leaving && !accepted {
            // It may have been put in, or they may have come off payroll, since the run was released.
            sqlx::query("update pay_run_lines set left_on = $2 where id = $1 and left_on is distinct from $2").bind(l.get::<Uuid, _>("id")).bind(left).execute(&mut *c).await?;
        }
        if let Some(d) = left {
            write!(x, "<LeavingDate>{d}</LeavingDate>").ok();
        }
        write!(x, "<FiguresToDate><TaxablePay>{}</TaxablePay><TotalTax>{}</TotalTax>", money(taxable_ytd), money(ytd("PAYE"))).ok();
        if ytd("SL-") > Decimal::ZERO {
            write!(x, "<StudentLoansTD>{}</StudentLoansTD>", money(ytd("SL-").floor())).ok();
        }
        if ytd("PGL") > Decimal::ZERO {
            write!(x, "<PostgradLoansTD>{}</PostgradLoansTD>", money(ytd("PGL").floor())).ok();
        }
        if ytd("PEN-EE") > Decimal::ZERO {
            write!(x, "<EmpeePenContribnsPaidYTD>{}</EmpeePenContribnsPaidYTD>", money(ytd("PEN-EE"))).ok();
        }
        if ytd("PEN-RAS") > Decimal::ZERO {
            write!(x, "<EmpeePenContribnsNotPaidYTD>{}</EmpeePenContribnsNotPaidYTD>", money(ytd("PEN-RAS"))).ok();
        }
        x.push_str("</FiguresToDate>");
        let period_tag = if periods == 12 { format!("<MonthNo>{period}</MonthNo>") } else { format!("<WeekNo>{}</WeekNo>", tax_week(period, periods)) };
        let (tax_code, regime, non_cumulative) = split_tax_code(code.as_deref().unwrap_or(""));
        let mut attrs = String::new();
        if non_cumulative || is_extra_period(period, periods) {
            attrs.push_str(" BasisNonCumulative=\"yes\"");
        }
        if let Some(r) = regime {
            write!(attrs, " TaxRegime=\"{r}\"").ok();
        }
        write!(x, "<Payment><PayFreq>{}</PayFreq><PmtDate>{pay_date}</PmtDate>{period_tag}<PeriodsCovered>1</PeriodsCovered>{}<HoursWorked>{}</HoursWorked><TaxCode{attrs}>{}</TaxCode><TaxablePay>{}</TaxablePay>",
            pay_freq(periods), if after_leaving { "<PmtAfterLeaving>yes</PmtAfterLeaving>" } else { "" }, ct(&l.get::<String, _>("hours_band")), ct(&tax_code), money(l.get("taxable_pay"))).ok();
        if amt("PEN-EE") > Decimal::ZERO {
            write!(x, "<EmpeePenContribnsPaid>{}</EmpeePenContribnsPaid>", money(amt("PEN-EE"))).ok();
        }
        if amt("PEN-RAS") > Decimal::ZERO {
            write!(x, "<EmpeePenContribnsNotPaid>{}</EmpeePenContribnsNotPaid>", money(amt("PEN-RAS"))).ok();
        }
        if amt("SL-") > Decimal::ZERO {
            let plan: String = l.get::<Option<String>, _>("student_loan_plan").unwrap_or_default();
            write!(x, "<StudentLoanRecovered PlanType=\"0{plan}\">{}</StudentLoanRecovered>", money(amt("SL-").floor())).ok();
        }
        if amt("PGL") > Decimal::ZERO {
            write!(x, "<PostgradLoanRecovered>{}</PostgradLoanRecovered>", money(amt("PGL").floor())).ok();
        }
        write!(x, "<TaxDeductedOrRefunded>{}</TaxDeductedOrRefunded>", money(amt("PAYE"))).ok();
        for (kind, tag) in [("smp", "SMPYTD"), ("spp", "SPPYTD"), ("sap", "SAPYTD"), ("shpp", "ShPPYTD"), ("spbp", "SPBPYTD"), ("sncp", "SNCPYTD")] {
            if stat(kind) > Decimal::ZERO {
                write!(x, "<{tag}>{}</{tag}>", money(stat(kind))).ok();
            }
        }
        let letter: String = l.get("ni_category");
        write!(x, "</Payment><NIlettersAndValues><NIletter>{letter}</NIletter><GrossEarningsForNICsInPd>{}</GrossEarningsForNICsInPd><GrossEarningsForNICsYTD>{}</GrossEarningsForNICsYTD><AtLELYTD>{}</AtLELYTD><LELtoPTYTD>{}</LELtoPTYTD><PTtoUELYTD>{}</PTtoUELYTD><TotalEmpNICInPd>{}</TotalEmpNICInPd><TotalEmpNICYTD>{}</TotalEmpNICYTD><EmpeeContribnsInPd>{}</EmpeeContribnsInPd><EmpeeContribnsYTD>{}</EmpeeContribnsYTD></NIlettersAndValues></Employment></Employee>",
            money(l.get("gross")), money(gross_ytd), money(at_lel.floor()), money(to_pt), money(to_uel), money(amt("NI-EE") + amt("NI-ER")), money(ytd("NI-EE") + ytd("NI-ER")), money(amt("NI-EE")), money(ytd("NI-EE"))).ok();
    }
    x.push_str("</FullPaymentSubmission></IRenvelope>");
    if !missing.is_empty() {
        return rule(format!("Add these before producing the file. {}.", missing.join("; ")));
    }
    let (stamped, mark) = stamp(&x);
    Ok((stamped, mark, office, reference, format!("fps-{}.xml", r.get::<String, _>("number")), label))
}

/// Full Payment Submission for a released pay run. Refuses with the list of what is missing.
pub async fn fps(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    ctx.need("payroll.read")?;
    let mut tx = ctx.begin(&st).await?;
    let (xml, _, _, _, name, _) = build_fps(&mut tx, ctx.tenant_id, id).await?;
    tx.commit().await?;
    Ok(xml_file(name, format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{xml}\n")))
}

/// Reclaim on statutory pay: 92%, or 109% for a small employer. Sick pay cannot be reclaimed.
pub fn recovery_percent(small_employer: bool) -> Decimal {
    if small_employer { Decimal::from(109) } else { Decimal::from(92) }
}

async fn build_eps(c: &mut sqlx::PgConnection, tenant: Uuid, date: NaiveDate) -> Result<(String, String, String, String, String, String)> {
    let (year, month) = (tax_year_start(date), tax_month(date));
    let t = sqlx::query("select paye_reference, accounts_office_ref, small_employer, employment_allowance, levy_payer, levy_allowance, cis_against_paye, corporation_tax_ref, ks_dp(base_currency) as dp from tenants where id = $1").bind(tenant).fetch_one(&mut *c).await?;
    let (office, reference, ao) = employer_refs(&t)?;
    // Tax customers held back under the Construction Industry Scheme so far this tax year, for a limited company
    // that sets it against PAYE.
    let cis: Decimal = if t.get::<bool, _>("cis_against_paye") {
        sqlx::query_scalar("select coalesce(sum(base), 0)::numeric from invoice_adjustments where kind = 'cis_suffered' and date between $1 and $2").bind(year).bind(month_end_for(year, month)).fetch_one(&mut *c).await?
    } else {
        Decimal::ZERO
    };
    let rows = sqlx::query(
        "select s.kind, coalesce(sum(s.amount),0)::numeric as amount from pay_run_statutory s join pay_run_lines l on l.id = s.line_id join pay_runs r on r.id = l.run_id
         where r.tax_year_start = $1 and r.status <> 'draft' and r.pay_date <= $2 group by s.kind",
    )
    .bind(year)
    .bind(month_end_for(year, month))
    .fetch_all(&mut *c)
    .await?;
    let pct = recovery_percent(t.get("small_employer")) / Decimal::ONE_HUNDRED;
    let by = |k: &str| rows.iter().find(|r| r.get::<String, _>("kind") == k).map(|r| r.get::<Decimal, _>("amount")).unwrap_or_default();
    let label = tax_year_label(date);
    let mut x = format!("<IRenvelope xmlns=\"http://www.govtalk.gov.uk/taxation/PAYE/RTI/EmployerPaymentSummary/{label}/1\">");
    write!(x, "<IRheader><Keys><Key Type=\"TaxOfficeNumber\">{}</Key><Key Type=\"TaxOfficeReference\">{}</Key></Keys><PeriodEnd>{}</PeriodEnd><DefaultCurrency>GBP</DefaultCurrency>{IRMARK_SLOT}<Sender>Employer</Sender></IRheader>", ct(&office), ct(&reference), month_end_for(year, month)).ok();
    let utr: Option<String> = t.get("corporation_tax_ref");
    if cis > Decimal::ZERO && utr.is_none() {
        return Err(AppError::Rule("HMRC only accepts CIS tax set against PAYE with the company's Corporation Tax reference: enter it under Settings, Payroll.".into()));
    }
    let utr = utr.map(|u| format!("<COTAXRef>{}</COTAXRef>", ct(&u))).unwrap_or_default();
    write!(x, "<EmployerPaymentSummary><EmpRefs><OfficeNo>{}</OfficeNo><PayeRef>{}</PayeRef><AORef>{}</AORef>{utr}</EmpRefs>", ct(&office), ct(&reference), ct(&ao)).ok();
    if t.get::<bool, _>("employment_allowance") {
        x.push_str("<EmpAllceInd>yes</EmpAllceInd>");
    }
    write!(x, "<RecoverableAmountsYTD><TaxMonth>{month}</TaxMonth><SMPRecovered>{}</SMPRecovered><SPPRecovered>{}</SPPRecovered><SAPRecovered>{}</SAPRecovered><ShPPRecovered>{}</ShPPRecovered><SPBPRecovered>{}</SPBPRecovered><SNCPRecovered>{}</SNCPRecovered>{}</RecoverableAmountsYTD>",
        money(by("smp") * pct), money(by("spp") * pct), money(by("sap") * pct), money(by("shpp") * pct), money(by("spbp") * pct), money(by("sncp") * pct),
        if cis > Decimal::ZERO { format!("<CISDeductionsSuffered>{}</CISDeductionsSuffered>", money(cis)) } else { String::new() }).ok();
    if t.get::<bool, _>("levy_payer") {
        let bill = crate::payroll::pay_bill_to(c, year, month_end_for(year, month)).await?;
        let allowance: Decimal = t.get("levy_allowance");
        let due = crate::payroll::levy_due_ytd(bill, allowance, month, t.get::<i32, _>("dp") as u32);
        write!(x, "<ApprenticeshipLevy><LevyDueYTD>{}</LevyDueYTD><TaxMonth>{month}</TaxMonth><AnnualAllce>{}</AnnualAllce></ApprenticeshipLevy>", money(due.floor()), money(allowance)).ok();
    }
    write!(x, "<RelatedTaxYear>{label}</RelatedTaxYear></EmployerPaymentSummary></IRenvelope>").ok();
    let (stamped, mark) = stamp(&x);
    let period = format!("{label} month {month}");
    Ok((stamped, mark, office, reference, format!("eps-{label}-m{month}.xml"), period))
}

/// Employer Payment Summary: reclaims and allowances for a tax month.
pub async fn eps(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    ctx.need("payroll.read")?;
    let date = q.get("date").and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).ok_or_else(|| AppError::Rule("Choose a date in the tax month.".into()))?;
    let mut tx = ctx.begin(&st).await?;
    let (xml, _, _, _, name, _) = build_eps(&mut tx, ctx.tenant_id, date).await?;
    tx.commit().await?;
    Ok(xml_file(name, format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{xml}\n")))
}

// ---------- the Transaction Engine conversation, from HMRC's Document Submission Protocol 2.0

/// Pulls the text of an element out of an answer. The answers are small and flat, and this keeps an XML parser out of the server.
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let start = from + i;
        let after = start + open.len();
        match xml[after..].chars().next() {
            Some('>' | ' ' | '/') => {
                let end_open = xml[after..].find('>')? + after;
                if xml[..end_open].ends_with('/') {
                    return Some("");
                }
                let close = format!("</{name}>");
                let end = xml[end_open..].find(&close)? + end_open;
                return Some(&xml[end_open + 1..end]);
            }
            _ => from = after,
        }
    }
    None
}

fn unesc(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Every error's words, whichever part of the answer carries them.
fn error_texts(xml: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = xml;
    while let Some(i) = rest.find("Text>") {
        let after = &rest[i + 5..];
        let Some(end) = after.find('<') else { break };
        if rest[..i].ends_with('<') || rest[..i].ends_with(':') {
            let text = unesc(after[..end].trim());
            if !text.is_empty() {
                out.push(text);
            }
        }
        rest = &after[end..];
    }
    out
}

fn poll_after(xml: &str) -> i64 {
    xml.find("PollInterval=").and_then(|i| xml[i + 14..].split(['"', '\'']).next()?.parse().ok()).unwrap_or(10).clamp(1, 3600)
}

fn endpoint_of(xml: &str) -> Option<String> {
    tag(xml, "ResponseEndPoint").map(|s| unesc(s.trim())).filter(|s| !s.is_empty())
}

fn message_class(kind: &str, til: bool) -> String {
    format!("HMRC-PAYE-RTI-{}{}", kind.to_uppercase(), if til { "-TIL" } else { "" })
}

/// A whole submission. Test submissions say so in the header, and go to the test service unless told otherwise.
#[allow(clippy::too_many_arguments)]
pub fn govtalk_request(class: &str, test: bool, sender: &str, password: &str, office: &str, reference: &str, vendor: &str, ir: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><GovTalkMessage xmlns=\"{ENVELOPE_NS}\"><EnvelopeVersion>2.0</EnvelopeVersion><Header><MessageDetails><Class>{class}</Class><Qualifier>request</Qualifier><Function>submit</Function><CorrelationID></CorrelationID><Transformation>XML</Transformation>{}</MessageDetails><SenderDetails><IDAuthentication><SenderID>{}</SenderID><Authentication><Method>clear</Method><Role>principal</Role><Value>{}</Value></Authentication></IDAuthentication></SenderDetails></Header><GovTalkDetails><Keys><Key Type=\"TaxOfficeNumber\">{}</Key><Key Type=\"TaxOfficeReference\">{}</Key></Keys><ChannelRouting><Channel><URI>{}</URI><Product>Keelson</Product><Version>{}</Version></Channel></ChannelRouting></GovTalkDetails><Body>{ir}</Body></GovTalkMessage>",
        if test { "<GatewayTest>1</GatewayTest>" } else { "" },
        ct(sender), ct(password), ct(office), ct(reference), ct(vendor), env!("CARGO_PKG_VERSION"),
    )
}

fn govtalk_followup(class: &str, qualifier: &str, function: &str, correlation: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><GovTalkMessage xmlns=\"{ENVELOPE_NS}\"><EnvelopeVersion>2.0</EnvelopeVersion><Header><MessageDetails><Class>{class}</Class><Qualifier>{qualifier}</Qualifier><Function>{function}</Function><CorrelationID>{}</CorrelationID><Transformation>XML</Transformation></MessageDetails></Header><GovTalkDetails><Keys/></GovTalkDetails></GovTalkMessage>",
        ct(correlation)
    )
}

fn engine_url(st: &AppState) -> String {
    st.cfg.rti_url.clone().unwrap_or_else(|| "https://test-transaction-engine.tax.service.gov.uk/submission".to_string())
}

async fn post_xml(url: &str, body: String) -> std::result::Result<String, String> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build().map_err(|_| "The connection could not be set up.".to_string())?;
    let res = client.post(url).header("Content-Type", "text/xml").body(body).send().await.map_err(|_| "HMRC's service could not be reached.".to_string())?;
    let status = res.status();
    let text = res.text().await.map_err(|_| "HMRC's answer could not be read.".to_string())?;
    if !status.is_success() && !text.contains("GovTalkMessage") {
        return Err(format!("HMRC's service answered {}.", status.as_u16()));
    }
    Ok(text)
}

/// Sends an FPS for a pay run or an EPS for a month, then leaves the answer to be collected by polling, as the protocol asks.
pub async fn submit(ctx: &Ctx, st: &AppState, kind: &str, run: Option<Uuid>, date: Option<NaiveDate>) -> Result<serde_json::Value> {
    if crate::tenants::is_test(st, ctx.tenant_id).await {
        return rule(crate::tenants::NOT_SENT);
    }
    let mut tx = ctx.begin(st).await?;
    let t = sqlx::query("select rti_sender_id, rti_password_enc from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let (Some(sender), Some(enc)) = (t.get::<Option<String>, _>("rti_sender_id").filter(|s| !s.is_empty()), t.get::<Option<String>, _>("rti_password_enc")) else {
        return rule("Enter the PAYE online user ID and password under Settings first.");
    };
    let password = st.vault.decrypt(&enc).map_err(|_| AppError::Rule("The saved PAYE password cannot be read. Enter it again under Settings.".into()))?;
    let (ir, mark, office, reference, _, period) = match (kind, run, date) {
        ("fps", Some(id), _) => {
            // Held until the answer is recorded, so pressing it twice sends it once.
            sqlx::query("select id from pay_runs where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
            let already: bool = sqlx::query_scalar("select exists(select 1 from rti_submissions where run_id = $1 and status in ('pending','accepted') and test = $2)").bind(id).bind(!st.cfg.rti_live).fetch_one(&mut *tx).await?;
            if already {
                return rule("This pay run has already been submitted.");
            }
            build_fps(&mut tx, ctx.tenant_id, id).await?
        }
        ("eps", _, Some(d)) => build_eps(&mut tx, ctx.tenant_id, d).await?,
        _ => return Err(AppError::NotFound),
    };
    let period = if kind == "fps" { sqlx::query_scalar::<_, String>("select number from pay_runs where id = $1").bind(run).fetch_one(&mut *tx).await? } else { period };
    let test = !st.cfg.rti_live;
    let class = message_class(kind, false);
    let vendor = st.cfg.rti_vendor_id.clone().unwrap_or_else(|| "0000".to_string());
    let body = govtalk_request(&class, test, &sender, &password, &office, &reference, &vendor, &ir);
    let answer = post_xml(&engine_url(st), body).await.map_err(AppError::Rule)?;
    let qualifier = tag(&answer, "Qualifier").unwrap_or("").to_string();
    let correlation = tag(&answer, "CorrelationID").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (status, message) = match qualifier.as_str() {
        "acknowledgement" => ("pending", Some("Waiting for HMRC.".to_string())),
        "response" => ("accepted", Some("Accepted by HMRC.".to_string())),
        "error" => ("rejected", Some(error_texts(&answer).join(" "))),
        other => ("rejected", Some(format!("HMRC's service gave an answer this does not understand: {other}."))),
    };
    let wait = poll_after(&answer);
    let id: Uuid = sqlx::query_scalar("insert into rti_submissions (kind, run_id, period, irmark, test, status, correlation_id, endpoint, next_at, message) values ($1,$2,$3,$4,$5,$6,$7,$8, now() + make_interval(secs => $9), $10) returning id")
        .bind(kind)
        .bind(run)
        .bind(&period)
        .bind(&mark)
        .bind(test)
        .bind(status)
        .bind(&correlation)
        .bind(endpoint_of(&answer))
        .bind(wait as f64)
        .bind(&message)
        .fetch_one(&mut *tx)
        .await?;
    crate::gl::audit(&mut tx, ctx, "rti_submissions", Some(id), "submit", None, None).await?;
    tx.commit().await?;
    if status == "rejected" {
        return rule(format!("HMRC refused this. {}", message.unwrap_or_default()));
    }
    Ok(serde_json::json!({"message": format!("Sent to HMRC{}. The receipt mark is {mark}.", if test { "'s test service" } else { "" })}))
}

/// HMRC gives the address to poll, and it must be HMRC's own: a stored address is never trusted further than the service it came from.
fn same_service(st: &AppState, endpoint: &str) -> bool {
    let host = |u: &str| reqwest::Url::parse(u).ok().map(|p| (p.scheme().to_string(), p.host_str().unwrap_or("").to_string(), p.port_or_known_default()));
    host(endpoint).is_some() && host(endpoint) == host(&engine_url(st))
}

/// Polls one submission. The answer stays with HMRC until deleted, as the protocol asks, and a failed delete does not undo the result.
pub async fn poll_one(st: &AppState, tenant: Uuid, id: Uuid) -> anyhow::Result<()> {
    let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let s = sqlx::query("select kind, status, correlation_id, endpoint, attempts from rti_submissions where id = $1 for update").bind(id).fetch_one(&mut *tx).await?;
    if s.get::<String, _>("status") != "pending" {
        return Ok(());
    }
    let class = message_class(&s.get::<String, _>("kind"), false);
    let correlation: String = s.get::<Option<String>, _>("correlation_id").unwrap_or_default();
    let endpoint = s.get::<Option<String>, _>("endpoint").filter(|e| same_service(st, e)).unwrap_or_else(|| engine_url(st));
    sqlx::query("update rti_submissions set attempts = attempts + 1, next_at = now() + interval '5 minutes' where id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    let answer = post_xml(&endpoint, govtalk_followup(&class, "poll", "submit", &correlation)).await;
    let mut tx = crate::db::tenant_tx(&st.pool, tenant, Uuid::nil()).await.map_err(|e| anyhow::anyhow!("{e}"))?;
    let answer = match answer {
        Ok(a) => a,
        Err(why) => {
            sqlx::query("update rti_submissions set message = $2 where id = $1").bind(id).bind(why).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(());
        }
    };
    let finished = match tag(&answer, "Qualifier").unwrap_or("") {
        "acknowledgement" => {
            sqlx::query("update rti_submissions set next_at = now() + make_interval(secs => $2), endpoint = coalesce($3, endpoint) where id = $1").bind(id).bind(poll_after(&answer) as f64).bind(endpoint_of(&answer)).execute(&mut *tx).await?;
            false
        }
        "response" => {
            let note = tag(&answer, "Message").map(unesc).unwrap_or_else(|| "Accepted by HMRC.".to_string());
            sqlx::query("update rti_submissions set status = 'accepted', message = $2 where id = $1").bind(id).bind(note).execute(&mut *tx).await?;
            true
        }
        "error" => {
            sqlx::query("update rti_submissions set status = 'rejected', message = $2 where id = $1").bind(id).bind(error_texts(&answer).join(" ")).execute(&mut *tx).await?;
            true
        }
        other => {
            sqlx::query("update rti_submissions set message = $2 where id = $1").bind(id).bind(format!("HMRC's service gave an answer this does not understand: {other}.")).execute(&mut *tx).await?;
            false
        }
    };
    tx.commit().await?;
    if finished {
        let _ = post_xml(&endpoint, govtalk_followup(&class, "request", "delete", &correlation)).await;
    }
    Ok(())
}

pub async fn poll_due(st: &AppState, owner: &sqlx::PgPool) -> anyhow::Result<usize> {
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as("select tenant_id, id from rti_submissions where status = 'pending' and next_at <= now() limit 100").fetch_all(owner).await?;
    let n = due.len();
    for (tenant, id) in due {
        poll_one(st, tenant, id).await?;
    }
    Ok(n)
}

/// The last day of a tax month: the 5th of the following calendar month.
pub fn month_end_for(year_start: NaiveDate, month: i32) -> NaiveDate {
    let total = year_start.year() * 12 + 3 + month;
    NaiveDate::from_ymd_opt(total.div_euclid(12), total.rem_euclid(12) as u32 + 1, 5).expect("valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn tax_calendar() {
        assert_eq!(tax_year_label(dt(2026, 4, 6)), "26-27");
        assert_eq!(tax_year_label(dt(2026, 4, 5)), "25-26");
        assert_eq!(tax_year_label(dt(2027, 4, 5)), "26-27");
        assert_eq!(tax_month(dt(2026, 4, 6)), 1);
        assert_eq!(tax_month(dt(2026, 5, 5)), 1);
        assert_eq!(tax_month(dt(2026, 5, 6)), 2);
        assert_eq!(tax_month(dt(2027, 1, 5)), 9);
        assert_eq!(tax_month(dt(2027, 3, 6)), 12);
        assert_eq!(tax_month(dt(2027, 4, 5)), 12);
        assert_eq!(month_end_for(dt(2026, 4, 6), 1), dt(2026, 5, 5));
        assert_eq!(month_end_for(dt(2026, 4, 6), 9), dt(2027, 1, 5));
        assert_eq!(month_end_for(dt(2026, 4, 6), 12), dt(2027, 4, 5));
    }

    #[test]
    fn weeks_are_counted_as_hmrc_counts_them() {
        assert_eq!([(1, 52), (52, 52), (53, 52), (3, 26), (26, 26), (27, 26), (13, 13), (14, 13)].map(|(p, n)| tax_week(p, n)), [1, 52, 53, 6, 52, 54, 52, 56]);
        for (date, periods, period) in [
            (dt(2026, 4, 6), 52, 1), (dt(2026, 4, 12), 52, 1), (dt(2026, 4, 13), 52, 2), (dt(2027, 4, 4), 52, 52), (dt(2027, 4, 5), 52, 53),
            (dt(2026, 4, 19), 26, 1), (dt(2026, 4, 20), 26, 2), (dt(2027, 4, 5), 26, 27), (dt(2027, 4, 4), 13, 13), (dt(2027, 4, 5), 13, 14),
            (dt(2028, 4, 4), 52, 53), (dt(2028, 4, 5), 52, 53), (dt(2026, 5, 6), 12, 2),
        ] {
            assert_eq!(period_of(date, periods), period, "{date} paid {periods} times a year");
        }
    }

    #[test]
    fn national_insurance_numbers() {
        assert!(valid_nino("AB123456C"));
        assert!(valid_nino("ab 12 34 56 c"));
        for bad in ["", "AB123456", "AB123456E", "QQ123456C", "GB123456A", "DA123456A", "AO123456A"] {
            assert!(!valid_nino(bad), "{bad}");
        }
    }

    #[test]
    fn hmrc_worked_example_gives_its_mark() {
        let canonical = include_str!("../tests/hmrc/irmarkexample-canonicalised.xml");
        let submission = include_str!("../tests/hmrc/irmarkexample-submission.xml");
        let mark = irmark_of(canonical);
        assert!(submission.contains(&format!("<IRmark Type=\"generic\">{mark}</IRmark>")), "{mark}");
    }

    #[test]
    fn tax_codes_split_as_hmrc_holds_them() {
        assert_eq!(split_tax_code("1257L"), ("1257L".to_string(), None, false));
        assert_eq!(split_tax_code("S1257L"), ("1257L".to_string(), Some('S'), false));
        assert_eq!(split_tax_code("C1257L M1"), ("1257L".to_string(), Some('C'), true));
        assert_eq!(split_tax_code("br w1"), ("BR".to_string(), None, true));
        assert_eq!(split_tax_code("SBR"), ("BR".to_string(), Some('S'), false));
        assert_eq!(split_tax_code("K100X"), ("K100".to_string(), None, true));
        assert_eq!(split_tax_code("NT"), ("NT".to_string(), None, false));
    }

    #[test]
    fn earnings_fall_into_the_national_insurance_bands() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let (lel, pt, uel) = (d("559"), d("1048"), d("4189"));
        assert_eq!(earnings_bands(d("558.99"), lel, pt, uel), (d("0"), d("0"), d("0")), "below the lower limit, nothing counts");
        assert_eq!(earnings_bands(d("559"), lel, pt, uel), (d("559"), d("0"), d("0")));
        assert_eq!(earnings_bands(d("800"), lel, pt, uel), (d("559"), d("241"), d("0")));
        assert_eq!(earnings_bands(d("3000"), lel, pt, uel), (d("559"), d("489"), d("1952")));
        assert_eq!(earnings_bands(d("9000"), lel, pt, uel), (d("559"), d("489"), d("3141")));
    }

    #[test]
    fn answers_are_read() {
        let ack = r#"<GovTalkMessage><Header><MessageDetails><Qualifier>acknowledgement</Qualifier><CorrelationID>AB12</CorrelationID><ResponseEndPoint PollInterval="30">https://x/poll</ResponseEndPoint></MessageDetails></Header><Body/></GovTalkMessage>"#;
        assert_eq!(tag(ack, "Qualifier"), Some("acknowledgement"));
        assert_eq!(tag(ack, "CorrelationID"), Some("AB12"));
        assert_eq!(endpoint_of(ack).as_deref(), Some("https://x/poll"));
        assert_eq!(poll_after(ack), 30);
        assert_eq!(tag(ack, "Body"), Some(""));
        assert_eq!(tag(ack, "Nothing"), None);
        let err = "<GovTalkErrors><Error><Number>1020</Number><Text>Bad &amp; wrong</Text></Error></GovTalkErrors><err:Error><err:Text>Second</err:Text></err:Error><NotText>no</NotText>";
        assert_eq!(error_texts(err), vec!["Bad & wrong".to_string(), "Second".to_string()]);
    }

    #[test]
    fn xml_is_escaped() {
        assert_eq!(esc("O'Neil & <Co>"), "O&apos;Neil &amp; &lt;Co&gt;");
    }
}

#[cfg(test)]
mod tax_month_tests {
    use super::*;
    #[test]
    fn tax_months_turn_over_on_the_sixth() {
        let on = |m, d| tax_month(NaiveDate::from_ymd_opt(2026, m, d).unwrap());
        assert_eq!(on(4, 6), 1);
        assert_eq!(on(5, 5), 1);
        assert_eq!(on(5, 6), 2);
        assert_eq!(on(11, 28), 8);
        assert_eq!(on(1, 5), 9);
        assert_eq!(on(1, 6), 10);
        assert_eq!(on(4, 5), 12);
    }
}
