use crate::support::*;
use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};

async fn teammate(st: &keelson::AppState, c: &mut Client) -> Client {
    let role = c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Administrator").unwrap()["id"].clone();
    let inv = c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn new_vendor_bank_details_need_a_second_person_before_money_goes_there() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let v = w.c.make("vendors", json!({"code":"BK","name":"Banked","sort_code":"11-22-33","account_number":"12345678"})).await;
    assert_eq!(w.c.read("vendors", &v).await["bank_check"], "Waiting for a second person");
    // Alone in the company: nobody to ask, so it does not lock them out.
    w.c.act("vendors", &v, "confirm_bank", json!({})).await;
    assert_eq!(w.c.read("vendors", &v).await["bank_check"], "Confirmed");
    assert_eq!(w.c.act_raw("vendors", &v, "confirm_bank", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");

    let mut other = teammate(&st, &mut w.c).await;
    // Someone changes where the money goes. Editing anything else would not matter.
    w.c.call("PUT", &format!("/api/r/vendors/{v}"), Some(json!({"name":"Banked Ltd"}))).await;
    assert_eq!(w.c.read("vendors", &v).await["bank_check"], "Confirmed", "a new name changes nothing");
    w.c.call("PUT", &format!("/api/r/vendors/{v}"), Some(json!({"account_number":"87654321"}))).await;
    assert_eq!(w.c.read("vendors", &v).await["bank_check"], "Waiting for a second person");

    let bill = w.c.make("ap_bills", json!({"party_id":v,"due_date":today,"lines":[{"description":"x","qty":"1","unit_price":"50"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":w.bank,"date":today,"through":today})).await;
    let run = w.c.get("/api/r/payment_runs").await["rows"][0]["id"].as_str().unwrap().to_string();
    let (s, m) = w.c.act_raw("payment_runs", &run, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m["error"].as_str().unwrap().contains("Banked Ltd"));
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("50"), "nothing moved");

    // The person who typed them cannot wave them through.
    let (s, m) = w.c.act_raw("vendors", &v, "confirm_bank", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m["error"].as_str().unwrap().contains("Someone else"));
    other.act("vendors", &v, "confirm_bank", json!({})).await;
    w.c.act("payment_runs", &run, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("0"));
    assert!(w.c.call("GET", &format!("/api/pay-runs/{run}/bacs.csv"), None).await.0.is_success());

    // Changed after release: the file refuses too, since it would carry the new details.
    w.c.call("PUT", &format!("/api/r/vendors/{v}"), Some(json!({"sort_code":"99-99-99"}))).await;
    assert_eq!(w.c.call("GET", &format!("/api/pay-runs/{run}/bacs.csv"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // The record cannot claim its own confirmation.
    w.c.call("PUT", &format!("/api/r/vendors/{v}"), Some(json!({"bank_confirmed_at":"2026-01-01","bank_confirmed_by":uuid::Uuid::new_v4()}))).await;
    assert_eq!(w.c.read("vendors", &v).await["bank_check"], "Waiting for a second person");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn one_settlement_can_be_undone_and_the_rest_stand() {
    let st = state().await;
    let mut w = world(&st).await;
    let i1 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"a","qty":"1","unit_price":"100"}]})).await;
    let i2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"b","qty":"1","unit_price":"200"}]})).await;
    w.c.act("ar_invoices", &i1, "release", json!({})).await;
    w.c.act("ar_invoices", &i2, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"300","lines":[{"invoice_id":i1,"amount":"100"},{"invoice_id":i2,"amount":"200"}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    w.c.act("ar_payments", &pay, "undo", json!({"invoice_id":i1})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &i1).await["open_balance"]), d("100"));
    assert_eq!(num(&w.c.read("ar_invoices", &i2).await["open_balance"]), d("0"), "the other stands");
    assert_eq!(num(&w.c.read("ar_payments", &pay).await["unapplied"]), d("100"));
    assert_books_balance(&mut w.c).await;
    // From the invoice's side too, and only that payment's part of it.
    let i3 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"c","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &i3, "release", json!({})).await;
    let (p1, p2) = (w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"30","lines":[{"invoice_id":i3,"amount":"30"}]})).await, w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"40","lines":[{"invoice_id":i3,"amount":"40"}]})).await);
    w.c.act("ar_payments", &p1, "release", json!({})).await;
    w.c.act("ar_payments", &p2, "release", json!({})).await;
    w.c.act("ar_invoices", &i3, "write_off", json!({"amount":"5"})).await;
    w.c.act("ar_invoices", &i3, "undo", json!({"payment_id":p1})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &i3).await["open_balance"]), d("55"), "100 - 40 - 5: the write-off stays");
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &i3, "undo", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &i3).await["open_balance"]), d("100"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn stock_on_the_road_is_in_neither_warehouse_and_short_arrivals_are_written_off() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    let far = w.c.make("warehouses", json!({"code":"FAR","name":"Far"})).await;
    w.stock_in(&widget, "10", "3.33").await;
    let t = w.c.make("transfer_orders", json!({"from_warehouse_id":wh,"to_warehouse_id":far,"lines":[{"item_id":widget,"qty":"7"}]})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("10"), "a draft moves nothing");
    assert_eq!(w.c.act_raw("transfer_orders", &t, "receive", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not before it ships");
    w.c.act("transfer_orders", &t, "ship", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("3"), "out of the first, not yet in the second");
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "1250").unwrap()["debit"]), d("23.31"));
    assert_books_balance(&mut w.c).await;
    assert_eq!(w.c.act_raw("transfer_orders", &t, "ship", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    // Two go missing.
    let mut row = w.c.read("transfer_orders", &t).await;
    row["lines"][0]["received_qty"] = json!("5");
    w.c.call("PUT", &format!("/api/r/transfer_orders/{t}"), Some(json!({"lines":row["lines"]}))).await;
    w.c.act("transfer_orders", &t, "receive", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("8"));
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert!(tb.iter().find(|r| r["code"] == "1250").is_none_or(|r| num(&r["debit"]) == d("0") && num(&r["credit"]) == d("0")), "nothing left on the road");
    assert_books_balance(&mut w.c).await;

    // A penny that will not divide evenly still all goes somewhere.
    let lumpy = w.c.make("items", json!({"sku":"L","name":"Lumpy","type":"stock"})).await;
    w.stock_in(&lumpy, "3", "0.3333").await;
    let t2 = w.c.make("transfer_orders", json!({"from_warehouse_id":wh,"to_warehouse_id":far,"lines":[{"item_id":lumpy,"qty":"3","received_qty":"1"}]})).await;
    w.c.act("transfer_orders", &t2, "ship", json!({})).await;
    w.c.act("transfer_orders", &t2, "receive", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // Lots keep their identity on the road, and a tracked short arrival needs a person.
    let lot = w.c.make("items", json!({"sku":"LT","name":"Lotted","type":"stock","tracking":"lot"})).await;
    let doc = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":wh,"lines":[{"item_id":lot,"qty":"5","unit_cost":"2","lots":"A1","expires_on":"2030-01-01"}]})).await;
    w.c.act("stock_docs", &doc, "release", json!({})).await;
    let t3 = w.c.make("transfer_orders", json!({"from_warehouse_id":wh,"to_warehouse_id":far,"lines":[{"item_id":lot,"qty":"5","lots":"A1"}]})).await;
    w.c.act("transfer_orders", &t3, "ship", json!({})).await;
    let mut r3 = w.c.read("transfer_orders", &t3).await;
    r3["lines"][0]["received_qty"] = json!("4");
    w.c.call("PUT", &format!("/api/r/transfer_orders/{t3}"), Some(json!({"lines":r3["lines"]}))).await;
    assert_eq!(w.c.act_raw("transfer_orders", &t3, "receive", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    r3 = w.c.read("transfer_orders", &t3).await;
    r3["lines"][0]["received_qty"] = json!("5");
    w.c.call("PUT", &format!("/api/r/transfer_orders/{t3}"), Some(json!({"lines":r3["lines"]}))).await;
    w.c.act("transfer_orders", &t3, "receive", json!({})).await;
    let places = w.c.get("/api/scan/LT").await;
    assert_eq!(places["places"][0]["lot"], "A1");
    assert_eq!(places["places"][0]["warehouse"], "FAR");
    assert_eq!(places["places"][0]["expires_on"], "2030-01-01");
    assert_books_balance(&mut w.c).await;
    // More than was sent is not something a transfer can explain.
    let t4 = w.c.make("transfer_orders", json!({"from_warehouse_id":wh,"to_warehouse_id":far,"lines":[{"item_id":widget,"qty":"1","received_qty":"2"}]})).await;
    w.c.act("transfer_orders", &t4, "ship", json!({})).await;
    assert_eq!(w.c.act_raw("transfer_orders", &t4, "receive", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_wave_picks_together_and_packing_catches_mistakes() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    w.c.call("PUT", &format!("/api/r/items/{widget}"), Some(json!({"barcode":"999"}))).await;
    w.stock_in(&widget, "10", "5").await;
    w.c.call("PUT", &format!("/api/r/warehouses/{wh}"), Some(json!({"require_packing":true}))).await;
    let mut ships = vec![];
    for q in ["2", "3"] {
        let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":q}]})).await;
        w.c.act("sales_orders", &so, "confirm", json!({})).await;
        ships.push(w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string());
    }
    let m = w.c.post("/api/r/pick_waves/actions/create", json!({"warehouse_id":wh})).await;
    assert!(m["message"].as_str().unwrap().contains("2 shipments"), "{m}");
    let m = w.c.post("/api/r/pick_waves/actions/create", json!({"warehouse_id":wh})).await;
    assert!(m["message"].as_str().unwrap().contains("No shipments"), "already gathered: {m}");
    let wave = w.c.get("/api/r/pick_waves").await["rows"][0]["id"].as_str().unwrap().to_string();
    let (s, _, b) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pick_waves/{wave}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b.starts_with(b"%PDF"));
    assert_eq!(w.c.act_raw("pick_waves", &wave, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not until picked");
    w.c.act("pick_waves", &wave, "picked", json!({})).await;

    // Not packed yet, so nothing goes, and the error says which.
    let (s, v) = w.c.act_raw("pick_waves", &wave, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("SHP-"), "{v}");
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("10"));
    // The wrong thing, or too many, is refused at the bench.
    let (s, _) = w.c.call("POST", &format!("/api/shipments/{}/pack", ships[0]), Some(json!({"code":"nope"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let other = w.c.make("items", json!({"sku":"OT","name":"Other","type":"stock"})).await;
    let _ = other;
    let (s, _) = w.c.call("POST", &format!("/api/shipments/{}/pack", ships[0]), Some(json!({"code":"OT"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not on this shipment");
    let (s, _) = w.c.call("POST", &format!("/api/shipments/{}/pack", ships[0]), Some(json!({"code":"999","qty":"3"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "too many");
    w.c.post(&format!("/api/shipments/{}/pack", ships[0]), json!({"code":"999"})).await;
    let r = w.c.post(&format!("/api/shipments/{}/pack", ships[0]), json!({"code":"999"})).await;
    assert_eq!(num(&r["left"]), d("0"));
    w.c.post(&format!("/api/shipments/{}/pack", ships[1]), json!({"code":"999","qty":"3"})).await;
    w.c.act("pick_waves", &wave, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("5"));
    assert_eq!(w.c.read("shipments", &ships[0]).await["status"], "released");
    let (s, _) = w.c.call("POST", &format!("/api/shipments/{}/pack", ships[0]), Some(json!({"code":"999"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "already gone");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn returns_understand_units_kits_and_exact_cost() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    // Returns in boxes of 12.
    w.c.make("item_uoms", json!({"item_id":widget,"uom":"box","factor":"12"})).await;
    w.stock_in(&widget, "24", "2").await;
    let rv = w.c.make("vendor_returns", json!({"party_id":w.vendor,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1","uom":"box","unit_price":"24"}]})).await;
    w.c.act("vendor_returns", &rv, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("12"), "a box is twelve");
    let rc = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1","uom":"box","unit_price":"100"}]})).await;
    w.c.act("customer_returns", &rc, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("24"));
    assert_books_balance(&mut w.c).await;
    let bad = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1","uom":"crate"}]})).await;
    assert_eq!(w.c.act_raw("customer_returns", &bad, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a unit nobody defined");

    // A kit comes back as its parts, and its cost of sale comes back with them.
    let part = w.c.make("items", json!({"sku":"PT","name":"Part","type":"stock"})).await;
    w.stock_in(&part, "10", "4").await;
    let kit = w.c.make("items", json!({"sku":"KIT","name":"Kit","type":"kit","sale_price":"50","lines":[{"component_id":part,"qty":"2"}]})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"3"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &part).await["on_hand"]), d("4"));
    let cogs = |rows: &[serde_json::Value]| rows.iter().find(|r| r["code"] == "5000").map(|r| num(&r["amount"])).unwrap_or_default();
    let before = cogs(&w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await);
    let back = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"1","unit_price":"50"}]})).await;
    w.c.act("customer_returns", &back, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &part).await["on_hand"]), d("6"));
    assert_eq!(cogs(&w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await), before - d("8"));
    assert_books_balance(&mut w.c).await;

    // FIFO goes back at what it left at, not at today's newer price.
    let f = w.c.make("items", json!({"sku":"FF","name":"Fifo","type":"stock","cost_method":"fifo"})).await;
    w.stock_in(&f, "1", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":f,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    w.stock_in(&f, "1", "30").await;
    let back = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":f,"qty":"1"}]})).await;
    w.c.act("customer_returns", &back, "release", json!({})).await;
    assert_eq!(num(&w.c.read("customer_returns", &back).await["lines"][0]["value"]), d("10"));
    assert_books_balance(&mut w.c).await;
}

async fn stock_on(w: &mut World, item: &str, kind: &str, date: &str, qty: &str, cost: Option<&str>) {
    let adj = w.c.lookup_id("accounts", "5200").await;
    let mut line = json!({"item_id":item,"qty":qty});
    if let Some(p) = cost {
        line["unit_cost"] = json!(p);
    }
    let id = w.c.make("stock_docs", json!({"type":kind,"date":date,"warehouse_id":w.wh,"offset_account_id":adj,"lines":[line]})).await;
    w.c.act("stock_docs", &id, "release", json!({})).await;
}

async fn on_hand(w: &mut World, sku: &str) -> (Decimal, Decimal) {
    let r = w.c.get("/api/reports/stock_valuation").await;
    let row = r["rows"].as_array().unwrap().iter().find(|x| x["sku"] == sku).unwrap_or(&Value::Null).clone();
    if row.is_null() { (d("0"), d("0")) } else { (num(&row["qty"]), num(&row["value"])) }
}

#[tokio::test]
async fn a_second_backdated_receipt_does_not_count_the_first_ones_correction_twice() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"BK1","name":"Backdated","type":"stock"})).await;
    stock_on(&mut w, &item, "receipt", "2026-06-10", "10", Some("10")).await;
    stock_on(&mut w, &item, "issue", "2026-06-20", "5", None).await; // 50 out, at 10 each.
    // Dated before that issue: 20 held at 300, so the issue should have cost 15 each, 75.
    stock_on(&mut w, &item, "receipt", "2026-06-15", "10", Some("20")).await;
    assert_eq!(on_hand(&mut w, "BK1").await, (d("15"), d("225")));
    // Another before it, after the first: 25 held at 450, so 18 each, 90 out. That leaves 20 at 18.
    stock_on(&mut w, &item, "receipt", "2026-06-18", "5", Some("30")).await;
    assert_eq!(on_hand(&mut w, "BK1").await, (d("20"), d("360")));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_issue_dated_back_past_a_shortage_leaves_no_value_in_an_empty_location() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"BK2","name":"Short","type":"stock"})).await;
    stock_on(&mut w, &item, "receipt", "2026-06-10", "10", Some("10")).await;
    stock_on(&mut w, &item, "issue", "2026-06-20", "10", None).await;
    stock_on(&mut w, &item, "receipt", "2026-06-25", "2", Some("50")).await;
    // Dated before the issue of 10, which replayed is then 2 short. 200 came in, and all of it has now gone out.
    stock_on(&mut w, &item, "issue", "2026-06-15", "2", None).await;
    assert_eq!(on_hand(&mut w, "BK2").await, (d("0"), d("0")));
    assert_books_balance(&mut w.c).await;
}
