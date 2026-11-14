use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn a_stock_count_books_only_the_differences() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    w.stock_in(&widget, "10", "10").await;
    let other = w.c.make("items", json!({"sku":"O","name":"Other","type":"stock","sale_price":"5","barcode":"5012345678900"})).await;
    w.stock_in(&other, "4", "2.5").await;
    let count = w.c.make("stock_counts", json!({"warehouse_id":wh})).await;
    let (s, _) = w.c.act_raw("stock_counts", &count, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not before it starts");
    w.c.act("stock_counts", &count, "start", json!({})).await;
    let row = w.c.read("stock_counts", &count).await;
    let lines = row["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let pos = |id: &str| lines.iter().position(|l| l["item_id"] == id).unwrap();
    assert_eq!(num(&lines[pos(&widget)]["expected"]), d("10"));
    let (s, _) = w.c.act_raw("stock_counts", &count, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing counted");

    // Scanning finds it by barcode, adds up, and refuses codes nobody knows.
    let found = w.c.get("/api/scan/5012345678900").await;
    assert_eq!(found["sku"], "O");
    assert_eq!(num(&found["places"][0]["qty"]), d("4"), "an item with no bins still shows where it is: {found}");
    assert_eq!(w.c.call("GET", "/api/scan/nope", None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    for _ in 0..2 {
        w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":"5012345678900"})).await;
    }
    let got = w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":"5012345678900","qty":"3"})).await;
    assert_eq!(num(&got["counted"]), d("5"), "one more than the books say");

    // Stock leaves mid count; only the counted difference is booked.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;

    let mut row = w.c.read("stock_counts", &count).await;
    let widget_line = row["lines"].as_array().unwrap().iter().position(|l| l["item_id"] == json!(widget)).unwrap();
    row["lines"][widget_line]["counted"] = json!("8");
    w.c.call("PUT", &format!("/api/r/stock_counts/{count}"), Some(json!({"lines":row["lines"]}))).await;
    w.c.act("stock_counts", &count, "release", json!({})).await;
    let done = w.c.read("stock_counts", &count).await;
    assert_eq!(num(&done["lines"][widget_line]["variance"]), d("-2"));
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("7"), "10 - 1 shipped - 2 short");
    assert_eq!(num(&w.c.read("items", &other).await["on_hand"]), d("5"));
    assert_books_balance(&mut w.c).await;
    assert!(w.c.read("items", &other).await["last_counted_on"].is_string());

    // A cycle count takes the longest uncounted first.
    let third = w.c.make("items", json!({"sku":"Z","name":"Never counted","type":"stock"})).await;
    w.stock_in(&third, "1", "1").await;
    w.c.call("PUT", &format!("/api/r/items/{other}"), Some(json!({"name":"Other"}))).await;
    let cycle = w.c.make("stock_counts", json!({"warehouse_id":wh})).await;
    w.c.act("stock_counts", &cycle, "start", json!({"limit":1})).await;
    let row = w.c.read("stock_counts", &cycle).await;
    assert_eq!(row["lines"].as_array().unwrap().len(), 1);
    assert_eq!(row["lines"][0]["item_id"], json!(third));

    // Two items cannot share a barcode.
    assert_ne!(w.c.call("POST", "/api/r/items", Some(json!({"sku":"Dup","name":"D","barcode":"5012345678900"}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_count_of_chosen_items_expects_what_the_books_hold_and_counts_only_those() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    w.stock_in(&widget, "76", "12").await;
    let other = w.c.make("items", json!({"sku":"O","name":"Other","type":"stock"})).await;
    w.stock_in(&other, "4", "2").await;
    // The widget is chosen before starting. It is expected at the 76 on the books, and the other item is left out.
    let count = w.c.make("stock_counts", json!({"warehouse_id":wh,"lines":[{"item_id":widget}]})).await;
    w.c.act("stock_counts", &count, "start", json!({})).await;
    let row = w.c.read("stock_counts", &count).await;
    let lines = row["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "only what was chosen: {lines:?}");
    assert_eq!(num(&lines[0]["expected"]), d("76"));
    // Counting the right number moves nothing; before, it booked all 76 again as a gain.
    let mut lines = row["lines"].clone();
    lines[0]["counted"] = json!("76");
    w.c.call("PUT", &format!("/api/r/stock_counts/{count}"), Some(json!({"lines":lines}))).await;
    w.c.act("stock_counts", &count, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("76"));
    assert_eq!(num(&w.c.read("stock_counts", &count).await["lines"][0]["variance"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn kits_sell_as_one_and_take_their_parts_from_the_shelf() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    let part = w.c.make("items", json!({"sku":"PT","name":"Part","type":"stock"})).await;
    w.stock_in(&widget, "10", "10").await;
    w.stock_in(&part, "10", "4").await;
    let kit = w.c.make("items", json!({"sku":"KIT","name":"Starter kit","type":"kit","sale_price":"200","lines":[{"component_id":widget,"qty":"1"},{"component_id":part,"qty":"3"}]})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    // Shop floor shortage is refused and leaves no trace: 3 kits would need 9 parts, 4 kits 12.
    let mrp = w.c.report("mrp", "").await;
    assert_eq!(num(&mrp.iter().find(|r| r["sku"] == "PT").unwrap()["sales_demand"]), d("6"), "kits count as demand for parts");
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("shipments", &sh, "release", json!({})).await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("8"));
    assert_eq!(num(&w.c.read("items", &part).await["on_hand"]), d("4"));
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("400"));
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(w.c.read("sales_orders", &so).await["status"], "closed");
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    let cogs = pnl.iter().find(|r| r["code"] == "5000").map(|r| num(&r["amount"]));
    assert_eq!(cogs, Some(d("44")), "2x10 + 6x4: {pnl:?}");
    assert_books_balance(&mut w.c).await;

    // Too many for the shelf: nothing moves.
    let so2 = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"2"}]})).await;
    w.c.act("sales_orders", &so2, "confirm", json!({})).await;
    let sh2 = w.c.act("sales_orders", &so2, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.act_raw("shipments", &sh2, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("8"));
    // A kit cannot contain a kit, be bought, or be invoiced around the warehouse.
    assert_ne!(w.c.call("POST", "/api/r/items", Some(json!({"sku":"K2","name":"K2","type":"kit","lines":[{"component_id":kit,"qty":"1"}]}))).await.0, StatusCode::OK);
    let direct = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"item_id":kit,"qty":"1"}]})).await;
    assert_eq!(w.c.act_raw("ar_invoices", &direct, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"1","unit_price":"1"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let rc = w.c.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().map(String::from);
    if let Some(rc) = rc {
        assert_eq!(w.c.act_raw("receipts", &rc, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn requisitions_need_approval_and_become_one_order_per_vendor() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let v2 = w.c.make("vendors", json!({"code":"V2","name":"Second"})).await;
    let usual = w.c.make("items", json!({"sku":"U","name":"Usual","type":"stock","last_cost":"3","preferred_vendor_id":v2})).await;
    let r = w.c.make("requisitions", json!({"lines":[{"item_id":usual,"qty":"2"},{"item_id":widget,"qty":"1","unit_price":"9"}]})).await;
    assert_eq!(num(&w.c.read("requisitions", &r).await["total"]), d("15"));
    assert_eq!(w.c.act_raw("requisitions", &r, "create_orders", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not before approval");
    w.c.act("requisitions", &r, "approve", json!({})).await;
    let (s, v) = w.c.act_raw("requisitions", &r, "create_orders", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the widget has no vendor: {v}");
    assert!(v["error"].as_str().unwrap().contains("Choose a vendor"));
    w.c.call("PUT", &format!("/api/r/items/{widget}"), Some(json!({"preferred_vendor_id":w.vendor}))).await;
    let row = w.c.read("requisitions", &r).await;
    let line_id = row["lines"].as_array().unwrap().iter().find(|l| l["item_id"] == json!(widget)).unwrap()["id"].clone();
    let _ = line_id;
    // The line was already saved blank, so the vendor is chosen by reopening a new one.
    let r2 = w.c.make("requisitions", json!({"lines":[{"item_id":usual,"qty":"2"},{"item_id":widget,"qty":"1","unit_price":"9"}]})).await;
    w.c.act("requisitions", &r2, "approve", json!({})).await;
    w.c.act("requisitions", &r2, "create_orders", json!({})).await;
    assert_eq!(w.c.read("requisitions", &r2).await["status"], "ordered");
    let orders = w.c.get("/api/r/purchase_orders").await;
    assert_eq!(orders["total"], 2, "one per vendor");
    assert_eq!(w.c.act_raw("requisitions", &r2, "create_orders", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
}

#[tokio::test]
async fn blanket_orders_hold_price_and_quantity_across_call_offs() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let plist = w.c.make("price_lists", json!({"code":"L","name":"L","lines":[{"item_id":widget,"min_qty":"0","price":"1"}]})).await;
    let c2 = w.c.make("customers", json!({"code":"C2","name":"Listed","price_list_id":plist})).await;
    let b = w.c.make("blanket_sales", json!({"party_id":c2,"lines":[{"item_id":widget,"qty":"100","unit_price":"100"}]})).await;
    let (s, _) = w.c.act_raw("blanket_sales", &b, "call_off", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not until open");
    w.c.act("blanket_sales", &b, "activate", json!({})).await;
    let so = w.c.act("blanket_sales", &b, "call_off", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let row = w.c.read("sales_orders", &so).await;
    assert_eq!(num(&row["lines"][0]["qty"]), d("100"));
    assert_eq!(num(&row["lines"][0]["unit_price"]), d("100"), "the agreed price beats their list");
    let mut lines = row["lines"].clone();
    lines[0]["qty"] = json!("30");
    w.c.call("PUT", &format!("/api/r/sales_orders/{so}"), Some(json!({"lines":lines}))).await;
    assert_eq!(num(&w.c.read("blanket_sales", &b).await["lines"][0]["called_qty"]), d("30"));
    let so2 = w.c.act("blanket_sales", &b, "call_off", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("sales_orders", &so2).await["lines"][0]["qty"]), d("70"));
    // Asking for more than was agreed is refused.
    let mut over = w.c.read("sales_orders", &so2).await["lines"].clone();
    over[0]["qty"] = json!("71");
    let (s, _) = w.c.call("PUT", &format!("/api/r/sales_orders/{so2}"), Some(json!({"lines":over}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.act_raw("blanket_sales", &b, "call_off", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "all called");
    // Cancelling gives it back, and deleting a draft does too.
    w.c.act("sales_orders", &so2, "cancel", json!({})).await;
    assert_eq!(num(&w.c.read("blanket_sales", &b).await["lines"][0]["called_qty"]), d("30"));
    let so3 = w.c.act("blanket_sales", &b, "call_off", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.call("DELETE", &format!("/api/r/sales_orders/{so3}"), None).await;
    assert_eq!(num(&w.c.read("blanket_sales", &b).await["lines"][0]["called_qty"]), d("30"));
    // Past its date it stops. Purchases work the same way.
    w.c.act("blanket_sales", &b, "close", json!({})).await;
    assert_eq!(w.c.act_raw("blanket_sales", &b, "call_off", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let bp = w.c.make("blanket_purchases", json!({"party_id":w.vendor,"valid_to":"2001-01-01","lines":[{"item_id":widget,"qty":"5","unit_price":"7"}]})).await;
    w.c.act("blanket_purchases", &bp, "activate", json!({})).await;
    assert_eq!(w.c.act_raw("blanket_purchases", &bp, "call_off", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "run out");
    let bp2 = w.c.make("blanket_purchases", json!({"party_id":w.vendor,"lines":[{"item_id":widget,"qty":"5","unit_price":"7"}]})).await;
    w.c.act("blanket_purchases", &bp2, "activate", json!({})).await;
    let po = w.c.act("blanket_purchases", &bp2, "call_off", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("purchase_orders", &po).await["subtotal"]), d("35"));
    // They are separate lists.
    assert_eq!(w.c.get("/api/r/blanket_sales").await["total"], 1);
    assert_eq!(w.c.get("/api/r/blanket_purchases").await["total"], 2);
}

#[tokio::test]
async fn milestones_bill_once_and_changes_move_the_budget() {
    let st = state().await;
    let mut w = world(&st).await;
    let p = w.c.make("projects", json!({"code":"P1","name":"Fit out","budget_cost":"1000","budget_revenue":"2000","budget_hours":"40"})).await;
    let m = w.c.make("project_milestones", json!({"project_id":p,"name":"First stage","amount":"500"})).await;
    let (s, v) = w.c.act_raw("project_milestones", &m, "bill", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the project has no customer: {v}");
    w.c.call("PUT", &format!("/api/r/projects/{p}"), Some(json!({"customer_id":w.customer}))).await;
    let inv = w.c.act("project_milestones", &m, "bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["subtotal"]), d("500"));
    assert_eq!(w.c.act_raw("project_milestones", &m, "bill", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &inv, "void", json!({})).await;
    assert_eq!(w.c.read("project_milestones", &m).await["status"], "planned", "void puts it back");
    // Deleting a draft does too.
    let inv2 = w.c.act("project_milestones", &m, "bill", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("DELETE", &format!("/api/r/ar_invoices/{inv2}"), None).await.0, StatusCode::OK);
    assert_eq!(w.c.read("project_milestones", &m).await["status"], "planned");

    let ch = w.c.make("project_changes", json!({"project_id":p,"description":"Extra room","hours":"10","cost":"300","revenue":"600"})).await;
    assert_eq!(num(&w.c.read("projects", &p).await["budget_revenue"]), d("2000"), "not until approved");
    w.c.act("project_changes", &ch, "approve", json!({})).await;
    let row = w.c.read("projects", &p).await;
    assert_eq!(num(&row["budget_revenue"]), d("2600"));
    assert_eq!(num(&row["budget_cost"]), d("1300"));
    assert_eq!(num(&row["budget_hours"]), d("50"));
    assert_eq!(w.c.act_raw("project_changes", &ch, "approve", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
}

#[tokio::test]
async fn cases_and_campaigns() {
    let st = state().await;
    let mut w = world(&st).await;
    let k = w.c.make("cases", json!({"subject":"It broke","priority":"urgent","account_id":w.customer})).await;
    let row = w.c.read("cases", &k).await;
    assert!(row["due_at"].is_string(), "a due time comes from the priority: {row}");
    let open = w.c.report("open_cases", "").await;
    assert_eq!(open.len(), 1);
    w.c.act("cases", &k, "resolve", json!({"resolution":"Turned it off and on"})).await;
    assert!(w.c.report("open_cases", "").await.is_empty());
    assert_eq!(w.c.act_raw("cases", &k, "resolve", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("cases", &k, "reopen", json!({})).await;
    assert_eq!(w.c.report("open_cases", "").await.len(), 1);

    let camp = w.c.make("campaigns", json!({"code":"SPR","name":"Spring","actual_cost":"500"})).await;
    let l1 = w.c.make("leads", json!({"name":"A","campaign_id":camp})).await;
    let l2 = w.c.make("leads", json!({"name":"B","campaign_id":camp})).await;
    w.c.call("PUT", &format!("/api/r/campaigns/{camp}"), Some(json!({"lines":[{"lead_id":l1,"responded":true},{"lead_id":l2}]}))).await;
    w.c.make("opportunities", json!({"name":"Won it","campaign_id":camp,"stage":"won","amount":"3000"})).await;
    let r = w.c.report("campaign_results", "").await;
    assert_eq!(num(&r[0]["members"]), d("2"));
    assert_eq!(num(&r[0]["responded"]), d("1"));
    assert_eq!(num(&r[0]["won"]), d("3000"));
    assert_eq!(num(&r[0]["per_lead"]), d("250"));
    let bad = w.c.call("PUT", &format!("/api/r/campaigns/{camp}"), Some(json!({"lines":[{"responded":true}]}))).await;
    assert_ne!(bad.0, StatusCode::OK, "a member must be somebody");
}

#[tokio::test]
async fn deleting_a_draft_invoice_frees_the_time_it_billed() {
    let st = state().await;
    let mut w = world(&st).await;
    let e = w.c.make("employees", json!({"code":"E","name":"Worker","cost_rate":"10","bill_rate":"50"})).await;
    let p = w.c.make("projects", json!({"code":"P","name":"Job","customer_id":w.customer})).await;
    let t = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"hours":"2"})).await;
    w.c.act("time_entries", &t, "release", json!({})).await;
    let inv = w.c.act("projects", &p, "bill_time", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("time_entries", &t).await["status"], "billed");
    let (s, v) = w.c.call("DELETE", &format!("/api/r/ar_invoices/{inv}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.read("time_entries", &t).await["status"], "released");
}
