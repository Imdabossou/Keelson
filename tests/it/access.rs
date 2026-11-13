use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

pub(crate) async fn with_perms(st: &keelson::AppState, c: &mut Client, perms: Value) -> (Client, String) {
    let role = c.make("roles", json!({"name":format!("R{}", uuid::Uuid::new_v4()),"perms":perms})).await;
    let inv = c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
    (t, role)
}

#[tokio::test]
async fn rights_by_screen_beat_the_module_on_the_server_not_just_the_menu() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    let (mut u, _) = with_perms(&st, &mut w.c, json!(["ar.*","screen:customers=none","screen:ar_invoices=view","screen:ar_payments=edit","report:ar_aging=none"])).await;
    let meta = u.get("/api/meta").await;
    let names: Vec<&str> = meta["resources"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(!names.contains(&"customers"), "a closed screen is not in the menu");
    assert!(names.contains(&"ar_invoices"));
    assert!(!meta["reports"].as_array().unwrap().iter().any(|r| r["name"] == "ar_aging"));
    // None: nothing at all.
    assert_eq!(u.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("GET", &format!("/api/r/customers/{}", w.customer), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("GET", "/api/r/customers/export.csv", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("POST", "/api/r/customers", Some(json!({"code":"Z","name":"Z"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("GET", "/api/reports/ar_aging", None).await.0, StatusCode::FORBIDDEN);
    // View: can read, cannot change or act, despite ar.* on the module.
    assert_eq!(u.call("GET", &format!("/api/r/ar_invoices/{inv}"), None).await.0, StatusCode::OK);
    assert_eq!(u.call("PUT", &format!("/api/r/ar_invoices/{inv}"), Some(json!({"reference":"X"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("DELETE", &format!("/api/r/ar_invoices/{inv}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.act_raw("ar_invoices", &inv, "release", json!({})).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.c.read("ar_invoices", &inv).await["status"], "draft");
    // Edit: can change a draft, not release it.
    let pay = u.call("POST", "/api/r/ar_payments", Some(json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"5"}))).await;
    assert_eq!(pay.0, StatusCode::OK, "{}", pay.1);
    assert_eq!(u.act_raw("ar_payments", pay.1["id"].as_str().unwrap(), "release", json!({})).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_screen_can_be_opened_to_a_role_without_the_module_but_never_an_admin_screen() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mut u, _) = with_perms(&st, &mut w.c, json!(["screen:items=view","report:stock_valuation=view","screen:roles=full","screen:memberships=edit","screen:audit_log=view"])).await;
    assert_eq!(u.call("GET", "/api/r/items", None).await.0, StatusCode::OK, "opened");
    assert_eq!(u.call("POST", "/api/r/items", Some(json!({"sku":"N","name":"N"}))).await.0, StatusCode::FORBIDDEN, "view only");
    assert_eq!(u.call("GET", "/api/r/warehouses", None).await.0, StatusCode::FORBIDDEN, "the rest of the module stays shut");
    assert_eq!(u.call("GET", "/api/reports/stock_valuation", None).await.0, StatusCode::OK);
    // Nobody talks their way into administration with a screen right.
    assert_eq!(u.call("GET", "/api/r/roles", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("POST", "/api/r/roles", Some(json!({"name":"Boss","perms":["*"]}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("GET", "/api/r/memberships", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(u.call("GET", "/api/r/audit_log", None).await.0, StatusCode::FORBIDDEN);
    // Administrators can be narrowed, and every admin route answers to admin rights.
    let (mut narrowed, _) = with_perms(&st, &mut w.c, json!(["admin.*","screen:api_tokens=none"])).await;
    assert_eq!(narrowed.call("GET", "/api/r/api_tokens", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(narrowed.call("GET", "/api/r/roles", None).await.0, StatusCode::OK);
    for path in ["/api/system/status", "/api/system/sessions", "/api/r/job_runs", "/api/r/automation_rules", "/api/r/webhook_endpoints", "/api/r/workflows"] {
        assert_eq!(u.call("GET", path, None).await.0, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(narrowed.call("GET", path, None).await.0, StatusCode::OK, "{path}");
    }
    assert_eq!(u.call("PUT", "/api/system/idle", Some(json!({"minutes":30}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_monitor_shows_this_company_and_sign_ins_can_be_ended() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut other = company(&st, "GBP").await;
    let mut u = with_perms(&st, &mut w.c, json!(["ar.read"])).await.0;
    u.get("/api/r/customers").await;
    let d = w.c.get("/api/system/status").await;
    assert!(d["database_ms"].is_number());
    assert_eq!(d["counts"]["staff"], 2);
    assert_eq!(d["queues"].as_array().unwrap().len(), 4);
    let list = w.c.get("/api/system/sessions").await;
    assert_eq!(list["rows"].as_array().unwrap().len(), 2, "this company only: {list}");
    assert!(!list.to_string().contains("token_hash"));
    let theirs = list["rows"].as_array().unwrap().iter().find(|r| r["name"] == "T").unwrap()["id"].as_str().unwrap().to_string();
    // Another company cannot end it, even knowing the id.
    assert_eq!(other.call("DELETE", &format!("/api/system/sessions/{theirs}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(u.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    w.c.call("DELETE", &format!("/api/system/sessions/{theirs}"), None).await;
    assert_eq!(u.call("GET", "/api/r/customers", None).await.0, StatusCode::UNAUTHORIZED, "signed out");
    assert_eq!(w.c.call("PUT", "/api/system/idle", Some(json!({"minutes":1}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut idle = with_perms(&st, &mut w.c, json!(["ar.read"])).await.0;
    idle.get("/api/r/customers").await;
    w.c.call("PUT", "/api/system/idle", Some(json!({"minutes":5}))).await;
    assert_eq!(idle.call("GET", "/api/r/customers", None).await.0, StatusCode::OK, "still within the limit");
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("update sessions set last_seen_at = now() - interval '6 minutes' where user_id in (select id from users where name = 'T')").execute(&owner).await.unwrap();
    assert_eq!(idle.call("GET", "/api/r/customers", None).await.0, StatusCode::UNAUTHORIZED, "left too long");
}

#[tokio::test]
async fn a_companys_own_fields_can_be_hidden_or_locked_for_a_role_like_any_other() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("custom_fields", json!({"resource":"customers","name":"risk","label":"Risk rating"})).await;
    w.c.make("custom_fields", json!({"resource":"customers","name":"region","label":"Region"})).await;
    w.c.make("custom_fields", json!({"resource":"customers","name":"note","label":"Note"})).await;
    let mut rec = w.c.read("customers", &w.customer).await;
    rec["custom"] = json!({"risk":"high","region":"North","note":"a"});
    assert_eq!(w.c.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(rec)).await.0, StatusCode::OK);
    let (mut u, _) = with_perms(&st, &mut w.c, json!(["ar.*","field:customers.custom.risk=none","field:customers.custom.region=view"])).await;
    // Hidden: not on the record, the list or the file, and it can't be filtered on to find it out.
    let seen = u.read("customers", &w.customer).await;
    assert_eq!(seen["custom"], json!({"region":"North","note":"a"}), "{seen}");
    assert!(!u.get("/api/r/customers").await.to_string().contains("high"));
    let csv = u.get("/api/r/customers/export.csv").await.to_string();
    assert!(csv.contains("Region") && !csv.contains("Risk rating") && !csv.contains("high"), "{csv}");
    assert_eq!(u.get("/api/r/customers?custom.risk=low").await["total"], w.c.get("/api/r/customers").await["total"], "a filter on it is ignored, so it tells nothing");
    // Neither can be changed by this role, whatever is sent; the open one can.
    let mut mine = seen.clone();
    mine["custom"] = json!({"risk":"low","region":"South","note":"b"});
    assert_eq!(u.call("PUT", &format!("/api/r/customers/{}", w.customer), Some(mine)).await.0, StatusCode::OK);
    assert_eq!(w.c.read("customers", &w.customer).await["custom"], json!({"risk":"high","region":"North","note":"b"}));
}
