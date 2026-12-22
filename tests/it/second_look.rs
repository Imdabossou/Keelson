//! A second read through the code, looking for faults. Each one found is pinned here so it stays fixed.
use crate::access::with_perms;
use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

const REFUSED: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;

async fn gl(c: &mut Client, code: &str) -> rust_decimal::Decimal {
    c.report("trial_balance", "as_of=2100-01-01").await.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

async fn stock_of(w: &mut World, sku: &str) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
    w.c.report("stock_valuation", "").await.iter().find(|r| r["sku"] == sku).map(|x| (num(&x["qty"]), num(&x["value"]))).unwrap_or_default()
}

fn target(v: &Value) -> String {
    v["redirect"]["id"].as_str().unwrap_or_else(|| panic!("no redirect: {v}")).to_string()
}

// ---------- the ledger

#[tokio::test]
async fn voiding_a_document_after_leaving_cash_accounting_takes_its_vat_back_too() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/admin/company", json!({"vat_scheme":"cash"})).await;
    let std = w.std.clone();
    let sale = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-10","lines":[{"description":"Work","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &sale, "release", json!({})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":"2026-03-12","lines":[{"description":"Fees","qty":"1","unit_price":"200","tax_code_id":std}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    w.c.post("/api/r/tax_returns/actions/leave_cash_accounting", json!({"date":"2026-06-30"})).await;
    assert_eq!((gl(&mut w.c, "2100").await, gl(&mut w.c, "1300").await), (d("-20"), d("40")));
    w.c.act("ar_invoices", &sale, "void", json!({"date":"2026-07-05"})).await;
    w.c.act("ap_bills", &bill, "void", json!({"date":"2026-07-05"})).await;
    for code in ["2100", "2105", "1300", "1305"] {
        assert_eq!(gl(&mut w.c, code).await, d("0"), "{code} should be back to nothing");
    }
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn work_added_when_an_order_ends_short_follows_the_goods_already_sold() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "100", "2").await;
    let center = w.c.make("work_centers", json!({"code":"PC","name":"Bench","labor_rate":"10"})).await;
    let fg = w.c.make("items", json!({"sku":"PFG","name":"Made in lots","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"PB","item_id":fg,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"work_center_id":center,"description":"Build","run_hours_per_unit":"1"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"10","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &mo, "report_output", json!({"good_qty":"4"})).await;
    assert_eq!(stock_of(&mut w, "PFG").await, (d("4"), d("48")));
    // Three of the four go before the order is finished.
    let adj = w.c.lookup_id("accounts", "5200").await;
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":fg,"qty":"3"}]})).await;
    w.c.act("stock_docs", &out, "release", json!({})).await;
    let cogs = gl(&mut w.c, "5000").await;
    let r0 = w.c.read("production_orders", &mo).await;
    let lines: Vec<Value> = r0["lines"].as_array().unwrap().iter().map(|l| { let mut l = l.clone(); l["actual_hours"] = json!("6"); l }).collect();
    w.c.call("PUT", &format!("/api/r/production_orders/{mo}"), Some(json!({"version":r0["version"],"lines":lines}))).await;
    w.c.act("production_orders", &mo, "finish_short", json!({"date":chrono::Local::now().date_naive()})).await;
    // Two more hours were worked, worth 20. A quarter of the goods are still here, so a quarter of that is.
    assert_eq!(stock_of(&mut w, "PFG").await, (d("1"), d("17")), "12 and a quarter of 20");
    assert_eq!(gl(&mut w.c, "5000").await - cogs, d("15"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_job_or_vendor_return_can_be_billed_again_once_its_document_is_gone() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, service) = (w.widget.clone(), w.service.clone());
    w.stock_in(&widget, "5", "40").await;
    let so = w.c.make("service_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"description":"Leak","lines":[{"item_id":service,"qty":"1","unit_price":"80"}]})).await;
    w.c.act("service_orders", &so, "open", json!({})).await;
    w.c.act("service_orders", &so, "complete", json!({})).await;
    // Deleted as a draft, then voided once released. Either way the job is there to invoice again.
    let first = target(&w.c.act("service_orders", &so, "create_invoice", json!({})).await);
    let (s, v) = w.c.call("DELETE", &format!("/api/r/ar_invoices/{first}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.read("service_orders", &so).await["status"], "completed");
    let second = target(&w.c.act("service_orders", &so, "create_invoice", json!({})).await);
    w.c.act("ar_invoices", &second, "release", json!({})).await;
    w.c.act("ar_invoices", &second, "void", json!({})).await;
    let job = w.c.read("service_orders", &so).await;
    assert_eq!((job["status"].as_str(), job["invoice_id"].as_str()), (Some("completed"), None), "{job}");
    w.c.act("service_orders", &so, "create_invoice", json!({})).await;

    let vr = w.c.make("vendor_returns", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"2","unit_price":"45"}]})).await;
    w.c.act("vendor_returns", &vr, "release", json!({})).await;
    let first = target(&w.c.act("vendor_returns", &vr, "create_credit", json!({})).await);
    let (s, v) = w.c.call("DELETE", &format!("/api/r/ap_bills/{first}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.read("vendor_returns", &vr).await["status"], "released");
    let second = target(&w.c.act("vendor_returns", &vr, "create_credit", json!({})).await);
    w.c.act("ap_bills", &second, "release", json!({})).await;
    w.c.act("ap_bills", &second, "void", json!({})).await;
    let back = w.c.read("vendor_returns", &vr).await;
    assert_eq!((back["status"].as_str(), back["credit_id"].as_str()), (Some("released"), None), "{back}");
    let third = target(&w.c.act("vendor_returns", &vr, "create_credit", json!({})).await);
    w.c.act("ap_bills", &third, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // A customer's return the same: its own message says to delete the draft credit first.
    let rma = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"1","unit_price":"100","unit_cost":"40"}]})).await;
    w.c.act("customer_returns", &rma, "release", json!({})).await;
    let credit = target(&w.c.act("customer_returns", &rma, "create_credit", json!({})).await);
    let (s, v) = w.c.call("DELETE", &format!("/api/r/ar_invoices/{credit}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.read("customer_returns", &rma).await["status"], "released");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_item_met_only_while_counting_is_measured_against_the_books() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "2").await;
    let other = w.c.make("items", json!({"sku":"OTHER","name":"Other","type":"stock"})).await;
    w.stock_in(&other, "7", "3").await;
    // A count of the widget alone, on which someone also scans the other item.
    let count = w.c.make("stock_counts", json!({"warehouse_id":w.wh,"lines":[{"item_id":widget}]})).await;
    w.c.act("stock_counts", &count, "start", json!({})).await;
    w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":"W1","qty":"10"})).await;
    w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":"OTHER","qty":"7"})).await;
    w.c.act("stock_counts", &count, "release", json!({})).await;
    assert_eq!(stock_of(&mut w, "OTHER").await, (d("7"), d("21")), "seven were there, and seven were counted");
    assert_books_balance(&mut w.c).await;
}

// ---------- selling and buying

#[tokio::test]
async fn a_till_refund_adds_up_an_item_put_on_two_lines() {
    let st = state().await;
    let mut w = world(&st).await;
    let drawer_gl = w.c.lookup_id("accounts", "1010").await;
    let drawer = w.c.make("bank_accounts", json!({"code":"DRW","name":"Drawer","account_id":drawer_gl,"currency":"GBP"})).await;
    let walk_in = w.c.make("customers", json!({"code":"WLK","name":"Walk in"})).await;
    let reg = w.c.make("pos_registers", json!({"code":"T1","name":"Till one","cash_account_id":drawer,"card_account_id":w.bank,"warehouse_id":w.wh,"customer_id":walk_in})).await;
    let session = w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"50"})).await;
    let item = w.c.make("items", json!({"sku":"BACK","name":"Comes back","type":"stock","sale_price":"10"})).await;
    w.stock_in(&item, "10", "4").await;
    w.c.post("/api/pos/sale", json!({"session_id":session,"lines":[{"item_id":item,"qty":"3"}],"cash":"40"})).await;
    let number = w.c.get("/api/r/ar_invoices").await["rows"][0]["number"].as_str().unwrap().to_string();
    let sale = w.c.get(&format!("/api/pos/sales/{number}")).await["sale_id"].clone();
    let body = |a: &str, b: &str| json!({"session_id":session,"sale_id":sale,"lines":[{"item_id":item,"qty":a},{"item_id":item,"qty":b}],"method":"cash"});
    let (s, v) = w.c.call("POST", "/api/pos/refund", Some(body("2", "2"))).await;
    assert_eq!(s, REFUSED, "four back of three sold: {v}");
    w.c.post("/api/pos/refund", body("1", "2")).await;
    assert_eq!(stock_of(&mut w, "BACK").await, (d("10"), d("40")));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn cancelling_a_contract_gives_nothing_back_for_a_voided_bill() {
    let st = state().await;
    let mut w = world(&st).await;
    for defer in [false, true] {
        let service = w.service.clone();
        let id = w.c.make("contracts", json!({"party_id":w.customer,"start_date":"2027-01-01","frequency":"yearly","auto_release":true,"defer_revenue":defer,"lines":[{"item_id":service,"description":"Support","qty":"1","unit_price":"120"}]})).await;
        w.c.act("contracts", &id, "activate", json!({})).await;
        w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
        let number = w.c.read("contracts", &id).await["number"].as_str().unwrap().to_string();
        let bill = w.c.get(&format!("/api/r/ar_invoices?filter.reference={number}")).await["rows"][0]["id"].as_str().unwrap().to_string();
        w.c.act("ar_invoices", &bill, "void", json!({"date":"2027-01-02"})).await;
        let (s, v) = w.c.act_raw("contracts", &id, "cancel", json!({"last_day":"2027-03-31","credit_unused":true})).await;
        assert_eq!(s, StatusCode::OK, "deferred {defer}: {v}");
        assert_eq!(w.c.get(&format!("/api/r/ar_invoices?filter.reference={number}")).await["total"], 1, "deferred {defer}: no credit for a charge that was taken back");
    }
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn cancelling_a_contract_credits_a_discounted_customer_what_they_were_charged() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"discount_percent":"10"}))).await;
    // 1,200 a year less 10% is 1,080. Half of it is unused at the end of June, by months if spread and by days if not.
    for (defer, back) in [(true, "540"), (false, "544.44")] {
        let service = w.service.clone();
        let id = w.c.make("contracts", json!({"party_id":w.customer,"start_date":"2027-01-01","frequency":"yearly","auto_release":true,"defer_revenue":defer,"lines":[{"item_id":service,"description":"Support","qty":"1","unit_price":"1200"}]})).await;
        w.c.act("contracts", &id, "activate", json!({})).await;
        w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
        // A change to their discount since is nothing to do with what they paid.
        w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"discount_percent":"25"}))).await;
        w.c.act("contracts", &id, "cancel", json!({"last_day":"2027-06-30","credit_unused":true})).await;
        w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"discount_percent":"10"}))).await;
        let number = w.c.read("contracts", &id).await["number"].as_str().unwrap().to_string();
        let docs = w.c.get(&format!("/api/r/ar_invoices?filter.reference={number}")).await;
        let of = |kind: &str| num(&docs["rows"].as_array().unwrap().iter().find(|r| r["doc_type"] == kind).unwrap()["subtotal"]);
        assert_eq!((of("invoice"), of("credit")), (d("1080"), d(back)), "spread {defer}");
    }
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_drop_shipment_is_ordered_in_the_unit_it_was_sold_in() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"BX","name":"Boxed","type":"stock","sale_price":"10","last_cost":"4"})).await;
    w.stock_in(&item, "1", "4").await;
    w.c.make("item_uoms", json!({"item_id":item,"uom":"box","factor":"12"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":item,"qty":"2","uom":"box","drop_ship":true,"vendor_id":w.vendor}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let po = target(&w.c.act("sales_orders", &so, "create_drop_ship", json!({})).await);
    let line = w.c.read("purchase_orders", &po).await["lines"][0].clone();
    assert_eq!((num(&line["qty"]), line["uom"].as_str(), num(&line["uom_factor"])), (d("2"), Some("box"), d("12")), "{line}");
    assert_eq!(num(&line["unit_price"]), d("48"), "a box of twelve at 4 each: {line}");
}

#[tokio::test]
async fn a_payment_run_offers_only_the_discount_still_to_be_had() {
    let st = state().await;
    let mut w = world(&st).await;
    let terms = w.c.make("payment_terms", json!({"code":"2-10","name":"2% 10 net 30","net_days":30,"discount_days":10,"discount_percent":"2"})).await;
    let today = chrono::Local::now().date_naive();
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"terms_id":terms,"date":today,"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let part = w.c.make("ap_payments", json!({"party_id":w.vendor,"bank_account_id":w.bank,"date":today,"amount":"400","lines":[{"invoice_id":bill,"amount":"400","discount":"15"}]})).await;
    w.c.act("ap_payments", &part, "release", json!({})).await;
    let bank = w.bank.clone();
    w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":bank,"date":today,"through":today + chrono::Duration::days(60)})).await;
    let run = w.c.get("/api/r/payment_runs").await["rows"][0]["id"].as_str().unwrap().to_string();
    let line = w.c.read("payment_runs", &run).await["lines"][0].clone();
    assert_eq!((num(&line["discount"]), num(&line["amount"])), (d("5"), d("580")), "{line}");
    w.c.act("payment_runs", &run, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_invoice_for_an_order_charges_what_the_order_said() {
    let st = state().await;
    let mut w = world(&st).await;
    let (service, today) = (w.service.clone(), chrono::Local::now().date_naive());
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":service,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    assert_eq!(num(&w.c.read("sales_orders", &so).await["subtotal"]), d("1000"));
    // An offer and a lower price list both start after it was agreed.
    w.c.make("promotions", json!({"code":"LATE","name":"Late","start_date":today,"end_date":today,"item_id":service,"discount_percent":"50"})).await;
    let list = w.c.make("price_lists", json!({"code":"PL","name":"New prices","lines":[{"item_id":service,"min_qty":"1","price":"400"}]})).await;
    w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"price_list_id":list,"discount_percent":"10"}))).await;
    let inv = target(&w.c.act("sales_orders", &so, "create_invoice", json!({})).await);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("1000"));
    // A sale made now, with no order behind it, does get them.
    let direct = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"item_id":service,"qty":"2"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &direct).await["subtotal"]), d("400"));
}

