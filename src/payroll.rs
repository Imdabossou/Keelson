//! Payroll: gross to net, posting and payment. Rates are data, so any country's bands can be entered.
//! Filing with a tax authority is separate and not done here.
use crate::calc::{Band, StatRate, TaxCode, cumulative_tax, is_scottish_code, loan_repayment, noncumulative_tax, parse_tax_code, period_contribution, round_dp, statutory_in_period};
use crate::ctx::Ctx;
use crate::documents::fmt_date;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

struct Rate {
    id: Uuid,
    employer: bool,
    cumulative: bool,
    allowance: Decimal,
    applies_to: Option<String>,
    round_down: bool,
    exact_limits: bool,
    pre_tax: bool,
    ni_letters: Option<String>,
    reduces_pay: bool,
    bands: Vec<Band>,
}

/// What on someone's record decides which rates apply to them.
struct Who<'a> {
    plan: Option<&'a str>,
    postgrad: bool,
    pension: bool,
    pension_method: &'a str,
    scottish: bool,
    ni_category: &'a str,
}

/// Whether a rate applies to this person, from what is on their record.
fn applies(rate: &Rate, w: &Who) -> bool {
    if let Some(letters) = &rate.ni_letters {
        return letters.split(',').any(|l| l.trim() == w.ni_category);
    }
    match rate.applies_to.as_deref() {
        None => !(rate.cumulative && w.scottish),
        Some("scotland") => w.scottish,
        Some("pension") => w.pension,
        Some("pension_net") => w.pension && w.pension_method == "net_pay",
        Some("pension_ras") => w.pension && w.pension_method == "relief_at_source",
        Some("pension_sacrifice") => w.pension && w.pension_method == "salary_sacrifice",
        Some("postgraduate") => w.postgrad,
        Some(p) => w.plan.is_some_and(|x| p == format!("plan_{x}")),
    }
}

/// The dates a pay run covers: as entered, or the calendar month or the weeks ending on its pay date.
fn period_dates(pay_date: NaiveDate, periods: i32, start: Option<NaiveDate>, end: Option<NaiveDate>) -> (NaiveDate, NaiveDate) {
    if let (Some(a), Some(b)) = (start, end) {
        return (a, b);
    }
    if periods == 12 {
        let first = pay_date.with_day(1).expect("valid");
        let next = if pay_date.month() == 12 { NaiveDate::from_ymd_opt(pay_date.year() + 1, 1, 1) } else { NaiveDate::from_ymd_opt(pay_date.year(), pay_date.month() + 1, 1) };
        return (first, next.expect("valid").pred_opt().expect("valid"));
    }
    let weeks = match periods {
        26 => 2,
        13 => 4,
        _ => 1,
    };
    (pay_date - chrono::Duration::days(7 * weeks - 1), pay_date)
}

/// The Monday of the week a date falls in.
fn week_of(d: NaiveDate) -> NaiveDate {
    d - chrono::Duration::days(i64::from(d.weekday().num_days_from_monday()))
}

/// How many of a week's unpaid hours are overtime, when some of the week may already have been paid.
fn overtime_in_week(paid: Decimal, unpaid: Decimal, after: Decimal) -> Decimal {
    ((paid + unpaid - after).max(Decimal::ZERO) - (paid - after).max(Decimal::ZERO)).min(unpaid)
}

async fn load_rates(c: &mut PgConnection) -> Result<Vec<Rate>> {
    let rows = sqlx::query("select id, paid_by, method, allowance_annual, applies_to, round_down, exact_limits, pre_tax, ni_letters, reduces_pay from payroll_rates where active order by reduces_pay desc, paid_by desc, pre_tax desc, code").fetch_all(&mut *c).await?;
    let mut out = vec![];
    for r in &rows {
        let id: Uuid = r.get("id");
        let bands = sqlx::query("select from_annual, to_annual, rate from payroll_rate_bands where rate_id = $1 order by from_annual, line_no").bind(id).fetch_all(&mut *c).await?;
        out.push(Rate {
            id,
            employer: r.get::<String, _>("paid_by") == "employer",
            cumulative: r.get::<String, _>("method") == "cumulative_bands",
            allowance: r.get("allowance_annual"),
            applies_to: r.get("applies_to"),
            round_down: r.get("round_down"),
            exact_limits: r.get("exact_limits"),
            pre_tax: r.get("pre_tax"),
            ni_letters: r.get("ni_letters"),
            reduces_pay: r.get("reduces_pay"),
            bands: bands.iter().map(|b| Band { from: b.get("from_annual"), to: b.get("to_annual"), rate: b.get("rate") }).collect(),
        });
    }
    Ok(out)
}

/// Whether someone's salary for the period needs a second look, in words. A salary is a whole period's pay whatever the
/// dates, since what a part of one comes to depends on their contract: so it is pointed out, never quietly changed.
async fn salary_to_check(c: &mut PgConnection, name: &str, start: Option<NaiveDate>, leave: Option<NaiveDate>, from: NaiveDate, to: NaiveDate) -> Result<Vec<String>> {
    let day = chrono::Duration::days(1);
    let mut out = vec![];
    if let Some(d) = leave.filter(|d| *d < to) {
        if d < from {
            out.push(format!("{name} left on {}, before this period, and is still being paid a salary. If they have had their last pay, take them off payroll and calculate again.", fmt_date(d)));
        } else if crate::people::working_days_between(c, d + day, to).await? > Decimal::ZERO {
            out.push(format!("{name} leaves on {}, part way through this period, and has a full period's salary. Take off what they won't work, or add holiday they are owed, under Bonus or adjustment.", fmt_date(d)));
        }
    }
    if let Some(d) = start.filter(|d| *d > from) {
        if d > to {
            out.push(format!("{name} doesn't start until {}, after this period, and is being paid a salary. Take them off payroll until then and calculate again.", fmt_date(d)));
        } else if crate::people::working_days_between(c, from, d - day).await? > Decimal::ZERO {
            out.push(format!("{name} started on {}, part way through this period, and has a full period's salary. Take off what they didn't work under Bonus or adjustment.", fmt_date(d)));
        }
    }
    Ok(out)
}

