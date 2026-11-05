use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

async fn invited(st: &keelson::AppState, admin: &mut Client, role: &str) -> Client {
    let roles = admin.get("/api/r/roles?limit=100").await;
    let role_id = roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == role).unwrap()["id"].clone();
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    let inv = admin.post("/api/admin/invites", json!({"email":email,"role_id":role_id})).await;
    let mut u = anon(st);
    u.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Staff","password":"correct-horse-battery"})).await;
    u
}

#[tokio::test]
async fn approvals_hold_a_document_until_someone_else_signs_off() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let accountant = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Accountant").unwrap()["id"].clone();
    w.c.make("approval_rules", json!({"resource":"purchase_orders","min_amount":"1000","role_id":accountant})).await;

    // Under the limit: straight through.
    let small = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"1","unit_price":"10"}]})).await;
    let r = w.c.act("purchase_orders", &small, "approve", json!({})).await;
    assert!(r["message"].is_null());
    assert_eq!(w.c.read("purchase_orders", &small).await["status"], "open");

    // Over it: held, and asking twice does not raise a second request.
    let big = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"100","unit_price":"20"}]})).await;
    let r = w.c.act("purchase_orders", &big, "approve", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent for approval"), "{r}");
    assert_eq!(w.c.read("purchase_orders", &big).await["status"], "draft");
    let r = w.c.act("purchase_orders", &big, "approve", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Still waiting"), "{r}");
    let list = w.c.get("/api/r/approval_requests?filter.status=pending").await;
    assert_eq!(list["total"], 1);
    let req = list["rows"][0]["id"].as_str().unwrap().to_string();
    let dash = w.c.get("/api/dashboard").await;
    assert!(dash["tiles"].as_array().unwrap().iter().any(|t| t["label"] == "Waiting for approval"));

    // Not the person who asked, even an administrator; not the wrong role.
    let (s, v) = w.c.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let mut sales = invited(&st, &mut w.c, "Sales").await;
    let (s, _) = sales.act_raw("approval_requests", &req, "approve", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let mut acct = invited(&st, &mut w.c, "Accountant").await;
    acct.act("approval_requests", &req, "approve", json!({"comment":"Fine"})).await;
    let (s, _) = acct.act_raw("approval_requests", &req, "reject", json!({"comment":"Changed my mind"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "decided once");

    // Approved figures cannot be swapped for bigger ones afterwards.
    let mut row = w.c.read("purchase_orders", &big).await;
    row["lines"][0]["qty"] = json!("1000");
    let (s, v) = w.c.call("PUT", &format!("/api/r/purchase_orders/{big}"), Some(row)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = w.c.act("purchase_orders", &big, "approve", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent for approval"), "edited since approval: {r}");
    let req2 = w.c.get("/api/r/approval_requests?filter.status=pending").await["rows"][0]["id"].as_str().unwrap().to_string();
    acct.act("approval_requests", &req2, "approve", json!({})).await;
    let r = w.c.act("purchase_orders", &big, "approve", json!({})).await;
    assert!(r["message"].is_null(), "{r}");
    assert_eq!(w.c.read("purchase_orders", &big).await["status"], "open");
    assert_books_balance(&mut w.c).await;

    // A rejection stays visible, and asking again raises a new request.
    let j_rule = w.c.make("approval_rules", json!({"resource":"journals","min_amount":"0","role_id":accountant})).await;
    assert!(!j_rule.is_empty());
    let (cash, rent) = (w.c.lookup_id("accounts", "1000").await, w.c.lookup_id("accounts", "6100").await);
    let j = w.c.make("journals", json!({"lines":[{"account_id":rent,"debit":"5"},{"account_id":cash,"credit":"5"}]})).await;
    w.c.act("journals", &j, "post", json!({})).await;
    let rq = w.c.get("/api/r/approval_requests?filter.status=pending").await["rows"][0]["id"].as_str().unwrap().to_string();
    acct.act("approval_requests", &rq, "reject", json!({"comment":"No receipt"})).await;
    assert_eq!(w.c.read("journals", &j).await["status"], "draft");
    w.c.act("journals", &j, "post", json!({})).await;
    assert_eq!(w.c.get("/api/r/approval_requests?filter.status=pending").await["total"], 1);
}

#[tokio::test]
async fn approval_limit_is_judged_in_base_currency() {
    let st = state().await;
    let mut w = world(&st).await;
    let admin_role = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Accountant").unwrap()["id"].clone();
    w.c.make("approval_rules", json!({"resource":"ap_bills","min_amount":"1000","role_id":admin_role})).await;
    let jp = w.c.make("vendors", json!({"code":"VJ","name":"Tokyo","currency":"JPY"})).await;
    // 900,000 yen is a big number but only 4,500 GBP at this rate, over the limit; 10,000 yen is 50 GBP, under it.
    let big = w.c.make("ap_bills", json!({"party_id":jp,"rate":"0.005","lines":[{"description":"X","qty":"1","unit_price":"900000"}]})).await;
    assert!(w.c.act("ap_bills", &big, "release", json!({})).await["message"].is_string());
    let small = w.c.make("ap_bills", json!({"party_id":jp,"rate":"0.005","lines":[{"description":"X","qty":"1","unit_price":"10000"}]})).await;
    assert!(w.c.act("ap_bills", &small, "release", json!({})).await["message"].is_null());
}

#[tokio::test]
async fn recurring_invoices_catch_up_and_stop_at_their_end() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"Hosting","lines":[{"description":"Hosting","qty":"1","unit_price":"50","tax_code_id":w.std}]})).await;
    let today = chrono::Local::now().date_naive();
    let first = today - chrono::Duration::days(70);
    let r = w.c.act("ar_invoices", &inv, "make_recurring", json!({"name":"Hosting","frequency":"monthly","next_date":first,"auto_release":true})).await;
    let tmpl = r["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.get("/api/r/ar_invoices").await["total"], 1, "making it recurring raises nothing yet");
    w.c.post("/api/r/recurring_templates/actions/run_due", json!({"through":today})).await;
    let list = w.c.get("/api/r/ar_invoices?filter.status=released").await;
    let raised = list["total"].as_i64().unwrap();
    assert!((3..=4).contains(&raised), "about three months' worth: {raised}");
    assert_eq!(num(&list["rows"][0]["total"]), d("60"));
    assert_books_balance(&mut w.c).await;
    // Running again raises nothing more.
    let again = w.c.post("/api/r/recurring_templates/actions/run_due", json!({"through":today})).await;
    assert_eq!(again["message"], "Raised 0 documents.");
    let t = w.c.read("recurring_templates", &tmpl).await;
    assert_eq!(t["runs"].as_i64().unwrap(), raised);
    assert!(t["next_date"].as_str().unwrap() > today.to_string().as_str());

    // A series with an end date goes inactive after its last one.
    let j_acct = (w.c.lookup_id("accounts", "1000").await, w.c.lookup_id("accounts", "6100").await);
    let j = w.c.make("journals", json!({"description":"Rent","lines":[{"account_id":j_acct.1,"debit":"100"},{"account_id":j_acct.0,"credit":"100"}]})).await;
    let r = w.c.act("journals", &j, "make_recurring", json!({"name":"Rent","frequency":"weekly","next_date":first,"end_date":first + chrono::Duration::days(14),"auto_release":true})).await;
    let t2 = r["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("recurring_templates", &t2, "run_now", json!({})).await;
    let row = w.c.read("recurring_templates", &t2).await;
    assert_eq!(row["runs"], 3);
    assert_eq!(row["active"], false);
    assert_books_balance(&mut w.c).await;

    // A failure stops only its own series, says why, and leaves nothing half done.
    let bad = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"X","qty":"1","unit_price":"1"}]})).await;
    let r = w.c.act("ap_bills", &bad, "make_recurring", json!({"name":"Far past","frequency":"yearly","next_date":"2001-01-15","auto_release":true})).await;
    let t3 = r["redirect"]["id"].as_str().unwrap().to_string();
    let m = w.c.post("/api/r/recurring_templates/actions/run_due", json!({"through":today})).await;
    assert!(m["message"].as_str().unwrap().contains("stopped"), "{m}");
    let row = w.c.read("recurring_templates", &t3).await;
    assert!(row["last_error"].as_str().unwrap().contains("period"), "{row}");
    assert_eq!(w.c.get("/api/r/ap_bills").await["total"], 1, "the failed copy rolled back");

    // Approval rules still apply to automatic ones: they wait as drafts.
    let role = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Accountant").unwrap()["id"].clone();
    w.c.make("approval_rules", json!({"resource":"ar_invoices","min_amount":"0","role_id":role})).await;
    let inv2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Y","qty":"1","unit_price":"9"}]})).await;
    let t4 = w.c.act("ar_invoices", &inv2, "make_recurring", json!({"name":"Needs approval","frequency":"monthly","next_date":today,"auto_release":true})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("recurring_templates", &t4, "run_now", json!({})).await;
    assert_eq!(w.c.get("/api/r/ar_invoices?filter.status=draft").await["total"], 3, "source, source and the waiting copy");
    assert_eq!(w.c.get("/api/r/approval_requests?filter.status=pending").await["total"], 1);
}

