use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn stock(w: &mut World, sku: &str, qty: &str, cost: &str) -> String {
    let item = w.c.make("items", json!({"sku":sku,"name":sku,"type":"stock","sale_price":"10","last_cost":cost})).await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let d = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":qty,"unit_cost":cost}]})).await;
    w.c.act("stock_docs", &d, "release", json!({})).await;
    item
}

#[tokio::test]
async fn an_estimate_prices_as_worked_by_hand_and_becomes_a_quote_and_a_bom() {
    let st = state().await;
    let mut w = world(&st).await;
    let timber = w.c.make("items", json!({"sku":"TMB","name":"Timber","type":"stock","last_cost":"5"})).await;
    let chair = w.c.make("items", json!({"sku":"CHR","name":"Chair","type":"stock","sale_price":"99"})).await;
    let bench = w.c.make("work_centers", json!({"code":"B","name":"Bench","labor_rate":"40"})).await;
    // A material with no item, or labour with no work centre, is refused.
    assert_eq!(w.c.call("POST", "/api/r/mfg_estimates", Some(json!({"item_id":chair,"lines":[{"kind":"material","qty":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", "/api/r/mfg_estimates", Some(json!({"item_id":chair,"lines":[{"kind":"labour","qty":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let e = w.c.make("mfg_estimates", json!({"item_id":chair,"qty":"10","overhead_percent":"10","markup_percent":"25","lines":[
        {"kind":"material","item_id":timber,"qty":"2"},{"kind":"labour","work_center_id":bench,"description":"Build","qty":"0.5"}]})).await;
    let row = w.c.get(&format!("/api/r/mfg_estimates/{e}")).await;
    // 2 at 5 and half an hour at 40: 30 each, 300 for ten. Overhead 30. Markup 25% on 330 is 412.50, or 41.25 each.
    assert_eq!(num(&row["lines"][0]["unit_cost"]), d("5"), "the usual cost, filled in");
    assert_eq!(num(&row["lines"][1]["unit_cost"]), d("40"));
    assert_eq!(num(&row["cost_total"]), d("300"));
    assert_eq!(num(&row["overhead_total"]), d("30"));
    assert_eq!(num(&row["price_total"]), d("412.50"));
    assert_eq!(num(&row["price_each"]), d("41.25"));

    assert_eq!(w.c.act_raw("mfg_estimates", &e, "to_quote", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "no customer yet");
    w.c.call("PUT", &format!("/api/r/mfg_estimates/{e}"), Some(json!({"party_id":w.customer}))).await;
    let so = w.c.act("mfg_estimates", &e, "to_quote", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let quote = w.c.get(&format!("/api/r/sales_quotes/{so}")).await;
    assert!(quote["number"].as_str().unwrap().starts_with("Q-"));
    assert_eq!(num(&quote["subtotal"]), d("412.50"), "and the quote agrees");
    assert_eq!(w.c.act_raw("mfg_estimates", &e, "to_quote", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    assert_eq!(w.c.call("PUT", &format!("/api/r/mfg_estimates/{e}"), Some(json!({"qty":"1"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "what was quoted stays");

    let bom = w.c.act("mfg_estimates", &e, "to_bom", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let b = w.c.get(&format!("/api/r/boms/{bom}")).await;
    assert_eq!(b["lines"].as_array().unwrap().len(), 1, "materials only");
    assert_eq!(num(&b["lines"][0]["qty"]), d("2"));
    let steps = w.c.get(&format!("/api/r/routing_steps?filter.bom_id={bom}")).await;
    assert_eq!(steps["total"], json!(1));
    assert_eq!(num(&steps["rows"][0]["run_hours_per_unit"]), d("0.5"));
    assert_eq!(w.c.act_raw("mfg_estimates", &e, "to_bom", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
}

#[tokio::test]
async fn a_configured_product_needs_one_choice_per_feature_and_prices_and_builds_from_them() {
    let st = state().await;
    let mut w = world(&st).await;
    let cabinet = w.c.make("items", json!({"sku":"CAB","name":"Cabinet","type":"stock","sale_price":"100"})).await;
    let oak = w.c.make("items", json!({"sku":"OAK","name":"Oak","type":"stock"})).await;
    let hinge = w.c.make("items", json!({"sku":"HNG","name":"Hinge","type":"stock"})).await;
    let base = w.c.make("boms", json!({"code":"BASE","item_id":cabinet,"output_qty":"2","lines":[{"item_id":oak,"qty":"8"}]})).await;
    let k = w.c.make("configurators", json!({"code":"CFG","name":"Cabinet","item_id":cabinet,"base_price":"300","base_bom_id":base,"lines":[
        {"feature":"Finish","choice":"Natural","price_add":"0"},{"feature":"Finish","choice":"Dark","price_add":"25"},
        {"feature":"Doors","choice":"Single","price_add":"0"},{"feature":"Doors","choice":"Double","price_add":"60","component_id":hinge,"component_qty":"2"}]})).await;
    let opts = w.c.get(&format!("/api/configurators/{k}/options")).await;
    let id_of = |choice: &str| opts["options"].as_array().unwrap().iter().find(|o| o["choice"] == choice).unwrap()["id"].clone();
    let (dark, natural, double) = (id_of("Dark"), id_of("Natural"), id_of("Double"));
    let so = w.c.make("sales_orders", json!({"party_id":w.customer})).await;
    let go = |choices: Vec<Value>| json!({"order_id":so,"qty":"2","choices":choices});
    let url = format!("/api/configurators/{k}/build");
    // A choice for each feature: none missing, none doubled, none from elsewhere.
    assert_eq!(w.c.call("POST", &url, Some(go(vec![dark.clone()]))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", &url, Some(go(vec![dark.clone(), natural, double.clone()]))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", &url, Some(go(vec![dark.clone(), double.clone(), json!(uuid::Uuid::new_v4())]))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    let out = w.c.post(&url, go(vec![dark.clone(), double.clone()])).await;
    // 300 + 25 + 60 = 385 each, and two of them.
    assert_eq!(num(&out["unit_price"]), d("385"));
    assert_eq!(num(&out["record"]["subtotal"]), d("770"));
    assert!(out["description"].as_str().unwrap().contains("Finish: Dark") && out["description"].as_str().unwrap().contains("Doors: Double"), "{out}");
    // The parts for that one: 8 oak made 2, so 4 each, plus 2 hinges.
    let bom = w.c.get(&format!("/api/r/boms/{}", out["bom_id"].as_str().unwrap())).await;
    let lines = bom["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(num(&lines[0]["qty"]), d("4"));
    assert_eq!(num(&lines[1]["qty"]), d("2"));
    assert_eq!(out["record"]["lines"][0]["configured_bom_id"], out["bom_id"]);
    // Only onto a draft.
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    assert_eq!(w.c.call("POST", &url, Some(go(vec![dark, double]))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn machines_report_for_themselves_and_their_hours_add_up() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("machines", json!({"code":"M1","name":"Saw"})).await;
    let url = "/api/machines/events";
    let send = |state: Option<&str>, at: &str, good: &str, scrap: &str| json!({"machine":"M1","state":state,"at":at,"good_qty":good,"scrap_qty":scrap});
    for b in [
        send(Some("running"), "2026-05-03T08:00:00Z", "0", "0"),
        send(None, "2026-05-03T09:00:00Z", "100", "5"),
        send(Some("fault"), "2026-05-03T10:00:00Z", "0", "0"),
        send(Some("running"), "2026-05-03T10:30:00Z", "0", "0"),
        send(Some("idle"), "2026-05-03T12:00:00Z", "0", "0"),
    ] {
        assert_eq!(w.c.call("POST", url, Some(b.clone())).await.0, StatusCode::OK, "{b}");
    }
    // Refused: an unknown machine, an unknown state, a message saying nothing, time travel.
    assert_eq!(w.c.call("POST", url, Some(json!({"machine":"NOPE","state":"running"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", url, Some(json!({"machine":"M1","state":"exploded"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", url, Some(json!({"machine":"M1"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", url, Some(send(Some("running"), "2099-01-01T00:00:00Z", "0", "0"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let r = w.c.get("/api/reports/machine_utilisation?from=2026-05-03&to=2026-05-03").await;
    let row = &r["rows"][0];
    // Running 8-10 and 10:30-12 is 3.5. At fault half an hour. Idle from noon to midnight is 12. 3.5 of 4 is 87.5%. 100 of 105 is 95.24%.
    assert_eq!(num(&row["running"]), d("3.5"), "{r}");
    assert_eq!(num(&row["fault"]), d("0.5"));
    assert_eq!(num(&row["idle"]), d("12"));
    assert_eq!(num(&row["availability"]), d("87.5"));
    assert_eq!(num(&row["good"]), d("100"));
    assert_eq!(num(&row["yield"]), d("95.24"));
    // The next day, still idle all day, with nothing made.
    let r = w.c.get("/api/reports/machine_utilisation?from=2026-05-04&to=2026-05-04").await;
    assert_eq!(num(&r["rows"][0]["idle"]), d("24"), "{r}");
    assert!(r["rows"][0]["yield"].is_null());
    // A role without manufacturing can't send them.
    let role = w.c.make("roles", json!({"name":"Nope","perms":["ar.*"]})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(&st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"N","password":"correct-horse-battery"})).await;
    assert_eq!(t.call("POST", url, Some(send(Some("running"), "2026-05-05T08:00:00Z", "0", "0"))).await.0, StatusCode::FORBIDDEN);
}

async fn till(w: &mut World) -> (String, String) {
    let drawer_gl = w.c.lookup_id("accounts", "1010").await;
    let drawer = w.c.make("bank_accounts", json!({"code":"DRW","name":"Drawer","account_id":drawer_gl,"currency":"GBP"})).await;
    let walk_in = w.c.make("customers", json!({"code":"WLK","name":"Walk in"})).await;
    let reg = w.c.make("pos_registers", json!({"code":"T1","name":"Till one","cash_account_id":drawer,"card_account_id":w.bank,"warehouse_id":w.wh,"customer_id":walk_in})).await;
    (reg, drawer)
}

async fn gl(w: &mut World, code: &str) -> rust_decimal::Decimal {
    let tb = w.c.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or(d("0"))
}

#[tokio::test]
async fn a_till_sale_moves_stock_and_money_and_the_drawer_is_counted() {
    let st = state().await;
    let mut w = world(&st).await;
    let (reg, _) = till(&mut w).await;
    let item = stock(&mut w, "TILL1", "10", "4").await;
    let session = w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"50"})).await;
    let (s, _) = w.c.call("POST", "/api/r/pos_sessions", Some(json!({"register_id":reg}))).await;
    assert_ne!(s, StatusCode::OK, "one open session per till");
    let sale = |cash: &str, card: &str, qty: &str| json!({"session_id":session,"lines":[{"item_id":item,"qty":qty}],"cash":cash,"card":card});
    let preview = {
        let mut b = sale("0", "0", "2");
        b["preview"] = json!(true);
        b
    };
    let tiny = w.c.post("/api/pos/sale", preview).await;
    assert_eq!(num(&tiny["total"]), d("20"), "2 at 10, untaxed: {tiny}");
    assert_eq!(gl(&mut w, "1010").await, d("0"), "a preview leaves nothing behind");
    assert_eq!(w.c.get("/api/r/ar_invoices?limit=100").await["total"], json!(0));
    assert_eq!(num(&w.c.get(&format!("/api/pos/registers/{reg}")).await["takings"]), d("0"));

    // Short, or a card over the total: refused, and nothing happens.
    assert_eq!(w.c.call("POST", "/api/pos/sale", Some(sale("10", "5", "2"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", "/api/pos/sale", Some(sale("0", "25", "2"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.get("/api/r/ar_invoices?limit=100").await["total"], json!(0));
    // More than is in stock.
    assert_eq!(w.c.call("POST", "/api/pos/sale", Some(sale("1000", "0", "999"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // 20 owed, 50 cash handed over: 30 change, 20 in the till.
    let done = w.c.post("/api/pos/sale", sale("50", "0", "2")).await;
    assert_eq!(num(&done["change"]), d("30"));
    let inv = w.c.get(&format!("/api/r/ar_invoices/{}", done["invoice_id"].as_str().unwrap())).await;
    assert_eq!(inv["status"], "released");
    assert_eq!(num(&inv["open_balance"]), d("0"), "paid in full");
    assert_eq!(gl(&mut w, "1010").await, d("20"));
    // Split: 5 card, 15 cash.
    let bank_before = gl(&mut w, "1000").await;
    let split = w.c.post("/api/pos/sale", sale("15", "5", "2")).await;
    assert_eq!(num(&split["change"]), d("0"));
    assert_eq!(gl(&mut w, "1010").await, d("35"));
    assert_eq!(gl(&mut w, "1000").await - bank_before, d("5"));
    let stock_left = w.c.get("/api/reports/stock_valuation").await;
    let row = stock_left["rows"].as_array().unwrap().iter().find(|r| r["sku"] == "TILL1").unwrap().clone();
    assert_eq!(num(&row["qty"]), d("6"));
    assert_eq!(num(&row["value"]), d("24"), "6 at 4");
    assert_books_balance(&mut w.c).await;

    // Should be 50 float + 20 + 15 = 85. Counted 83: 2 short, out of the till, to over and short.
    let state = w.c.get(&format!("/api/pos/registers/{reg}")).await;
    assert_eq!(num(&state["expected_cash"]), d("85"));
    assert_eq!(num(&state["takings"]), d("40"));
    assert_eq!(w.c.act_raw("pos_sessions", &session, "close", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a count is needed");
    w.c.act("pos_sessions", &session, "close", json!({"counted":"83"})).await;
    let closed = w.c.get(&format!("/api/r/pos_sessions/{session}")).await;
    assert_eq!(num(&closed["difference"]), d("-2"));
    assert_eq!(gl(&mut w, "6950").await, d("2"));
    assert_eq!(gl(&mut w, "1010").await, d("33"));
    assert_books_balance(&mut w.c).await;
    // Closed: no more sales or second close, and it can open again.
    assert_eq!(w.c.call("POST", "/api/pos/sale", Some(sale("50", "0", "1"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("pos_sessions", &session, "close", json!({"counted":"83"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"33"})).await;
    let later = w.c.get(&format!("/api/pos/registers/{reg}")).await;
    assert_eq!(num(&later["expected_cash"]), d("33"));
}

#[tokio::test]
async fn a_counted_drawer_that_is_right_or_over_books_what_it_should() {
    let st = state().await;
    let mut w = world(&st).await;
    let (reg, _) = till(&mut w).await;
    let s = w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"10"})).await;
    w.c.act("pos_sessions", &s, "close", json!({"counted":"10"})).await;
    assert!(w.c.get(&format!("/api/r/pos_sessions/{s}")).await["cash_txn_id"].is_null(), "nothing to book");
    assert_eq!(gl(&mut w, "6950").await, d("0"));
    let s = w.c.make("pos_sessions", json!({"register_id":reg,"opening_float":"10"})).await;
    w.c.act("pos_sessions", &s, "close", json!({"counted":"11.50"})).await;
    assert_eq!(gl(&mut w, "6950").await, d("-1.50"), "over is a credit");
    assert_eq!(gl(&mut w, "1010").await, d("1.50"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_days_visits_are_put_in_a_sensible_order_for_each_technician() {
    let st = state().await;
    let mut w = world(&st).await;
    let tech = w.c.make("employees", json!({"code":"T1","name":"Tech"})).await;
    let other = w.c.make("employees", json!({"code":"T2","name":"Other"})).await;
    let place = |code: &str, lat: Option<&str>, lng: Option<&str>| json!({"code":code,"name":code,"latitude":lat,"longitude":lng});
    let (a, b, c, e) = (place("A", Some("51.5"), Some("0")), place("B", Some("51.5"), Some("5")), place("C", Some("51.5"), Some("1")), place("E", None, None));
    let mut stops = vec![];
    for (i, body) in [a, b, c, e].into_iter().enumerate() {
        let cust = w.c.make("customers", body).await;
        let so = w.c.make("service_orders", json!({"party_id":cust,"description":"Visit"})).await;
        let hour = 8 + i;
        let appt = w.c.make("service_appointments", json!({"order_id":so,"employee_id":tech,"starts_at":format!("2026-09-01T{hour:02}:00:00Z"),"ends_at":format!("2026-09-01T{hour:02}:30:00Z")})).await;
        stops.push(appt);
    }
    let so = w.c.make("service_orders", json!({"party_id":w.customer,"description":"Elsewhere"})).await;
    let lone = w.c.make("service_appointments", json!({"order_id":so,"employee_id":other,"starts_at":"2026-09-01T09:00:00Z","ends_at":"2026-09-01T10:00:00Z"})).await;
    let next_day = w.c.make("service_appointments", json!({"order_id":so,"employee_id":tech,"starts_at":"2026-09-02T09:00:00Z","ends_at":"2026-09-02T10:00:00Z"})).await;
    let said = w.c.post("/api/r/service_appointments/actions/plan_routes", json!({"date":"2026-09-01"})).await;
    assert!(said.to_string().contains("5 visits"), "{said}");
    let stop = |v: &Value| v["route_stop"].as_i64().unwrap();
    let get = |id: &String| format!("/api/r/service_appointments/{id}");
    assert_eq!(stop(&w.c.get(&get(&stops[0])).await), 1, "starts at the first");
    assert_eq!(stop(&w.c.get(&get(&stops[2])).await), 2, "C is nearer than B, though B was booked first");
    assert_eq!(stop(&w.c.get(&get(&stops[1])).await), 3);
    assert_eq!(stop(&w.c.get(&get(&stops[3])).await), 4, "no location, so last");
    assert_eq!(stop(&w.c.get(&get(&lone)).await), 1, "a route for each technician");
    assert!(w.c.get(&get(&next_day)).await["route_stop"].is_null(), "only that day");
    // One degree of longitude at 51.5 north: 111.19 x cos(51.5) = 69.2 km.
    let km = num(&w.c.get(&get(&stops[2])).await["route_km"]);
    assert!(km > d("68.9") && km < d("69.5"), "{km}");
}
