use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

struct Floor {
    wh: String,
    item: String,
}

/// A warehouse with bins along an aisle, walked in a set order that isn't alphabetical.
async fn floor(w: &mut World) -> Floor {
    let wh = w.c.make("warehouses", json!({"code":"BIG","name":"Big shed","use_bins":true,"default_bin":"DOCK"})).await;
    for (code, seq, recv) in [("DOCK", 0, true), ("Z-1", 1, false), ("A-9", 2, false), ("M-5", 3, false)] {
        w.c.make("bins", json!({"warehouse_id":wh,"code":code,"pick_seq":seq,"receiving":recv,"aisle":"1"})).await;
    }
    let item = w.c.make("items", json!({"sku":"BOLT","name":"Bolt","type":"stock","barcode":"5000","sale_price":"2"})).await;
    Floor { wh, item }
}

async fn receive(w: &mut World, f: &Floor, item: &str, bin: &str, qty: &str, lots: Option<&str>) {
    let doc = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":f.wh,"date":"2026-05-01","lines":[{"item_id":item,"qty":qty,"unit_cost":"1","bin":bin,"lots":lots}]})).await;
    w.c.act("stock_docs", &doc, "release", json!({})).await;
}

async fn shipment(w: &mut World, f: &Floor, lines: Value) -> String {
    let p = w.customer.clone();
    let o = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":f.wh,"lines":lines})).await;
    w.c.act("sales_orders", &o, "confirm", json!({})).await;
    w.c.act("sales_orders", &o, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string()
}

async fn pick(w: &mut World, s: &str, bin: &str, code: &str, qty: &str) -> (StatusCode, Value) {
    w.c.call("POST", &format!("/api/guided/pick/{s}"), Some(json!({"bin":bin,"code":code,"qty":qty}))).await
}

#[tokio::test]
async fn picking_walks_the_aisles_and_checks_every_scan() {
    let st = state().await;
    let mut w = world(&st).await;
    let f = floor(&mut w).await;
    let (bolt, nut) = (f.item.clone(), w.c.make("items", json!({"sku":"NUT","name":"Nut","type":"stock","sale_price":"1"})).await);
    receive(&mut w, &f, &bolt, "A-9", "5", None).await;
    receive(&mut w, &f, &nut, "Z-1", "10", None).await;
    let other = w.c.make("items", json!({"sku":"OTHER","name":"Not wanted","type":"stock"})).await;
    receive(&mut w, &f, &other, "M-5", "1", None).await;
    let s = shipment(&mut w, &f, json!([{"item_id":bolt,"qty":"3","unit_price":"2"},{"item_id":nut,"qty":"2","unit_price":"1"}])).await;
    // In the queue, nobody on it yet.
    let q = w.c.get("/api/guided/queue").await;
    assert_eq!(q["rows"][0]["id"], s.as_str());
    assert!(q["rows"][0]["picker"].is_null());
    // Z-1 comes first because of the walking order, though A-9 sorts first by name.
    let n = w.c.get(&format!("/api/guided/pick/{s}")).await;
    assert_eq!((n["next"]["sku"].as_str().unwrap(), n["next"]["bin"].as_str().unwrap(), n["left"].as_i64().unwrap_or(0)), ("NUT", "Z-1", 2), "{n}");
    // Wrong item, wrong bin, too many, no bin.
    let (c, m) = pick(&mut w, &s, "M-5", "OTHER", "1").await;
    assert_eq!(c, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("isn't needed"), "{m}");
    let (c, m) = pick(&mut w, &s, "M-5", "NUT", "1").await;
    assert_eq!(c, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("Try Z-1"), "{m}");
    assert_eq!(pick(&mut w, &s, "Z-1", "NUT", "3").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pick(&mut w, &s, "", "NUT", "1").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pick(&mut w, &s, "Z-1", "NOPE", "1").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Bit by bit, by SKU or barcode. The same scan arriving twice counts once.
    let r = w.c.post(&format!("/api/guided/pick/{s}"), json!({"bin":"Z-1","code":"NUT","qty":"1","scan_id":"11111111-1111-4111-8111-111111111111"})).await;
    assert_eq!(r["next"]["sku"], "NUT");
    let r = w.c.post(&format!("/api/guided/pick/{s}"), json!({"bin":"Z-1","code":"NUT","qty":"1","scan_id":"11111111-1111-4111-8111-111111111111"})).await;
    assert_eq!(r["duplicate"], true);
    let r = w.c.post(&format!("/api/guided/pick/{s}"), json!({"bin":"Z-1","code":"NUT","qty":"1"})).await;
    assert_eq!((r["next"]["sku"].as_str().unwrap(), r["next"]["bin"].as_str().unwrap()), ("BOLT", "A-9"));
    assert_eq!(w.c.get("/api/guided/queue").await["rows"][0]["picker"], "Test Owner");
    assert!(w.c.read("shipments", &s).await["picked_at"].is_null());
    let r = w.c.post(&format!("/api/guided/pick/{s}"), json!({"bin":"A-9","code":"5000","qty":"3"})).await;
    assert!(r["next"].is_null(), "{r}");
    let done = w.c.read("shipments", &s).await;
    assert!(!done["picked_at"].is_null());
    assert_eq!(done["lines"][0]["bin"], "A-9");
    assert_eq!(w.c.get("/api/guided/queue").await["rows"].as_array().unwrap().len(), 0);
    assert_eq!(pick(&mut w, &s, "A-9", "BOLT", "1").await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing left to pick");
    // It goes out from those shelves, and the books agree.
    w.c.act("shipments", &s, "release", json!({})).await;
    let by = w.c.report("stock_by_location", "").await;
    let at = |sku: &str, bin: &str| by.iter().find(|r| r["sku"] == sku && r["bin"] == bin).map(|r| num(&r["qty"])).unwrap_or_default();
    assert_eq!((at("BOLT", "A-9"), at("NUT", "Z-1")), (d("2"), d("8")), "{by:?}");
    assert_eq!(pick(&mut w, &s, "A-9", "BOLT", "1").await.0, StatusCode::UNPROCESSABLE_ENTITY, "it has gone");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn two_shipments_cant_pick_the_same_stock_and_lots_follow_the_scan() {
    let st = state().await;
    let mut w = world(&st).await;
    let f = floor(&mut w).await;
    let bolt = f.item.clone();
    receive(&mut w, &f, &bolt, "A-9", "4", None).await;
    let s1 = shipment(&mut w, &f, json!([{"item_id":bolt,"qty":"3","unit_price":"2"}])).await;
    assert_eq!(pick(&mut w, &s1, "A-9", "BOLT", "3").await.0, StatusCode::OK);
    // Only one more is free on that shelf.
    receive(&mut w, &f, &bolt, "Z-1", "10", None).await;
    let s2 = shipment(&mut w, &f, json!([{"item_id":bolt,"qty":"2","unit_price":"2"}])).await;
    let (c, m) = pick(&mut w, &s2, "A-9", "BOLT", "2").await;
    assert_eq!(c, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("1 free"), "{m}");
    assert_eq!(pick(&mut w, &s2, "A-9", "BOLT", "1").await.0, StatusCode::OK);
    assert!(w.c.read("shipments", &s2).await["lines"][0]["bin"].is_null(), "half picked says nothing yet about the whole line");
    assert_eq!(pick(&mut w, &s2, "Z-1", "BOLT", "1").await.0, StatusCode::OK);
    // Picked from two bins, so the release chooses by itself rather than a wrong single bin.
    assert!(w.c.read("shipments", &s2).await["lines"][0]["bin"].is_null());
    // Soonest to expire is offered first, wherever it is on the walk.
    let food = w.c.make("items", json!({"sku":"FOOD","name":"Food","type":"stock","tracking":"lot","sale_price":"2"})).await;
    for (bin, lot, exp) in [("Z-1", "LATE", "2027-06-01"), ("A-9", "SOON", "2026-12-01")] {
        let doc = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":f.wh,"date":"2026-05-01","lines":[{"item_id":food,"qty":"3","unit_cost":"1","bin":bin,"lots":lot,"expires_on":exp}]})).await;
        w.c.act("stock_docs", &doc, "release", json!({})).await;
    }
    let s4 = shipment(&mut w, &f, json!([{"item_id":food,"qty":"1","unit_price":"2"}])).await;
    let n = w.c.get(&format!("/api/guided/pick/{s4}")).await;
    assert_eq!((n["next"]["bin"].as_str().unwrap(), n["next"]["lot"].as_str().unwrap()), ("A-9", "SOON"), "{n}");
    // Lots: the scan is required, and what is scanned is what leaves.
    let lot_item = w.c.make("items", json!({"sku":"LOT","name":"Lotted","type":"stock","tracking":"lot","sale_price":"2"})).await;
    receive(&mut w, &f, &lot_item, "M-5", "5", Some("L1")).await;
    receive(&mut w, &f, &lot_item, "M-5", "5", Some("L2")).await;
    let s3 = shipment(&mut w, &f, json!([{"item_id":lot_item,"qty":"2","unit_price":"2"}])).await;
    assert_eq!(pick(&mut w, &s3, "M-5", "LOT", "2").await.0, StatusCode::UNPROCESSABLE_ENTITY, "which lot?");
    let r = w.c.post(&format!("/api/guided/pick/{s3}"), json!({"bin":"M-5","code":"LOT","lot":"L2","qty":"2"})).await;
    assert!(r["next"].is_null());
    w.c.act("shipments", &s3, "release", json!({})).await;
    let by = w.c.report("stock_by_location", "").await;
    let lot_qty = |lot: &str| by.iter().find(|r| r["sku"] == "LOT" && r["lot"] == lot).map(|r| num(&r["qty"])).unwrap_or_default();
    assert_eq!((lot_qty("L1"), lot_qty("L2")), (d("5"), d("3")), "{by:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn kits_are_picked_as_their_parts() {
    let st = state().await;
    let mut w = world(&st).await;
    let f = floor(&mut w).await;
    let bolt = f.item.clone();
    receive(&mut w, &f, &bolt, "A-9", "10", None).await;
    let kit = w.c.make("items", json!({"sku":"KIT","name":"Kit","type":"kit","sale_price":"9","lines":[{"component_id":bolt,"qty":"2"}]})).await;
    let s = shipment(&mut w, &f, json!([{"item_id":kit,"qty":"3","unit_price":"9"}])).await;
    let n = w.c.get(&format!("/api/guided/pick/{s}")).await;
    assert_eq!((n["next"]["sku"].as_str().unwrap(), num(&n["next"]["qty"])), ("BOLT", d("6")), "{n}");
    let r = w.c.post(&format!("/api/guided/pick/{s}"), json!({"bin":"A-9","code":"BOLT","qty":"6"})).await;
    assert!(r["next"].is_null());
    w.c.act("shipments", &s, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn what_arrives_is_shown_with_where_to_put_it_and_moving_changes_only_the_shelf() {
    let st = state().await;
    let mut w = world(&st).await;
    let f = floor(&mut w).await;
    let bolt = f.item.clone();
    let fresh = w.c.make("items", json!({"sku":"NEW","name":"New item","type":"stock"})).await;
    // Already kept in M-5, so that's the suggestion. Something new gets the first empty shelf.
    receive(&mut w, &f, &bolt, "M-5", "1", None).await;
    receive(&mut w, &f, &bolt, "DOCK", "6", None).await;
    receive(&mut w, &f, &fresh, "DOCK", "2", None).await;
    let list = w.c.get("/api/guided/put-away").await;
    let rows = list["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{list}");
    let row = |s: &str| rows.iter().find(|r| r["sku"] == s).unwrap().clone();
    assert_eq!(row("BOLT")["suggested"], "M-5");
    assert_eq!(row("NEW")["suggested"], "Z-1");
    let before = w.c.report("stock_valuation", "").await;
    let loc = row("BOLT")["id"].as_str().unwrap().to_string();
    for bad in [json!({"location_id":loc,"to_bin":"NOWHERE"}), json!({"location_id":loc,"to_bin":"DOCK"}), json!({"location_id":loc,"to_bin":"M-5","qty":"7"}), json!({"location_id":loc,"to_bin":"M-5","qty":"0"})] {
        assert_eq!(w.c.call("POST", "/api/guided/move", Some(bad.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    w.c.post("/api/guided/move", json!({"location_id":loc,"to_bin":"M-5","qty":"4"})).await;
    let by = w.c.report("stock_by_location", "").await;
    let at = |bin: &str| by.iter().find(|r| r["sku"] == "BOLT" && r["bin"] == bin).map(|r| num(&r["qty"])).unwrap_or_default();
    assert_eq!((at("DOCK"), at("M-5")), (d("2"), d("5")), "{by:?}");
    assert_eq!(before, w.c.report("stock_valuation", "").await, "value and totals don't move");
    w.c.post("/api/guided/move", json!({"location_id":loc,"to_bin":"M-5"})).await;
    assert_eq!(w.c.get("/api/guided/put-away").await["rows"].as_array().unwrap().iter().filter(|r| r["sku"] == "BOLT").count(), 0);
    assert_eq!(w.c.get("/api/r/bin_moves").await["total"], json!(2));
    // Stock picked for a shipment stays put until it has gone.
    let s = shipment(&mut w, &f, json!([{"item_id":bolt,"qty":"6","unit_price":"2"}])).await;
    assert_eq!(pick(&mut w, &s, "M-5", "BOLT", "6").await.0, StatusCode::OK);
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let id: uuid::Uuid = {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query_scalar("select id from stock_locations where bin = 'M-5' limit 1").fetch_one(&mut *tx).await.unwrap()
    };
    let (c, m) = w.c.call("POST", "/api/guided/move", Some(json!({"location_id":id,"to_bin":"Z-1","qty":"2"}))).await;
    assert_eq!(c, StatusCode::UNPROCESSABLE_ENTITY, "7 on the shelf, 6 of them picked");
    assert!(m.to_string().contains("picked"), "{m}");
    assert_books_balance(&mut w.c).await;
    // Another company can't see or move any of it.
    let mut other = world(&st).await;
    assert_eq!(other.c.get("/api/guided/put-away").await["rows"].as_array().unwrap().len(), 0);
    assert_eq!(other.c.get("/api/guided/queue").await["rows"].as_array().unwrap().len(), 0);
    assert_eq!(other.c.call("POST", "/api/guided/move", Some(json!({"location_id":id,"to_bin":"Z-1"}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other.c.call("GET", &format!("/api/guided/pick/{s}"), None).await.0, StatusCode::NOT_FOUND);
}