#[tokio::test]
async fn a_credit_note_keeps_the_price_it_was_given() {
    let st = state().await;
    let mut w = world(&st).await;
    let service = w.service.clone();
    let list = w.c.make("price_lists", json!({"code":"PL","name":"New prices","lines":[{"item_id":service,"min_qty":"1","price":"400"}]})).await;
    w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"price_list_id":list}))).await;
    // 500 is the item's usual price, charged before the customer had a list.
    let given = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","lines":[{"item_id":service,"qty":"1","unit_price":"500"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &given).await["subtotal"]), d("500"));
    // With no price given, the list still fills it in.
    let blank = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","lines":[{"item_id":service,"qty":"1"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &blank).await["subtotal"]), d("400"));
}

// ---------- who may see what

#[tokio::test]
async fn a_hidden_field_stays_hidden_in_the_answer_to_every_change() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("custom_fields", json!({"resource":"customers","name":"risk","label":"Risk rating"})).await;
    let c = w.c.make("customers", json!({"code":"HID","name":"Hidden Ltd","credit_limit":"7777","custom":{"risk":"severe"}})).await;
    let (mut u, _) = with_perms(&st, &mut w.c, json!(["ar.*","field:customers.credit_limit=none","field:customers.custom.risk=none","field:ar_invoices.total=none","field:ar_invoices.open_balance=none"])).await;
    let saved = u.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"phone":"0123"}))).await.1;
    assert!(saved.get("credit_limit").is_none() && saved["custom"].get("risk").is_none(), "{saved}");
    let made = u.post("/api/r/customers", json!({"code":"NEW","name":"New"})).await;
    assert!(made.get("credit_limit").is_none(), "{made}");
    // Nor by asking which records match it.
    let all = u.get("/api/r/customers").await["total"].clone();
    for q in ["cwhere.risk=is:severe", "customhas.risk=sev", "custom.risk=severe"] {
        assert_eq!(u.get(&format!("/api/r/customers?{q}")).await["total"], all, "{q} is ignored");
    }
    let inv = u.make("ar_invoices", json!({"party_id":c,"lines":[{"description":"x","qty":"1","unit_price":"4321"}]})).await;
    let done = u.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(done["record"].get("total").is_none(), "{done}");
    assert_eq!(done["record"]["status"], "released");
    let picked = u.get("/api/r/ar_invoices/lookup?open=1").await;
    assert_eq!(picked["rows"].as_array().unwrap().len(), 1);
    assert!(!picked.to_string().contains("4321"), "{picked}");
    // Someone who may see it still does.
    assert_eq!(num(&w.c.get("/api/r/ar_invoices/lookup?open=1").await["rows"][0]["total"]), d("4321"));
}

#[tokio::test]
async fn files_follow_the_screens_own_rights_and_branches() {
    let st = state().await;
    let mut w = world(&st).await;
    let c = w.customer.clone();
    let (s, v) = w.c.call_text("POST", &format!("/api/r/customers/{c}/attachments?name=a.txt"), "secret").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let file = v["id"].as_str().unwrap().to_string();
    // The module says yes, the screen says no.
    let (mut shut, _) = with_perms(&st, &mut w.c, json!(["ar.*","screen:customers=none"])).await;
    assert_eq!(shut.call("GET", &format!("/api/attachments/{file}"), None).await.0, StatusCode::FORBIDDEN);
    let (mut looks, _) = with_perms(&st, &mut w.c, json!(["ar.*","screen:customers=view"])).await;
    assert_eq!(looks.call("GET", &format!("/api/attachments/{file}"), None).await.0, StatusCode::OK);
    assert_eq!(looks.call("DELETE", &format!("/api/attachments/{file}"), None).await.0, StatusCode::FORBIDDEN);
    // And the other way about: a right to this screen alone is enough for its files.
    let (mut only, _) = with_perms(&st, &mut w.c, json!(["screen:customers=view"])).await;
    assert_eq!(only.call("GET", &format!("/api/r/customers/{c}/attachments"), None).await.0, StatusCode::OK);
    assert_eq!(only.call("GET", &format!("/api/attachments/{file}"), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_export_leaves_out_what_the_person_running_it_may_not_see() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("customers", json!({"code":"HID","name":"Hidden Ltd","credit_limit":"7777"})).await;
    let ex = w.c.make("data_exports", json!({"name":"Customers","source_kind":"screen","source":"customers","format":"csv"})).await;
    let (u, _) = with_perms(&st, &mut w.c, json!(["admin.read","ar.read","field:customers.credit_limit=none"])).await;
    let path = format!("/api/data-exports/{ex}/download");
    let (s, _, body) = crate::external::get_bytes(&u, &path).await;
    let text = String::from_utf8(body).unwrap();
    assert_eq!(s, StatusCode::OK, "{text}");
    assert!(text.contains("Hidden Ltd") && !text.contains("7777") && !text.contains("Credit limit"), "{text}");
    let whole = String::from_utf8(crate::external::get_bytes(&w.c, &path).await.2).unwrap();
    assert!(whole.contains("7777"), "{whole}");
}

#[tokio::test]
async fn a_company_named_twice_in_a_group_report_is_counted_once() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "5").await;
    let id = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let once = w.c.get(&format!("/api/group/report?companies={id}")).await;
    let twice = w.c.get(&format!("/api/group/report?companies={id},{id}")).await;
    assert_eq!(once["rows"], twice["rows"]);
}

// ---------- signing in

async fn owner_pool() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap()
}

#[tokio::test]
async fn reloading_the_page_does_not_revive_a_sign_in_left_too_long() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut u = with_perms(&st, &mut w.c, json!(["ar.read"])).await.0;
    let me = u.get("/api/me").await["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
    w.c.call("PUT", "/api/system/idle", Some(json!({"minutes":5}))).await;
    sqlx::query("update sessions set last_seen_at = now() - interval '6 minutes' where user_id = $1").bind(me).execute(&owner_pool().await).await.unwrap();
    // The page asks who is signed in before anything else.
    assert_eq!(u.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(u.call("GET", "/api/r/customers", None).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_used_reset_link_takes_the_others_with_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut u = with_perms(&st, &mut w.c, json!(["ar.read"])).await.0;
    let email = u.get("/api/me").await["email"].as_str().unwrap().to_string();
    let id = w.c.get("/api/admin/users").await["people"].as_array().unwrap().iter().find(|p| p["email"] == email.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    let mut links = vec![];
    for _ in 0..3 {
        let path = w.c.post(&format!("/api/admin/users/{id}/reset-password"), json!({})).await["path"].as_str().unwrap().to_string();
        links.push(path.rsplit('/').next().unwrap().to_string());
    }
    let mut c = anon(&st);
    c.post("/api/auth/reset", json!({"token":links[0],"password":"a-first-new-password"})).await;
    let (s, v) = c.call("POST", "/api/auth/reset", Some(json!({"token":links[1],"password":"someone-elses-password"}))).await;
    assert_eq!(s, REFUSED, "{v}");
    // Changing it when signed in does the same.
    let path = w.c.post(&format!("/api/admin/users/{id}/reset-password"), json!({})).await["path"].as_str().unwrap().to_string();
    c.post("/api/auth/login", json!({"email":email,"password":"a-first-new-password"})).await;
    c.post("/api/auth/password", json!({"current":"a-first-new-password","new":"a-second-new-password"})).await;
    let late = path.rsplit('/').next().unwrap();
    assert_eq!(anon(&st).call("POST", "/api/auth/reset", Some(json!({"token":late,"password":"someone-elses-password"}))).await.0, REFUSED);
}

#[tokio::test]
async fn switching_someone_back_on_needs_a_seat() {
    let st = state().await;
    let mut w = world(&st).await;
    // The trial allows five: the owner and four more.
    for _ in 0..4 {
        with_perms(&st, &mut w.c, json!(["ar.read"])).await;
    }
    let people = w.c.get("/api/admin/users").await["people"].clone();
    let me = w.c.get("/api/me").await["email"].clone();
    let one = people.as_array().unwrap().iter().find(|p| p["email"] != me).unwrap()["id"].as_str().unwrap().to_string();
    let url = format!("/api/admin/users/{one}");
    assert_eq!(w.c.call("PUT", &url, Some(json!({"active":false}))).await.0, StatusCode::OK);
    with_perms(&st, &mut w.c, json!(["ar.read"])).await;
    let (s, v) = w.c.call("PUT", &url, Some(json!({"active":true}))).await;
    assert_eq!(s, REFUSED, "a sixth person on a plan for five: {v}");
    assert_eq!(w.c.call("PUT", &format!("/api/r/memberships/{one}"), Some(json!({"active":true}))).await.0, REFUSED, "nor through the other door");
    // Saving someone already on is not asking for another.
    let other = people.as_array().unwrap().iter().find(|p| p["email"] != me && p["id"] != one.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("PUT", &format!("/api/admin/users/{other}"), Some(json!({"active":true}))).await.0, StatusCode::OK);
}

// ---------- web shops

#[tokio::test]
async fn a_shop_order_sent_twice_at_once_is_one_order_at_what_was_paid() {
    let st = state().await;
    let mut w = world(&st).await;
    let ship = w.c.make("items", json!({"sku":"SHIP","name":"Delivery","type":"service","tax_code_id":w.std})).await;
    let conn = w.c.make("shop_connections", json!({"name":"Web","platform":"shopify","warehouse_id":w.wh,"shipping_item_id":ship,"prices_include_tax":true})).await;
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"shh"})).await;
    let path = w.c.read("shop_connections", &conn).await["webhook_path"].as_str().unwrap().to_string();
    let order = json!({"id":900,"name":"#1","email":"a@shop.example","currency":"GBP","customer":{"first_name":"Ann","last_name":"Lee"},
        "line_items":[{"sku":"W1","quantity":2,"price":"120.00","discount_allocations":[{"amount":"24.00"}]}],"shipping_lines":[{"price":"6.00"}]}).to_string();
    let send = || crate::external::shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order);
    let sent = tokio::join!(send(), send(), send(), send());
    assert_eq!(sent, (StatusCode::OK, StatusCode::OK, StatusCode::OK, StatusCode::OK));
    let orders = w.c.get("/api/r/sales_orders").await;
    assert_eq!(orders["total"], 1, "{orders}");
    assert_eq!(num(&orders["rows"][0]["total"]), d("222"), "240 less 24, and 6 for delivery, all with tax in");
    assert_eq!(w.c.get("/api/r/shop_orders?filter.status=imported").await["total"], 1);
}

