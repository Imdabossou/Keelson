//! HMRC Real Time Information files. These build the Full Payment Submission and Employer Payment Summary
//! from a pay run. Nothing is sent, and they have not been checked against HMRC's schema or test service.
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

/// Full Payment Submission for a released pay run. Refuses with the list of what is missing.
pub async fn fps(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    ctx.need("payroll.read")?;
    let mut tx = ctx.begin(&st).await?;
    let t = sqlx::query("select paye_reference, accounts_office_ref from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let (office, reference, ao) = employer_refs(&t)?;
    let r = sqlx::query("select number, status, pay_date, period_no, periods_per_year, tax_year_start from pay_runs where id = $1").bind(id).fetch_one(&mut *tx).await?;
    if r.get::<String, _>("status") == "draft" {
        return rule("Release the pay run first.");
    }
    let (pay_date, period, periods, year): (NaiveDate, i32, i32, NaiveDate) = (r.get("pay_date"), r.get("period_no"), r.get("periods_per_year"), r.get("tax_year_start"));
    let lines = sqlx::query(
        "select l.id, l.employee_id, l.hours, l.gross, l.taxable_pay, e.ni_category, e.code, e.name, e.tax_reference, e.date_of_birth, e.gender, e.tax_code, e.start_date, e.leave_date, e.address, e.postcode
         from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 order by e.code",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let mut missing = vec![];
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let label = tax_year_label(pay_date);
    writeln!(xml, "<IRenvelope xmlns=\"http://www.govtalk.gov.uk/taxation/PAYE/RTI/FullPaymentSubmission/{label}/1\">").ok();
    writeln!(xml, "<IRheader><Keys><Key Type=\"TaxOfficeNumber\">{}</Key><Key Type=\"TaxOfficeReference\">{}</Key></Keys><PeriodEnd>{pay_date}</PeriodEnd><DefaultCurrency>GBP</DefaultCurrency><Sender>Employer</Sender></IRheader>", esc(&office), esc(&reference)).ok();
    writeln!(xml, "<FullPaymentSubmission><EmpRefs><OfficeNo>{}</OfficeNo><PayeRef>{}</PayeRef><AORef>{}</AORef></EmpRefs><RelatedTaxYear>{label}</RelatedTaxYear>", esc(&office), esc(&reference), esc(&ao)).ok();
    for l in &lines {
        let name: String = l.get("name");
        let employee: Uuid = l.get("employee_id");
        let nino: Option<String> = l.get("tax_reference");
        let dob: Option<NaiveDate> = l.get("date_of_birth");
        let gender: Option<String> = l.get("gender");
        let code: Option<String> = l.get("tax_code");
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
        let amounts = sqlx::query("select r.code, a.amount from pay_run_amounts a join payroll_rates r on r.id = a.rate_id where a.line_id = $1").bind(l.get::<Uuid, _>("id")).fetch_all(&mut *tx).await?;
        let amt = |want: &str| amounts.iter().filter(|a| a.get::<String, _>("code").starts_with(want)).map(|a| a.get::<Decimal, _>("amount")).sum::<Decimal>();
        let ytd = sqlx::query(
            "select coalesce(sum(l.taxable_pay),0)::numeric as taxable,
                    coalesce((select sum(a.amount) from pay_run_amounts a join pay_run_lines x on x.id = a.line_id join pay_runs q on q.id = x.run_id join payroll_rates p on p.id = a.rate_id
                      where x.employee_id = $1 and q.tax_year_start = $2 and q.status <> 'draft' and q.pay_date <= $3 and p.code like 'PAYE%'),0)::numeric as tax
             from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = $1 and r.tax_year_start = $2 and r.status <> 'draft' and r.pay_date <= $3",
        )
        .bind(employee)
        .bind(year)
        .bind(pay_date)
        .fetch_one(&mut *tx)
        .await?;
        let start: Option<NaiveDate> = l.get("start_date");
        let leave: Option<NaiveDate> = l.get("leave_date");
        writeln!(xml, "<Employee><EmployeeDetails><NINO>{}</NINO><Name><Fore>{}</Fore><Sur>{}</Sur></Name><BirthDate>{}</BirthDate><Gender>{}</Gender></EmployeeDetails>",
            esc(&nino.clone().unwrap_or_default().replace(' ', "").to_uppercase()), esc(fore), esc(sur), dob.map(|d| d.to_string()).unwrap_or_default(), esc(&gender.clone().unwrap_or_default())).ok();
        write!(xml, "<Employment><PayId>{}</PayId>", esc(&l.get::<String, _>("code"))).ok();
        if let Some(s) = start.filter(|s| *s >= year) {
            write!(xml, "<Starter><StartDate>{s}</StartDate></Starter>").ok();
        }
        if let Some(d) = leave {
            write!(xml, "<LeavingDate>{d}</LeavingDate>").ok();
        }
        writeln!(xml, "<FiguresToDate><TaxablePay>{}</TaxablePay><TotalTax>{}</TotalTax></FiguresToDate>", money(ytd.get("taxable")), money(ytd.get("tax"))).ok();
        let period_tag = if periods == 12 { format!("<MonthNo>{period}</MonthNo>") } else { format!("<WeekNo>{period}</WeekNo>") };
        writeln!(xml, "<Payment><PayFreq>{}</PayFreq><PmtDate>{pay_date}</PmtDate>{period_tag}<PeriodsCovered>1</PeriodsCovered><TaxCode>{}</TaxCode><TaxablePay>{}</TaxablePay><TaxDeductedOrRefunded>{}</TaxDeductedOrRefunded><StudentLoanRecovered>{}</StudentLoanRecovered><PostgradLoanRecovered>{}</PostgradLoanRecovered></Payment>",
            pay_freq(periods), esc(&code.clone().unwrap_or_default()), money(l.get("taxable_pay")), money(amt("PAYE")), money(amt("SL-")), money(amt("PGL"))).ok();
        let letter: String = l.get("ni_category");
        if letter != "X" {
        writeln!(xml, "<NIlettersAndValues><NIletter>{letter}</NIletter><GrossEarningsForNICsInPd>{}</GrossEarningsForNICsInPd><EmpeeContribnsInPd>{}</EmpeeContribnsInPd><EmpContribnsInPd>{}</EmpContribnsInPd></NIlettersAndValues></Employment></Employee>",
            money(l.get("gross")), money(amt("NI-EE")), money(amt("NI-ER"))).ok();
        }
    }
    xml.push_str("</FullPaymentSubmission>\n</IRenvelope>\n");
    tx.commit().await?;
    if !missing.is_empty() {
        return rule(format!("Add these before producing the file. {}.", missing.join("; ")));
    }
    Ok(xml_file(format!("fps-{}.xml", r.get::<String, _>("number")), xml))
}

/// Reclaim on statutory pay: 92%, or 109% for a small employer. Sick pay cannot be reclaimed.
pub fn recovery_percent(small_employer: bool) -> Decimal {
    if small_employer { Decimal::from(109) } else { Decimal::from(92) }
}

/// Employer Payment Summary: reclaims and allowances for a tax month.
pub async fn eps(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    ctx.need("payroll.read")?;
    let date = q.get("date").and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).ok_or_else(|| AppError::Rule("Choose a date in the tax month.".into()))?;
    let (year, month) = (tax_year_start(date), tax_month(date));
    let mut tx = ctx.begin(&st).await?;
    let t = sqlx::query("select paye_reference, accounts_office_ref, small_employer, employment_allowance from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let (office, reference, ao) = employer_refs(&t)?;
    let rows = sqlx::query(
        "select s.kind, coalesce(sum(s.amount),0)::numeric as amount from pay_run_statutory s join pay_run_lines l on l.id = s.line_id join pay_runs r on r.id = l.run_id
         where r.tax_year_start = $1 and r.status <> 'draft' and r.pay_date <= $2 group by s.kind",
    )
    .bind(year)
    .bind(month_end_for(year, month))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let pct = recovery_percent(t.get("small_employer")) / Decimal::ONE_HUNDRED;
    let by = |k: &str| rows.iter().find(|r| r.get::<String, _>("kind") == k).map(|r| r.get::<Decimal, _>("amount")).unwrap_or_default();
    let label = tax_year_label(date);
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    writeln!(xml, "<IRenvelope xmlns=\"http://www.govtalk.gov.uk/taxation/PAYE/RTI/EmployerPaymentSummary/{label}/1\">").ok();
    writeln!(xml, "<IRheader><Keys><Key Type=\"TaxOfficeNumber\">{}</Key><Key Type=\"TaxOfficeReference\">{}</Key></Keys><DefaultCurrency>GBP</DefaultCurrency><Sender>Employer</Sender></IRheader>", esc(&office), esc(&reference)).ok();
    writeln!(xml, "<EmployerPaymentSummary><EmpRefs><OfficeNo>{}</OfficeNo><PayeRef>{}</PayeRef><AORef>{}</AORef></EmpRefs><RelatedTaxYear>{label}</RelatedTaxYear><PeriodOfInactivity>no</PeriodOfInactivity>", esc(&office), esc(&reference), esc(&ao)).ok();
    if t.get::<bool, _>("employment_allowance") {
        xml.push_str("<EmpAllceInd>yes</EmpAllceInd>\n");
    }
    writeln!(xml, "<RecoverableAmountsYTD><TaxMonth>{month}</TaxMonth><SMPRecovered>{}</SMPRecovered><SPPRecovered>{}</SPPRecovered><SAPRecovered>{}</SAPRecovered><ShPPRecovered>{}</ShPPRecovered><SPBPRecovered>{}</SPBPRecovered><SNCPRecovered>{}</SNCPRecovered></RecoverableAmountsYTD>",
        money(by("smp") * pct), money(by("spp") * pct), money(by("sap") * pct), money(by("shpp") * pct), money(by("spbp") * pct), money(by("sncp") * pct)).ok();
    xml.push_str("</EmployerPaymentSummary>\n</IRenvelope>\n");
    Ok(xml_file(format!("eps-{label}-m{month}.xml"), xml))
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
    fn national_insurance_numbers() {
        assert!(valid_nino("AB123456C"));
        assert!(valid_nino("ab 12 34 56 c"));
        for bad in ["", "AB123456", "AB123456E", "QQ123456C", "GB123456A", "DA123456A", "AO123456A"] {
            assert!(!valid_nino(bad), "{bad}");
        }
    }

    #[test]
    fn xml_is_escaped() {
        assert_eq!(esc("O'Neil & <Co>"), "O&apos;Neil &amp; &lt;Co&gt;");
    }
}
