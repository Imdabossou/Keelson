use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn item(w: &mut World, sku: &str) -> String {
    w.c.make("items", json!({"sku":sku,"name":format!("Item {sku}"),"type":"stock","sale_price":"10"})).await
}

async fn sell(w: &mut World, item: &str, qty: &str, invoice: bool) {
    let (p, wh) = (w.customer.clone(), w.wh.clone());
    let o = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"lines":[{"item_id":item,"qty":qty,"unit_price":"10"}]})).await;
    w.c.act("sales_orders", &o, "confirm", json!({})).await;
    let s = w.c.act("sales_orders", &o, "create_shipment", json!({})).await;
    let sid = s["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sid, "release", json!({})).await;
    if invoice {
        let i = w.c.act("sales_orders", &o, "create_invoice", json!({})).await;
        let iid = i["redirect"]["id"].as_str().unwrap().to_string();
        w.c.act("ar_invoices", &iid, "release", json!({})).await;
    }
}

fn row<'a>(rows: &'a [Value], sku: &str) -> &'a Value {
    rows.iter().find(|r| r["sku"] == sku).unwrap_or_else(|| panic!("{sku}: {rows:?}"))
}

const YEAR: &str = "from=2026-01-01&to=2026-12-31";

#[tokio::test]
async fn abc_and_turnover_follow_the_cost_of_what_went_out() {
    let st = state().await;
    let mut w = world(&st).await;
    let (a, b, c) = (item(&mut w, "A").await, item(&mut w, "B").await, item(&mut w, "C").await);
    let e = item(&mut w, "E").await;
    w.stock_in(&a, "200", "8").await;
    w.stock_in(&b, "15", "10").await;
    w.stock_in(&c, "5", "10").await;
    w.stock_in(&e, "5", "1000").await;
    sell(&mut w, &a, "100", false).await;
    sell(&mut w, &b, "15", false).await;
    sell(&mut w, &c, "5", false).await;
    // 800, 150, 50 of 1,000. A correction or a move isn't use, however big.
    let wh = w.wh.clone();
    let adj = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":wh,"date":chrono::Local::now().date_naive(),"lines":[{"item_id":e,"qty":"5"}]})).await;
    w.c.act("stock_docs", &adj, "release", json!({})).await;
    let rows = w.c.report("abc_analysis", YEAR).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!((row(&rows, "A")["class"].as_str().unwrap(), num(&row(&rows, "A")["used"]), num(&row(&rows, "A")["share"])), ("A", d("800"), d("80")));
    assert_eq!(row(&rows, "B")["class"], "B", "{rows:?}");
    assert_eq!(row(&rows, "C")["class"], "C");
    assert_eq!(num(&row(&rows, "C")["running"]), d("100"));
    let turns = w.c.report("stock_turnover", YEAR).await;
    let t = row(&turns, "A");
    // 800 held on average 400 (0 to 800): 2 turns, 183 days of a 365 day year.
    assert_eq!((num(&t["opening"]), num(&t["closing"]), num(&t["used"]), num(&t["turns"]), num(&t["days_cover"])), (d("0"), d("800"), d("800"), d("2"), d("183")), "{t}");
    assert_books_balance(&mut w.c).await;
    // Another company's stock isn't in it.
    let mut other = world(&st).await;
    assert_eq!(other.c.report("abc_analysis", YEAR).await.len(), 0);
}

