use crate::support::*;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Stands in for Microsoft and Google, keeping what it was sent and following the published shapes.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Log>>);

#[derive(Default)]
struct Log {
    token_calls: Vec<HashMap<String, String>>,
    sent: Vec<(String, String, Value)>,
    refuse_refresh: bool,
    no_refresh_token: bool,
    fail_send: Option<u16>,
    reject_once: bool,
    access: String,
}

async fn fake_provider() -> (String, Fake) {
    let fake = Fake::default();
    fake.0.lock().unwrap().access = "access-1".into();
    let token = |f: Fake| {
        move |Form(form): Form<HashMap<String, String>>| {
            let f = f.clone();
            async move {
                let mut l = f.0.lock().unwrap();
                l.token_calls.push(form.clone());
                if form["grant_type"] == "refresh_token" && l.refuse_refresh {
                    return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_grant"})));
                }
                let n = l.token_calls.len();
                l.access = format!("access-{n}");
                let mut t = json!({"access_token":l.access,"expires_in":3600});
                if !l.no_refresh_token {
                    t["refresh_token"] = json!(format!("refresh-{n}"));
                }
                (StatusCode::OK, Json(t))
            }
        }
    };
    let send = |f: Fake, which: &'static str, ok: StatusCode| {
        move |h: axum::http::HeaderMap, Json(b): Json<Value>| {
            let f = f.clone();
            async move {
                let mut l = f.0.lock().unwrap();
                let bearer = h["authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_string();
                if l.reject_once {
                    l.reject_once = false;
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error":{"message":"expired"}})));
                }
                if bearer != l.access {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error":{"message":"wrong token"}})));
                }
                if let Some(code) = l.fail_send {
                    return (StatusCode::from_u16(code).unwrap(), Json(json!({"error":{"message":"Mailbox full"}})));
                }
                l.sent.push((which.to_string(), bearer, b));
                (ok, Json(Value::Null))
            }
        }
    };
    let app = Router::new()
        .route("/microsoft/token", post(token(fake.clone())))
        .route("/google/token", post(token(fake.clone())))
        .route("/microsoft/whoami", get(|| async { Json(json!({"mail":null,"userPrincipalName":"invoices@company.example"})) }))
        .route("/google/whoami", get(|| async { Json(json!({"email":"accounts@company.example"})) }))
        .route("/microsoft/send", post(send(fake.clone(), "microsoft", StatusCode::ACCEPTED)))
        .route("/google/send", post(send(fake.clone(), "google", StatusCode::OK)));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (base, fake)
}

async fn mail_state(base: &str) -> keelson::AppState {
    let mut st = state().await;
    let mut cfg = (*st.cfg).clone();
    cfg.mail_api_base = Some(base.to_string());
    cfg.public_origin = Some("https://erp.example".into());
    st.cfg = Arc::new(cfg);
    st.vault = keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap();
    st
}

fn query(url: &str) -> HashMap<String, String> {
    reqwest::Url::parse(url).unwrap().query_pairs().into_owned().collect()
}

async fn connect(w: &mut World, provider: &str) -> HashMap<String, String> {
    w.c.call("PUT", "/api/admin/mailbox", Some(json!({"provider":provider,"client_id":"app-1","client_secret":"shh"}))).await;
    let r = w.c.post("/api/admin/mailbox/connect", json!({})).await;
    let q = query(r["url"].as_str().unwrap());
    let (s, b) = w.c.call("GET", &format!("/api/mailbox/callback?code=the-code&state={}", q["state"]), None).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
    q
}