#[tokio::test]
async fn a_shop_order_keeps_the_price_the_customer_paid() {
    let st = state().await;
    let mut w = world(&st).await;
    let (service, today) = (w.service.clone(), chrono::Local::now().date_naive());
    let sku = w.c.read("items", &service).await["sku"].as_str().unwrap().to_string();
    // An offer, a price list and a standing discount, any of which would lower a price typed here.
    w.c.make("promotions", json!({"code":"HALF","name":"Half","start_date":today,"end_date":today,"item_id":service,"discount_percent":"50"})).await;
    let list = w.c.make("price_lists", json!({"code":"PL","name":"Trade","lines":[{"item_id":service,"min_qty":"1","price":"400"}]})).await;
    w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(json!({"email":"trade@shop.example","price_list_id":list,"discount_percent":"10"}))).await;
    let conn = w.c.make("shop_connections", json!({"name":"Web","platform":"shopify","warehouse_id":w.wh,"prices_include_tax":false,"auto_confirm":false})).await;
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"shh"})).await;
    let path = w.c.read("shop_connections", &conn).await["webhook_path"].as_str().unwrap().to_string();
    let order = json!({"id":901,"name":"#2","email":"trade@shop.example","currency":"GBP","line_items":[{"sku":sku,"quantity":1,"price":"500.00"}]}).to_string();
    assert_eq!(crate::external::shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order).await, StatusCode::OK);
    let orders = w.c.get("/api/r/sales_orders").await;
    let so = orders["rows"][0]["id"].as_str().unwrap_or_else(|| panic!("{orders}")).to_string();
    assert_eq!(orders["rows"][0]["party_id"], w.customer.as_str());
    assert_eq!(num(&w.c.read("sales_orders", &so).await["subtotal"]), d("500"));
    // Saving it again works the prices out again, and still leaves them.
    assert_eq!(w.c.call("PUT", &format!("/api/r/sales_orders/{so}"), Some(json!({"reference":"#2 again"}))).await.0, StatusCode::OK);
    assert_eq!(num(&w.c.read("sales_orders", &so).await["subtotal"]), d("500"));
}

// ---------- documents in another currency

/// A euro customer and vendor, with a euro worth 80p.
async fn euro(w: &mut World) -> (String, String) {
    w.c.make("exchange_rates", json!({"currency":"EUR","rate_date":"2026-01-01","rate":"0.80"})).await;
    (w.c.make("customers", json!({"code":"CE","name":"Euro customer","currency":"EUR"})).await, w.c.make("vendors", json!({"code":"VE","name":"Euro vendor","currency":"EUR"})).await)
}

