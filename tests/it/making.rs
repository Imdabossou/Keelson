use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

struct Plant { widget: String, fg: String, bom: String, center: String }

async fn plant(w: &mut World) -> Plant {
    let widget = w.widget.clone();
    w.stock_in(&widget, "100", "2").await;
    let fg = w.c.make("items", json!({"sku":"FG","name":"Finished","type":"stock","sale_price":"50"})).await;
    let bom = w.c.make("boms", json!({"code":"B1","item_id":fg,"output_qty":"1","lines":[{"item_id":widget,"qty":"3"}]})).await;
    let center = w.c.make("work_centers", json!({"code":"WC1","name":"Bench","labor_rate":"20","overhead_rate":"5","hours_per_day":"8"})).await;
    Plant { widget, fg, bom, center }
}

#[tokio::test]
async fn bills_of_material_understand_units() {
    let st = state().await;
    let mut w = world(&st).await;
    let p = plant(&mut w).await;
    w.c.make("item_uoms", json!({"item_id":p.widget,"uom":"pack","factor":"10"})).await;
    let bom = w.c.make("boms", json!({"code":"B2","item_id":p.fg,"output_qty":"1","lines":[{"item_id":p.widget,"qty":"1","uom":"pack"}]})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"2","warehouse_id":w.wh})).await;
    let mrp = w.c.report("mrp", "").await;
    assert_eq!(num(&mrp.iter().find(|r| r["sku"] == "W1").or(mrp.first()).unwrap()["production_demand"]), d("20"), "{mrp:?}");
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    assert_eq!(num(&w.c.read("items", &p.widget).await["on_hand"]), d("80"), "two orders of one pack of ten");
    let bad = w.c.make("boms", json!({"code":"B3","item_id":p.fg,"output_qty":"1","lines":[{"item_id":p.widget,"qty":"1","uom":"crate"}]})).await;
    let mo2 = w.c.make("production_orders", json!({"bom_id":bad,"qty":"1","warehouse_id":w.wh})).await;
    assert_eq!(w.c.act_raw("production_orders", &mo2, "complete", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn the_shop_floor_logs_time_and_scrap_into_the_cost() {
    let st = state().await;
    let mut w = world(&st).await;
    let p = plant(&mut w).await;
    w.c.make("routing_steps", json!({"bom_id":p.bom,"seq":10,"work_center_id":p.center,"description":"Build","setup_hours":"1","run_hours_per_unit":"1"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":p.bom,"qty":"10","warehouse_id":w.wh})).await;
    let log = w.c.make("shop_floor_logs", json!({"order_id":mo,"work_center_id":p.center})).await;
    let (s, v) = w.c.act_raw("production_orders", &mo, "complete", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("clocked on"));
    w.c.act("shop_floor_logs", &log, "clock_out", json!({"hours":"4","scrap_qty":"2"})).await;
    assert_eq!(w.c.act_raw("shop_floor_logs", &log, "clock_out", json!({"hours":"4"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    let elsewhere = w.c.make("work_centers", json!({"code":"WC9","name":"Elsewhere"})).await;
    let wrong = w.c.make("shop_floor_logs", json!({"order_id":mo,"work_center_id":elsewhere})).await;
    assert_eq!(w.c.act_raw("shop_floor_logs", &wrong, "clock_out", json!({"hours":"1"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "no step there");
    w.c.call("DELETE", &format!("/api/r/shop_floor_logs/{wrong}"), None).await;
    let more = w.c.make("shop_floor_logs", json!({"order_id":mo,"work_center_id":p.center})).await;
    w.c.act("shop_floor_logs", &more, "clock_out", json!({"hours":"2"})).await;
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    let row = w.c.read("production_orders", &mo).await;
    assert_eq!(num(&row["good_qty"]), d("8"));
    assert_eq!(num(&row["scrap_qty"]), d("2"));
    // 30 widgets at 2, and 6 logged hours at 25. Eight good units carry all of it.
    assert_eq!(num(&row["total_cost"]), d("210"));
    assert_eq!(num(&w.c.read("items", &p.fg).await["on_hand"]), d("8"));
    assert_eq!(num(&w.c.read("items", &p.widget).await["on_hand"]), d("70"), "materials for all ten");
    let val = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&val.iter().find(|r| r["sku"] == "FG").unwrap()["value"]), d("210"));
    assert_books_balance(&mut w.c).await;
    let late = w.c.call("POST", "/api/r/shop_floor_logs", Some(json!({"order_id":mo,"work_center_id":p.center}))).await;
    assert_eq!(late.0, StatusCode::UNPROCESSABLE_ENTITY, "the order is finished");
    let mo2 = w.c.make("production_orders", json!({"bom_id":p.bom,"qty":"1","warehouse_id":w.wh})).await;
    assert_eq!(w.c.act_raw("production_orders", &mo2, "complete", json!({"good_qty":"2"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "more than ordered");
    assert_eq!(w.c.act_raw("production_orders", &mo2, "complete", json!({"good_qty":"0"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn outside_work_is_owed_when_done_and_cleared_by_its_bill() {
    let st = state().await;
    let mut w = world(&st).await;
    let p = plant(&mut w).await;
    w.c.make("routing_steps", json!({"bom_id":p.bom,"seq":10,"work_center_id":p.center,"description":"Plating","vendor_id":w.vendor,"unit_cost":"1.255"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":p.bom,"qty":"10","warehouse_id":w.wh})).await;
    assert_eq!(w.c.act_raw("production_orders", &mo, "bill_subcontract", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not until done");
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    let row = w.c.read("production_orders", &mo).await;
    assert_eq!(num(&row["subcontract_cost"]), d("12.55"));
    assert_eq!(num(&row["total_cost"]), d("72.55"), "materials 60 plus 12.55");
    assert_books_balance(&mut w.c).await;
    let bill = w.c.act("production_orders", &mo, "bill_subcontract", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["subtotal"]), d("12.55"));
    assert_eq!(w.c.act_raw("production_orders", &mo, "bill_subcontract", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert!(tb.iter().find(|r| r["code"] == "2228").is_none_or(|r| num(&r["credit"]) == d("0")), "the accrual is clear");
    assert_books_balance(&mut w.c).await;
    // Voided, it can be billed again, and the debt reappears until it is.
    w.c.act("ap_bills", &bill, "void", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let again = w.c.act("production_orders", &mo, "bill_subcontract", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ap_bills", &again, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn scheduling_uses_whichever_center_in_a_group_finishes_soonest() {
    let st = state().await;
    let mut w = world(&st).await;
    let p = plant(&mut w).await;
    w.c.call("PUT", &format!("/api/r/work_centers/{}", p.center), Some(json!({"group_code":"SAWS"}))).await;
    let spare = w.c.make("work_centers", json!({"code":"WC2","name":"Spare saw","labor_rate":"100","hours_per_day":"8","group_code":"SAWS"})).await;
    let other = w.c.make("work_centers", json!({"code":"WC3","name":"Other group","hours_per_day":"100","group_code":"PAINT"})).await;
    let _ = other;
    w.c.make("routing_steps", json!({"bom_id":p.bom,"seq":10,"work_center_id":p.center,"description":"Cut","setup_hours":"8"})).await;
    let today = chrono::Local::now().date_naive();
    let a = w.c.make("production_orders", json!({"bom_id":p.bom,"qty":"1","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &a, "schedule", json!({"start":today})).await;
    assert_eq!(w.c.read("production_orders", &a).await["lines"][0]["work_center_id"], json!(p.center), "free, so its own center");
    // That center's day is full; the spare is free today.
    let b = w.c.make("production_orders", json!({"bom_id":p.bom,"qty":"1","warehouse_id":w.wh})).await;
    w.c.act("production_orders", &b, "schedule", json!({"start":today})).await;
    let row = w.c.read("production_orders", &b).await;
    assert_eq!(row["lines"][0]["work_center_id"], json!(spare), "the spare takes it: {row}");
    // It costs at the center that did it.
    w.c.act("production_orders", &b, "complete", json!({})).await;
    assert_eq!(num(&w.c.read("production_orders", &b).await["total_cost"]), d("806"), "6 materials and 8 hours at 100");
    assert_books_balance(&mut w.c).await;
    let _ = p.fg;
}

#[tokio::test]
async fn retention_is_held_out_of_what_is_owed_until_released() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"retainage_percent":"5","lines":[{"description":"Stage one","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["open_balance"]), d("950"));
    assert_eq!(num(&row["retained"]), d("50"));
    assert_books_balance(&mut w.c).await;
    // Paying what is due does not touch what is held, and neither does undoing it.
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"950","lines":[{"invoice_id":inv,"amount":"950"}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    w.c.act("ar_invoices", &inv, "undo", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("950"), "the retention stays held");
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_payments", &pay, "apply", json!({"invoice_id":inv,"amount":"950"})).await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "void", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("ar_invoices", &inv, "release_retention", json!({"due_date":"2030-06-01"})).await;
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["open_balance"]), d("50"));
    assert_eq!(row["due_date"], "2030-06-01");
    assert_eq!(num(&row["retained"]), d("0"));
    assert_books_balance(&mut w.c).await;
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "release_retention", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    let stmt = w.c.report("customer_statement", &format!("party_id={}&from=2000-01-01&to=2100-01-01", w.customer)).await;
    assert_eq!(num(&stmt.last().unwrap()["balance"]), d("50"), "the statement agrees: {stmt:?}");

    // A bill the same way round, in euros, so the held base stays right.
    let v = w.c.make("vendors", json!({"code":"VE","name":"Euro","currency":"EUR"})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":v,"rate":"0.85","retainage_percent":"10","lines":[{"description":"x","qty":"1","unit_price":"333.33"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("300"));
    assert_books_balance(&mut w.c).await;
    w.c.act("ap_bills", &bill, "release_retention", json!({})).await;
    assert_eq!(num(&w.c.read("ap_bills", &bill).await["open_balance"]), d("333.33"));
    assert_books_balance(&mut w.c).await;
    // A credit note holds nothing back.
    let cr = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","retainage_percent":"5","lines":[{"description":"c","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &cr).await["open_balance"]), d("10"));
    assert_books_balance(&mut w.c).await;
}
