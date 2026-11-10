use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// A model server that answers whatever it's asked with a page the person may not open, one that doesn't exist and a link
/// of its own, and remembers what it was shown.
async fn stand_in() -> (u16, Arc<Mutex<Vec<String>>>) {
    use axum::{Json, Router, routing::post};
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s = seen.clone();
    let app = Router::new().route("/v1/chat/completions", post(move |Json(b): Json<Value>| {
        let s = s.clone();
        async move {
            s.lock().unwrap().push(b["messages"][0]["content"].as_str().unwrap_or("").to_string());
            let reply = json!({"answer": "Go to r:payroll_employees, or see [this](http://evil.example) and Bills.", "pages": ["r:payroll_employees", "r:ap_bills", "made:up"], "sure": true});
            Json(json!({"choices": [{"message": {"content": reply.to_string()}}]}))
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, seen)
}

fn cfg(st: &keelson::AppState, f: impl FnOnce(&mut keelson::config::Config)) -> keelson::AppState {
    let mut s = st.clone();
    let mut c = (*s.cfg).clone();
    f(&mut c);
    s.cfg = Arc::new(c);
    s
}

async fn someone(st: &keelson::AppState, w: &mut World, perms: Vec<&str>) -> Client {
    let role = w.c.make("roles", json!({"name":format!("Role {}", uuid::Uuid::new_v4()),"perms":perms})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Someone","password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn the_assistant_only_ever_links_pages_the_person_can_open() {
    let (port, seen) = stand_in().await;
    let st = cfg(&state().await, |c| {
        c.ai_url = Some(format!("http://127.0.0.1:{port}"));
        c.ai_model = Some("test".into());
    });
    let mut w = world(&st).await;
    let ask = json!({"question":"How do I pay a supplier?","page":"#/r/ap_bills"});

    // Off until an administrator turns it on.
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], false);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(ask.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], true);

    let a = w.c.post("/api/assistant", ask.clone()).await;
    let ids: Vec<&str> = a["links"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str()).collect();
    assert!(ids.contains(&"r:ap_bills") && ids.contains(&"r:payroll_employees"), "an administrator can open both: {a}");
    assert!(!ids.contains(&"made:up"), "a page that doesn't exist never shows");
    let text = a["answer"].as_str().unwrap();
    assert!(!text.contains("http") && !text.contains("r:payroll_employees"), "no links of its own, and pages by their names: {text}");
    assert!(text.contains("Payroll employees"));

    // Someone who only sells is never shown other areas, and nothing from them gets through even if the model names them.
    let mut seller = someone(&st, &mut w, vec!["sales.*"]).await;
    let a = seller.post("/api/assistant", ask.clone()).await;
    assert!(a["links"].as_array().unwrap().is_empty(), "{a}");
    let shown = seen.lock().unwrap().last().cloned().unwrap();
    assert!(!shown.contains("r:payroll_employees") && !shown.contains("r:ap_bills") && !shown.contains("page:users"), "the model was only told about what they can open");
    seller.post("/api/assistant", json!({"question":"Where do I enter a sales order?"})).await;
    assert!(seen.lock().unwrap().last().unwrap().contains("r:sales_orders"), "but does hear about their own area");

    // Only staff, and nothing about the model files unless this is someone's own server.
    let s = w.c.get("/api/admin/assistant").await;
    assert_eq!(s["manage"], false);
    assert_eq!(w.c.call("POST", "/api/admin/assistant/download", Some(json!({"model":"qwen3.5-9b"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(seller.call("PUT", "/api/admin/assistant", Some(json!({"on":false}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(json!({"question":"x".repeat(600)}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Another company has it off until its own administrator decides.
    let mut other = company(&st, "GBP").await;
    assert_eq!(other.get("/api/meta").await["features"]["assistant"], false);
}

#[tokio::test]
async fn without_an_engine_there_is_no_assistant() {
    let st = state().await;
    let mut w = world(&st).await;
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], false);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(json!({"question":"hello"}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to answer with");
}
