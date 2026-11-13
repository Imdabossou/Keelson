use crate::support::*;
use axum::http::StatusCode;
use axum::{Router, routing::post};
use serde_json::json;
use std::sync::{Arc, Mutex};

async fn role_of(c: &mut Client, name: &str) -> String {
    c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
}

async fn teammate(st: &keelson::AppState, c: &mut Client, role: &str) -> Client {
    let id = role_of(c, role).await;
    let inv = c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":id})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
    t
}

fn with_cfg(st: &keelson::AppState, f: impl FnOnce(&mut keelson::config::Config)) -> keelson::AppState {
    let mut s = st.clone();
    let mut cfg = (*s.cfg).clone();
    f(&mut cfg);
    s.cfg = Arc::new(cfg);
    s
}

#[tokio::test]
async fn a_chain_needs_every_step_signed_by_different_people() {
    let st = state().await;
    let mut w = world(&st).await;
    let (accountant, owner) = (role_of(&mut w.c, "Accountant").await, role_of(&mut w.c, "Administrator").await);
    w.c.make("approval_rules", json!({"resource":"ar_invoices","min_amount":"100","step":1,"role_id":accountant})).await;
    w.c.make("approval_rules", json!({"resource":"ar_invoices","min_amount":"100","step":2,"role_id":owner})).await;
    let small = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"50"}]})).await;
    assert!(w.c.act("ar_invoices", &small, "release", json!({})).await["message"].is_null(), "below the band, no sign-off");
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"500"}]})).await;
    let r = w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Accountant"), "step one first: {r}");
    let mut acct = teammate(&st, &mut w.c, "Accountant").await;
    let mut boss = teammate(&st, &mut w.c, "Administrator").await;
    let pending = |rows: &serde_json::Value| rows["rows"][0]["id"].as_str().map(String::from);
    let q = "/api/r/approval_requests?filter.status=pending";
    let first = pending(&w.c.get(q).await).unwrap();
    // The owner role is not this step's role, but an administrator may decide anyway. The asker never can.
    assert_ne!(w.c.act_raw("approval_requests", &first, "approve", json!({})).await.0, StatusCode::OK, "not your own request");
    acct.act("approval_requests", &first, "approve", json!({})).await;
    assert_eq!(w.c.read("ar_invoices", &inv).await["status"], "draft", "one signature is not enough");
    // Step two is already in the queue.
    let second = pending(&w.c.get(q).await).expect("the next step arrives by itself");
    let r = w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("Still waiting"), "{r}");
    // Someone who signed step one cannot also sign step two, even with the right role.
    let mut both = teammate(&st, &mut w.c, "Administrator").await;
    let inv2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"y","qty":"1","unit_price":"600"}]})).await;
    w.c.act("ar_invoices", &inv2, "release", json!({})).await;
    boss.act("approval_requests", &second, "approve", json!({})).await;
    let r = w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(r["message"].is_null(), "fully signed: {r}");
    assert_eq!(w.c.read("ar_invoices", &inv).await["status"], "released");
    let first2 = pending(&w.c.get(q).await).unwrap();
    both.act("approval_requests", &first2, "approve", json!({})).await;
    let second2 = pending(&w.c.get(q).await).unwrap();
    let (s, v) = both.act_raw("approval_requests", &second2, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("already approved"));
}