#[tokio::test]
async fn stock_on_a_past_date_is_added_up_by_the_date_things_happened() {
    let st = state().await;
    let mut w = world(&st).await;
    let x = item(&mut w, "X").await;
    let wh = w.wh.clone();
    let receive = |date: &str, qty: &str| json!({"type":"receipt","warehouse_id":wh,"date":date,"lines":[{"item_id":x,"qty":qty,"unit_cost":"3"}]});
    let d1 = w.c.make("stock_docs", receive("2026-03-10", "5")).await;
    w.c.act("stock_docs", &d1, "release", json!({})).await;
    let d2 = w.c.make("stock_docs", receive("2026-06-10", "7")).await;
    w.c.act("stock_docs", &d2, "release", json!({})).await;
    // Entered last, dated in between.
    let d3 = w.c.make("stock_docs", receive("2026-04-10", "2")).await;
    w.c.act("stock_docs", &d3, "release", json!({})).await;
    let on = |rows: Vec<Value>| rows.iter().find(|r| r["sku"] == "X").map(|r| (num(&r["qty"]), num(&r["value"])));
    assert_eq!(on(w.c.report("stock_on_date", "as_of=2026-03-09").await), None);
    assert_eq!(on(w.c.report("stock_on_date", "as_of=2026-03-10").await), Some((d("5"), d("15"))));
    assert_eq!(on(w.c.report("stock_on_date", "as_of=2026-05-01").await), Some((d("7"), d("21"))));
    assert_eq!(on(w.c.report("stock_on_date", "as_of=2026-12-31").await), Some((d("14"), d("42"))));
    let widget = w.widget.clone();
    w.stock_in(&widget, "3", "7").await;
    let total = |rows: &Vec<Value>| rows.iter().map(|r| num(&r["value"])).sum::<rust_decimal::Decimal>();
    let now = chrono::Local::now().date_naive();
    assert_eq!(total(&w.c.report("stock_on_date", &format!("as_of={now}")).await), total(&w.c.report("stock_valuation", "").await), "today's figure agrees with the valuation");
}

#[tokio::test]
async fn stock_not_moving_leaves_out_what_is_new_or_selling() {
    let st = state().await;
    let mut w = world(&st).await;
    let (old, fresh, selling, gone) = (item(&mut w, "OLD").await, item(&mut w, "NEW").await, item(&mut w, "SELL").await, item(&mut w, "GONE").await);
    let wh = w.wh.clone();
    for (i, q) in [(&old, "4"), (&selling, "9"), (&gone, "1")] {
        let doc = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":wh,"date":"2026-01-05","lines":[{"item_id":i,"qty":q,"unit_cost":"3"}]})).await;
        w.c.act("stock_docs", &doc, "release", json!({})).await;
    }
    // Some went out, but long ago, so it counts as not moving.
    let once = item(&mut w, "ONCE").await;
    let got = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":wh,"date":"2026-01-05","lines":[{"item_id":once,"qty":"3","unit_cost":"3"}]})).await;
    w.c.act("stock_docs", &got, "release", json!({})).await;
    let out = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":wh,"date":"2026-01-06","lines":[{"item_id":once,"qty":"1"}]})).await;
    w.c.act("stock_docs", &out, "release", json!({})).await;
    w.stock_in(&fresh, "4", "3").await;
    sell(&mut w, &selling, "1", false).await;
    sell(&mut w, &gone, "1", false).await;
    let rows = w.c.report("dead_stock", "days=180").await;
    let skus: Vec<&str> = rows.iter().map(|r| r["sku"].as_str().unwrap()).collect();
    assert_eq!(skus, ["OLD", "ONCE"], "{rows:?}");
    assert_eq!(num(&rows[0]["value"]), d("12"));
    assert!(rows[0]["last_out"].is_null());
    assert_eq!(rows[1]["last_out"], "2026-01-06");
    assert_eq!(w.c.report("dead_stock", "days=100000").await.len(), w.c.report("dead_stock", "days=180").await.len(), "an absurd period falls back");
}

