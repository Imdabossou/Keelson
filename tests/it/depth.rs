use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn allocations_move_a_balance_by_shares_once_per_period() {
    let st = state().await;
    let mut w = world(&st).await;
    let rent = w.c.lookup_id("accounts", "6100").await;
    let utilities = w.c.lookup_id("accounts", "6200").await;
    let software = w.c.lookup_id("accounts", "6300").await;
    let ops = w.c.make("cost_centers", json!({"code":"OPS","name":"Ops"})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":"2026-03-10","lines":[{"description":"rent","qty":"1","unit_price":"100.01","account_id":rent}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let bad = w.c.make("allocation_rules", json!({"code":"B","name":"Bad","source_account_id":rent,"lines":[{"target_account_id":utilities,"percent":"60"}]})).await;
    let (s, v) = w.c.act_raw("allocation_rules", &bad, "run", json!({"from":"2026-03-01","to":"2026-03-31"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("100%"));
    let good = w.c.make("allocation_rules", json!({"code":"G","name":"Good","source_account_id":rent,"lines":[{"target_account_id":utilities,"percent":"33.33","cost_center_id":ops},{"target_account_id":software,"percent":"66.67"}]})).await;
    let (s, _) = w.c.act_raw("allocation_rules", &good, "run", json!({"from":"2020-01-01","to":"2020-01-31"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing to move in that period");
    w.c.act("allocation_rules", &good, "run", json!({"from":"2026-03-01","to":"2026-03-31"})).await;
    let pnl = w.c.report("income_statement", "from=2026-03-01&to=2026-03-31").await;
    let amount = |code: &str| pnl.iter().find(|r| r["code"] == code).map(|r| num(&r["amount"]));
    assert_eq!(amount("6100"), None, "the source is empty");
    assert_eq!(amount("6200"), Some(d("33.33")));
    assert_eq!(amount("6300"), Some(d("66.68")), "the last share takes the odd penny");
    let by_centre = w.c.report("income_statement", &format!("from=2026-03-01&to=2026-03-31&cost_center_id={ops}")).await;
    assert_eq!(by_centre.iter().find(|r| r["code"] == "6200").map(|r| num(&r["amount"])), Some(d("33.33")));
    assert_books_balance(&mut w.c).await;
    let (s, v) = w.c.act_raw("allocation_rules", &good, "run", json!({"from":"2026-03-15","to":"2026-04-15"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not twice, even overlapping: {v}");
    // Sending a share back to the source would never finish.
    let round = w.c.make("allocation_rules", json!({"code":"R","name":"Round","source_account_id":rent,"lines":[{"target_account_id":rent,"percent":"100"}]})).await;
    assert_eq!(w.c.act_raw("allocation_rules", &round, "run", json!({"from":"2026-05-01","to":"2026-05-31"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn variants_are_real_items_with_their_own_stock() {
    let st = state().await;
    let mut w = world(&st).await;
    let shirt = w.c.make("items", json!({"sku":"SH","name":"Shirt","type":"stock","sale_price":"20","last_cost":"8"})).await;
    assert_eq!(w.c.act_raw("items", &shirt, "make_variants", json!({"options":" ; "})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("items", &shirt, "make_variants", json!({"options":"Red, Navy Blue; S, M"})).await;
    let id = w.c.lookup_id("items", "SH-NAVY-BLUE-M").await;
    let row = w.c.read("items", &id).await;
    assert_eq!(row["name"], "Shirt (Navy Blue, M)");
    assert_eq!(num(&row["sale_price"]), d("20"));
    assert_eq!(row["variant_of"], json!(shirt));
    // Running it again adds only what is new.
    w.c.act("items", &shirt, "make_variants", json!({"options":"Red, Navy Blue, Green; S, M"})).await;
    let green = w.c.lookup_id("items", "SH-GREEN-S").await;
    w.stock_in(&green, "3", "8").await;
    assert_eq!(num(&w.c.read("items", &green).await["on_hand"]), d("3"));
    assert_eq!(num(&w.c.read("items", &id).await["on_hand"]), d("0"), "each holds its own");
    assert_eq!(w.c.act_raw("items", &id, "make_variants", json!({"options":"A"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not variants of variants");
    let too_many = "a,b,c,d,e,f,g,h,i,j,k,l,m,n,o;a,b,c,d,e,f,g,h,i,j,k,l,m,n,o";
    assert_eq!(w.c.act_raw("items", &shirt, "make_variants", json!({"options":too_many})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn replenishment_asks_for_only_what_is_short() {
    let st = state().await;
    let mut w = world(&st).await;
    let v = w.vendor.clone();
    let low = w.c.make("items", json!({"sku":"LOW","name":"Low","type":"stock","reorder_point":"10","last_cost":"2","preferred_vendor_id":v})).await;
    let fine = w.c.make("items", json!({"sku":"FINE","name":"Fine","type":"stock","reorder_point":"1"})).await;
    w.stock_in(&low, "4", "2").await;
    w.stock_in(&fine, "5", "2").await;
    let m = w.c.post("/api/r/requisitions/actions/replenish", json!({})).await;
    assert!(m["message"].as_str().unwrap().contains("1 item"), "{m}");
    let id = w.c.get("/api/r/requisitions").await["rows"][0]["id"].as_str().unwrap().to_string();
    let row = w.c.read("requisitions", &id).await;
    assert_eq!(row["lines"].as_array().unwrap().len(), 1);
    assert_eq!(num(&row["lines"][0]["qty"]), d("6"));
    assert_eq!(row["lines"][0]["vendor_id"], json!(v));
    // Asked for already, so not asked for again.
    let m = w.c.post("/api/r/requisitions/actions/replenish", json!({})).await;
    assert!(m["message"].as_str().unwrap().contains("above"), "{m}");
}

#[tokio::test]
async fn campaign_email_offers_a_way_out_and_respects_it() {
    let mut st = state().await;
    let mut w = world(&st).await;
    let outbox = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut cfg = (*st.cfg).clone();
    cfg.public_origin = Some("https://erp.test".into());
    st.cfg = Arc::new(cfg);
    w.c.app = keelson::router(st.clone());
    let (a, b, c, none) = (
        w.c.make("leads", json!({"name":"A","email":"a@t.example"})).await,
        w.c.make("leads", json!({"name":"B","email":"b@t.example"})).await,
        w.c.make("leads", json!({"name":"Stopped","email":"c@t.example","do_not_contact":true})).await,
        w.c.make("leads", json!({"name":"No address"})).await,
    );
    let contact = w.c.make("contacts", json!({"name":"K","email":"k@t.example"})).await;
    let camp = w.c.make("campaigns", json!({"code":"E","name":"Email","lines":[{"lead_id":a},{"lead_id":b},{"lead_id":c},{"lead_id":none},{"contact_id":contact}]})).await;
    let (s, v) = w.c.act_raw("campaigns", &camp, "email_members", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing written yet: {v}");
    w.c.call("PUT", &format!("/api/r/campaigns/{camp}"), Some(json!({"email_subject":"Spring","email_body":"Hello there"}))).await;
    let (s, v) = w.c.act_raw("campaigns", &camp, "email_members", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "no sender address yet: {v}");
    assert!(v["error"].as_str().unwrap().contains("address"));
    w.c.call("PUT", "/api/admin/branding", Some(json!({"address":"1 High Street, York"}))).await;
    let r = w.c.act("campaigns", &camp, "email_members", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent to 3"), "{r}");
    let sent = outbox.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|m| m.to != "c@t.example"), "they asked to stop");
    let first = sent.iter().find(|m| m.to == "a@t.example").unwrap().clone();
    assert!(first.body.contains("Hello there") && first.body.contains("1 High Street"), "says who sent it: {}", first.body);
    // Nobody hears it twice.
    let r = w.c.act("campaigns", &camp, "email_members", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent to 0"), "{r}");

    // The link works signed out, for that person, and a bad one does nothing.
    let token = first.body.split("/#/unsubscribe/").nth(1).unwrap().trim().to_string();
    let mut stranger = anon(&st);
    assert_eq!(stranger.call("POST", "/api/unsubscribe", Some(json!({"token":"nonsense"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(stranger.call("POST", "/api/unsubscribe", Some(json!({"token":token}))).await.0, StatusCode::OK);
    assert_eq!(w.c.read("leads", &a).await["do_not_contact"], true);
    assert_eq!(w.c.read("leads", &b).await["do_not_contact"], false, "only them");
    // The token cannot read or list anything from another company's view.
    let camp2 = w.c.make("campaigns", json!({"code":"E2","name":"Again","email_subject":"S","email_body":"B","lines":[{"lead_id":a},{"lead_id":b}]})).await;
    let r = w.c.act("campaigns", &camp2, "email_members", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent to 1"), "the unsubscribed stay out of later campaigns: {r}");
    // The same person kept as a contact as well is still the person who asked to stop.
    let customer = w.customer.clone();
    let same = w.c.make("contacts", json!({"account_id":customer,"name":"Ann again","email":"A@t.example"})).await;
    let camp3 = w.c.make("campaigns", json!({"code":"E3","name":"Contacts","email_subject":"S","email_body":"B","lines":[{"contact_id":same}]})).await;
    let r = w.c.act("campaigns", &camp3, "email_members", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Sent to 0"), "{r}");
}
