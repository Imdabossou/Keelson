//! Holiday, the working week and timesheet approval.
use crate::calc::round_dp;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// The leave year a date falls in, from the company's chosen first month.
pub fn leave_year(on: NaiveDate, first_month: u32) -> (NaiveDate, NaiveDate) {
    let start_year = if on.month() >= first_month { on.year() } else { on.year() - 1 };
    let from = NaiveDate::from_ymd_opt(start_year, first_month, 1).unwrap_or(on);
    let to = NaiveDate::from_ymd_opt(start_year + 1, first_month, 1).and_then(|d| d.pred_opt()).unwrap_or(on);
    (from, to)
}

fn months_between(from: NaiveDate, to: NaiveDate) -> i32 {
    (to.year() - from.year()) * 12 + to.month() as i32 - from.month() as i32 + 1
}

/// A part year earns a twelfth for each month, counting the month someone starts or leaves, rounded up to a half day.
pub fn days_earned(whole_year: Decimal, year: (NaiveDate, NaiveDate), started: Option<NaiveDate>, left: Option<NaiveDate>) -> Decimal {
    let from = started.filter(|s| *s > year.0).unwrap_or(year.0);
    let to = left.filter(|l| *l < year.1).unwrap_or(year.1);
    if to < from {
        return Decimal::ZERO;
    }
    let months = months_between(from, to);
    if months >= 12 {
        return whole_year;
    }
    let share = whole_year * Decimal::from(months) / Decimal::from(12);
    (share * Decimal::from(2)).ceil() / Decimal::from(2)
}

/// Leave earned by someone on irregular hours: 12.07% of the hours worked in a pay period, to the nearest hour.
pub fn hours_accrued(worked: Decimal) -> Decimal {
    round_dp(worked * Decimal::new(1207, 2) / Decimal::ONE_HUNDRED, 0)
}

pub async fn working_days_between(c: &mut PgConnection, from: NaiveDate, to: NaiveDate) -> Result<Decimal> {
    let days: i64 = sqlx::query_scalar(
        "select count(*) from generate_series($1::date, $2::date, interval '1 day') d cross join tenants t
         where t.id = app_tenant() and extract(isodow from d)::int = any(t.working_days)
           and not exists (select 1 from non_working_days n where n.date = d::date)",
    )
    .bind(from)
    .bind(to)
    .fetch_one(&mut *c)
    .await?;
    Ok(Decimal::from(days))
}

async fn first_month(c: &mut PgConnection) -> Result<u32> {
    let m: i32 = sqlx::query_scalar("select holiday_year_month from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    Ok(m as u32)
}

/// Where each person stands in the leave year a date falls in. Days, or hours for anyone on irregular hours.
pub async fn holiday_rows(c: &mut PgConnection, on: NaiveDate, only: Option<Uuid>) -> Result<Vec<Value>> {
    let year = leave_year(on, first_month(c).await?);
    let rows = sqlx::query(
        "select e.id, e.code, e.name, e.holiday_basis, e.holiday_days, e.start_date, e.leave_date,
                coalesce((select sum(l.holiday_accrued) from pay_run_lines l join pay_runs r on r.id = l.run_id where l.employee_id = e.id and r.status <> 'draft' and r.pay_date between $1 and $2), 0)::numeric as accrued,
                coalesce((select sum(a.amount) from holiday_adjustments a where a.employee_id = e.id and a.date between $1 and $2), 0)::numeric as adjusted,
                coalesce((select sum(h.amount) from holiday_requests h where h.employee_id = e.id and h.status = 'approved' and h.start_date between $1 and $2 and h.start_date <= $3), 0)::numeric as taken,
                coalesce((select sum(h.amount) from holiday_requests h where h.employee_id = e.id and h.status = 'approved' and h.start_date between $1 and $2 and h.start_date > $3), 0)::numeric as booked
         from employees e where e.active and (e.payroll_active or $4::uuid is not null) and ($4::uuid is null or e.id = $4) order by e.code",
    )
    .bind(year.0)
    .bind(year.1)
    .bind(on)
    .bind(only)
    .fetch_all(&mut *c)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            let basis: String = r.get("holiday_basis");
            let earned = if basis == "irregular" { r.get("accrued") } else { days_earned(r.get("holiday_days"), year, r.get("start_date"), r.get("leave_date")) };
            let (adjusted, taken, booked): (Decimal, Decimal, Decimal) = (r.get("adjusted"), r.get("taken"), r.get("booked"));
            json!({
                "id": r.get::<Uuid, _>("id"), "code": r.get::<String, _>("code"), "name": r.get::<String, _>("name"),
                "unit": if basis == "irregular" { "hours" } else { "days" },
                "year_from": year.0, "year_to": year.1, "earned": earned, "adjusted": adjusted, "taken": taken, "booked": booked,
                "left": earned + adjusted - taken - booked,
            })
        })
        .collect())
}

/// Nobody approves their own time or holiday. The person is matched to a sign-in by email.
async fn not_own(c: &mut PgConnection, ctx: &Ctx, employee: Uuid, what: &str) -> Result<()> {
    let own: bool = sqlx::query_scalar("select exists(select 1 from employees e join users u on lower(u.email) = lower(e.email) where e.id = $1 and u.id = $2)").bind(employee).bind(ctx.user_id).fetch_one(&mut *c).await?;
    if own {
        return rule(format!("Someone else has to approve your own {what}."));
    }
    Ok(())
}

