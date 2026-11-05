//! Payroll: gross to net, posting and payment. Rates are data, so any country's bands can be entered.
//! Filing with a tax authority is separate and not done here.
use crate::calc::{Band, TaxCode, cumulative_tax, noncumulative_tax, parse_tax_code, period_contribution, round_dp};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

struct Rate {
    id: Uuid,
    employer: bool,
    cumulative: bool,
    allowance: Decimal,
    bands: Vec<Band>,
}

async fn load_rates(c: &mut PgConnection) -> Result<Vec<Rate>> {
    let rows = sqlx::query("select id, paid_by, method, allowance_annual from payroll_rates where active order by paid_by desc, code").fetch_all(&mut *c).await?;
    let mut out = vec![];
    for r in &rows {
        let id: Uuid = r.get("id");
        let bands = sqlx::query("select from_annual, to_annual, rate from payroll_rate_bands where rate_id = $1 order by from_annual, line_no").bind(id).fetch_all(&mut *c).await?;
        out.push(Rate {
            id,
            employer: r.get::<String, _>("paid_by") == "employer",
            cumulative: r.get::<String, _>("method") == "cumulative_bands",
            allowance: r.get("allowance_annual"),
            bands: bands.iter().map(|b| Band { from: b.get("from_annual"), to: b.get("to_annual"), rate: b.get("rate") }).collect(),
        });
    }
    Ok(out)
}

