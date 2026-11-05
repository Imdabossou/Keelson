use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

struct Job {
    project: String,
    lab: String,
    sub: String,
    mat: String,
    emp: String,
}

async fn job(w: &mut World) -> Job {
    let c = w.customer.clone();
    let project = w.c.make("projects", json!({"code":"J1","name":"Extension","customer_id":c})).await;
    let lab = w.c.make("cost_codes", json!({"code":"LAB","name":"Labour"})).await;
    let sub = w.c.make("cost_codes", json!({"code":"SUB","name":"Subcontract"})).await;
    let mat = w.c.make("cost_codes", json!({"code":"MAT","name":"Materials"})).await;
    let emp = w.c.make("employees", json!({"code":"E","name":"Eli","cost_rate":"20","bill_rate":"50"})).await;
    for (code, cost) in [(&lab, "1000"), (&sub, "5000"), (&mat, "500")] {
        w.c.make("project_budgets", json!({"project_id":project,"cost_code_id":code,"budget_cost":cost})).await;
    }
    Job { project, lab, sub, mat, emp }
}

async fn report(w: &mut World, j: &Job) -> Vec<Value> {
    w.c.report("job_cost", &format!("project_id={}", j.project)).await
}

fn line<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}"))
}

fn figures(r: &Value) -> [rust_decimal::Decimal; 5] {
    [num(&r["revised"]), num(&r["actual"]), num(&r["committed"]), num(&r["projected"]), num(&r["variance"])]
}

async fn time(w: &mut World, j: &Job, code: Option<&str>, hours: &str) -> String {
    let t = w.c.make("time_entries", json!({"employee_id":j.emp,"project_id":j.project,"date":"2026-05-05","hours":hours,"cost_code_id":code,"billable":true})).await;
    w.c.act("time_entries", &t, "release", json!({})).await;
    t
}