#[tokio::test]
async fn the_background_scheduler_raises_due_documents_across_companies() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Hosting","qty":"1","unit_price":"50"}]})).await;
    w.c.act("ar_invoices", &inv, "make_recurring", json!({"name":"H","frequency":"monthly","next_date":today,"auto_release":true})).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    assert!(keelson::processes::scheduler_tick(&st, &owner).await.unwrap() >= 1);
    assert_eq!(w.c.get("/api/r/ar_invoices?filter.status=released").await["total"], 1);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn deferred_revenue_and_prepaids_release_month_by_month() {
    let st = state().await;
    let mut w = world(&st).await;
    let start = "2026-01-15";
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":start,"lines":[{"description":"Annual support","qty":"1","unit_price":"1000","defer_months":3,"defer_start":start}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let pnl = "from=2000-01-01&to=2100-01-01";
    let rev = |rows: Vec<serde_json::Value>| rows.iter().find(|r| r["code"] == "4000").map(|r| num(&r["amount"])).unwrap_or_default();
    assert_eq!(rev(w.c.report("income_statement", pnl).await), d("0"), "nothing earned yet");
    assert_books_balance(&mut w.c).await;

    // Thirds of 1000: the last month takes the odd penny, so it comes to exactly 1000.
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2026-01-31"})).await;
    assert_eq!(rev(w.c.report("income_statement", pnl).await), d("333.33"));
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2026-01-31"})).await;
    assert_eq!(rev(w.c.report("income_statement", pnl).await), d("333.33"), "repeat runs add nothing");
    assert_books_balance(&mut w.c).await;
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "void", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "cannot void what has partly been earned");
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2026-12-31"})).await;
    assert_eq!(rev(w.c.report("income_statement", pnl).await), d("1000"));
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2300"), "nothing left deferred: {tb:?}");
    assert_eq!(w.c.get("/api/r/deferrals").await["rows"][0]["status"], "complete");

    // A prepaid cost, voided before any has been used: no residue.
    let rent = w.c.lookup_id("accounts", "6100").await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":start,"lines":[{"description":"Insurance","qty":"1","unit_price":"120","account_id":rent,"defer_months":12}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let tb = w.c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "1350").unwrap()["debit"]), d("120"));
    w.c.act("ap_bills", &bill, "void", json!({})).await;
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2026-12-31"})).await;
    assert_books_balance(&mut w.c).await;
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "6100"), "a cancelled one is never recognised: {tb:?}");
    let credit = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","lines":[{"description":"X","qty":"1","unit_price":"1","defer_months":2}]})).await;
    let (s, _) = w.c.act_raw("ar_invoices", &credit, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn expense_claims_post_tax_and_reach_the_vat_return() {
    let st = state().await;
    let mut w = world(&st).await;
    let emp = w.c.make("employees", json!({"code":"E","name":"Sam"})).await;
    let travel = w.c.lookup_id("accounts", "6400").await;
    let claim = w.c.make("expense_claims", json!({"employee_id":emp,"lines":[
        {"account_id":travel,"description":"Train","amount":"100","tax_code_id":w.std},
        {"account_id":travel,"description":"Parking","amount":"10"}]})).await;
    let row = w.c.read("expense_claims", &claim).await;
    assert_eq!(num(&row["total"]), d("130"));
    let (s, _) = w.c.act_raw("expense_claims", &claim, "pay", json!({"bank_account_id":w.bank})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "release before paying");
    w.c.act("expense_claims", &claim, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "").await;
    let bal = |code: &str| tb.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default();
    assert_eq!(bal("6400"), d("110"));
    assert_eq!(bal("1300"), d("20"));
    assert_eq!(bal("2230"), d("-130"));
    assert_books_balance(&mut w.c).await;
    let today = chrono::Local::now().date_naive();
    let ret = w.c.make("tax_returns", json!({"from_date":today,"to_date":today})).await;
    w.c.act("tax_returns", &ret, "calculate", json!({})).await;
    let r = w.c.read("tax_returns", &ret).await;
    assert_eq!(num(&r["box4"]), d("20"));
    assert_eq!(num(&r["box7"]), d("110"));
    w.c.get("/api/reports/tax_detail?from=2000-01-01&to=2100-01-01").await;
    w.c.act("expense_claims", &claim, "pay", json!({"bank_account_id":w.bank})).await;
    assert_eq!(w.c.read("expense_claims", &claim).await["status"], "paid");
    assert_books_balance(&mut w.c).await;
    // Staff can raise a claim, but not release it.
    let mut staff = invited(&st, &mut w.c, "Sales").await;
    let c2 = staff.make("expense_claims", json!({"employee_id":emp,"lines":[{"account_id":travel,"amount":"5"}]})).await;
    let (s, _) = staff.act_raw("expense_claims", &c2, "release", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn commission_follows_the_sale_and_reverses_with_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "40").await;
    let rep = w.c.make("employees", json!({"code":"R","name":"Rep","commission_rate":"10"})).await;
    let house = w.c.make("employees", json!({"code":"H","name":"House","commission_rate":"5"})).await;
    let today = chrono::Local::now().date_naive();

    // From the sales order.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"salesperson_id":rep,"lines":[{"item_id":widget,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let rows = w.c.get("/api/r/commission_entries").await;
    assert_eq!(num(&rows["rows"][0]["amount"]), d("20"), "10% of the 200 net, tax excluded");
    assert_books_balance(&mut w.c).await;

    // From the customer's usual person, when the document names nobody. A credit note takes it back.
    let cust = w.c.make("customers", json!({"code":"CH","name":"House account","salesperson_id":house})).await;
    let i2 = w.c.make("ar_invoices", json!({"party_id":cust,"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &i2, "release", json!({})).await;
    let cr = w.c.make("ar_invoices", json!({"party_id":cust,"doc_type":"credit","lines":[{"description":"W","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // Paying everyone settles the balance. A later void comes off the next run.
    let m = w.c.post("/api/r/commission_entries/actions/settle", json!({"through":today,"bank_account_id":w.bank})).await;
    assert!(m["message"].as_str().unwrap().contains("65"), "20 + 50 - 5: {m}");
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2240"), "{tb:?}");
    assert_books_balance(&mut w.c).await;
    let pay_nothing = w.c.post("/api/r/commission_entries/actions/settle", json!({"through":today,"bank_account_id":w.bank})).await;
    assert!(pay_nothing["message"].as_str().unwrap().contains("Paid 0"), "{pay_nothing}");
    w.c.act("ar_invoices", &i2, "void", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let tb = w.c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "2240").unwrap()["debit"]), d("50"), "overpaid, recovered from what comes next");
}