/// Works out every employee's pay for the run. Safe to repeat until released: entered hours and bonuses stay.
pub async fn calculate(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select status, tax_year_start, period_no, periods_per_year from pay_runs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft pay run can be recalculated.");
    }
    let (year, period, periods): (NaiveDate, i32, i32) = (h.get("tax_year_start"), h.get("period_no"), h.get("periods_per_year"));
    if period > periods {
        return rule(format!("Period {period} does not exist in a year of {periods} pay periods."));
    }
    let rates = load_rates(c).await?;
    if rates.is_empty() {
        return rule("Add taxes and deductions first, or load the UK rates under Taxes and deductions.");
    }
    sqlx::query(
        "insert into pay_run_lines (run_id, employee_id) select $1, e.id from employees e where e.payroll_active and e.active
         on conflict (tenant_id, run_id, employee_id) do nothing",
    )
    .bind(id)
    .execute(&mut *c)
    .await?;
    let lines = sqlx::query(
        "select l.id, l.employee_id, l.hours, l.extra_pay, e.name, e.pay_basis, e.annual_salary, e.hourly_wage, e.tax_code
         from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 order by e.code",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    if lines.is_empty() {
        return rule("No employees are marked as on payroll.");
    }
    let dp = ctx.base_dp;
    let (mut t_gross, mut t_ded, mut t_er, mut t_net) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    for (i, l) in lines.iter().enumerate() {
        let line: Uuid = l.get("id");
        let employee: Uuid = l.get("employee_id");
        let name: String = l.get("name");
        let basic = if l.get::<String, _>("pay_basis") == "hourly" {
            let hours = l.get::<Option<Decimal>, _>("hours").unwrap_or_default();
            hours * l.get::<Decimal, _>("hourly_wage")
        } else {
            l.get::<Decimal, _>("annual_salary") / Decimal::from(periods)
        };
        let gross = round_dp(basic + l.get::<Decimal, _>("extra_pay"), dp);
        sqlx::query("delete from pay_run_amounts where line_id = $1").bind(line).execute(&mut *c).await?;
        let tax_code: Option<String> = l.get("tax_code");
        let (mut ded, mut er) = (Decimal::ZERO, Decimal::ZERO);
        // Pay and tax so far this tax year, from runs already released.
        let ytd = sqlx::query(
            "select coalesce(sum(l.gross),0)::numeric as gross from pay_run_lines l join pay_runs r on r.id = l.run_id
             where l.employee_id = $1 and r.tax_year_start = $2 and r.status <> 'draft' and r.id <> $3",
        )
        .bind(employee)
        .bind(year)
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        let gross_ytd: Decimal = ytd.get::<Decimal, _>("gross") + gross;
        for rate in &rates {
            let amount = if rate.cumulative {
                let paid: Decimal = sqlx::query_scalar(
                    "select coalesce(sum(a.amount),0)::numeric from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join pay_runs r on r.id = l.run_id
                     where l.employee_id = $1 and a.rate_id = $2 and r.tax_year_start = $3 and r.status <> 'draft' and r.id <> $4",
                )
                .bind(employee)
                .bind(rate.id)
                .bind(year)
                .bind(id)
                .fetch_one(&mut *c)
                .await?;
                let code = match tax_code.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(t) => Some(parse_tax_code(t).map_err(|e| AppError::Rule(format!("{name}: {e}")))?),
                    None => None,
                };
                match code {
                    Some(TaxCode::NoTax) => Decimal::ZERO,
                    Some(TaxCode::Flat(p)) => round_dp(gross * p / Decimal::ONE_HUNDRED, dp),
                    Some(TaxCode::Allowance { annual, cumulative: false }) => noncumulative_tax(gross, annual, &rate.bands, periods, dp),
                    Some(TaxCode::Allowance { annual, cumulative: true }) => cumulative_tax(gross_ytd, paid, annual, &rate.bands, period, periods, dp),
                    Some(TaxCode::Addition { annual, cumulative: false }) => noncumulative_tax(gross, -annual, &rate.bands, periods, dp),
                    Some(TaxCode::Addition { annual, cumulative: true }) => cumulative_tax(gross_ytd, paid, -annual, &rate.bands, period, periods, dp),
                    None => cumulative_tax(gross_ytd, paid, rate.allowance, &rate.bands, period, periods, dp),
                }
            } else {
                period_contribution(gross, &rate.bands, periods, dp)
            };
            if rate.employer {
                er += amount;
            } else {
                ded += amount;
            }
            sqlx::query("insert into pay_run_amounts (line_id, rate_id, amount) values ($1,$2,$3)").bind(line).bind(rate.id).bind(amount).execute(&mut *c).await?;
        }
        let net = gross - ded;
        if net < Decimal::ZERO {
            return rule(format!("{name}: deductions come to more than this period's pay. Check their tax code and pay."));
        }
        sqlx::query("update pay_run_lines set line_no = $2, gross = $3, deductions = $4, employer_cost = $5, net = $6 where id = $1")
            .bind(line)
            .bind(i as i32 + 1)
            .bind(gross)
            .bind(ded)
            .bind(er)
            .bind(net)
            .execute(&mut *c)
            .await?;
        t_gross += gross;
        t_ded += ded;
        t_er += er;
        t_net += net;
    }
    sqlx::query("update pay_runs set gross = $2, deductions = $3, employer_cost = $4, net = $5, version = version + 1 where id = $1")
        .bind(id)
        .bind(t_gross)
        .bind(t_ded)
        .bind(t_er)
        .bind(t_net)
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Posts the run: wages and employer costs as expense; net pay and each tax as owed.
pub async fn release(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    calculate(c, ctx, id).await?;
    let h = sqlx::query("select number, pay_date, gross, net from pay_runs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    let (number, date): (String, NaiveDate) = (h.get("number"), h.get("pay_date"));
    let wages = gl::default_account(c, "wages").await?;
    let net_pay = gl::default_account(c, "net_pay").await?;
    let mut lines = vec![Line::new(wages, h.get("gross")).desc(format!("Gross pay {number}")), Line::new(net_pay, -h.get::<Decimal, _>("net")).desc(format!("Net pay {number}"))];
    let by_rate = sqlx::query(
        "select r.name, r.paid_by, r.expense_account_id, r.liability_account_id, sum(a.amount) as amount
         from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join payroll_rates r on r.id = a.rate_id
         where l.run_id = $1 group by r.id, r.name, r.paid_by, r.expense_account_id, r.liability_account_id",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let mut accounts: HashMap<&str, Uuid> = HashMap::new();
    accounts.insert("liability", gl::default_account(c, "payroll_liability").await?);
    accounts.insert("employer", gl::default_account(c, "employer_costs").await?);
    for r in &by_rate {
        let name: String = r.get("name");
        let amount: Decimal = r.get("amount");
        let owed = r.get::<Option<Uuid>, _>("liability_account_id").unwrap_or(accounts["liability"]);
        lines.push(Line::new(owed, -amount).desc(format!("{name} {number}")));
        if r.get::<String, _>("paid_by") == "employer" {
            let cost = r.get::<Option<Uuid>, _>("expense_account_id").unwrap_or(accounts["employer"]);
            lines.push(Line::new(cost, amount).desc(format!("{name} {number}")));
        }
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Payroll {number}"), source: "pay_runs", source_id: Some(id), lines }).await?;
    sqlx::query("update pay_runs set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// Records net pay leaving the bank.
pub async fn pay(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query(
        "select r.number, r.status, r.pay_date, r.net, b.account_id, b.currency from pay_runs r join bank_accounts b on b.id = r.bank_account_id where r.id = $1 for update of r",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if h.get::<String, _>("status") != "released" {
        return rule("Release the pay run before recording payment.");
    }
    let currency: String = h.get("currency");
    if currency != ctx.base_currency {
        return rule("Pay from a bank account in the company's base currency.");
    }
    let number: String = h.get("number");
    let net: Decimal = h.get("net");
    let lines = vec![
        Line::new(gl::default_account(c, "net_pay").await?, net).desc(format!("Net pay {number}")),
        Line::new(h.get("account_id"), -net).desc(format!("Net pay {number}")).txn(&currency, -net),
    ];
    let j = gl::post(c, ctx, Journal { date: h.get("pay_date"), description: format!("Pay {number}"), source: "pay_runs", source_id: Some(id), lines }).await?;
    sqlx::query("update pay_runs set status = 'paid', payment_journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// UK income tax and Class 1 National Insurance for 2026 to 2027, from the GOV.UK tables for employers.
pub async fn load_uk_rates(c: &mut PgConnection) -> Result<String> {
    let exists: bool = sqlx::query_scalar("select exists(select 1 from payroll_rates where code in ('PAYE','NI-EE','NI-ER'))").fetch_one(&mut *c).await?;
    if exists {
        return rule("The UK rates are already loaded. Edit them under Taxes and deductions.");
    }
    /// Code, name, who pays, method, allowance, and bands of (from, to, rate).
    type UkRate = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static [(&'static str, Option<&'static str>, &'static str)]);
    let rates: &[UkRate] = &[
        ("PAYE", "Income tax", "employee", "cumulative_bands", "12570", &[("0", Some("37700"), "20"), ("37700", Some("125140"), "40"), ("125140", None, "45")]),
        ("NI-EE", "Employee National Insurance", "employee", "period_bands", "0", &[("12570", Some("50270"), "8"), ("50270", None, "2")]),
        ("NI-ER", "Employer National Insurance", "employer", "period_bands", "0", &[("5000", None, "15")]),
    ];
    for (code, name, paid_by, method, allowance, bands) in rates {
        let id: Uuid = sqlx::query_scalar("insert into payroll_rates (code, name, paid_by, method, allowance_annual) values ($1,$2,$3,$4,$5::numeric) returning id")
            .bind(code)
            .bind(name)
            .bind(paid_by)
            .bind(method)
            .bind(allowance)
            .fetch_one(&mut *c)
            .await?;
        for (i, (from, to, rate)) in bands.iter().enumerate() {
            sqlx::query("insert into payroll_rate_bands (rate_id, line_no, from_annual, to_annual, rate) values ($1,$2,$3::numeric,$4::numeric,$5::numeric)")
                .bind(id)
                .bind(i as i32 + 1)
                .bind(from)
                .bind(to)
                .bind(rate)
                .execute(&mut *c)
                .await?;
        }
    }
    Ok("Loaded UK income tax and National Insurance for 2026 to 2027. Check them against GOV.UK before paying anyone.".into())
}