pub async fn approve_holiday(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select r.status, r.employee_id, r.start_date, r.end_date, r.amount, e.name, e.holiday_basis from holiday_requests r join employees e on e.id = r.employee_id where r.id = $1 for update of r").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "requested" {
        return rule("Only a request that is waiting can be approved.");
    }
    let (employee, start, end): (Uuid, NaiveDate, NaiveDate) = (h.get("employee_id"), h.get("start_date"), h.get("end_date"));
    not_own(c, ctx, employee, "holiday").await?;
    let first = first_month(c).await?;
    if leave_year(start, first) != leave_year(end, first) {
        return rule("This runs across two leave years, which have separate allowances. Make it two requests.");
    }
    let overlap: bool = sqlx::query_scalar("select exists(select 1 from holiday_requests where employee_id = $1 and status = 'approved' and id <> $2 and start_date <= $4 and end_date >= $3)").bind(employee).bind(id).bind(start).bind(end).fetch_one(&mut *c).await?;
    if overlap {
        return rule("This person already has holiday approved on some of these dates.");
    }
    let amount = match h.get::<Option<Decimal>, _>("amount") {
        Some(a) => a,
        None if h.get::<String, _>("holiday_basis") == "irregular" => return rule("Enter how many hours this is: this person is on irregular hours."),
        None => working_days_between(c, start, end).await?,
    };
    if amount <= Decimal::ZERO {
        return rule("These dates have no working days in them.");
    }
    let left = holiday_rows(c, start, Some(employee)).await?.first().and_then(|r| r["left"].to_string().trim_matches('"').parse::<Decimal>().ok()).unwrap_or_default();
    if amount > left {
        return rule(format!("{} has {} left this leave year, and this request is for {}. Add an adjustment if more has been agreed.", h.get::<String, _>("name"), left.normalize(), amount.normalize()));
    }
    sqlx::query("update holiday_requests set status = 'approved', amount = $2, version = version + 1 where id = $1").bind(id).bind(amount).execute(&mut *c).await?;
    Ok(())
}

pub async fn decline_holiday(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let h = sqlx::query("select status, employee_id from holiday_requests where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if h.get::<String, _>("status") != "requested" {
        return rule("Only a request that is waiting can be declined.");
    }
    not_own(c, ctx, h.get("employee_id"), "holiday").await?;
    sqlx::query("update holiday_requests set status = 'declined', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

pub async fn cancel_holiday(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let h = sqlx::query("select status, pay_line_id from holiday_requests where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if !matches!(h.get::<String, _>("status").as_str(), "requested" | "approved") {
        return rule("This request is already closed.");
    }
    if h.get::<Option<Uuid>, _>("pay_line_id").is_some() {
        return rule("This holiday has been paid. Correct it with an adjustment on the next pay run.");
    }
    sqlx::query("update holiday_requests set status = 'cancelled', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

pub async fn load_bank_holidays(c: &mut PgConnection, region: &str) -> Result<String> {
    let Some(dates) = crate::bank_holidays::dates(region) else {
        return rule("Choose England and Wales, Scotland or Northern Ireland.");
    };
    let mut added = 0;
    for (date, name) in dates {
        let date: NaiveDate = date.parse().map_err(|_| crate::error::AppError::Rule("A bank holiday date could not be read.".into()))?;
        added += sqlx::query("insert into non_working_days (date, name) values ($1, $2) on conflict (tenant_id, date) do nothing").bind(date).bind(*name).execute(&mut *c).await?.rows_affected();
    }
    Ok(format!("Added {added} bank holidays, up to the end of 2028."))
}

pub async fn submit_time(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let n = sqlx::query("update time_entries set status = 'submitted', rejected_reason = null, version = version + 1 where id = $1 and status = 'draft'").bind(id).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only a draft time entry can be submitted.");
    }
    Ok(())
}

pub async fn check_time_approver(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let employee: Uuid = sqlx::query_scalar("select employee_id from time_entries where id = $1").bind(id).fetch_one(&mut *c).await?;
    not_own(c, ctx, employee, "time").await
}

pub async fn reject_time(c: &mut PgConnection, ctx: &Ctx, id: Uuid, reason: &str) -> Result<()> {
    check_time_approver(c, ctx, id).await?;
    if reason.trim().is_empty() {
        return rule("Say why, so it can be put right.");
    }
    let n = sqlx::query("update time_entries set status = 'draft', rejected_reason = $2, version = version + 1 where id = $1 and status = 'submitted'").bind(id).bind(reason).execute(&mut *c).await?.rows_affected();
    if n == 0 {
        return rule("Only a submitted time entry can be sent back.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }
    #[test]
    fn a_leave_year_starts_in_the_chosen_month() {
        assert_eq!(leave_year(d("2026-03-31"), 4), (d("2025-04-01"), d("2026-03-31")));
        assert_eq!(leave_year(d("2026-04-01"), 4), (d("2026-04-01"), d("2027-03-31")));
        assert_eq!(leave_year(d("2026-12-31"), 1), (d("2026-01-01"), d("2026-12-31")));
    }
    #[test]
    fn part_years_follow_the_published_examples() {
        let year = (d("2026-01-01"), d("2026-12-31"));
        let days = Decimal::from(28);
        assert_eq!(days_earned(days, year, None, None), days);
        // Three months of 28 days is 7.
        assert_eq!(days_earned(days, year, Some(d("2026-10-01")), None), Decimal::from(7));
        // One month is 2.33, rounded up to the half day.
        assert_eq!(days_earned(days, year, None, Some(d("2026-01-20"))), Decimal::new(25, 1));
        assert_eq!(days_earned(days, year, Some(d("2027-02-01")), None), Decimal::ZERO);
    }
    #[test]
    fn irregular_hours_earn_as_published() {
        assert_eq!(hours_accrued(Decimal::from(30)), Decimal::from(4));
        assert_eq!(hours_accrued(Decimal::from(4)), Decimal::ZERO);
    }
}