#[tokio::test]
async fn margin_salespeople_and_vendors_add_up() {
    let st = state().await;
    let mut w = world(&st).await;
    let a = item(&mut w, "M").await;
    w.stock_in(&a, "50", "8").await;
    sell(&mut w, &a, "20", true).await;
    let rows = w.c.report("margin_by_item", YEAR).await;
    let m = row(&rows, "M");
    assert_eq!((num(&m["net"]), num(&m["cost"]), num(&m["margin"]), num(&m["margin_percent"])), (d("200"), d("160"), d("40"), d("20")), "{m}");
    let rep = w.c.make("employees", json!({"code":"R","name":"Rita"})).await;
    let (p, svc, v) = (w.customer.clone(), w.service.clone(), w.vendor.clone());
    let std = w.c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    let inv = w.c.make("ar_invoices", json!({"party_id":p,"salesperson_id":rep,"lines":[{"item_id":svc,"description":"X","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let cn = w.c.make("ar_invoices", json!({"party_id":p,"doc_type":"credit","salesperson_id":rep,"lines":[{"item_id":svc,"description":"X","qty":"1","unit_price":"30","tax_code_id":std}]})).await;
    w.c.act("ar_invoices", &cn, "release", json!({})).await;
    let people = w.c.report("sales_by_salesperson", YEAR).await;
    let rita = people.iter().find(|r| r["name"] == "Rita").unwrap();
    assert_eq!(num(&rita["net"]), d("70"), "VAT left out, credit taken off: {people:?}");
    let bill = w.c.make("ap_bills", json!({"party_id":v,"lines":[{"description":"X","qty":"1","unit_price":"100","tax_code_id":std}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let draft = w.c.make("ap_bills", json!({"party_id":v,"lines":[{"description":"X","qty":"1","unit_price":"999"}]})).await;
    let vendors = w.c.report("purchases_by_vendor", YEAR).await;
    assert_eq!(vendors.len(), 1, "{vendors:?}");
    assert_eq!((num(&vendors[0]["bills"]), num(&vendors[0]["net"])), (d("1"), d("100")), "a draft doesn't count");
    w.c.call("DELETE", &format!("/api/r/ap_bills/{draft}"), None).await;
    assert_books_balance(&mut w.c).await;
}

async fn buyer(st: &keelson::AppState, w: &mut World, customer: &str) -> Client {
    let inv = w.c.post("/api/admin/portal-invite", json!({"customer_id":customer,"email":format!("{}@customer.example", uuid::Uuid::new_v4())})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    t
}

async fn shop(w: &mut World) -> (String, String) {
    let on = w.c.make("items", json!({"sku":"ON","name":"On sale","type":"service","sale_price":"10","portal_visible":true})).await;
    let off = w.c.make("items", json!({"sku":"OFF","name":"In-house","type":"service","sale_price":"5"})).await;
    (on, off)
}

#[tokio::test]
async fn customers_order_only_what_is_offered_at_the_companys_price() {
    let st = state().await;
    let mut w = world(&st).await;
    let (on, off) = shop(&mut w).await;
    let customer = w.customer.clone();
    let mut b = buyer(&st, &mut w, &customer).await;
    let cat = b.get("/api/portal/catalogue").await;
    assert_eq!(cat["items"].as_array().unwrap().len(), 1, "{cat}");
    let text = cat.to_string();
    assert!(!text.contains("last_cost") && !text.contains("In-house"), "{text}");
    // Their price comes from their price list, and what the browser claims is ignored.
    let list = w.c.make("price_lists", json!({"code":"T","name":"Trade","lines":[{"item_id":on,"min_qty":"0","price":"7"}]})).await;
    let mut rec = w.c.read("customers", &customer).await;
    rec["price_list_id"] = json!(list);
    w.c.call("PUT", &format!("/api/r/customers/{customer}"), Some(rec)).await;
    let order = json!({"lines":[{"item_id":on,"qty":"3","unit_price":"0.01"}],"unit_price":"0.01","total":"0.01","reference":"PO-1","party_id":"00000000-0000-0000-0000-000000000000"});
    let before = w.c.get("/api/r/sales_orders").await["rows"].as_array().unwrap().len();
    let p = b.post("/api/portal/orders/preview", order.clone()).await;
    assert_eq!(num(&p["lines"][0]["unit_price"]), d("7"), "{p}");
    assert_eq!(num(&p["subtotal"]), d("21"));
    assert!(p["number"].is_null());
    assert_eq!(w.c.get("/api/r/sales_orders").await["rows"].as_array().unwrap().len(), before, "checking prices places nothing");
    let placed = b.post("/api/portal/orders", order).await;
    assert_eq!(placed["number"], "SO-000001", "and used up no number: {placed}");
    assert_eq!(placed["status"], "draft", "staff confirm it unless told otherwise");
    let rows = w.c.get("/api/r/sales_orders").await;
    let o = &rows["rows"][0];
    assert_eq!(o["party_id"], customer.as_str());
    assert_eq!(o["reference"], "PO-1");
    let mine = b.get("/api/portal/summary").await;
    assert_eq!(mine["orders"].as_array().unwrap().len(), 1, "they can see what they asked for: {mine}");
    assert_eq!(mine["orders"][0]["number"], "SO-000001");
    // A draft staff are working on, that they didn't place, stays out of it.
    let inhouse = w.c.make("sales_orders", json!({"party_id":customer,"lines":[{"item_id":on,"qty":"1"}]})).await;
    assert_eq!(b.get("/api/portal/summary").await["orders"].as_array().unwrap().len(), 1);
    w.c.call("DELETE", &format!("/api/r/sales_orders/{inhouse}"), None).await;
    // Things they can't do.
    for bad in [json!({"lines":[]}), json!({"lines":[{"item_id":off,"qty":"1"}]}), json!({"lines":[{"item_id":on,"qty":"0"}]}), json!({"lines":[{"item_id":on,"qty":"-5"}]}), json!({"lines":[{"item_id":on,"qty":"1"}],"ship_to_id":uuid::Uuid::new_v4()})] {
        let (s, m) = b.call("POST", "/api/portal/orders", Some(bad.clone())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {m}");
    }
    // Someone else's delivery address isn't theirs.
    let other = w.c.make("customers", json!({"code":"ZZ","name":"Other"})).await;
    let site = w.c.make("customer_sites", json!({"party_id":other,"code":"H","name":"Theirs"})).await;
    let (s, _) = b.call("POST", "/api/portal/orders", Some(json!({"lines":[{"item_id":on,"qty":"1"}],"ship_to_id":site}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Staff aren't customers.
    assert_eq!(w.c.call("POST", "/api/portal/orders", Some(json!({"lines":[{"item_id":on,"qty":"1"}]}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(anon(&st).call("GET", "/api/portal/catalogue", None).await.0, StatusCode::UNAUTHORIZED);
    // And another company's items aren't there.
    let mut w2 = world(&st).await;
    let c2 = w2.customer.clone();
    let mut b2 = buyer(&st, &mut w2, &c2).await;
    assert_eq!(b2.get("/api/portal/catalogue").await["items"].as_array().unwrap().len(), 0);
    assert_eq!(b2.call("POST", "/api/portal/orders", Some(json!({"lines":[{"item_id":on,"qty":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn online_orders_can_go_straight_through_unless_something_should_stop_them() {
    let st = state().await;
    let mut w = world(&st).await;
    let (on, _) = shop(&mut w).await;
    let customer = w.customer.clone();
    let mut b = buyer(&st, &mut w, &customer).await;
    w.c.post("/api/admin/company", json!({"portal_auto_confirm":true})).await;
    let order = json!({"lines":[{"item_id":on,"qty":"1"}]});
    assert_eq!(b.post("/api/portal/orders", order.clone()).await["status"], "open");
    // Coming in by this route still prints the pick list at the warehouse.
    let (agent_key, printer) = {
        let m = w.c.post("/api/r/print_agents/actions/add", json!({"name":"Bay"})).await;
        let id = w.c.get("/api/r/print_agents").await["rows"][0]["id"].as_str().unwrap().to_string();
        (m, w.c.make("printers", json!({"name":"P","agent_id":id,"device_name":"p"})).await)
    };
    assert!(agent_key.to_string().contains("kpa_"));
    w.c.make("print_rules", json!({"print_when":"order_pick_list","printer_id":printer})).await;
    assert_eq!(b.post("/api/portal/orders", order.clone()).await["status"], "open");
    assert_eq!(w.c.get("/api/r/print_jobs").await["rows"].as_array().unwrap().len(), 1);
    // Over their credit limit: it arrives, and waits for someone.
    let mut rec = w.c.read("customers", &customer).await;
    rec["credit_limit"] = json!("1");
    w.c.call("PUT", &format!("/api/r/customers/{customer}"), Some(rec)).await;
    let held = b.post("/api/portal/orders", order.clone()).await;
    assert_eq!(held["status"], "draft", "{held}");
    assert!(held["number"].is_string());
    // Same if orders need signing off.
    let mut rec = w.c.read("customers", &customer).await;
    rec["credit_limit"] = Value::Null;
    w.c.call("PUT", &format!("/api/r/customers/{customer}"), Some(rec)).await;
    let role = w.c.get("/api/r/roles?limit=1").await["rows"][0]["id"].clone();
    w.c.make("approval_rules", json!({"resource":"sales_orders","min_amount":"0","role_id":role})).await;
    assert_eq!(b.post("/api/portal/orders", order).await["status"], "draft");
    assert_books_balance(&mut w.c).await;
}
