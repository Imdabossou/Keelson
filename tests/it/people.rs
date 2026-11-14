use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn project(w: &mut World, e: &str) -> (String, String) {
    let c = w.customer.clone();
    let p = w.c.make("projects", json!({"code":format!("P{e}"),"name":"Job","customer_id":c})).await;
    (p, e.to_string())
}

async fn time(w: &mut World, emp: &str, p: &str, date: &str, hours: &str, overtime: bool) -> String {
    let t = w.c.make("time_entries", json!({"employee_id":emp,"project_id":p,"date":date,"hours":hours,"overtime":overtime,"billable":false})).await;
    w.c.act("time_entries", &t, "release", json!({})).await;
    t
}

async fn payroll(st: &keelson::AppState) -> World {
    let mut w = world(st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w
}

async fn hourly(w: &mut World, code: &str, extra: Value) -> String {
    let mut b = json!({"code":code,"name":format!("Person {code}"),"pay_basis":"hourly","hourly_wage":"10","tax_code":"NT","ni_category":"X"});
    for (k, v) in extra.as_object().unwrap() {
        b[k] = v.clone();
    }
    let id = w.c.make("payroll_employees", b).await;
    let mut e = w.c.read("employees", &id).await;
    e["cost_rate"] = json!("10");
    let (s, m) = w.c.call("PUT", &format!("/api/r/employees/{id}"), Some(e)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    id
}

async fn run(w: &mut World, period: i32, date: &str) -> String {
    let b = w.bank.clone();
    w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":period,"pay_date":date,"bank_account_id":b})).await
}

async fn line(w: &mut World, run: &str, emp: &str) -> Value {
    w.c.act("pay_runs", run, "calculate", json!({})).await;
    let r = w.c.get(&format!("/api/r/pay_runs/{run}")).await;
    r["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == emp).cloned().unwrap_or(Value::Null)
}

async fn balance(w: &mut World, code: &str, on: &str) -> Value {
    let r = w.c.get(&format!("/api/reports/holiday_balances?as_of={on}")).await;
    r["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).cloned().unwrap_or_else(|| panic!("{code}: {r}"))
}

async fn request(w: &mut World, emp: &str, from: &str, to: &str, amount: Option<&str>) -> String {
    w.c.make("holiday_requests", json!({"employee_id":emp,"start_date":from,"end_date":to,"amount":amount})).await
}

#[tokio::test]
async fn time_waits_for_approval_when_the_company_asks_for_it_and_never_counts_before() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/admin/company", json!({"timesheet_approval":true})).await;
    assert_eq!(w.c.get("/api/meta").await["timesheet_approval"], true);
    let e = w.c.make("employees", json!({"code":"T1","name":"Tess","cost_rate":"20"})).await;
    let (p, _) = project(&mut w, "A").await;
    let t = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"date":"2026-05-05","hours":"8"})).await;
    let (s, m) = w.c.act_raw("time_entries", &t, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m.to_string().contains("approved"), "{m}");
    let (s, _) = w.c.act_raw("time_entries", &t, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not submitted yet");
    w.c.act("time_entries", &t, "submit", json!({})).await;
    let mut rec = w.c.read("time_entries", &t).await;
    rec["hours"] = json!("80");
    let (s, _) = w.c.call("PUT", &format!("/api/r/time_entries/{t}"), Some(rec)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "submitted time is not edited");
    let hours = |r: &Value| r["rows"].as_array().unwrap().iter().find(|r| r["code"] == "PA").map(|r| num(&r["hours"])).unwrap_or_default();
    let before = w.c.get("/api/reports/project_profitability").await;
    assert_eq!(hours(&before), d("0"), "submitted time isn't on the project yet: {before}");
    let (s, _) = w.c.act_raw("time_entries", &t, "reject", json!({"reason":" "})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a reason is needed");
    w.c.act("time_entries", &t, "reject", json!({"reason":"Wrong job"})).await;
    let back = w.c.read("time_entries", &t).await;
    assert_eq!(back["status"], "draft");
    assert_eq!(back["rejected_reason"], "Wrong job");
    w.c.act("time_entries", &t, "submit", json!({})).await;
    w.c.act("time_entries", &t, "approve", json!({})).await;
    let done = w.c.read("time_entries", &t).await;
    assert_eq!(done["status"], "released");
    assert_eq!(num(&done["cost_amount"]), d("160"));
    assert_eq!(hours(&w.c.get("/api/reports/project_profitability").await), d("8"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn nobody_approves_their_own_time_or_holiday() {
    let st = state().await;
    let mut w = world(&st).await;
    let email = w.c.get("/api/me").await["email"].as_str().unwrap().to_string();
    let me = w.c.make("employees", json!({"code":"ME","name":"Me","email":email.to_uppercase()})).await;
    let (p, _) = project(&mut w, "B").await;
    let t = w.c.make("time_entries", json!({"employee_id":me,"project_id":p,"date":"2026-05-05","hours":"8"})).await;
    w.c.act("time_entries", &t, "submit", json!({})).await;
    for (res, id, action, b) in [("time_entries", t.as_str(), "approve", json!({})), ("time_entries", t.as_str(), "reject", json!({"reason":"x"}))] {
        let (s, m) = w.c.act_raw(res, id, action, b).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{action}");
        assert!(m.to_string().contains("Someone else"), "{m}");
    }
    let h = request(&mut w, &me, "2026-05-05", "2026-05-05", None).await;
    for action in ["approve", "decline"] {
        let (s, m) = w.c.act_raw("holiday_requests", &h, action, json!({})).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{action}");
        assert!(m.to_string().contains("Someone else"), "{m}");
    }
}

#[tokio::test]
async fn overtime_costs_the_job_more_and_timesheets_pay_exactly_once() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let e = hourly(&mut w, "H1", json!({"overtime_multiplier":"1.5","timesheets_from":"2026-04-01"})).await;
    let (p, _) = project(&mut w, "C").await;
    time(&mut w, &e, &p, "2026-03-31", "50", false).await; // before they were paid this way
    time(&mut w, &e, &p, "2026-04-10", "10", false).await;
    let ot = time(&mut w, &e, &p, "2026-04-11", "2", true).await;
    assert_eq!(num(&w.c.read("time_entries", &ot).await["cost_amount"]), d("30"), "2 hours at 10, times 1.5");
    time(&mut w, &e, &p, "2026-05-05", "7", false).await; // next period
    let draft = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"date":"2026-04-12","hours":"99"})).await;
    let a = run(&mut w, 1, "2026-04-30").await;
    let l = line(&mut w, &a, &e).await;
    assert_eq!((num(&l["timesheet_hours"]), num(&l["timesheet_overtime"])), (d("10"), d("2")), "{l}");
    assert_eq!(num(&l["overtime_pay"]), d("30"));
    assert_eq!(num(&l["gross"]), d("130"));
    // Recalculating doesn't double anything, and a draft run claims nothing.
    let again = line(&mut w, &a, &e).await;
    assert_eq!(num(&again["gross"]), d("130"));
    w.c.act("pay_runs", &a, "release", json!({})).await;
    let b = run(&mut w, 2, "2026-05-31").await;
    let l2 = line(&mut w, &b, &e).await;
    assert_eq!(num(&l2["timesheet_hours"]), d("7"), "April has been paid: {l2}");
    // Time approved late is picked up by the next run.
    w.c.act("time_entries", &draft, "release", json!({})).await;
    assert_eq!(num(&line(&mut w, &b, &e).await["timesheet_hours"]), d("106"));
    w.c.act("pay_runs", &b, "release", json!({})).await;
    let c = run(&mut w, 3, "2026-06-30").await;
    assert_eq!(num(&line(&mut w, &c, &e).await["gross"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn the_pay_run_clears_what_project_time_set_down_as_owed_so_labour_is_an_expense_once() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let e = hourly(&mut w, "L1", json!({"timesheets_from":"2026-04-01"})).await;
    let (p, _) = project(&mut w, "L").await;
    let bal = |tb: &Vec<Value>, code: &str| tb.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default();
    time(&mut w, &e, &p, "2026-03-31", "50", false).await; // before payroll was run here: paid some other way
    time(&mut w, &e, &p, "2026-04-10", "10", false).await;
    time(&mut w, &e, &p, "2026-05-05", "7", false).await;
    let late = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"date":"2026-04-12","hours":"3"})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    let (wages0, job0) = (bal(&tb, "6000"), bal(&tb, "5300"));
    assert_eq!(bal(&tb, "2200"), d("-670"), "67 hours at 10 owed");

    let a = run(&mut w, 1, "2026-04-30").await;
    assert_eq!(num(&line(&mut w, &a, &e).await["gross"]), d("100"));
    w.c.act("pay_runs", &a, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert_eq!(bal(&tb, "2200"), d("-570"), "April's ten hours are no longer owed; March and May still are");
    assert_eq!(bal(&tb, "6000"), wages0, "the job already carries this labour, so wages take none of it again");
    assert_eq!(bal(&tb, "5300"), job0);

    // Time approved late is cleared by the run that pays it.
    w.c.act("time_entries", &late, "release", json!({})).await;
    let b = run(&mut w, 2, "2026-05-31").await;
    assert_eq!(num(&line(&mut w, &b, &e).await["gross"]), d("100"), "seven hours of May and three approved late");
    w.c.act("pay_runs", &b, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert_eq!(bal(&tb, "2200"), d("-500"), "only the time from before the first run is left");
    assert_eq!(bal(&tb, "6000"), wages0);
    assert_eq!(bal(&tb, "5300"), job0 + d("30"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn hours_past_the_weekly_line_become_overtime_even_when_the_week_spans_two_runs() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let e = hourly(&mut w, "W1", json!({"overtime_multiplier":"1.5","timesheets_from":"2026-04-01","overtime_after":"40"})).await;
    let (p, _) = project(&mut w, "W").await;
    // The week of Monday 20 April: 45 plain hours, so 5 are overtime. Two more were marked by hand and stay as they are.
    time(&mut w, &e, &p, "2026-04-20", "30", false).await;
    time(&mut w, &e, &p, "2026-04-22", "15", false).await;
    time(&mut w, &e, &p, "2026-04-23", "2", true).await;
    // The week of Monday 27 April: 38 in April's run and 6 in May's. The line is crossed in May, by 4.
    time(&mut w, &e, &p, "2026-04-28", "38", false).await;
    time(&mut w, &e, &p, "2026-05-01", "6", false).await;
    let a = run(&mut w, 1, "2026-04-30").await;
    let l = line(&mut w, &a, &e).await;
    assert_eq!((num(&l["timesheet_hours"]), num(&l["timesheet_overtime"])), (d("78"), d("7")), "{l}");
    assert_eq!(num(&l["gross"]), d("885"), "78 at 10 and 7 at 15");
    w.c.act("pay_runs", &a, "release", json!({})).await;
    let b = run(&mut w, 2, "2026-05-31").await;
    let l2 = line(&mut w, &b, &e).await;
    assert_eq!((num(&l2["timesheet_hours"]), num(&l2["timesheet_overtime"])), (d("2"), d("4")), "{l2}");
    assert_eq!(num(&l2["gross"]), d("80"));
    // With no line set, nothing is worked out: hours are overtime only when marked.
    let plain = hourly(&mut w, "W2", json!({"timesheets_from":"2026-05-01"})).await;
    time(&mut w, &plain, &p, "2026-05-04", "60", false).await;
    let l3 = line(&mut w, &b, &plain).await;
    assert_eq!((num(&l3["timesheet_hours"]), num(&l3["timesheet_overtime"])), (d("60"), d("0")));
}

#[tokio::test]
async fn keyed_hours_add_to_timesheets_and_a_salary_still_gets_its_overtime() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let s = w.c.make("payroll_employees", json!({"code":"S1","name":"Sal","pay_basis":"salary","annual_salary":"12000","tax_code":"NT","ni_category":"X","overtime_multiplier":"2","timesheets_from":"2026-04-01"})).await;
    let n = w.c.make("payroll_employees", json!({"code":"S2","name":"No wage","pay_basis":"salary","annual_salary":"12000","tax_code":"NT","ni_category":"X","timesheets_from":"2026-04-01"})).await;
    let (p, _) = project(&mut w, "D").await;
    time(&mut w, &s, &p, "2026-04-10", "40", false).await;
    let a = run(&mut w, 1, "2026-04-30").await;
    assert_eq!(num(&line(&mut w, &a, &s).await["gross"]), d("1000"), "ordinary hours don't add to a salary");
    time(&mut w, &n, &p, "2026-04-10", "1", true).await;
    let (st_, m) = w.c.act_raw("pay_runs", &a, "calculate", json!({})).await;
    assert_eq!(st_, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("hourly wage"), "{m}");
    let mut rec = w.c.read("payroll_employees", &n).await;
    rec["hourly_wage"] = json!("5");
    let (st_, m) = w.c.call("PUT", &format!("/api/r/payroll_employees/{n}"), Some(rec)).await;
    assert_eq!(st_, StatusCode::OK, "{m}");
    assert_eq!(num(&line(&mut w, &a, &n).await["gross"]), d("1005"));
}

#[tokio::test]
async fn holiday_counts_working_days_and_the_balance_follows() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let ok = w.c.post("/api/r/non_working_days/actions/load_bank_holidays", json!({"region":"england-and-wales"})).await;
    assert!(ok.to_string().contains("24"), "{ok}");
    let e = w.c.make("payroll_employees", json!({"code":"F1","name":"Full","tax_code":"NT","annual_salary":"12000"})).await;
    // Monday is the Spring bank holiday: Monday to Sunday is four days of holiday.
    let h = request(&mut w, &e, "2026-05-25", "2026-05-31", None).await;
    w.c.act("holiday_requests", &h, "approve", json!({})).await;
    assert_eq!(num(&w.c.read("holiday_requests", &h).await["amount"]), d("4"));
    let early = balance(&mut w, "F1", "2026-05-01").await;
    assert_eq!((num(&early["booked"]), num(&early["taken"]), num(&early["left"])), (d("4"), d("0"), d("24")), "{early}");
    let late = balance(&mut w, "F1", "2026-06-01").await;
    assert_eq!((num(&late["booked"]), num(&late["taken"]), num(&late["left"])), (d("0"), d("4"), d("24")));
    // Overlaps, too much, and a request across two years are all refused.
    for (from, to, amount, says) in [("2026-05-29", "2026-06-02", None, "already has"), ("2026-07-01", "2026-07-31", Some("30"), "has 24 left"), ("2026-12-30", "2027-01-05", None, "two leave years")] {
        let r = request(&mut w, &e, from, to, amount).await;
        let (s, m) = w.c.act_raw("holiday_requests", &r, "approve", json!({})).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{from}");
        assert!(m.to_string().contains(says), "{m}");
    }
    // Only bank holidays or a weekend has nothing to take.
    let none = request(&mut w, &e, "2026-08-29", "2026-08-31", None).await;
    let (s, m) = w.c.act_raw("holiday_requests", &none, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("no working days"), "{m}");
    // Carried over, in the year it is dated.
    w.c.make("holiday_adjustments", json!({"employee_id":e,"date":"2026-01-01","amount":"5","reason":"Carried over"})).await;
    assert_eq!(num(&balance(&mut w, "F1", "2026-06-01").await["left"]), d("29"));
    assert_eq!(num(&balance(&mut w, "F1", "2027-06-01").await["left"]), d("28"), "a new year starts afresh");
    w.c.act("holiday_requests", &h, "cancel", json!({})).await;
    assert_eq!(num(&balance(&mut w, "F1", "2026-06-01").await["left"]), d("33"));
    // Part-time: a three-day week counts three days.
    w.c.post("/api/admin/company", json!({"working_days":[1,2,3]})).await;
    let wk = request(&mut w, &e, "2026-06-01", "2026-06-07", None).await;
    w.c.act("holiday_requests", &wk, "approve", json!({})).await;
    assert_eq!(num(&w.c.read("holiday_requests", &wk).await["amount"]), d("3"));
    let (s, _) = w.c.call("POST", "/api/admin/company", Some(json!({"working_days":[]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = w.c.call("POST", "/api/admin/company", Some(json!({"working_days":[8]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // The leave year follows the company's setting.
    w.c.post("/api/admin/company", json!({"holiday_year_month":4})).await;
    let april = balance(&mut w, "F1", "2026-03-31").await;
    assert_eq!(april["year_from"], "2025-04-01");
    assert_eq!(num(&april["adjusted"]), d("5"));
    assert_eq!(num(&balance(&mut w, "F1", "2026-04-01").await["adjusted"]), d("0"));
}

#[tokio::test]
async fn starters_earn_a_share_and_irregular_hours_earn_12_07_percent() {
    let st = state().await;
    let mut w = payroll(&st).await;
    w.c.make("payroll_employees", json!({"code":"N1","name":"New","tax_code":"NT","annual_salary":"12000","start_date":"2026-10-15"})).await;
    assert_eq!(num(&balance(&mut w, "N1", "2026-11-01").await["earned"]), d("7"));
    let e = hourly(&mut w, "I1", json!({"holiday_basis":"irregular"})).await;
    let r = request(&mut w, &e, "2026-08-03", "2026-08-03", None).await;
    let (s, m) = w.c.act_raw("holiday_requests", &r, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("how many hours"), "{m}");
    let a = run(&mut w, 1, "2026-04-30").await;
    line(&mut w, &a, &e).await;
    set_hours(&mut w, &a, &e, "30", "0").await;
    assert_eq!(num(&balance(&mut w, "I1", "2026-05-01").await["earned"]), d("0"), "nothing is earned until the run is real");
    w.c.act("pay_runs", &a, "release", json!({})).await;
    let b = balance(&mut w, "I1", "2026-05-01").await;
    assert_eq!((b["unit"].as_str().unwrap(), num(&b["earned"])), ("hours", d("4")), "30 hours: 3.621, rounded up");
    assert_books_balance(&mut w.c).await;
}

async fn set_hours(w: &mut World, run: &str, emp: &str, hours: &str, overtime: &str) {
    line(w, run, emp).await;
    let r0 = w.c.get(&format!("/api/r/pay_runs/{run}")).await;
    let lines: Vec<Value> = r0["lines"].as_array().unwrap().iter().map(|l| if l["employee_id"] == emp { let mut l = l.clone(); l["hours"] = json!(hours); l["overtime_hours"] = json!(overtime); l } else { l.clone() }).collect();
    let mut b = r0.clone();
    b["lines"] = json!(lines);
    let (s, m) = w.c.call("PUT", &format!("/api/r/pay_runs/{run}"), Some(b)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
}

#[tokio::test]
async fn holiday_is_paid_at_the_average_rate_once_and_salaries_carry_on() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let e = hourly(&mut w, "H2", json!({"overtime_multiplier":"2"})).await;
    let s = w.c.make("payroll_employees", json!({"code":"S3","name":"Sal","tax_code":"NT","ni_category":"X","annual_salary":"12000"})).await;
    // No history: the plain wage. Two days of 7.5 hours at 10.
    let h1 = request(&mut w, &e, "2026-04-07", "2026-04-08", None).await;
    w.c.act("holiday_requests", &h1, "approve", json!({})).await;
    let h9 = request(&mut w, &s, "2026-04-07", "2026-04-08", None).await;
    w.c.act("holiday_requests", &h9, "approve", json!({})).await;
    let a = run(&mut w, 1, "2026-04-30").await;
    set_hours(&mut w, &a, &e, "90", "10").await;
    let l = line(&mut w, &a, &e).await;
    assert_eq!(num(&l["holiday_hours"]), d("15"));
    assert_eq!(num(&l["holiday_pay"]), d("150"));
    assert_eq!(num(&l["gross"]), d("1250"), "900 + 200 overtime + 150 holiday: {l}");
    let sal = line(&mut w, &a, &s).await;
    assert_eq!((num(&sal["holiday_pay"]), num(&sal["gross"])), (d("0"), d("1000")));
    w.c.act("pay_runs", &a, "release", json!({})).await;
    let (st2, m) = w.c.act_raw("holiday_requests", &h1, "cancel", json!({})).await;
    assert_eq!(st2, StatusCode::UNPROCESSABLE_ENTITY, "paid holiday can't just vanish");
    assert!(m.to_string().contains("has been paid"), "{m}");
    // With history: 1,100 for 100 hours is 11 an hour, bonus left out. The first request isn't paid again.
    let h2 = request(&mut w, &e, "2026-05-12", "2026-05-13", None).await;
    w.c.act("holiday_requests", &h2, "approve", json!({})).await;
    // A draft run has paid nobody, so it can't move the average.
    let not_yet = run(&mut w, 9, "2026-04-20").await;
    set_hours(&mut w, &not_yet, &e, "1", "500").await;
    let b = run(&mut w, 2, "2026-05-31").await;
    let l2 = line(&mut w, &b, &e).await;
    assert_eq!(num(&l2["holiday_hours"]), d("15"), "{l2}");
    assert_eq!(num(&l2["holiday_pay"]), d("165"));
    assert_books_balance(&mut w.c).await;
    let slips = {
        w.c.act("pay_runs", &b, "release", json!({})).await;
        w.c.report("payslips", &format!("run_id={a}")).await
    };
    assert!(slips.iter().any(|r| r["item"] == "Of which holiday pay" && num(&r["amount"]) == d("150")), "{slips:?}");
    assert!(slips.iter().any(|r| r["item"] == "Of which overtime" && num(&r["amount"]) == d("200")));
}

#[tokio::test]
async fn pay_groups_keep_weekly_and_monthly_people_in_their_own_runs() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let weekly = w.c.make("pay_groups", json!({"code":"WK","name":"Weekly","periods_per_year":52})).await;
    let m = w.c.make("payroll_employees", json!({"code":"M1","name":"Monthly","tax_code":"NT","ni_category":"X","annual_salary":"12000"})).await;
    let k = w.c.make("payroll_employees", json!({"code":"K1","name":"Weekly","tax_code":"NT","ni_category":"X","annual_salary":"5200","pay_group_id":weekly})).await;
    w.c.make("payroll_employees", json!({"code":"M2","name":"Stays monthly","tax_code":"NT","ni_category":"X","annual_salary":"12000"})).await;
    let monthly = run(&mut w, 1, "2026-04-30").await;
    assert!(line(&mut w, &monthly, &k).await.is_null(), "not in a group's run");
    assert_eq!(num(&line(&mut w, &monthly, &m).await["gross"]), d("1000"));
    let bank = w.bank.clone();
    let wk = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"periods_per_year":52,"pay_date":"2026-04-10","bank_account_id":bank,"pay_group_id":weekly})).await;
    assert_eq!(num(&line(&mut w, &wk, &k).await["gross"]), d("100"));
    assert!(line(&mut w, &wk, &m).await.is_null());
    // Moving someone into the group takes them off the draft they were on, and frequency is checked on the run.
    let mut rec = w.c.read("payroll_employees", &m).await;
    rec["pay_group_id"] = json!(weekly);
    let (s, msg) = w.c.call("PUT", &format!("/api/r/payroll_employees/{m}"), Some(rec)).await;
    assert_eq!(s, StatusCode::OK, "{msg}");
    assert!(line(&mut w, &monthly, &m).await.is_null(), "off the monthly run");
    assert_eq!(num(&line(&mut w, &wk, &m).await["gross"]), d("230.77"), "and on the weekly one: 12,000 / 52");
    // The run has to match how often the group is paid.
    let bad = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"periods_per_year":12,"pay_date":"2026-04-30","bank_account_id":bank,"pay_group_id":weekly})).await;
    let (s, msg) = w.c.act_raw("pay_runs", &bad, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(msg.to_string().contains("52 times"), "{msg}");
}

#[tokio::test]
async fn working_time_and_holiday_stay_within_their_company() {
    let st = state().await;
    let mut a = world(&st).await;
    let e = a.c.make("employees", json!({"code":"X1","name":"Ann"})).await;
    let h = request(&mut a, &e, "2026-05-05", "2026-05-05", None).await;
    let mut b = world(&st).await;
    let (s, _) = b.c.call("GET", &format!("/api/r/holiday_requests/{h}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = b.c.act_raw("holiday_requests", &h, "approve", json!({})).await;
    assert_ne!(s, StatusCode::OK);
    let (s, _) = b.c.call("POST", "/api/r/holiday_requests", Some(json!({"employee_id":e,"start_date":"2026-05-05","end_date":"2026-05-05"}))).await;
    assert_ne!(s, StatusCode::OK);
    let list = b.c.get("/api/r/holiday_requests").await;
    assert_eq!(list["rows"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn cash_flow_names_net_pay_and_keeps_one_other_row() {
    let st = state().await;
    let mut w = payroll(&st).await;
    let e = hourly(&mut w, "CF", json!({"timesheets_from":"2026-04-01"})).await;
    let (p, _) = project(&mut w, "CF").await;
    // Ten hours at 10, on NT and category X: 100 gross and 100 net, under every threshold.
    time(&mut w, &e, &p, "2026-04-10", "10", false).await;
    let r = run(&mut w, 1, "2026-04-30").await;
    assert_eq!(num(&line(&mut w, &r, &e).await["gross"]), d("100"));
    w.c.act("pay_runs", &r, "release", json!({})).await;
    assert_eq!(num(&w.c.read("pay_runs", &r).await["net"]), d("100"));
    w.c.act("pay_runs", &r, "pay", json!({})).await;
    // 500 in from the owner, and 100 moved to a second bank and back out of the first.
    let capital = w.c.lookup_id("accounts", "3000").await;
    let cash = w.c.make("cash_txns", json!({"bank_account_id":w.bank,"date":"2026-04-15","direction":"in","amount":"500","account_id":capital})).await;
    w.c.act("cash_txns", &cash, "release", json!({})).await;
    let second_gl = w.c.lookup_id("accounts", "1010").await;
    let second = w.c.make("bank_accounts", json!({"code":"B2","name":"Savings","account_id":second_gl})).await;
    let t = w.c.make("bank_transfers", json!({"from_bank_account_id":w.bank,"to_bank_account_id":second,"date":"2026-04-20","amount":"100"})).await;
    w.c.act("bank_transfers", &t, "release", json!({})).await;

    let rows = w.c.report("cash_flow", "from=2026-04-01&to=2026-04-30").await;
    let got: Vec<(String, Option<rust_decimal::Decimal>, Option<rust_decimal::Decimal>, rust_decimal::Decimal)> = rows
        .iter()
        .map(|x| {
            let opt = |v: &Value| (!v.is_null()).then(|| num(v));
            (x["name"].as_str().unwrap().to_string(), opt(&x["inflow"]), opt(&x["outflow"]), num(&x["net"]))
        })
        .collect();
    // Opening 0; transfers 100 in and 100 out across the two banks; 500 in; 100 net pay out; closing 400.
    let named: Vec<&str> = got.iter().map(|g| g.0.as_str()).collect();
    assert_eq!(named, ["Opening cash", "Transfers between accounts", "Cash transactions", "Net pay", "Closing cash"], "{rows:?}");
    assert_eq!((got[1].1, got[1].2, got[1].3), (Some(d("100")), Some(d("100")), d("0")));
    assert_eq!(got[2].3, d("500"));
    assert_eq!((got[3].1, got[3].2, got[3].3), (Some(d("0")), Some(d("100")), d("-100")));
    assert_eq!((got[0].3, got[4].3), (d("0"), d("400")));
    assert_books_balance(&mut w.c).await;
}
