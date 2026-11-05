use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn gl(w: &mut Client, code: &str) -> rust_decimal::Decimal {
    let tb = w.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

#[tokio::test]
async fn new_cases_go_to_the_right_person_taking_turns() {
    let st = state().await;
    let mut w = world(&st).await;
    let (a, b, c) = (
        w.c.make("employees", json!({"code":"A","name":"Ann"})).await,
        w.c.make("employees", json!({"code":"B","name":"Bob"})).await,
        w.c.make("employees", json!({"code":"C","name":"Cat"})).await,
    );
    w.c.make("assignment_rules", json!({"resource":"cases","field":"priority","op":"eq","value":"urgent","priority":1,"lines":[{"employee_id":c}]})).await;
    w.c.make("assignment_rules", json!({"resource":"cases","priority":2,"lines":[{"employee_id":a},{"employee_id":b}]})).await;
    let mut got = vec![];
    for _ in 0..3 {
        let id = w.c.make("cases", json!({"subject":"Help"})).await;
        got.push(w.c.read("cases", &id).await["assigned_to"].as_str().unwrap().to_string());
    }
    assert_eq!(got, [a.clone(), b.clone(), a.clone()], "taking turns");
    let urgent = w.c.make("cases", json!({"subject":"Now","priority":"urgent"})).await;
    assert_eq!(w.c.read("cases", &urgent).await["assigned_to"], c.as_str(), "the first rule that fits");
    let chosen = w.c.make("cases", json!({"subject":"Mine","assigned_to":c})).await;
    assert_eq!(w.c.read("cases", &chosen).await["assigned_to"], c.as_str(), "someone chosen stays chosen");
    // Leads have their own rules, and nothing matching leaves it unassigned.
    let lead = w.c.make("leads", json!({"name":"No rule"})).await;
    assert!(w.c.read("leads", &lead).await["assigned_to"].is_null());
}

#[tokio::test]
async fn someone_who_left_doesnt_get_new_work() {
    let st = state().await;
    let mut w = world(&st).await;
    let a = w.c.make("employees", json!({"code":"A","name":"Ann","active":false})).await;
    let b = w.c.make("employees", json!({"code":"B","name":"Bob"})).await;
    w.c.make("assignment_rules", json!({"resource":"leads","lines":[{"employee_id":a},{"employee_id":b}]})).await;
    for _ in 0..2 {
        let l = w.c.make("leads", json!({"name":"Prospect"})).await;
        assert_eq!(w.c.read("leads", &l).await["assigned_to"], b.as_str());
    }
}

#[tokio::test]
async fn existing_records_are_flagged_but_never_blocked() {
    let st = state().await;
    let mut w = world(&st).await;
    let c = w.c.make("customers", json!({"code":"SM","name":"Smith & Sons Ltd","email":"Hello@Smith.example","phone":"+44 (0)20 7946 0001"})).await;
    w.c.make("vendors", json!({"code":"V9","name":"Smith and Co"})).await;
    let hits = |v: Value| v["rows"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(hits(w.c.get("/api/similar/customers?name=SMITH%20%26%20sons%20limited").await), std::slice::from_ref(&c), "ignoring case, punctuation and the company ending");
    assert_eq!(hits(w.c.get("/api/similar/customers?email=hello@smith.example").await), std::slice::from_ref(&c));
    assert_eq!(hits(w.c.get("/api/similar/customers?phone=44020%207946-0001").await), std::slice::from_ref(&c));
    assert_eq!(hits(w.c.get("/api/similar/customers?name=Jones").await).len(), 0);
    w.c.make("customers", json!({"code":"T1","name":"Limited","phone":"12"})).await;
    assert_eq!(hits(w.c.get("/api/similar/customers?phone=12").await).len(), 0, "too short to mean anything");
    assert_eq!(hits(w.c.get("/api/similar/customers?name=Ltd").await).len(), 0, "nothing left to compare");
    assert_eq!(hits(w.c.get("/api/similar/vendors?email=hello@smith.example").await).len(), 0, "a customer isn't a vendor");
    // Another company's records never show.
    let mut other = world(&st).await;
    assert_eq!(hits(other.c.get("/api/similar/customers?email=hello@smith.example").await).len(), 0);
    // It can still be saved, and then the report shows it.
    w.c.make("customers", json!({"code":"S2","name":"SMITH AND SONS LTD.","email":"hello@smith.example"})).await;
    w.c.make("customers", json!({"code":"S3","name":"Smith & Sons"})).await;
    let rows = w.c.report("possible_duplicates", "").await;
    assert!(rows.iter().any(|r| r["matched_on"] == "Same email" && num(&r["records"]) == d("2")), "{rows:?}");
    assert!(rows.iter().any(|r| r["matched_on"] == "Same name" && num(&r["records"]) == d("2")), "{rows:?}");
    assert!(other.c.report("possible_duplicates", "").await.iter().all(|r| !r["match"].to_string().to_lowercase().contains("smith")));
}

#[tokio::test]
async fn a_reason_decides_where_a_stock_adjustment_goes_and_shows_on_the_report() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "2").await;
    let shrink = w.c.make("accounts", json!({"code":"5950","name":"Shrinkage","type":"expense"})).await;
    let damaged = w.c.make("reason_codes", json!({"code":"DMG","name":"Damaged","applies_to":"stock","account_id":shrink})).await;
    let wrong = w.c.make("reason_codes", json!({"code":"BAD","name":"Bad debt","applies_to":"write_off"})).await;
    let doc = |reason: &str, wh: &str| json!({"type":"issue","warehouse_id":wh,"date":"2026-05-05","reason_code_id":reason,"lines":[{"item_id":widget,"qty":"1"}]});
    let d1 = w.c.make("stock_docs", doc(&damaged, &w.wh.clone())).await;
    w.c.act("stock_docs", &d1, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "5950").await, d("2"), "it landed on the reason's account");
    // A reason for something else is refused.
    let d2 = w.c.make("stock_docs", doc(&wrong, &w.wh.clone())).await;
    let (s, m) = w.c.act_raw("stock_docs", &d2, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("isn't a reason"), "{m}");
    // An account chosen on the document beats the reason.
    let other = w.c.make("accounts", json!({"code":"5951","name":"Other","type":"expense"})).await;
    let mut body = doc(&damaged, &w.wh.clone());
    body["offset_account_id"] = json!(other);
    let d3 = w.c.make("stock_docs", body).await;
    w.c.act("stock_docs", &d3, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "5951").await, d("2"));
    assert_eq!(gl(&mut w.c, "5950").await, d("2"));
    let rows = w.c.report("by_reason", "from=2026-01-01&to=2026-12-31").await;
    let row = rows.iter().find(|r| r["code"] == "DMG").unwrap();
    assert_eq!((num(&row["documents"]), num(&row["value"])), (d("2"), d("4")), "{rows:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn write_offs_and_credit_notes_carry_a_reason() {
    let st = state().await;
    let mut w = world(&st).await;
    let baddebt = w.c.make("accounts", json!({"code":"6961","name":"Bad debts","type":"expense"})).await;
    let reason = w.c.make("reason_codes", json!({"code":"BD","name":"Bad debt","applies_to":"write_off","account_id":baddebt})).await;
    let stock = w.c.make("reason_codes", json!({"code":"ST","name":"Stock","applies_to":"stock"})).await;
    let goodwill = w.c.make("reason_codes", json!({"code":"GW","name":"Goodwill","applies_to":"credit"})).await;
    let (party, item) = (w.customer.clone(), w.service.clone());
    let inv = w.c.make("ar_invoices", json!({"party_id":party,"date":"2026-05-01","lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "write_off", json!({"amount":"10","date":"2026-05-02","reason_code_id":stock})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("ar_invoices", &inv, "write_off", json!({"amount":"10","date":"2026-05-02","reason_code_id":reason})).await;
    assert_eq!(gl(&mut w.c, "6961").await, d("10"));
    let cn = w.c.make("ar_invoices", json!({"party_id":party,"doc_type":"credit","date":"2026-05-03","reason_code_id":goodwill,"lines":[{"item_id":item,"description":"Y","qty":"1","unit_price":"30"}]})).await;
    assert_eq!(w.c.read("ar_invoices", &cn).await["reason_code_id"], goodwill.as_str());
    w.c.act("ar_invoices", &cn, "release", json!({})).await;
    let rows = w.c.report("by_reason", "from=2026-01-01&to=2026-12-31").await;
    assert_eq!(num(&rows.iter().find(|r| r["code"] == "BD").unwrap()["value"]), d("10"), "{rows:?}");
    assert!(num(&rows.iter().find(|r| r["code"] == "GW").unwrap()["value"]) > d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn cover_lets_someone_decide_only_for_the_dates_agreed_and_the_record_says_so() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let (mut boss, role) = crate::access::with_perms(&st, &mut w.c, json!(["approvals.*","gl.*"])).await;
    let (mut cover, _) = crate::access::with_perms(&st, &mut w.c, json!(["approvals.*","gl.read"])).await;
    let (mut clerk, _) = crate::access::with_perms(&st, &mut w.c, json!(["ar.*","sales.*","approvals.read"])).await;
    w.c.make("approval_rules", json!({"resource":"ar_invoices","min_amount":"0","role_id":role})).await;
    let boss_name = boss.get("/api/me").await["id"].clone();
    let cover_name = cover.get("/api/me").await["id"].clone();
    let (_, _) = (&boss_name, &cover_name);
    let memberships = w.c.get("/api/r/memberships?limit=50").await;
    let member = |u: &Value| memberships["rows"].as_array().unwrap().iter().find(|m| m["user_id"] == *u).unwrap()["id"].as_str().unwrap().to_string();
    let (from, to) = (member(&boss_name), member(&cover_name));
    let (party, item) = (w.customer.clone(), w.service.clone());
    let inv = clerk.make("ar_invoices", json!({"party_id":party,"lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"100"}]})).await;
    let m = clerk.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(m.to_string().contains("Sent for approval"), "{m}");
    let req = w.c.get("/api/r/approval_requests?limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    // No cover yet, or cover that has ended or hasn't begun.
    let (s, _) = cover.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let past = w.c.make("approval_delegates", json!({"from_membership_id":from,"to_membership_id":to,"from_date":today - chrono::Duration::days(10),"to_date":today - chrono::Duration::days(1)})).await;
    let (s, _) = cover.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    w.c.call("DELETE", &format!("/api/r/approval_delegates/{past}"), None).await;
    let off = w.c.make("approval_delegates", json!({"from_membership_id":from,"to_membership_id":to,"from_date":today,"to_date":today,"active":false})).await;
    let (s, _) = cover.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "switched off");
    w.c.call("DELETE", &format!("/api/r/approval_delegates/{off}"), None).await;
    // Covering for themselves means nothing.
    let (s, _) = w.c.call("POST", "/api/r/approval_delegates", Some(json!({"from_membership_id":from,"to_membership_id":from,"from_date":today,"to_date":today}))).await;
    assert_ne!(s, StatusCode::OK);
    // Covering for someone without that role gives no right to decide.
    let (mut third, _) = crate::access::with_perms(&st, &mut w.c, json!(["gl.read"])).await;
    let third_id = third.get("/api/me").await["id"].clone();
    let refreshed = w.c.get("/api/r/memberships?limit=50").await;
    let third_member = refreshed["rows"].as_array().unwrap().iter().find(|m| m["user_id"] == third_id).unwrap()["id"].as_str().unwrap().to_string();
    let wrong = w.c.make("approval_delegates", json!({"from_membership_id":third_member,"to_membership_id":to,"from_date":today,"to_date":today})).await;
    let (s, _) = cover.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    w.c.call("DELETE", &format!("/api/r/approval_delegates/{wrong}"), None).await;
    // In date: it goes through, on the record as cover.
    w.c.make("approval_delegates", json!({"from_membership_id":from,"to_membership_id":to,"from_date":today,"to_date":today})).await;
    cover.act("approval_requests", &req, "approve", json!({})).await;
    let rec = w.c.read("approval_requests", &req).await;
    assert_eq!(rec["status"], "approved");
    assert_eq!(rec["on_behalf_of"], "T", "{rec}");
    // Non-administrators can't set cover up.
    let (s, _) = clerk.call("POST", "/api/r/approval_delegates", Some(json!({"from_membership_id":from,"to_membership_id":to,"from_date":today,"to_date":today}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_books_balance(&mut w.c).await;
    let _ = boss.get("/api/me").await;
}