/// Works out every employee's pay for the run. Safe to repeat until released: entered hours and bonuses stay.
pub async fn calculate(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select status, tax_year_start, period_no, periods_per_year, pay_date, period_start, period_end, pay_group_id from pay_runs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "draft" {
        return rule("Only a draft pay run can be recalculated.");
    }
    let (year, period, periods): (NaiveDate, i32, i32) = (h.get("tax_year_start"), h.get("period_no"), h.get("periods_per_year"));
    // Fifty-two weeks are a day or two short of a year, so a payday on its last days is one more than usual.
    let extra = crate::rti::is_extra_period(period, periods);
    let pay_date: NaiveDate = h.get("pay_date");
    if period > periods && !(extra && (pay_date - year).num_days() >= 364 && year.checked_add_months(chrono::Months::new(12)).is_some_and(|next| pay_date < next)) {
        return rule(if extra {
            format!("Period {period} is only for a payday on the last day of the tax year, or the last two after a 29 February. Check the period number and the pay date.")
        } else {
            format!("Period {period} does not exist in a year of {periods} pay periods.")
        });
    }
    let (from, to) = period_dates(h.get("pay_date"), periods, h.get("period_start"), h.get("period_end"));
    let mut rates = load_rates(c).await?;
    // A UK company's first pay run needs nothing set up: these are the same rates for everyone.
    if rates.is_empty() && ctx.base_currency == "GBP" {
        load_uk_rates(c).await?;
        rates = load_rates(c).await?;
    }
    if rates.is_empty() {
        return rule("Add taxes and deductions first, or load the UK rates under Taxes and deductions.");
    }
    // A run pays one group, or everyone who isn't in one.
    let group: Option<Uuid> = h.get("pay_group_id");
    if let Some(g) = group {
        let every: i32 = sqlx::query_scalar("select periods_per_year from pay_groups where id = $1").bind(g).fetch_one(&mut *c).await?;
        if every != periods {
            return rule(format!("This pay group is paid {every} times a year, and this run is set to {periods}."));
        }
    }
    sqlx::query("delete from pay_run_lines where run_id = $1 and employee_id in (select id from employees where pay_group_id is distinct from $2)").bind(id).bind(group).execute(&mut *c).await?;
    // Someone taken off payroll since this was last worked out isn't paid by it any more, and the run says so.
    let gone: Vec<String> = sqlx::query_scalar("delete from pay_run_lines l using employees e where l.run_id = $1 and e.id = l.employee_id and not (e.payroll_active and e.active) returning e.name").bind(id).fetch_all(&mut *c).await?;
    let mut to_check: Vec<String> = gone.iter().map(|name| format!("{name} is no longer on payroll, so they have been taken out of this run.")).collect();
    // Tax so far is worked out by the period number, so a wrong one takes the wrong tax from everybody.
    if (year.month(), year.day()) == (4, 6) {
        let right = crate::rti::period_of(pay_date, periods);
        if crate::rti::tax_year_start(pay_date) != year {
            to_check.push(format!("The pay date of {} is not in the tax year starting {}, so everyone's tax may be wrong.", fmt_date(pay_date), fmt_date(year)));
        } else if right != period {
            to_check.push(format!("The pay date of {} falls in period {right}, and this run says period {period}, so everyone's tax may be wrong.", fmt_date(pay_date)));
        }
    }
    sqlx::query(
        "insert into pay_run_lines (run_id, employee_id) select $1, e.id from employees e where e.payroll_active and e.active and e.pay_group_id is not distinct from $2
         on conflict (tenant_id, run_id, employee_id) do nothing",
    )
    .bind(id)
    .bind(group)
    .execute(&mut *c)
    .await?;
    let lines = sqlx::query(
        "select l.id, l.employee_id, l.hours, l.overtime_hours, l.extra_pay, e.hours_per_week, e.overtime_after, e.date_of_birth, e.start_date, e.leave_date, e.timesheets_from, e.overtime_multiplier, e.hours_per_day, e.holiday_basis, e.name, e.pay_basis, e.annual_salary, e.hourly_wage, e.tax_code, e.ni_category, e.director, e.director_from, e.pension_refund_due, e.pension_enrolled_on, e.pension_method, e.student_loan_plan, e.postgraduate_loan, e.pension_member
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
        let hourly = l.get::<String, _>("pay_basis") == "hourly";
        let wage: Decimal = l.get("hourly_wage");
        // Approved time not yet paid, however old, from the day this person started being paid from timesheets.
        let (mut sheet_hours, mut sheet_overtime) = (Decimal::ZERO, Decimal::ZERO);
        if let Some(since) = l.get::<Option<NaiveDate>, _>("timesheets_from") {
            let sheets = sqlx::query("select hours, overtime, date from time_entries where employee_id = $1 and status in ('released','billed') and pay_line_id is null and date between $2 and $3 for update").bind(employee).bind(since).bind(to).fetch_all(&mut *c).await?;
            let mut by_week: HashMap<NaiveDate, Decimal> = HashMap::new();
            for t in &sheets {
                if t.get::<bool, _>("overtime") {
                    sheet_overtime += t.get::<Decimal, _>("hours");
                } else {
                    sheet_hours += t.get::<Decimal, _>("hours");
                    *by_week.entry(week_of(t.get("date"))).or_default() += t.get::<Decimal, _>("hours");
                }
            }
            // Past a set number of hours in a week, Monday to Sunday, the rest is overtime without anyone marking it.
            // A week split across two runs counts what the earlier run already paid, so the line falls in the same place.
            if let Some(after) = l.get::<Option<Decimal>, _>("overtime_after") {
                for (monday, unpaid) in &by_week {
                    let paid: Decimal = sqlx::query_scalar("select coalesce(sum(hours), 0)::numeric from time_entries where employee_id = $1 and pay_line_id is not null and not overtime and date between $2 and $3 and date >= $4")
                        .bind(employee)
                        .bind(monday)
                        .bind(*monday + chrono::Duration::days(6))
                        .bind(since)
                        .fetch_one(&mut *c)
                        .await?;
                    let over = overtime_in_week(paid, *unpaid, after);
                    sheet_hours -= over;
                    sheet_overtime += over;
                }
            }
        }
        let worked = l.get::<Option<Decimal>, _>("hours").unwrap_or_default() + sheet_hours;
        let basic = round_dp(if hourly { worked * wage } else { l.get::<Decimal, _>("annual_salary") / Decimal::from(periods) }, dp);
        if !hourly && !basic.is_zero() {
            to_check.extend(salary_to_check(c, &name, l.get("start_date"), l.get("leave_date"), from, to).await?);
            let already: Option<String> = sqlx::query_scalar(
                "select r.number from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = $1 and r.id <> $2 and r.status <> 'draft'
                 and r.tax_year_start = $3 and r.period_no = $4 and r.periods_per_year = $5 and l.basic_pay > 0 order by r.number limit 1",
            )
            .bind(employee)
            .bind(id)
            .bind(year)
            .bind(period)
            .bind(periods)
            .fetch_optional(&mut *c)
            .await?;
            if let Some(other) = already {
                to_check.push(format!("{name} has already had their salary for period {period}, in {other}."));
            }
        }
        let overtime_hours = l.get::<Decimal, _>("overtime_hours") + sheet_overtime;
        if !overtime_hours.is_zero() && wage.is_zero() {
            return rule(format!("{name}: set an hourly wage so overtime can be worked out."));
        }
        let overtime = round_dp(overtime_hours * wage * l.get::<Decimal, _>("overtime_multiplier"), dp);
        // A salary carries on through holiday. Anyone paid by the hour is paid for it at their average rate.
        let irregular = l.get::<String, _>("holiday_basis") == "irregular";
        let (mut holiday_hours, mut holiday) = (Decimal::ZERO, Decimal::ZERO);
        if hourly {
            let requests = sqlx::query("select amount from holiday_requests where employee_id = $1 and status = 'approved' and pay_line_id is null and start_date <= $2 for update").bind(employee).bind(to).fetch_all(&mut *c).await?;
            let per_unit = if irregular { Decimal::ONE } else { l.get::<Decimal, _>("hours_per_day") };
            holiday_hours = requests.iter().map(|r| r.get::<Option<Decimal>, _>("amount").unwrap_or_default() * per_unit).sum();
            if !holiday_hours.is_zero() {
                holiday = round_dp(holiday_hours * average_hourly(c, employee, h.get("pay_date"), periods, id).await?.unwrap_or(wage), dp);
            }
        }
        let accrued = if irregular { crate::people::hours_accrued(worked + overtime_hours) } else { Decimal::ZERO };
        sqlx::query("delete from pay_run_amounts where line_id = $1").bind(line).execute(&mut *c).await?;
        sqlx::query("delete from pay_run_statutory where line_id = $1").bind(line).execute(&mut *c).await?;
        // Statutory pay for any absence overlapping this period. It is taxable pay like any other.
        let absences = sqlx::query(
            "select a.id, a.kind, a.start_date, a.end_date, a.average_weekly_earnings, a.days_per_week, s.weekly_rate, s.percent, s.first_weeks, s.max_weeks
             from statutory_absences a left join statutory_rates s on s.kind = a.kind where a.employee_id = $1 and a.start_date <= $3 and a.end_date >= $2",
        )
        .bind(employee)
        .bind(from)
        .bind(to)
        .fetch_all(&mut *c)
        .await?;
        let mut statutory = Decimal::ZERO;
        for a in &absences {
            let weekly: Option<Decimal> = a.get("weekly_rate");
            let Some(weekly) = weekly else { return rule("Load the statutory pay rates under Taxes and deductions first.") };
            let kind: String = a.get("kind");
            let r = StatRate { weekly, percent: a.get("percent"), first_weeks: a.get("first_weeks"), max_weeks: a.get("max_weeks"), by_qualifying_days: kind == "ssp" };
            let amount = statutory_in_period(r, a.get("average_weekly_earnings"), a.get("start_date"), a.get("end_date"), from, to, a.get("days_per_week"), dp);
            if !amount.is_zero() {
                sqlx::query("insert into pay_run_statutory (line_id, absence_id, kind, amount) values ($1,$2,$3,$4)").bind(line).bind(a.get::<Uuid, _>("id")).bind(&kind).bind(amount).execute(&mut *c).await?;
                statutory += amount;
            }
        }
        let gross = basic + overtime + holiday + round_dp(l.get::<Decimal, _>("extra_pay"), dp) + statutory;
        if gross < Decimal::ZERO {
            return rule(format!("{name}: adjustments take this period's pay below zero."));
        }
        // Once HMRC has been told someone has left, they have been given a P45 and their allowance has gone with it.
        // Someone who has since put off leaving hasn't left.
        let told: Option<NaiveDate> = sqlx::query_scalar(
            "select x.left_on from pay_run_lines x join pay_runs r on r.id = x.run_id join employees e on e.id = x.employee_id
             where x.employee_id = $1 and r.id <> $2 and r.status <> 'draft' and r.pay_date <= $3 and x.left_on is not null and (e.leave_date <= x.left_on or e.leave_date <= $3) and (e.start_date is null or e.start_date <= x.left_on)
             order by r.pay_date desc, x.left_on desc limit 1",
        )
        .bind(employee)
        .bind(id)
        .bind(pay_date)
        .fetch_optional(&mut *c)
        .await?;
        let mut tax_code: Option<String> = l.get("tax_code");
        if let Some(d) = told {
            tax_code = Some(crate::rti::code_after_leaving(tax_code.as_deref()));
            to_check.push(format!("{name} was reported to HMRC as leaving on {}, so this is taxed as a payment after leaving: code 0T, on this payment by itself.", fmt_date(d)));
        }
        sqlx::query("update pay_run_lines set left_on = $2, after_leaving = $3 where id = $1").bind(line).bind(told).bind(told.is_some()).execute(&mut *c).await?;
        let (mut ded, mut er) = (Decimal::ZERO, Decimal::ZERO);
        // Pay and tax so far this tax year, from runs already released.
        let ytd = sqlx::query(
            "select coalesce(sum(l.taxable_pay),0)::numeric as gross, coalesce(sum(l.gross),0)::numeric as ni_pay from pay_run_lines l join pay_runs r on r.id = l.run_id
             where l.employee_id = $1 and r.tax_year_start = $2 and r.status <> 'draft' and r.id <> $3",
        )
        .bind(employee)
        .bind(year)
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
        let plan: Option<String> = l.get("student_loan_plan");
        let scottish = tax_code.as_deref().is_some_and(is_scottish_code);
        let (postgrad, pension): (bool, bool) = (l.get("postgraduate_loan"), l.get("pension_member"));
        let (ni_category, pension_method): (String, String) = (l.get("ni_category"), l.get("pension_method"));
        let director: bool = l.get("director");
        // Opting out in time means contributions come back. The pension rates run once more, in reverse, then stop.
        let refund: bool = l.get("pension_refund_due");
        let who = Who { plan: plan.as_deref(), postgrad, pension: pension || refund, pension_method: &pension_method, scottish, ni_category: &ni_category };
        let mut taxable = gross;
        // Pay given up for a pension leaves before anything else, so tax and National Insurance never see it.
        let mut pay = gross;
        let mut given_up = Decimal::ZERO;
        // Income tax already paid this year counts whichever table it was worked out on. Someone whose code gains or
        // loses its S part way through moves to another table, and tax to date is still tax to date: counted per
        // table, the new one would find nothing paid and charge the whole year again.
        let left_behind: Vec<Uuid> = rates.iter().filter(|r| r.cumulative && !applies(r, &who)).map(|r| r.id).collect();
        let mut carried_over = false;
        // Pre-tax deductions are ordered first, so income tax sees pay after them.
        for rate in rates.iter().filter(|r| applies(r, &who)) {
            let gross_ytd: Decimal = ytd.get::<Decimal, _>("gross") + taxable;
            let is_pension = rate.applies_to.as_deref().is_some_and(|a| a.starts_with("pension"));
            let amount = if refund && is_pension {
                let paid: Decimal = sqlx::query_scalar(
                    "select coalesce(sum(a.amount),0)::numeric from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join pay_runs r on r.id = l.run_id
                     where l.employee_id = $1 and a.rate_id = $2 and r.status <> 'draft' and r.id <> $3",
                )
                .bind(employee)
                .bind(rate.id)
                .bind(id)
                .fetch_one(&mut *c)
                .await?;
                -paid
            } else if rate.cumulative {
                let mut counted = vec![rate.id];
                if !carried_over {
                    counted.extend(&left_behind);
                    carried_over = true;
                }
                let paid: Decimal = sqlx::query_scalar(
                    "select coalesce(sum(a.amount),0)::numeric from pay_run_amounts a join pay_run_lines l on l.id = a.line_id join pay_runs r on r.id = l.run_id
                     where l.employee_id = $1 and a.rate_id = any($2) and r.tax_year_start = $3 and r.status <> 'draft' and r.id <> $4",
                )
                .bind(employee)
                .bind(&counted)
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
                    Some(TaxCode::Flat(p)) => round_dp(taxable * p / Decimal::ONE_HUNDRED, dp),
                    Some(TaxCode::Allowance { annual, cumulative: true }) if !extra => cumulative_tax(gross_ytd, paid, annual, &rate.bands, period, periods, dp),
                    Some(TaxCode::Allowance { annual, .. }) => noncumulative_tax(taxable, annual, &rate.bands, periods, dp),
                    // HMRC's regulatory limit: a K code cannot take more than half of pay, on either basis.
                    Some(TaxCode::Addition { annual, cumulative: true }) if !extra => cumulative_tax(gross_ytd, paid, -annual, &rate.bands, period, periods, dp).min(round_dp(taxable / Decimal::from(2), dp)),
                    Some(TaxCode::Addition { annual, .. }) => noncumulative_tax(taxable, -annual, &rate.bands, periods, dp).min(round_dp(taxable / Decimal::from(2), dp)),
                    None if extra => noncumulative_tax(taxable, rate.allowance, &rate.bands, periods, dp),
                    None => cumulative_tax(gross_ytd, paid, rate.allowance, &rate.bands, period, periods, dp),
                }
            } else if director && rate.ni_letters.is_some() {
                // A director's National Insurance is worked out on the year so far, against the yearly limits, not period by period.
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
                // Appointed part way through the year, the limits shrink to the weeks left, from the weekly figures.
                let from: Option<NaiveDate> = l.get("director_from");
                let bands: Vec<Band> = match from.filter(|f| *f > year) {
                    Some(f) => {
                        let weeks = Decimal::from(52 - (f - year).num_days() / 7);
                        let scale = |x: Decimal| round_dp(x / Decimal::from(52), 0) * weeks;
                        rate.bands.iter().map(|b| Band { from: scale(b.from), to: b.to.map(scale), rate: b.rate }).collect()
                    }
                    None => rate.bands.iter().map(|b| Band { from: b.from, to: b.to, rate: b.rate }).collect(),
                };
                (period_contribution(ytd.get::<Decimal, _>("ni_pay") + pay, &bands, 1, dp) - paid).max(Decimal::ZERO)
            } else if rate.exact_limits {
                rate.bands.iter().map(|b| loan_repayment(pay, b.from, b.rate, periods)).sum()
            } else {
                // Pension contributions follow the salary agreed, even when part of it has been given up to pay them.
                let base = if rate.applies_to.as_deref().is_some_and(|a| a.starts_with("pension")) { gross } else { pay };
                let v = period_contribution(base, &rate.bands, periods, dp);
                if rate.round_down { v.floor() } else { v }
            };
            if rate.pre_tax {
                taxable -= amount;
            }
            if rate.reduces_pay {
                pay -= amount;
                given_up += amount;
            }
            if rate.employer {
                er += amount;
            } else {
                ded += amount;
            }
            sqlx::query("insert into pay_run_amounts (line_id, rate_id, amount) values ($1,$2,$3)").bind(line).bind(rate.id).bind(amount).execute(&mut *c).await?;
        }
        // Giving up pay for a pension must not take what is left below the minimum wage for the hours worked.
        if given_up > Decimal::ZERO {
            let hours = if hourly { worked + overtime_hours } else { l.get::<Option<Decimal>, _>("hours_per_week").unwrap_or(l.get::<Decimal, _>("hours_per_day") * Decimal::from(5)) * Decimal::from(52) / Decimal::from(periods) };
            // Overtime counts at the plain rate: the premium on top is left out, as the rules leave it out.
            let counted = if hourly { basic + round_dp(overtime_hours * wage, dp) } else { basic } - given_up;
            let age = l.get::<Option<NaiveDate>, _>("date_of_birth").map(|b| from.years_since(b).unwrap_or(0) as i32);
            let floor: Option<Decimal> = sqlx::query_scalar("select hourly_rate from minimum_wages where from_age <= $1 order by from_age desc limit 1").bind(age.unwrap_or(200)).fetch_optional(&mut *c).await?;
            if let Some(floor) = floor.filter(|f| hours > Decimal::ZERO && counted < round_dp(*f * hours, dp)) {
                return rule(format!(
                    "{name}: giving up {given_up} for their pension leaves {} an hour over {} hours, below the minimum wage of {} for their age. Pay their pension another way, or check their hours.",
                    round_dp(counted / hours, 2),
                    hours.round_dp(2).normalize(),
                    floor.normalize()
                ));
            }
        }
        let gross = pay;
        let net = gross - ded;
        if net < Decimal::ZERO {
            return rule(format!("{name}: deductions come to more than this period's pay. Check their tax code and pay."));
        }
        sqlx::query("update pay_run_lines set line_no = $2, gross = $3, deductions = $4, employer_cost = $5, net = $6, statutory_pay = $7, taxable_pay = $8, timesheet_hours = $9, timesheet_overtime = $10, holiday_hours = $11, basic_pay = $12, overtime_pay = $13, holiday_pay = $14, holiday_accrued = $15 where id = $1")
            .bind(line)
            .bind(i as i32 + 1)
            .bind(gross)
            .bind(ded)
            .bind(er)
            .bind(net)
            .bind(statutory)
            .bind(taxable)
            .bind(sheet_hours)
            .bind(sheet_overtime)
            .bind(holiday_hours)
            .bind(basic)
            .bind(overtime)
            .bind(holiday)
            .bind(accrued)
            .execute(&mut *c)
            .await?;
        t_gross += gross;
        t_ded += ded;
        t_er += er;
        t_net += net;
    }
    sqlx::query("update pay_runs set gross = $2, deductions = $3, employer_cost = $4, net = $5, to_check = $6, version = version + 1 where id = $1")
        .bind(id)
        .bind(t_gross)
        .bind(t_ded)
        .bind(t_er)
        .bind(t_net)
        .bind(Some(to_check.join("\n")).filter(|t| !t.is_empty()))
        .execute(&mut *c)
        .await?;
    Ok(())
}

