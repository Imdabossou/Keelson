use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

struct Shop {
    top: String,
    sub: String,
    a: String,
    b: String,
    bom: String,
    sub_bom: String,
    wc: String,
}

/// A chair (top): 2 frames and 4 screws. A frame: 3 lengths of wood. Wood at 5, screws at 1.
async fn shop(w: &mut World) -> Shop {
    let top = w.c.make("items", json!({"sku":"CHAIR","name":"Chair","type":"stock"})).await;
    let sub = w.c.make("items", json!({"sku":"FRAME","name":"Frame","type":"stock"})).await;
    let a = w.c.make("items", json!({"sku":"WOOD","name":"Wood","type":"stock"})).await;
    let b = w.c.make("items", json!({"sku":"SCREW","name":"Screw","type":"stock"})).await;
    w.stock_in(&a, "100", "5").await;
    w.stock_in(&b, "100", "1").await;
    let wc = w.c.make("work_centers", json!({"code":"WC","name":"Bench","labor_rate":"20","overhead_rate":"10","hours_per_day":"8"})).await;
    let sub_bom = w.c.make("boms", json!({"code":"B-FRAME","item_id":sub,"output_qty":"1","lines":[{"item_id":a,"qty":"3"}]})).await;
    let bom = w.c.make("boms", json!({"code":"B-CHAIR","item_id":top,"output_qty":"2","lines":[{"item_id":sub,"qty":"4"},{"item_id":b,"qty":"8"}]})).await;
    Shop { top, sub, a, b, bom, sub_bom, wc }
}

fn sku<'a>(rows: &'a [Value], s: &str) -> &'a Value {
    rows.iter().find(|r| r["sku"] == s).unwrap_or_else(|| panic!("{s}: {rows:?}"))
}

#[tokio::test]
async fn the_cost_to_make_goes_all_the_way_down() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = shop(&mut w).await;
    // Half an hour's setup on a batch of 2, and 1.5 hours each: 1.75 hours at 20 and 10.
    w.c.make("routing_steps", json!({"bom_id":s.bom,"seq":10,"work_center_id":s.wc,"setup_hours":"0.5","run_hours_per_unit":"1.5"})).await;
    let rows = w.c.report("bom_costs", "").await;
    // Frame: 3 x 5. Chair: 2 frames (30) and 4 screws (4).
    assert_eq!(num(&sku(&rows, "FRAME")["unit_cost"]), d("15"), "{rows:?}");
    let chair = sku(&rows, "CHAIR");
    assert_eq!((num(&chair["material"]), num(&chair["labour"]), num(&chair["overhead"]), num(&chair["unit_cost"])), (d("34"), d("35"), d("17.5"), d("86.5")), "{chair}");
    // A bill that contains itself stops rather than running for ever.
    w.c.make("boms", json!({"code":"B-LOOP","item_id":s.a,"output_qty":"1","lines":[{"item_id":s.top,"qty":"1"}]})).await;
    let looped = w.c.report("bom_costs", "").await;
    assert_eq!(looped.len(), 3);
    assert!(num(&sku(&looped, "CHAIR")["unit_cost"]) > d("0"));
}

#[tokio::test]
async fn where_used_finds_every_level() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = shop(&mut w).await;
    let rows = w.c.report("where_used", &format!("item_id={}", s.a)).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((num(&sku(&rows, "FRAME")["each"]), num(&sku(&rows, "FRAME")["level"])), (d("3"), d("1")));
    assert_eq!((num(&sku(&rows, "CHAIR")["each"]), num(&sku(&rows, "CHAIR")["level"])), (d("6"), d("2")), "2 frames of 3");
    assert_eq!(w.c.report("where_used", &format!("item_id={}", s.b)).await.len(), 1);
    assert_eq!(w.c.report("where_used", &format!("item_id={}", s.top)).await.len(), 0);
    // A bill that ends up inside itself still gives an answer.
    w.c.make("boms", json!({"code":"B-LOOP","item_id":s.a,"output_qty":"1","lines":[{"item_id":s.top,"qty":"1"}]})).await;
    assert!(w.c.report("where_used", &format!("item_id={}", s.a)).await.len() >= 2);
    let _ = (&s.sub, &s.sub_bom);
}

