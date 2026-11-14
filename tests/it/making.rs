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

async fn held(w: &mut World, sku: &str) -> (rust_decimal::Decimal, rust_decimal::Decimal) {
    let r = w.c.report("stock_valuation", "").await;
    r.iter().find(|r| r["sku"] == sku).map(|x| (num(&x["qty"]), num(&x["value"]))).unwrap_or_default()
}

/// One widget at 2 and an hour at 10 make one FG: 12 each.
async fn simple_job(w: &mut World, qty: &str) -> (String, String) {
    let widget = w.widget.clone();
    w.stock_in(&widget, "100", "2").await;
    let center = w.c.make("work_centers", json!({"code":"PC","name":"Bench","labor_rate":"10"})).await;
    let fg = w.c.make("items", json!({"sku":"PFG","name":"Made in lots","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"PB","item_id":fg,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.make("routing_steps", json!({"bom_id":bom,"work_center_id":center,"description":"Build","run_hours_per_unit":"1"})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":qty,"warehouse_id":w.wh})).await;
    (mo, center)
}

#[tokio::test]
async fn an_order_made_a_lot_at_a_time_costs_the_same_as_one_made_in_one_go() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mo, _) = simple_job(&mut w, "10").await;
    let before = held(&mut w, "W1").await;
    // Four made: four widgets and four tenths of the ten hours. 8 + 40.
    w.c.act("production_orders", &mo, "report_output", json!({"good_qty":"4"})).await;
    assert_eq!(held(&mut w, "PFG").await, (d("4"), d("48")));
    let o = w.c.read("production_orders", &mo).await;
    assert_eq!((o["status"].as_str(), num(&o["good_qty"])), (Some("draft"), d("4")), "still open for the rest");
    assert_books_balance(&mut w.c).await;
    assert_eq!(w.c.act_raw("production_orders", &mo, "report_output", json!({"good_qty":"7"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "only six are left");
    assert_eq!(w.c.act_raw("production_orders", &mo, "report_output", json!({"good_qty":"0","scrap_qty":"1"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "scrap alone has nothing to carry its cost");
    assert_eq!(w.c.act_raw("production_orders", &mo, "cancel", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "some has been made");
    // Two more with one scrapped: three widgets and three more hours, all carried by the two good ones. 6 + 30.
    w.c.act("production_orders", &mo, "report_output", json!({"good_qty":"2","scrap_qty":"1"})).await;
    assert_eq!(held(&mut w, "PFG").await, (d("6"), d("84")));
    // Only the three still to make count as coming.
    let mrp = w.c.report("mrp", "").await;
    assert_eq!(num(&mrp.iter().find(|r| r["sku"] == "PFG").unwrap()["in_production"]), d("3"));
    // The rest in one go: three widgets and the last three hours.
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    assert_eq!(held(&mut w, "PFG").await, (d("9"), d("120")), "ten widgets at 2 and ten hours at 10, in nine good ones");
    let o = w.c.read("production_orders", &mo).await;
    assert_eq!((o["status"].as_str(), num(&o["good_qty"]), num(&o["scrap_qty"]), num(&o["total_cost"])), (Some("completed"), d("9"), d("1"), d("120")));
    let after = held(&mut w, "W1").await;
    assert_eq!((before.0 - after.0, before.1 - after.1), (d("10"), d("20")));
    let lots = w.c.get(&format!("/api/r/production_outputs?filter.order_id={mo}")).await;
    assert_eq!(lots["total"], json!(3), "{lots}");
    assert_eq!(lots["rows"].as_array().unwrap().iter().map(|r| num(&r["total_cost"])).sum::<rust_decimal::Decimal>(), d("120"));
    assert_eq!(w.c.act_raw("production_orders", &mo, "report_output", json!({"good_qty":"1"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "finished");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_order_can_end_at_what_was_made_and_the_work_done_stays_in_its_cost() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mo, _) = simple_job(&mut w, "10").await;
    let today = chrono::Local::now().date_naive();
    assert_eq!(w.c.act_raw("production_orders", &mo, "finish_short", json!({"date":today})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing made yet");
    w.c.act("production_orders", &mo, "report_output", json!({"good_qty":"4"})).await;
    // Six hours were really spent on those four, not the four planned.
    let r0 = w.c.read("production_orders", &mo).await;
    let lines: Vec<serde_json::Value> = r0["lines"].as_array().unwrap().iter().map(|l| { let mut l = l.clone(); l["actual_hours"] = json!("6"); l }).collect();
    let (s, m) = w.c.call("PUT", &format!("/api/r/production_orders/{mo}"), Some(json!({"version": r0["version"], "lines": lines}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let widgets = held(&mut w, "W1").await;
    w.c.act("production_orders", &mo, "finish_short", json!({"date":today})).await;
    let o = w.c.read("production_orders", &mo).await;
    assert_eq!((o["status"].as_str(), num(&o["qty"]), num(&o["total_cost"])), (Some("completed"), d("4"), d("68")), "8 of widgets and 60 of work: {o}");
    assert_eq!(held(&mut w, "PFG").await, (d("4"), d("68")));
    assert_eq!(held(&mut w, "W1").await, widgets, "nothing more leaves stock");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_machine_trusted_with_it_books_what_it_makes_once_per_message() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mo, center) = simple_job(&mut w, "5").await;
    let number = w.c.read("production_orders", &mo).await["number"].as_str().unwrap().to_string();
    w.c.make("machines", json!({"code":"OUT","name":"Last step","work_center_id":center,"reports_output":true})).await;
    w.c.make("machines", json!({"code":"MID","name":"Earlier step","work_center_id":center})).await;
    let url = "/api/machines/events";
    w.c.post(url, json!({"machine":"OUT","state":"running","order":number})).await;
    w.c.post(url, json!({"machine":"MID","state":"running","order":number})).await;
    // A machine not trusted with it only counts.
    w.c.post(url, json!({"machine":"MID","good_qty":"2"})).await;
    assert_eq!(held(&mut w, "PFG").await.0, d("0"));
    let first = w.c.post(url, json!({"machine":"OUT","good_qty":"2","ref":"a1"})).await;
    assert_eq!(held(&mut w, "PFG").await, (d("2"), d("24")));
    // The same message again, as a retry after a lost reply, books nothing more.
    let again = w.c.post(url, json!({"machine":"OUT","good_qty":"2","ref":"a1"})).await;
    assert_eq!((again["id"].clone(), again["repeat"].clone()), (first["id"].clone(), json!(true)));
    assert_eq!(held(&mut w, "PFG").await.0, d("2"));
    // More than is left books nothing, and says why on the message.
    let over = w.c.post(url, json!({"machine":"OUT","good_qty":"9","ref":"a2"})).await;
    assert_eq!(held(&mut w, "PFG").await.0, d("2"));
    let kept = w.c.get(&format!("/api/r/machine_events/{}", over["id"].as_str().unwrap())).await;
    assert!(kept["problem"].as_str().unwrap().contains("more than the 3 still to make"), "{kept}");
    // The last three, one of them scrap, finish the order by themselves.
    w.c.post(url, json!({"machine":"OUT","good_qty":"2","scrap_qty":"1","ref":"a3"})).await;
    let o = w.c.read("production_orders", &mo).await;
    assert_eq!((o["status"].as_str(), num(&o["good_qty"]), num(&o["scrap_qty"])), (Some("completed"), d("4"), d("1")), "{o}");
    assert_eq!(held(&mut w, "PFG").await, (d("4"), d("60")), "five widgets and five hours in four good ones");
    assert_books_balance(&mut w.c).await;
}