/// Average pay per hour over a year's worth of the latest runs in the last 104 weeks, counting only runs with pay in them.
/// Bonuses stay out of it. None if there is no history yet.
async fn average_hourly(c: &mut PgConnection, employee: Uuid, date: NaiveDate, periods: i32, run: Uuid) -> Result<Option<Decimal>> {
    let r = sqlx::query(
        "select coalesce(sum(pay),0)::numeric as pay, coalesce(sum(hours),0)::numeric as hours from (
           select l.basic_pay + l.overtime_pay as pay, coalesce(l.hours,0) + l.timesheet_hours + l.overtime_hours + l.timesheet_overtime as hours
           from pay_run_lines l join pay_runs r on r.id = l.run_id
           where l.employee_id = $1 and r.status <> 'draft' and r.id <> $4 and r.pay_date <= $2 and r.pay_date > $2 - 728 and l.basic_pay + l.overtime_pay > 0
           order by r.pay_date desc limit $3 ) x",
    )
    .bind(employee)
    .bind(date)
    .bind(i64::from(periods))
    .bind(run)
    .fetch_one(&mut *c)
    .await?;
    let hours: Decimal = r.get("hours");
    Ok((hours > Decimal::ZERO).then(|| r.get::<Decimal, _>("pay") / hours))
}

