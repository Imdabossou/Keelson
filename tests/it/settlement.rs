use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn price_lists_and_customer_discounts_set_what_customers_pay() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let list = w.c.make("price_lists", json!({"code":"TRADE","name":"Trade","lines":[{"item_id":widget,"min_qty":"0","price":"90"},{"item_id":widget,"min_qty":"10","price":"80"}]})).await;
    let trade = w.c.make("customers", json!({"code":"T","name":"Trade customer","price_list_id":list,"discount_percent":"5"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":trade,"lines":[{"item_id":widget,"qty":"2"}]})).await;
    let row = w.c.read("sales_orders", &so).await;
    assert_eq!(num(&row["lines"][0]["unit_price"]), d("90"), "their list, not the usual 100");
    assert_eq!(num(&row["lines"][0]["discount_percent"]), d("5"));
    assert_eq!(num(&row["subtotal"]), d("171"), "2 x 90 less 5%");
    let big = w.c.make("sales_orders", json!({"party_id":trade,"lines":[{"item_id":widget,"qty":"10"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &big).await["lines"][0]["unit_price"]), d("80"), "the quantity break");
    // A price someone typed stands, as does a discount set to nothing on purpose. Everyone else pays the usual price.
    let typed = w.c.make("sales_orders", json!({"party_id":trade,"lines":[{"item_id":widget,"qty":"2","unit_price":"77","discount_percent":"0"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &typed).await["subtotal"]), d("154"));
    let usual = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &usual).await["lines"][0]["unit_price"]), d("100"));
    // Out of its dates or currency, a list does not apply. The picker's usual price is not treated as typed.
    w.c.call("PUT", &format!("/api/r/price_lists/{list}"), Some(json!({"valid_to":"2001-01-01"}))).await;
    let expired = w.c.make("sales_orders", json!({"party_id":trade,"lines":[{"item_id":widget,"qty":"1","unit_price":"100"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &expired).await["lines"][0]["unit_price"]), d("100"));
    w.c.call("PUT", &format!("/api/r/price_lists/{list}"), Some(json!({"valid_to":null}))).await;
    let picked = w.c.make("sales_orders", json!({"party_id":trade,"lines":[{"item_id":widget,"qty":"1","unit_price":"100"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &picked).await["lines"][0]["unit_price"]), d("90"));

    // The discount follows through to the invoice, and to the ledger.
    w.stock_in(&widget, "5", "10").await;
    let so2 = w.c.make("sales_orders", json!({"party_id":trade,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so2, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so2, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    let inv = w.c.act("sales_orders", &so2, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("171"));
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn customers_on_hold_cannot_order_or_receive() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let customer = w.customer.clone();
    w.c.call("PUT", &format!("/api/r/customers/{customer}"), Some(json!({"on_hold":true}))).await;
    let (s, v) = w.c.act_raw("sales_orders", &so, "create_shipment", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let so2 = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    let (s, v) = w.c.act_raw("sales_orders", &so2, "confirm", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("on hold"));
}

#[tokio::test]
async fn early_settlement_discount_and_write_offs_reach_the_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let terms = w.c.make("payment_terms", json!({"code":"2-10","name":"2% 10 net 30","net_days":30,"discount_days":10,"discount_percent":"2"})).await;
    let today = chrono::Local::now().date_naive();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"terms_id":terms,"date":today,"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["discount_amount"]), d("20"));
    assert_eq!(row["discount_date"], (today + chrono::Duration::days(10)).to_string());
    // More than offered, or after the date, is refused.
    let too_much = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"975","lines":[{"invoice_id":inv,"amount":"975","discount":"25"}]})).await;
    assert_eq!(w.c.act_raw("ar_payments", &too_much, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let late = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":today + chrono::Duration::days(11),"amount":"980","lines":[{"invoice_id":inv,"amount":"980","discount":"20"}]})).await;
    assert_eq!(w.c.act_raw("ar_payments", &late, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("1000"), "a refusal leaves nothing behind");
    let good = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"980","lines":[{"invoice_id":inv,"amount":"980","discount":"20"}]})).await;
    w.c.act("ar_payments", &good, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "6710").unwrap()["amount"]), d("20"));
    assert_books_balance(&mut w.c).await;

    // A debt given up, in a foreign currency, in part and then in full.
    let eu = w.c.make("customers", json!({"code":"CE","name":"Euro customer","currency":"EUR"})).await;
    let bad = w.c.make("ar_invoices", json!({"party_id":eu,"rate":"0.85","lines":[{"description":"W","qty":"1","unit_price":"300"}]})).await;
    w.c.act("ar_invoices", &bad, "release", json!({})).await;
    w.c.act("ar_invoices", &bad, "write_off", json!({"amount":"100"})).await;
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &bad, "write_off", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &bad).await["open_balance"]), d("0"));
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "6720").unwrap()["amount"]), d("255"), "300 at 0.85, all of it");
    assert_books_balance(&mut w.c).await;
    let (s, _) = w.c.act_raw("ar_invoices", &bad, "write_off", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing left to write off");
    let (s, _) = w.c.act_raw("ar_invoices", &bad, "void", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a settled document cannot be voided");
    let stmt = w.c.report("customer_statement", &format!("party_id={eu}&from=2000-01-01&to=2100-01-01")).await;
    assert_eq!(num(&stmt.last().unwrap()["balance"]), d("0"), "the statement agrees: {stmt:?}");
}

#[tokio::test]
async fn payment_run_pays_what_is_due_and_produces_bank_files() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let terms = w.c.make("payment_terms", json!({"code":"T","name":"Terms","net_days":30,"discount_days":10,"discount_percent":"2.5"})).await;
    let v2 = w.c.make("vendors", json!({"code":"V2","name":"Vendor & Sons","sort_code":"12-34-56","account_number":"12345678","iban":"GB29NWBK60161331926819","bic":"NWBKGB2L"})).await;
    let hold = w.c.make("vendors", json!({"code":"V3","name":"In dispute","on_hold":true})).await;
    let mk = |party: &str, due: chrono::NaiveDate, price: &str, terms: Option<&str>| json!({"party_id":party,"date":today,"due_date":due,"terms_id":terms,"reference":"REF<1>","lines":[{"description":"X","qty":"1","unit_price":price}]});
    let past = today - chrono::Duration::days(1);
    let far = today + chrono::Duration::days(60);
    let (a, b, c1, later, disputed) = (mk(&v2, past, "100", None), mk(&v2, past, "50", None), mk(&v2, far, "200", Some(&terms)), mk(&v2, far, "999", None), mk(&hold, past, "7", None));
    let mut bills = vec![];
    for body in [a, b, c1, later, disputed] {
        let id = w.c.make("ap_bills", body).await;
        w.c.act("ap_bills", &id, "release", json!({})).await;
        bills.push(id);
    }
    let m = w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":w.bank,"date":today,"through":today + chrono::Duration::days(15)})).await;
    assert!(m["message"].as_str().unwrap().contains("345"), "100 + 50 + 195 after discount: {m}");
    let run = w.c.get("/api/r/payment_runs").await["rows"][0]["id"].as_str().unwrap().to_string();
    let row = w.c.read("payment_runs", &run).await;
    assert_eq!(row["lines"].as_array().unwrap().len(), 3, "the far one and the disputed one are left out");
    assert_eq!(num(&row["total"]), d("345"));
    // Files come only once it is real.
    let (s, _) = w.c.call("GET", &format!("/api/pay-runs/{run}/bacs.csv"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // A second proposal does not include what is already in a draft run.
    let m = w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":w.bank,"date":today,"through":today + chrono::Duration::days(15)})).await;
    assert!(m["message"].as_str().unwrap().contains("Nothing"), "{m}");
    w.c.act("vendors", &v2, "confirm_bank", json!({})).await;
    w.c.act("payment_runs", &run, "release", json!({})).await;
    assert_eq!(w.c.get("/api/r/ap_payments").await["total"], 1, "one payment per vendor");
    assert_eq!(num(&w.c.read("ap_bills", &bills[0]).await["open_balance"]), d("0"));
    assert_eq!(num(&w.c.read("ap_bills", &bills[2]).await["open_balance"]), d("0"), "paid early, less the discount");
    assert_eq!(num(&w.c.read("ap_bills", &bills[3]).await["open_balance"]), d("999"));
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&pnl.iter().find(|r| r["code"] == "4940").unwrap()["amount"]), d("5"));
    assert_books_balance(&mut w.c).await;

    let csv = w.c.get(&format!("/api/pay-runs/{run}/bacs.csv")).await;
    let text = csv.as_str().unwrap();
    assert!(text.contains("12-34-56,12345678,Vendor & Sons,345.00,"), "{text}");
    let (s, v) = w.c.call("GET", &format!("/api/pay-runs/{run}/sepa.xml"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "our own bank has no IBAN yet: {v}");
    let bank = w.bank.clone();
    w.c.call("PUT", &format!("/api/r/bank_accounts/{bank}"), Some(json!({"iban":"GB94BARC10201530093459"}))).await;
    let xml = w.c.get(&format!("/api/pay-runs/{run}/sepa.xml")).await;
    let x = xml.as_str().unwrap();
    assert!(x.contains("pain.001.001.03") && x.contains("<CtrlSum>345.00</CtrlSum>") && x.contains("<IBAN>GB29NWBK60161331926819</IBAN>"), "{x}");
    assert!(x.contains("Vendor &amp; Sons") && x.contains("REF&lt;1&gt;") && !x.contains("REF<1>"), "escaped: {x}");

    // Vendors' bank details are not visible on the customer side.
    let both = w.c.make("customers", json!({"code":"CV","name":"Also a customer"})).await;
    let shown = w.c.read("customers", &both).await.to_string();
    assert!(!shown.contains("iban") && !shown.contains("sort_code"));
    let f = w.c.report("cash_forecast", "").await;
    assert_eq!(f.len(), 14, "cash now, then 13 weeks");
    assert_eq!(num(&f[0]["closing"]), d("-345"), "the run has left the bank");
    assert_eq!(num(&f[1]["money_out"]), d("7"), "overdue lands in the first week");
    assert_eq!(num(&f[13]["closing"]), d("-1351"), "less the 999 due in 60 days: {f:?}");
}

#[tokio::test]
async fn a_wrong_or_bounced_settlement_can_be_undone_and_history_stays_true() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let terms = w.c.make("payment_terms", json!({"code":"U","name":"U","net_days":30,"discount_days":10,"discount_percent":"2"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"terms_id":terms,"date":today - chrono::Duration::days(3),"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"date":today - chrono::Duration::days(2),"amount":"980","lines":[{"invoice_id":inv,"amount":"980","discount":"20"}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    let (s, v) = w.c.act_raw("ar_payments", &pay, "void", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Undo"));
    // It bounced: undo, then void.
    w.c.act("ar_payments", &pay, "undo", json!({"date":today})).await;
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["open_balance"]), d("1000"), "reopened, with the discount taken back too");
    assert_books_balance(&mut w.c).await;
    // Yesterday's aged list still shows it settled, because yesterday it was.
    let yesterday = (today - chrono::Duration::days(1)).to_string();
    let aging = w.c.report("ar_aging", &format!("as_of={yesterday}")).await;
    assert!(aging.iter().all(|r| r["party_id"] != json!(w.customer) || num(&r["total"]) == d("0")), "{aging:?}");
    assert_eq!(w.c.act_raw("ar_payments", &pay, "undo", json!({"date":today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    w.c.act("ar_payments", &pay, "void", json!({"date":today})).await;
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    assert!(pnl.iter().find(|r| r["code"] == "6710").is_none_or(|r| num(&r["amount"]) == d("0")));
    assert_books_balance(&mut w.c).await;

    // Foreign currency with an exchange difference, a credit note and a write-off on one invoice.
    let eu = w.c.make("customers", json!({"code":"CE","name":"Euro","currency":"EUR"})).await;
    let inv2 = w.c.make("ar_invoices", json!({"party_id":eu,"rate":"0.85","lines":[{"description":"W","qty":"1","unit_price":"300"}]})).await;
    w.c.act("ar_invoices", &inv2, "release", json!({})).await;
    let pay2 = w.c.make("ar_payments", json!({"party_id":eu,"bank_account_id":w.bank,"rate":"0.9","amount":"100","lines":[{"invoice_id":inv2,"amount":"100"}]})).await;
    let (s, _) = w.c.act_raw("ar_payments", &pay2, "release", json!({})).await;
    if s == StatusCode::OK { assert_books_balance(&mut w.c).await; }
    let cr = w.c.make("ar_invoices", json!({"party_id":eu,"doc_type":"credit","rate":"0.85","lines":[{"description":"W","qty":"1","unit_price":"50"}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    w.c.act("ar_invoices", &cr, "apply_credit", json!({"invoice_id":inv2,"amount":"50"})).await;
    w.c.act("ar_invoices", &inv2, "write_off", json!({"amount":"10"})).await;
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &inv2, "undo", json!({"date":today})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv2).await["open_balance"]), d("300"));
    assert_eq!(num(&w.c.read("ar_invoices", &cr).await["open_balance"]), d("50"), "the credit is free again");
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &inv2, "void", json!({"date":today})).await;
    assert_books_balance(&mut w.c).await;

    // A payment run's payment can be taken back too, and the bill paid again.
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"X","qty":"1","unit_price":"70"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let m = w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":w.bank,"date":today,"through":today + chrono::Duration::days(90)})).await;
    assert!(!m["message"].as_str().unwrap().contains("Nothing"), "{m}");
    let run = w.c.get("/api/r/payment_runs").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("payment_runs", &run, "release", json!({})).await;
    let paid = w.c.get("/api/r/ap_payments").await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("ap_payments", &paid, "undo", json!({"date":today})).await;
    w.c.act("ap_payments", &paid, "void", json!({"date":today})).await;
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("70"));
    assert_books_balance(&mut w.c).await;
}