#[tokio::test]
async fn job_cost_follows_every_route_money_takes_onto_a_job() {
    let st = state().await;
    let mut w = world(&st).await;
    let j = job(&mut w).await;
    let (std_vendor, wh) = (w.vendor.clone(), w.wh.clone());
    // Labour: 10 hours at 20.
    time(&mut w, &j, Some(&j.lab), "10").await;
    let rows = report(&mut w, &j).await;
    assert_eq!(figures(line(&rows, "Labour")), [d("1000"), d("200"), d("0"), d("1000"), d("0")], "{rows:?}");
    // A subcontract order: nothing spent, all of it promised.
    let svc = w.c.make("items", json!({"sku":"SC","name":"Groundworks","type":"service"})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":std_vendor,"warehouse_id":wh,"project_id":j.project,"lines":[{"item_id":svc,"qty":"10","unit_price":"400","cost_code_id":j.sub}]})).await;
    let rows = report(&mut w, &j).await;
    assert_eq!(num(&line(&rows, "Subcontract")["committed"]), d("0"), "a draft order promises nothing");
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rows = report(&mut w, &j).await;
    assert_eq!(figures(line(&rows, "Subcontract")), [d("5000"), d("0"), d("4000"), d("5000"), d("0")], "{rows:?}");
    // Three received moves that much from promised to spent.
    let r = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await;
    let rid = r["redirect"]["id"].as_str().unwrap().to_string();
    let mut rec = w.c.read("receipts", &rid).await;
    rec["lines"][0]["qty"] = json!("3");
    let (s, m) = w.c.call("PUT", &format!("/api/r/receipts/{rid}"), Some(rec)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    w.c.act("receipts", &rid, "release", json!({})).await;
    let rows = report(&mut w, &j).await;
    assert_eq!(figures(line(&rows, "Subcontract")), [d("5000"), d("1200"), d("2800"), d("5000"), d("0")], "{rows:?}");
    // Billing what arrived doesn't count it again.
    let b = w.c.act("purchase_orders", &po, "create_bill", json!({})).await;
    let bid = b["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("ap_bills", &bid).await["lines"][0]["cost_code_id"], j.sub.as_str(), "the code comes across");
    w.c.act("ap_bills", &bid, "release", json!({})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Subcontract")["actual"]), d("1200"));
    // A bill straight to the job.
    let direct = w.c.make("ap_bills", json!({"party_id":std_vendor,"lines":[{"description":"Skip hire","qty":"1","unit_price":"300","project_id":j.project,"cost_code_id":j.sub}]})).await;
    w.c.act("ap_bills", &direct, "release", json!({})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Subcontract")["actual"]), d("1500"));
    // Materials taken from stock for the job.
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "8").await;
    let issue = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":wh,"date":"2026-05-06","project_id":j.project,"cost_code_id":j.mat,"lines":[{"item_id":widget,"qty":"2"}]})).await;
    w.c.act("stock_docs", &issue, "release", json!({})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Materials")["actual"]), d("16"));
    // Time with no code isn't lost.
    time(&mut w, &j, None, "1").await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "No cost code")["actual"]), d("20"));
    // Every penny on the job is on the report, and the same as project profitability says.
    let rows = report(&mut w, &j).await;
    let total: rust_decimal::Decimal = rows.iter().map(|r| num(&r["actual"])).sum();
    assert_eq!(total, d("1736"), "200 + 1,500 + 16 + 20");
    let prof = w.c.report("project_profitability", "").await;
    assert_eq!(num(&prof.iter().find(|r| r["code"] == "J1").unwrap()["cost"]), total);
    // Undoing a bill takes it off again, code and all.
    w.c.act("ap_bills", &direct, "void", json!({"date":"2026-05-07"})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Subcontract")["actual"]), d("1200"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn forecasts_and_change_orders_move_the_projection() {
    let st = state().await;
    let mut w = world(&st).await;
    let j = job(&mut w).await;
    time(&mut w, &j, Some(&j.lab), "10").await;
    // Someone on site says 1,200 is still to come: 200 spent, so 400 over.
    let rows = w.c.get(&format!("/api/r/project_budgets?filter.project_id={}", j.project)).await;
    let lab_row = rows["rows"].as_array().unwrap().iter().find(|r| r["cost_code_id"] == j.lab.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    let mut rec = w.c.read("project_budgets", &lab_row).await;
    rec["cost_to_complete"] = json!("1200");
    w.c.call("PUT", &format!("/api/r/project_budgets/{lab_row}"), Some(rec)).await;
    let r = report(&mut w, &j).await;
    assert_eq!(figures(line(&r, "Labour")), [d("1000"), d("200"), d("0"), d("1400"), d("-400")], "{r:?}");
    // Spent more than the budget with nothing forecast: nothing more to come, and over by the difference.
    let big = w.c.make("cost_codes", json!({"code":"OTH","name":"Other"})).await;
    w.c.make("project_budgets", json!({"project_id":j.project,"cost_code_id":big,"budget_cost":"100"})).await;
    time(&mut w, &j, Some(&big), "10").await;
    assert_eq!(figures(line(&report(&mut w, &j).await, "Other")), [d("100"), d("200"), d("0"), d("200"), d("-100")]);
    // A forecast can't be lower than what's already promised.
    let (v, wh) = (w.vendor.clone(), w.wh.clone());
    let svc = w.c.make("items", json!({"sku":"SC","name":"Groundworks","type":"service"})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":v,"warehouse_id":wh,"project_id":j.project,"lines":[{"item_id":svc,"qty":"1","unit_price":"2800","cost_code_id":j.sub}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let sub_row = w.c.get(&format!("/api/r/project_budgets?filter.project_id={}", j.project)).await["rows"].as_array().unwrap().iter().find(|r| r["cost_code_id"] == j.sub.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    let mut rec = w.c.read("project_budgets", &sub_row).await;
    rec["cost_to_complete"] = json!("100");
    w.c.call("PUT", &format!("/api/r/project_budgets/{sub_row}"), Some(rec)).await;
    assert_eq!(figures(line(&report(&mut w, &j).await, "Subcontract")), [d("5000"), d("0"), d("2800"), d("2800"), d("2200")]);
    // An approved change raises that code's budget and the project's, once.
    let chg = w.c.make("project_changes", json!({"project_id":j.project,"description":"Extra wall","cost":"500","revenue":"800","cost_code_id":j.sub})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Subcontract")["revised"]), d("5000"), "not until approved");
    w.c.act("project_changes", &chg, "approve", json!({})).await;
    let r = report(&mut w, &j).await;
    assert_eq!((num(&line(&r, "Subcontract")["changes"]), num(&line(&r, "Subcontract")["revised"])), (d("500"), d("5500")));
    // A second change adds to the first.
    let more = w.c.make("project_changes", json!({"project_id":j.project,"description":"Another wall","cost":"100","cost_code_id":j.sub})).await;
    w.c.act("project_changes", &more, "approve", json!({})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "Subcontract")["revised"]), d("5600"));
    // A change for a code with no budget yet starts one.
    let new = w.c.make("cost_codes", json!({"code":"NEW","name":"New work"})).await;
    let c2 = w.c.make("project_changes", json!({"project_id":j.project,"description":"Porch","cost":"70","cost_code_id":new})).await;
    w.c.act("project_changes", &c2, "approve", json!({})).await;
    assert_eq!(num(&line(&report(&mut w, &j).await, "New work")["revised"]), d("70"));
    // Another company sees none of it.
    let mut other = world(&st).await;
    assert_eq!(other.c.report("job_cost", &format!("project_id={}", j.project)).await.len(), 0);
}

#[tokio::test]
async fn rates_on_a_project_beat_the_usual_ones() {
    let st = state().await;
    let mut w = world(&st).await;
    let j = job(&mut w).await;
    let other = w.c.make("projects", json!({"code":"J2","name":"Other","customer_id":w.customer})).await;
    w.c.make("project_rates", json!({"project_id":j.project,"employee_id":j.emp,"cost_rate":"30","bill_rate":"90"})).await;
    let t = time(&mut w, &j, Some(&j.lab), "10").await;
    assert_eq!(num(&w.c.read("time_entries", &t).await["cost_amount"]), d("300"));
    assert_eq!(num(&w.c.read("time_entries", &t).await["bill_amount"]), d("900"));
    let inv = w.c.act("projects", &j.project, "bill_time", json!({})).await;
    let id = inv["redirect"]["id"].as_str().unwrap().to_string();
    let billed = w.c.read("ar_invoices", &id).await;
    assert_eq!(num(&billed["lines"][0]["unit_price"]), d("90"), "{billed}");
    assert_eq!(billed["lines"][0]["cost_code_id"], j.lab.as_str());
    // Elsewhere, the usual rate. Blank means the usual one too.
    let t2 = w.c.make("time_entries", json!({"employee_id":j.emp,"project_id":other,"date":"2026-05-05","hours":"1"})).await;
    w.c.act("time_entries", &t2, "release", json!({})).await;
    assert_eq!(num(&w.c.read("time_entries", &t2).await["cost_amount"]), d("20"));
    let e2 = w.c.make("employees", json!({"code":"F","name":"Fay","cost_rate":"11","bill_rate":"22"})).await;
    w.c.make("project_rates", json!({"project_id":j.project,"employee_id":e2,"bill_rate":"99"})).await;
    let t3 = w.c.make("time_entries", json!({"employee_id":e2,"project_id":j.project,"date":"2026-05-05","hours":"1"})).await;
    w.c.act("time_entries", &t3, "release", json!({})).await;
    assert_eq!(num(&w.c.read("time_entries", &t3).await["cost_amount"]), d("11"));
    assert_eq!(num(&w.c.read("time_entries", &t3).await["bill_amount"]), d("99"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_template_starts_a_project_with_its_plan_but_not_its_history() {
    let st = state().await;
    let mut w = world(&st).await;
    let j = job(&mut w).await;
    let mut rec = w.c.read("projects", &j.project).await;
    rec["is_template"] = json!(true);
    rec["budget_cost"] = json!("6500");
    w.c.call("PUT", &format!("/api/r/projects/{}", j.project), Some(rec)).await;
    w.c.make("project_tasks", json!({"project_id":j.project,"code":"DIG","name":"Dig","budget_hours":"8"})).await;
    w.c.make("project_rates", json!({"project_id":j.project,"employee_id":j.emp,"bill_rate":"90"})).await;
    time(&mut w, &j, Some(&j.lab), "3").await;
    let (s, _) = w.c.act_raw("projects", &j.project, "new_from_template", json!({"name":"No code"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let made = w.c.act("projects", &j.project, "new_from_template", json!({"code":"J9","name":"Second extension","start_date":"2026-09-01"})).await;
    let id = made["redirect"]["id"].as_str().unwrap().to_string();
    let p = w.c.read("projects", &id).await;
    assert_eq!((p["code"].as_str().unwrap(), p["status"].as_str().unwrap(), p["is_template"].as_bool().unwrap(), num(&p["budget_cost"])), ("J9", "planned", false, d("6500")));
    assert_eq!(w.c.get(&format!("/api/r/project_tasks?filter.project_id={id}")).await["total"], json!(1));
    assert_eq!(w.c.get(&format!("/api/r/project_rates?filter.project_id={id}")).await["total"], json!(1));
    let rows = w.c.report("job_cost", &format!("project_id={id}")).await;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| num(&r["actual"]) == d("0")), "{rows:?}");
    // The template itself isn't a job on the reports.
    assert!(w.c.report("project_profitability", "").await.iter().all(|r| r["code"] != "J1"));
    // A code already taken is refused, and the template is untouched.
    let (s, _) = w.c.act_raw("projects", &j.project, "new_from_template", json!({"code":"J9","name":"Again"})).await;
    assert_ne!(s, StatusCode::OK);
    assert_eq!(w.c.read("projects", &j.project).await["is_template"], true);
}

#[tokio::test]
async fn site_paperwork_keeps_to_its_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let j = job(&mut w).await;
    let rfi = w.c.make("project_rfis", json!({"project_id":j.project,"subject":"Lintel size","question":"Which one?"})).await;
    assert!(w.c.read("project_rfis", &rfi).await["number"].as_str().unwrap().starts_with("RFI-"));
    let (s, _) = w.c.act_raw("project_rfis", &rfi, "answer", json!({"answer":" "})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("project_rfis", &rfi, "answer", json!({"answer":"The 150"})).await;
    let r = w.c.read("project_rfis", &rfi).await;
    assert_eq!((r["status"].as_str().unwrap(), r["answer"].as_str().unwrap()), ("answered", "The 150"));
    let (s, _) = w.c.act_raw("project_rfis", &rfi, "answer", json!({"answer":"Changed my mind"})).await;
    assert_ne!(s, StatusCode::OK, "an answer on record stays");
    w.c.act("project_rfis", &rfi, "close", json!({})).await;
    // Submittals go round again at the next revision when rejected.
    let sub = w.c.make("project_submittals", json!({"project_id":j.project,"title":"Window spec"})).await;
    let (s, _) = w.c.act_raw("project_submittals", &sub, "approve", json!({})).await;
    assert_ne!(s, StatusCode::OK, "not submitted yet");
    w.c.act("project_submittals", &sub, "submit", json!({})).await;
    let (s, _) = w.c.act_raw("project_submittals", &sub, "reject", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a reason is needed");
    w.c.act("project_submittals", &sub, "reject", json!({"comments":"Wrong U-value"})).await;
    w.c.act("project_submittals", &sub, "resubmit", json!({})).await;
    let r = w.c.read("project_submittals", &sub).await;
    assert_eq!((r["status"].as_str().unwrap(), num(&r["revision"])), ("draft", d("2")));
    w.c.act("project_submittals", &sub, "submit", json!({})).await;
    w.c.act("project_submittals", &sub, "approve", json!({})).await;
    assert_eq!(w.c.read("project_submittals", &sub).await["status"], "approved");
    // A new revision replaces the old drawing, on that project and number only.
    let a = w.c.make("project_drawings", json!({"project_id":j.project,"drawing_no":"A-01","title":"Plan","revision":"A"})).await;
    let other = w.c.make("project_drawings", json!({"project_id":j.project,"drawing_no":"A-02","title":"Elevation","revision":"A"})).await;
    assert_eq!(w.c.read("project_drawings", &a).await["current"], true);
    let b = w.c.make("project_drawings", json!({"project_id":j.project,"drawing_no":"A-01","title":"Plan","revision":"B"})).await;
    assert_eq!(w.c.read("project_drawings", &a).await["current"], false);
    assert_eq!(w.c.read("project_drawings", &b).await["current"], true);
    assert_eq!(w.c.read("project_drawings", &other).await["current"], true);
    // One report a day for each job.
    w.c.make("daily_reports", json!({"project_id":j.project,"date":"2026-05-05","weather":"Rain","workforce":6,"work_done":"Footings"})).await;
    let (s, _) = w.c.call("POST", "/api/r/daily_reports", Some(json!({"project_id":j.project,"date":"2026-05-05"}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
}