/// Marks the project time this run pays for and returns what it cost the jobs. It takes each person's time up to the
/// end of the period, back to the start of their first pay run here: time from before payroll was run here was paid
/// some other way, and is left for the company to clear.
async fn clear_project_time(c: &mut PgConnection, run: Uuid, to: NaiveDate) -> Result<Decimal> {
    let rows = sqlx::query(
        "select l.employee_id, r.pay_date, r.periods_per_year, r.period_start, r.period_end from pay_run_lines l join pay_runs r on r.id = l.run_id
         where l.employee_id in (select employee_id from pay_run_lines where run_id = $1) and (r.id = $1 or r.status in ('released','paid'))",
    )
    .bind(run)
    .fetch_all(&mut *c)
    .await?;
    let mut first: HashMap<Uuid, NaiveDate> = HashMap::new();
    for r in &rows {
        let (start, _) = period_dates(r.get("pay_date"), r.get("periods_per_year"), r.get("period_start"), r.get("period_end"));
        first.entry(r.get("employee_id")).and_modify(|d| *d = (*d).min(start)).or_insert(start);
    }
    let mut total = Decimal::ZERO;
    for (employee, from) in first {
        let cost: Decimal = sqlx::query_scalar(
            "with done as (update time_entries set wage_run_id = $1 where employee_id = $2 and status in ('released','billed') and wage_run_id is null
                             and journal_id is not null and date >= $3 and date <= $4 returning cost_amount)
             select coalesce(sum(cost_amount), 0)::numeric from done",
        )
        .bind(run)
        .bind(employee)
        .bind(from)
        .bind(to)
        .fetch_one(&mut *c)
        .await?;
        total += cost;
    }
    Ok(total)
}

