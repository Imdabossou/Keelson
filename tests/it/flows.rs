use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn order_to_cash_with_partial_shipment() {
    let st = state().await;
    let mut w = world(&st).await;
    w.stock_in(&w.widget.clone(), "10", "40").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"6"},{"item_id":w.service,"qty":"1"}]})).await;
    let row = w.c.read("sales_orders", &so).await;
    assert_eq!(num(&row["subtotal"]), d("1100"), "prices default from the item");
    assert_eq!(num(&row["tax_total"]), d("120"), "tax defaults from the item");
    assert_eq!(row["lines"][0]["description"], "Widget");
    w.c.act("sales_orders", &so, "confirm", json!({})).await;

    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut ship = w.c.read("shipments", &sh).await;
    assert_eq!(ship["lines"].as_array().unwrap().len(), 1, "services do not ship");
    ship["lines"][0]["qty"] = json!("4");
    let (s, v) = w.c.call("PUT", &format!("/api/r/shipments/{sh}"), Some(ship)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.c.act("shipments", &sh, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // Only what has shipped can be invoiced, and nothing twice.
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let draft = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&draft["subtotal"]), d("900"), "4 widgets and 1 service: {draft}");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "open");

    let (s, _) = w.c.act_raw("sales_orders", &so, "create_invoice", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing new to invoice yet");

    let sh2 = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("shipments", &sh2).await["lines"][0]["qty"]), d("2"));
    w.c.act("shipments", &sh2, "release", json!({})).await;
    let inv2 = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv2, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed", "fully shipped and invoiced closes the order");

    // Cost of sales: 6 at 40.
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5000").unwrap()["amount"]), d("240"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn voiding_the_last_invoice_reopens_a_closed_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "2", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed");
    w.c.act("ar_invoices", &inv, "void", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "open");
    let again = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &again, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn cannot_ship_stock_that_is_not_there_and_failure_leaves_no_trace() {
    let st = state().await;
    let mut w = world(&st).await;
    w.stock_in(&w.widget.clone(), "1", "40").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"5"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    // It offers the one there is. Asking for all five anyway is refused, and leaves everything as it was.
    let mut lines = w.c.read("shipments", &sh).await["lines"].clone();
    assert_eq!(num(&lines[0]["qty"]), d("1"));
    lines[0]["qty"] = json!("5");
    w.c.call("PUT", &format!("/api/r/shipments/{sh}"), Some(json!({"lines":lines}))).await;
    let (s, v) = w.c.act_raw("shipments", &sh, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("turn to ship"), "{v}");
    assert_eq!(w.c.read("shipments", &sh).await["status"], "draft");
    assert_eq!(num(&w.c.read("sales_orders", &so).await["lines"][0]["shipped_qty"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn credit_limit_blocks_confirmation() {
    let st = state().await;
    let mut w = world(&st).await;
    let cust = w.c.make("customers", json!({"code":"CL","name":"Limited","credit_limit":"100"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":cust,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    let (s, v) = w.c.act_raw("sales_orders", &so, "confirm", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("credit limit"), "{v}");
}

#[tokio::test]
async fn procure_to_pay_with_price_variance() {
    let st = state().await;
    let mut w = world(&st).await;
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"10","unit_price":"30"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let stock = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&stock[0]["value"]), d("300"));

    let bill = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    // The vendor charged 32 per unit, not the agreed 30.
    let mut row = w.c.read("ap_bills", &bill).await;
    row["lines"][0]["unit_price"] = json!("32");
    let (s, v) = w.c.call("PUT", &format!("/api/r/ap_bills/{bill}"), Some(row)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_eq!(w.c.read("purchase_orders", &po).await["status"], "closed");

    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5100").unwrap()["amount"]), d("20"), "price variance");
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2010"), "GRNI should be fully cleared: {tb:?}");
    assert_books_balance(&mut w.c).await;

    let total = num(&w.c.read("ap_bills", &bill).await["total"]);
    let pay = w.c.make("ap_payments", json!({"party_id":w.vendor,"bank_account_id":w.bank,"amount":total.to_string(),"lines":[{"invoice_id":bill,"amount":total.to_string()}]})).await;
    w.c.act("ap_payments", &pay, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    // A receipt cannot be billed twice.
    let (s, _) = w.c.act_raw("purchase_orders", &po, "create_bill", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn voiding_a_bill_frees_the_receipt_for_rebilling() {
    let st = state().await;
    let mut w = world(&st).await;
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"3","unit_price":"33.33"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    let mut row = w.c.read("purchase_orders", &po).await;
    let _ = &mut row;
    let bill = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut b = w.c.read("ap_bills", &bill).await;
    b["lines"][0]["qty"] = json!("1");
    w.c.call("PUT", &format!("/api/r/ap_bills/{bill}"), Some(b)).await;
    let (s, v) = w.c.act_raw("ap_bills", &bill, "release", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_books_balance(&mut w.c).await;
    w.c.act("ap_bills", &bill, "void", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let bill2 = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ap_bills", &bill2).await["lines"][0]["qty"]), d("3"));
    w.c.act("ap_bills", &bill2, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2010"), "GRNI cleared after rebilling: {tb:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn voiding_one_of_several_part_bills_returns_exactly_what_it_cleared() {
    let st = state().await;
    let mut w = world(&st).await;
    // 3 units worth 100.00 bill as 33.33, 33.33, then 33.34, so the last bill holds the odd penny.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"rate":"1","lines":[{"item_id":w.widget,"qty":"3","unit_price":"33.3333"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    let mut bills = vec![];
    for _ in 0..3 {
        let id = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
        let mut b = w.c.read("ap_bills", &id).await;
        b["lines"][0]["qty"] = json!("1");
        let (s, v) = w.c.call("PUT", &format!("/api/r/ap_bills/{id}"), Some(b)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        w.c.act("ap_bills", &id, "release", json!({})).await;
        bills.push(id);
    }
    let cleared = |rows: Vec<serde_json::Value>| rows.iter().all(|r| r["code"] != "2010");
    assert!(cleared(w.c.report("trial_balance", "").await));
    let last = bills.pop().unwrap();
    w.c.act("ap_bills", &last, "void", json!({})).await;
    let line = w.c.read("receipts", &rc).await["lines"][0].clone();
    assert_eq!(num(&line["billed_value"]), d("66.66"), "the void gave back 33.34, not a recalculated 33.33");
    assert_eq!(num(&line["billed_qty"]), d("2"));
    let tb = w.c.report("trial_balance", "").await;
    let grni = tb.iter().find(|r| r["code"] == "2010").unwrap();
    assert_eq!(num(&grni["credit"]), d("33.34"));
    assert_books_balance(&mut w.c).await;
    // Billing the last unit again clears it to zero.
    let id = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ap_bills", &id, "release", json!({})).await;
    assert!(cleared(w.c.report("trial_balance", "").await));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn moving_average_cost_and_rounding_never_strand_value() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "3", "10").await;
    w.stock_in(&widget, "3", "11.11").await;
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&v[0]["value"]), d("63.33"));
    // Issue one unit at a time until empty.
    for _ in 0..6 {
        let off = w.c.lookup_id("accounts", "5200").await;
        let id = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":widget,"qty":"1"}]})).await;
        w.c.act("stock_docs", &id, "release", json!({})).await;
        assert_books_balance(&mut w.c).await;
    }
    assert!(w.c.report("stock_valuation", "").await.is_empty(), "no value left in an empty location");
}

#[tokio::test]
async fn transfers_move_value_between_warehouses_without_touching_the_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "5").await;
    let wh2 = w.c.make("warehouses", json!({"code":"W2","name":"Second"})).await;
    let t = w.c.make("stock_docs", json!({"type":"transfer","warehouse_id":w.wh,"to_warehouse_id":wh2,"lines":[{"item_id":widget,"qty":"4"}]})).await;
    w.c.act("stock_docs", &t, "release", json!({})).await;
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(v.len(), 2);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn manufacturing_turns_components_into_finished_goods_at_cost() {
    let st = state().await;
    let mut w = world(&st).await;
    let comp = w.c.make("items", json!({"sku":"C1","name":"Part","type":"stock"})).await;
    let fg = w.c.make("items", json!({"sku":"F1","name":"Assembly","type":"stock"})).await;
    w.stock_in(&comp, "10", "7").await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"output_qty":"2","lines":[{"item_id":comp,"qty":"3"}]})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"4","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    let row = w.c.read("production_orders", &mo).await;
    assert_eq!(num(&row["total_cost"]), d("42"), "4 outputs need 6 parts at 7");
    let stock = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&stock.iter().find(|r| r["sku"] == "F1").unwrap()["value"]), d("42"));
    assert_books_balance(&mut w.c).await;
    let mo2 = w.c.make("production_orders", json!({"bom_id":bom,"qty":"100","warehouse_id":w.wh})).await;
    let (s, _) = w.c.act_raw("production_orders", &mo2, "complete", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not enough components");
}

#[tokio::test]
async fn depreciation_is_idempotent_and_disposal_books_the_gain_or_loss() {
    let st = state().await;
    let mut w = world(&st).await;
    let (a, b, e) = (w.c.lookup_id("accounts", "1500").await, w.c.lookup_id("accounts", "1510").await, w.c.lookup_id("accounts", "7000").await);
    let class = w.c.make("asset_classes", json!({"code":"K","name":"Kit","method":"straight_line","useful_life_months":10,"asset_account_id":a,"accumulated_account_id":b,"expense_account_id":e})).await;
    let today = chrono::Local::now().date_naive();
    let start = today - chrono::Duration::days(200);
    let cash = w.c.make("cash_txns", json!({"bank_account_id":w.bank,"date":start,"direction":"out","amount":"1000","account_id":a})).await;
    w.c.act("cash_txns", &cash, "release", json!({})).await;
    let asset = w.c.make("assets", json!({"code":"A1","name":"Lathe","class_id":class,"acquired_on":start,"cost":"1000"})).await;
    let through = today - chrono::Duration::days(40);
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":through})).await;
    let acc1 = num(&w.c.read("assets", &asset).await["accumulated"]);
    assert!(acc1 > d("0"));
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":through})).await;
    assert_eq!(num(&w.c.read("assets", &asset).await["accumulated"]), acc1, "a second run charges nothing new");
    w.c.act("assets", &asset, "dispose", json!({"date":today,"proceeds":"100","bank_account_id":w.bank})).await;
    assert_eq!(w.c.read("assets", &asset).await["status"], "disposed");
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "1500" && r["code"] != "1510"), "asset fully off the books: {tb:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn project_time_is_costed_billed_and_shown_in_profitability() {
    let st = state().await;
    let mut w = world(&st).await;
    let emp = w.c.make("employees", json!({"code":"E","name":"Sam","cost_rate":"20","bill_rate":"50"})).await;
    let p = w.c.make("projects", json!({"code":"P1","name":"Build","customer_id":w.customer,"budget_hours":"100"})).await;
    let t1 = w.c.make("time_entries", json!({"employee_id":emp,"project_id":p,"hours":"8"})).await;
    let t2 = w.c.make("time_entries", json!({"employee_id":emp,"project_id":p,"hours":"2","billable":false})).await;
    w.c.act("time_entries", &t1, "release", json!({})).await;
    w.c.act("time_entries", &t2, "release", json!({})).await;
    let inv = w.c.act("projects", &p, "bill_time", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("400"), "only billable time");
    assert_eq!(w.c.read("time_entries", &t1).await["status"], "billed");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let r = w.c.report("project_profitability", "").await;
    assert_eq!(num(&r[0]["revenue"]), d("400"));
    assert_eq!(num(&r[0]["cost"]), d("200"));
    assert_eq!(num(&r[0]["margin"]), d("200"));
    // Voiding the invoice makes the time billable again.
    w.c.act("ar_invoices", &inv, "void", json!({})).await;
    assert_eq!(w.c.read("time_entries", &t1).await["status"], "released");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn lead_becomes_customer_opportunity_quote_and_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let lead = w.c.make("leads", json!({"name":"Pat","company":"Acme Ltd","email":"pat@acme.example"})).await;
    let cust = w.c.act("leads", &lead, "convert", json!({"amount":"5000"})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("customers", &cust).await["name"], "Acme Ltd");
    assert_eq!(w.c.read("leads", &lead).await["status"], "converted");
    let (s, _) = w.c.act_raw("leads", &lead, "convert", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let opp = w.c.get("/api/r/opportunities").await["rows"][0]["id"].as_str().unwrap().to_string();
    let so = w.c.act("opportunities", &opp, "create_quote", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let row = w.c.read("sales_quotes", &so).await;
    assert!(row["number"].as_str().unwrap().starts_with("Q-"), "a quote, with its own number");
    assert_eq!(w.c.read("opportunities", &opp).await["stage"], "proposal");
    let pipe = w.c.report("pipeline", "").await;
    assert_eq!(pipe[0]["stage"], "proposal");
}

#[tokio::test]
async fn bank_statement_import_and_auto_match() {
    let st = state().await;
    let mut w = world(&st).await;
    let rent = w.c.lookup_id("accounts", "6100").await;
    let t = w.c.make("cash_txns", json!({"bank_account_id":w.bank,"direction":"out","amount":"123.45","account_id":rent})).await;
    w.c.act("cash_txns", &t, "release", json!({})).await;
    let today = chrono::Local::now().date_naive();
    let csv = format!("date,description,amount\n{today},Rent paid,-123.45\n{today},Mystery fee,-9.99\n");
    w.c.post("/api/r/bank_statement_lines/actions/import_statement", json!({"bank_account_id":w.bank,"csv":csv})).await;
    let m = w.c.post("/api/r/bank_statement_lines/actions/auto_match", json!({"bank_account_id":w.bank})).await;
    assert_eq!(m["message"], "Matched 1 of 2 statement lines.");
    let lines = w.c.get("/api/r/bank_statement_lines?filter.status=matched").await;
    assert_eq!(lines["total"], 1);
    let rec = w.c.report("bank_reconciliation", &format!("bank_account_id={}", w.bank)).await;
    let expected = rec.iter().find(|r| r["description"] == "Expected statement balance").unwrap();
    assert_eq!(num(&expected["amount"]), d("-133.44"));
}

#[tokio::test]
async fn demo_company_books_balance_after_a_full_year_of_trading() {
    let st = state().await;
    let email = format!("{}@demo.example", uuid::Uuid::new_v4());
    keelson::demo::seed(&st, &email, "demo-password-123").await.unwrap_or_else(|e| panic!("{e}"));
    let mut c = anon(&st);
    c.post("/api/auth/login", json!({"email":email,"password":"demo-password-123"})).await;
    assert_books_balance(&mut c).await;
    // Every screen opens on something, except what needs an outside account, a second person, or time to pass.
    let waits_on_outside = [
        "email_log", "webhook_endpoints", "webhook_deliveries", "shop_connections", "shop_orders", "shop_fulfilments", "rti_submissions", "api_tokens", "invites",
        "data_imports", "job_runs", "approval_delegates", "branch_access",
    ];
    let meta = c.get("/api/meta").await;
    let mut bare = vec![];
    for r in meta["resources"].as_array().unwrap() {
        let name = r["name"].as_str().unwrap();
        if waits_on_outside.contains(&name) {
            continue;
        }
        let list = c.get(&format!("/api/r/{name}?limit=1")).await;
        if list["rows"].as_array().is_none_or(|rows| rows.is_empty()) {
            bare.push(name.to_string());
        }
    }
    assert!(bare.is_empty(), "screens with nothing on them in the demo: {bare:?}");
    let dash = c.get("/api/dashboard").await;
    assert!(dash["tiles"].as_array().unwrap().len() >= 5);
    assert_eq!(dash["chart"].as_array().unwrap().len(), 12);
    // Every report runs on real data.
    let meta = c.get("/api/meta").await;
    for r in meta["reports"].as_array().unwrap() {
        let name = r["name"].as_str().unwrap();
        let needs: Vec<&str> = r["params"].as_array().unwrap().iter().filter(|p| p["kind"] == "ref" && p["required"] == true).map(|p| p["name"].as_str().unwrap()).collect();
        let mut qs = String::new();
        for p in needs {
            let target = r["params"].as_array().unwrap().iter().find(|x| x["name"] == p).unwrap()["target"].as_str().unwrap();
            qs.push_str(&format!("{p}={}&", c.lookup_id(target, "").await));
        }
        c.get(&format!("/api/reports/{name}?{qs}")).await;
    }
}

#[tokio::test]
async fn lots_are_required_traced_and_picked_soonest_expiry_first() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"LOT1","name":"Glue","type":"stock","tracking":"lot","sale_price":"5"})).await;
    let off = w.c.lookup_id("accounts", "3000").await;
    let bad = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"5","unit_cost":"1"}]})).await;
    let (s, v) = w.c.act_raw("stock_docs", &bad, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("lot"), "{v}");
    w.c.call("DELETE", &format!("/api/r/stock_docs/{bad}"), None).await;
    for (lot, exp) in [("LATE", "2099-01-01"), ("SOON", "2098-01-01")] {
        let id = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"5","unit_cost":"1","lots":lot,"expires_on":exp}]})).await;
        w.c.act("stock_docs", &id, "release", json!({})).await;
    }
    // No lot named: takes the one that expires first, then moves to the next.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"7"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    let loc = w.c.report("stock_by_location", "").await;
    assert_eq!(loc.len(), 1, "{loc:?}");
    assert_eq!(loc[0]["lot"], "LATE");
    assert_eq!(num(&loc[0]["qty"]), d("3"));
    let trace = w.c.report("lot_trace", "lot=SOON").await;
    assert_eq!(trace.len(), 2, "in and out: {trace:?}");
    assert!(trace.iter().any(|r| r["source"] == "shipment" && r["number"].as_str().unwrap().starts_with("SHP-")));
    // Naming a lot that is short is refused.
    let id = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"1","lots":"SOON"}]})).await;
    let (s, _) = w.c.act_raw("stock_docs", &id, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.report("expiring_stock", "days=99999").await.len(), 1);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn serial_numbers_are_unique_and_whole() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"SER1","name":"Router","type":"stock","tracking":"serial"})).await;
    let off = w.c.lookup_id("accounts", "3000").await;
    let rc = |lots: &str| json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"2","unit_cost":"10","lots":lots}]});
    let (a, b, cc) = (rc("S1"), rc("S1,S2"), rc("S2,S3"));
    let id = w.c.make("stock_docs", a).await;
    assert_eq!(w.c.act_raw("stock_docs", &id, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "two units need two serials");
    let id = w.c.make("stock_docs", b).await;
    w.c.act("stock_docs", &id, "release", json!({})).await;
    let id = w.c.make("stock_docs", cc).await;
    let (s, v) = w.c.act_raw("stock_docs", &id, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "S2 is already in stock: {v}");
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"1"}]})).await;
    assert_eq!(w.c.act_raw("stock_docs", &out, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "must say which serial leaves");
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"1","lots":"S1"}]})).await;
    w.c.act("stock_docs", &out, "release", json!({})).await;
    // Once gone, the serial can come back.
    let back = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":item,"qty":"1","unit_cost":"10","lots":"S1"}]})).await;
    w.c.act("stock_docs", &back, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn bins_are_enforced_and_transfers_keep_lots() {
    let st = state().await;
    let mut w = world(&st).await;
    let off = w.c.lookup_id("accounts", "3000").await;
    let binned = w.c.make("warehouses", json!({"code":"BIN","name":"Racked","use_bins":true})).await;
    w.c.make("bins", json!({"warehouse_id":binned,"code":"A1"})).await;
    w.c.make("bins", json!({"warehouse_id":binned,"code":"B2"})).await;
    let item = w.c.make("items", json!({"sku":"L2","name":"Paint","type":"stock","tracking":"lot"})).await;
    let doc = |bin: Option<&str>| json!({"type":"receipt","warehouse_id":binned,"offset_account_id":off,"lines":[{"item_id":item,"qty":"4","unit_cost":"3","lots":"LX","bin":bin}]});
    let (nobin, wrong, good) = (doc(None), doc(Some("ZZ")), doc(Some("A1")));
    let id = w.c.make("stock_docs", nobin).await;
    assert_eq!(w.c.act_raw("stock_docs", &id, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let id = w.c.make("stock_docs", wrong).await;
    assert_eq!(w.c.act_raw("stock_docs", &id, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let id = w.c.make("stock_docs", good).await;
    w.c.act("stock_docs", &id, "release", json!({})).await;
    // Bins cannot be switched off under stock.
    let (s, _) = w.c.call("PUT", &format!("/api/r/warehouses/{binned}"), Some(json!({"use_bins":false}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Move within the warehouse system: from a binned to a plain warehouse, the lot comes too.
    let t = w.c.make("stock_docs", json!({"type":"transfer","warehouse_id":binned,"to_warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"1","bin":"A1"}]})).await;
    w.c.act("stock_docs", &t, "release", json!({})).await;
    let loc = w.c.report("stock_by_location", "").await;
    assert!(loc.iter().any(|r| r["warehouse"] == "MAIN" && r["lot"] == "LX" && num(&r["qty"]) == d("1")), "{loc:?}");
    assert!(loc.iter().any(|r| r["warehouse"] == "BIN" && r["bin"] == "A1" && num(&r["qty"]) == d("3")), "{loc:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn standard_cost_carries_at_standard_and_reports_variance() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"STD1","name":"Bracket","type":"stock","cost_method":"standard"})).await;
    w.c.act("items", &item, "set_standard_cost", json!({"cost":"10"})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"4","unit_price":"12"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    let pnl = "from=2000-01-01&to=2100-01-01";
    let amount = |rows: &[serde_json::Value], code: &str| rows.iter().find(|r| r["code"] == code).map(|r| num(&r["amount"])).unwrap_or_default();
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["value"]), d("40"), "4 at standard 10, though paid 12");
    assert_eq!(amount(&w.c.report("income_statement", pnl).await, "5100"), d("8"));
    assert_books_balance(&mut w.c).await;
    // A new standard revalues what is on hand.
    w.c.act("items", &item, "set_standard_cost", json!({"cost":"11"})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["value"]), d("44"));
    assert_eq!(amount(&w.c.report("income_statement", pnl).await, "5100"), d("4"));
    assert_books_balance(&mut w.c).await;
    // The method cannot change with stock on hand.
    let (s, _) = w.c.call("PUT", &format!("/api/r/items/{item}"), Some(json!({"cost_method":"average"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = w.c.act_raw("items", &w.widget.clone(), "set_standard_cost", json!({"cost":"1"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "average cost items have no standard");
}

#[tokio::test]
async fn landed_cost_splits_between_stock_and_goods_already_sold() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"10","unit_price":"10"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    // 4 of the 10 leave before the freight bill turns up.
    let off = w.c.lookup_id("accounts", "5200").await;
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":widget,"qty":"4"}]})).await;
    w.c.act("stock_docs", &out, "release", json!({})).await;
    let clearing = w.c.lookup_id("accounts", "2020").await;
    let freight = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"Freight","qty":"1","unit_price":"50","account_id":clearing}]})).await;
    w.c.act("ap_bills", &freight, "release", json!({})).await;
    let lc = w.c.make("landed_costs", json!({"receipt_id":rc,"amount":"50"})).await;
    w.c.act("landed_costs", &lc, "release", json!({})).await;
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&v[0]["value"]), d("90"), "6 left at 10, plus 6/10 of the 50");
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5000").unwrap()["amount"]), d("20"), "the sold 4/10 go to cost of sales");
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2020"), "clearing nets to nothing: {tb:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn drop_shipment_skips_the_warehouse_and_flows_to_invoice() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":widget,"qty":"3","drop_ship":true,"vendor_id":w.vendor}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let (s, _) = w.c.act_raw("sales_orders", &so, "create_shipment", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing ships from our warehouse");
    let (s, _) = w.c.act_raw("sales_orders", &so, "create_invoice", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not until the vendor delivers");
    let po = w.c.act("sales_orders", &so, "create_drop_ship", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let (s, _) = w.c.act_raw("sales_orders", &so, "create_drop_ship", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "only once");
    let mut row = w.c.read("purchase_orders", &po).await;
    row["lines"][0]["unit_price"] = json!("40");
    w.c.call("PUT", &format!("/api/r/purchase_orders/{po}"), Some(row)).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    assert!(w.c.report("stock_valuation", "").await.is_empty(), "stock never touched");
    assert_eq!(num(&w.c.read("sales_orders", &so).await["lines"][0]["shipped_qty"]), d("3"));
    let bill = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed");
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5000").unwrap()["amount"]), d("120"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn returns_from_customers_and_to_vendors() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "40").await;
    let pnl = "from=2000-01-01&to=2100-01-01";
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"5"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;

    // Two come back: one restocked, one scrapped.
    let rma = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":w.wh,"reason":"Wrong size","lines":[
        {"item_id":widget,"qty":"1","unit_price":"100","unit_cost":"40"},{"item_id":widget,"qty":"1","unit_price":"100","restock":false}]})).await;
    w.c.act("customer_returns", &rma, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["qty"]), d("6"));
    let cogs = |rows: Vec<serde_json::Value>| num(&rows.iter().find(|r| r["code"] == "5000").unwrap()["amount"]);
    assert_eq!(cogs(w.c.report("income_statement", pnl).await), d("160"), "5 at 40 less 1 restocked");
    assert_books_balance(&mut w.c).await;
    let credit = w.c.act("customer_returns", &rma, "create_credit", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("ar_invoices", &credit).await["doc_type"], "credit");
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    w.c.act("ar_invoices", &credit, "apply_credit", json!({"invoice_id":inv,"amount":"200"})).await;
    let (s, _) = w.c.act_raw("customer_returns", &rma, "create_credit", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "credited once");
    assert_books_balance(&mut w.c).await;

    // Send 2 back to a vendor for a credit of 45 each, more than the 40 they cost us.
    let vr = w.c.make("vendor_returns", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"2","unit_price":"45"}]})).await;
    w.c.act("vendor_returns", &vr, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["qty"]), d("4"));
    let vc = w.c.act("vendor_returns", &vr, "create_credit", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ap_bills", &vc, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2030"), "clearing empties when the credit arrives: {tb:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_backdated_receipt_corrects_the_cost_of_later_issues() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let off = w.c.lookup_id("accounts", "3000").await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let today = chrono::Local::now().date_naive();
    let d10 = today - chrono::Duration::days(10);
    let d5 = today - chrono::Duration::days(5);
    let d2 = today - chrono::Duration::days(2);
    // 10 in at 10 on day -10; 5 out on day -2 at 10 each.
    let a = w.c.make("stock_docs", json!({"type":"receipt","date":d10,"warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":widget,"qty":"10","unit_cost":"10"}]})).await;
    w.c.act("stock_docs", &a, "release", json!({})).await;
    let b = w.c.make("stock_docs", json!({"type":"issue","date":d2,"warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":widget,"qty":"5"}]})).await;
    w.c.act("stock_docs", &b, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["value"]), d("50"));
    // A late receipt dated day -5: 10 more at 20, so the average before the issue was really 15.
    let late = w.c.make("stock_docs", json!({"type":"receipt","date":d5,"warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":widget,"qty":"10","unit_cost":"20"}]})).await;
    w.c.act("stock_docs", &late, "release", json!({})).await;
    let v = &w.c.report("stock_valuation", "").await[0];
    assert_eq!(num(&v["qty"]), d("15"));
    assert_eq!(num(&v["value"]), d("225"), "15 left at the true average of 15");
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5000").unwrap()["amount"]), d("25"), "5 issued cost 25 more than first thought");
    assert_books_balance(&mut w.c).await;
    // Another out-of-order entry on top of the correction still lands right.
    let late2 = w.c.make("stock_docs", json!({"type":"receipt","date":d10,"warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":widget,"qty":"10","unit_cost":"10"}]})).await;
    w.c.act("stock_docs", &late2, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn production_absorbs_labour_and_overhead_into_stock() {
    let st = state().await;
    let mut w = world(&st).await;
    let comp = w.c.make("items", json!({"sku":"C1","name":"Part","type":"stock"})).await;
    let fg = w.c.make("items", json!({"sku":"F1","name":"Assembly","type":"stock"})).await;
    w.stock_in(&comp, "10", "7").await;
    let wc = w.c.make("work_centers", json!({"code":"WC1","name":"Bench","labor_rate":"20","overhead_rate":"5"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"output_qty":"1","lines":[{"item_id":comp,"qty":"2"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"seq":10,"work_center_id":wc,"description":"Assemble","setup_hours":"1","run_hours_per_unit":"0.5"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"4","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &mo, "schedule", json!({"start":"2030-01-07"})).await;
    let row = w.c.read("production_orders", &mo).await;
    assert_eq!(num(&row["lines"][0]["planned_hours"]), d("3"), "1 setup + 4 x 0.5");
    assert_eq!(row["start_date"], "2030-01-07");
    // Actually took 4 hours.
    let mut edit = row.clone();
    edit["lines"][0]["actual_hours"] = json!("4");
    let (s, v) = w.c.call("PUT", &format!("/api/r/production_orders/{mo}"), Some(edit)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    let row = w.c.read("production_orders", &mo).await;
    assert_eq!(num(&row["material_cost"]), d("56"));
    assert_eq!(num(&row["labor_cost"]), d("80"));
    assert_eq!(num(&row["overhead_cost"]), d("20"));
    assert_eq!(num(&row["total_cost"]), d("156"));
    let stock = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&stock.iter().find(|r| r["sku"] == "F1").unwrap()["value"]), d("156"));
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "1210"), "work in progress clears: {tb:?}");
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "5310").unwrap()["credit"]), d("80"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn scheduling_queues_orders_on_a_work_center() {
    let st = state().await;
    let mut w = world(&st).await;
    let fg = w.c.make("items", json!({"sku":"F1","name":"Assembly","type":"stock"})).await;
    let comp = w.c.make("items", json!({"sku":"C1","name":"Part","type":"stock"})).await;
    let wc = w.c.make("work_centers", json!({"code":"WC1","name":"Bench","hours_per_day":"8"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"lines":[{"item_id":comp,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"work_center_id":wc,"run_hours_per_unit":"1"})).await;
    // Friday 2030-01-04: 6 hours fit, the next order takes 2 hours then rolls over the weekend.
    let a = w.c.make("production_orders", json!({"bom_id":bom,"qty":"6","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &a, "schedule", json!({"start":"2030-01-04"})).await;
    let b = w.c.make("production_orders", json!({"bom_id":bom,"qty":"6","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &b, "schedule", json!({"start":"2030-01-04"})).await;
    let row = w.c.read("production_orders", &b).await;
    assert_eq!(row["lines"][0]["start_date"], "2030-01-04");
    assert_eq!(row["end_date"], "2030-01-07", "skipped the weekend");
    assert!(!w.c.report("capacity_load", "").await.is_empty());
    // Rescheduling frees the old slot rather than double booking it.
    w.c.act("production_orders", &a, "schedule", json!({"start":"2030-02-04"})).await;
    let load = w.c.report("capacity_load", "").await;
    let jan4 = load.iter().find(|r| r["date"] == "2030-01-04").unwrap();
    assert_eq!(num(&jan4["hours"]), d("2"));
}

#[tokio::test]
async fn multi_level_planning_raises_orders_for_short_subassemblies() {
    let st = state().await;
    let mut w = world(&st).await;
    let raw = w.c.make("items", json!({"sku":"RAW","name":"Raw","type":"stock"})).await;
    let sub = w.c.make("items", json!({"sku":"SUB","name":"Subassembly","type":"stock"})).await;
    let top = w.c.make("items", json!({"sku":"TOP","name":"Product","type":"stock"})).await;
    let bsub = w.c.make("boms", json!({"code":"BS","item_id":sub,"output_qty":"5","lines":[{"item_id":raw,"qty":"5"}]})).await;
    let btop = w.c.make("boms", json!({"code":"BT","item_id":top,"lines":[{"item_id":sub,"qty":"2"}]})).await;
    w.stock_in(&sub, "1", "3").await;
    let mo = w.c.make("production_orders", json!({"bom_id":btop,"qty":"4","warehouse_id":w.wh})).await;
    let (s, _) = w.c.act_raw("production_orders", &mo, "complete", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "subassemblies are short");
    w.c.act("production_orders", &mo, "plan_components", json!({})).await;
    let orders = w.c.get("/api/r/production_orders?filter.status=draft").await;
    assert_eq!(orders["total"], 2);
    let child = orders["rows"].as_array().unwrap().iter().find(|r| r["id"] != mo.as_str()).unwrap().clone();
    assert_eq!(num(&child["qty"]), d("10"), "8 needed, 1 on hand, so 7 short: two whole batches of 5");
    assert_eq!(child["bom_id"], bsub.as_str());
    // Planning again does not raise more.
    w.c.act("production_orders", &mo, "plan_components", json!({})).await;
    assert_eq!(w.c.get("/api/r/production_orders?filter.status=draft").await["total"], 2);
    let mrp = w.c.report("mrp", "").await;
    assert_eq!(mrp.iter().find(|r| r["sku"] == "RAW").unwrap()["action"], "Buy");
    w.stock_in(&raw, "10", "1").await;
    let cid = child["id"].as_str().unwrap().to_string();
    w.c.act("production_orders", &cid, "complete", json!({})).await;
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // Bills that contain each other are caught, not looped on.
    let x = w.c.make("items", json!({"sku":"X","name":"X","type":"stock"})).await;
    let y = w.c.make("items", json!({"sku":"Y","name":"Y","type":"stock"})).await;
    let bx = w.c.make("boms", json!({"code":"BX","item_id":x,"lines":[{"item_id":y,"qty":"1"}]})).await;
    w.c.make("boms", json!({"code":"BY","item_id":y,"lines":[{"item_id":x,"qty":"1"}]})).await;
    let cyc = w.c.make("production_orders", json!({"bom_id":bx,"qty":"1","warehouse_id":w.wh})).await;
    let (s, v) = w.c.act_raw("production_orders", &cyc, "plan_components", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("contain each other"));
}

#[tokio::test]
async fn uk_payroll_matches_hand_worked_figures_and_posts_correctly() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let (s, _) = w.c.call("POST", "/api/r/payroll_rates/actions/load_uk", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "loaded once");
    let a = w.c.make("payroll_employees", json!({"code":"E1","name":"Ana","pay_basis":"salary","annual_salary":"36000","tax_code":"1257L"})).await;
    let b = w.c.make("payroll_employees", json!({"code":"E2","name":"Ben","pay_basis":"hourly","hourly_wage":"15","tax_code":"BR"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    let mut row = w.c.read("pay_runs", &run).await;
    let idx = |row: &serde_json::Value, e: &str| row["lines"].as_array().unwrap().iter().position(|l| l["employee_id"] == e).unwrap();
    let (ia, ib) = (idx(&row, &a), idx(&row, &b));
    // Ana: 3,000 gross. Tax 390.20, employee NI 156.16, employer NI 387.45. Net 2,453.64.
    assert_eq!(num(&row["lines"][ia]["gross"]), d("3000"));
    assert_eq!(num(&row["lines"][ia]["deductions"]), d("546.36"));
    assert_eq!(num(&row["lines"][ia]["net"]), d("2453.64"));
    assert_eq!(num(&row["lines"][ia]["employer_cost"]), d("387.45"));
    // Hourly pay comes from the hours entered, plus a bonus.
    row["lines"][ib]["hours"] = json!("100");
    row["lines"][ib]["extra_pay"] = json!("500");
    let (s, v) = w.c.call("PUT", &format!("/api/r/pay_runs/{run}"), Some(row)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let row = w.c.read("pay_runs", &run).await;
    // Ben: 2,000 gross. BR tax 400, employee NI 76.16, employer NI 237.45.
    assert_eq!(num(&row["lines"][ib]["gross"]), d("2000"));
    assert_eq!(num(&row["lines"][ib]["deductions"]), d("476.16"));
    let tb = w.c.report("trial_balance", "").await;
    let bal = |code: &str| tb.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default();
    assert_eq!(bal("6000"), d("5000"));
    assert_eq!(bal("6010"), d("624.90"));
    assert_eq!(bal("2210"), -(d("2453.64") + d("1523.84")));
    assert_eq!(bal("2220"), -(d("546.36") + d("476.16") + d("624.90")));
    assert_books_balance(&mut w.c).await;
    let (s, _) = w.c.call("PUT", &format!("/api/r/pay_runs/{run}"), Some(json!({"period_no":2}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "released runs are locked");
    w.c.act("pay_runs", &run, "pay", json!({})).await;
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2210"), "net pay cleared: {tb:?}");
    assert_books_balance(&mut w.c).await;

    // Month 2 is cumulative: Ana's tax to date is 780.60, so 390.40 this month.
    let run2 = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":2,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run2, "calculate", json!({})).await;
    let row2 = w.c.read("pay_runs", &run2).await;
    assert_eq!(num(&row2["lines"][idx(&row2, &a)]["deductions"]), d("546.56"), "390.40 tax + 156.16 NI");
    let slips = w.c.report("payslips", &format!("run_id={run}")).await;
    assert!(slips.iter().any(|r| r["employee"] == "Ana" && r["item"] == "Income tax" && num(&r["amount"]) == d("-390.20")), "{slips:?}");
    let ytd = w.c.report("payroll_summary", "tax_year_start=2026-04-06").await;
    assert_eq!(ytd.len(), 2);

    // A bad tax code stops the run with a clear reason.
    let c3 = w.c.make("payroll_employees", json!({"code":"E3","name":"Cat","annual_salary":"30000","tax_code":"nonsense"})).await;
    let (s, v) = w.c.act_raw("pay_runs", &run2, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("nonsense"), "{v}");
    w.c.call("PUT", &format!("/api/r/payroll_employees/{c3}"), Some(json!({"payroll_active":false}))).await;
    w.c.act("pay_runs", &run2, "calculate", json!({})).await;
}

#[tokio::test]
async fn field_service_job_from_booking_to_invoice() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "40").await;
    let tech = w.c.make("employees", json!({"code":"T1","name":"Tech"})).await;
    let eq = w.c.make("equipment", json!({"code":"EQ1","name":"Boiler","customer_id":w.customer,"serial_number":"B-77"})).await;
    let so = w.c.make("service_orders", json!({"party_id":w.customer,"equipment_id":eq,"warehouse_id":w.wh,"description":"Leak","lines":[
        {"item_id":widget,"qty":"2"},{"item_id":w.service,"qty":"1","unit_price":"80"}]})).await;
    w.c.act("service_orders", &so, "open", json!({})).await;
    let book = |so: &str, s: &str, e: &str| json!({"order_id":so,"employee_id":tech,"starts_at":s,"ends_at":e});
    let a1 = book(&so, "2030-05-01T09:00:00Z", "2030-05-01T11:00:00Z");
    let a2 = book(&so, "2030-05-01T10:00:00Z", "2030-05-01T12:00:00Z");
    let a3 = book(&so, "2030-05-01T11:00:00Z", "2030-05-01T12:00:00Z");
    let apt = w.c.make("service_appointments", a1).await;
    let (s, v) = w.c.call("POST", "/api/r/service_appointments", Some(a2)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "double booking is refused: {v}");
    w.c.make("service_appointments", a3).await;
    assert_eq!(w.c.report("service_schedule", "from=2030-05-01&to=2030-05-01").await.len(), 2);

    let (s, _) = w.c.act_raw("service_orders", &so, "create_invoice", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "finish the job first");
    w.c.act("service_orders", &so, "complete", json!({})).await;
    assert_eq!(w.c.read("service_appointments", &apt).await["status"], "done");
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["qty"]), d("3"), "parts left stock");
    assert_books_balance(&mut w.c).await;
    let inv = w.c.act("service_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["subtotal"]), d("280"), "2 at 100 plus 80 labour");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let so2 = w.c.make("service_orders", json!({"party_id":w.customer,"under_warranty":true,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    w.c.act("service_orders", &so2, "open", json!({})).await;
    w.c.act("service_orders", &so2, "complete", json!({})).await;
    let (s, _) = w.c.act_raw("service_orders", &so2, "create_invoice", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "warranty work is not invoiced");
}

#[tokio::test]
async fn fifo_issues_oldest_cost_first_and_layers_stay_exact() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"FF","name":"Fifo","type":"stock","cost_method":"fifo","sale_price":"20"})).await;
    let off = w.c.lookup_id("accounts", "3000").await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    w.stock_in(&item, "10", "5").await;
    w.stock_in(&item, "10", "7").await;
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":"15"}]})).await;
    w.c.act("stock_docs", &out, "release", json!({})).await;
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&v[0]["value"]), d("35"), "10 at 5 and 5 at 7 left, so 5 remain at 7");
    assert_books_balance(&mut w.c).await;
    // Thirds round, but emptying a layer takes all of it.
    let _ = off;
    w.stock_in(&item, "3", "3.33").await;
    for _ in 0..8 {
        let o = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":"1"}]})).await;
        w.c.act("stock_docs", &o, "release", json!({})).await;
        assert_books_balance(&mut w.c).await;
    }
    assert!(w.c.report("stock_valuation", "").await.is_empty(), "no value left behind");
    // Landed cost lands on what is still in stock, and the method cannot change under stock.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"4","unit_price":"10"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    let lc = w.c.make("landed_costs", json!({"receipt_id":rc,"amount":"8"})).await;
    w.c.act("landed_costs", &lc, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["value"]), d("48"));
    assert_books_balance(&mut w.c).await;
    let (s, _) = w.c.call("PUT", &format!("/api/r/items/{item}"), Some(json!({"cost_method":"average"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Layers follow a transfer, and a shipment takes from the right warehouse.
    let wh2 = w.c.make("warehouses", json!({"code":"W2","name":"Second"})).await;
    let t = w.c.make("stock_docs", json!({"type":"transfer","warehouse_id":w.wh,"to_warehouse_id":wh2,"lines":[{"item_id":item,"qty":"1"}]})).await;
    w.c.act("stock_docs", &t, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn units_of_measure_convert_for_stock_and_keep_prices_per_unit() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"BOLT","name":"Bolt","type":"stock","uom":"each","sale_price":"2"})).await;
    w.c.make("item_uoms", json!({"item_id":item,"uom":"box","factor":"12"})).await;
    // Buy 5 boxes at 18 a box: 60 each in stock, at 1.50 each.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"5","uom":"box","unit_price":"18"}]})).await;
    assert_eq!(num(&w.c.read("purchase_orders", &po).await["subtotal"]), d("90"));
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("receipts", &rc, "release", json!({})).await;
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&v[0]["qty"]), d("60"));
    assert_eq!(num(&v[0]["value"]), d("90"));
    assert_eq!(num(&w.c.read("items", &item).await["last_cost"]), d("1.5"), "cost per base unit");
    let bill = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let b = w.c.read("ap_bills", &bill).await;
    assert_eq!(b["lines"][0]["uom"], "box");
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let tb = w.c.report("trial_balance", "").await;
    assert!(tb.iter().all(|r| r["code"] != "2010"), "{tb:?}");

    // Sell 2 boxes: price defaults to 12 x the each price, and 24 leave stock.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"2","uom":"box"}]})).await;
    let row = w.c.read("sales_orders", &so).await;
    assert_eq!(num(&row["subtotal"]), d("48"));
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["qty"]), d("36"));
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed");
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "5000").unwrap()["amount"]), d("36"), "24 at 1.50");
    assert_books_balance(&mut w.c).await;

    // A stock adjustment in boxes, and an unknown unit is explained.
    let adj = w.c.lookup_id("accounts", "5200").await;
    let d1 = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":"1","uom":"box"}]})).await;
    w.c.act("stock_docs", &d1, "release", json!({})).await;
    assert_eq!(num(&w.c.report("stock_valuation", "").await[0]["qty"]), d("24"));
    let (s, v) = w.c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":w.customer,"lines":[{"item_id":item,"qty":"1","uom":"pallet"}]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("no conversion"), "{v}");
}

async fn payroll_world(st: &keelson::AppState) -> World {
    let mut w = world(st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w
}

#[tokio::test]
async fn scottish_loans_and_pension_all_land_on_the_payslip_correctly() {
    let st = state().await;
    let mut w = payroll_world(&st).await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Isla Reid","annual_salary":"36000","tax_code":"S1257L","student_loan_plan":"2","postgraduate_loan":true})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":"2026-04-30","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let slips = w.c.report("payslips", &format!("run_id={run}")).await;
    let item = |name: &str| num(&slips.iter().find(|r| r["item"] == name).unwrap_or_else(|| panic!("{name}: {slips:?}"))["amount"]);
    // Scottish bands on 1,951 taxable. Plan 2: 551.25 at 9% is 49. Postgraduate: 1,250 at 6% is 75.
    assert_eq!(item("Income tax, Scotland"), d("-392.27"));
    assert!(slips.iter().all(|r| r["item"] != "Income tax"), "only one income tax: {slips:?}");
    assert_eq!(item("Employee National Insurance"), d("-156.16"));
    assert_eq!(item("Student loan, plan 2"), d("-49"));
    assert_eq!(item("Postgraduate loan"), d("-75"));
    assert_eq!(item("Net pay"), d("2327.57"));
    assert_books_balance(&mut w.c).await;

    // A pension comes off before tax: 124 employee, 74.40 employer, on 2,480 of qualifying pay.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"tax_code":"1257L","student_loan_plan":null,"postgraduate_loan":false,"pension_member":true}))).await;
    let run2 = w.c.make("pay_runs", json!({"tax_year_start":"2027-04-06","period_no":1,"pay_date":"2027-04-30","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run2, "release", json!({})).await;
    let slips = w.c.report("payslips", &format!("run_id={run2}")).await;
    let item = |name: &str| num(&slips.iter().find(|r| r["item"] == name).unwrap_or_else(|| panic!("{name}: {slips:?}"))["amount"]);
    assert_eq!(item("Pension, employee"), d("-124"));
    assert_eq!(item("Employer paid: Pension, employer"), d("74.40"));
    assert_eq!(item("Income tax"), d("-365.40"), "taxable falls to 2,876, less 1,048.25 free, floored at 1,827");
    assert_eq!(item("Employee National Insurance"), d("-156.16"), "NI is not reduced by a net pay pension");
    let tb = w.c.report("trial_balance", "as_of=2027-04-30").await;
    let row = tb.iter().find(|r| r["code"] == "2225").unwrap();
    assert_eq!(num(&row["credit"]), d("198.40"), "owed to the pension scheme");
    assert_books_balance(&mut w.c).await;
    w.c.get("/api/reports/pension_assessment?as_of=2026-11-01").await;
}

#[tokio::test]
async fn statutory_pay_flows_to_payslip_and_what_is_due_to_hmrc() {
    let st = state().await;
    let mut w = payroll_world(&st).await;
    w.c.put_settings_small().await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Mia Khan","pay_basis":"hourly","hourly_wage":"0","tax_code":"1257L"})).await;
    // Maternity from 6 July: 31 days of July in the period, all within the first six weeks: 90% of 700 is 630 a week.
    let (s, _) = w.c.call("POST", "/api/r/statutory_absences", Some(json!({"employee_id":e,"kind":"smp","start_date":"2026-07-06","end_date":"2027-04-04","average_weekly_earnings":"700"}))).await;
    assert_eq!(s, StatusCode::OK);
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":4,"pay_date":"2026-07-31","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    let row = w.c.read("pay_runs", &run).await;
    // 26 days from 6 July to 31 July, at 630 / 7 = 90 a day.
    assert_eq!(num(&row["lines"][0]["statutory_pay"]), d("2340"));
    assert_eq!(num(&row["lines"][0]["gross"]), d("2340"));
    w.c.act("pay_runs", &run, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    let p32 = w.c.report("p32", "tax_year_start=2026-04-06").await;
    let m = p32.iter().find(|r| r["month"] == 4).unwrap();
    assert_eq!(num(&m["reclaimed"]), d("2550.60"), "a small employer reclaims 109% of 2,340");
    assert_eq!(m["due_by"], "2026-08-22");
    assert_eq!(num(&m["allowance"]), num(&m["employer_ni"]), "Employment Allowance covers employer NI first");
    let (s, v) = w.c.call("GET", "/api/payroll/eps.xml?date=2026-07-10", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let eps = v.as_str().unwrap();
    assert!(eps.contains("<TaxMonth>4</TaxMonth>") && eps.contains("<SMPRecovered>2550.60</SMPRecovered>") && eps.contains("<EmpAllceInd>yes</EmpAllceInd>"), "{eps}");
    w.c.get("/api/reports/p60?tax_year_start=2026-04-06").await;
}

#[tokio::test]
async fn fps_file_needs_complete_records_and_escapes_what_is_in_them() {
    let st = state().await;
    let mut w = payroll_world(&st).await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Sean O'Neil <Jr>","annual_salary":"36000","tax_code":"1257L"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":"2026-04-30","bank_account_id":w.bank})).await;
    let (s, _) = w.c.call("GET", &format!("/api/payroll/runs/{run}/fps.xml"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "no employer references yet");
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00045678"}))).await;
    let (s, v) = w.c.call("GET", &format!("/api/payroll/runs/{run}/fps.xml"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not released: {v}");
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let (s, v) = w.c.call("GET", &format!("/api/payroll/runs/{run}/fps.xml"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let msg = v["error"].as_str().unwrap();
    assert!(msg.contains("National Insurance") && msg.contains("date of birth") && msg.contains("gender"), "says exactly what is missing: {msg}");
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"tax_reference":"AB123456C","date_of_birth":"1990-02-03","gender":"M"}))).await;
    let (s, v) = w.c.call("GET", &format!("/api/payroll/runs/{run}/fps.xml"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let xml = v.as_str().unwrap();
    assert!(xml.contains("<NINO>AB123456C</NINO>"), "{xml}");
    assert!(xml.contains("O&apos;Neil") || xml.contains("&lt;Jr&gt;"), "names are escaped: {xml}");
    assert!(!xml.contains("<Jr>"));
    assert!(xml.contains("<RelatedTaxYear>26-27</RelatedTaxYear>"));
    assert!(xml.contains("<TaxDeductedOrRefunded>390.20</TaxDeductedOrRefunded>"), "{xml}");
    assert!(xml.contains("<EmpeeContribnsInPd>156.16</EmpeeContribnsInPd>"));
}

#[tokio::test]
async fn a_quote_becomes_its_own_order_and_stays_as_sent() {
    let st = state().await;
    let mut w = world(&st).await;
    let q = w.c.make("sales_quotes", json!({"party_id":w.customer,"warehouse_id":w.wh,"valid_until":"2100-01-31","lines":[{"item_id":w.widget,"qty":"3","unit_price":"95"}]})).await;
    let quote = w.c.read("sales_quotes", &q).await;
    assert!(quote["number"].as_str().unwrap().starts_with("Q-"), "{}", quote["number"]);
    assert_eq!(num(&quote["subtotal"]), d("285"), "priced like an order");
    // Quotes and orders each see only their own.
    assert_eq!(w.c.call("GET", &format!("/api/r/sales_orders/{q}"), None).await.0, StatusCode::NOT_FOUND);
    let empty = w.c.make("sales_quotes", json!({"party_id":w.customer})).await;
    assert_eq!(w.c.act_raw("sales_quotes", &empty, "mark_sent", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to send");
    assert_eq!(w.c.act_raw("sales_quotes", &empty, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to accept");

    w.c.act("sales_quotes", &q, "mark_sent", json!({})).await;
    let (s, _) = w.c.call("GET", &format!("/api/pdf/sales_quotes/{q}"), None).await;
    assert_eq!(s, StatusCode::OK);
    let so = w.c.act("sales_quotes", &q, "accept", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let order = w.c.read("sales_orders", &so).await;
    assert!(order["number"].as_str().unwrap().starts_with("SO-"));
    assert_eq!(order["status"], "draft");
    assert_eq!(order["quote_id"], q.as_str());
    assert_eq!(num(&order["subtotal"]), d("285"), "the price as quoted, not looked up again");
    assert_eq!(num(&order["lines"][0]["qty"]), d("3"));
    let after = w.c.read("sales_quotes", &q).await;
    assert_eq!(after["status"], "accepted");
    assert_eq!(after["order_id"], so.as_str());
    assert_eq!(w.c.act_raw("sales_quotes", &q, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    assert_eq!(w.c.call("PUT", &format!("/api/r/sales_quotes/{q}"), Some(json!({"notes":"changed"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "what was accepted stays");
    w.c.act("sales_orders", &so, "confirm", json!({})).await;

    // Turned down, and brought back to try again.
    let q2 = w.c.make("sales_quotes", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    w.c.act("sales_quotes", &q2, "decline", json!({})).await;
    assert_eq!(w.c.act_raw("sales_quotes", &q2, "accept", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("sales_quotes", &q2, "reopen", json!({})).await;
    assert_eq!(w.c.read("sales_quotes", &q2).await["status"], "draft");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn what_was_received_and_not_yet_billed_is_listed_as_at_a_date_and_agrees_with_the_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let received = today - chrono::Duration::days(5);
    // 3 units worth 100.00 in all, received five days ago; one of them billed today, clearing 33.33.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"date":received,"rate":"1","lines":[{"item_id":w.widget,"qty":"3","unit_price":"33.3333"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut r = w.c.read("receipts", &rc).await;
    r["date"] = json!(received);
    let (s, v) = w.c.call("PUT", &format!("/api/r/receipts/{rc}"), Some(r)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    w.c.act("receipts", &rc, "release", json!({})).await;
    let id = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut b = w.c.read("ap_bills", &id).await;
    b["lines"][0]["qty"] = json!("1");
    assert_eq!(w.c.call("PUT", &format!("/api/r/ap_bills/{id}"), Some(b)).await.0, StatusCode::OK);
    w.c.act("ap_bills", &id, "release", json!({})).await;

    let rows = w.c.report("received_not_billed", "").await;
    let line = &rows[0];
    assert_eq!((num(&line["qty"]), num(&line["billed"]), num(&line["waiting"]), num(&line["value"]), line["days"].as_i64()), (d("3"), d("1"), d("2"), d("66.67"), Some(5)));
    let named = |rows: &[serde_json::Value], n: &str| rows.iter().find(|x| x["vendor"] == n).map(|x| num(&x["value"]));
    assert_eq!((named(&rows, "Total"), named(&rows, "In the ledger"), named(&rows, "Difference")), (Some(d("66.67")), Some(d("66.67")), None));
    // The day before the bill, all three were still waiting; the day before they arrived, nothing was.
    let rows = w.c.report("received_not_billed", &format!("as_of={}", today - chrono::Duration::days(1))).await;
    assert_eq!((num(&rows[0]["waiting"]), named(&rows, "Total"), named(&rows, "In the ledger")), (d("3"), Some(d("100.00")), Some(d("100.00"))));
    let rows = w.c.report("received_not_billed", &format!("as_of={}", received - chrono::Duration::days(1))).await;
    assert_eq!((rows.len(), named(&rows, "Total"), named(&rows, "In the ledger")), (2, Some(d("0")), Some(d("0"))));
    // Billing the rest clears the list.
    let id = w.c.act("purchase_orders", &po, "create_bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ap_bills", &id, "release", json!({})).await;
    let rows = w.c.report("received_not_billed", "").await;
    assert_eq!((rows.len(), named(&rows, "Total"), named(&rows, "In the ledger")), (2, Some(d("0")), Some(d("0"))));
    // Voiding that bill tomorrow puts the two back on the list from tomorrow, and leaves today as it was.
    let tomorrow = today + chrono::Duration::days(1);
    w.c.act("ap_bills", &id, "void", json!({"date": tomorrow})).await;
    let rows = w.c.report("received_not_billed", "").await;
    assert_eq!((rows.len(), named(&rows, "Total"), named(&rows, "In the ledger"), named(&rows, "Difference")), (2, Some(d("0")), Some(d("0")), None));
    let rows = w.c.report("received_not_billed", &format!("as_of={tomorrow}")).await;
    assert_eq!((num(&rows[0]["waiting"]), named(&rows, "Total"), named(&rows, "In the ledger"), named(&rows, "Difference")), (d("2"), Some(d("66.67")), Some(d("66.67")), None));
    let (mut seller, _) = crate::builder::join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.call("GET", "/api/reports/received_not_billed", None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn customers_and_items_from_a_file_take_the_companys_usual_tax() {
    let st = state().await;
    let mut w = world(&st).await;
    let (s, v) = w.c.call_text("POST", "/api/r/customers/import", "code,name\nC-IMP,Imported Ltd\n").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = w.c.call_text("POST", "/api/r/items/import", "sku,name,sale_price\nIMP-1,Imported thing,10\n").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let cust = w.c.lookup_id("customers", "C-IMP").await;
    assert_eq!(w.c.read("customers", &cust).await["tax_code_id"], json!(w.std), "the customer");
    let item = w.c.lookup_id("items", "IMP-1").await;
    assert_eq!(w.c.read("items", &item).await["tax_code_id"], json!(w.std), "the item");
    // A line with no item, to the imported customer: 20 and 4 of VAT, not 20 alone.
    let sales = w.c.lookup_id("accounts", "4000").await;
    let inv = w.c.make("ar_invoices", json!({"party_id":cust,"lines":[{"description":"Goodwill","qty":"1","unit_price":"20","account_id":sales}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("24"));
}
