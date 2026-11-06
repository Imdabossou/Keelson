use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

async fn stock(c: &mut Client, name: &str) -> serde_json::Value {
    let rows = c.get("/api/r/roles?limit=100").await;
    rows["rows"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap().clone()
}

#[tokio::test]
async fn a_new_role_needs_only_a_name_and_rights_must_exist() {
    let st = state().await;
    let mut w = world(&st).await;
    // Nothing is required but a name, and a new role can do nothing until given something.
    let (s, v) = w.c.call("POST", "/api/r/roles", Some(json!({"name":"Blank"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["perms"], json!([]));
    assert_eq!(v["builtin"], false);
    assert_eq!(w.c.call("POST", "/api/r/roles", Some(json!({"perms":["ar.read"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Every kind of right the screen can set is accepted.
    let good = json!(["*", "gl.read", "ar.write", "sales.post", "sales.*", "companies.create", "screen:items=view", "screen:vendors=none", "report:ar_aging=view", "field:employees.annual_salary=none"]);
    assert_eq!(w.c.call("POST", "/api/r/roles", Some(json!({"name":"Good","perms":good}))).await.0, StatusCode::OK);
    // Mistakes are refused rather than quietly doing nothing.
    for bad in ["gl.raed", "ledger.read", "sales", "", "screen:items=admin", "screen:nothing=view", "report:ar_aging=edit", "report:nothing=view", "field:nothing.x=none", "field:items=none", "other:items=view", "**"] {
        let (s, v) = w.c.call("POST", "/api/r/roles", Some(json!({"name":format!("Bad {bad}"),"perms":[bad]}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {v}");
    }
    let plain = w.c.make("roles", json!({"name":"Plain"})).await;
    assert_eq!(w.c.call("PUT", &format!("/api/r/roles/{plain}"), Some(json!({"perms":["gl.raed"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn standard_roles_stay() {
    let st = state().await;
    let mut w = world(&st).await;
    let admin = stock(&mut w.c, "Administrator").await;
    let sales = stock(&mut w.c, "Sales").await;
    assert_eq!((admin["builtin"].clone(), sales["builtin"].clone()), (json!(true), json!(true)));
    for r in [&admin, &sales] {
        let (s, v) = w.c.call("DELETE", &format!("/api/r/roles/{}", r["id"].as_str().unwrap()), None).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    }
    // Nor can anyone make themselves one, or stop being one.
    let mine = w.c.make("roles", json!({"name":"Mine","builtin":true})).await;
    assert_eq!(w.c.read("roles", &mine).await["builtin"], false);
    assert_eq!(w.c.call("PUT", &format!("/api/r/roles/{}", sales["id"].as_str().unwrap()), Some(json!({"builtin":false}))).await.0, StatusCode::OK);
    assert_eq!(stock(&mut w.c, "Sales").await["builtin"], true);

    // The one that can do everything stays that way.
    let id = admin["id"].as_str().unwrap();
    assert_eq!(w.c.call("PUT", &format!("/api/r/roles/{id}"), Some(json!({"perms":["ar.read"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("PUT", &format!("/api/r/roles/{id}"), Some(json!({"name":"Boss"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(stock(&mut w.c, "Administrator").await["perms"], json!(["*"]));
    // Other standard roles can be changed to suit, and the change works.
    let sid = sales["id"].as_str().unwrap();
    assert_eq!(w.c.call("PUT", &format!("/api/r/roles/{sid}"), Some(json!({"perms":["sales.read"]}))).await.0, StatusCode::OK);
    assert_eq!(stock(&mut w.c, "Sales").await["perms"], json!(["sales.read"]));

    // A role of your own goes when you're done, unless someone still has it.
    let inv = w.c.post("/api/admin/invites", json!({"email":"a@t.example","role_id":mine})).await;
    let (s, v) = w.c.call("DELETE", &format!("/api/r/roles/{mine}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let invite = w.c.get("/api/admin/users").await["invites"][0]["id"].as_str().unwrap().to_string();
    let _ = inv;
    w.c.call("DELETE", &format!("/api/admin/invites/{invite}"), None).await;
    assert_eq!(w.c.call("DELETE", &format!("/api/r/roles/{mine}"), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn what_a_role_is_given_is_what_it_gets() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = w.c.make("roles", json!({"name":"Narrow","perms":["sales.read","screen:items=view","report:ar_aging=none"]})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(&st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"N","password":"correct-horse-battery"})).await;
    assert_eq!(t.call("GET", "/api/r/sales_orders", None).await.0, StatusCode::OK);
    assert_eq!(t.call("POST", "/api/r/sales_orders", Some(json!({}))).await.0, StatusCode::FORBIDDEN, "view means view");
    assert_eq!(t.call("GET", "/api/r/items", None).await.0, StatusCode::OK, "a page given separately");
    assert_eq!(t.call("GET", "/api/r/vendors", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.call("GET", "/api/reports/ar_aging", None).await.0, StatusCode::FORBIDDEN);
}
