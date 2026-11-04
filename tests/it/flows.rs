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
    let (s, v) = w.c.act_raw("shipments", &sh, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Not enough stock"), "{v}");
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
    let row = w.c.read("sales_orders", &so).await;
    assert_eq!(row["order_type"], "quote");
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
    ledgerwright::demo::seed(&st, &email, "demo-password-123").await.unwrap_or_else(|e| panic!("{e}"));
    let mut c = anon(&st);
    c.post("/api/auth/login", json!({"email":email,"password":"demo-password-123"})).await;
    assert_books_balance(&mut c).await;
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