#[tokio::test]
async fn microsoft_sign_in_asks_for_the_right_things_and_keeps_only_what_it_should() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    // Needs the app details first, and the secret to go with them.
    let (s, _) = w.c.call("POST", "/api/admin/mailbox/connect", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = w.c.call("PUT", "/api/admin/mailbox", Some(json!({"provider":"microsoft","client_id":"app-1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = w.c.call("PUT", "/api/admin/mailbox", Some(json!({"provider":"microsoft","client_id":"app-1","client_secret":"shh","directory":"x/../../evil"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let q = connect(&mut w, "microsoft").await;
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["response_mode"], "query");
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["redirect_uri"], "https://erp.example/api/mailbox/callback");
    for s in ["offline_access", "Mail.Send", "User.Read"] {
        assert!(q["scope"].contains(s), "{}", q["scope"]);
    }
    assert!(!q["scope"].contains("Mail.Read"), "reading mail is not needed");
    let call = fake.0.lock().unwrap().token_calls[0].clone();
    assert_eq!(call["grant_type"], "authorization_code");
    assert_eq!(call["code"], "the-code");
    assert_eq!(call["client_secret"], "shh");
    assert_eq!(call["redirect_uri"], q["redirect_uri"]);
    use sha2::Digest;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(call["code_verifier"].as_bytes()));
    assert_eq!(challenge, q["code_challenge"], "the verifier proves it was us");
    let shown = w.c.get("/api/admin/mailbox").await;
    assert_eq!(shown["mailbox"]["address"], "invoices@company.example");
    assert_eq!(shown["mailbox"]["status"], "connected");
    let text = shown.to_string();
    assert!(!text.contains("shh") && !text.contains("refresh") && !text.contains("access-"), "{text}");
    // Stored encrypted.
    let raw: (String, String, String) = {
        let mut tx = keelson::db::tenant_tx(&st.pool, w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap(), uuid::Uuid::nil()).await.unwrap();
        sqlx::query_as("select client_secret_enc, refresh_token_enc, access_token_enc from mailboxes").fetch_one(&mut *tx).await.unwrap()
    };
    assert!(!raw.0.contains("shh") && !raw.1.contains("refresh") && !raw.2.contains("access"), "{raw:?}");
}

#[tokio::test]
async fn invoices_go_out_from_the_companys_mailbox_with_the_pdf() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    assert_eq!(w.c.get("/api/meta").await["features"]["email"], false, "no mail server and no mailbox");
    connect(&mut w, "microsoft").await;
    assert_eq!(w.c.get("/api/meta").await["features"]["email"], true);
    let (party, item) = (w.customer.clone(), w.service.clone());
    let inv = w.c.make("ar_invoices", json!({"party_id":party,"lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    let sent = fake.0.lock().unwrap().sent.clone();
    assert_eq!(sent.len(), 1);
    let m = &sent[0].2["message"];
    assert_eq!(sent[0].0, "microsoft");
    assert_eq!(m["toRecipients"][0]["emailAddress"]["address"], "customer@example.com");
    assert_eq!(m["body"]["contentType"], "Text");
    let a = &m["attachments"][0];
    assert_eq!(a["@odata.type"], "#microsoft.graph.fileAttachment");
    assert_eq!(a["contentType"], "application/pdf");
    let pdf = base64::engine::general_purpose::STANDARD.decode(a["contentBytes"].as_str().unwrap()).unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    assert_eq!(fake.0.lock().unwrap().token_calls.len(), 1, "the access still good is used");
}

#[tokio::test]
async fn gmail_gets_a_whole_message_from_the_mailbox() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    let q = connect(&mut w, "google").await;
    assert_eq!(q["access_type"], "offline");
    assert!(q["prompt"].contains("consent"));
    assert!(q["scope"].contains("gmail.send") && q["scope"].contains("email"));
    assert_eq!(w.c.get("/api/admin/mailbox").await["mailbox"]["address"], "accounts@company.example");
    w.c.post("/api/admin/mailbox/test", json!({"to":"someone@example.com"})).await;
    let sent = fake.0.lock().unwrap().sent.clone();
    assert_eq!(sent[0].0, "google");
    let raw = sent[0].2["raw"].as_str().unwrap();
    let text = String::from_utf8(base64::engine::general_purpose::URL_SAFE.decode(raw).unwrap()).unwrap();
    assert!(text.contains("From: accounts@company.example"), "{text}");
    assert!(text.contains("To: someone@example.com"));
    assert!(text.contains("Subject: Test from Keelson"));
}

#[tokio::test]
async fn access_is_renewed_and_a_revoked_mailbox_stops_out_loud() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    connect(&mut w, "microsoft").await;
    // Expired: renewed first, with the new refresh token kept.
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("update mailboxes set access_expires_at = now() - interval '1 hour'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    w.c.post("/api/admin/mailbox/test", json!({"to":"a@example.com"})).await;
    {
        let l = fake.0.lock().unwrap();
        assert_eq!(l.token_calls.len(), 2);
        assert_eq!(l.token_calls[1]["grant_type"], "refresh_token");
        assert_eq!(l.token_calls[1]["refresh_token"], "refresh-1");
        assert_eq!(l.sent.len(), 1);
    }
    // Withdrawn early: one fresh try, using the replacement.
    fake.0.lock().unwrap().reject_once = true;
    w.c.post("/api/admin/mailbox/test", json!({"to":"b@example.com"})).await;
    {
        let l = fake.0.lock().unwrap();
        assert_eq!(l.token_calls[2]["refresh_token"], "refresh-2");
        assert_eq!(l.sent.len(), 2);
    }
    // A refusal is reported, not swallowed.
    fake.0.lock().unwrap().fail_send = Some(403);
    let (s, m) = w.c.call("POST", "/api/admin/mailbox/test", Some(json!({"to":"c@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("Mailbox full"), "{m}");
    assert!(w.c.get("/api/admin/mailbox").await["mailbox"]["last_error"].to_string().contains("Mailbox full"));
    fake.0.lock().unwrap().fail_send = None;
    // Access withdrawn for good: nothing goes out by another route, and the screen says what to do.
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("update mailboxes set access_expires_at = now() - interval '1 hour'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    fake.0.lock().unwrap().refuse_refresh = true;
    let before = fake.0.lock().unwrap().sent.len();
    let (s, m) = w.c.call("POST", "/api/admin/mailbox/test", Some(json!({"to":"d@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("connecting again"), "{m}");
    assert_eq!(w.c.get("/api/admin/mailbox").await["mailbox"]["status"], "needs_reconnecting");
    assert_eq!(fake.0.lock().unwrap().sent.len(), before);
    // It doesn't keep knocking either, until someone has connected it again.
    let calls = fake.0.lock().unwrap().token_calls.len();
    let (s, _) = w.c.call("POST", "/api/admin/mailbox/test", Some(json!({"to":"d@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(fake.0.lock().unwrap().token_calls.len(), calls);
    assert_eq!(w.c.get("/api/meta").await["features"]["email"], true, "still shown, so sending fails where it can be seen");
    // Connecting again puts it right.
    fake.0.lock().unwrap().refuse_refresh = false;
    connect(&mut w, "microsoft").await;
    w.c.post("/api/admin/mailbox/test", json!({"to":"e@example.com"})).await;
    assert_eq!(fake.0.lock().unwrap().sent.len(), before + 1);
    // Disconnecting forgets everything.
    w.c.call("DELETE", "/api/admin/mailbox", None).await;
    assert!(w.c.get("/api/admin/mailbox").await["mailbox"].is_null());
}

#[tokio::test]
async fn a_sign_in_only_counts_if_it_was_started_here_and_by_an_administrator() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    w.c.call("PUT", "/api/admin/mailbox", Some(json!({"provider":"microsoft","client_id":"app-1","client_secret":"shh"}))).await;
    let r = w.c.post("/api/admin/mailbox/connect", json!({})).await;
    let state_value = query(r["url"].as_str().unwrap())["state"].clone();
    // Wrong state: nothing is exchanged.
    let (s, _) = w.c.call("GET", "/api/mailbox/callback?code=evil&state=guess", None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Another company can't finish it, signed in or not.
    let mut other = world(&st).await;
    let (s, _) = other.c.call("GET", &format!("/api/mailbox/callback?code=evil&state={state_value}"), None).await;
    assert_ne!(s, StatusCode::SEE_OTHER);
    let mut anon = w.c.clone();
    anon.cookie = None;
    let (s, _) = anon.call("GET", &format!("/api/mailbox/callback?code=evil&state={state_value}"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(fake.0.lock().unwrap().token_calls.len(), 0);
    // A refused sign-in is reported on the screen.
    let (s, _) = w.c.call("GET", &format!("/api/mailbox/callback?error=access_denied&state={state_value}"), None).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let shown = w.c.get("/api/admin/mailbox").await;
    assert_eq!(shown["mailbox"]["status"], "not_connected");
    assert!(shown["mailbox"]["last_error"].to_string().contains("access_denied"));
    // A state is good once.
    let (s, _) = w.c.call("GET", &format!("/api/mailbox/callback?code=x&state={state_value}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Google without lasting access isn't connected at all.
    fake.0.lock().unwrap().no_refresh_token = true;
    let r = w.c.post("/api/admin/mailbox/connect", json!({})).await;
    let st2 = query(r["url"].as_str().unwrap())["state"].clone();
    w.c.call("GET", &format!("/api/mailbox/callback?code=x&state={st2}"), None).await;
    let shown = w.c.get("/api/admin/mailbox").await;
    assert_eq!(shown["mailbox"]["status"], "not_connected");
    assert!(shown["mailbox"]["last_error"].to_string().contains("lasting access"), "{shown}");
}

#[tokio::test]
async fn without_a_mailbox_the_servers_mail_is_used_and_another_companys_stays_its_own() {
    let (base, fake) = fake_provider().await;
    let plain = mail_state(&base).await;
    let mut st = plain.clone();
    let captured = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(captured.clone());
    let mut a = world(&plain).await;
    connect(&mut a, "microsoft").await;
    let mut b = world(&plain).await;
    a.c.app = keelson::router(st.clone());
    b.c.app = keelson::router(st.clone());
    b.c.call("PUT", "/api/admin/mailbox", Some(json!({"provider":"google","client_id":"x","client_secret":"y"}))).await;
    assert!(b.c.get("/api/admin/mailbox").await["mailbox"]["address"].is_null());
    // B saved details but never connected: the server's mail still serves it, not A's mailbox.
    let (s, m) = b.c.call("POST", "/api/admin/mailbox/test", Some(json!({"to":"x@example.com"}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(captured.lock().unwrap().len(), 1);
    assert_eq!(fake.0.lock().unwrap().sent.len(), 0);
    a.c.post("/api/admin/mailbox/test", json!({"to":"y@example.com"})).await;
    assert_eq!(fake.0.lock().unwrap().sent.len(), 1);
    assert_eq!(captured.lock().unwrap().len(), 1);
    // Only administrators see or change it.
    let (mut clerk, _) = crate::access::with_perms(&plain, &mut b.c, json!(["ar.*"])).await;
    assert_eq!(clerk.call("GET", "/api/admin/mailbox", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", "/api/admin/mailbox/test", Some(json!({"to":"z@example.com"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("DELETE", "/api/admin/mailbox", None).await.0, StatusCode::FORBIDDEN);
}

/// Sign-in mail comes from the server. Everything a company sends has to go through its mailbox.
#[test]
fn company_mail_only_ever_goes_through_the_mailbox() {
    for (name, source) in [
        ("documents", include_str!("../../src/documents.rs")),
        ("actions", include_str!("../../src/actions.rs")),
        ("rfq", include_str!("../../src/rfq.rs")),
        ("depth", include_str!("../../src/depth.rs")),
        ("scenarios", include_str!("../../src/scenarios.rs")),
        ("automation", include_str!("../../src/automation.rs")),
        ("workflow", include_str!("../../src/workflow.rs")),
    ] {
        assert!(!source.contains("mailer."), "{name} sends mail around the company's mailbox");
    }
}