#[tokio::test]
async fn an_items_own_price_is_turned_into_the_documents_currency() {
    let st = state().await;
    let mut w = world(&st).await;
    let (customer, vendor) = euro(&mut w).await;
    let (service, widget) = (w.service.clone(), w.widget.clone());
    // 500 pounds is 625 euros, on an order and on an invoice, and saving again leaves it there.
    for (screen, line) in [("sales_orders", json!({"item_id":service,"qty":"1"})), ("ar_invoices", json!({"item_id":service,"qty":"1"}))] {
        let id = w.c.make(screen, json!({"party_id":customer,"lines":[line]})).await;
        assert_eq!(num(&w.c.read(screen, &id).await["subtotal"]), d("625"), "{screen}");
        let version = w.c.read(screen, &id).await["version"].clone();
        w.c.call("PUT", &format!("/api/r/{screen}/{id}"), Some(json!({"reference":"again","version":version}))).await;
        assert_eq!(num(&w.c.read(screen, &id).await["subtotal"]), d("625"), "{screen} saved again");
    }
    // A price someone enters is already in euros.
    let typed = w.c.make("ar_invoices", json!({"party_id":customer,"lines":[{"item_id":service,"qty":"1","unit_price":"500"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &typed).await["subtotal"]), d("500"));
    // Bought last at 40 pounds, so 50 euros from the euro vendor.
    w.c.call("PUT", &format!("/api/r/items/{widget}"), Some(json!({"last_cost":"40"}))).await;
    if num(&w.c.read("items", &widget).await["last_cost"]) != d("40") {
        let v = w.vendor.clone();
        let wh = w.wh.clone();
        let po = w.c.make("purchase_orders", json!({"party_id":v,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1","unit_price":"40"}]})).await;
        w.c.act("purchase_orders", &po, "confirm", json!({})).await;
        let r = target(&w.c.act("purchase_orders", &po, "create_receipt", json!({})).await);
        w.c.act("receipts", &r, "release", json!({})).await;
    }
    assert_eq!(num(&w.c.read("items", &widget).await["last_cost"]), d("40"));
    let po = w.c.make("purchase_orders", json!({"party_id":vendor,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    assert_eq!(num(&w.c.read("purchase_orders", &po).await["subtotal"]), d("50"));
    // With no rate there is nothing to work it out from, and it says so rather than passing pounds off as dollars.
    let us = w.c.make("customers", json!({"code":"US","name":"Dollar customer","currency":"USD"})).await;
    let (s, v) = w.c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":us,"lines":[{"item_id":service,"qty":"1"}]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("exchange rate for USD"), "{v}");
    w.c.make("sales_orders", json!({"party_id":us,"lines":[{"item_id":service,"qty":"1","unit_price":"700"}]})).await;
}

#[tokio::test]
async fn work_priced_in_pounds_is_billed_at_its_worth_in_euros() {
    let st = state().await;
    let mut w = world(&st).await;
    let (customer, vendor) = euro(&mut w).await;
    let (service, widget) = (w.service.clone(), w.widget.clone());
    let emp = w.c.make("employees", json!({"code":"E","name":"Sam","cost_rate":"20","bill_rate":"50"})).await;
    let p = w.c.make("projects", json!({"code":"P1","name":"Build","customer_id":customer})).await;
    let t = w.c.make("time_entries", json!({"employee_id":emp,"project_id":p,"hours":"8"})).await;
    w.c.act("time_entries", &t, "release", json!({})).await;
    let inv = target(&w.c.act("projects", &p, "bill_time", json!({})).await);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("500"), "8 hours at 50 pounds, or 62.50 euros");
    let m = w.c.make("project_milestones", json!({"project_id":p,"name":"First stage","amount":"800"})).await;
    let inv = target(&w.c.act("project_milestones", &m, "bill", json!({})).await);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("1000"));
    let so = w.c.make("service_orders", json!({"party_id":customer,"currency":"EUR","description":"Visit","lines":[{"item_id":service,"qty":"1"}]})).await;
    w.c.act("service_orders", &so, "open", json!({})).await;
    w.c.act("service_orders", &so, "complete", json!({})).await;
    let inv = target(&w.c.act("service_orders", &so, "create_invoice", json!({})).await);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("625"));
    let rq = w.c.make("requisitions", json!({"lines":[{"item_id":widget,"qty":"1","unit_price":"40","vendor_id":vendor}]})).await;
    w.c.act("requisitions", &rq, "approve", json!({})).await;
    w.c.act("requisitions", &rq, "create_orders", json!({})).await;
    let pos = w.c.get("/api/r/purchase_orders").await;
    assert_eq!(num(&pos["rows"][0]["subtotal"]), d("50"), "{pos}");
    let k = w.c.make("configurators", json!({"code":"CFG","name":"Cabinet","item_id":service,"base_price":"300","lines":[{"feature":"Finish","choice":"Dark","price_add":"20"}]})).await;
    let choice = w.c.get(&format!("/api/configurators/{k}/options")).await["options"][0]["id"].clone();
    let order = w.c.make("sales_orders", json!({"party_id":customer})).await;
    let out = w.c.post(&format!("/api/configurators/{k}/build"), json!({"order_id":order,"qty":"1","choices":[choice]})).await;
    assert_eq!(num(&out["record"]["subtotal"]), d("400"), "320 pounds");
}

#[tokio::test]
async fn a_repeated_invoice_takes_the_rate_for_its_own_day() {
    let st = state().await;
    let mut w = world(&st).await;
    let (customer, _) = euro(&mut w).await;
    let first = w.c.make("ar_invoices", json!({"party_id":customer,"date":"2026-02-01","rate":"0.95","lines":[{"description":"Hosting","qty":"1","unit_price":"100"}]})).await;
    let copy = target(&w.c.act("ar_invoices", &first, "duplicate", json!({})).await);
    assert!(w.c.read("ar_invoices", &copy).await["rate"].is_null());
    w.c.act("ar_invoices", &copy, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "1100").await, d("80"));
}

#[tokio::test]
async fn the_portal_keeps_each_currency_apart() {
    let st = state().await;
    let mut w = world(&st).await;
    euro(&mut w).await;
    let customer = w.customer.clone();
    for (currency, price) in [("GBP", "100"), ("EUR", "70")] {
        let inv = w.c.make("ar_invoices", json!({"party_id":customer,"currency":currency,"lines":[{"description":"Work","qty":"1","unit_price":price}]})).await;
        w.c.act("ar_invoices", &inv, "release", json!({})).await;
    }
    let invite = w.c.post("/api/admin/portal-invite", json!({"customer_id":customer,"email":"buyer@customer.example"})).await;
    let mut p = anon(&st);
    p.post("/api/auth/accept-invite", json!({"token":invite["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    let owed = p.get("/api/portal/summary").await["balances"].clone();
    let owed: Vec<_> = owed.as_array().unwrap().iter().map(|b| (b["currency"].as_str().unwrap().to_string(), num(&b["amount"]))).collect();
    assert_eq!(owed, [("EUR".to_string(), d("70")), ("GBP".to_string(), d("100"))]);
    // One in euros with VAT says here what the printed one does.
    let std = w.c.lookup_id("tax_codes", "STD").await;
    let inv = w.c.make("ar_invoices", json!({"party_id":customer,"currency":"EUR","lines":[{"description":"Work","qty":"1","unit_price":"100","tax_code_id":std},{"description":"Book","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(p.get(&format!("/api/portal/invoices/{inv}")).await["notice"], "In GBP, for VAT: 80.00 net at 20%, VAT 16.00.");
}

// ---------- smaller things

#[tokio::test]
async fn a_document_cant_be_voided_before_its_own_date() {
    let st = state().await;
    let mut w = world(&st).await;
    let customer = w.customer.clone();
    let inv = w.c.make("ar_invoices", json!({"party_id":customer,"date":"2026-03-10","lines":[{"description":"Work","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "void", json!({"date":"2026-03-09"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("ar_invoices", &inv, "void", json!({"date":"2026-03-10"})).await;
}

#[tokio::test]
async fn interest_on_a_voided_charge_can_be_charged_again() {
    let st = state().await;
    let mut w = world(&st).await;
    let late = w.c.make("customers", json!({"code":"LATE","name":"Late payer","charge_interest":true})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":late,"date":"2026-01-01","due_date":"2026-01-31","lines":[{"description":"Work","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let url = "/api/r/ar_invoices/actions/charge_interest";
    let charges = "/api/r/ar_invoices?filter.reference=Late%20payment%20interest&filter.status=released";
    w.c.post(url, json!({"date":"2026-03-02","annual_percent":"8"})).await;
    let wrong = w.c.get(charges).await["rows"][0]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &wrong, "void", json!({"date":"2026-03-02"})).await;
    w.c.post(url, json!({"date":"2026-03-02","annual_percent":"4"})).await;
    let right = w.c.get(charges).await;
    assert_eq!(right["total"], 1, "{right}");
    assert_eq!(num(&right["rows"][0]["total"]), d("3.29"), "30 days at 4%");
}

#[tokio::test]
async fn one_bill_waiting_for_its_cis_deduction_doesnt_hold_up_the_others() {
    let st = state().await;
    let mut w = world(&st).await;
    let vendor = w.vendor.clone();
    let sub = w.c.make("vendors", json!({"code":"SUB","name":"Bricks and Co","cis_status":"standard","cis_utr":"1234567890","cis_verification":"V1234567890AB"})).await;
    for (party, price) in [(&sub, "100"), (&vendor, "50")] {
        let bill = w.c.make("ap_bills", json!({"party_id":party,"date":"2026-05-01","lines":[{"description":"Work","qty":"1","unit_price":price}]})).await;
        w.c.act("ap_bills", &bill, "release", json!({})).await;
        let pay = w.c.make("ap_payments", json!({"party_id":party,"bank_account_id":w.bank,"date":"2026-05-02","amount":price})).await;
        w.c.act("ap_payments", &pay, "release", json!({})).await;
    }
    let said = w.c.post("/api/r/ap_payments/actions/auto_apply", json!({"date":"2026-05-03"})).await.to_string();
    assert!(said.contains("settling 50") && said.contains("Left out") && said.contains("CIS deduction"), "{said}");
    // A bill the deduction would swallow whole has nothing left to pay in cash.
    let odd = w.c.make("ap_bills", json!({"party_id":sub,"date":"2026-05-01","lines":[{"description":"Labour","qty":"1","unit_price":"100"},{"description":"Materials returned","qty":"1","unit_price":"-80","is_materials":true}]})).await;
    w.c.act("ap_bills", &odd, "release", json!({})).await;
    let (s, v) = w.c.act_raw("ap_bills", &odd, "deduct_cis", json!({"paying":"10","date":"2026-05-20"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

#[tokio::test]
async fn a_plan_for_the_31st_goes_back_to_it_after_a_short_month() {
    let st = state().await;
    let mut w = world(&st).await;
    let customer = w.customer.clone();
    let eq = w.c.make("equipment", json!({"code":"B1","name":"Boiler","customer_id":customer})).await;
    let t = w.c.make("service_templates", json!({"code":"SVC","name":"Service","description":"Service"})).await;
    let plan = w.c.make("maintenance_plans", json!({"equipment_id":eq,"template_id":t,"every_months":1,"next_due":"2026-01-31"})).await;
    for (through, next) in [("2026-01-31", "2026-02-28"), ("2026-02-28", "2026-03-31"), ("2026-03-31", "2026-04-30")] {
        w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":through})).await;
        assert_eq!(w.c.read("maintenance_plans", &plan).await["next_due"], next);
    }
    // Moved to another day by hand, it keeps to that one.
    w.c.call("PUT", &format!("/api/r/maintenance_plans/{plan}"), Some(json!({"next_due":"2026-04-12"}))).await;
    w.c.post("/api/r/maintenance_plans/actions/run_due", json!({"through":"2026-04-12"})).await;
    assert_eq!(w.c.read("maintenance_plans", &plan).await["next_due"], "2026-05-12");
}

#[tokio::test]
async fn a_deleted_records_files_go_with_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let c = w.c.make("customers", json!({"code":"GONE","name":"Gone"})).await;
    let (s, v) = w.c.call_text("POST", &format!("/api/r/customers/{c}/attachments?name=a.txt"), "secret").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.call("DELETE", &format!("/api/r/customers/{c}"), None).await.0, StatusCode::OK);
    let left: i64 = sqlx::query_scalar("select count(*) from attachments where entity_id = $1::uuid").bind(&c).fetch_one(&owner_pool().await).await.unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_new_directory_address_needs_its_password_again() {
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let mut w = world(&st).await;
    let config = |url: &str, pass: Option<&str>| json!({"url":url,"bind_dn":"cn=admin","bind_password":pass,"base_dn":"dc=acme","maps":[]});
    for (url, pass, wanted) in [
        ("ldaps://one.example.com", Some("secret"), StatusCode::OK),
        ("ldaps://one.example.com", None, StatusCode::OK),
        ("ldaps://two.example.com", None, StatusCode::UNPROCESSABLE_ENTITY),
        ("ldaps://two.example.com", Some("secret"), StatusCode::OK),
    ] {
        let (s, v) = w.c.call("PUT", "/api/admin/ldap", Some(config(url, pass))).await;
        assert_eq!(s, wanted, "{url} {pass:?}: {v}");
    }
}

// ---------- EDI

/// Two orders in one file, the first for something not sold here.
const TWO_ORDERS: &str = "ISA*00*          *00*          *ZZ*BUYERCO        *ZZ*KEELSON        *261104*1200*U*00401*000000123*0*P*>~\nGS*PO*BUYERCO*KEELSON*20261104*1200*123*X*004010~\nST*850*0001~\nBEG*00*SA*PO-1**20261104~\nPO1*1*3*EA*12.50**VP*NOPE~\nSE*4*0001~\nST*850*0002~\nBEG*00*SA*PO-2**20261104~\nPO1*1*3*EA*12.50**VP*W1~\nSE*4*0002~\nGE*2*123~\nIEA*1*000000123~\n";

#[tokio::test]
async fn an_order_after_a_refused_one_is_acknowledged_as_taken() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"BUYERCO"})).await;
    let said = w.c.post("/api/r/edi_messages/actions/receive", json!({"content":TWO_ORDERS})).await;
    assert!(said.to_string().contains("Created 1 sales orders. Refused 1"), "{said}");
    let acks = w.c.get("/api/r/edi_messages?filter.doc_type=997").await;
    for (po, code) in [("PO-1", "AK9*R*"), ("PO-2", "AK9*A*")] {
        let id = acks["rows"].as_array().unwrap().iter().find(|r| r["reference"] == po).unwrap()["id"].as_str().unwrap().to_string();
        let text = w.c.read("edi_messages", &id).await["content"].as_str().unwrap().to_string();
        assert!(text.contains(code), "{po}: {text}");
    }
}

#[tokio::test]
async fn an_edi_invoice_states_the_discounted_price_and_a_credit_note_isnt_one() {
    let st = state().await;
    let mut w = world(&st).await;
    // Set up twice: one read by hand, and one that takes files by itself. The second is where they go.
    w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"edifact","partner_code":"AAA"})).await;
    w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"ZZZ","transport":"sftp","sftp_host":"127.0.0.1","sftp_port":1,"sftp_user":"u","out_dir":"/out"})).await;
    let doc = |kind: &str| json!({"party_id":w.customer,"doc_type":kind,"lines":[{"item_id":w.service,"description":"Work","qty":"4","unit_price":"10","discount_percent":"25"},{"description":"Three for ten","qty":"3","unit_price":"3.3333"}]});
    let (invoice, credit) = (doc("invoice"), doc("credit"));
    let inv = w.c.make("ar_invoices", invoice).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let text = w.c.get(&format!("/api/edi/outbound/invoice/{inv}")).await.as_str().unwrap().to_string();
    assert!(text.contains("ST*810*") && text.contains("*ZZZ"), "the partner that takes files: {text}");
    assert!(text.contains("IT1*1*4*EA*7.5**"), "4 at 7.50 is the 30 charged: {text}");
    assert!(text.contains("IT1*2*3*EA*3.3333**"), "a price that only rounds stays as it is: {text}");
    let cr = w.c.make("ar_invoices", credit).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    assert_eq!(w.c.call("GET", &format!("/api/edi/outbound/invoice/{cr}"), None).await.0, REFUSED);
}

// ---------- payroll filing

#[tokio::test]
async fn a_pay_run_is_filed_once_and_never_from_a_test_company() {
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = seen.clone();
    let app = axum::Router::new().route("/submission", axum::routing::post(move || {
        let count = count.clone();
        async move {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            "<GovTalkMessage><Header><MessageDetails><Qualifier>response</Qualifier><CorrelationID>C1</CorrelationID></MessageDetails></Header></GovTalkMessage>"
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut st = state().await;
    let mut cfg = (*st.cfg).clone();
    cfg.rti_url = Some(format!("http://{addr}/submission"));
    st.cfg = std::sync::Arc::new(cfg);
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    w.c.make("payroll_employees", crate::rti::staff()[0].clone()).await;
    let run = crate::rti::released_run(&mut w, 1, "2026-04-30").await;
    w.c.post("/api/admin/company", json!({"kind":"test"})).await;
    for (kind, id) in [("pay_runs", format!("{run}/actions/submit_fps")), ("rti_submissions", "actions/submit_eps".to_string())] {
        let (s, v) = w.c.call("POST", &format!("/api/r/{kind}/{id}"), Some(json!({"date":"2026-05-10"}))).await;
        assert_eq!(s, REFUSED);
        assert!(v.to_string().contains("test company"), "{v}");
    }
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
    w.c.post("/api/admin/company", json!({"kind":"production"})).await;
    let (mut a, mut b) = (w.c.clone(), w.c.clone());
    let (one, two) = tokio::join!(a.act_raw("pay_runs", &run, "submit_fps", json!({})), b.act_raw("pay_runs", &run, "submit_fps", json!({})));
    assert_eq!([one.0, two.0].iter().filter(|s| **s == StatusCode::OK).count(), 1, "{one:?} {two:?}");
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1, "HMRC hears of it once");
}

#[tokio::test]
async fn a_leaving_date_goes_to_hmrc_with_the_last_pay_and_not_months_before() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    let mut who = crate::rti::staff()[0].clone();
    who["leave_date"] = json!("2026-06-30");
    w.c.make("payroll_employees", who).await;
    for (period, date, there) in [(1, "2026-04-30", false), (2, "2026-05-29", false), (3, "2026-06-26", true)] {
        let run = crate::rti::released_run(&mut w, period, date).await;
        let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/runs/{run}/fps.xml")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(String::from_utf8_lossy(&xml).contains("<LeavingDate>2026-06-30</LeavingDate>"), there, "month {period}");
    }
}

// ---------- making and planning

#[tokio::test]
async fn a_part_with_a_forecast_of_its_own_is_planned() {
    let st = state().await;
    let mut w = world(&st).await;
    let chair = w.c.make("items", json!({"sku":"CHAIR","name":"Chair","type":"stock"})).await;
    let leg = w.c.make("items", json!({"sku":"LEG","name":"Leg","type":"stock"})).await;
    w.c.make("boms", json!({"code":"B1","item_id":chair,"output_qty":"1","lines":[{"item_id":leg,"qty":"4"}]})).await;
    // Enough chairs in stock, so nothing is made and no legs are needed for it. Spare legs still sell.
    w.stock_in(&chair, "10", "5").await;
    for (item, qty) in [(&chair, "5"), (&leg, "7")] {
        w.c.make("demand_forecasts", json!({"item_id":item,"month":"2026-12-01","qty":qty})).await;
    }
    let rows = w.c.report("master_schedule", "from=2026-12-05&months=1").await;
    let legs = rows.iter().find(|r| r["sku"] == "LEG").unwrap_or_else(|| panic!("left out: {rows:?}"));
    assert_eq!((num(&legs["forecast"]), num(&legs["planned"])), (d("7"), d("7")), "{legs}");
}

#[tokio::test]
async fn an_estimate_is_quoted_in_the_customers_currency() {
    let st = state().await;
    let mut w = world(&st).await;
    let (customer, _) = euro(&mut w).await;
    let e = w.c.make("mfg_estimates", json!({"item_id":w.widget,"party_id":customer,"qty":"10","lines":[{"kind":"material","item_id":w.widget,"qty":"1","unit_cost":"40"}]})).await;
    let q = target(&w.c.act("mfg_estimates", &e, "to_quote", json!({})).await);
    let quote = w.c.read("sales_quotes", &q).await;
    assert_eq!((quote["currency"].as_str(), num(&quote["subtotal"])), (Some("EUR"), d("500")), "400 pounds at 80p: {quote}");
}

#[tokio::test]
async fn scrap_reported_as_one_run_ends_isnt_counted_in_the_next() {
    let st = state().await;
    let mut w = world(&st).await;
    let center = w.c.make("work_centers", json!({"code":"WC","name":"Saws","labor_rate":"10"})).await;
    w.c.make("machines", json!({"code":"M1","name":"Saw","work_center_id":center})).await;
    let fg = w.c.make("items", json!({"sku":"FG1","name":"Thing","type":"stock"})).await;
    let part = w.c.make("items", json!({"sku":"PT1","name":"Part","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"output_qty":"1","lines":[{"item_id":part,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"seq":10,"work_center_id":center,"run_hours_per_unit":"1"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"30","warehouse_id":w.wh})).await;
    let number = w.c.read("production_orders", &mo).await["number"].clone();
    // The first message has one of its own. The second ends a run with two, and starts another. Then one more.
    for (hour, state, scrap) in [("08", "running", "1"), ("09", "running", "2"), ("10", "fault", "0"), ("11", "running", "4"), ("12", "idle", "0")] {
        w.c.post("/api/machines/events", json!({"machine":"M1","state":state,"at":format!("2026-05-03T{hour}:00:00Z"),"order":number,"scrap_qty":scrap})).await;
    }
    let logs = w.c.get(&format!("/api/r/shop_floor_logs?filter.order_id={mo}&limit=10")).await;
    let mut scrap: Vec<_> = logs["rows"].as_array().unwrap().iter().map(|r| num(&r["scrap_qty"])).collect();
    scrap.sort();
    assert_eq!(scrap, vec![d("0"), d("3"), d("4")], "seven in all: {logs}");
}

#[tokio::test]
async fn goods_going_straight_to_a_customer_dont_refill_the_shelf() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"LOW","name":"Low","type":"stock","reorder_point":"10","last_cost":"2","preferred_vendor_id":w.vendor})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":item,"qty":"50","unit_price":"5","drop_ship":true,"vendor_id":w.vendor}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let po = target(&w.c.act("sales_orders", &so, "create_drop_ship", json!({})).await);
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    w.c.post("/api/r/requisitions/actions/replenish", json!({})).await;
    let list = w.c.get("/api/r/requisitions").await;
    assert_eq!(list["total"], 1, "{list}");
    let id = list["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("requisitions", &id).await["lines"][0]["qty"]), d("10"));
}

#[tokio::test]
async fn the_most_urgent_order_is_picked_first() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.widget.clone();
    w.stock_in(&item, "20", "4").await;
    for (reference, priority) in [("later", 9), ("now", 1), ("normal", 5)] {
        let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"reference":reference,"priority":priority,"lines":[{"item_id":item,"qty":"1"}]})).await;
        w.c.act("sales_orders", &so, "confirm", json!({})).await;
        w.c.act("sales_orders", &so, "create_shipment", json!({})).await;
    }
    let q = w.c.get("/api/guided/queue").await;
    assert_eq!(q["rows"].as_array().unwrap().iter().map(|r| r["priority"].as_i64().unwrap()).collect::<Vec<_>>(), vec![1, 5, 9], "{q}");
}

// ---------- saved passwords and odd input

#[tokio::test]
async fn a_new_mail_server_needs_its_password_again() {
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let mut w = world(&st).await;
    let config = |host: &str, pass: Option<&str>| json!({"name":"Main","provider":"smtp","address":"a@company.example","smtp_host":host,"smtp_port":587,"smtp_user":"u","smtp_password":pass});
    let id = w.c.post("/api/admin/email-accounts", config("one.example.com", Some("secret"))).await["id"].as_str().unwrap().to_string();
    for (host, pass, wanted) in [("One.example.com", None, StatusCode::OK), ("two.example.com", None, REFUSED), ("two.example.com", Some("secret"), StatusCode::OK)] {
        let (s, v) = w.c.call("PUT", &format!("/api/admin/email-accounts/{id}"), Some(config(host, pass))).await;
        assert_eq!(s, wanted, "{host} {pass:?}: {v}");
    }
}

#[tokio::test]
async fn a_business_id_with_odd_letters_is_refused_and_nothing_breaks() {
    let st = state().await;
    let mut w = world(&st).await;
    // Fifteen bytes, with a letter that takes two of them across the place it is cut.
    assert_eq!(w.c.call("POST", "/api/hmrc/itsa/settings", Some(json!({"business_id":"XéS123456789012"[..15].to_string()}))).await.0, REFUSED);
    assert_eq!(w.c.call("POST", "/api/hmrc/itsa/settings", Some(json!({"business_id":"XAÉ12345678901"}))).await.0, REFUSED);
}

// ---------- reports

#[tokio::test]
async fn figures_in_other_currencies_are_added_up_in_our_own() {
    let st = state().await;
    let mut w = world(&st).await;
    let (customer, _) = euro(&mut w).await;
    let reason = w.c.make("reason_codes", json!({"code":"GW","name":"Goodwill","applies_to":"credit"})).await;
    let off = w.c.make("reason_codes", json!({"code":"WO","name":"Written off","applies_to":"write_off"})).await;
    let service = w.service.clone();
    let doc = |kind: &str, reason: Option<&str>| json!({"party_id":customer,"doc_type":kind,"date":"2026-05-01","reason_code_id":reason,"lines":[{"item_id":service,"description":"X","qty":"1","unit_price":"100"}]});
    let credit = w.c.make("ar_invoices", doc("credit", Some(&reason))).await;
    w.c.act("ar_invoices", &credit, "release", json!({})).await;
    let inv = w.c.make("ar_invoices", doc("invoice", None)).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    w.c.act("ar_invoices", &inv, "write_off", json!({"amount":"10","date":"2026-05-02","reason_code_id":off})).await;
    let rows = w.c.report("by_reason", "from=2026-01-01&to=2026-12-31").await;
    let value = |code: &str| num(&rows.iter().find(|r| r["code"] == code).unwrap()["value"]);
    let total = num(&w.c.read("ar_invoices", &credit).await["total"]);
    assert_eq!((value("GW"), value("WO")), (total * d("0.8"), d("8")), "{rows:?}");
    // The credit is paid back in full, so the statement has only the invoice, less what was written off.
    let account = w.c.make("accounts", json!({"code":"1011","name":"Euro bank","type":"asset"})).await;
    let bank = w.c.make("bank_accounts", json!({"code":"BE","name":"Euros","account_id":account,"currency":"EUR"})).await;
    w.c.act("ar_invoices", &credit, "refund", json!({"bank_account_id":bank,"date":"2026-05-03","amount":total.to_string()})).await;
    let rows = w.c.report("customer_statement", &format!("party_id={customer}&from=2026-01-01&to=2026-12-31")).await;
    assert_eq!(num(&rows.last().unwrap()["balance"]), (total - d("10")) * d("0.8"), "{rows:?}");
    let so = w.c.make("sales_orders", json!({"party_id":customer,"lines":[{"item_id":service,"qty":"1","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let total = num(&w.c.read("sales_orders", &so).await["total"]);
    let home = w.c.get("/api/dashboard").await;
    let open = home["tiles"].as_array().unwrap().iter().find(|t| t["label"] == "Open sales orders").unwrap();
    assert_eq!(num(&open["value"]), total * d("0.8"), "{open}");
}

#[tokio::test]
async fn stock_reports_leave_out_what_goes_straight_to_the_customer() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.c.make("items", json!({"sku":"BX","name":"Boxed","type":"stock","sale_price":"10","last_cost":"4","reorder_point":"5"})).await;
    let spare = w.c.make("items", json!({"sku":"ALT","name":"Alternative","type":"stock"})).await;
    w.c.make("item_uoms", json!({"item_id":item,"uom":"box","factor":"12"})).await;
    w.c.make("item_substitutes", json!({"item_id":item,"substitute_id":spare})).await;
    w.stock_in(&item, "20", "4").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"2","uom":"box"},{"item_id":item,"qty":"50","unit_price":"10","drop_ship":true,"vendor_id":w.vendor}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let po = target(&w.c.act("sales_orders", &so, "create_drop_ship", json!({})).await);
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    // 24 promised from 20 on the shelf, and 5 to keep: 9 to buy, whatever is on its way elsewhere.
    let rows = w.c.report("reorder", "").await;
    let row = rows.iter().find(|r| r["sku"] == "BX").unwrap_or_else(|| panic!("left out: {rows:?}"));
    assert_eq!((num(&row["promised"]), num(&row["on_order"]), num(&row["shortfall"])), (d("24"), d("0"), d("9")), "{row}");
    let rows = w.c.report("stock_availability", "").await;
    assert_eq!(num(&rows.iter().find(|r| r["sku"] == "BX").unwrap()["on_order"]), d("0"), "{rows:?}");
    let rows = w.c.report("short_with_substitutes", "").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(num(&rows[0]["wanted"]), d("24"), "two boxes of twelve");
    // Sold and paid for: what the vendor charged for the fifty is part of what they cost.
    let receipt = target(&w.c.act("purchase_orders", &po, "create_receipt", json!({})).await);
    w.c.act("receipts", &receipt, "release", json!({})).await;
    let today = chrono::Local::now().date_naive();
    let rows = w.c.report("margin_by_item", &format!("from={today}&to={today}")).await;
    assert_eq!(num(&rows.iter().find(|r| r["sku"] == "BX").unwrap()["cost"]), d("200"), "50 at 4: {rows:?}");
}

#[tokio::test]
async fn sales_by_item_counts_a_box_as_what_is_in_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let work = w.c.make("items", json!({"sku":"HR","name":"Fitting","type":"service","uom":"hour","sale_price":"10"})).await;
    w.c.make("item_uoms", json!({"item_id":work,"uom":"day","factor":"8"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":work,"qty":"2","uom":"day","unit_price":"80"},{"item_id":work,"qty":"3","unit_price":"10"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let inv = target(&w.c.act("sales_orders", &so, "create_invoice", json!({})).await);
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let today = chrono::Local::now().date_naive();
    let rows = w.c.report("sales_by_item", &format!("from={today}&to={today}")).await;
    assert_eq!(num(&rows.iter().find(|r| r["sku"] == "HR").unwrap()["qty"]), d("19"), "{rows:?}");
}

#[tokio::test]
async fn the_levy_is_shown_with_what_is_paid_to_hmrc() {
    let st = state().await;
    let mut w = world(&st).await;
    let has = |v: &Value| v["columns"].as_array().unwrap().iter().any(|c| c["key"] == "levy");
    assert!(has(&w.c.get("/api/reports/p32?tax_year_start=2026-04-06").await), "it is in the total, so it has a column");
    assert!(!has(&w.c.get("/api/reports/p60?tax_year_start=2026-04-06").await), "nobody's own year end figures have one");
}

// ---------- printed documents

fn hex(t: &str) -> String {
    t.bytes().map(|b| format!("{b:02X}")).collect()
}

async fn printed(w: &World, path: &str) -> String {
    let (s, _, bytes) = crate::external::get_bytes(&w.c, path).await;
    assert_eq!(s, StatusCode::OK, "{path}");
    String::from_utf8_lossy(&bytes).to_uppercase()
}

#[tokio::test]
async fn a_voided_invoice_says_so_and_an_order_explains_its_discount() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Shelf","qty":"1","unit_price":"50"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let path = format!("/api/pdf/ar_invoices/{inv}");
    assert!(!printed(&w, &path).await.contains(&hex("VOID")));
    w.c.act("ar_invoices", &inv, "void", json!({})).await;
    assert!(printed(&w, &path).await.contains(&hex("VOID")));
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"description":"Work","qty":"4","unit_price":"10","discount_percent":"25"}]})).await;
    assert!(printed(&w, &format!("/api/pdf/sales_orders/{so}")).await.contains(&hex("(less 25%)")));
}

#[tokio::test]
async fn a_pick_list_has_only_what_is_on_the_shelf() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, service) = (w.widget.clone(), w.service.clone());
    w.stock_in(&widget, "5", "4").await;
    let far = w.c.make("items", json!({"sku":"FAR","name":"From the vendor","type":"stock"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"2"},{"item_id":service,"qty":"1"},{"item_id":far,"qty":"50","unit_price":"10","drop_ship":true,"vendor_id":w.vendor}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let mut tx = owner_pool().await.begin().await.unwrap();
    let tenant: uuid::Uuid = sqlx::query_scalar("select tenant_id from sales_orders where id = $1::uuid").bind(&so).fetch_one(&mut *tx).await.unwrap();
    let (_, bytes) = keelson::documents::print_document(&mut tx, tenant, "pick_list", so.parse().unwrap()).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_uppercase();
    assert!(text.contains(&hex("W1")));
    assert!(!text.contains(&hex("FAR")) && !text.contains(&hex("S1")));
}

// ---------- the next look

#[tokio::test]
async fn a_reverse_charge_sale_says_the_customer_accounts_for_the_vat() {
    let st = state().await;
    let mut w = world(&st).await;
    let rc = w.c.make("tax_codes", json!({"code":"RC","name":"Building services","rate":"20","reverse_charge":true})).await;
    let mut make = async |kind: &str, code: Option<&str>| {
        let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":kind,"lines":[{"description":"Brickwork","qty":"1","unit_price":"500","tax_code_id":code}]})).await;
        w.c.act("ar_invoices", &inv, "release", json!({})).await;
        inv
    };
    let (plain, inv, credit) = (make("invoice", None).await, make("invoice", Some(&rc)).await, make("credit", Some(&rc)).await);
    let path = |id: &str| format!("/api/pdf/ar_invoices/{id}");
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("500"), "it is not charged");
    let text = printed(&w, &path(&inv)).await;
    assert!(text.contains(&hex("Reverse charge")) && text.contains(&hex("100.00 GBP")), "the wording and the amount");
    let text = printed(&w, &path(&credit)).await;
    assert!(text.contains(&hex("goes down by")));
    assert!(!printed(&w, &path(&plain)).await.contains(&hex("Reverse charge")));
    // The seller's own return has the sale and none of the tax.
    let today = chrono::Local::now().date_naive();
    let ret = w.c.make("tax_returns", json!({"from_date":today,"to_date":today})).await;
    w.c.act("tax_returns", &ret, "calculate", json!({})).await;
    let r = w.c.read("tax_returns", &ret).await;
    assert_eq!(num(&r["box1"]), d("0"), "{r}");
    // The same on a layout of the company's own.
    let start = json!({"margin": 40, "bands": {"detail": {"height": 16, "items": [{"kind":"field","key":"description","x":0,"y":2,"w":250,"h":12}]}}});
    let (s, v) = w.c.call("PUT", "/api/admin/document-layouts/ar_invoice", Some(json!({"layout":start}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(printed(&w, &path(&inv)).await.contains(&hex("not included in the total")), "all of it, though the design gave it no place");
}

#[tokio::test]
async fn what_a_role_hides_stays_hidden_on_the_home_screen() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-01-05","due_date":"2026-02-05","lines":[{"description":"Work","qty":"1","unit_price":"77"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let (mut desk, _) = with_perms(&st, &mut w.c, json!(["ar.read", "ap.read", "sales.read", "field:ar_invoices.open_balance=none", "field:ap_bills.open_balance=none", "field:sales_orders.total=none"])).await;
    let home = desk.get("/api/dashboard").await;
    assert_eq!((&home["tiles"], &home["overdue"]), (&json!([]), &json!([])), "{home}");
    let mine = w.c.get("/api/dashboard").await;
    assert_eq!(mine["overdue"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn goods_being_made_are_not_ordered_again() {
    let st = state().await;
    let mut w = world(&st).await;
    let leg = w.c.make("items", json!({"sku":"LEG","name":"Leg","type":"stock"})).await;
    let chair = w.c.make("items", json!({"sku":"CHAIR","name":"Chair","type":"stock","reorder_point":"10","last_cost":"5"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":chair,"output_qty":"1","lines":[{"item_id":leg,"qty":"4"}]})).await;
    w.c.make("production_orders", json!({"bom_id":bom,"warehouse_id":w.wh,"qty":"7"})).await;
    let rows = w.c.report("reorder", "").await;
    assert_eq!((num(&rows[0]["in_production"]), num(&rows[0]["shortfall"])), (d("7"), d("3")), "{rows:?}");
    w.c.post("/api/r/requisitions/actions/replenish", json!({})).await;
    let id = w.c.get("/api/r/requisitions").await["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("requisitions", &id).await["lines"][0]["qty"]), d("3"));
}

#[tokio::test]
async fn an_estimate_is_quoted_at_its_own_price() {
    let st = state().await;
    let mut w = world(&st).await;
    let customer = w.c.make("customers", json!({"code":"TEN","name":"Ten off","discount_percent":"10"})).await;
    let e = w.c.make("mfg_estimates", json!({"item_id":w.widget,"party_id":customer,"qty":"10","lines":[{"kind":"material","item_id":w.widget,"qty":"1","unit_cost":"40"}]})).await;
    let price = num(&w.c.read("mfg_estimates", &e).await["price_total"]);
    let q = target(&w.c.act("mfg_estimates", &e, "to_quote", json!({})).await);
    assert_eq!(num(&w.c.read("sales_quotes", &q).await["subtotal"]), price);
    let so = target(&w.c.act("sales_quotes", &q, "accept", json!({})).await);
    assert_eq!(num(&w.c.read("sales_orders", &so).await["subtotal"]), price, "and it stays that when accepted");
}

#[tokio::test]
async fn hmrc_gets_each_payments_own_limits_after_a_change_of_pay_frequency() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    let who = w.c.make("payroll_employees", crate::rti::staff()[0].clone()).await;
    crate::rti::released_run(&mut w, 1, "2026-04-30").await;
    let _ = who;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":5,"periods_per_year":"52","pay_date":"2026-05-08","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/runs/{run}/fps.xml")).await;
    assert_eq!(s, StatusCode::OK);
    let xml = String::from_utf8_lossy(&xml).to_string();
    let at = xml.split("<AtLELYTD>").nth(1).unwrap().split('<').next().unwrap();
    assert_eq!(d(at), d("688"), "559 for the month and 129 for the week: {xml}");
}

#[tokio::test]
async fn someone_paid_up_before_they_leave_is_still_reported_as_leaving() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    let mut who = crate::rti::staff()[0].clone();
    who["leave_date"] = json!("2026-06-10");
    let id = w.c.make("payroll_employees", who).await;
    let run = crate::rti::released_run(&mut w, 2, "2026-05-29").await;
    let path = format!("/api/payroll/runs/{run}/fps.xml");
    let leaving = |xml: &[u8]| String::from_utf8_lossy(xml).contains("<LeavingDate>2026-06-10</LeavingDate>");
    assert!(!leaving(&crate::external::get_bytes(&w.c, &path).await.2), "still to be paid in June");
    let (s, v) = w.c.call("PUT", &format!("/api/r/payroll_employees/{id}"), Some(json!({"payroll_active":false}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(leaving(&crate::external::get_bytes(&w.c, &path).await.2), "nothing more to come");
    // HMRC knows from here on, so what is paid later is paid after leaving, though the run was released before that.
    let set = async |c: &mut Client, v: Value| {
        let (s, v) = c.call("PUT", &format!("/api/r/payroll_employees/{id}"), Some(v)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    };
    set(&mut w.c, json!({"payroll_active":true})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":3,"pay_date":"2026-06-26","bank_account_id":w.bank})).await;
    let said = w.c.act("pay_runs", &run, "calculate", json!({})).await["record"]["to_check"].as_str().unwrap_or("").to_string();
    assert!(said.contains("reported to HMRC as leaving on 10 Jun 2026"), "{said}");
    // Staying until August after all, they haven't left.
    set(&mut w.c, json!({"leave_date":"2026-08-31"})).await;
    let said = w.c.act("pay_runs", &run, "calculate", json!({})).await["record"]["to_check"].as_str().unwrap_or("").to_string();
    assert!(!said.contains("HMRC"), "{said}");
}

#[tokio::test]
async fn a_kits_margin_has_the_cost_of_its_parts() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "10").await;
    let kit = w.c.make("items", json!({"sku":"KIT","name":"Kit","type":"kit","sale_price":"50","lines":[{"component_id":widget,"qty":"2"}]})).await;
    // One order with the kit and the same part on its own.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":kit,"qty":"2"},{"item_id":widget,"qty":"1","unit_price":"15"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = target(&w.c.act("sales_orders", &so, "create_shipment", json!({})).await);
    w.c.act("shipments", &sh, "release", json!({})).await;
    let inv = target(&w.c.act("sales_orders", &so, "create_invoice", json!({})).await);
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let cost = |rows: &[Value], sku: &str| rows.iter().find(|r| r["sku"] == sku).map(|r| num(&r["cost"])).unwrap_or_default();
    let rows = w.c.report("margin_by_item", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!((cost(&rows, "KIT"), cost(&rows, "W1")), (d("40"), d("10")), "{rows:?}");
    // One comes back, and takes its cost with it.
    let rma = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":kit,"qty":"1","unit_price":"50","restock":true}]})).await;
    w.c.act("customer_returns", &rma, "release", json!({})).await;
    let rows = w.c.report("margin_by_item", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!((cost(&rows, "KIT"), cost(&rows, "W1")), (d("20"), d("10")), "{rows:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_cost_corrected_later_is_in_the_margin_as_it_is_in_the_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"5","unit_price":"20"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = target(&w.c.act("sales_orders", &so, "create_shipment", json!({})).await);
    w.c.act("shipments", &sh, "release", json!({})).await;
    // Dearer stock turns out to have come in before the sale.
    let doc = w.c.make("stock_docs", json!({"type":"receipt","date":"2026-01-10","warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"10","unit_cost":"20"}]})).await;
    w.c.act("stock_docs", &doc, "release", json!({})).await;
    let rows = w.c.report("margin_by_item", "from=2000-01-01&to=2100-01-01").await;
    let cost = num(&rows.iter().find(|r| r["sku"] == "W1").unwrap()["cost"]);
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    let booked = pnl.iter().find(|r| r["code"] == "5000").map(|r| num(&r["amount"])).unwrap();
    assert_eq!((cost, booked), (d("75"), d("75")), "{rows:?}");
}

#[tokio::test]
async fn the_home_screen_says_when_an_order_has_no_exchange_rate() {
    let st = state().await;
    let mut w = world(&st).await;
    let abroad = w.c.make("customers", json!({"code":"US","name":"Abroad","currency":"USD"})).await;
    let rate = w.c.make("exchange_rates", json!({"currency":"USD","rate_date":"2026-01-01","rate":"0.8"})).await;
    let so = w.c.make("sales_orders", json!({"party_id":abroad,"currency":"USD","lines":[{"item_id":w.service,"qty":"1","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let tile = async |w: &mut World| w.c.get("/api/dashboard").await["tiles"].as_array().unwrap().iter().find(|t| t["label"] == "Open sales orders").unwrap().clone();
    let t = tile(&mut w).await;
    assert_eq!((num(&t["value"]), t["note"].is_null()), (d("80"), true), "{t}");
    w.c.call("DELETE", &format!("/api/r/exchange_rates/{rate}"), None).await;
    let t = tile(&mut w).await;
    assert_eq!((num(&t["value"]), t["note"].as_str()), (d("0"), Some("1 more with no exchange rate")), "{t}");
}

#[tokio::test]
async fn a_credit_note_goes_to_an_edifact_partner_as_one() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Shelf","qty":"2","unit_price":"30"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let number = w.c.read("ar_invoices", &inv).await["number"].as_str().unwrap().to_string();
    let credit = async |w: &mut World| {
        let id = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","reference":number,"lines":[{"description":"Shelf","qty":"1","unit_price":"30"}]})).await;
        w.c.act("ar_invoices", &id, "release", json!({})).await;
        id
    };
    let partner = w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"edifact","partner_code":"ACME","our_code":"US"})).await;
    let id = credit(&mut w).await;
    let (s, _, file) = crate::external::get_bytes(&w.c, &format!("/api/edi/outbound/invoice/{id}")).await;
    let file = String::from_utf8_lossy(&file).to_string();
    assert_eq!(s, StatusCode::OK, "{file}");
    assert!(file.contains("BGM+381+") && file.contains(&format!("RFF+IV:{number}'")) && file.contains("MOA+77:30"), "{file}");
    // X12 has no one way to say it, so it is refused, and releasing one still works when files go by themselves.
    w.c.call("DELETE", &format!("/api/r/edi_partners/{partner}"), None).await;
    w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":"ACME","our_code":"US","transport":"sftp","sftp_host":"127.0.0.1","sftp_user":"u","auto_send":true})).await;
    let id = credit(&mut w).await;
    assert_eq!(crate::external::get_bytes(&w.c, &format!("/api/edi/outbound/invoice/{id}")).await.0, REFUSED);
}

// ---------- found in the web pages

#[tokio::test]
async fn looking_an_item_up_gives_its_own_code_first_and_its_price_in_the_documents_currency() {
    let st = state().await;
    let mut w = world(&st).await;
    let c = &mut w.c;
    for (sku, name, bar) in [("ZZ10", "Alpha", "501"), ("ZZ1", "Zeta", "500"), ("ZZ100", "Beta", "5000")] {
        c.make("items", json!({"sku":sku,"name":name,"type":"service","sale_price":"100","barcode":bar})).await;
    }
    let v = c.get("/api/r/items/lookup?q=zz1").await;
    assert_eq!(v["rows"].as_array().unwrap().len(), 3);
    assert!(v["rows"][0]["label"].as_str().unwrap().contains("Zeta") && v["rows"][0]["exact"] == true, "ZZ1 is not ZZ10: {v}");
    assert_eq!(v["rows"][1]["exact"], false);
    let v = c.get("/api/r/items/lookup?q=500").await;
    assert!(v["rows"][0]["label"].as_str().unwrap().contains("Zeta"), "its barcode: {v}");
    // One by its id, whatever it is called, and nothing for an id that is no one's.
    let id = v["rows"][0]["id"].as_str().unwrap().to_string();
    let one = c.get(&format!("/api/r/items/lookup?id={id}")).await;
    assert_eq!((one["rows"].as_array().unwrap().len(), one["rows"][0]["id"].clone()), (1, json!(id)));
    assert_eq!(c.get("/api/r/items/lookup?id=nonsense").await["rows"], json!([]));

    // Prices are kept in pounds. Asked for in another currency, they come at its rate, the document's own or the one
    // on file for its date; with neither, there is no price to offer.
    let price = |v: Value| v["rows"][0]["sale_price"].clone();
    assert_eq!(num(&price(c.get(&format!("/api/r/items/lookup?id={id}&currency=GBP")).await)), d("100"));
    assert_eq!(price(c.get(&format!("/api/r/items/lookup?id={id}&currency=EUR")).await), Value::Null);
    c.make("exchange_rates", json!({"currency":"EUR","rate_date":"2026-01-01","rate":"0.8"})).await;
    assert_eq!(num(&price(c.get(&format!("/api/r/items/lookup?id={id}&currency=EUR&on=2026-06-01")).await)), d("125"));
    assert_eq!(price(c.get(&format!("/api/r/items/lookup?id={id}&currency=EUR&on=2025-06-01")).await), Value::Null, "before there was one");
    assert_eq!(num(&price(c.get(&format!("/api/r/items/lookup?id={id}&currency=EUR&rate=0.5")).await)), d("200"));
}

#[tokio::test]
async fn a_report_too_long_to_show_says_so_and_a_file_holds_more_of_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let tenant = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("insert into items (tenant_id, sku, name, type, sale_price) select $1::uuid, 'L' || lpad(n::text, 6, '0'), 'Long', 'service', 1 from generate_series(1, 5003) n").bind(&tenant).execute(&owner).await.unwrap();
    let long = json!({"dataset":"screen:items","columns":[{"key":"sku"},{"key":"sale_price"}],"filters":[{"key":"name","op":"eq","value":"Long"}]});
    let v = w.c.post("/api/designer/run", long.clone()).await;
    let rows = v["rows"].as_array().unwrap();
    let last = rows.last().unwrap();
    assert_eq!((rows.len(), last["c0"].as_str(), num(&last["c1"])), (5001, Some("Only the first 5,000 rows"), d("5000")), "{last}");
    assert_eq!(v["cut"], "Only the first 5,000 rows");
    // With nothing to add up it still says so.
    let v = w.c.post("/api/designer/run", json!({"dataset":"screen:items","columns":[{"key":"sku"}],"filters":long["filters"]})).await;
    assert_eq!(v["rows"].as_array().unwrap().last().unwrap()["c0"], "Only the first 5,000 rows");
    // One that all fits, or that was made to show only so many, is as it was.
    let v = w.c.post("/api/designer/run", json!({"dataset":"screen:items","columns":[{"key":"sku"},{"key":"sale_price"}],"filters":long["filters"],"limit":10})).await;
    assert_eq!((v["rows"].as_array().unwrap().len(), v["rows"][10]["c0"].as_str(), v["cut"].clone()), (11, Some("Total"), Value::Null));
    // The file has them all.
    let id = w.c.make("custom_reports", json!({"name":"Long","dataset":"screen:items","definition":long})).await;
    let (s, _, csv) = crate::external::get_bytes(&w.c, &format!("/api/designer/{id}/export.csv")).await;
    let csv = String::from_utf8_lossy(&csv).to_string();
    assert!(s.is_success() && csv.contains("L005003") && !csv.contains("Only the first"), "{}", &csv[..csv.len().min(300)]);
}

#[tokio::test]
async fn a_range_with_one_end_left_blank_is_open_at_that_end() {
    let st = state().await;
    let mut w = world(&st).await;
    for (sku, price) in [("R1", "1"), ("R2", "2"), ("R3", "3")] {
        w.c.make("items", json!({"sku":sku,"name":"Range","type":"service","sale_price":price})).await;
    }
    let mut run = async |value: &str, ask: bool| {
        w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:items","columns":[{"key":"sku"}],"filters":[{"key":"name","op":"eq","value":"Range"},{"key":"sale_price","op":"between","value":value,"ask":ask}]}))).await
    };
    let skus = |v: &Value| v["rows"].as_array().unwrap().iter().map(|r| r["c0"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ");
    assert_eq!(skus(&run("2,3", false).await.1), "R2 R3");
    assert_eq!(skus(&run("2,", true).await.1), "R2 R3");
    assert_eq!(skus(&run(",2", true).await.1), "R1 R2");
    assert_eq!(skus(&run(",", true).await.1), "R1 R2 R3", "a question nobody answered");
    assert_eq!(run(",", false).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_job_for_the_end_of_the_month_stays_at_the_end_of_the_month() {
    use chrono::Datelike;
    let st = state().await;
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let soon = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let job = w.c.make("automation_schedules", json!({"name":"Month end","what":"action","action_key":"requisitions.replenish","frequency":"monthly","next_run_at":soon})).await;
    // Last due on the 31st of January: on its way here it has been through a February.
    sqlx::query("update automation_schedules set next_run_at = '2026-01-31T06:00:00Z' where id = $1::uuid").bind(&job).execute(&owner).await.unwrap();
    keelson::data_io::schedules_due(&st, &owner).await.unwrap();
    let next: chrono::DateTime<chrono::Utc> = w.c.read("automation_schedules", &job).await["next_run_at"].as_str().unwrap().parse().unwrap();
    let day = next.date_naive();
    assert!(next > chrono::Utc::now());
    assert_eq!(day.succ_opt().unwrap().day(), 1, "{day} is not the last of its month");
}

#[tokio::test]
async fn a_credit_counts_against_the_customer_and_goods_sent_back_against_what_was_bought() {
    let st = state().await;
    let mut w = world(&st).await;
    for (res, party) in [("ar_invoices", w.customer.clone()), ("ap_bills", w.vendor.clone())] {
        for (kind, qty) in [("invoice", "10"), ("credit", "3")] {
            let doc = w.c.make(res, json!({"party_id":party,"date":"2026-01-10","due_date":"2026-01-20","doc_type":kind,"lines":[{"description":"Rope","qty":qty,"unit_price":"10"}]})).await;
            w.c.act(res, &doc, "release", json!({})).await;
        }
    }
    let v = w.c.post("/api/designer/run", json!({"dataset":"open_invoices","columns":[{"key":"currency"},{"key":"open_balance","agg":"sum"},{"key":"open_base","agg":"sum"}]})).await;
    assert_eq!((num(&v["rows"][0]["c1"]), num(&v["rows"][0]["c2"])), (d("70"), d("70")), "{v}");
    let v = w.c.post("/api/designer/run", json!({"dataset":"open_invoices","columns":[{"key":"open_balance"},{"key":"days_late"}],"filters":[{"key":"open_balance","op":"lt","value":"0"}]})).await;
    assert_eq!(num(&v["rows"][0]["c1"]), d("0"), "a credit is never late: {v}");
    let v = w.c.post("/api/designer/run", json!({"dataset":"purchase_bills","columns":[{"key":"vendor"},{"key":"qty","agg":"sum"},{"key":"net_base","agg":"sum"}]})).await;
    assert_eq!((num(&v["rows"][0]["c1"]), num(&v["rows"][0]["c2"])), (d("7"), d("70")), "{v}");
}

#[tokio::test]
async fn columns_that_keep_doubling_are_refused_before_they_grow_too_big() {
    let st = state().await;
    let mut w = world(&st).await;
    let calcs: Vec<_> = (0..20).map(|i| { let from = if i == 0 { "net_base".to_string() } else { format!("=a{}", i - 1) }; json!({"key":format!("a{i}"),"label":format!("Step {i}"),"left":from,"op":"add","right":from}) }).collect();
    let mut run = async |last: usize| w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","calcs":calcs,"columns":[{"key":"number"},{"key":format!("=a{last}")}]}))).await;
    assert_eq!(run(5).await.0, StatusCode::OK);
    let (s, v) = run(19).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("too many steps"), "{v}");
}

#[tokio::test]
async fn servers_starting_together_take_turns_to_set_up_the_database() {
    let _st = state().await;
    let all: Vec<_> = (0..8).map(|_| tokio::spawn(async { keelson::db::migrate(&admin_url(), &app_url()).await })).collect();
    for one in all {
        one.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_pay_run_points_out_leavers_starters_and_a_salary_paid_twice() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut ids = vec![];
    for (code, name, dates) in [
        ("A", "Ana", json!({})),
        ("B", "Ben", json!({"leave_date":"2026-05-20"})),
        ("C", "Cat", json!({"leave_date":"2026-06-10"})),
        ("D", "Dee", json!({"start_date":"2026-06-15"})),
        ("E", "Eve", json!({"start_date":"2026-07-01"})),
        // The last and first working days of the month: a weekend either side is nothing to point out.
        ("F", "Fay", json!({"start_date":"2026-06-01","leave_date":"2026-06-30"})),
    ] {
        let mut who = json!({"code":code,"name":name,"annual_salary":"24000","tax_code":"1257L"});
        who.as_object_mut().unwrap().extend(dates.as_object().unwrap().clone());
        ids.push(w.c.make("payroll_employees", who).await);
    }
    let hourly = w.c.make("payroll_employees", json!({"code":"H","name":"Hal","pay_basis":"hourly","hourly_wage":"15","tax_code":"1257L","leave_date":"2026-06-10"})).await;
    let body = json!({"tax_year_start":"2026-04-06","period_no":3,"pay_date":"2026-06-26","bank_account_id":w.bank});
    let run = w.c.make("pay_runs", body.clone()).await;
    // Released without anyone having seen what there is to check, it is refused.
    let (s, v) = w.c.act_raw("pay_runs", &run, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Ben left on 20 May 2026"), "{v}");
    let v = w.c.act("pay_runs", &run, "calculate", json!({})).await;
    assert!(v["message"].as_str().unwrap().contains("4 things"), "{v}");
    let said = v["record"]["to_check"].as_str().unwrap().to_string();
    for part in ["Ben left on 20 May 2026", "Cat leaves on 10 Jun 2026", "Dee started on 15 Jun 2026", "Eve doesn't start until 1 Jul 2026"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("Ana") && !said.contains("Fay") && !said.contains("Hal"), "{said}");
    let paid = |v: &Value| v["lines"].as_array().unwrap().iter().map(|l| l["employee_id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(num(&v["record"]["gross"]), d("12000"), "pointed out, not changed");

    // Ben and Eve come off payroll. Release won't drop them unseen; calculating again does, and says so.
    for id in [&ids[1], &ids[4]] {
        let (s, v) = w.c.call("PUT", &format!("/api/r/payroll_employees/{id}"), Some(json!({"payroll_active":false}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let (s, v) = w.c.act_raw("pay_runs", &run, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(paid(&w.c.read("pay_runs", &run).await).len(), 7, "refused, so nothing changed");
    let v = w.c.act("pay_runs", &run, "calculate", json!({})).await;
    assert!(v["record"]["to_check"].as_str().unwrap().contains("Ben is no longer on payroll"), "{v}");
    let left = paid(&v["record"]);
    assert!(left.len() == 5 && !left.contains(&ids[1]) && !left.contains(&ids[4]) && left.contains(&hourly), "{v}");
    w.c.act("pay_runs", &run, "release", json!({})).await;

    // The same month again.
    let again = w.c.make("pay_runs", body).await;
    let v = w.c.act("pay_runs", &again, "calculate", json!({})).await;
    assert!(v["record"]["to_check"].as_str().unwrap().contains("Ana has already had their salary for period 3"), "{v}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn the_payday_left_over_at_the_end_of_a_tax_year_is_taxed_by_itself() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    let who = |code: &str, tax: &str, nino: &str| {
        let mut e = crate::rti::staff()[0].clone();
        let name = format!("{code} Weekly");
        for (k, v) in [("code", code), ("name", name.as_str()), ("tax_code", tax), ("tax_reference", nino), ("annual_salary", "26000")] {
            e[k] = json!(v);
        }
        e
    };
    w.c.make("payroll_employees", who("Ana", "1257L", "AB123456A")).await;
    w.c.make("payroll_employees", who("Kay", "K100", "AB123456B")).await;
    for (every, last, week, tax) in [(52, 52, 53, "51.60"), (26, 26, 54, "103.20"), (13, 13, 56, "206.40")] {
        let run = |period: i32, date: &str| json!({"tax_year_start":"2026-04-06","period_no":period,"periods_per_year":every.to_string(),"pay_date":date,"bank_account_id":w.bank});
        let (usual, over, early, beyond) = (run(last, "2027-04-02"), run(last + 1, "2027-04-05"), run(last + 1, "2027-04-02"), run(last + 2, "2027-04-05"));
        let xml = async |w: &mut World, body: serde_json::Value| {
            let id = w.c.make("pay_runs", body).await;
            let v = w.c.act("pay_runs", &id, "calculate", json!({})).await;
            assert!(v["record"]["to_check"].is_null(), "{v}");
            w.c.act("pay_runs", &id, "release", json!({})).await;
            let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/runs/{id}/fps.xml")).await;
            assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&xml));
            crate::rti::assert_schema_valid(&xml, "FullPaymentSubmission-2027-v1-0.xsd");
            let ir = String::from_utf8_lossy(&xml).replace("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n", "");
            let msg = keelson::rti::govtalk_request("HMRC-PAYE-RTI-FPS", true, "U", "p", "123", "AB456", "0000", ir.trim());
            let wrong = crate::rti::rule_errors(msg.as_bytes(), "FullPaymentSubmission-2027-v1-0.xslt");
            assert!(wrong.is_empty(), "{wrong:?}");
            ir
        };
        // The last ordinary one is week 52 to HMRC, however often they are paid.
        let ordinary = xml(&mut w, usual).await;
        assert!(ordinary.contains("<WeekNo>52</WeekNo>") && !ordinary.contains("BasisNonCumulative"), "{ordinary}");
        for wrong in [early, beyond] {
            let id = w.c.make("pay_runs", wrong).await;
            assert_eq!(w.c.act_raw("pay_runs", &id, "calculate", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
            w.c.call("DELETE", &format!("/api/r/pay_runs/{id}"), None).await;
        }
        let extra = xml(&mut w, over).await;
        assert!(extra.contains(&format!("<WeekNo>{week}</WeekNo>")) && extra.contains("<TaxCode BasisNonCumulative=\"yes\">1257L</TaxCode>"), "{extra}");
        // A period's pay less a period's allowance, at 20%, with nothing brought in from earlier in the year.
        let ana = extra.split("<Employee>").find(|e| e.contains("<PayId>Ana</PayId>")).unwrap();
        let taken = ana.split("<TaxDeductedOrRefunded>").nth(1).unwrap().split('<').next().unwrap();
        assert_eq!(d(taken), d(tax), "paid {every} times a year");
    }
}

#[tokio::test]
async fn a_pay_date_in_another_period_is_pointed_out() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    w.c.make("payroll_employees", crate::rti::staff()[0].clone()).await;
    for (year, period, every, date, says) in [
        ("2026-04-06", 6, "52", "2026-05-08", "falls in period 5"),
        ("2026-04-06", 2, "12", "2026-05-01", "falls in period 1"),
        ("2025-04-06", 1, "12", "2026-05-01", "not in the tax year starting 6 Apr 2025"),
    ] {
        let run = w.c.make("pay_runs", json!({"tax_year_start":year,"period_no":period,"periods_per_year":every,"pay_date":date,"bank_account_id":w.bank})).await;
        let v = w.c.act("pay_runs", &run, "calculate", json!({})).await;
        assert!(v["record"]["to_check"].as_str().unwrap_or("").contains(says), "{says}: {v}");
    }
}

#[tokio::test]
async fn pay_after_leaving_is_taxed_and_reported_as_that() {
    let st = state().await;
    let mut w = world(&st).await;
    crate::rti::employer(&mut w).await;
    let mut who = crate::rti::staff()[0].clone();
    for (k, v) in [("code", "Mor"), ("name", "Mor Leaver"), ("tax_code", "S1257L"), ("annual_salary", "24000"), ("leave_date", "2026-05-29")] {
        who[k] = json!(v);
    }
    let e = w.c.make("payroll_employees", who).await;
    let mut paid = async |period: i32, date: &str, bonus: Option<&str>| {
        let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":period,"pay_date":date,"bank_account_id":w.bank})).await;
        w.c.act("pay_runs", &run, "calculate", json!({})).await;
        if let Some(b) = bonus {
            w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"annual_salary":"0"}))).await;
            let line = w.c.read("pay_runs", &run).await["lines"][0].clone();
            let (s, v) = w.c.call("PUT", &format!("/api/r/pay_runs/{run}"), Some(json!({"lines":[{"id":line["id"],"employee_id":line["employee_id"],"extra_pay":b}]}))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
        }
        let v = w.c.act("pay_runs", &run, "calculate", json!({})).await;
        w.c.act("pay_runs", &run, "release", json!({})).await;
        let (s, _, xml) = crate::external::get_bytes(&w.c, &format!("/api/payroll/runs/{run}/fps.xml")).await;
        let xml = String::from_utf8_lossy(&xml).to_string();
        assert_eq!(s, StatusCode::OK, "{xml}");
        crate::rti::assert_schema_valid(xml.as_bytes(), "FullPaymentSubmission-2027-v1-0.xsd");
        let msg = keelson::rti::govtalk_request("HMRC-PAYE-RTI-FPS", true, "U", "p", "123", "AB456", "0000", xml.trim_start_matches("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n").trim());
        let wrong = crate::rti::rule_errors(msg.as_bytes(), "FullPaymentSubmission-2027-v1-0.xslt");
        assert!(wrong.is_empty(), "{wrong:?}");
        let slip = w.c.report("payslips", &format!("run_id={run}")).await;
        let tax = slip.iter().find(|r| r["item"] == "Income tax, Scotland").map(|r| num(&r["amount"])).unwrap_or_default();
        (v["record"]["to_check"].as_str().unwrap_or("").to_string(), xml, tax)
    };
    // Still working, then the last pay: the usual code, and the leaving date with the second.
    let (_, april, _) = paid(1, "2026-04-30", None).await;
    assert!(!april.contains("LeavingDate"), "{april}");
    let (said, last, _) = paid(2, "2026-05-29", None).await;
    assert!(!said.contains("0T") && last.contains("<LeavingDate>2026-05-29</LeavingDate>") && !last.contains("PmtAfterLeaving") && last.contains(">1257L</TaxCode>"), "{said} {last}");
    // A bonus in June: no allowance, nothing from earlier in the year, still Scottish.
    let (said, after, tax) = paid(3, "2026-06-30", Some("300")).await;
    assert!(said.contains("Mor Leaver was reported to HMRC as leaving on 29 May 2026"), "{said}");
    assert!(after.contains("<LeavingDate>2026-05-29</LeavingDate>") && after.contains("<PmtAfterLeaving>yes</PmtAfterLeaving>"), "{after}");
    assert!(after.contains("BasisNonCumulative=\"yes\"") && after.contains("TaxRegime=\"S\"") && after.contains(">0T</TaxCode>"), "{after}");
    assert_eq!(tax, d("-57"), "300 at the starter rate of 19%");
    // Taken on again, they are an ordinary employee.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"leave_date":null,"start_date":"2026-07-01","annual_salary":"24000","starter_declaration":"A"}))).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":4,"pay_date":"2026-07-31","bank_account_id":w.bank})).await;
    let v = w.c.act("pay_runs", &run, "calculate", json!({})).await;
    assert!(v["record"]["to_check"].is_null(), "{v}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn order_lines_in_other_currencies_have_a_figure_that_can_be_added_up() {
    let st = state().await;
    let mut w = world(&st).await;
    euro(&mut w).await;
    for currency in ["GBP", "EUR", "USD"] {
        w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"currency":currency,"lines":[{"item_id":w.widget,"qty":"1","unit_price":"100"}]})).await;
    }
    let out = w.c.post("/api/designer/run", json!({"dataset":"sales_orders","columns":[{"key":"currency"},{"key":"amount"},{"key":"amount_base"}],"sorts":[{"key":"currency"}]})).await;
    let rows: Vec<(String, Option<rust_decimal::Decimal>)> = out["rows"].as_array().unwrap().iter().filter(|r| r["_style"].is_null()).map(|r| (r["c0"].as_str().unwrap().into(), (!r["c2"].is_null()).then(|| num(&r["c2"])))).collect();
    assert_eq!(rows, [("EUR".into(), Some(d("80"))), ("GBP".into(), Some(d("100"))), ("USD".into(), None)], "{out}");
}
