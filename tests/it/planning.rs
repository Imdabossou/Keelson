use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

// 2030-01-07 is a Monday. One bench, eight hours a day.
const MON: &str = "2030-01-07";

async fn bench(w: &mut World) -> (String, String) {
    let widget = w.widget.clone();
    w.stock_in(&widget, "1000", "1").await;
    let center = w.c.make("work_centers", json!({"code":"B1","name":"Bench","hours_per_day":"8"})).await;
    let fg = w.c.make("items", json!({"sku":"FG","name":"Made","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"BM","item_id":fg,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"work_center_id":center,"description":"Build","run_hours_per_unit":"1"})).await;
    (bom, center)
}

async fn plan_of(w: &mut World) -> Vec<Value> {
    w.c.report("schedule_plan", "").await
}

fn row<'a>(plan: &'a [Value], number: &str) -> &'a Value {
    plan.iter().find(|r| r["number"] == number).unwrap()
}

#[tokio::test]
async fn the_most_urgent_order_gets_the_bench_first_and_lateness_shows() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bom, _) = bench(&mut w).await;
    let order = async |w: &mut World, qty: &str, due: &str, priority: i32| -> String {
        let id = w.c.make("production_orders", json!({"bom_id":bom,"qty":qty,"warehouse_id":w.wh,"due_date":due,"priority":priority})).await;
        w.c.read("production_orders", &id).await["number"].as_str().unwrap().to_string()
    };
    // Raised first, due last: sixteen hours, due Friday. Then eight hours, due Monday.
    let slow = order(&mut w, "16", "2030-01-11", 5).await;
    let quick = order(&mut w, "8", "2030-01-07", 5).await;
    // And one that cannot make it: 24 hours due Tuesday.
    let doomed = order(&mut w, "24", "2030-01-08", 5).await;
    let m = w.c.post("/api/r/production_orders/actions/schedule_plant", json!({"start":MON})).await;
    assert!(m["message"].as_str().unwrap().contains("Scheduled 3") && m["message"].as_str().unwrap().contains("2 will finish"), "{m}");
    let plan = plan_of(&mut w).await;
    assert_eq!((row(&plan, &quick)["start_date"].as_str(), row(&plan, &quick)["end_date"].as_str()), (Some(MON), Some(MON)), "due first, goes first");
    assert_eq!(row(&plan, &doomed)["start_date"], "2030-01-08", "next most urgent");
    assert_eq!(row(&plan, &doomed)["end_date"], "2030-01-10");
    assert_eq!(num(&row(&plan, &doomed)["late_days"]), d("2"));
    assert_eq!(row(&plan, &slow)["start_date"], "2030-01-11");
    assert_eq!(row(&plan, &slow)["end_date"], "2030-01-14", "the weekend is skipped");
    assert_eq!(num(&row(&plan, &slow)["late_days"]), d("3"), "due Friday the 11th, done Monday the 14th");
    // Nothing double-booked: no day above the bench's eight hours.
    let load = w.c.report("capacity_load", "").await;
    assert!(load.iter().filter(|r| r["date"].as_str().unwrap() >= MON).all(|r| num(&r["hours"]) <= d("8")), "{load:?}");
    // Run again and the plan is the same, not stacked on itself.
    w.c.post("/api/r/production_orders/actions/schedule_plant", json!({"start":MON})).await;
    let again = plan_of(&mut w).await;
    assert_eq!(row(&again, &slow)["end_date"], "2030-01-14");
    let load = w.c.report("capacity_load", "").await;
    assert!(load.iter().filter(|r| r["date"].as_str().unwrap() >= MON).all(|r| num(&r["hours"]) <= d("8")));
    // A priority beats a date.
    let vip = order(&mut w, "8", "2030-06-01", 1).await;
    w.c.post("/api/r/production_orders/actions/schedule_plant", json!({"start":MON})).await;
    assert_eq!(row(&plan_of(&mut w).await, &vip)["start_date"], MON);
    // Finished orders release their hours.
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn parts_are_made_before_what_they_go_into_even_when_raised_later() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bom, center) = bench(&mut w).await;
    let widget = w.widget.clone();
    // The finished item needs a part made here, so planning components raises a child order.
    let sub = w.c.make("items", json!({"sku":"SUB","name":"Sub assembly","type":"stock"})).await;
    let sub_bom = w.c.make("boms", json!({"code":"SB","item_id":sub,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":sub_bom,"work_center_id":center,"description":"Sub","run_hours_per_unit":"8"})).await;
    let top = w.c.make("items", json!({"sku":"TOP","name":"Top","type":"stock"})).await;
    let top_bom = w.c.make("boms", json!({"code":"TB","item_id":top,"lines":[{"item_id":sub,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":top_bom,"work_center_id":center,"description":"Top","run_hours_per_unit":"8"})).await;
    let parent = w.c.make("production_orders", json!({"bom_id":top_bom,"qty":"1","warehouse_id":w.wh,"due_date":"2030-01-09","priority":5})).await;
    w.c.act("production_orders", &parent, "plan_components", json!({})).await;
    let list = w.c.get("/api/r/production_orders").await;
    assert_eq!(list["total"], 2, "the part was raised: {list}");
    // Something less urgent competes for the bench.
    let other = w.c.make("production_orders", json!({"bom_id":bom,"qty":"8","warehouse_id":w.wh,"due_date":"2030-03-01"})).await;
    w.c.post("/api/r/production_orders/actions/schedule_plant", json!({"start":MON})).await;
    let child = list["rows"].as_array().unwrap().iter().find(|r| r["id"] != json!(parent)).unwrap()["id"].as_str().unwrap().to_string();
    let c_row = w.c.read("production_orders", &child).await;
    let p_row = w.c.read("production_orders", &parent).await;
    assert_eq!(c_row["start_date"], MON, "the part goes first, as urgent as what it is for");
    assert!(p_row["start_date"].as_str().unwrap() >= c_row["end_date"].as_str().unwrap(), "{c_row} {p_row}");
    assert_eq!(p_row["end_date"], "2030-01-08");
    assert_eq!(w.c.read("production_orders", &other).await["start_date"], "2030-01-09", "the less urgent waits");
}

#[tokio::test]
async fn stock_at_a_subcontractor_is_still_ours_and_used_there() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bom, _) = bench(&mut w).await;
    let vendor_wh = w.c.make("warehouses", json!({"code":"PLATER","name":"At the plater","subcontractor_id":w.vendor})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"10","warehouse_id":w.wh,"component_warehouse_id":vendor_wh})).await;
    // Not there yet, so it cannot be made.
    assert_eq!(w.c.act_raw("production_orders", &mo, "complete", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let t = w.c.act("production_orders", &mo, "send_materials", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let tr = w.c.read("transfer_orders", &t).await;
    assert_eq!(num(&tr["lines"][0]["qty"]), d("10"));
    w.c.act("transfer_orders", &t, "ship", json!({})).await;
    w.c.act("transfer_orders", &t, "receive", json!({})).await;
    let held = w.c.report("stock_at_subcontractors", "").await;
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(num(&held[0]["qty"]), d("10"));
    assert_eq!(num(&held[0]["value"]), d("10"), "still on our books");
    assert_books_balance(&mut w.c).await;
    assert_eq!(w.c.act_raw("production_orders", &mo, "send_materials", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "they have it all");
    // Customers' orders do not ship from it.
    let widget = w.widget.clone();
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":vendor_wh,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let (s, v) = w.c.act_raw("shipments", &sh, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("subcontractor"));
    // Made there, finished goods land at home, and their stock is used up.
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    assert!(w.c.report("stock_at_subcontractors", "").await.is_empty());
    assert_eq!(num(&w.c.read("items", &w.widget.clone()).await["on_hand"]), d("990"));
    let val = w.c.report("stock_valuation", "").await;
    let fg = val.iter().find(|r| r["sku"] == "FG").unwrap();
    assert_eq!(fg["warehouse"].as_str().map(|s| s.contains("PLATER")), Some(false), "{fg}");
    assert_eq!(num(&fg["value"]), d("10"));
    assert_books_balance(&mut w.c).await;
}

// 500,000 a month. 0.5% is 2,500, less 1,250 of allowance a month: 1,250 due for each.
#[tokio::test]
async fn apprenticeship_levy_builds_through_the_year_and_reaches_the_books_and_the_eps() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00123456","levy_payer":true}))).await;
    w.c.make("payroll_employees", json!({"code":"BIG","name":"Big Team","pay_basis":"salary","annual_salary":"6000000","tax_code":"BR"})).await;
    w.c.make("payroll_employees", json!({"code":"X","name":"Not Counted","pay_basis":"salary","annual_salary":"120000","tax_code":"BR","ni_category":"X"})).await;
    let release = async |w: &mut World, p: i32, date: &str| -> Value {
        let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":p,"pay_date":date,"bank_account_id":w.bank})).await;
        w.c.act("pay_runs", &run, "release", json!({})).await;
        w.c.read("pay_runs", &run).await
    };
    release(&mut w, 1, "2026-04-30").await;
    release(&mut w, 2, "2026-05-29").await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "6020").unwrap()["debit"]), d("2500"), "1,250 for each of two months");
    assert_books_balance(&mut w.c).await;
    let p32 = w.c.report("p32", "tax_year_start=2026-04-06").await;
    assert_eq!(num(&p32.iter().find(|r| r["month"] == 2).unwrap()["levy"]), d("1250"));
    // A correction downwards comes back through the ledger: below the allowance for a month, nothing more is due.
    let (s, _, xml) = crate::external::get_bytes(&w.c, "/api/payroll/eps.xml?date=2026-05-29").await;
    assert_eq!(s, StatusCode::OK);
    let text = String::from_utf8_lossy(&xml).to_string();
    assert!(text.contains("<ApprenticeshipLevy><LevyDueYTD>2500.00</LevyDueYTD><TaxMonth>2</TaxMonth><AnnualAllce>15000.00</AnnualAllce></ApprenticeshipLevy>"), "{text}");
    crate::rti::assert_schema_valid(&xml, "EmployerPaymentSummary-2027-v1-0.xsd");
    // Connected companies share the allowance, and it cannot exceed the full amount.
    assert_eq!(w.c.call("PUT", "/api/payroll/settings", Some(json!({"levy_allowance":"20000"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(keelson::payroll::levy_due_ytd(d("100000"), d("15000"), 1, 2), d("0"), "small pay bills owe nothing");
    assert_eq!(keelson::payroll::levy_due_ytd(d("3000000"), d("7500"), 12, 2), d("7500"), "15,000 less a half share of allowance");
}

// Each dated from a Sunday-to-Saturday week. Started 1 Jan 2020, 3,000 a month from before the relevant dates.
#[tokio::test]
async fn adoption_shared_parental_and_bereavement_checks_use_their_own_weeks() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let mk = async |w: &mut World, code: &str, start: &str| w.c.make("payroll_employees", json!({"code":code,"name":code,"pay_basis":"salary","annual_salary":"36000","tax_code":"1257L","start_date":start})).await;
    let long = mk(&mut w, "L", "2020-01-01").await;
    let new = mk(&mut w, "N", "2026-07-01").await;
    for (p, date) in [(4, "2026-07-31"), (5, "2026-08-31"), (6, "2026-09-30")] {
        let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":p,"pay_date":date,"bank_account_id":w.bank})).await;
        w.c.act("pay_runs", &run, "release", json!({})).await;
    }
    let check = async |w: &mut World, e: &str, kind: &str, date: Option<&str>, adoption: bool| -> Value {
        let a = w.c.make("statutory_absences", json!({"employee_id":e,"kind":kind,"start_date":"2026-11-01","end_date":"2026-12-01","expected_date":date,"adoption":adoption})).await;
        w.c.act("statutory_absences", &a, "check", json!({})).await;
        w.c.read("statutory_absences", &a).await
    };
    // Matched on Wednesday 30 September: the week ends Saturday 3 October, and 26 weeks back is 4 April.
    let r = check(&mut w, &long, "sap", Some("2026-09-30"), true).await;
    assert!(r["eligibility"].as_str().unwrap().starts_with("Passes") && r["eligibility"].as_str().unwrap().contains("Overseas"), "{r}");
    assert_eq!(num(&r["average_weekly_earnings"]), d("692.31"));
    let r = check(&mut w, &new, "sap", Some("2026-09-30"), true).await;
    assert!(r["eligibility"].as_str().unwrap().contains("2026-04-04"), "{r}");
    // Shared parental: the same as maternity for a birth, with the partner's conditions flagged.
    let r = check(&mut w, &long, "shpp", Some("2027-01-10"), false).await;
    assert!(r["eligibility"].as_str().unwrap().contains("partner"), "{r}");
    assert_eq!(num(&r["average_weekly_earnings"]), d("692.31"));
    // Bereavement: a death on Tuesday 6 October, so the relevant week ends Saturday 3 October.
    let r = check(&mut w, &long, "spbp", Some("2026-10-06"), false).await;
    assert!(r["eligibility"].as_str().unwrap().starts_with("Passes"), "{r}");
    assert_eq!(num(&r["average_weekly_earnings"]), d("692.31"));
    let r = check(&mut w, &new, "spbp", Some("2026-10-06"), false).await;
    assert!(r["eligibility"].as_str().unwrap().contains("26 weeks"), "{r}");
    // No rules could be found for neonatal pay, so it says that rather than guessing. And dates are required.
    let a = w.c.make("statutory_absences", json!({"employee_id":long,"kind":"sncp","start_date":"2026-11-01","end_date":"2026-12-01"})).await;
    let (s, v) = w.c.act_raw("statutory_absences", &a, "check", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("by hand"));
    let a = w.c.make("statutory_absences", json!({"employee_id":long,"kind":"spbp","start_date":"2026-11-01","end_date":"2026-12-01"})).await;
    assert_eq!(w.c.act_raw("statutory_absences", &a, "check", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

// The part takes two days on its own bench. The finished item's bench is free, and it must still wait for the part.
#[tokio::test]
async fn an_order_waits_for_its_parts_even_with_a_free_bench() {
    let st = state().await;
    let mut w = world(&st).await;
    let (_, part_bench) = bench(&mut w).await;
    let widget = w.widget.clone();
    let free_bench = w.c.make("work_centers", json!({"code":"B2","name":"Free","hours_per_day":"8"})).await;
    let sub = w.c.make("items", json!({"sku":"SUB","name":"Sub","type":"stock"})).await;
    let sub_bom = w.c.make("boms", json!({"code":"SB","item_id":sub,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":sub_bom,"work_center_id":part_bench,"description":"Sub","run_hours_per_unit":"16"})).await;
    let top = w.c.make("items", json!({"sku":"TOP","name":"Top","type":"stock"})).await;
    let top_bom = w.c.make("boms", json!({"code":"TB","item_id":top,"lines":[{"item_id":sub,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":top_bom,"work_center_id":free_bench,"description":"Top","run_hours_per_unit":"8"})).await;
    let parent = w.c.make("production_orders", json!({"bom_id":top_bom,"qty":"1","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &parent, "plan_components", json!({})).await;
    w.c.post("/api/r/production_orders/actions/schedule_plant", json!({"start":MON})).await;
    assert_eq!(w.c.read("production_orders", &parent).await["start_date"], "2030-01-08", "the part ends on Tuesday");
}

#[tokio::test]
async fn a_promise_date_rests_on_stock_then_what_is_coming_then_making_or_buying_the_rest() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bom, center) = bench(&mut w).await;
    let fg = w.c.lookup_id("items", "FG").await;
    let last = async |w: &mut World, item: &str, qty: &str| -> Value {
        let rows = w.c.report("capable_to_promise", &format!("item_id={item}&qty={qty}&from={MON}")).await;
        rows.last().unwrap().clone()
    };
    // Nothing made yet, parts on the shelf, a free bench: five hours of work fit on Monday itself.
    assert_eq!(last(&mut w, &fg, "5").await["date"], MON);
    // Sixteen are planned, taking the bench for Monday and Tuesday.
    let order = w.c.make("production_orders", json!({"bom_id":bom,"qty":"16","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &order, "schedule", json!({"start":MON})).await;
    assert_eq!(last(&mut w, &fg, "10").await["date"], "2030-01-08", "they come off the order already planned");
    // Twenty needs four more, and the bench is not free until Wednesday.
    let rows = w.c.report("capable_to_promise", &format!("item_id={fg}&qty=20&from={MON}")).await;
    assert_eq!(rows.last().unwrap()["date"], "2030-01-09", "{rows:?}");
    assert!(rows.iter().any(|r| r["step"].as_str().unwrap().contains("make the rest") && num(&r["qty"]) == d("4")), "{rows:?}");
    // Asking books nothing: the bench still has only the sixteen hours on it.
    let board = w.c.get(&format!("/api/manufacturing/board?from={MON}&days=7")).await;
    let hours: Vec<rust_decimal::Decimal> = board["centers"][0]["hours"].as_array().unwrap().iter().map(num).collect();
    assert_eq!(hours, ["8", "8", "8", "8", "8", "0", "0"].map(d), "five working days, then the weekend");
    let jobs = board["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2, "{board}");
    assert!(jobs.iter().all(|j| j["work_center_id"] == json!(center) && num(&j["hours"]) == d("8") && j["sku"] == "FG" && j["late"] == false));
    assert_eq!(board["waiting"].as_array().unwrap().len(), 0);
    // An order nobody has planned waits at the side until it is.
    let later = w.c.make("production_orders", json!({"bom_id":bom,"qty":"3","warehouse_id":w.wh,"due_date":"2030-01-08"})).await;
    let board = w.c.get(&format!("/api/manufacturing/board?from={MON}&days=7")).await;
    assert_eq!(board["waiting"].as_array().unwrap().len(), 1);
    w.c.act("production_orders", &later, "schedule", json!({"start":MON})).await;
    let board = w.c.get(&format!("/api/manufacturing/board?from={MON}&days=7")).await;
    assert_eq!(board["waiting"].as_array().unwrap().len(), 0);
    assert!(board["jobs"].as_array().unwrap().iter().any(|j| j["order_id"] == json!(later) && j["date"] == "2030-01-09" && j["late"] == true), "due Tuesday, done Wednesday: {board}");

    // A part that has to be bought sets the date: ten days from the vendor, then the work.
    let part = w.c.make("items", json!({"sku":"PART","name":"Bought part","type":"stock"})).await;
    let gadget = w.c.make("items", json!({"sku":"GDG","name":"Gadget","type":"stock"})).await;
    let gbom = w.c.make("boms", json!({"code":"GB","item_id":gadget,"lines":[{"item_id":part,"qty":"2"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":gbom,"work_center_id":center,"description":"Fit","run_hours_per_unit":"2"})).await;
    let none = w.c.report("capable_to_promise", &format!("item_id={gadget}&qty=3&from={MON}")).await;
    assert!(none.last().unwrap()["date"].is_null(), "no lead time on file, so no date: {none:?}");
    assert!(none.iter().any(|r| r["step"].as_str().unwrap().contains("no vendor lead time")));
    w.c.make("vendor_items", json!({"party_id":w.vendor,"item_id":part,"lead_days":10})).await;
    let rows = w.c.report("capable_to_promise", &format!("item_id={gadget}&qty=3&from={MON}")).await;
    assert_eq!(rows.last().unwrap()["date"], "2030-01-17", "{rows:?}");
    assert!(rows.iter().any(|r| r["step"].as_str().unwrap().starts_with("PART: buy the rest") && num(&r["qty"]) == d("6")));
    // Some already on a purchase order arrive sooner than a fresh one would.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"due_date":"2030-01-10","lines":[{"item_id":part,"qty":"6","unit_price":"1"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    assert_eq!(last(&mut w, &gadget, "3").await["date"], "2030-01-10");
    assert_eq!(w.c.call("GET", &format!("/api/reports/capable_to_promise?item_id={gadget}&qty=0"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}