#[tokio::test]
async fn webhooks_are_signed_retried_and_only_sent_for_what_happened() {
    let got: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let fail_first: Arc<Mutex<u32>> = Arc::new(Mutex::new(1));
    let (g, f) = (got.clone(), fail_first.clone());
    let app = Router::new().route("/hook", post(move |h: axum::http::HeaderMap, body: String| {
        let (g, f) = (g.clone(), f.clone());
        async move {
            let mut left = f.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
            g.lock().unwrap().push((h.get("x-keelson-signature").unwrap().to_str().unwrap().to_string(), body));
            StatusCode::OK
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let st = with_cfg(&state().await, |c| c.allow_private_urls = true);
    let mut w = world(&st).await;
    let hook = w.c.make("webhook_endpoints", json!({"name":"Mine","url":format!("http://127.0.0.1:{port}/hook"),"events":"ar_invoices.release, shipments.release"})).await;
    let secret_msg = w.c.act("webhook_endpoints", &hook, "new_secret", json!({})).await["message"].as_str().unwrap().to_string();
    let secret = secret_msg.rsplit(' ').next().unwrap().to_string();
    assert!(!w.c.read("webhook_endpoints", &hook).await.to_string().contains("secret_enc"), "the stored secret is never shown");

    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    // A refused action announces nothing, and neither does something nobody asked to hear.
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "release", json!({})).await;
    assert_ne!(s, StatusCode::OK);
    let c2 = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"1"})).await;
    w.c.act("ar_payments", &c2, "release", json!({})).await;
    let list = w.c.get("/api/r/webhook_deliveries").await;
    assert_eq!(list["total"], 1, "{list}");
    let delivery = list["rows"][0]["id"].as_str().unwrap().to_string();

    // First try fails; it stays queued with a later try, and nothing is lost.
    let before: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("select now()").fetch_one(&owner).await.unwrap();
    keelson::webhooks::deliver_due(&st, &owner).await.unwrap();
    let row = w.c.read("webhook_deliveries", &delivery).await;
    assert_eq!(row["status"], "pending");
    assert_eq!(row["attempts"], 1);
    assert_eq!(row["last_status"], 500);
    assert!(got.lock().unwrap().is_empty());
    // Not due again yet: the next try is set about a minute on from the attempt. Measured from before the attempt
    // on the database's own clock, not against the time now: under a full run a minute can pass between two lines here.
    let wait: f64 = sqlx::query_scalar("select extract(epoch from next_at - $2)::float8 from webhook_deliveries where id = $1::uuid").bind(&delivery).bind(before).fetch_one(&owner).await.unwrap();
    assert!(wait > 0.0, "the first retry is later than the attempt: {wait}");
    assert_eq!(w.c.read("webhook_deliveries", &delivery).await["attempts"], 1);
    sqlx::query("update webhook_deliveries set next_at = now() where id = $1::uuid").bind(&delivery).execute(&owner).await.unwrap();
    assert_eq!(keelson::webhooks::deliver_due(&st, &owner).await.unwrap(), 1);
    assert_eq!(w.c.read("webhook_deliveries", &delivery).await["status"], "sent");
    let (sig, body) = got.lock().unwrap()[0].clone();
    let ts: i64 = sig.split(',').next().unwrap().trim_start_matches("t=").parse().unwrap();
    assert_eq!(sig, keelson::webhooks::signature(&secret, ts, &body), "a receiver can check it came from us");
    assert_ne!(sig, keelson::webhooks::signature("wrong", ts, &body));
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["event"], "ar_invoices.release");
    assert_eq!(v["id"], json!(inv));
    assert!(v.get("total").is_none() && v.get("lines").is_none(), "no business details on the wire: {v}");

    // Tracking travels with the shipment event.
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/r/shipments/{sh}"), Some(json!({"carrier":"Parcel Co","tracking_number":"TRK1"}))).await;
    w.c.act("shipments", &sh, "release", json!({})).await;
    keelson::webhooks::deliver_due(&st, &owner).await.unwrap();
    let last = got.lock().unwrap().last().unwrap().1.clone();
    let v: serde_json::Value = serde_json::from_str(&last).unwrap();
    assert_eq!((v["event"].as_str(), v["tracking_number"].as_str()), (Some("shipments.release"), Some("TRK1")));

    // After enough failures it gives up and says so, rather than trying forever.
    w.c.call("PUT", &format!("/api/r/webhook_endpoints/{hook}"), Some(json!({"url":"http://127.0.0.1:9/nope"}))).await;
    w.c.act("webhook_endpoints", &hook, "ping", json!({})).await;
    let ping = w.c.get("/api/r/webhook_deliveries?filter.status=pending").await["rows"][0]["id"].as_str().unwrap().to_string();
    for _ in 0..8 {
        sqlx::query("update webhook_deliveries set next_at = now() where id = $1::uuid").bind(&ping).execute(&owner).await.unwrap();
        keelson::webhooks::deliver_due(&st, &owner).await.unwrap();
    }
    let row = w.c.read("webhook_deliveries", &ping).await;
    assert_eq!(row["status"], "failed");
    assert!(row["last_error"].is_string());

    // A customer-chosen address cannot reach private networks.
    let safe = with_cfg(&state().await, |c| c.allow_private_urls = false);
    let mut w2 = world(&safe).await;
    let inner = w2.c.make("webhook_endpoints", json!({"name":"Inner","url":"https://127.0.0.1/admin"})).await;
    w2.c.act("webhook_endpoints", &inner, "new_secret", json!({})).await;
    w2.c.act("webhook_endpoints", &inner, "ping", json!({})).await;
    keelson::webhooks::deliver_due(&safe, &owner).await.unwrap();
    let row = w2.c.get("/api/r/webhook_deliveries").await;
    assert!(row["rows"][0]["last_error"].as_str().unwrap().contains("private network"), "{row}");
}

#[tokio::test]
async fn the_home_screen_is_personal_and_only_holds_real_panels() {
    let st = state().await;
    let mut w = world(&st).await;
    assert!(w.c.get("/api/dashboard").await["layout"].is_null());
    let (s, _) = w.c.call("PUT", "/api/dashboard/layout", Some(json!(["<script>"]))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let report = "report:3f2b8e7a-1111-4222-8333-444455556666";
    w.c.call("PUT", "/api/dashboard/layout", Some(json!(["overdue", report, "tiles"]))).await;
    assert_eq!(w.c.get("/api/dashboard").await["layout"], json!(["overdue", report, "tiles"]));
    let mut other = teammate(&st, &mut w.c, "Administrator").await;
    assert!(other.get("/api/dashboard").await["layout"].is_null(), "theirs is not changed by mine");
}

#[tokio::test]
async fn costs_can_be_reported_by_cost_centre() {
    let st = state().await;
    let mut w = world(&st).await;
    let a = w.c.make("cost_centers", json!({"code":"OPS","name":"Operations"})).await;
    let b = w.c.make("cost_centers", json!({"code":"MKT","name":"Marketing"})).await;
    let rent = w.c.lookup_id("accounts", "6100").await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[
        {"description":"a","qty":"1","unit_price":"100","account_id":rent,"cost_center_id":a},
        {"description":"b","qty":"1","unit_price":"30","account_id":rent,"cost_center_id":b}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let by = |rows: &[serde_json::Value]| rows.iter().find(|r| r["code"] == "6100").map(|r| num(&r["amount"]));
    assert_eq!(by(&w.c.report("income_statement", &format!("from=2000-01-01&to=2100-01-01&cost_center_id={a}")).await), Some(d("100")));
    assert_eq!(by(&w.c.report("income_statement", &format!("from=2000-01-01&to=2100-01-01&cost_center_id={b}")).await), Some(d("30")));
    assert_eq!(by(&w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await), Some(d("130")));
    // Reversing keeps the tag, so voiding takes it back out of the right centre.
    w.c.act("ap_bills", &bill, "void", json!({})).await;
    assert_eq!(by(&w.c.report("income_statement", &format!("from=2000-01-01&to=2100-01-01&cost_center_id={a}")).await), None);
    assert_books_balance(&mut w.c).await;
}
