use crate::support::*;
use axum::http::StatusCode;
use keelson::AppState;
use serde_json::json;
use std::sync::Arc;

async fn with_role(st: &AppState, w: &mut World, name: &str, perms: Vec<&str>) -> Client {
    let role = w.c.make("roles", json!({"name":name,"perms":perms})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":name,"password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn a_field_can_be_hidden_or_read_only_for_a_role_on_every_route() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut t = with_role(&st, &mut w, "Limited", vec!["ar.*", "reports.read", "field:customers.credit_limit=none", "field:customers.name=view"]).await;
    let c = w.c.make("customers", json!({"code":"S1","name":"Secret Ltd","credit_limit":"7777"})).await;

    // Reading it, one at a time or in a list or a file.
    let one = t.get(&format!("/api/r/customers/{c}")).await;
    assert!(one.get("credit_limit").is_none(), "{one}");
    assert_eq!(one["name"], "Secret Ltd", "a read-only field is still read");
    let list = t.get("/api/r/customers?limit=100").await;
    assert!(!list.to_string().contains("7777"), "{list}");
    let csv = t.get("/api/r/customers/export.csv").await;
    assert!(!csv.to_string().contains("7777") && !csv.to_string().contains("Credit limit"), "{csv}");
    // Nor can it be worked out by filtering or sorting on it.
    let stored = w.c.get(&format!("/api/r/customers/{c}")).await["credit_limit"].to_string().replace('"', "");
    assert_eq!(w.c.get(&format!("/api/r/customers?filter.credit_limit={stored}")).await["total"], json!(1), "the filter works for those who may see it");
    assert_eq!(w.c.get("/api/r/customers?filter.credit_limit=99").await["total"], json!(0));
    let everyone = t.get("/api/r/customers?limit=100").await["total"].clone();
    assert_eq!(t.get(&format!("/api/r/customers?filter.credit_limit={stored}")).await["total"], everyone, "and is ignored for those who may not");
    assert_eq!(t.get("/api/r/customers?filter.credit_limit=99").await["total"], everyone);
    // Nor by searching for it, where the screen searches that field.
    w.c.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"email":"hush@secret.example"}))).await;
    let mut hides_mail = with_role(&st, &mut w, "No mail", vec!["ar.*", "field:customers.email=none"]).await;
    assert_eq!(hides_mail.get("/api/r/customers?q=hush@secret").await["total"], json!(0));
    assert_eq!(t.get("/api/r/customers?q=hush@secret").await["total"], json!(1));
    assert_eq!(hides_mail.get("/api/r/customers?q=Secret%20Ltd").await["total"], json!(1), "the rest still search");
    let (_, _, file) = crate::external::get_bytes(&hides_mail, "/api/r/customers/export.csv?q=hush@secret").await;
    assert!(!String::from_utf8_lossy(&file).contains("Secret Ltd"));
    w.c.make("customers", json!({"code":"A0","name":"Zero","credit_limit":"1"})).await;
    let by_code = t.get("/api/r/customers?sort=code&limit=100").await;
    let by_secret = t.get("/api/r/customers?sort=credit_limit&dir=desc&limit=100").await;
    let order = |v: &serde_json::Value| v["rows"].as_array().unwrap().iter().map(|r| r["code"].clone()).collect::<Vec<_>>();
    let default_order = t.get("/api/r/customers?limit=100").await;
    assert_eq!(order(&by_secret), order(&default_order), "sorting on it is ignored");
    assert_ne!(order(&by_code).first(), None);
    // Nor reported on.
    let sets = t.get("/api/designer/datasets").await;
    let customers = sets["rows"].as_array().unwrap().iter().find(|d| d["key"] == "screen:customers").unwrap();
    assert!(!customers["columns"].to_string().contains("credit_limit"));
    for def in [
        json!({"dataset":"screen:customers","columns":[{"key":"credit_limit"}]}),
        json!({"dataset":"screen:customers","columns":[{"key":"code"}],"filters":[{"key":"credit_limit","op":"gt","value":"7000"}]}),
        json!({"dataset":"screen:customers","columns":[{"key":"credit_limit"}],"sort":"credit_limit"}),
        json!({"dataset":"screen:customers","columns":[],"pivot":{"row":"code","column":"name","value":"credit_limit"}}),
    ] {
        assert_eq!(t.call("POST", "/api/designer/run", Some(def.clone())).await.0, StatusCode::FORBIDDEN, "{def}");
    }
    // And the screen tells the browser, so the form leaves it out.
    assert_eq!(t.get("/api/meta").await["field_rules"], json!({"customers.credit_limit":"none","customers.name":"view"}));

    // Writing: what is sent is ignored, and the rest of the change goes through. The value is still there.
    let (s, _) = t.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"name":"Changed","credit_limit":"1","email":"new@example.com"}))).await;
    assert_eq!(s, StatusCode::OK);
    let after = w.c.get(&format!("/api/r/customers/{c}")).await;
    assert_eq!(after["name"], "Secret Ltd");
    assert_eq!(num(&after["credit_limit"]), d("7777"));
    assert_eq!(after["email"], "new@example.com");
    // The administrator's own view is untouched.
    assert!(w.c.get("/api/r/customers?limit=100").await.to_string().contains("7777"));
    assert_eq!(w.c.get("/api/meta").await["field_rules"], json!({}));
}

fn proxied(st: &AppState) -> AppState {
    let mut cfg = (*st.cfg).clone();
    cfg.trust_proxy = true;
    let mut st = st.clone();
    st.cfg = Arc::new(cfg);
    st
}

#[tokio::test]
async fn a_company_can_limit_where_its_staff_work_from_and_cannot_lock_itself_out() {
    let plain = state().await;
    let st = proxied(&plain);
    let mut w = world(&st).await;
    w.c.forwarded = Some("203.0.113.7".into());
    // Refused: bad ranges, and any list that leaves out the person saving it.
    for ranges in [json!(["nonsense"]), json!(["10.0.0.0/33"]), json!(["198.51.100.0/24"])] {
        assert_eq!(w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":ranges}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{ranges}");
    }
    let mut staff = with_role(&st, &mut w, "Staff", vec!["ar.*"]).await;
    staff.forwarded = Some("198.51.100.20".into());
    let token = w.c.post("/api/admin/tokens", json!({"name":"box"})).await;
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK, "no limit yet");

    assert_eq!(w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":["203.0.113.0/24"]}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/system/allowed-addresses").await["you"], "203.0.113.7");
    assert_eq!(w.c.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN, "off site");
    staff.forwarded = None;
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN, "an address it cannot read does not pass");
    staff.forwarded = Some("203.0.113.99".into());
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK, "on site");

    // An API token is held to the same limit.
    let mut bot = anon(&st);
    bot.bearer = Some(token["token"].as_str().unwrap().to_string());
    bot.forwarded = Some("198.51.100.20".into());
    assert_eq!(bot.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN);
    bot.forwarded = Some("203.0.113.5".into());
    assert_eq!(bot.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);

    // Another company is untouched, and so is its own list.
    let mut other = world(&st).await;
    other.c.forwarded = Some("192.0.2.1".into());
    assert_eq!(other.c.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    // Taking the limit off lets everyone back.
    w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":[]}))).await;
    staff.forwarded = Some("198.51.100.20".into());
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    // Only administrators can change it.
    assert_eq!(staff.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":[]}))).await.0, StatusCode::FORBIDDEN);
    // With no proxy to read addresses from, a limit cannot be set at all.
    let mut bare = world(&plain).await;
    let (s, v) = bare.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":["203.0.113.0/24"]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}
