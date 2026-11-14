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

async fn add(w: &mut World, name: &str, provider: &str) -> String {
    let r = w.c.post("/api/admin/email-accounts", json!({"name":name,"provider":provider,"client_id":"app-1","client_secret":"shh"})).await;
    r["id"].as_str().unwrap().to_string()
}

async fn account(w: &mut World) -> Value {
    w.c.get("/api/admin/email-accounts").await["accounts"][0].clone()
}

async fn first_id(w: &mut World) -> String {
    account(w).await["id"].as_str().unwrap().to_string()
}

async fn connect(w: &mut World, provider: &str) -> HashMap<String, String> {
    let existing = w.c.get("/api/admin/email-accounts").await["accounts"].as_array().unwrap().iter().find(|a| a["provider"] == provider).map(|a| a["id"].as_str().unwrap().to_string());
    let id = match existing {
        Some(i) => i,
        None => add(w, "Main", provider).await,
    };
    let r = w.c.post(&format!("/api/admin/email-accounts/{id}/connect"), json!({})).await;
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
    let (s, _) = w.c.call("POST", "/api/admin/email-accounts", Some(json!({"name":"Main","provider":"microsoft","client_id":"app-1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = w.c.call("POST", "/api/admin/email-accounts", Some(json!({"name":"Main","provider":"microsoft","client_id":"app-1","client_secret":"shh","directory":"x/../../evil"}))).await;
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
    let shown = w.c.get("/api/admin/email-accounts").await;
    assert_eq!(shown["accounts"][0]["address"], "invoices@company.example");
    assert_eq!(shown["accounts"][0]["status"], "connected");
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
    // Formatted unless the company says otherwise: its name across the top, and nothing in the words taken as markup.
    assert_eq!(m["body"]["contentType"], "HTML");
    let page = m["body"]["content"].as_str().unwrap();
    assert!(page.starts_with("<!doctype html>") && page.contains(">Test Co</td>") && page.contains("color-scheme"), "{page}");
    let a = &m["attachments"][0];
    assert_eq!(a["@odata.type"], "#microsoft.graph.fileAttachment");
    assert_eq!(a["contentType"], "application/pdf");
    let pdf = base64::engine::general_purpose::STANDARD.decode(a["contentBytes"].as_str().unwrap()).unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    assert_eq!(fake.0.lock().unwrap().token_calls.len(), 1, "the access still good is used");
    // Someone in this one company who forgets their password hears from the company's own address too.
    let email = w.c.get("/api/me").await["email"].as_str().unwrap().to_string();
    crate::support::anon(&st).post("/api/auth/forgot", json!({"email":email})).await;
    let sent = fake.0.lock().unwrap().sent.clone();
    assert_eq!(sent.len(), 2);
    let m = &sent[1].2["message"];
    assert_eq!(m["toRecipients"][0]["emailAddress"]["address"], email.as_str());
    assert!(m["body"]["content"].as_str().unwrap().contains("<a href=\"https://erp.example/#/reset/"), "the link is one to press: {m}");
    // Once the company has a logo it heads the page, travelling inside the message, and the invoice still follows it.
    let jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 20, 0, 40, 3, 0, 0, 0, 0xff, 0xd9];
    let req = axum::http::Request::builder().method("PUT").uri("/api/admin/branding/logo").header(axum::http::header::COOKIE, w.c.cookie.clone().unwrap()).header(axum::http::header::HOST, "erp.test").body(axum::body::Body::from(jpeg.clone())).unwrap();
    assert_eq!(tower::ServiceExt::oneshot(w.c.app.clone(), req).await.unwrap().status(), StatusCode::OK);
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    let sent = fake.0.lock().unwrap().sent.clone();
    let m = &sent[2].2["message"];
    assert!(m["body"]["content"].as_str().unwrap().contains("<img src=\"cid:company-logo\"") && m["body"]["content"].as_str().unwrap().contains(">Test Co</td>"), "{m}");
    assert_eq!((&m["attachments"][0]["isInline"], &m["attachments"][0]["contentId"], &m["attachments"][0]["contentType"]), (&json!(true), &json!("company-logo"), &json!("image/jpeg")));
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(m["attachments"][0]["contentBytes"].as_str().unwrap()).unwrap(), jpeg);
    assert_eq!(m["attachments"][1]["contentType"], "application/pdf");
    // A company that wants plain text gets the words alone, from then on.
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"email_format":"fancy"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.post("/api/admin/company", json!({"email_format":"plain"})).await;
    assert_eq!(w.c.get("/api/admin/email-accounts").await["email_format"], "plain");
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    let sent = fake.0.lock().unwrap().sent.clone();
    let m = &sent[3].2["message"];
    assert_eq!(m["body"]["contentType"], "Text");
    assert!(!m["body"]["content"].as_str().unwrap().contains('<'), "{m}");
    assert_eq!(m["attachments"][0]["contentType"], "application/pdf");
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
    assert_eq!(account(&mut w).await["address"], "accounts@company.example");
    let id = first_id(&mut w).await;
    w.c.post(&format!("/api/admin/email-accounts/{id}/test"), json!({"to":"someone@example.com"})).await;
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
    let id = first_id(&mut w).await;
    let test = format!("/api/admin/email-accounts/{id}/test");
    // Expired: renewed first, with the new refresh token kept.
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("update mailboxes set access_expires_at = now() - interval '1 hour'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    w.c.post(&test, json!({"to":"a@example.com"})).await;
    {
        let l = fake.0.lock().unwrap();
        assert_eq!(l.token_calls.len(), 2);
        assert_eq!(l.token_calls[1]["grant_type"], "refresh_token");
        assert_eq!(l.token_calls[1]["refresh_token"], "refresh-1");
        assert_eq!(l.sent.len(), 1);
    }
    // Withdrawn early: one fresh try, using the replacement.
    fake.0.lock().unwrap().reject_once = true;
    w.c.post(&test, json!({"to":"b@example.com"})).await;
    {
        let l = fake.0.lock().unwrap();
        assert_eq!(l.token_calls[2]["refresh_token"], "refresh-2");
        assert_eq!(l.sent.len(), 2);
    }
    // A refusal is reported, not swallowed.
    fake.0.lock().unwrap().fail_send = Some(403);
    let (s, m) = w.c.call("POST", &test, Some(json!({"to":"c@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("Mailbox full"), "{m}");
    assert!(account(&mut w).await["last_error"].to_string().contains("Mailbox full"));
    fake.0.lock().unwrap().fail_send = None;
    // Access withdrawn for good: nothing goes out by another route, and the screen says what to do.
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("update mailboxes set access_expires_at = now() - interval '1 hour'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    fake.0.lock().unwrap().refuse_refresh = true;
    let before = fake.0.lock().unwrap().sent.len();
    let (s, m) = w.c.call("POST", &test, Some(json!({"to":"d@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("connecting again"), "{m}");
    assert_eq!(account(&mut w).await["status"], "needs_reconnecting");
    assert_eq!(fake.0.lock().unwrap().sent.len(), before);
    // It doesn't keep knocking either, until someone has connected it again.
    let calls = fake.0.lock().unwrap().token_calls.len();
    let (s, _) = w.c.call("POST", &test, Some(json!({"to":"d@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(fake.0.lock().unwrap().token_calls.len(), calls);
    assert_eq!(w.c.get("/api/meta").await["features"]["email"], true, "still shown, so sending fails where it can be seen");
    // Connecting again puts it right.
    fake.0.lock().unwrap().refuse_refresh = false;
    connect(&mut w, "microsoft").await;
    w.c.post(&test, json!({"to":"e@example.com"})).await;
    assert_eq!(fake.0.lock().unwrap().sent.len(), before + 1);
    // Disconnecting forgets everything.
    w.c.call("DELETE", &format!("/api/admin/email-accounts/{id}"), None).await;
    assert_eq!(w.c.get("/api/admin/email-accounts").await["accounts"], json!([]));
}

#[tokio::test]
async fn a_sign_in_only_counts_if_it_was_started_here_and_by_an_administrator() {
    let (base, fake) = fake_provider().await;
    let st = mail_state(&base).await;
    let mut w = world(&st).await;
    let id = add(&mut w, "Main", "microsoft").await;
    let r = w.c.post(&format!("/api/admin/email-accounts/{id}/connect"), json!({})).await;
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
    let shown = account(&mut w).await;
    assert_eq!(shown["status"], "not_connected");
    assert!(shown["last_error"].to_string().contains("access_denied"));
    // A state is good once.
    let (s, _) = w.c.call("GET", &format!("/api/mailbox/callback?code=x&state={state_value}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Google without lasting access isn't connected at all.
    fake.0.lock().unwrap().no_refresh_token = true;
    let r = w.c.post(&format!("/api/admin/email-accounts/{id}/connect"), json!({})).await;
    let st2 = query(r["url"].as_str().unwrap())["state"].clone();
    w.c.call("GET", &format!("/api/mailbox/callback?code=x&state={st2}"), None).await;
    let shown = account(&mut w).await;
    assert_eq!(shown["status"], "not_connected");
    assert!(shown["last_error"].to_string().contains("lasting access"), "{shown}");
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
    let bid = add(&mut b, "Not ready", "google").await;
    assert!(account(&mut b).await["address"].is_null());
    // B saved details but never connected: the server's mail still serves it, not A's mailbox.
    let inv = {
        let (p, i) = (b.customer.clone(), b.service.clone());
        let inv = b.c.make("ar_invoices", json!({"party_id":p,"lines":[{"item_id":i,"description":"X","qty":"1","unit_price":"5"}]})).await;
        b.c.act("ar_invoices", &inv, "release", json!({})).await;
        inv
    };
    b.c.act("ar_invoices", &inv, "email", json!({"to":"x@example.com"})).await;
    assert_eq!(captured.lock().unwrap().len(), 1);
    let (s, _) = b.c.call("POST", &format!("/api/admin/email-accounts/{bid}/test"), Some(json!({"to":"x@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "testing an account that isn't connected says so");
    assert_eq!(fake.0.lock().unwrap().sent.len(), 0);
    let aid = first_id(&mut a).await;
    a.c.post(&format!("/api/admin/email-accounts/{aid}/test"), json!({"to":"y@example.com"})).await;
    assert_eq!(fake.0.lock().unwrap().sent.len(), 1);
    assert_eq!(captured.lock().unwrap().len(), 1);
    // Only administrators see or change it.
    let (mut clerk, _) = crate::access::with_perms(&plain, &mut b.c, json!(["ar.*"])).await;
    assert_eq!(clerk.call("GET", "/api/admin/email-accounts", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", &format!("/api/admin/email-accounts/{bid}/test"), Some(json!({"to":"z@example.com"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("DELETE", &format!("/api/admin/email-accounts/{bid}"), None).await.0, StatusCode::FORBIDDEN);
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

/// A stand-in mail server that talks just enough SMTP to take a message, and keeps what it's given.
async fn fake_smtp() -> (u16, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let got = Arc::new(Mutex::new(vec![]));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let keep = got.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = l.accept().await.unwrap();
            let keep = keep.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                let mut data = false;
                let mut text = String::new();
                while let Ok(Some(line)) = lines.next_line().await {
                    if data {
                        if line == "." {
                            keep.lock().unwrap().push(std::mem::take(&mut text));
                            data = false;
                            w.write_all(b"250 ok\r\n").await.unwrap();
                        } else {
                            text.push_str(&line);
                            text.push('\n');
                        }
                        continue;
                    }
                    let up = line.to_uppercase();
                    let reply: &[u8] = if up.starts_with("EHLO") { b"250-fake\r\n250 AUTH PLAIN LOGIN\r\n" } else if up.starts_with("AUTH") { keep.lock().unwrap().push(line.clone()); b"235 ok\r\n" } else if up.starts_with("DATA") { data = true; b"354 go\r\n" } else if up.starts_with("QUIT") { b"221 bye\r\n" } else { b"250 ok\r\n" };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (port, got)
}

async fn released_invoice(w: &mut World) -> String {
    let (p, i) = (w.customer.clone(), w.service.clone());
    let inv = w.c.make("ar_invoices", json!({"party_id":p,"lines":[{"item_id":i,"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    inv
}

async fn smtp_state(base: &str) -> keelson::AppState {
    let mut st = mail_state(base).await;
    let mut cfg = (*st.cfg).clone();
    cfg.allow_private_urls = true;
    st.cfg = Arc::new(cfg);
    st
}

async fn smtp(w: &mut World, name: &str, address: &str, port: u16) -> String {
    let r = w.c.post("/api/admin/email-accounts", json!({"name":name,"provider":"smtp","address":address,"smtp_host":"127.0.0.1","smtp_port":port,"smtp_user":"u","smtp_password":"hunter22"})).await;
    r["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn each_kind_of_email_goes_from_its_own_account() {
    let (base, _fake) = fake_provider().await;
    let st = smtp_state(&base).await;
    let (port, got) = fake_smtp().await;
    let mut w = world(&st).await;
    let main = smtp(&mut w, "Main", "hello@company.example", port).await;
    let bills = smtp(&mut w, "Invoices", "invoices@company.example", port).await;
    let buying = smtp(&mut w, "Purchasing", "purchasing@company.example", port).await;
    let listed = w.c.get("/api/admin/email-accounts").await;
    assert_eq!(listed["accounts"][0]["is_default"], true, "the first one added is the default");
    assert!(!listed.to_string().contains("hunter22"));
    // Nothing chosen: everything goes from the default.
    let inv = released_invoice(&mut w).await;
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    let sent = |g: &Arc<Mutex<Vec<String>>>| g.lock().unwrap().iter().rfind(|x| x.contains("From:")).cloned().unwrap_or_default();
    assert!(sent(&got).contains("From: hello@company.example"), "{}", sent(&got));
    // Chosen by task.
    w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"invoices","mailbox_id":bills}))).await;
    w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"purchasing","mailbox_id":buying}))).await;
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    assert!(sent(&got).contains("From: invoices@company.example"), "{}", sent(&got));
    let (v, it, wh) = (w.vendor.clone(), w.widget.clone(), w.wh.clone());
    w.c.make("email_templates", json!({"name":"PO","resource":"purchase_orders","subject":"Order {{number}}","body":"Please supply these."})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":v,"warehouse_id":wh,"lines":[{"item_id":it,"qty":"1","unit_price":"5"}]})).await;
    w.c.act("purchase_orders", &po, "send_email", json!({"to":"vendor@example.com"})).await;
    assert!(sent(&got).contains("From: purchasing@company.example"), "{}", sent(&got));
    assert!(sent(&got).contains("application/pdf"), "the order goes with it");
    // Back to default, and removing an account clears what pointed at it.
    w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"invoices","mailbox_id":null}))).await;
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    assert!(sent(&got).contains("From: hello@company.example"));
    w.c.call("DELETE", &format!("/api/admin/email-accounts/{buying}"), None).await;
    w.c.act("purchase_orders", &po, "send_email", json!({"to":"vendor@example.com"})).await;
    assert!(sent(&got).contains("From: hello@company.example"));
    // The default can move, and removing it hands over.
    w.c.post(&format!("/api/admin/email-accounts/{bills}/default"), json!({})).await;
    w.c.act("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    assert!(sent(&got).contains("From: invoices@company.example"));
    w.c.call("DELETE", &format!("/api/admin/email-accounts/{bills}"), None).await;
    assert_eq!(w.c.get("/api/admin/email-accounts").await["accounts"][0]["id"], main.as_str());
    assert_eq!(w.c.get("/api/admin/email-accounts").await["accounts"][0]["is_default"], true);
    // What went out is on record, against the right address.
    let log = w.c.get("/api/r/email_log?limit=50").await;
    assert!(log["total"].as_i64().unwrap() >= 5, "{log}");
    assert!(log["rows"].as_array().unwrap().iter().any(|r| r["from_address"] == "purchasing@company.example" && r["to_address"] == "vendor@example.com" && r["status"] == "sent"));
    // Bad routes are refused, and another company's account can't be used.
    assert_eq!(w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"nonsense","mailbox_id":null}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut other = world(&st).await;
    assert_eq!(other.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"invoices","mailbox_id":main}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(other.c.call("DELETE", &format!("/api/admin/email-accounts/{main}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other.c.call("POST", &format!("/api/admin/email-accounts/{main}/test"), Some(json!({"to":"a@example.com"}))).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_chosen_account_that_cant_send_says_so_and_nothing_goes_another_way() {
    let (base, fake) = fake_provider().await;
    let plain = smtp_state(&base).await;
    let mut st = plain.clone();
    let captured = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(captured.clone());
    let mut w = world(&plain).await;
    let unconnected = add(&mut w, "Invoices", "microsoft").await;
    w.c.app = keelson::router(st.clone());
    w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"invoices","mailbox_id":unconnected}))).await;
    let inv = released_invoice(&mut w).await;
    let (s, m) = w.c.act_raw("ar_invoices", &inv, "email", json!({"to":"c@example.com"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert_eq!(captured.lock().unwrap().len(), 0, "the server's address isn't quietly used instead");
    assert_eq!(fake.0.lock().unwrap().sent.len(), 0);
    let log = w.c.get("/api/r/email_log").await;
    assert_eq!(log["rows"][0]["status"], "failed", "{log}");
    assert!(log["rows"][0]["error"].to_string().contains("connected"), "{log}");
}

#[tokio::test]
async fn smtp_accounts_keep_their_password_and_stay_off_the_private_network() {
    let (base, _fake) = fake_provider().await;
    let st = smtp_state(&base).await;
    let (port, got) = fake_smtp().await;
    let mut w = world(&st).await;
    for bad in [json!({"name":"A","provider":"smtp"}), json!({"name":"A","provider":"smtp","address":"nope","smtp_host":"h","smtp_password":"p"}), json!({"name":"A","provider":"smtp","address":"a@b.c","smtp_password":"p"}), json!({"name":"A","provider":"smtp","address":"a@b.c","smtp_host":"h"}), json!({"name":" ","provider":"smtp"}), json!({"name":"A","provider":"fax"})] {
        assert_eq!(w.c.call("POST", "/api/admin/email-accounts", Some(bad.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let id = smtp(&mut w, "Main", "hello@company.example", port).await;
    // Editing without typing the password keeps it: the login still works.
    let (s, m) = w.c.call("PUT", &format!("/api/admin/email-accounts/{id}"), Some(json!({"name":"Renamed","provider":"smtp","address":"hello@company.example","smtp_host":"127.0.0.1","smtp_port":port,"smtp_user":"u"}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    w.c.post(&format!("/api/admin/email-accounts/{id}/test"), json!({"to":"x@example.com"})).await;
    use base64::Engine;
    let auth = got.lock().unwrap().iter().find(|l| l.to_uppercase().starts_with("AUTH")).cloned().unwrap();
    let tail = auth.split_whitespace().last().unwrap();
    let decoded = base64::engine::general_purpose::STANDARD.decode(tail).unwrap();
    assert!(String::from_utf8_lossy(&decoded).contains("hunter22"), "{auth}");
    // Stored encrypted.
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
    let stored: String = sqlx::query_scalar("select smtp_password_enc from mailboxes").fetch_one(&mut *tx).await.unwrap();
    assert!(!stored.contains("hunter22"));
    drop(tx);
    // Without the test server's permission, a private address is refused.
    let (base2, _f2) = fake_provider().await;
    let locked = mail_state(&base2).await;
    let mut l = world(&locked).await;
    let lid = smtp(&mut l, "Inside", "a@b.example", port).await;
    let (s, m) = l.c.call("POST", &format!("/api/admin/email-accounts/{lid}/test"), Some(json!({"to":"x@example.com"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("public internet"), "{m}");
}

#[tokio::test]
async fn templates_use_fields_from_the_record_and_what_it_points_to() {
    let (base, _f) = fake_provider().await;
    let plain = smtp_state(&base).await;
    let mut st = plain.clone();
    let captured: Arc<Mutex<Vec<keelson::mail::Sent>>> = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(captured.clone());
    let mut w = world(&plain).await;
    w.c.app = keelson::router(st.clone());
    let (p, it, wh) = (w.customer.clone(), w.widget.clone(), w.wh.clone());
    let mut rec = w.c.read("customers", &p).await;
    rec["email"] = json!("buyer@customer.example");
    w.c.call("PUT", &format!("/api/r/customers/{p}"), Some(rec)).await;
    // What's on offer: the record, the customer, the company.
    let vars = w.c.get("/api/email-templates/variables/sales_orders").await;
    let has = |k: &str| vars["variables"].as_array().unwrap().iter().any(|v| v["key"] == k);
    for k in ["number", "total", "customer", "customer.name", "customer.email", "company", "company.email", "lines", "today"] {
        assert!(has(k), "{k}: {vars}");
    }
    // A typing slip is caught when saving, not in front of a customer.
    let (s, m) = w.c.call("POST", "/api/r/email_templates", Some(json!({"name":"Bad","resource":"sales_orders","subject":"Hi","body":"Your order {{ordernumber}}"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("ordernumber"), "{m}");
    let (s, _) = w.c.call("POST", "/api/r/email_templates", Some(json!({"name":"Bad2","resource":"sales_orders","subject":"{{customer.nonsense}}","body":"x"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // Hidden fields aren't on offer and can't be asked for.
    let (s, _) = w.c.call("POST", "/api/r/email_templates", Some(json!({"name":"Bad3","resource":"purchase_orders","subject":"x","body":"{{vendor.account_number}}"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "bank details can't be pulled in");
    let t = w.c.make("email_templates", json!({"name":"Order thanks","resource":"sales_orders","subject":"Thank you for your order: {{number}}","body":"Dear {{customer.name}},\n\nThank you for your order {{number}} of {{date}}, total {{total}}.\n\n{{lines}}\n\n{{company}}","attach_pdf":false})).await;
    let so = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"date":"2026-11-05","lines":[{"item_id":it,"description":"Widget","qty":"2","unit_price":"12.50"}]})).await;
    // The preview shows it filled in, without sending anything.
    let pv = w.c.get(&format!("/api/email-templates/{t}/preview")).await;
    assert!(pv["subject"].as_str().unwrap().starts_with("Thank you for your order: SO-"), "{pv}");
    assert_eq!(captured.lock().unwrap().len(), 0);
    w.c.act("sales_orders", &so, "send_email", json!({})).await;
    let sent = captured.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.to, "buyer@customer.example", "the customer's own address");
    assert!(sent.subject.starts_with("Thank you for your order: SO-"), "{}", sent.subject);
    assert!(sent.body.contains("Dear Customer One,"), "{}", sent.body);
    assert!(sent.body.contains("of 5 November 2026"), "{}", sent.body);
    assert!(sent.body.contains("total 25.00") || sent.body.contains("total 30.00"), "{}", sent.body);
    assert!(sent.body.contains("Widget  2  25.00"), "{}", sent.body);
    assert!(!sent.body.contains("{{"), "{}", sent.body);
    assert!(sent.attachment.is_none(), "it was told not to attach");
    // A template for something else can't be used here, and sending with none says so.
    let inv_t = w.c.make("email_templates", json!({"name":"Inv","resource":"ar_invoices","subject":"x","body":"y"})).await;
    assert_eq!(w.c.act_raw("sales_orders", &so, "send_email", json!({"template_id":inv_t})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (v, it2) = (w.vendor.clone(), w.service.clone());
    let po = w.c.make("purchase_orders", json!({"party_id":v,"warehouse_id":wh,"lines":[{"item_id":it2,"qty":"1","unit_price":"5"}]})).await;
    let (s, m) = w.c.act_raw("purchase_orders", &po, "send_email", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("no template"), "{m}");
    // Only one usual template per kind, though there can be others to choose.
    let other = w.c.make("email_templates", json!({"name":"Late","resource":"sales_orders","is_default":false,"subject":"Delayed {{number}}","body":"Sorry","to_expr":"{{customer.email}}","attach_pdf":false})).await;
    w.c.act("sales_orders", &so, "send_email", json!({"template_id":other})).await;
    assert!(captured.lock().unwrap().last().unwrap().subject.starts_with("Delayed SO-"));
    assert!(captured.lock().unwrap().last().unwrap().to.contains("buyer@customer.example"), "its own idea of who to send to");
    // A new usual one takes over from the old.
    assert_eq!(w.c.read("email_templates", &t).await["is_default"], true);
    let newer = w.c.make("email_templates", json!({"name":"Newer","resource":"sales_orders","subject":"Newer {{number}}","body":"z","attach_pdf":false})).await;
    assert_eq!(w.c.read("email_templates", &t).await["is_default"], false);
    w.c.act("sales_orders", &so, "send_email", json!({})).await;
    assert!(captured.lock().unwrap().last().unwrap().subject.starts_with("Newer"));
    // And back again, by ticking the box. Another kind of record's usual one isn't touched.
    let inv_rec = w.c.read("email_templates", &inv_t).await;
    assert_eq!(inv_rec["is_default"], true);
    let mut back = w.c.read("email_templates", &t).await;
    back["is_default"] = json!(true);
    let (s, m) = w.c.call("PUT", &format!("/api/r/email_templates/{t}"), Some(back)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(w.c.read("email_templates", &newer).await["is_default"], false);
    assert_eq!(w.c.read("email_templates", &inv_t).await["is_default"], true);
    // A slip when editing is refused too, leaving things as they were.
    let mut typo = w.c.read("email_templates", &t).await;
    typo["body"] = json!("{{ordernumber}}");
    assert_eq!(w.c.call("PUT", &format!("/api/r/email_templates/{t}"), Some(typo)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(w.c.read("email_templates", &t).await["body"].as_str().unwrap().starts_with("Dear"));
    // Other companies can't use them.
    let mut o = world(&plain).await;
    assert_eq!(o.c.call("GET", &format!("/api/email-templates/{t}/preview"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_order_confirmation_goes_out_by_itself_when_a_rule_says_so() {
    let (base, _f) = fake_provider().await;
    let plain = smtp_state(&base).await;
    let (port, got) = fake_smtp().await;
    let mut w = world(&plain).await;
    let sales = smtp(&mut w, "Sales", "sales@company.example", port).await;
    w.c.call("PUT", "/api/admin/email-routes", Some(json!({"task":"sales","mailbox_id":sales}))).await;
    let (p, it, wh) = (w.customer.clone(), w.widget.clone(), w.wh.clone());
    let mut rec = w.c.read("customers", &p).await;
    rec["email"] = json!("buyer@customer.example");
    w.c.call("PUT", &format!("/api/r/customers/{p}"), Some(rec)).await;
    let t = w.c.make("email_templates", json!({"name":"Thanks","resource":"sales_orders","subject":"Thank you for your order {{number}}","body":"Dear {{customer.name}}"})).await;
    w.c.make("automation_rules", json!({"name":"Say thanks","resource":"sales_orders","action":"confirm","effect":"email","template_id":t})).await;
    let so = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"lines":[{"item_id":it,"qty":"1","unit_price":"5"}]})).await;
    assert_eq!(got.lock().unwrap().iter().filter(|x| x.contains("From:")).count(), 0);
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sent = got.lock().unwrap().iter().rfind(|x| x.contains("From:")).cloned().unwrap_or_default();
    assert!(sent.contains("From: sales@company.example"), "{sent}");
    assert!(sent.contains("To: buyer@customer.example"), "{sent}");
    assert!(sent.contains("Thank you for your order SO-"), "{sent}");
    assert!(sent.contains("application/pdf"), "the order comes with it");
    // A template for another kind of record does nothing, rather than send something wrong.
    let wrong = w.c.make("email_templates", json!({"name":"For invoices","resource":"ar_invoices","subject":"WRONG","body":"x"})).await;
    let wrong_rule = w.c.make("automation_rules", json!({"name":"Muddled","resource":"sales_orders","action":"confirm","effect":"email","template_id":wrong})).await;
    let so3 = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"lines":[{"item_id":it,"qty":"1","unit_price":"5"}]})).await;
    w.c.act("sales_orders", &so3, "confirm", json!({})).await;
    assert!(!got.lock().unwrap().iter().any(|x| x.contains("WRONG")));
    w.c.call("DELETE", &format!("/api/r/automation_rules/{wrong_rule}"), None).await;
    // A rule can name who it goes to, from the record.
    let v = w.c.get("/api/r/automation_rules").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Say thanks").unwrap().clone();
    let rid = v["id"].as_str().unwrap().to_string();
    let mut r2 = v.clone();
    r2["email_to"] = json!("{{customer.name}}@nowhere");
    w.c.call("PUT", &format!("/api/r/automation_rules/{rid}"), Some(r2)).await;
    let so2 = w.c.make("sales_orders", json!({"party_id":p,"warehouse_id":wh,"lines":[{"item_id":it,"qty":"1","unit_price":"5"}]})).await;
    let (s, _) = w.c.act_raw("sales_orders", &so2, "confirm", json!({})).await;
    assert_eq!(s, StatusCode::OK, "a bad address doesn't undo the confirmation");
    assert_books_balance(&mut w.c).await;
}
