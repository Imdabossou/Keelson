use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn gl(w: &mut Client, code: &str) -> rust_decimal::Decimal {
    let tb = w.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or(d("0"))
}

#[tokio::test]
async fn a_credit_note_can_be_paid_back_and_the_books_follow() {
    let st = state().await;
    let mut w = world(&st).await;
    let credit = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","lines":[{"description":"Back","qty":"1","unit_price":"100"}]})).await;
    let refund = |amount: &str, bank: &String| json!({"bank_account_id":bank,"amount":amount,"date":chrono::Local::now().date_naive()});
    let bank = w.bank.clone();
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "refund", refund("10", &bank)).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not while a draft");
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    let (before_bank, before_ar) = (gl(&mut w.c, "1000").await, gl(&mut w.c, "1100").await);
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "refund", refund("100.01", &bank)).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not more than is open");
    w.c.act("ar_invoices", &credit, "refund", refund("60", &bank)).await;
    let row = w.c.get(&format!("/api/r/ar_invoices/{credit}")).await;
    assert_eq!(num(&row["open_balance"]), d("40"));
    assert_eq!(gl(&mut w.c, "1000").await - before_bank, d("-60"), "money left the bank");
    assert_eq!(gl(&mut w.c, "1100").await - before_ar, d("60"), "and the customer is owed that much less");
    assert_books_balance(&mut w.c).await;
    // The customer's statement tells the same story: 100 credited, 60 of it handed back, so 40 still theirs.
    let statement = w.c.get(&format!("/api/reports/customer_statement?party_id={}&from=2000-01-01", w.customer)).await;
    let rows = statement["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["kind"] == "Refund" && num(&r["amount"]) == d("60")), "{statement}");
    assert_eq!(num(&rows.last().unwrap()["balance"]), d("-40"), "{statement}");
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "void", json!({"date":chrono::Local::now().date_naive()})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "part paid back, so it can't be voided");
    // Blank means all the rest.
    w.c.act("ar_invoices", &credit, "refund", json!({"bank_account_id":bank,"date":chrono::Local::now().date_naive()})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{credit}")).await["open_balance"]), d("0"));
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "refund", refund("1", &bank)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Not an ordinary invoice.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "refund", refund("1", &bank)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // A vendor paying us back goes the other way.
    let v = w.c.make("vendors", json!({"code":"VR","name":"Refunding vendor"})).await;
    let vc = w.c.make("ap_bills", json!({"party_id":v,"doc_type":"credit","lines":[{"description":"Back","qty":"1","unit_price":"30"}]})).await;
    w.c.act("ap_bills", &vc, "release", json!({})).await;
    let (b0, ap0) = (gl(&mut w.c, "1000").await, gl(&mut w.c, "2000").await);
    w.c.act("ap_bills", &vc, "refund", refund("30", &bank)).await;
    assert_eq!(gl(&mut w.c, "1000").await - b0, d("30"));
    assert_eq!(gl(&mut w.c, "2000").await - ap0, d("-30"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_credit_note_in_another_currency_is_not_refunded_here() {
    let st = state().await;
    let mut w = world(&st).await;
    let eur = w.c.make("customers", json!({"code":"E1","name":"Euro","currency":"EUR"})).await;
    let credit = w.c.make("ar_invoices", json!({"party_id":eur,"rate":"0.8","doc_type":"credit","lines":[{"description":"Back","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    let bank = w.bank.clone();
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "refund", json!({"bank_account_id":bank,"date":chrono::Local::now().date_naive()})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

struct Till {
    session: String,
    item: String,
}

async fn open_till(w: &mut World) -> Till {
    let drawer_gl = w.c.lookup_id("accounts", "1010").await;
    let drawer = w.c.make("bank_accounts", json!({"code":"DRW","name":"Drawer","account_id":drawer_gl,"currency":"GBP"})).await;
    let walk_in = w.c.make("customers", json!({"code":"WLK","name":"Walk in"})).await;
    let reg = w.c.make("pos_registers", json!({"code":"T1","name":"Till one","cash_account_id":drawer,"card_account_id":w.bank,"warehouse_id":w.wh,"customer_id":walk_in})).await;
    let session = w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"50"})).await;
    let item = w.c.make("items", json!({"sku":"BACK","name":"Comes back","type":"stock","sale_price":"10","last_cost":"4"})).await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let doc = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":"10","unit_cost":"4"}]})).await;
    w.c.act("stock_docs", &doc, "release", json!({})).await;
    Till { session, item }
}

async fn on_hand(w: &mut World) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
    let r = w.c.get("/api/reports/stock_valuation").await;
    let x = r["rows"].as_array().unwrap().iter().find(|r| r["sku"] == "BACK").unwrap().clone();
    (num(&x["qty"]), num(&x["value"]))
}

#[tokio::test]
async fn a_till_refund_brings_back_stock_and_money_and_never_more_than_was_sold() {
    let st = state().await;
    let mut w = world(&st).await;
    let t = open_till(&mut w).await;
    let sold = w.c.post("/api/pos/sale", json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"3"}],"cash":"40"})).await;
    let number = sold["number"].as_str().unwrap().to_string();
    assert_eq!(num(&sold["change"]), d("10"));
    assert_eq!(on_hand(&mut w).await, (d("7"), d("28")));
    assert_eq!(gl(&mut w.c, "1010").await, d("30"));

    let found = w.c.get(&format!("/api/pos/sales/{number}")).await;
    let sale = found["sale_id"].clone();
    assert_eq!(num(&found["lines"][0]["qty"]), d("3"));
    let body = |qty: &str, method: &str| json!({"session_id":t.session,"sale_id":sale,"lines":[{"item_id":t.item,"qty":qty}],"method":method});
    assert_eq!(w.c.call("POST", "/api/pos/refund", Some(body("4", "cash"))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "more than was sold");
    assert_eq!(w.c.call("POST", "/api/pos/refund", Some(body("1", "cheque"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let other = w.c.make("items", json!({"sku":"NOT","name":"Not sold","type":"service"})).await;
    assert_eq!(w.c.call("POST", "/api/pos/refund", Some(json!({"session_id":t.session,"sale_id":sale,"lines":[{"item_id":other,"qty":"1"}],"method":"cash"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let back = w.c.post("/api/pos/refund", body("2", "cash")).await;
    assert_eq!(num(&back["total"]), d("20"));
    // 2 back at their cost of 4: 9 at 36 again. The drawer is down 20.
    assert_eq!(on_hand(&mut w).await, (d("9"), d("36")));
    assert_eq!(gl(&mut w.c, "1010").await, d("10"));
    assert_books_balance(&mut w.c).await;
    // The credit is used up, so nothing is left owing either way.
    let credit = w.c.get(&format!("/api/r/ar_invoices/{}", back["invoice_id"].as_str().unwrap())).await;
    assert_eq!(credit["doc_type"], "credit");
    assert_eq!(num(&credit["open_balance"]), d("0"));
    // Only one is left to bring back, and a card refund leaves the drawer alone.
    assert_eq!(num(&w.c.get(&format!("/api/pos/sales/{number}")).await["lines"][0]["qty"]), d("1"));
    assert_eq!(w.c.call("POST", "/api/pos/refund", Some(body("2", "card"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let bank0 = gl(&mut w.c, "1000").await;
    w.c.post("/api/pos/refund", body("1", "card")).await;
    assert_eq!(gl(&mut w.c, "1000").await - bank0, d("-10"));
    assert_eq!(gl(&mut w.c, "1010").await, d("10"));
    // Should be 50 float + 30 - 20 = 60, and takings are 30 less the 30 given back.
    let regs = w.c.get("/api/r/pos_registers").await["rows"][0]["id"].as_str().unwrap().to_string();
    let state_now = w.c.get(&format!("/api/pos/registers/{regs}")).await;
    assert_eq!(num(&state_now["expected_cash"]), d("60"));
    assert_eq!(num(&state_now["takings"]), d("0"));
    assert_books_balance(&mut w.c).await;
    // Closed, no more refunds.
    let second = w.c.post("/api/pos/sale", json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"1"}],"cash":"10"})).await;
    let f2 = w.c.get(&format!("/api/pos/sales/{}", second["number"].as_str().unwrap())).await;
    w.c.act("pos_sessions", &t.session, "close", json!({"counted":"70"})).await;
    assert_eq!(w.c.call("POST", "/api/pos/refund", Some(json!({"session_id":t.session,"sale_id":f2["sale_id"],"lines":[{"item_id":t.item,"qty":"1"}],"method":"cash"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_refund_gives_back_what_was_paid_not_todays_price_and_the_receipt_shows_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let t = open_till(&mut w).await;
    let today = chrono::Local::now().date_naive();
    let promo = w.c.make("promotions", json!({"code":"HALF","name":"Half","start_date":today,"end_date":today,"item_id":t.item,"discount_percent":"50"})).await;
    let sold = w.c.post("/api/pos/sale", json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"1"}],"cash":"20"})).await;
    assert_eq!(num(&sold["total"]), d("5"));
    assert_eq!(num(&sold["change"]), d("15"));
    // The offer ends and the price goes up, before they bring it back.
    w.c.call("PUT", &format!("/api/r/promotions/{promo}"), Some(json!({"active":false}))).await;
    w.c.call("PUT", &format!("/api/r/items/{}", t.item), Some(json!({"sale_price":"99"}))).await;
    let found = w.c.get(&format!("/api/pos/sales/{}", sold["number"].as_str().unwrap())).await;
    let back = w.c.post("/api/pos/refund", json!({"session_id":t.session,"sale_id":found["sale_id"],"lines":[{"item_id":t.item,"qty":"1"}],"method":"cash"})).await;
    assert_eq!(num(&back["total"]), d("5"), "what they paid");
    assert_books_balance(&mut w.c).await;

    w.c.call("POST", "/api/admin/branding", Some(json!({"tax_number":"GB123456789"}))).await;
    let r: Value = w.c.get(&format!("/api/pos/receipt/{}", sold["invoice_id"].as_str().unwrap())).await;
    assert_eq!(r["refund"], false);
    assert_eq!(num(&r["total"]), d("5"));
    assert_eq!(num(&r["cash"]), d("5"));
    assert_eq!(num(&r["change"]), d("15"));
    assert_eq!(r["lines"].as_array().unwrap().len(), 1);
    let r = w.c.get(&format!("/api/pos/receipt/{}", back["invoice_id"].as_str().unwrap())).await;
    assert_eq!(r["refund"], true);
    // An ordinary invoice has no till receipt.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    assert_eq!(w.c.call("GET", &format!("/api/pos/receipt/{inv}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn choices_can_need_or_rule_out_one_another() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"CAB","name":"Cabinet","type":"stock"})).await;
    let k = w.c.make("configurators", json!({"code":"CFG","name":"Cabinet","item_id":item,"base_price":"100","lines":[
        {"feature":"Finish","choice":"Natural"},{"feature":"Finish","choice":"Dark"},
        {"feature":"Doors","choice":"Glass"},{"feature":"Doors","choice":"Wood"},
        {"feature":"Light","choice":"None"},{"feature":"Light","choice":"LED"}]})).await;
    // A rule has to name real choices.
    assert_eq!(w.c.call("POST", "/api/r/configurator_rules", Some(json!({"configurator_id":k,"if_feature":"Doors","if_choice":"Steel","rule":"excludes","then_feature":"Finish","then_choice":"Dark"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.make("configurator_rules", json!({"configurator_id":k,"if_feature":"Doors","if_choice":"Glass","rule":"excludes","then_feature":"Finish","then_choice":"Dark"})).await;
    w.c.make("configurator_rules", json!({"configurator_id":k,"if_feature":"Light","if_choice":"LED","rule":"requires","then_feature":"Doors","then_choice":"Glass"})).await;
    let opts = w.c.get(&format!("/api/configurators/{k}/options")).await;
    let id = |c: &str| opts["options"].as_array().unwrap().iter().find(|o| o["choice"] == c).unwrap()["id"].clone();
    let so = w.c.make("sales_orders", json!({"party_id":w.customer})).await;
    let url = format!("/api/configurators/{k}/build");
    let go = |a: &str, b: &str, c: &str| json!({"order_id":so,"qty":"1","choices":[id(a),id(b),id(c)]});
    let (s, v) = w.c.call("POST", &url, Some(go("Dark", "Glass", "None"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("cannot go with"), "{v}");
    let (s, v) = w.c.call("POST", &url, Some(go("Natural", "Wood", "LED"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("needs"), "{v}");
    assert_eq!(w.c.call("POST", &url, Some(go("Natural", "Glass", "LED"))).await.0, StatusCode::OK);
    assert_eq!(w.c.call("POST", &url, Some(go("Dark", "Wood", "None"))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_machine_books_its_runs_to_the_order_it_is_working_on() {
    let st = state().await;
    let mut w = world(&st).await;
    let center = w.c.make("work_centers", json!({"code":"WC","name":"Saws","labor_rate":"10"})).await;
    w.c.make("machines", json!({"code":"M1","name":"Saw","work_center_id":center})).await;
    w.c.make("machines", json!({"code":"M2","name":"Loose"})).await;
    let fg = w.c.make("items", json!({"sku":"FG1","name":"Thing","type":"stock"})).await;
    let part = w.c.make("items", json!({"sku":"PT1","name":"Part","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"output_qty":"1","lines":[{"item_id":part,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"seq":10,"work_center_id":center,"run_hours_per_unit":"1"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"3","warehouse_id":w.wh})).await;
    let number = w.c.get(&format!("/api/r/production_orders/{mo}")).await["number"].as_str().unwrap().to_string();
    let url = "/api/machines/events";
    let send = |code: &str, state: Option<&str>, at: &str, order: Option<&str>, scrap: &str| json!({"machine":code,"state":state,"at":at,"order":order,"scrap_qty":scrap});

    assert_eq!(w.c.call("POST", url, Some(send("M1", Some("running"), "2026-05-03T08:00:00Z", Some("MO-NOPE"), "0"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.post(url, send("M1", Some("running"), "2026-05-03T08:00:00Z", Some(&number), "0")).await;
    w.c.post(url, send("M1", None, "2026-05-03T09:00:00Z", None, "2")).await;
    // A fault ends the run: 2 hours and 2 scrapped. It picks the same order up again.
    w.c.post(url, send("M1", Some("fault"), "2026-05-03T10:00:00Z", None, "0")).await;
    let logs = w.c.get(&format!("/api/r/shop_floor_logs?filter.order_id={mo}")).await;
    assert_eq!(logs["total"], json!(1), "{logs}");
    assert_eq!(num(&logs["rows"][0]["hours"]), d("2"));
    assert_eq!(num(&logs["rows"][0]["scrap_qty"]), d("2"));
    assert_eq!(logs["rows"][0]["status"], "closed");
    w.c.post(url, send("M1", Some("running"), "2026-05-03T10:30:00Z", None, "0")).await;
    w.c.post(url, send("M1", Some("idle"), "2026-05-03T11:00:00Z", None, "0")).await;
    let logs = w.c.get(&format!("/api/r/shop_floor_logs?filter.order_id={mo}&limit=10")).await;
    assert_eq!(logs["total"], json!(2));
    let hours: rust_decimal::Decimal = logs["rows"].as_array().unwrap().iter().map(|r| num(&r["hours"])).sum();
    assert_eq!(hours, d("2.5"));
    // Idle lets go of the order, so this next run books nowhere.
    w.c.post(url, send("M1", Some("running"), "2026-05-03T12:00:00Z", None, "0")).await;
    w.c.post(url, send("M1", Some("idle"), "2026-05-03T13:00:00Z", None, "0")).await;
    assert_eq!(w.c.get(&format!("/api/r/shop_floor_logs?filter.order_id={mo}&limit=10")).await["total"], json!(2));
    // With no work centre, the message is kept and says why it could not be booked.
    w.c.post(url, send("M2", Some("running"), "2026-05-03T08:00:00Z", Some(&number), "0")).await;
    let kept = w.c.post(url, send("M2", Some("idle"), "2026-05-03T09:00:00Z", None, "0")).await;
    let msg = w.c.get(&format!("/api/r/machine_events/{}", kept["id"].as_str().unwrap())).await;
    assert!(msg["problem"].as_str().unwrap().contains("work centre"), "{msg}");
    assert_eq!(w.c.get(&format!("/api/r/shop_floor_logs?filter.order_id={mo}&limit=10")).await["total"], json!(2));
}

#[tokio::test]
async fn group_reports_show_what_belongs_to_outside_shareholders() {
    let st = state().await;
    let (mut c, parent, sub) = crate::accounting::two_companies(&st).await;
    let today = chrono::Local::now().date_naive();
    c.make("exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.80"})).await;
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    assert!(!g.to_string().contains("outside shareholders"), "wholly owned, so nothing to show");
    c.post("/api/auth/switch", json!({"tenant_id":sub})).await;
    let (cash, capital, sales) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "3000").await, c.lookup_id("accounts", "4000").await);
    for (acct, amount) in [(capital, "1000"), (sales, "100")] {
        let j = c.make("journals", json!({"lines":[{"account_id":cash,"debit":amount},{"account_id":acct,"credit":amount}]})).await;
        c.act("journals", &j, "post", json!({})).await;
    }
    assert_eq!(c.call("POST", "/api/admin/company", Some(json!({"ownership_percent":"0"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.call("POST", "/api/admin/company", Some(json!({"ownership_percent":"101"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    c.post("/api/admin/company", json!({"ownership_percent":"75"})).await;
    c.post("/api/auth/switch", json!({"tenant_id":parent})).await;
    // EUR 1,100 of net assets is GBP 880. A quarter is held outside: 220.
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert_eq!(num(&row("Of the equity, held by outside shareholders")["total"]), d("220"));
    assert_eq!(num(&row("Of the equity, held by the group's owners")["total"]), d("660"));
    assert_eq!(num(&row("Total equity")["total"]), d("880"), "the total itself does not change");
    // EUR 100 of profit is GBP 80. A quarter is 20.
    let g = c.get(&format!("/api/group/report?report=income_statement&from=2000-01-01&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert_eq!(num(&row("Net profit")["total"]), d("80"));
    assert_eq!(num(&row("Of the profit, for outside shareholders")["total"]), d("20"));
    assert_eq!(num(&row("Of the profit, for the group's owners")["total"]), d("60"));
}