/// Posts the run: wages and employer costs as expense; net pay and each tax as owed.
pub async fn release(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let to_check = async |c: &mut PgConnection| sqlx::query_scalar::<_, Option<String>>("select to_check from pay_runs where id = $1").bind(id).fetch_one(c).await;
    let seen = to_check(c).await?.unwrap_or_default();
    calculate(c, ctx, id).await?;
    // Nothing worth a second look is first said once it is too late to change.
    let now = to_check(c).await?.unwrap_or_default();
    let new: Vec<&str> = now.lines().filter(|n| !seen.lines().any(|s| s == *n)).collect();
    if !new.is_empty() {
        return rule(format!("{} Press Calculate, check the run, then release it.", new.join(" ")));
    }
    let h = sqlx::query("select number, pay_date, gross, net, tax_year_start, period_no, periods_per_year, period_start, period_end from pay_runs where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    let (number, date): (String, NaiveDate) = (h.get("number"), h.get("pay_date"));
    // What this run paid can't be paid again by the next one.
    let (_, to) = period_dates(date, h.get("periods_per_year"), h.get("period_start"), h.get("period_end"));
    sqlx::query(
        "update time_entries t set pay_line_id = l.id from pay_run_lines l join employees e on e.id = l.employee_id
         where l.run_id = $1 and t.employee_id = l.employee_id and t.status in ('released','billed') and t.pay_line_id is null and t.date >= e.timesheets_from and t.date <= $2",
    )
    .bind(id)
    .bind(to)
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "update holiday_requests q set pay_line_id = l.id, version = q.version + 1 from pay_run_lines l join employees e on e.id = l.employee_id
         where l.run_id = $1 and e.pay_basis = 'hourly' and q.employee_id = l.employee_id and q.status = 'approved' and q.pay_line_id is null and q.start_date <= $2",
    )
    .bind(id)
    .bind(to)
    .execute(&mut *c)
    .await?;
    // The leaving dates that go to HMRC with this run, so that anything paid later is known to come after them.
    let (year, period, periods): (NaiveDate, i32, i32) = (h.get("tax_year_start"), h.get("period_no"), h.get("periods_per_year"));
    let leavers = sqlx::query("select l.id, e.leave_date, e.payroll_active and e.active as more_to_come from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 and e.leave_date is not null and not l.after_leaving")
        .bind(id)
        .fetch_all(&mut *c)
        .await?;
    for l in &leavers {
        let left = crate::rti::leaving_with(l.get("leave_date"), l.get("more_to_come"), year, period, periods, date);
        sqlx::query("update pay_run_lines set left_on = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(left).execute(&mut *c).await?;
    }
    let wages = gl::default_account(c, "wages").await?;
    let net_pay = gl::default_account(c, "net_pay").await?;
    // Time on projects has already cost the job and been set down as wages owed. This run is what pays for it, so
    // that much clears what is owed and only the rest is a new expense: the same labour is never counted twice.
    let on_jobs = clear_project_time(c, id, to).await?;
    let gross: Decimal = h.get("gross");
    let mut lines = vec![Line::new(wages, gross - on_jobs).desc(format!("Gross pay {number}")), Line::new(net_pay, -h.get::<Decimal, _>("net")).desc(format!("Net pay {number}"))];
    if !on_jobs.is_zero() {
        lines.push(Line::new(gl::default_account(c, "labor_accrual").await?, on_jobs).desc(format!("Time on projects paid by {number}")));
    }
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
    let levy = levy_for_run(c, id, date).await?;
    if !levy.is_zero() {
        lines.push(Line::new(gl::default_account(c, "apprenticeship_levy").await?, levy).desc(format!("Apprenticeship Levy {number}")));
        lines.push(Line::new(accounts["liability"], -levy).desc(format!("Apprenticeship Levy {number}")));
    }
    sqlx::query("update pay_runs set levy_amount = $2 where id = $1").bind(id).bind(levy).execute(&mut *c).await?;
    let j = gl::post(c, ctx, Journal { date, description: format!("Payroll {number}"), source: "pay_runs", source_id: Some(id), lines }).await?;
    sqlx::query("update employees set pension_refund_due = false where pension_refund_due and id in (select employee_id from pay_run_lines where run_id = $1)").bind(id).execute(&mut *c).await?;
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
    // Band edges for loans are yearly thresholds, turned into period limits as HMRC publishes them.
    struct R(&'static str, &'static str, &'static str, &'static str, &'static str, Option<&'static str>, bool, bool, bool, &'static [(&'static str, Option<&'static str>, &'static str)]);
    let rates = [
        R("PAYE", "Income tax", "employee", "cumulative_bands", "12570", None, false, false, false, &[("0", Some("37700"), "20"), ("37700", Some("125140"), "40"), ("125140", None, "45")]),
        R("PAYE-S", "Income tax, Scotland", "employee", "cumulative_bands", "12570", Some("scotland"), false, false, false, &[("0", Some("3967"), "19"), ("3967", Some("16956"), "20"), ("16956", Some("31092"), "21"), ("31092", Some("62430"), "42"), ("62430", Some("125140"), "45"), ("125140", None, "48")]),
        R("SL-1", "Student loan, plan 1", "employee", "period_bands", "0", Some("plan_1"), true, true, false, &[("26900", None, "9")]),
        R("SL-2", "Student loan, plan 2", "employee", "period_bands", "0", Some("plan_2"), true, true, false, &[("29385", None, "9")]),
        R("SL-4", "Student loan, plan 4", "employee", "period_bands", "0", Some("plan_4"), true, true, false, &[("33795", None, "9")]),
        R("SL-5", "Student loan, plan 5", "employee", "period_bands", "0", Some("plan_5"), true, true, false, &[("25000", None, "9")]),
        R("PGL", "Postgraduate loan", "employee", "period_bands", "0", Some("postgraduate"), true, true, false, &[("21000", None, "6")]),
        R("PEN-EE", "Pension, employee", "employee", "period_bands", "0", Some("pension_net"), false, false, true, &[("6240", Some("50270"), "5")]),
        // The member pays 80% from net pay, and the scheme claims the other 20% from HMRC, so 5% gross is 4% here.
        R("PEN-RAS", "Pension, employee, relief at source", "employee", "period_bands", "0", Some("pension_ras"), false, false, false, &[("6240", Some("50270"), "4")]),
        R("PEN-ER", "Pension, employer", "employer", "period_bands", "0", Some("pension"), false, false, false, &[("6240", Some("50270"), "3")]),
    ];
    let pension_owed = gl::default_account(c, "pension_liability").await?;
    // Thresholds and rates by category letter, from GOV.UK's employer rates for 2026 to 2027.
    type NiRow<'a> = (&'a str, &'a str, &'a str, &'a str, &'a [(&'a str, Option<&'a str>, &'a str)]);
    let ni: [NiRow; 6] = [
        ("NI-EE", "Employee National Insurance", "employee", "A,F,H,M,N,V", &[("12570", Some("50270"), "8"), ("50270", None, "2")]),
        ("NI-EE-R", "Employee National Insurance, reduced rate", "employee", "B,E,I", &[("12570", Some("50270"), "1.85"), ("50270", None, "2")]),
        ("NI-EE-D", "Employee National Insurance, deferred", "employee", "D,J,L,Z", &[("12570", None, "2")]),
        ("NI-ER", "Employer National Insurance", "employer", "A,B,C,J", &[("5000", None, "15")]),
        ("NI-ER-F", "Employer National Insurance, Freeport or Investment Zone", "employer", "D,E,F,I,K,L,N,S", &[("25000", None, "15")]),
        ("NI-ER-U", "Employer National Insurance, under 21, apprentice or veteran", "employer", "H,M,V,Z", &[("50270", None, "15")]),
    ];
    for (code, name, paid_by, letters, bands) in ni {
        let id: Uuid = sqlx::query_scalar("insert into payroll_rates (code, name, paid_by, method, allowance_annual, ni_letters) values ($1,$2,$3,'period_bands',0,$4) returning id").bind(code).bind(name).bind(paid_by).bind(letters).fetch_one(&mut *c).await?;
        for (i, (from, to, rate)) in bands.iter().enumerate() {
            sqlx::query("insert into payroll_rate_bands (rate_id, line_no, from_annual, to_annual, rate) values ($1,$2,$3::numeric,$4::numeric,$5::numeric)").bind(id).bind(i as i32 + 1).bind(from).bind(to).bind(rate).execute(&mut *c).await?;
        }
    }
    // Pay given up before tax and National Insurance, and paid in by the employer.
    let sac: Uuid = sqlx::query_scalar("insert into payroll_rates (code, name, paid_by, method, allowance_annual, applies_to, reduces_pay, pre_tax, liability_account_id) values ('PEN-SS','Pension, salary sacrifice','employer','period_bands',0,'pension_sacrifice',true,true,$1) returning id").bind(pension_owed).fetch_one(&mut *c).await?;
    sqlx::query("insert into payroll_rate_bands (rate_id, line_no, from_annual, to_annual, rate) values ($1,1,6240,50270,5)").bind(sac).execute(&mut *c).await?;
    for R(code, name, paid_by, method, allowance, applies_to, round_down, exact, pre_tax, bands) in &rates {
        let owed = if applies_to.is_some_and(|a| a.starts_with("pension")) { Some(pension_owed) } else { None };
        let id: Uuid = sqlx::query_scalar("insert into payroll_rates (code, name, paid_by, method, allowance_annual, applies_to, round_down, exact_limits, pre_tax, liability_account_id) values ($1,$2,$3,$4,$5::numeric,$6,$7,$8,$9,$10) returning id")
            .bind(code)
            .bind(name)
            .bind(paid_by)
            .bind(method)
            .bind(allowance)
            .bind(applies_to)
            .bind(round_down)
            .bind(exact)
            .bind(pre_tax)
            .bind(owed)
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
    // Weekly rates and percentages from GOV.UK for 2026 to 2027. Week limits are set in law, not on that page.
    for (kind, name, weekly, percent, first, max, recoverable) in [
        ("ssp", "Statutory Sick Pay", "123.25", "80", 0, 28, false),
        ("smp", "Statutory Maternity Pay", "194.32", "90", 6, 39, true),
        ("sap", "Statutory Adoption Pay", "194.32", "90", 6, 39, true),
        ("spp", "Statutory Paternity Pay", "194.32", "90", 0, 2, true),
        ("shpp", "Statutory Shared Parental Pay", "194.32", "90", 0, 37, true),
        ("spbp", "Statutory Parental Bereavement Pay", "194.32", "90", 0, 2, true),
        ("sncp", "Statutory Neonatal Care Pay", "194.32", "90", 0, 12, true),
    ] {
        sqlx::query("insert into statutory_rates (kind, name, weekly_rate, percent, first_weeks, max_weeks, recoverable) values ($1,$2,$3::numeric,$4::numeric,$5,$6,$7)")
            .bind(kind)
            .bind(name)
            .bind(weekly)
            .bind(percent)
            .bind(first)
            .bind(max)
            .bind(recoverable)
            .execute(&mut *c)
            .await?;
    }
    // The National Living Wage and National Minimum Wage from April 2026, by age.
    for (age, rate) in [(0, "8.00"), (18, "10.85"), (21, "12.71")] {
        sqlx::query("insert into minimum_wages (from_age, hourly_rate) values ($1, $2::numeric) on conflict do nothing").bind(age).bind(rate).execute(&mut *c).await?;
    }
    Ok("Loaded UK income tax, National Insurance, student loans, pensions, statutory pay and the minimum wage for 2026 to 2027. Check them against GOV.UK before paying anyone.".into())
}

#[derive(serde::Deserialize)]
pub struct EmployerSettings {
    pub paye_reference: Option<String>,
    pub accounts_office_ref: Option<String>,
    pub small_employer: Option<bool>,
    pub employment_allowance: Option<bool>,
    pub rti_sender_id: Option<String>,
    pub rti_password: Option<String>,
    pub levy_payer: Option<bool>,
    pub cis_against_paye: Option<bool>,
    pub levy_allowance: Option<Decimal>,
    pub corporation_tax_ref: Option<String>,
}

pub async fn get_settings(ctx: Ctx, axum::extract::State(st): axum::extract::State<crate::AppState>) -> Result<axum::Json<serde_json::Value>> {
    ctx.need("payroll.read")?;
    let mut tx = ctx.begin(&st).await?;
    let v: serde_json::Value = sqlx::query_scalar("select jsonb_build_object('levy_payer', levy_payer, 'cis_against_paye', cis_against_paye, 'levy_allowance', levy_allowance, 'rti_sender_id', rti_sender_id, 'rti_password_set', rti_password_enc is not null, 'paye_reference', paye_reference, 'accounts_office_ref', accounts_office_ref, 'small_employer', small_employer, 'employment_allowance', employment_allowance, 'corporation_tax_ref', corporation_tax_ref) from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(axum::Json(v))
}

pub async fn put_settings(ctx: Ctx, axum::extract::State(st): axum::extract::State<crate::AppState>, axum::Json(b): axum::Json<EmployerSettings>) -> Result<axum::Json<serde_json::Value>> {
    ctx.need("payroll.post")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set paye_reference = coalesce($2, paye_reference), accounts_office_ref = coalesce($3, accounts_office_ref), small_employer = coalesce($4, small_employer), employment_allowance = coalesce($5, employment_allowance) where id = $1")
        .bind(ctx.tenant_id)
        .bind(b.paye_reference)
        .bind(b.accounts_office_ref)
        .bind(b.small_employer)
        .bind(b.employment_allowance)
        .execute(&mut *tx)
        .await?;
    if let Some(allowance) = b.levy_allowance {
        if allowance < Decimal::ZERO || allowance > Decimal::from(15000) {
            return rule("The allowance is up to 15,000, shared between connected companies.");
        }
        sqlx::query("update tenants set levy_allowance = $2 where id = $1").bind(ctx.tenant_id).bind(allowance).execute(&mut *tx).await?;
    }
    if let Some(levy) = b.levy_payer {
        sqlx::query("update tenants set levy_payer = $2 where id = $1").bind(ctx.tenant_id).bind(levy).execute(&mut *tx).await?;
    }
    if let Some(utr) = b.corporation_tax_ref {
        let utr: String = utr.chars().filter(|c| !c.is_whitespace()).collect();
        if !utr.is_empty() && !crate::rti::valid_utr(&utr) {
            return rule("That is not a Corporation Tax reference: it is the ten digit Unique Taxpayer Reference on the company's tax letters.");
        }
        sqlx::query("update tenants set corporation_tax_ref = nullif($2, '') where id = $1").bind(ctx.tenant_id).bind(utr).execute(&mut *tx).await?;
    }
    if let Some(cis) = b.cis_against_paye {
        sqlx::query("update tenants set cis_against_paye = $2 where id = $1").bind(ctx.tenant_id).bind(cis).execute(&mut *tx).await?;
    }
    let (cis, utr): (bool, Option<String>) = sqlx::query_as("select cis_against_paye, corporation_tax_ref from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    if cis && utr.is_none() {
        return rule("HMRC only accepts CIS tax set against PAYE with the company's Corporation Tax reference, so enter that too.");
    }
    if let Some(sender) = b.rti_sender_id {
        sqlx::query("update tenants set rti_sender_id = nullif(trim($2), '') where id = $1").bind(ctx.tenant_id).bind(sender).execute(&mut *tx).await?;
    }
    if let Some(password) = b.rti_password.filter(|p| !p.is_empty()) {
        sqlx::query("update tenants set rti_password_enc = $2 where id = $1").bind(ctx.tenant_id).bind(st.vault.encrypt(&password)?).execute(&mut *tx).await?;
    }
    gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "payroll settings", None, None).await?;
    tx.commit().await?;
    Ok(axum::Json(serde_json::json!({"ok": true})))
}

// ---------- statutory pay checks

/// The Sunday-to-Saturday week a date falls in, as statutory pay counts weeks.
pub fn sunday_of(d: NaiveDate) -> NaiveDate {
    d - chrono::Duration::days(d.weekday().num_days_from_sunday() as i64)
}

/// The 15th week before the expected week, for maternity and paternity pay.
pub fn qualifying_week(expected: NaiveDate) -> (NaiveDate, NaiveDate) {
    let sunday = sunday_of(expected) - chrono::Duration::weeks(15);
    (sunday, sunday + chrono::Duration::days(6))
}

/// Average weekly earnings over the relevant period: the last payday on or before the end date, back to the payday at least eight weeks earlier.
/// Weekly-type pay divides by weeks; monthly pay is multiplied up to a year, then by 52, as HMRC's calculators do.
pub fn average_weekly(pays: &[(NaiveDate, Decimal)], end: NaiveDate, periods: i32, dp: u32) -> Decimal {
    let mut upto: Vec<_> = pays.iter().filter(|p| p.0 <= end).collect();
    upto.sort_by_key(|p| p.0);
    let Some(last) = upto.last().map(|p| p.0) else { return Decimal::ZERO };
    let earlier = last - chrono::Duration::weeks(8);
    let before = upto.iter().map(|p| p.0).filter(|d| *d <= earlier).max();
    let inside: Vec<Decimal> = upto.iter().filter(|p| before.is_none_or(|b| p.0 > b)).map(|p| p.1).collect();
    let total: Decimal = inside.iter().sum();
    if inside.is_empty() {
        return Decimal::ZERO;
    }
    let yearly = total * Decimal::from(periods) / Decimal::from(inside.len() as i64);
    round_dp(yearly / Decimal::from(52), dp)
}

/// Fills in average earnings from pay already run, and says whether the tests are met. A person still decides.
pub async fn check_absence(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<String> {
    let a = sqlx::query("select a.kind, a.employee_id, a.start_date, a.expected_date, a.adoption, e.start_date as employed_from from statutory_absences a join employees e on e.id = a.employee_id where a.id = $1 for update of a").bind(id).fetch_one(&mut *c).await?;
    let kind: String = a.get("kind");
    let start: NaiveDate = a.get("start_date");
    let employed: Option<NaiveDate> = a.get("employed_from");
    let needs_date = |what: &str| -> Result<NaiveDate> {
        a.get::<Option<NaiveDate>, _>("expected_date").ok_or_else(|| AppError::Rule(format!("Enter {what} first.")))
    };
    let adoption: bool = a.get("adoption");
    let matching_week_end = |d: NaiveDate| sunday_of(d) + chrono::Duration::days(6);
    let (end, needs_service) = match (kind.as_str(), adoption) {
        ("smp" | "spp", false) => (qualifying_week(needs_date("the expected week of childbirth")?).1, true),
        // The week the child was matched for adoption, as GOV.UK's adoption and shared parental guides set out.
        ("sap" | "shpp" | "spp", true) => (matching_week_end(needs_date("the date they were matched with the child")?), true),
        ("sap", false) => return rule("Adoption pay is for adoptions. Tick adoption on this record, or use another type."),
        ("shpp", false) => (qualifying_week(needs_date("the expected week of childbirth")?).1, true),
        // The week ending on the Saturday before the week of the death or stillbirth.
        ("spbp", _) => (sunday_of(needs_date("the date of the death or stillbirth")?) - chrono::Duration::days(1), true),
        ("ssp", _) => (start - chrono::Duration::days(1), false),
        _ => return rule("Neonatal care pay is not checked here. GOV.UK's employer rules could not be found when this was built, so check it by hand."),
    };
    let rows = sqlx::query("select r.pay_date, r.periods_per_year, l.gross from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = $1 and r.status <> 'draft' order by r.pay_date").bind(a.get::<Uuid, _>("employee_id")).fetch_all(&mut *c).await?;
    let periods = rows.last().map_or(12, |r| r.get::<i32, _>("periods_per_year"));
    let pays: Vec<(NaiveDate, Decimal)> = rows.iter().map(|r| (r.get("pay_date"), r.get("gross"))).collect();
    let average = average_weekly(&pays, end, periods, ctx.base_dp);
    // £129 a week, from GOV.UK's 2026 to 2027 table. Sick pay has no earnings test since April 2026.
    let lowest = Decimal::from(129);
    let mut problems = vec![];
    if needs_service {
        let latest_start = end - chrono::Duration::weeks(26);
        if employed.is_none_or(|e| e > latest_start) {
            problems.push(format!("needs 26 weeks with you by {end}, so a start date on or before {latest_start}"));
        }
        if average < lowest {
            problems.push(format!("average earnings of {average} are below {lowest} a week"));
        }
    }
    let caveat = match kind.as_str() {
        "shpp" => " Their partner has conditions too, which are for you to check.",
        "sap" => " Overseas adoption and surrogacy have different rules: check those by hand.",
        _ => "",
    };
    let note = if problems.is_empty() { format!("Passes the tests here. Average earnings {average}.{caveat}") } else { format!("Not eligible as things stand: {}.", problems.join("; ")) };
    sqlx::query("update statutory_absences set average_weekly_earnings = $2, eligibility = $3, version = version + 1 where id = $1").bind(id).bind(average).bind(&note).execute(&mut *c).await?;
    Ok(note)
}

// ---------- auto-enrolment

/// Who the rules say must be enrolled today, enrolled, with their letter. Postponed people wait, and those who left the scheme are not put back.
pub async fn enrol_due(c: &mut PgConnection, date: NaiveDate) -> Result<String> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "select e.id from employees e where e.payroll_active and e.active and not e.pension_member and e.pension_opted_out_on is null
           and (e.pension_postponed_until is null or e.pension_postponed_until <= $1)
           and e.date_of_birth is not null and extract(year from age($1::date, e.date_of_birth)) between 22 and 65
           and (case when e.pay_basis = 'salary' then e.annual_salary else e.hourly_wage * 1950 end) >= 10000 order by e.code",
    )
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    for e in &due {
        sqlx::query("update employees set pension_member = true, pension_enrolled_on = $2 where id = $1").bind(e).bind(date).execute(&mut *c).await?;
        sqlx::query("insert into pension_letters (employee_id, kind, date) values ($1,'enrolled',$2)").bind(e).bind(date).execute(&mut *c).await?;
    }
    Ok(format!("Enrolled {} {}.", due.len(), if due.len() == 1 { "person" } else { "people" }))
}

/// Up to three months' wait, which must be told to the person.
pub async fn postpone(c: &mut PgConnection, id: Uuid, date: NaiveDate, until: NaiveDate) -> Result<()> {
    let limit = date.checked_add_months(chrono::Months::new(3)).ok_or_else(|| AppError::Rule("That date is out of range.".into()))?;
    if until > limit || until <= date {
        return rule(format!("Postponement can run up to three months: no later than {limit}."));
    }
    sqlx::query("update employees set pension_postponed_until = $2 where id = $1").bind(id).bind(until).execute(&mut *c).await?;
    sqlx::query("insert into pension_letters (employee_id, kind, date) values ($1,'postponed',$2)").bind(id).bind(date).execute(&mut *c).await?;
    Ok(())
}

/// Within a month of being enrolled, what was paid comes back through the next pay run. After that, they simply stop, and what was paid stays in the pension.
pub async fn opt_out(c: &mut PgConnection, id: Uuid, date: NaiveDate) -> Result<String> {
    let e = sqlx::query("select pension_member, pension_enrolled_on from employees where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if !e.get::<bool, _>("pension_member") {
        return rule("They are not in the pension.");
    }
    let in_time = e.get::<Option<NaiveDate>, _>("pension_enrolled_on").and_then(|d| d.checked_add_months(chrono::Months::new(1))).is_some_and(|l| date <= l);
    sqlx::query("update employees set pension_member = false, pension_opted_out_on = $2, pension_refund_due = $3 where id = $1").bind(id).bind(date).bind(in_time).execute(&mut *c).await?;
    Ok(if in_time { "Opted out in time. The next pay run refunds what was paid.".to_string() } else { "Stopped. What was paid stays in the pension.".to_string() })
}

// ---------- Apprenticeship Levy

/// 0.5% of the pay bill so far this tax year, less the allowance for the months so far, as GOV.UK sets it out. Never below nothing.
pub fn levy_due_ytd(pay_bill_ytd: Decimal, annual_allowance: Decimal, tax_month: i32, dp: u32) -> Decimal {
    let levy = pay_bill_ytd * Decimal::new(5, 3);
    let allowance = annual_allowance * Decimal::from(tax_month) / Decimal::from(12);
    round_dp((levy - allowance).max(Decimal::ZERO), dp)
}

/// Pay subject to employer National Insurance, so letter X is left out. Under-16s are not on a letter here, and cannot be told apart yet.
pub async fn pay_bill_to(c: &mut PgConnection, year: NaiveDate, date: NaiveDate) -> Result<Decimal> {
    Ok(sqlx::query_scalar(
        "select coalesce(sum(l.gross), 0)::numeric from pay_run_lines l join pay_runs r on r.id = l.run_id join employees e on e.id = l.employee_id
         where r.tax_year_start = $1 and r.status <> 'draft' and r.pay_date <= $2 and e.ni_category <> 'X'",
    )
    .bind(year)
    .bind(date)
    .fetch_one(&mut *c)
    .await?)
}

/// What this run adds to the year's levy. The run itself is still a draft here, so its own pay is added in.
async fn levy_for_run(c: &mut PgConnection, id: Uuid, date: NaiveDate) -> Result<Decimal> {
    let t = sqlx::query("select levy_payer, levy_allowance, ks_dp(base_currency) as dp from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    if !t.get::<bool, _>("levy_payer") {
        return Ok(Decimal::ZERO);
    }
    let year = crate::rti::tax_year_start(date);
    let earlier = pay_bill_to(c, year, date).await?;
    let this_run: Decimal = sqlx::query_scalar("select coalesce(sum(l.gross), 0)::numeric from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 and e.ni_category <> 'X'").bind(id).fetch_one(&mut *c).await?;
    let posted: Decimal = sqlx::query_scalar("select coalesce(sum(levy_amount), 0)::numeric from pay_runs where tax_year_start = $1 and status <> 'draft' and id <> $2").bind(year).bind(id).fetch_one(&mut *c).await?;
    let due = levy_due_ytd(earlier + this_run, t.get("levy_allowance"), crate::rti::tax_month(date), t.get::<i32, _>("dp") as u32);
    Ok(due - posted)
}
