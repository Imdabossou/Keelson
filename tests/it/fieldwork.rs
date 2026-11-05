use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn tech(w: &mut World, code: &str) -> String {
    w.c.make("employees", json!({"code":code,"name":format!("Tech {code}"),"is_technician":true})).await
}

async fn job(w: &mut World, skill: Option<&str>) -> String {
    let p = w.customer.clone();
    w.c.make("service_orders", json!({"party_id":p,"date":"2026-11-10","required_skill_id":skill,"description":"Boiler"})).await
}

async fn book(w: &mut World, order: &str, emp: &str, day: &str, vehicle: Option<&str>) -> (StatusCode, Value) {
    w.c.call("POST", "/api/r/service_appointments", Some(json!({"order_id":order,"employee_id":emp,"vehicle_id":vehicle,"starts_at":format!("{day}T09:00:00Z"),"ends_at":format!("{day}T11:00:00Z")}))).await
}

#[tokio::test]
async fn a_job_only_goes_to_someone_who_holds_what_it_needs_on_that_day() {
    let st = state().await;
    let mut w = world(&st).await;
    let gas = w.c.make("skills", json!({"code":"GAS","name":"Gas Safe"})).await;
    let (a, b, c) = (tech(&mut w, "A").await, tech(&mut w, "B").await, tech(&mut w, "C").await);
    w.c.make("employee_skills", json!({"employee_id":a,"skill_id":gas,"licence_no":"123"})).await;
    w.c.make("employee_skills", json!({"employee_id":c,"skill_id":gas,"expires_on":"2026-11-15"})).await;
    let order = job(&mut w, Some(&gas)).await;
    let (s, m) = book(&mut w, &order, &b, "2026-11-10", None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m.to_string().contains("Gas Safe"), "{m}");
    // Still good on the 15th, run out by the 16th.
    let (s, m) = book(&mut w, &order, &c, "2026-11-16", None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert_eq!(book(&mut w, &order, &c, "2026-11-15", None).await.0, StatusCode::OK);
    assert_eq!(book(&mut w, &order, &a, "2026-11-10", None).await.0, StatusCode::OK);
    // A job needing nothing goes to anyone.
    let plain = job(&mut w, None).await;
    assert_eq!(book(&mut w, &plain, &b, "2026-11-10", None).await.0, StatusCode::OK);
    // The report only offers those who can.
    let rows = w.c.report("who_can_do", &format!("order_id={order}&date=2026-11-10")).await;
    let names: Vec<&str> = rows.iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Tech C", "Tech A"], "the less busy first: {rows:?}");
    assert_eq!(num(&rows[1]["booked"]), d("2"));
    let rows = w.c.report("who_can_do", &format!("order_id={order}&date=2026-11-20")).await;
    assert_eq!(rows.iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Tech A"]);
}

#[tokio::test]
async fn a_vehicle_cannot_be_in_two_places_and_whats_due_is_listed() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let van = w.c.make("vehicles", json!({"registration":"AB12 CDE","name":"Van","mot_due":today + chrono::Duration::days(10),"service_due":today + chrono::Duration::days(200)})).await;
    let (a, b) = (tech(&mut w, "A").await, tech(&mut w, "B").await);
    let (o1, o2) = (job(&mut w, None).await, job(&mut w, None).await);
    assert_eq!(book(&mut w, &o1, &a, "2026-11-10", Some(&van)).await.0, StatusCode::OK);
    let (s, m) = book(&mut w, &o2, &b, "2026-11-10", Some(&van)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("vehicle"), "{m}");
    assert_eq!(book(&mut w, &o2, &b, "2026-11-11", Some(&van)).await.0, StatusCode::OK);
    assert_eq!(book(&mut w, &o2, &b, "2026-11-10", None).await.0, StatusCode::OK, "without a van it's fine");
    // Soon only: the MOT, not the service in 200 days.
    let due = w.c.report("due_soon", "days=30").await;
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!((due[0]["who"].as_str().unwrap(), due[0]["detail"].as_str().unwrap()), ("AB12 CDE", "MOT"));
    assert_eq!(w.c.report("due_soon", "days=300").await.len(), 2);
}

#[tokio::test]
async fn templates_make_service_orders_with_their_parts_and_price() {
    let st = state().await;
    let mut w = world(&st).await;
    let skill = w.c.make("skills", json!({"code":"E","name":"Electrician"})).await;
    let svc = w.service.clone();
    let t = w.c.make("service_templates", json!({"code":"ANNUAL","name":"Annual service","description":"Yearly check","required_skill_id":skill,"lines":[{"item_id":svc,"qty":"2"}]})).await;
    let p = w.customer.clone();
    let (s, _) = w.c.act_raw("service_templates", &t, "create_order", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let eq = w.c.make("equipment", json!({"code":"BOIL","name":"Boiler","customer_id":p,"warranty_until":"2026-12-31"})).await;
    let made = w.c.act("service_templates", &t, "create_order", json!({"party_id":p,"equipment_id":eq,"date":"2026-11-05"})).await;
    let id = made["redirect"]["id"].as_str().unwrap().to_string();
    let o = w.c.read("service_orders", &id).await;
    assert_eq!(o["description"], "Yearly check");
    assert_eq!(o["required_skill_id"], skill.as_str());
    assert_eq!(o["under_warranty"], true);
    assert_eq!(num(&o["lines"][0]["qty"]), d("2"));
    assert_eq!(o["status"], "draft");
    let later = w.c.act("service_templates", &t, "create_order", json!({"party_id":p,"equipment_id":eq,"date":"2027-01-05"})).await;
    let id2 = later["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("service_orders", &id2).await["under_warranty"], false, "out of cover by then");
}

#[tokio::test]
async fn maintenance_comes_due_once_and_follows_its_contract() {
    let st = state().await;
    let mut w = world(&st).await;
    let svc = w.service.clone();
    let p = w.customer.clone();
    let t = w.c.make("service_templates", json!({"code":"Q","name":"Quarterly check","lines":[{"item_id":svc,"qty":"1"}]})).await;
    let eq = w.c.make("equipment", json!({"code":"E1","name":"Pump","customer_id":p})).await;
    let plan = w.c.make("maintenance_plans", json!({"equipment_id":eq,"template_id":t,"every_months":3,"next_due":"2026-01-15"})).await;
    let future = w.c.make("maintenance_plans", json!({"equipment_id":eq,"template_id":t,"every_months":3,"next_due":"2027-06-01"})).await;
    let orders = |v: Value| v["total"].clone();
    let m = w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-02-01"})).await;
    assert!(m.to_string().contains("Raised 1"), "{m}");
    assert_eq!(orders(w.c.get("/api/r/service_orders").await), json!(1));
    assert_eq!(w.c.read("maintenance_plans", &plan).await["next_due"], "2026-04-15");
    assert_eq!(w.c.read("maintenance_plans", &future).await["next_due"], "2027-06-01");
    // Running it again the same day raises nothing.
    let m = w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-02-01"})).await;
    assert!(m.to_string().contains("Raised 0"), "{m}");
    // A long gap raises one visit, not a stack, and the next date lands in the future.
    let m = w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-12-01"})).await;
    assert!(m.to_string().contains("Raised 1"), "{m}");
    assert_eq!(orders(w.c.get("/api/r/service_orders").await), json!(2));
    assert_eq!(w.c.read("maintenance_plans", &plan).await["next_due"], "2027-01-15");
    // Equipment with no customer can't have an order, and says so.
    let lone = w.c.make("equipment", json!({"code":"E2","name":"Spare"})).await;
    w.c.make("maintenance_plans", json!({"equipment_id":lone,"template_id":t,"every_months":1,"next_due":"2026-01-01"})).await;
    let m = w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-12-02"})).await;
    assert!(m.to_string().contains("Skipped E2"), "{m}");
    // Nor does a plan run once its contract has ended.
    let k = w.c.make("contracts", json!({"party_id":p,"description":"Cover","start_date":"2026-01-01","frequency":"monthly","lines":[{"item_id":svc,"qty":"1","unit_price":"10"}]})).await;
    let tied = w.c.make("maintenance_plans", json!({"equipment_id":eq,"template_id":t,"contract_id":k,"every_months":1,"next_due":"2026-02-01"})).await;
    w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-03-01"})).await;
    assert_eq!(w.c.read("maintenance_plans", &tied).await["next_due"], "2026-02-01", "a draft contract isn't running");
    w.c.act("contracts", &k, "activate", json!({})).await;
    w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-03-01"})).await;
    assert_eq!(w.c.read("maintenance_plans", &tied).await["next_due"], "2026-04-01");
}

#[tokio::test]
async fn the_board_shows_the_week_and_what_is_waiting() {
    let st = state().await;
    let mut w = world(&st).await;
    let a = tech(&mut w, "A").await;
    w.c.make("employees", json!({"code":"X","name":"Office only"})).await;
    let (booked, waiting, done) = (job(&mut w, None).await, job(&mut w, None).await, job(&mut w, None).await);
    assert_eq!(book(&mut w, &booked, &a, "2026-11-10", None).await.0, StatusCode::OK);
    assert_eq!(book(&mut w, &done, &a, "2026-12-10", None).await.0, StatusCode::OK);
    let b = w.c.get("/api/service/board?from=2026-11-09").await;
    assert_eq!(b["technicians"].as_array().unwrap().len(), 1, "{b}");
    assert_eq!(b["appointments"].as_array().unwrap().len(), 1, "this week only");
    assert_eq!(b["waiting"].as_array().unwrap().len(), 1);
    assert_eq!(b["waiting"][0]["id"], waiting.as_str());
    // Moving a card is an ordinary edit, with the same refusals.
    let appt = b["appointments"][0]["id"].as_str().unwrap().to_string();
    let other = book(&mut w, &waiting, &a, "2026-11-11", None).await;
    assert_eq!(other.0, StatusCode::OK);
    let (s, _) = w.c.call("PUT", &format!("/api/r/service_appointments/{appt}"), Some(json!({"starts_at":"2026-11-11T09:30:00Z","ends_at":"2026-11-11T10:00:00Z"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "they're already busy then");
    let (s, m) = w.c.call("PUT", &format!("/api/r/service_appointments/{appt}"), Some(json!({"starts_at":"2026-11-12T09:00:00Z","ends_at":"2026-11-12T11:00:00Z"}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (mut clerk, _) = crate::access::with_perms(&st, &mut w.c, json!(["ar.*"])).await;
    assert_eq!(clerk.call("GET", "/api/service/board", None).await.0, StatusCode::FORBIDDEN);
    let mut other_co = world(&st).await;
    let empty = other_co.c.get("/api/service/board?from=2026-11-09").await;
    assert_eq!(empty["appointments"].as_array().unwrap().len(), 0);
}