/// What is forecast for sale: the top level of the schedule.
async fn schedule(w: &mut World, from: &str, months: u32) -> Vec<Value> {
    every_level(w, from, months).await.into_iter().filter(|r| r["level"] == 0).collect()
}

async fn every_level(w: &mut World, from: &str, months: u32) -> Vec<Value> {
    w.c.report("master_schedule", &format!("from={from}&months={months}")).await
}

fn months_of(rows: &[Value], s: &str, key: &str) -> Vec<rust_decimal::Decimal> {
    rows.iter().filter(|r| r["sku"] == s).map(|r| num(&r[key])).collect()
}

#[tokio::test]
async fn the_master_schedule_uses_orders_against_the_forecast_and_plans_what_is_short() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = shop(&mut w).await;
    let (p, wh) = (w.customer.clone(), w.wh.clone());
    let (y, m1, m2) = ("2026", "12", "2027-01-01");
    w.stock_in(&s.top, "10", "50").await;
    w.c.make("demand_forecasts", json!({"item_id":s.top,"month":format!("{y}-{m1}-01"),"qty":"30"})).await;
    w.c.make("demand_forecasts", json!({"item_id":s.top,"month":m2,"qty":"20"})).await;
    let (st2, _) = w.c.call("POST", "/api/r/demand_forecasts", Some(json!({"item_id":s.top,"month":"2027-02-15","qty":"1"}))).await;
    assert_ne!(st2, StatusCode::OK, "a forecast is for a whole month");
    let rows = schedule(&mut w, "2026-12-05", 3).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    // 30 wanted, 10 in stock, 20 to make.
    assert_eq!((num(&rows[0]["opening"]), num(&rows[0]["forecast"]), num(&rows[0]["planned"]), num(&rows[0]["closing"])), (d("10"), d("30"), d("20"), d("0")), "{rows:?}");
    assert_eq!(rows[0]["how"], "Make");
    assert_eq!(num(&rows[1]["planned"]), d("20"));
    assert_eq!(num(&rows[2]["planned"]), d("0"));
    // The need passes down. Twenty chairs a month take forty frames and eighty screws; forty frames take 120 of wood.
    let all = every_level(&mut w, "2026-12-05", 3).await;
    assert_eq!(all.len(), 12, "chair, frame, screw and wood, three months each: {all:?}");
    assert_eq!((months_of(&all, "FRAME", "dependent"), months_of(&all, "FRAME", "planned")), (vec![d("40"), d("40"), d("0")], vec![d("40"), d("40"), d("0")]));
    assert_eq!(sku(&all, "FRAME")["how"], "Make");
    // A hundred screws on the shelf cover December and twenty of January.
    assert_eq!((months_of(&all, "SCREW", "planned"), months_of(&all, "SCREW", "closing")), (vec![d("0"), d("60"), d("0")], vec![d("20"), d("0"), d("0")]));
    // Wood is two levels down: a hundred on the shelf, 120 wanted each month.
    assert_eq!((sku(&all, "WOOD")["level"].clone(), months_of(&all, "WOOD", "dependent"), months_of(&all, "WOOD", "planned")), (json!(2), vec![d("120"), d("120"), d("0")], vec![d("20"), d("120"), d("0")]));
    assert_eq!((sku(&all, "WOOD")["how"].clone(), sku(&all, "WOOD")["order_by"].clone()), (json!("Buy"), Value::Null), "no lead time on file yet");
    // With three weeks from the vendor, December's wood should have been ordered on 10 November.
    w.c.make("vendor_items", json!({"party_id":w.vendor,"item_id":s.a,"lead_days":21})).await;
    assert_eq!(sku(&every_level(&mut w, "2026-12-05", 3).await, "WOOD")["order_by"], "2026-11-10");
    // An order inside the forecast uses it up: demand stays 30. One above it raises demand to the order.
    let so = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"date":"2026-12-10","lines":[{"item_id":s.top,"qty":"25","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let rows = schedule(&mut w, "2026-12-05", 3).await;
    assert_eq!((num(&rows[0]["orders"]), num(&rows[0]["planned"])), (d("25"), d("20")), "it doesn't add to the forecast");
    let so2 = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"date":"2026-12-11","lines":[{"item_id":s.top,"qty":"15","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so2, "confirm", json!({})).await;
    let rows = schedule(&mut w, "2026-12-05", 3).await;
    assert_eq!((num(&rows[0]["orders"]), num(&rows[0]["planned"])), (d("40"), d("30")));
    // An overdue order lands in the first month.
    let so3 = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"date":"2026-11-01","lines":[{"item_id":s.top,"qty":"5","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so3, "confirm", json!({})).await;
    assert_eq!(num(&schedule(&mut w, "2026-12-05", 3).await[0]["orders"]), d("45"));
    // Planning from it makes draft orders, and running it again adds none.
    let r = w.c.post("/api/r/production_orders/actions/plan_from_schedule", json!({"from":"2026-12-05","months":"3","warehouse_id":wh})).await;
    assert!(r.to_string().contains("Created 4"), "two months of chairs and the frames for each: {r}");
    let list = w.c.get("/api/r/production_orders?limit=10").await;
    assert_eq!(list["total"], json!(4));
    // 35 chairs in December take 70 frames, and January's 20 take 40.
    let frames: Vec<rust_decimal::Decimal> = { let mut f: Vec<_> = list["rows"].as_array().unwrap().iter().filter(|o| o["bom_id"] == json!(s.sub_bom)).map(|o| num(&o["qty"])).collect(); f.sort(); f };
    assert_eq!(frames, vec![d("40"), d("70")]);
    let r = w.c.post("/api/r/production_orders/actions/plan_from_schedule", json!({"from":"2026-12-05","months":"3","warehouse_id":wh})).await;
    assert!(r.to_string().contains("Created 0"), "{r}");
    let rows = schedule(&mut w, "2026-12-05", 3).await;
    assert_eq!((num(&rows[0]["supply"]), num(&rows[0]["planned"]), num(&rows[1]["planned"])), (d("35"), d("0"), d("0")), "{rows:?}");
    // A cancelled order isn't coming, so the need comes back.
    let first = w.c.get("/api/r/production_orders?limit=10").await["rows"].as_array().unwrap().iter().find(|o| o["date"] == "2026-12-01" && o["bom_id"] == json!(s.bom)).unwrap()["id"].as_str().unwrap().to_string();
    w.c.act("production_orders", &first, "cancel", json!({})).await;
    assert_eq!(num(&schedule(&mut w, "2026-12-05", 3).await[0]["planned"]), d("35"));
    // Something with no bill gets bought instead, and no order is made.
    let bought = w.c.make("items", json!({"sku":"BUY","name":"Bought in","type":"stock"})).await;
    w.c.make("demand_forecasts", json!({"item_id":bought,"month":"2026-12-01","qty":"5"})).await;
    assert_eq!(sku(&schedule(&mut w, "2026-12-05", 1).await, "BUY")["how"], "Buy");
    let r = w.c.post("/api/r/production_orders/actions/plan_from_schedule", json!({"from":"2026-12-05","months":"1","warehouse_id":wh})).await;
    assert!(r.to_string().contains("Created 1") && r.to_string().contains("3 months need buying"), "the cancelled need, and the bought item, screws and wood: {r}");
    // The frames for those chairs were already on order, so only the chairs were raised again.
    assert_eq!(w.c.get("/api/r/production_orders?limit=20").await["rows"].as_array().unwrap().iter().filter(|o| o["status"] == "draft" && o["bom_id"] == json!(s.sub_bom)).count(), 2);
    // Another company's forecasts aren't here.
    let mut other = world(&st).await;
    assert_eq!(schedule(&mut other, "2026-12-05", 3).await.len(), 0);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn taking_apart_moves_value_to_the_parts_and_the_ledger_stays_level() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = shop(&mut w).await;
    let wh = w.wh.clone();
    w.stock_in(&s.top, "4", "50").await;
    w.stock_in(&s.sub, "1", "15").await;
    let before = w.c.get("/api/reports/stock_valuation").await["rows"].as_array().unwrap().iter().map(|r| num(&r["value"])).sum::<rust_decimal::Decimal>();
    // 2 chairs worth 100 back to 4 frames (worth 60 at 15) and 8 screws (worth 8 at 1).
    let dis = w.c.make("disassemblies", json!({"bom_id":s.bom,"warehouse_id":wh,"date":"2026-05-10","qty":"2"})).await;
    let too_many = w.c.make("disassemblies", json!({"bom_id":s.bom,"warehouse_id":wh,"date":"2026-05-10","qty":"99"})).await;
    let (code, m) = w.c.act_raw("disassemblies", &too_many, "release", json!({})).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("Not enough stock"), "{m}");
    w.c.act("disassemblies", &dis, "release", json!({})).await;
    let done = w.c.read("disassemblies", &dis).await;
    assert_eq!((done["status"].as_str().unwrap(), num(&done["value"])), ("released", d("100")));
    let stock = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&sku(&stock, "CHAIR")["qty"]), d("2"));
    assert_eq!(num(&sku(&stock, "CHAIR")["value"]), d("100"));
    assert_eq!(num(&sku(&stock, "FRAME")["qty"]), d("5"));
    assert_eq!(num(&sku(&stock, "FRAME")["value"]), d("15") + d("88.24"), "60 of 68 of the 100");
    assert_eq!(num(&sku(&stock, "SCREW")["qty"]), d("108"));
    assert_eq!(num(&sku(&stock, "SCREW")["value"]), d("100") + d("11.76"), "the rest");
    let after: rust_decimal::Decimal = stock.iter().map(|r| num(&r["value"])).sum();
    assert_eq!(before, after, "taking apart creates no value");
    let (code, _) = w.c.act_raw("disassemblies", &dis, "release", json!({})).await;
    assert_ne!(code, StatusCode::OK);
    assert_books_balance(&mut w.c).await;
}

async fn booked(st: &keelson::AppState, w: &mut World, bom: &str, start: &str) -> Vec<(String, rust_decimal::Decimal)> {
    let wh = w.wh.clone();
    let o = w.c.make("production_orders", json!({"bom_id":bom,"qty":"1","warehouse_id":wh,"date":start})).await;
    w.c.act("production_orders", &o, "schedule", json!({"start":start})).await;
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
    let rows: Vec<(chrono::NaiveDate, rust_decimal::Decimal)> = sqlx::query_as("select l.date, l.hours from work_center_load l join production_operations o on o.id = l.operation_id where o.order_id = $1 order by l.date").bind(o.parse::<uuid::Uuid>().unwrap()).fetch_all(&mut *tx).await.unwrap();
    rows.into_iter().map(|(a, b)| (a.to_string(), b)).collect()
}

async fn bench(w: &mut World, code: &str) -> (String, String) {
    let item = w.c.make("items", json!({"sku":code,"name":code,"type":"stock"})).await;
    let wc = w.c.make("work_centers", json!({"code":code,"name":code,"hours_per_day":"8"})).await;
    let wood = w.c.make("items", json!({"sku":format!("{code}W"),"name":"W","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":code,"item_id":item,"output_qty":"1","lines":[{"item_id":wood,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"seq":10,"work_center_id":wc,"run_hours_per_unit":"20"})).await;
    (bom, wc)
}

#[tokio::test]
async fn scheduling_keeps_to_the_working_week_bank_holidays_and_shifts() {
    let st = state().await;
    let mut w = world(&st).await;
    // Friday 18th: Friday, then the next Monday and Tuesday.
    let (bom, _) = bench(&mut w, "A1").await;
    assert_eq!(booked(&st, &mut w, &bom, "2026-12-18").await, [("2026-12-18".to_string(), d("8")), ("2026-12-21".to_string(), d("8")), ("2026-12-22".to_string(), d("4"))]);
    // Christmas Day and the Boxing Day substitute are skipped once they're loaded.
    w.c.post("/api/r/non_working_days/actions/load_bank_holidays", json!({"region":"england-and-wales"})).await;
    let (bom, _) = bench(&mut w, "A2").await;
    assert_eq!(booked(&st, &mut w, &bom, "2026-12-24").await, [("2026-12-24".to_string(), d("8")), ("2026-12-29".to_string(), d("8")), ("2026-12-30".to_string(), d("4"))]);
    // Six-day working follows the company's week.
    w.c.post("/api/admin/company", json!({"working_days":[1,2,3,4,5,6]})).await;
    let (bom, _) = bench(&mut w, "A3").await;
    assert_eq!(booked(&st, &mut w, &bom, "2026-12-18").await, [("2026-12-18".to_string(), d("8")), ("2026-12-19".to_string(), d("8")), ("2026-12-21".to_string(), d("4"))]);
    w.c.post("/api/admin/company", json!({"working_days":[1,2,3,4,5]})).await;
    // A center's own shifts decide its days, and two shifts on a day add up.
    let (bom, wc) = bench(&mut w, "A4").await;
    w.c.make("work_center_shifts", json!({"work_center_id":wc,"name":"Morning","weekday":6,"hours":"4"})).await;
    w.c.make("work_center_shifts", json!({"work_center_id":wc,"name":"Afternoon","weekday":6,"hours":"2"})).await;
    w.c.make("work_center_shifts", json!({"work_center_id":wc,"name":"Long","weekday":1,"hours":"10"})).await;
    let (bad, _) = w.c.call("POST", "/api/r/work_center_shifts", Some(json!({"work_center_id":wc,"name":"X","weekday":8,"hours":"1"}))).await;
    assert_ne!(bad, StatusCode::OK);
    assert_eq!(booked(&st, &mut w, &bom, "2026-12-18").await, [("2026-12-19".to_string(), d("6")), ("2026-12-21".to_string(), d("10")), ("2026-12-26".to_string(), d("4"))]);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_order_is_planned_and_chased_by_when_it_is_wanted_not_when_it_was_placed() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = shop(&mut w).await;
    let (p, wh) = (w.customer.clone(), w.wh.clone());
    w.c.make("demand_forecasts", json!({"item_id":s.top,"month":"2026-12-01","qty":"1"})).await;
    // Placed in December, wanted on 20 January, except one line wanted on 3 February.
    let so = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"date":"2026-12-10","due_date":"2027-01-20","lines":[
        {"item_id":s.top,"qty":"5","unit_price":"100"},
        {"item_id":s.top,"qty":"3","unit_price":"100","discount_percent":"10","due_date":"2027-02-03"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let rows = schedule(&mut w, "2026-12-05", 3).await;
    assert_eq!(rows.iter().map(|r| num(&r["orders"])).collect::<Vec<_>>(), vec![d("0"), d("5"), d("3")], "{rows:?}");
    // On 25 January the first line is five days late and the second isn't due yet.
    let due = w.c.report("orders_due", "as_of=2027-01-25").await;
    assert_eq!((due[0]["due"].as_str(), num(&due[0]["left"]), num(&due[0]["value"]), due[0]["late"].as_i64()), (Some("2027-01-20"), d("5"), d("500"), Some(5)), "{due:?}");
    assert_eq!((due[1]["due"].as_str(), num(&due[1]["left"]), num(&due[1]["value"]), due[1]["late"].as_i64()), (Some("2027-02-03"), d("3"), d("270"), None), "{due:?}");
    assert_eq!(due[2]["party"], "1 late of 2");
    // A purchase order with no date of its own is expected the day it was placed.
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":wh,"date":"2026-12-01","lines":[{"item_id":s.top,"qty":"4","unit_price":"20"},{"item_id":s.top,"qty":"1","unit_price":"20","due_date":"2026-12-20"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let due = w.c.report("purchases_due", "as_of=2026-12-11").await;
    assert_eq!((due[0]["due"].as_str(), num(&due[0]["left"]), due[0]["late"].as_i64()), (Some("2026-12-01"), d("4"), Some(10)), "{due:?}");
    assert_eq!((due[1]["due"].as_str(), due[1]["late"].as_i64()), (Some("2026-12-20"), None));
    // A quote is not an order to ship.
    let quote = w.c.make("sales_quotes", json!({"party_id":p,"date":"2026-12-10","lines":[{"item_id":s.top,"qty":"9","unit_price":"100"}]})).await;
    let _ = quote;
    assert_eq!(w.c.report("orders_due", "as_of=2027-01-25").await.len(), 3);
    let (mut seller, _) = crate::builder::join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.call("GET", "/api/reports/purchases_due", None).await.0, StatusCode::FORBIDDEN);
}
