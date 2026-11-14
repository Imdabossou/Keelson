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
    // Undoing it puts the money and the credit back, and the aged list says so from that day.
    let today = chrono::Local::now().date_naive();
    assert_eq!(w.c.act_raw("ap_bills", &vc, "undo_refund", json!({"date": today - chrono::Duration::days(1)})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not before it was made");
    w.c.act("ap_bills", &vc, "undo_refund", json!({"date": today})).await;
    assert_eq!((gl(&mut w.c, "1000").await - b0, gl(&mut w.c, "2000").await - ap0), (d("0"), d("0")));
    assert_eq!(num(&w.c.read("ap_bills", &vc).await["open_balance"]), d("30"));
    assert_eq!(w.c.act_raw("ap_bills", &vc, "undo_refund", json!({"date": today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing left to undo");
    // It can be refunded again afterwards, and voided once that is undone too.
    w.c.act("ap_bills", &vc, "refund", refund("30", &bank)).await;
    w.c.act("ap_bills", &vc, "undo_refund", json!({"date": today})).await;
    w.c.act("ap_bills", &vc, "void", json!({"date": today})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_credit_note_in_another_currency_is_refunded_at_the_days_rate_and_the_difference_is_an_exchange_one() {
    let st = state().await;
    let mut w = world(&st).await;
    let eur_gl = w.c.lookup_id("accounts", "1010").await;
    let eur_bank = w.c.make("bank_accounts", json!({"code":"BEUR","name":"Euro bank","account_id":eur_gl,"currency":"EUR"})).await;
    let cust = w.c.make("customers", json!({"code":"CEU","name":"Euro customer","currency":"EUR"})).await;
    let today = chrono::Local::now().date_naive();
    // 100 EUR credited at 0.85 is carried at 85.00.
    let credit = w.c.make("ar_invoices", json!({"party_id":cust,"doc_type":"credit","rate":"0.85","lines":[{"description":"Back","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    let (bank0, ar0, fx0) = (gl(&mut w.c, "1010").await, gl(&mut w.c, "1100").await, gl(&mut w.c, "4910").await);
    assert_eq!(w.c.act_raw("ar_invoices", &credit, "refund", json!({"bank_account_id":w.bank,"amount":"40","date":today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a sterling bank can't pay euros back");
    // 40 EUR handed back at 0.90 costs 36.00, against 34.00 it was carried at: 2.00 lost on exchange.
    w.c.act("ar_invoices", &credit, "refund", json!({"bank_account_id":eur_bank,"amount":"40","date":today,"rate":"0.90"})).await;
    assert_eq!((gl(&mut w.c, "1010").await - bank0, gl(&mut w.c, "1100").await - ar0, gl(&mut w.c, "4910").await - fx0), (d("-36"), d("34"), d("2")));
    let row = w.c.read("ar_invoices", &credit).await;
    assert_eq!((num(&row["open_balance"]), num(&row["open_base"])), (d("60"), d("51")));
    assert_books_balance(&mut w.c).await;
    // Undone, everything is as it was.
    w.c.act("ar_invoices", &credit, "undo_refund", json!({"date": today})).await;
    assert_eq!((gl(&mut w.c, "1010").await - bank0, gl(&mut w.c, "1100").await - ar0, gl(&mut w.c, "4910").await - fx0), (d("0"), d("0"), d("0")));
    let row = w.c.read("ar_invoices", &credit).await;
    assert_eq!((num(&row["open_balance"]), num(&row["open_base"])), (d("100"), d("85")));
    // All of it back at 0.80 costs 80.00 against 85.00 carried: 5.00 gained, and nothing is left behind.
    w.c.act("ar_invoices", &credit, "refund", json!({"bank_account_id":eur_bank,"date":today,"rate":"0.80"})).await;
    assert_eq!((gl(&mut w.c, "1010").await - bank0, gl(&mut w.c, "1100").await - ar0, gl(&mut w.c, "4910").await - fx0), (d("-80"), d("85"), d("-5")));
    let row = w.c.read("ar_invoices", &credit).await;
    assert_eq!((num(&row["open_balance"]), num(&row["open_base"])), (d("0"), d("0")));
    let aged = w.c.report("ar_aging", "").await;
    assert!(!aged.iter().any(|r| r.to_string().contains("Euro customer")), "nothing still shows as theirs: {aged:?}");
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
async fn undoing_a_till_refund_takes_the_goods_and_the_money_back_as_they_were() {
    let st = state().await;
    let mut w = world(&st).await;
    let t = open_till(&mut w).await;
    let today = chrono::Local::now().date_naive();
    let sold = w.c.post("/api/pos/sale", json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"3"}],"cash":"30"})).await;
    let number = sold["number"].as_str().unwrap().to_string();
    let sale = w.c.get(&format!("/api/pos/sales/{number}")).await["sale_id"].clone();
    let back = w.c.post("/api/pos/refund", json!({"session_id":t.session,"sale_id":sale,"lines":[{"item_id":t.item,"qty":"2"}],"method":"cash"})).await;
    let credit = back["invoice_id"].as_str().unwrap().to_string();
    assert_eq!(on_hand(&mut w).await, (d("9"), d("36")));
    assert_eq!(gl(&mut w.c, "1010").await, d("10"));

    w.c.act("ar_invoices", &credit, "undo_refund", json!({"date": today})).await;
    // The two leave the shelf again, the drawer has its 20 back, and the credit note and return are void.
    assert_eq!(on_hand(&mut w).await, (d("7"), d("28")));
    assert_eq!(gl(&mut w.c, "1010").await, d("30"));
    assert_eq!(w.c.get(&format!("/api/r/ar_invoices/{credit}")).await["status"], "void");
    let returns = w.c.get("/api/r/customer_returns").await;
    assert_eq!(returns["rows"][0]["status"], "void");
    assert_books_balance(&mut w.c).await;
    let regs = w.c.get("/api/r/pos_registers").await["rows"][0]["id"].as_str().unwrap().to_string();
    let now = w.c.get(&format!("/api/pos/registers/{regs}")).await;
    assert_eq!(num(&now["expected_cash"]), d("80"));
    assert_eq!(num(&now["takings"]), d("30"));
    // All three can come back again, so the refund can be given afresh.
    assert_eq!(num(&w.c.get(&format!("/api/pos/sales/{number}")).await["lines"][0]["qty"]), d("3"));
    w.c.post("/api/pos/refund", json!({"session_id":t.session,"sale_id":sale,"lines":[{"item_id":t.item,"qty":"3"}],"method":"card"})).await;
    assert_eq!(on_hand(&mut w).await, (d("10"), d("40")));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_return_can_be_voided_once_its_credit_note_is_and_not_before() {
    let st = state().await;
    let mut w = world(&st).await;
    let t = open_till(&mut w).await;
    let today = chrono::Local::now().date_naive();
    let cust = w.c.make("customers", json!({"code":"RET","name":"Returner"})).await;
    let ret = w.c.make("customer_returns", json!({"party_id":cust,"warehouse_id":w.wh,"lines":[{"item_id":t.item,"qty":"2","unit_price":"10"}]})).await;
    w.c.act("customer_returns", &ret, "release", json!({})).await;
    assert_eq!(on_hand(&mut w).await, (d("12"), d("48")));
    let credit = w.c.act("customer_returns", &ret, "create_credit", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.act_raw("customer_returns", &ret, "void", json!({"date": today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "credited");
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    w.c.act("ar_invoices", &credit, "void", json!({"date": today})).await;
    assert_eq!(w.c.get(&format!("/api/r/customer_returns/{ret}")).await["status"], "released");
    w.c.act("customer_returns", &ret, "void", json!({"date": today})).await;
    assert_eq!(on_hand(&mut w).await, (d("10"), d("40")));
    assert_eq!(w.c.act_raw("customer_returns", &ret, "void", json!({"date": today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "once only");
    assert_books_balance(&mut w.c).await;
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

    // The parent paid GBP 600 for its three quarters of the EUR 1,000 share capital (GBP 800). Marked as between
    // group companies on both sides, the investment goes out against three quarters of the capital, and the quarter
    // left is the outside shareholders'. The parent's own capital, on the same code, is untouched.
    let (cash, own_capital) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "3000").await);
    let invest = c.make("accounts", json!({"code":"1257","name":"Investment in subsidiary","type":"asset","intercompany":true})).await;
    for (dr, cr, amount) in [(&cash, &own_capital, "5000"), (&invest, &cash, "600")] {
        let j = c.make("journals", json!({"lines":[{"account_id":dr,"debit":amount},{"account_id":cr,"credit":amount}]})).await;
        c.act("journals", &j, "post", json!({})).await;
    }
    c.post("/api/auth/switch", json!({"tenant_id":sub})).await;
    let capital = c.lookup_id("accounts", "3000").await;
    let mut cap = c.read("accounts", &capital).await;
    cap["intercompany"] = json!(true);
    assert_eq!(c.call("PUT", &format!("/api/r/accounts/{capital}"), Some(cap)).await.0, StatusCode::OK);
    c.post("/api/auth/switch", json!({"tenant_id":parent})).await;
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert_eq!((num(&row("Investment in subsidiary")["elim"]), num(&row("Investment in subsidiary")["total"])), (d("-600"), d("0")));
    let capital_row = rows.iter().find(|r| r["code"] == "3000").unwrap();
    assert_eq!((num(&capital_row["c0"]), num(&capital_row["c1"]), num(&capital_row["elim"]), num(&capital_row["total"])), (d("5000"), d("800"), d("-600"), d("5200")), "{capital_row}");
    assert_eq!(num(&row("Intercompany out of balance")["total"]), d("0"), "nothing left over");
    assert_eq!(num(&row("Total assets")["total"]), num(&row("Total liabilities and equity")["total"]));
    // 5,000 of the parent's own, 200 of capital held outside, and 80 earned by the subsidiary: 5,280, of which 220 is outside.
    assert_eq!((num(&row("Total equity")["total"]), num(&row("Of the equity, held by outside shareholders")["total"]), num(&row("Of the equity, held by the group's owners")["total"])), (d("5280"), d("220"), d("5060")));

    // A further 150 paid for the same shares is 150 more than the capital bought. Unexplained, it is left over, and
    // the two sides still agree once it is counted.
    let j = c.make("journals", json!({"lines":[{"account_id":invest,"debit":"150"},{"account_id":cash,"credit":"150"}]})).await;
    c.act("journals", &j, "post", json!({})).await;
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert_eq!(num(&row("Intercompany out of balance")["total"]), d("-150"));
    assert_eq!(num(&row("Total assets")["total"]), num(&row("Total liabilities and equity")["total"]), "{rows:?}");
    // Said to be what was paid for a group company, the 150 is goodwill: an asset of the group, and nothing is left over.
    let mut acct = c.read("accounts", &invest).await;
    acct["group_investment"] = json!(true);
    assert_eq!(c.call("PUT", &format!("/api/r/accounts/{invest}"), Some(acct)).await.0, StatusCode::OK);
    let before = num(&row("Total assets")["total"]);
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert_eq!(num(&row("Goodwill on buying group companies")["total"]), d("150"));
    assert_eq!(num(&row("Intercompany out of balance")["total"]), d("0"));
    assert_eq!(num(&row("Total assets")["total"]), before + d("150"));
    assert_eq!(num(&row("Total assets")["total"]), num(&row("Total liabilities and equity")["total"]), "{rows:?}");
    assert_eq!(num(&row("Total equity")["total"]), d("5280"), "goodwill is an asset: equity is as it was");
    // Paid less than the capital bought, the difference is the group's gain. 400 comes back, leaving 350 paid for 600.
    let j = c.make("journals", json!({"lines":[{"account_id":cash,"debit":"400"},{"account_id":invest,"credit":"400"}]})).await;
    c.act("journals", &j, "post", json!({})).await;
    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}")).clone();
    assert!(!g.to_string().contains("Goodwill"));
    assert_eq!(num(&row("Group companies bought for less than their capital")["total"]), d("250"));
    assert_eq!(num(&row("Total equity")["total"]), d("5530"));
    assert_eq!(num(&row("Intercompany out of balance")["total"]), d("0"));
    assert_eq!(num(&row("Total assets")["total"]), num(&row("Total liabilities and equity")["total"]), "{rows:?}");
}

async fn stock_up(w: &mut World, sku: &str, qty: &str) -> String {
    let item = match w.c.get(&format!("/api/r/items?filter.sku={sku}")).await["rows"][0]["id"].as_str() {
        Some(id) => id.to_string(),
        None => w.c.make("items", json!({"sku":sku,"name":sku,"type":"stock","sale_price":"10"})).await,
    };
    let adj = w.c.lookup_id("accounts", "5200").await;
    let d = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":qty,"unit_cost":"4"}]})).await;
    w.c.act("stock_docs", &d, "release", json!({})).await;
    item
}

async fn open_order(w: &mut World, item: &str, qty: &str, date: &str, priority: i32) -> String {
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"date":date,"priority":priority,"lines":[{"item_id":item,"qty":qty}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    so
}

#[tokio::test]
async fn the_oldest_order_gets_the_stock_first_and_the_rest_waits_on_back_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = stock_up(&mut w, "RES", "10").await;
    // 6 for the first and 6 for the second, with 10 on the shelf: 6 and 4, and 2 short.
    let first = open_order(&mut w, &item, "6", "2026-03-01", 5).await;
    let second = open_order(&mut w, &item, "6", "2026-03-02", 5).await;
    let row = |v: &Value| v["rows"][0].clone();
    let a = w.c.get(&format!("/api/r/sales_orders/{first}/stock")).await;
    assert_eq!(num(&row(&a)["reserved"]), d("6"), "{a}");
    assert_eq!(num(&row(&a)["short"]), d("0"));
    let b = w.c.get(&format!("/api/r/sales_orders/{second}/stock")).await;
    assert_eq!(num(&row(&b)["reserved"]), d("4"));
    assert_eq!(num(&row(&b)["short"]), d("2"));
    let it = w.c.get(&format!("/api/r/items/{item}")).await;
    assert_eq!(num(&it["on_hand"]), d("10"));
    assert_eq!(num(&it["promised"]), d("12"));
    assert_eq!(num(&it["available"]), d("-2"));
    let back = w.c.get("/api/reports/back_orders").await;
    assert_eq!(back["rows"].as_array().unwrap().len(), 1, "{back}");
    assert_eq!(num(&back["rows"][0]["short"]), d("2"));
    let avail = w.c.get("/api/reports/stock_availability").await;
    let line = avail["rows"].as_array().unwrap().iter().find(|r| r["sku"] == "RES").unwrap().clone();
    assert_eq!(num(&line["free"]), d("0"));

    // The later order ships only what is its turn, and the rest stays open.
    let sh2 = w.c.act("sales_orders", &second, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.get(&format!("/api/r/shipments/{sh2}")).await["lines"][0]["qty"]), d("4"));
    // Trying to take more than its turn by editing the shipment is refused.
    let mut lines = w.c.get(&format!("/api/r/shipments/{sh2}")).await["lines"].clone();
    lines[0]["qty"] = json!("5");
    w.c.call("PUT", &format!("/api/r/shipments/{sh2}"), Some(json!({"lines":lines}))).await;
    assert_eq!(w.c.act_raw("shipments", &sh2, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    lines[0]["qty"] = json!("4");
    w.c.call("PUT", &format!("/api/r/shipments/{sh2}"), Some(json!({"lines":lines}))).await;
    w.c.act("shipments", &sh2, "release", json!({})).await;
    // That left 6 on the shelf, all still the first order's.
    assert_eq!(num(&row(&w.c.get(&format!("/api/r/sales_orders/{first}/stock")).await)["reserved"]), d("6"));
    assert_eq!(w.c.act_raw("sales_orders", &second, "create_shipment", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing is its turn now");
    // New stock goes to whoever is waiting, with no one having to do anything.
    stock_up(&mut w, "RES", "2").await;
    assert_eq!(num(&row(&w.c.get(&format!("/api/r/sales_orders/{second}/stock")).await)["reserved"]), d("2"));
    assert_eq!(num(&row(&w.c.get(&format!("/api/r/sales_orders/{second}/stock")).await)["short"]), d("0"));
    assert!(w.c.get("/api/reports/back_orders").await["rows"].as_array().unwrap().is_empty());
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_rush_order_can_jump_the_queue_and_a_cancelled_one_lets_go() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = stock_up(&mut w, "RUSH", "5").await;
    let old = open_order(&mut w, &item, "5", "2026-03-01", 5).await;
    let rush = open_order(&mut w, &item, "5", "2026-03-05", 1).await;
    let got = |v: &Value| num(&v["rows"][0]["reserved"]);
    assert_eq!(got(&w.c.get(&format!("/api/r/sales_orders/{rush}/stock")).await), d("5"), "priority 1 goes first, though it is newer");
    assert_eq!(got(&w.c.get(&format!("/api/r/sales_orders/{old}/stock")).await), d("0"));
    w.c.act("sales_orders", &rush, "cancel", json!({})).await;
    assert_eq!(got(&w.c.get(&format!("/api/r/sales_orders/{old}/stock")).await), d("5"), "the older order gets it back");
    // Units of measure count in stock units: 2 boxes of 3 want 6.
    let boxed = stock_up(&mut w, "BOXED", "7").await;
    w.c.make("item_uoms", json!({"item_id":boxed,"uom":"box","factor":"3"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":boxed,"qty":"3","uom":"box"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let s = w.c.get(&format!("/api/r/sales_orders/{so}/stock")).await;
    assert_eq!(num(&s["rows"][0]["open"]), d("9"), "{s}");
    assert_eq!(num(&s["rows"][0]["reserved"]), d("7"));
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let q = num(&w.c.get(&format!("/api/r/shipments/{sh}")).await["lines"][0]["qty"]);
    assert!(q * d("3") <= d("7"), "{q} boxes");
}

#[tokio::test]
async fn orders_deliver_to_a_customers_site_and_the_note_keeps_what_it_said() {
    let st = state().await;
    let mut w = world(&st).await;
    let other = w.c.make("customers", json!({"code":"OT","name":"Other"})).await;
    let site = w.c.make("customer_sites", json!({"party_id":w.customer,"code":"LEEDS","name":"Leeds depot","address":"1 Mill Lane, Leeds","is_default":true})).await;
    let second = w.c.make("customer_sites", json!({"party_id":w.customer,"code":"YORK","name":"York shop","address":"2 High St, York"})).await;
    let theirs = w.c.make("customer_sites", json!({"party_id":other,"code":"X","name":"Elsewhere"})).await;
    assert_ne!(w.c.call("POST", "/api/r/customer_sites", Some(json!({"party_id":w.customer,"code":"TWO","name":"Second usual","is_default":true}))).await.0, StatusCode::OK, "one usual site");
    let item = stock_up(&mut w, "SITE", "5").await;
    // The usual site unless told otherwise, and never someone else's.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"1"}]})).await;
    assert_eq!(w.c.get(&format!("/api/r/sales_orders/{so}")).await["ship_to_id"], json!(site));
    assert_eq!(w.c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":w.customer,"ship_to_id":theirs,"lines":[{"item_id":item,"qty":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let chosen = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"ship_to_id":second,"lines":[{"item_id":item,"qty":"1"}]})).await;
    w.c.act("sales_orders", &chosen, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &chosen, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    // The site moves later. The note says where it really went.
    w.c.call("PUT", &format!("/api/r/customer_sites/{second}"), Some(json!({"address":"9 New Road, York"}))).await;
    let row = w.c.get(&format!("/api/r/shipments/{sh}")).await;
    assert_eq!(row["ship_name"], "York shop");
    assert_eq!(row["ship_address"], "2 High St, York");
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/shipments/{sh}")).await;
    assert_eq!(s, StatusCode::OK);
    let path = std::env::temp_dir().join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, &pdf).unwrap();
    if let Ok(o) = std::process::Command::new("pdftotext").args([path.to_str().unwrap(), "-"]).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(text.contains("York shop") && text.contains("2 High St"), "{text}");
    }
    // A picker offers only this customer's sites.
    let picks = w.c.get(&format!("/api/r/customer_sites/lookup?party={other}")).await;
    assert_eq!(picks["rows"].as_array().unwrap().len(), 1, "{picks}");
    // The customer's page lists them.
    let r = w.c.get(&format!("/api/r/customers/{}/related", w.customer)).await;
    assert!(r.to_string().contains("Leeds depot"), "{r}");
}

#[tokio::test]
async fn a_till_sale_goes_ahead_of_waiting_orders_but_never_past_what_is_there() {
    let st = state().await;
    let mut w = world(&st).await;
    let t = open_till(&mut w).await;
    // All ten on the shelf are promised to an order. The customer at the till takes one anyway.
    let so = open_order(&mut w, &t.item, "10", "2026-01-01", 1).await;
    let sold = w.c.post("/api/pos/sale", json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"1"}],"cash":"50"})).await;
    assert_eq!(num(&sold["total"]), d("10"));
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{so}/stock")).await["rows"][0]["short"]), d("1"), "the order waits for one");
    assert_eq!(w.c.call("POST", "/api/pos/sale", Some(json!({"session_id":t.session,"lines":[{"item_id":t.item,"qty":"10"}],"cash":"500"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nine left");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn classes_fill_in_new_records_and_never_overrule_a_choice() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let terms = c.get("/api/r/payment_terms?filter.code=NET30").await["rows"][0]["id"].clone();
    let other_terms = c.get("/api/r/payment_terms?filter.code=NET14").await["rows"][0]["id"].clone();
    let zero = c.get("/api/r/tax_codes?filter.code=ZERO").await["rows"][0]["id"].clone();
    let std = c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    let trade = c.make("customer_classes", json!({"code":"TRADE","name":"Trade","terms_id":terms,"tax_code_id":zero,"discount_percent":"12","credit_limit":"5000"})).await;
    let a = c.make("customers", json!({"code":"A","name":"Blank","customer_class_id":trade})).await;
    let row = c.get(&format!("/api/r/customers/{a}")).await;
    assert_eq!(row["terms_id"], terms);
    assert_eq!(row["tax_code_id"], zero);
    assert_eq!(num(&row["discount_percent"]), d("12"));
    assert_eq!(num(&row["credit_limit"]), d("5000"));
    // Something chosen stays. The usual tax a form starts with is not a choice.
    let b = c.make("customers", json!({"code":"B","name":"Chose","customer_class_id":trade,"terms_id":other_terms,"tax_code_id":std})).await;
    let row = c.get(&format!("/api/r/customers/{b}")).await;
    assert_eq!(row["terms_id"], other_terms);
    assert_eq!(row["tax_code_id"], zero, "the form's starting tax gives way to the class");
    let red = c.get("/api/r/tax_codes?filter.code=RED").await["rows"][0]["id"].clone();
    let e = c.make("customers", json!({"code":"E","name":"Reduced","customer_class_id":trade,"tax_code_id":red})).await;
    assert_eq!(c.get(&format!("/api/r/customers/{e}")).await["tax_code_id"], red, "a tax someone picked stays");
    // Changing a class later leaves existing records alone.
    c.call("PUT", &format!("/api/r/customer_classes/{trade}"), Some(json!({"discount_percent":"1"}))).await;
    assert_eq!(num(&c.get(&format!("/api/r/customers/{a}")).await["discount_percent"]), d("12"));
    // Items and vendors too.
    let cogs = c.lookup_id("accounts", "5000").await;
    let timber = c.make("item_classes", json!({"code":"TMB","name":"Timber","uom":"board","cogs_account_id":cogs,"cost_method":"fifo"})).await;
    let i = c.make("items", json!({"sku":"T1","name":"Plank","type":"stock","class_id":timber})).await;
    let row = c.get(&format!("/api/r/items/{i}")).await;
    assert_eq!(row["uom"], "board");
    assert_eq!(row["cost_method"], "fifo");
    assert_eq!(row["cogs_account_id"], json!(cogs));
    let vc = c.make("vendor_classes", json!({"code":"MAT","name":"Materials","terms_id":terms})).await;
    let v = c.make("vendors", json!({"code":"V","name":"V","vendor_class_id":vc})).await;
    assert_eq!(c.get(&format!("/api/r/vendors/{v}")).await["terms_id"], terms);
}

#[tokio::test]
async fn a_vendors_agreed_price_comes_through_by_quantity_and_their_code_is_on_the_order() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"VP","name":"Bought in","type":"stock","last_cost":"10"})).await;
    let v = w.vendor.clone();
    w.c.make("vendor_items", json!({"party_id":v,"item_id":item,"vendor_sku":"ACME-77","price":"9","min_qty":"0","lead_days":5})).await;
    w.c.make("vendor_items", json!({"party_id":v,"item_id":item,"price":"8","min_qty":"100"})).await;
    let order = |qty: &str, price: Option<&str>, w: &World| json!({"party_id":v,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":qty,"unit_price":price}]});
    let few = w.c.make("purchase_orders", order("10", None, &w)).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/purchase_orders/{few}")).await["subtotal"]), d("90"));
    let many = w.c.make("purchase_orders", order("100", None, &w)).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/purchase_orders/{many}")).await["subtotal"]), d("800"), "the better price from 100");
    let typed = w.c.make("purchase_orders", order("10", Some("7.50"), &w)).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/purchase_orders/{typed}")).await["subtotal"]), d("75"), "a typed price stands");
    // Another vendor pays nothing special: the last cost.
    let elsewhere = w.c.make("vendors", json!({"code":"VO","name":"Elsewhere"})).await;
    let o = w.c.make("purchase_orders", json!({"party_id":elsewhere,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"1"}]})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/purchase_orders/{o}")).await["subtotal"]), d("10"));
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/purchase_orders/{few}")).await;
    assert_eq!(s, StatusCode::OK);
    let path = std::env::temp_dir().join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, &pdf).unwrap();
    if let Ok(o) = std::process::Command::new("pdftotext").args([path.to_str().unwrap(), "-"]).output() {
        assert!(String::from_utf8_lossy(&o.stdout).contains("ACME-77"));
    }
}

#[tokio::test]
async fn a_discount_can_be_for_a_class_of_customer_or_item_and_reorder_counts_whats_promised() {
    let st = state().await;
    let mut w = world(&st).await;
    let trade = w.c.make("customer_classes", json!({"code":"TR","name":"Trade"})).await;
    let tools = w.c.make("item_classes", json!({"code":"TL","name":"Tools"})).await;
    let hammer = w.c.make("items", json!({"sku":"HM","name":"Hammer","type":"service","sale_price":"100","class_id":tools})).await;
    let other = w.c.make("items", json!({"sku":"NL","name":"Nails","type":"service","sale_price":"100"})).await;
    let pro = w.c.make("customers", json!({"code":"PRO","name":"Pro","customer_class_id":trade})).await;
    w.c.make("promotions", json!({"code":"TT","name":"Trade tools","start_date":"2026-01-01","end_date":"2026-12-31","customer_class_id":trade,"item_class_id":tools,"discount_percent":"25"})).await;
    let total = |who: &String, item: &String| json!({"party_id":who,"date":"2026-06-01","lines":[{"item_id":item,"qty":"1"}]});
    let (a, b, c) = (total(&pro, &hammer), total(&pro, &other), total(&w.customer, &hammer));
    let a = w.c.make("sales_orders", a).await;
    let b = w.c.make("sales_orders", b).await;
    let c = w.c.make("sales_orders", c).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{a}")).await["subtotal"]), d("75"), "trade buying a tool");
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{b}")).await["subtotal"]), d("100"), "not a tool");
    assert_eq!(num(&w.c.get(&format!("/api/r/sales_orders/{c}")).await["subtotal"]), d("100"), "not trade");
    // 10 on the shelf, 8 promised, reorder at 5: 3 available, so 2 short, though the shelf looks fine.
    let item = stock_up(&mut w, "RO", "10").await;
    w.c.call("PUT", &format!("/api/r/items/{item}"), Some(json!({"reorder_point":"5"}))).await;
    open_order(&mut w, &item, "8", "2026-02-01", 5).await;
    w.c.post("/api/r/requisitions/actions/replenish", json!({})).await;
    let reqs = w.c.get("/api/r/requisitions?limit=5").await;
    let req = w.c.get(&format!("/api/r/requisitions/{}", reqs["rows"][0]["id"].as_str().unwrap())).await;
    let line = req["lines"].as_array().unwrap().iter().find(|l| l["item_id"] == json!(item)).expect("on the requisition").clone();
    assert_eq!(num(&line["qty"]), d("3"), "up to the reorder point from 2 available: {req}");
}

async fn gl2(w: &mut World, code: &str) -> rust_decimal::Decimal { gl(&mut w.c, code).await }

#[tokio::test]
async fn money_moves_between_bank_accounts_and_can_be_put_back() {
    let st = state().await;
    let mut w = world(&st).await;
    let sav = w.c.lookup_id("accounts", "1010").await;
    let saver = w.c.make("bank_accounts", json!({"code":"SAV","name":"Savings","account_id":sav,"currency":"GBP"})).await;
    let today = chrono::Local::now().date_naive();
    let bank = w.bank.clone();
    let t = w.c.make("bank_transfers", json!({"from_bank_account_id":bank,"to_bank_account_id":saver,"date":today,"amount":"250"})).await;
    let (b0, s0) = (gl2(&mut w, "1000").await, gl2(&mut w, "1010").await);
    w.c.act("bank_transfers", &t, "release", json!({})).await;
    assert_eq!(gl2(&mut w, "1000").await - b0, d("-250"));
    assert_eq!(gl2(&mut w, "1010").await - s0, d("250"));
    assert_books_balance(&mut w.c).await;
    w.c.act("bank_transfers", &t, "void", json!({"date":today})).await;
    assert_eq!(gl2(&mut w, "1010").await, s0);
    // To itself, or different amounts in one currency, is refused.
    assert_ne!(w.c.call("POST", "/api/r/bank_transfers", Some(json!({"from_bank_account_id":saver,"to_bank_account_id":saver,"date":today,"amount":"1"}))).await.0, StatusCode::OK);
    let wrong = w.c.make("bank_transfers", json!({"from_bank_account_id":bank,"to_bank_account_id":saver,"date":today,"amount":"10","to_amount":"11"})).await;
    assert_eq!(w.c.act_raw("bank_transfers", &wrong, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Another currency: 100 GBP becomes 115 EUR in the euro account, and the books still add up in pounds.
    let gl3 = w.c.make("accounts", json!({"code":"1030","name":"Euro bank","type":"asset","section":"Cash and bank"})).await;
    let euro = w.c.make("bank_accounts", json!({"code":"EUR","name":"Euro","account_id":gl3,"currency":"EUR"})).await;
    let abroad = w.c.make("bank_transfers", json!({"from_bank_account_id":bank,"to_bank_account_id":euro,"date":today,"amount":"100"})).await;
    assert_eq!(w.c.act_raw("bank_transfers", &abroad, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "how much arrives?");
    w.c.call("PUT", &format!("/api/r/bank_transfers/{abroad}"), Some(json!({"to_amount":"115"}))).await;
    w.c.act("bank_transfers", &abroad, "release", json!({})).await;
    assert_eq!(gl2(&mut w, "1030").await, d("100"), "worth 100 pounds");
    assert_eq!(num(&w.c.get(&format!("/api/r/bank_accounts/{euro}")).await["balance"]), d("115"), "and 115 euros");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn late_payment_interest_is_worked_out_by_day_and_never_charged_twice() {
    let st = state().await;
    let mut w = world(&st).await;
    let late = w.c.make("customers", json!({"code":"LATE","name":"Late payer","charge_interest":true})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":late,"date":"2026-01-01","due_date":"2026-01-31","lines":[{"description":"Work","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    // Someone not marked for it, also late, is left alone.
    let polite = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-01-01","due_date":"2026-01-31","lines":[{"description":"Work","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &polite, "release", json!({})).await;
    let url = "/api/r/ar_invoices/actions/charge_interest";
    // 30 days overdue at 8%: 1000 x 0.08 x 30 / 365 = 6.58. A VAT rate would add to it, so it must carry none.
    w.c.post(url, json!({"date":"2026-03-02","annual_percent":"8"})).await;
    let list = w.c.get("/api/r/ar_invoices?filter.reference=Late%20payment%20interest").await;
    assert_eq!(list["total"], json!(1), "{list}");
    let charge = w.c.get(&format!("/api/r/ar_invoices/{}", list["rows"][0]["id"].as_str().unwrap())).await;
    assert_eq!(charge["party_id"], json!(late));
    assert_eq!(num(&charge["total"]), d("6.58"), "{charge}");
    assert_eq!(charge["status"], "released");
    assert_eq!(gl2(&mut w, "4950").await, d("-6.58"));
    assert_books_balance(&mut w.c).await;
    // Again the same day: nothing new. Ten days on: only those ten. 1000 x 0.08 x 10 / 365 = 2.19.
    w.c.post(url, json!({"date":"2026-03-02","annual_percent":"8"})).await;
    assert_eq!(w.c.get("/api/r/ar_invoices?filter.reference=Late%20payment%20interest").await["total"], json!(1));
    w.c.post(url, json!({"date":"2026-03-12","annual_percent":"8"})).await;
    assert_eq!(gl2(&mut w, "4950").await, d("-8.77"));
    assert_eq!(w.c.call("POST", url, Some(json!({"date":"2026-03-12","annual_percent":"0"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Interest does not earn interest, and it stays off the VAT return.
    let ret = w.c.make("tax_returns", json!({"from_date":"2026-03-01","to_date":"2026-03-31"})).await;
    w.c.act("tax_returns", &ret, "calculate", json!({})).await;
    // The first return takes in the two invoices from January as late entries, and no interest.
    assert_eq!(num(&w.c.get(&format!("/api/r/tax_returns/{ret}")).await["box6"]), d("2000"));
}

#[tokio::test]
async fn unapplied_money_settles_the_oldest_documents_first() {
    let st = state().await;
    let mut w = world(&st).await;
    let make = |date: &str, due: &str, price: &str, w: &World| json!({"party_id":w.customer,"date":date,"due_date":due,"lines":[{"description":"X","qty":"1","unit_price":price}]});
    let new = w.c.make("ar_invoices", make("2026-03-01", "2026-03-31", "100", &w)).await;
    w.c.act("ar_invoices", &new, "release", json!({})).await;
    let old = w.c.make("ar_invoices", make("2026-01-01", "2026-01-31", "60", &w)).await;
    w.c.act("ar_invoices", &old, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-04-01","amount":"80"})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    let said = w.c.post("/api/r/ar_payments/actions/auto_apply", json!({"date":"2026-04-02"})).await;
    assert!(said.to_string().contains("settling 80"), "{said}");
    // 60 clears the oldest, and the last 20 goes on the newer one.
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{old}")).await["open_balance"]), d("0"));
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{new}")).await["open_balance"]), d("80"));
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_payments/{pay}")).await["unapplied"]), d("0"));
    // A credit note goes the same way.
    let cr = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-04-01","doc_type":"credit","lines":[{"description":"X","qty":"1","unit_price":"30"}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    w.c.post("/api/r/ar_payments/actions/auto_apply", json!({"date":"2026-04-02"})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{new}")).await["open_balance"]), d("50"));
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{cr}")).await["open_balance"]), d("0"));
    assert_books_balance(&mut w.c).await;
    // Run again and nothing changes.
    assert!(w.c.post("/api/r/ar_payments/actions/auto_apply", json!({"date":"2026-04-02"})).await.to_string().contains("Made 0"));
}

#[tokio::test]
async fn a_posted_entry_can_be_moved_to_the_right_account_with_a_trail() {
    let st = state().await;
    let mut w = world(&st).await;
    let (rent, travel, ar) = (w.c.lookup_id("accounts", "6100").await, w.c.lookup_id("accounts", "6400").await, w.c.lookup_id("accounts", "1100").await);
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"Train","qty":"1","unit_price":"90","account_id":rent}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let journal = w.c.get(&format!("/api/r/ap_bills/{bill}")).await["journal_id"].clone();
    let j = journal.as_str().unwrap_or_default().to_string();
    let today = chrono::Local::now().date_naive();
    let go = |from: &String, to: &String, amount: &str| json!({"from_account":from,"to_account":to,"amount":amount,"date":today});
    // Too much, a control account, or an account the journal never touched: refused.
    assert_eq!(w.c.act_raw("journals", &j, "reclassify", go(&rent, &travel, "91")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("journals", &j, "reclassify", go(&rent, &ar, "1")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("journals", &j, "reclassify", go(&travel, &rent, "1")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let made = w.c.act("journals", &j, "reclassify", go(&rent, &travel, "60")).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(gl2(&mut w, "6100").await, d("30"));
    assert_eq!(gl2(&mut w, "6400").await, d("60"));
    assert!(w.c.get(&format!("/api/r/journals/{made}")).await["description"].as_str().unwrap().contains("Reclassified from"));
    // Only what is left of it can move.
    assert_eq!(w.c.act_raw("journals", &j, "reclassify", go(&rent, &travel, "31")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("journals", &j, "reclassify", go(&rent, &travel, "30")).await;
    assert_eq!(gl2(&mut w, "6100").await, d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn statements_go_to_everyone_with_a_balance_in_one_run() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let a = w.c.make("customers", json!({"code":"A1","name":"Has email","email":"a@example.com"})).await;
    let b = w.c.make("customers", json!({"code":"B1","name":"No email"})).await;
    w.c.make("customers", json!({"code":"C9","name":"Nothing owed","email":"c@example.com"})).await;
    for p in [&a, &b] {
        let i = w.c.make("ar_invoices", json!({"party_id":p,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
        w.c.act("ar_invoices", &i, "release", json!({})).await;
    }
    let said = w.c.post("/api/r/customers/actions/email_statements", json!({"from":"2026-01-01"})).await;
    assert!(said.to_string().contains("Sent 1 statements") && said.to_string().contains("No email"), "{said}");
    let sent = outbox.lock().unwrap();
    assert_eq!(sent.iter().filter(|m| m.subject.contains("Statement")).count(), 1);
    assert_eq!(sent.last().unwrap().to, "a@example.com");
}

async fn vat_return(w: &mut World, from: &str, to: &str) -> Value {
    let id = w.c.make("tax_returns", json!({"from_date":from,"to_date":to})).await;
    w.c.act("tax_returns", &id, "calculate", json!({})).await;
    w.c.get(&format!("/api/r/tax_returns/{id}")).await
}

async fn cash_world(st: &keelson::AppState) -> (World, Value) {
    let mut w = world(st).await;
    w.c.post("/api/admin/company", json!({"vat_scheme":"cash"})).await;
    let std = w.c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    (w, std)
}

#[tokio::test]
async fn on_cash_accounting_vat_falls_due_as_money_comes_in_and_undoing_takes_it_back() {
    let st = state().await;
    let (mut w, std) = cash_world(&st).await;
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"vat_scheme":"nonsense"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // 100 plus 20 VAT, invoiced in March. Nothing is due yet.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-10","lines":[{"description":"Work","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let mar = vat_return(&mut w, "2026-03-01", "2026-03-31").await;
    assert_eq!(num(&mar["box1"]), d("0"), "{mar}");
    assert_eq!(num(&mar["box6"]), d("0"));
    assert_eq!(gl(&mut w.c, "2105").await, d("-20"), "waiting");
    assert_eq!(gl(&mut w.c, "2100").await, d("0"));
    assert_books_balance(&mut w.c).await;
    // Half the money in April: 10 VAT and 50 of sales for that return.
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-04-05","amount":"60","lines":[{"invoice_id":inv,"amount":"60","discount":0}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("-10"));
    assert_eq!(gl(&mut w.c, "2100").await, d("-10"));
    assert_books_balance(&mut w.c).await;
    // It bounces, in May: all back on hold, and the return shows the correction.
    w.c.act("ar_payments", &pay, "undo", json!({"date":"2026-05-02"})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("-20"));
    assert_eq!(gl(&mut w.c, "2100").await, d("0"));
    assert_books_balance(&mut w.c).await;
    let apr = vat_return(&mut w, "2026-04-01", "2026-04-30").await;
    assert_eq!(num(&apr["box1"]), d("10"), "{apr}");
    assert_eq!(num(&apr["box6"]), d("50"));
    let may = vat_return(&mut w, "2026-05-01", "2026-05-31").await;
    assert_eq!(num(&may["box1"]), d("-10"), "{may}");
    // All of it paid: all of it due, and exactly, however it was split.
    let thirds = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-06-01","amount":"40","lines":[{"invoice_id":inv,"amount":"40","discount":0}]})).await;
    w.c.act("ar_payments", &thirds, "release", json!({})).await;
    let rest = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-06-02","amount":"80","lines":[{"invoice_id":inv,"amount":"80","discount":0}]})).await;
    w.c.act("ar_payments", &rest, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_eq!(gl(&mut w.c, "2100").await, d("-20"));
    let jun = vat_return(&mut w, "2026-06-01", "2026-06-30").await;
    assert_eq!(num(&jun["box1"]), d("20"));
    assert_eq!(num(&jun["box6"]), d("100"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn on_cash_accounting_purchases_reclaim_when_paid_and_written_off_vat_never_falls_due() {
    let st = state().await;
    let (mut w, std) = cash_world(&st).await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":"2026-03-10","lines":[{"description":"Fees","qty":"1","unit_price":"200","tax_code_id":std}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "1305").await, d("40"));
    assert_eq!(gl(&mut w.c, "1300").await, d("0"));
    let pay = w.c.make("ap_payments", json!({"party_id":w.vendor,"bank_account_id":w.bank,"date":"2026-03-20","amount":"120","lines":[{"invoice_id":bill,"amount":"120","discount":0}]})).await;
    w.c.act("ap_payments", &pay, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "1300").await, d("20"), "half paid, half reclaimable");
    assert_eq!(gl(&mut w.c, "1305").await, d("20"));
    let ret = vat_return(&mut w, "2026-03-01", "2026-03-31").await;
    assert_eq!(num(&ret["box4"]), d("20"));
    assert_eq!(num(&ret["box7"]), d("100"));
    assert_books_balance(&mut w.c).await;
    // A customer who never pays: 120 written off. No VAT is due, and the 20 comes off the cost of the bad debt.
    let bad = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-10","lines":[{"description":"X","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &bad, "release", json!({})).await;
    let account = w.c.lookup_id("accounts", "6900").await;
    let general = gl(&mut w.c, "6900").await;
    w.c.act("ar_invoices", &bad, "write_off", json!({"date":"2026-04-01","account_id":account})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_eq!(gl(&mut w.c, "2100").await, d("0"), "never due");
    assert_eq!(gl(&mut w.c, "6900").await - general, d("100"), "the debt less the VAT");
    assert_books_balance(&mut w.c).await;
    let apr = vat_return(&mut w, "2026-04-01", "2026-04-30").await;
    assert_eq!(num(&apr["box1"]), d("0"));
    // A credit note set against an invoice settles both, and comes to nothing.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-05-01","lines":[{"description":"X","qty":"1","unit_price":"50","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let cr = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-05-02","doc_type":"credit","lines":[{"description":"X","qty":"1","unit_price":"50","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    w.c.act("ar_invoices", &cr, "apply_credit", json!({"invoice_id":inv,"amount":"60","date":"2026-05-03"})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_eq!(gl(&mut w.c, "2100").await, d("0"));
    assert_books_balance(&mut w.c).await;
    // Voiding something unpaid takes its waiting VAT with it.
    let v = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-05-10","lines":[{"description":"X","qty":"1","unit_price":"10","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &v, "release", json!({})).await;
    w.c.act("ar_invoices", &v, "void", json!({"date":"2026-05-11"})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn changing_scheme_leaves_what_was_already_released_alone() {
    let st = state().await;
    let mut w = world(&st).await;
    let std = w.c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    let before = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-01","lines":[{"description":"X","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &before, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2100").await, d("-20"));
    w.c.post("/api/admin/company", json!({"vat_scheme":"cash"})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-03-05","amount":"120","lines":[{"invoice_id":before,"amount":"120","discount":0}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2100").await, d("-20"), "not counted twice");
    let after = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-06","lines":[{"description":"X","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &after, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2105").await, d("-20"));
    assert_books_balance(&mut w.c).await;
}

async fn subcontractor(w: &mut World, status: &str) -> (String, String) {
    let std = w.c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    let v = w.c.make("vendors", json!({"code":format!("S{status}"),"name":"Bricks and Co","cis_status":status,"cis_utr":"1234567890","cis_verification":"V1234567890AB"})).await;
    // 1,000 of labour and 200 of materials, with VAT at 20% on both: 1,440 in all.
    let bill = w.c.make("ap_bills", json!({"party_id":v,"date":"2026-05-10","lines":[{"description":"Labour","qty":"1","unit_price":"1000","tax_code_id":std},{"description":"Bricks","qty":"1","unit_price":"200","tax_code_id":std,"is_materials":true}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    (v, bill)
}

#[tokio::test]
async fn cis_holds_back_the_right_share_of_labour_for_hmrc() {
    let st = state().await;
    let mut w = world(&st).await;
    let (v, bill) = subcontractor(&mut w, "standard").await;
    assert_eq!(w.c.get(&format!("/api/r/vendors/{v}")).await["cis_status"], "standard", "the record shows it, so the screen can");
    let pay = |amount: &str, w: &World| json!({"party_id":v,"bank_account_id":w.bank,"date":"2026-05-20","amount":amount,"lines":[{"invoice_id":bill,"amount":amount,"discount":0}]});
    // Money can't go ahead of the deduction.
    let early = w.c.make("ap_payments", pay("1440", &w)).await;
    let (s, m) = w.c.act_raw("ap_payments", &early, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("CIS deduction"), "{m}");
    w.c.call("DELETE", &format!("/api/r/ap_payments/{early}"), None).await;
    // Paying 620 now is half: 720 settled, 100 held back. 20% of half the labour. VAT and materials are not touched.
    w.c.act("ap_bills", &bill, "deduct_cis", json!({"paying":"620","date":"2026-05-20"})).await;
    assert_eq!(gl(&mut w.c, "2260").await, d("-100"));
    let first = w.c.make("ap_payments", pay("620", &w)).await;
    w.c.act("ap_payments", &first, "release", json!({})).await;
    let row = w.c.get(&format!("/api/r/ap_bills/{bill}")).await;
    assert_eq!(num(&row["open_balance"]), d("720"));
    assert_books_balance(&mut w.c).await;
    // The rest: 100 more held, 620 paid, nothing left.
    w.c.act("ap_bills", &bill, "deduct_cis", json!({"date":"2026-05-21"})).await;
    assert_eq!(gl(&mut w.c, "2260").await, d("-200"));
    let second = w.c.make("ap_payments", pay("620", &w)).await;
    w.c.act("ap_payments", &second, "release", json!({})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ap_bills/{bill}")).await["open_balance"]), d("0"));
    assert_eq!(w.c.act_raw("ap_bills", &bill, "deduct_cis", json!({"date":"2026-05-21"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "all made");
    assert_books_balance(&mut w.c).await;
    // The month's return: 1,200 paid without VAT, 200 of it materials, 200 held back.
    let ret = w.c.get("/api/reports/cis_return?from=2026-05-06&to=2026-06-05").await;
    let r = ret["rows"][0].clone();
    assert_eq!(num(&r["gross"]), d("1200"), "{ret}");
    assert_eq!(num(&r["materials"]), d("200"));
    assert_eq!(num(&r["deducted"]), d("200"));
    assert_eq!(r["cis_utr"], "1234567890");
    // A month with no movement shows nothing.
    assert!(w.c.get("/api/reports/cis_return?from=2026-06-06&to=2026-07-05").await["rows"].as_array().unwrap().is_empty());
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/cis/{v}?from=2026-05-06&to=2026-06-05")).await;
    assert_eq!(s, StatusCode::OK);
    let path = std::env::temp_dir().join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, &pdf).unwrap();
    if let Ok(o) = std::process::Command::new("pdftotext").args([path.to_str().unwrap(), "-"]).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(text.contains("1234567890") && text.contains("1,200.00") && text.contains("200.00"), "{text}");
    }
}

#[tokio::test]
async fn cis_rates_follow_status_and_gross_payment_holds_nothing_back() {
    let st = state().await;
    let mut w = world(&st).await;
    let (_, higher) = subcontractor(&mut w, "higher").await;
    w.c.act("ap_bills", &higher, "deduct_cis", json!({"date":"2026-05-20"})).await;
    assert_eq!(gl(&mut w.c, "2260").await, d("-300"), "30% of 1,000 of labour");
    // A mistake can be undone like any settlement, and the deduction goes back.
    w.c.act("ap_bills", &higher, "undo", json!({"date":"2026-05-21"})).await;
    assert_eq!(gl(&mut w.c, "2260").await, d("0"));
    assert_books_balance(&mut w.c).await;
    // Paid gross: nothing to hold, yet still on the return.
    let (g, gross) = subcontractor(&mut w, "gross").await;
    assert_eq!(w.c.act_raw("ap_bills", &gross, "deduct_cis", json!({"date":"2026-05-20"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let p = w.c.make("ap_payments", json!({"party_id":g,"bank_account_id":w.bank,"date":"2026-05-20","amount":"1440","lines":[{"invoice_id":gross,"amount":"1440","discount":0}]})).await;
    w.c.act("ap_payments", &p, "release", json!({})).await;
    let ret = w.c.get("/api/reports/cis_return?from=2026-05-06&to=2026-06-05").await;
    let row = ret["rows"].as_array().unwrap().iter().find(|r| r["cis_status"] == "gross").expect("listed").clone();
    assert_eq!(num(&row["gross"]), d("1200"));
    assert_eq!(num(&row["deducted"]), d("0"));
    // An ordinary vendor is none of this.
    let plain = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"X","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ap_bills", &plain, "release", json!({})).await;
    assert_eq!(w.c.act_raw("ap_bills", &plain, "deduct_cis", json!({"date":"2026-05-20"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("GET", &format!("/api/pdf/cis/{}", w.vendor), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_payment_run_pays_a_subcontractor_net_and_cash_accounting_counts_the_deduction_as_paid() {
    let st = state().await;
    let mut w = world(&st).await;
    let (_, bill) = subcontractor(&mut w, "standard").await;
    let today = chrono::Local::now().date_naive();
    let bank = w.bank.clone();
    let run = w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":bank,"date":today,"through":today})).await;
    assert!(run.to_string().contains("RUN-"), "{run}");
    let id = w.c.get("/api/r/payment_runs?limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.get(&format!("/api/r/payment_runs/{id}")).await["lines"][0]["amount"]), d("1240"), "1,440 less the 200 held back");
    w.c.act("payment_runs", &id, "release", json!({})).await;
    assert_eq!(num(&w.c.get(&format!("/api/r/ap_bills/{bill}")).await["open_balance"]), d("0"));
    assert_eq!(gl(&mut w.c, "2260").await, d("-200"));
    assert_books_balance(&mut w.c).await;
    // On cash accounting, the part held back has still been paid, so all the VAT is reclaimable.
    let st2 = state().await;
    let (mut c, _) = cash_world(&st2).await;
    let (_, b) = subcontractor(&mut c, "standard").await;
    c.c.act("ap_bills", &b, "deduct_cis", json!({"date":"2026-05-20"})).await;
    let v2 = c.c.get(&format!("/api/r/ap_bills/{b}")).await["party_id"].clone();
    let p = c.c.make("ap_payments", json!({"party_id":v2,"bank_account_id":c.bank,"date":"2026-05-20","amount":"1240","lines":[{"invoice_id":b,"amount":"1240","discount":0}]})).await;
    c.c.act("ap_payments", &p, "release", json!({})).await;
    assert_eq!(gl(&mut c.c, "1305").await, d("0"));
    assert_eq!(gl(&mut c.c, "1300").await, d("240"));
    assert_books_balance(&mut c.c).await;
    // A reverse charge is on the return straight away, even on cash accounting.
    let rc = c.c.make("tax_codes", json!({"code":"DRC","name":"Reverse charge","rate":"20","reverse_charge":true})).await;
    let bill2 = c.c.make("ap_bills", json!({"party_id":c.vendor,"date":"2026-06-01","lines":[{"description":"Build","qty":"1","unit_price":"100","tax_code_id":rc}]})).await;
    c.c.act("ap_bills", &bill2, "release", json!({})).await;
    let ret = vat_return(&mut c, "2026-06-01", "2026-06-30").await;
    assert_eq!(num(&ret["box1"]), d("20"), "{ret}");
    // Box 4 also takes May's 240, as a return collects everything not yet on an earlier one.
    assert_eq!(num(&ret["box4"]), d("260"));
    assert_books_balance(&mut c.c).await;
}

#[tokio::test]
async fn tax_a_contractor_holds_back_from_us_settles_the_invoice_and_is_kept_to_reclaim() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Labour on site","qty":"1","unit_price":"1000"}]})).await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "cis_suffered", json!({"amount":"200","date":today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not while a draft");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let total = num(&w.c.read("ar_invoices", &inv).await["total"]);
    let ar0 = gl(&mut w.c, "1100").await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "cis_suffered", json!({"date":today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "an amount is needed");
    // They hold back 20% of the 1,000 of labour and pay the rest.
    w.c.act("ar_invoices", &inv, "cis_suffered", json!({"amount":"200","date":today})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), total - d("200"));
    assert_eq!((gl(&mut w.c, "1320").await, gl(&mut w.c, "1100").await - ar0), (d("200"), d("-200")), "an asset to reclaim, and that much less owed by the customer");
    assert_books_balance(&mut w.c).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":(total - d("200")).to_string(),"lines":[{"invoice_id":inv,"amount":(total - d("200")).to_string()}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    // The report gives it by tax month, which starts on the 6th.
    use chrono::Datelike;
    let month = if today.day() >= 6 { today.with_day(6).unwrap() } else { (today.with_day(1).unwrap() - chrono::Duration::days(1)).with_day(6).unwrap() };
    let rows = w.c.report("cis_suffered", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!((rows[0]["month"].as_str().map(str::to_string), num(&rows[0]["held"]), num(&rows[1]["held"])), (Some(month.to_string()), d("200"), d("200")), "{rows:?}");
    let statement = w.c.get(&format!("/api/reports/customer_statement?party_id={}&from=2000-01-01", w.customer)).await;
    assert!(statement["rows"].as_array().unwrap().iter().any(|r| r["kind"] == "CIS held back"), "{statement}");
    // A limited company sets it against PAYE: once it says so, the month's P32 owes that much less and the EPS claims it.
    let year = if (today.month(), today.day()) >= (4, 6) { today.year() } else { today.year() - 1 };
    let tax_month = ((today.year() - year) * 12 + today.month() as i32 - 4 + if today.day() >= 6 { 1 } else { 0 }) as usize;
    let p32 = w.c.report("p32", &format!("tax_year_start={year}-04-06")).await;
    assert_eq!(num(&p32[tax_month - 1]["cis"]), d("0"), "not unless the company claims it this way");
    // HMRC takes the claim only with the company's Corporation Tax reference, checked as HMRC checks it.
    let (s, _) = w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00123456","cis_against_paye":true}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not without the Corporation Tax reference");
    let (s, _) = w.c.call("PUT", "/api/payroll/settings", Some(json!({"corporation_tax_ref":"1234567890"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a wrong check digit");
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"paye_reference":"123/AB456","accounts_office_ref":"123PA00123456","corporation_tax_ref":"2234567890","cis_against_paye":true}))).await;
    let p32 = w.c.report("p32", &format!("tax_year_start={year}-04-06")).await;
    assert_eq!((num(&p32[tax_month - 1]["cis"]), num(&p32[tax_month - 1]["due"])), (d("200"), d("-200")), "{p32:?}");
    let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/eps.xml?date={today}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&xml).contains("<COTAXRef>2234567890</COTAXRef></EmpRefs>") && String::from_utf8_lossy(&xml).contains("<CISDeductionsSuffered>200.00</CISDeductionsSuffered></RecoverableAmountsYTD>"), "{}", String::from_utf8_lossy(&xml));
    // Checked by HMRC's own schema and rules, not by what the file looks like to us: alone, and ahead of the levy.
    crate::rti::assert_eps_passes(&xml);
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"levy_payer":true,"levy_allowance":"15000"}))).await;
    let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/eps.xml?date={today}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&xml).contains("</CISDeductionsSuffered></RecoverableAmountsYTD><ApprenticeshipLevy>"), "{}", String::from_utf8_lossy(&xml));
    crate::rti::assert_eps_passes(&xml);
    w.c.call("PUT", "/api/payroll/settings", Some(json!({"levy_payer":false}))).await;
    // Taken back, it leaves the report and the invoice is owed in full again.
    w.c.act("ar_invoices", &inv, "undo", json!({"date":today})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), total);
    assert_eq!(gl(&mut w.c, "1320").await, d("0"));
    let rows = w.c.report("cis_suffered", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!((rows.len(), num(&rows[0]["held"])), (1, d("0")), "{rows:?}");
    assert_books_balance(&mut w.c).await;
    // Not for a vendor's bill.
    let v = w.c.make("vendors", json!({"code":"VC","name":"A vendor"})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":v,"lines":[{"description":"X","qty":"1","unit_price":"30"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_ne!(w.c.act_raw("ap_bills", &bill, "cis_suffered", json!({"amount":"5","date":today})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn leaving_cash_accounting_makes_waiting_vat_due_and_long_credit_never_waits() {
    let st = state().await;
    let (mut w, std) = cash_world(&st).await;
    // 100 + 20, 60 paid in April: 10 due then, 10 still waiting.
    let a = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-10","lines":[{"description":"Work","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &a, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-04-05","amount":"60","lines":[{"invoice_id":a,"amount":"60","discount":0}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    // A bill of 200 + 40, unpaid.
    let b = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":"2026-03-12","lines":[{"description":"Fees","qty":"1","unit_price":"200","tax_code_id":std}]})).await;
    w.c.act("ap_bills", &b, "release", json!({})).await;
    // Not due in full within six months: normal accounting, so its 10 is due in March (Notice 731, 2.7).
    let long = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-15","due_date":"2026-12-31","lines":[{"description":"Long","qty":"1","unit_price":"50","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &long, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2100").await, d("-20"), "10 from the April payment, 10 from the long invoice");
    assert_eq!(gl(&mut w.c, "2105").await, d("-10"));
    assert_eq!(gl(&mut w.c, "1305").await, d("40"));
    let mar = vat_return(&mut w, "2026-03-01", "2026-03-31").await;
    assert_eq!((num(&mar["box1"]), num(&mar["box6"])), (d("10"), d("50")), "{mar}");

    // Switching the setting would strand what is waiting, so it is refused.
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"vat_scheme":"invoice"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let left = w.c.post("/api/r/tax_returns/actions/leave_cash_accounting", json!({"date":"2026-06-30"})).await;
    assert!(left.to_string().contains("2 documents"), "{left}");
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_eq!(gl(&mut w.c, "1305").await, d("0"));
    assert_eq!(gl(&mut w.c, "2100").await, d("-30"));
    assert_eq!(gl(&mut w.c, "1300").await, d("40"));
    assert_books_balance(&mut w.c).await;
    // April had 50 of the sale; the other 50 and all the bill come in June.
    let jun = vat_return(&mut w, "2026-04-01", "2026-06-30").await;
    assert_eq!((num(&jun["box1"]), num(&jun["box4"]), num(&jun["box6"]), num(&jun["box7"])), (d("20"), d("40"), d("100"), d("200")), "{jun}");
    // Paid afterwards: the VAT has already been accounted for, so nothing moves.
    let rest = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":"2026-07-10","amount":"60","lines":[{"invoice_id":a,"amount":"60","discount":0}]})).await;
    w.c.act("ar_payments", &rest, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2100").await, d("-30"));
    assert_eq!(gl(&mut w.c, "2105").await, d("0"));
    assert_books_balance(&mut w.c).await;
    // Now on invoice accounting, and leaving twice is refused.
    let c2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-07-11","lines":[{"description":"X","qty":"1","unit_price":"10","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &c2, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "2100").await, d("-32"));
    assert_eq!(w.c.call("POST", "/api/r/tax_returns/actions/leave_cash_accounting", Some(json!({"date":"2026-07-31"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}
