//! Single sign-on, billing, the portal and tax filing, against small stand-ins for the outside services.
use crate::support::*;
use axum::Router;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn with_cfg(st: &keelson::AppState, f: impl FnOnce(&mut keelson::config::Config)) -> keelson::AppState {
    let mut s = st.clone();
    let mut cfg = (*s.cfg).clone();
    cfg.public_origin = Some("https://erp.test".into());
    f(&mut cfg);
    s.cfg = Arc::new(cfg);
    s
}

// ---------- a stand-in identity provider

#[derive(Clone, Default)]
struct Idp {
    issuer: Arc<Mutex<String>>,
    claims: Arc<Mutex<Value>>,
    last_nonce: Arc<Mutex<String>>,
}

fn id_token(claims: &Value) -> String {
    format!("h.{}.s", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
}

async fn idp() -> (String, Idp) {
    let state = Idp::default();
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(|axum::extract::State(s): axum::extract::State<Idp>| async move {
            let i = s.issuer.lock().unwrap().clone();
            axum::Json(json!({"issuer": i, "authorization_endpoint": format!("{i}/authorize"), "token_endpoint": format!("{i}/token")}))
        }))
        .route("/token", post(|axum::extract::State(s): axum::extract::State<Idp>, body: String| async move {
            assert!(body.contains("code_verifier="), "PKCE must be used");
            assert!(body.contains("client_secret=topsecret"), "the stored secret decrypts: {body}");
            let mut claims = s.claims.lock().unwrap().clone();
            if claims["nonce"].is_null() {
                claims["nonce"] = json!(s.last_nonce.lock().unwrap().clone());
            }
            axum::Json(json!({"id_token": id_token(&claims), "access_token": "x"}))
        }))
        .with_state(state.clone());
    let url = serve(app).await;
    *state.issuer.lock().unwrap() = url.clone();
    (url, state)
}

/// Walks the browser through start and callback. Returns the redirect target and the session cookie, if any.
async fn sso_login(st: &keelson::AppState, company: &str, idp: &Idp, tamper_cookie: bool) -> (String, Option<String>) {
    let app = keelson::router(st.clone());
    let res = app.clone().oneshot(Request::builder().uri(format!("/api/auth/sso/{company}/start")).header(header::HOST, "erp.test").body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER, "start redirects");
    let loc = reqwest::Url::parse(res.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let q: HashMap<String, String> = loc.query_pairs().into_owned().collect();
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["redirect_uri"], "https://erp.test/api/auth/sso/callback");
    *idp.last_nonce.lock().unwrap() = q["nonce"].clone();
    let cookie = res.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string();
    let cookie = if tamper_cookie { "ks_sso=wrong".to_string() } else { cookie };
    let res = app.oneshot(Request::builder().uri(format!("/api/auth/sso/callback?code=abc&state={}", q["state"])).header(header::HOST, "erp.test").header(header::COOKIE, cookie).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    let target = res.headers()[header::LOCATION].to_str().unwrap().to_string();
    let session = res.headers().get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap().to_string()).find(|c| c.starts_with("ks_session=")).map(|c| c.split(';').next().unwrap().to_string());
    (target, session)
}

#[tokio::test]
async fn sso_links_members_provisions_new_people_and_never_takes_over_accounts() {
    let st = with_cfg(&state().await, |c| c.allow_private_urls = true);
    let (issuer, provider) = idp().await;
    let mut admin = company(&st, "GBP").await;
    let me = admin.get("/api/me").await;
    let tenant = me["tenant"]["id"].as_str().unwrap().to_string();
    let viewer = admin.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Viewer").unwrap()["id"].clone();

    // Not set up yet: nothing there.
    let (s, _) = anon(&st).call("GET", &format!("/api/auth/sso/{tenant}/start"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    admin.call("PUT", "/api/admin/sso", Some(json!({"issuer":issuer,"client_id":"app","client_secret":"topsecret","default_role_id":viewer,"auto_provision":false}))).await;
    let got = admin.get("/api/admin/sso").await;
    assert_eq!(got["config"]["issuer"], issuer.as_str());
    assert!(got["config"].get("client_secret_enc").is_none(), "the secret is never returned");

    let exp = chrono::Utc::now().timestamp() + 300;
    let claims = |sub: &str, email: &str| json!({"iss":issuer,"aud":"app","exp":exp,"sub":sub,"email":email,"email_verified":true,"name":"Pat"});

    // A stranger is refused while automatic adding is off.
    let new_email = format!("{}@corp.example", uuid::Uuid::new_v4());
    *provider.claims.lock().unwrap() = claims("u1", &new_email);
    let (target, cookie) = sso_login(&st, &tenant, &provider, false).await;
    assert_eq!(target, "/#/sso-error/not-invited");
    assert!(cookie.is_none());

    admin.call("PUT", "/api/admin/sso", Some(json!({"issuer":issuer,"client_id":"app","default_role_id":viewer,"auto_provision":true}))).await;
    let (target, cookie) = sso_login(&st, &tenant, &provider, false).await;
    assert_eq!(target, "/#/");
    let mut sso = anon(&st);
    sso.cookie = cookie;
    assert_eq!(sso.get("/api/me").await["sso"], true);
    sso.get("/api/r/customers").await;

    // Login CSRF: the browser that finishes must be the one that started.
    let (target, cookie) = sso_login(&st, &tenant, &provider, true).await;
    assert_eq!(target, "/#/sso-error/failed");
    assert!(cookie.is_none());

    // Wrong nonce and wrong audience are refused.
    let mut bad = claims("u1", &new_email);
    bad["nonce"] = json!("forged");
    *provider.claims.lock().unwrap() = bad;
    assert!(sso_login(&st, &tenant, &provider, false).await.1.is_none());
    let mut bad = claims("u1", &new_email);
    bad["aud"] = json!("someone-else");
    *provider.claims.lock().unwrap() = bad;
    assert!(sso_login(&st, &tenant, &provider, false).await.1.is_none());

    // THE takeover attempt: a company's identity provider claims the email of someone in another company.
    let mut victim = company(&st, "GBP").await;
    let victim_email = victim.get("/api/me").await["email"].as_str().unwrap().to_string();
    *provider.claims.lock().unwrap() = claims("attacker", &victim_email);
    let (target, cookie) = sso_login(&st, &tenant, &provider, false).await;
    assert_eq!(target, "/#/sso-error/not-invited", "asserting an email proves nothing about an account elsewhere");
    assert!(cookie.is_none());

    // Someone in two companies, signing in through one's provider, stays locked inside that one.
    let mut both = company(&st, "GBP").await;
    let both_email = both.get("/api/me").await["email"].as_str().unwrap().to_string();
    let other_tenant = both.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    both.make("branches", json!({"code":"PRIVATE","name":"Their other company"})).await;
    let inv = admin.post("/api/admin/invites", json!({"email":both_email,"role_id":viewer})).await;
    both.post("/api/auth/accept-invite", json!({"token":inv["token"],"password":"correct-horse-battery"})).await;
    *provider.claims.lock().unwrap() = claims("both-sub", &both_email);
    let (_, cookie) = sso_login(&st, &tenant, &provider, false).await;
    let mut locked = anon(&st);
    locked.cookie = cookie;
    let meinfo = locked.get("/api/me").await;
    assert_eq!(meinfo["companies"].as_array().unwrap().len(), 1, "cannot even see the other company");
    assert_eq!(meinfo["tenant"]["id"], tenant.as_str());
    for (path, body) in [
        ("/api/auth/switch", json!({"tenant_id":other_tenant})),
        ("/api/auth/password", json!({"current":"correct-horse-battery","new":"attacker-chosen-pass"})),
        ("/api/auth/2fa/setup", json!({})),
        ("/api/auth/company", json!({"company":"New"})),
    ] {
        let (s, _) = locked.call("POST", path, Some(body)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path} must be refused for a single sign-on session");
    }
    let (s, _) = locked.call("GET", &format!("/api/group/report?companies={other_tenant}"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Their ordinary password still works, untouched.
    let mut pw = anon(&st);
    pw.post("/api/auth/login", json!({"email":both_email,"password":"correct-horse-battery"})).await;
}

#[tokio::test]
async fn sso_refuses_addresses_on_private_networks() {
    let st = with_cfg(&state().await, |c| c.allow_private_urls = false);
    let mut admin = company(&st, "GBP").await;
    for issuer in ["http://169.254.169.254/latest", "https://127.0.0.1:5432", "https://10.0.0.5", "http://example.com"] {
        let (s, v) = admin.call("PUT", "/api/admin/sso", Some(json!({"issuer":issuer,"client_id":"a","client_secret":"b"}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{issuer}: {v}");
        // Refused for what the address is, before any request goes out, not because nothing answered.
        assert!(v["error"].as_str().unwrap().contains("cannot be used"), "{issuer}: {v}");
    }
}

// ---------- a stand-in Stripe

fn signed(secret: &str, body: &str) -> String {
    let ts = chrono::Utc::now().timestamp();
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{ts}.{body}").as_bytes());
    format!("t={ts},v1={}", hex::encode(mac.finalize().into_bytes()))
}

async fn webhook(st: &keelson::AppState, secret: &str, body: &Value) -> StatusCode {
    let text = body.to_string();
    let req = Request::builder().method("POST").uri("/api/billing/webhook").header("stripe-signature", signed(secret, &text)).header(header::HOST, "erp.test").body(axum::body::Body::from(text)).unwrap();
    keelson::router(st.clone()).oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn stripe_checkout_and_webhooks_drive_the_plan() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s2 = seen.clone();
    let stripe = serve(Router::new()
        .route("/v1/checkout/sessions", post(move |headers: axum::http::HeaderMap, body: String| { let s = s2.clone(); async move {
            assert!(headers["authorization"].to_str().unwrap().starts_with("Basic "));
            s.lock().unwrap().push(body);
            axum::Json(json!({"url":"https://pay.example/session"}))
        }}))
        .route("/v1/billing_portal/sessions", post(|| async { axum::Json(json!({"url":"https://pay.example/portal"})) }))).await;
    let st = with_cfg(&state().await, |c| {
        c.stripe_secret_key = Some("sk_test".into());
        c.stripe_webhook_secret = Some("whsec_x".into());
        c.stripe_api_base = Some(stripe.clone());
        c.stripe_price_team = Some("price_team".into());
        c.stripe_price_business = Some("price_biz".into());
    });
    let mut c = company(&st, "GBP").await;
    let tenant = c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    // Stripe event ids are remembered for good, so each run needs its own.
    let eid = |n: u32| format!("evt_{tenant}_{n}");
    let b = c.get("/api/billing").await;
    assert_eq!(b["enabled"], true);
    assert_eq!(b["plan"], "trial");

    let (s, _) = c.call("POST", "/api/billing/portal", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "nothing to manage yet");
    let (s, _) = c.call("POST", "/api/billing/checkout", Some(json!({"plan":"trial"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let url = c.post("/api/billing/checkout", json!({"plan":"team"})).await;
    assert_eq!(url["url"], "https://pay.example/session");
    let form = seen.lock().unwrap()[0].clone();
    assert!(form.contains("price_team") && form.contains(&tenant), "{form}");

    // A forged event changes nothing, whatever it says.
    let evt = json!({"id":eid(1),"type":"checkout.session.completed","data":{"object":{"client_reference_id":tenant,"customer":"cus_1","subscription":"sub_1","metadata":{"plan":"team"}}}});
    assert_eq!(webhook(&st, "wrong_secret", &evt).await, StatusCode::BAD_REQUEST);
    assert_eq!(c.get("/api/billing").await["plan"], "trial");

    assert_eq!(webhook(&st, "whsec_x", &evt).await, StatusCode::OK);
    let b = c.get("/api/billing").await;
    assert_eq!(b["plan"], "team");
    assert_eq!(b["subscription_status"], "active");
    assert_eq!(c.post("/api/billing/portal", json!({})).await["url"], "https://pay.example/portal");

    // Moving plan in Stripe's portal follows through. Replays do nothing.
    let up = json!({"id":eid(2),"type":"customer.subscription.updated","data":{"object":{"id":"sub_1","status":"active","metadata":{"tenant_id":tenant},"items":{"data":[{"price":{"id":"price_biz"}}]}}}});
    assert_eq!(webhook(&st, "whsec_x", &up).await, StatusCode::OK);
    assert_eq!(c.get("/api/billing").await["plan"], "business");
    assert_eq!(webhook(&st, "whsec_x", &evt).await, StatusCode::OK);
    assert_eq!(c.get("/api/billing").await["plan"], "business", "an old event replayed does not undo a newer one");

    // A second subscription would be paid for as well as the first.
    let (s, e) = c.call("POST", "/api/billing/checkout", Some(json!({"plan":"business"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
    // The end of an earlier subscription is not the end of this one.
    let old = json!({"id":eid(5),"type":"customer.subscription.deleted","data":{"object":{"id":"sub_0","status":"canceled","metadata":{"tenant_id":tenant}}}});
    assert_eq!(webhook(&st, "whsec_x", &old).await, StatusCode::OK);
    assert_eq!(c.get("/api/billing").await["subscription_status"], "active");

    // Cancelled: read-only, data still there, and they can still come back and pay.
    c.make("branches", json!({"code":"B","name":"Before"})).await;
    let gone = json!({"id":eid(3),"type":"customer.subscription.deleted","data":{"object":{"id":"sub_1","status":"canceled","metadata":{"tenant_id":tenant}}}});
    assert_eq!(webhook(&st, "whsec_x", &gone).await, StatusCode::OK);
    let (s, _) = c.call("POST", "/api/r/branches", Some(json!({"code":"C","name":"After"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(c.get("/api/r/branches").await["total"], 1);
    c.post("/api/billing/checkout", json!({"plan":"team"})).await;

    // An event for an unknown or absent company is acknowledged and ignored.
    let none = json!({"id":eid(4),"type":"checkout.session.completed","data":{"object":{}}});
    assert_eq!(webhook(&st, "whsec_x", &none).await, StatusCode::OK);
}

#[tokio::test]
async fn billing_is_refused_cleanly_when_not_set_up() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    assert_eq!(c.get("/api/billing").await["enabled"], false);
    let (s, _) = c.call("POST", "/api/billing/checkout", Some(json!({"plan":"team"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let req = Request::builder().method("POST").uri("/api/billing/webhook").header(header::HOST, "erp.test").body(axum::body::Body::from("{}")).unwrap();
    assert_eq!(keelson::router(st.clone()).oneshot(req).await.unwrap().status(), StatusCode::NOT_FOUND);
}

// ---------- the customer portal

#[tokio::test]
async fn portal_shows_a_customer_only_their_own_records() {
    let st = state().await;
    let mut w = world(&st).await;
    let other = w.c.make("customers", json!({"code":"C2","name":"Other customer"})).await;
    let mine = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Mine","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &mine, "release", json!({})).await;
    let theirs = w.c.make("ar_invoices", json!({"party_id":other,"lines":[{"description":"Theirs","qty":"1","unit_price":"999"}]})).await;
    w.c.act("ar_invoices", &theirs, "release", json!({})).await;
    let draft = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Draft","qty":"1","unit_price":"5"}]})).await;

    let inv = w.c.post("/api/admin/portal-invite", json!({"customer_id":w.customer,"email":"buyer@customer.example"})).await;
    let mut p = anon(&st);
    p.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    assert_eq!(p.get("/api/me").await["portal"], true);

    let sum = p.get("/api/portal/summary").await;
    assert_eq!(sum["customer"], "Customer One");
    assert_eq!(sum["invoices"].as_array().unwrap().len(), 1, "only released, only theirs");
    assert_eq!((sum["balances"].as_array().unwrap().len(), num(&sum["balances"][0]["amount"])), (1, d("100")));
    assert_eq!(p.get(&format!("/api/portal/invoices/{mine}")).await["lines"][0]["description"], "Mine");
    for id in [&theirs, &draft] {
        let (s, _) = p.call("GET", &format!("/api/portal/invoices/{id}"), None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    // None of the staff system is reachable: every screen, picker, report and admin route is refused.
    for r in keelson::meta::RESOURCES.iter() {
        let (s, _) = p.call("GET", &format!("/api/r/{}", r.name), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "list {}", r.name);
        let (s, _) = p.call("GET", &format!("/api/r/{}/lookup", r.name), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "lookup {}", r.name);
        let (s, _) = p.call("GET", &format!("/api/r/{}/export.csv", r.name), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "export {}", r.name);
    }
    for r in keelson::meta::REPORTS.iter() {
        let (s, _) = p.call("GET", &format!("/api/reports/{}", r.name), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "report {}", r.name);
    }
    for path in ["/api/admin/export", "/api/billing", "/api/hmrc", "/api/admin/sso", "/api/group/report?companies=x"] {
        let (s, _) = p.call("GET", path, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
    }
    let meta = p.get("/api/meta").await;
    assert!(meta["resources"].as_array().unwrap().is_empty());
    let dash = p.get("/api/dashboard").await;
    assert!(dash["tiles"].as_array().unwrap().is_empty());

    let req = p.post("/api/portal/service-requests", json!({"description":"Broken hinge"})).await;
    let list = w.c.get("/api/r/service_orders").await;
    assert_eq!(list["rows"][0]["number"], req["number"]);
    assert_eq!(list["rows"][0]["party_id"], w.customer.as_str());
    assert_eq!(list["rows"][0]["status"], "draft");

    // Staff accounts have no customer, so they get no portal view by accident. And a customer from elsewhere cannot be invited.
    let (s, _) = w.c.call("GET", "/api/portal/summary", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let mut stranger = world(&st).await;
    let (s, _) = stranger.c.call("POST", "/api/admin/portal-invite", Some(json!({"customer_id":w.customer,"email":"x@y.example"}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ---------- a stand-in HMRC

#[tokio::test]
async fn vat_return_is_filed_with_hmrc_once() {
    type Filing = (Value, HashMap<String, String>);
    let filed: Arc<Mutex<Vec<Filing>>> = Arc::default();
    let refuse = Arc::new(Mutex::new(false));
    let (f2, r2) = (filed.clone(), refuse.clone());
    let hmrc = serve(Router::new()
        .route("/oauth/token", post(|body: String| async move {
            assert!(body.contains("client_secret=hmrc-secret"));
            axum::Json(json!({"access_token": if body.contains("refresh_token=") { "fresh" } else { "first" }, "refresh_token":"r1", "expires_in": if body.contains("grant_type=refresh_token") { 3600 } else { 0 }}))
        }))
        .route("/organisations/vat/{vrn}/obligations", get(|| async { axum::Json(json!({"obligations":[{"periodKey":"26A1","status":"O"}]})) }))
        .route("/organisations/vat/{vrn}/returns", post(move |axum::extract::Path(vrn): axum::extract::Path<String>, headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| { let (f, r) = (f2.clone(), r2.clone()); async move {
            assert_eq!(vrn, "123456789");
            if *r.lock().unwrap() {
                return (StatusCode::FORBIDDEN, axum::Json(json!({"code":"DUPLICATE_SUBMISSION","message":"Already submitted"})));
            }
            let h: HashMap<String, String> = headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string())).collect();
            f.lock().unwrap().push((body, h));
            (StatusCode::CREATED, axum::Json(json!({"formBundleNumber":"FB-1234"})))
        }}))).await;
    let st = with_cfg(&state().await, |c| {
        c.hmrc_client_id = Some("hmrc-id".into());
        c.hmrc_client_secret = Some("hmrc-secret".into());
        c.hmrc_api_base = Some(hmrc.clone());
    });
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"S","qty":"1","unit_price":"1000.50","tax_code_id":w.std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let ret = w.c.make("tax_returns", json!({"from_date":today,"to_date":today,"period_key":"26A1"})).await;
    let (s, v) = w.c.act_raw("tax_returns", &ret, "file", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not connected yet: {v}");

    let (s, _) = w.c.call("POST", "/api/hmrc/settings", Some(json!({"vrn":"12345"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.post("/api/hmrc/settings", json!({"vrn":"GB 123 4567 89"})).await;
    let url = w.c.post("/api/hmrc/connect", json!({})).await["url"].as_str().unwrap().to_string();
    let q: HashMap<String, String> = reqwest::Url::parse(&url).unwrap().query_pairs().into_owned().collect();
    assert!(q["scope"].contains("write:vat"));

    // Someone else cannot complete the connection with this person's state.
    let mut other = company(&st, "GBP").await;
    let (s, _) = other.call("GET", &format!("/api/hmrc/callback?code=c&state={}", q["state"]), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, v) = w.c.call("GET", &format!("/api/hmrc/callback?code=c&state={}", q["state"]), None).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{v}");
    assert_eq!(w.c.get("/api/hmrc").await["connected"], true);

    // The first token expired at once, so this also proves refreshing.
    assert_eq!(w.c.get("/api/hmrc/obligations").await["obligations"][0]["periodKey"], "26A1");

    let (s, v) = w.c.act_raw("tax_returns", &ret, "file", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "must be final first: {v}");
    w.c.act("tax_returns", &ret, "finalise", json!({})).await;
    *refuse.lock().unwrap() = true;
    let (s, v) = w.c.act_raw("tax_returns", &ret, "file", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Already submitted"), "HMRC's reason is shown: {v}");
    assert_eq!(w.c.read("tax_returns", &ret).await["status"], "final", "a refusal changes nothing");
    *refuse.lock().unwrap() = false;

    let done = w.c.act("tax_returns", &ret, "file", json!({"device_id":"abc123","timezone":"UTC+01:00","screens":"width=1&height=2&scaling-factor=1&colour-depth=24\u{1}"})).await;
    assert_eq!(done["record"]["status"], "filed");
    assert_eq!(done["record"]["filing_reference"], "FB-1234");
    let sent = filed.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let (body, headers) = &sent[0];
    assert_eq!(body["periodKey"], "26A1");
    assert_eq!(headers["gov-client-device-id"], "abc123", "what the browser sent travels with the filing");
    assert_eq!(headers["gov-client-timezone"], "UTC+01:00");
    assert!(headers.contains_key("gov-client-screens"));
    assert_eq!(num(&body["vatDueSales"]), d("200.10"));
    assert_eq!(num(&body["netVatDue"]), d("200.10"));
    assert_eq!(body["totalValueSalesExVAT"].to_string(), "1001", "whole pounds, as HMRC requires");
    assert_eq!(body["finalised"], true);
    assert_eq!(headers["accept"], "application/vnd.hmrc.1.0+json");
    assert_eq!(headers["gov-client-connection-method"], "WEB_APP_VIA_SERVER");
    assert_eq!(headers["authorization"], "Bearer fresh");
    let (s, _) = w.c.act_raw("tax_returns", &ret, "file", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "filed once");
    assert_eq!(filed.lock().unwrap().len(), 1);
}

// A sole trader's quarterly Income Tax update. Hand-worked: sales 1,000.50; office costs 120.40; depreciation 300
// and client entertaining 50, neither allowed for tax; an exchange loss of 10, which is an expense; and a gain of 80
// on selling equipment, which tax treats through capital allowances, so it is left out.
// Expenses 480.40, of which 350 not allowed, so profit for tax is 1,000.50 - 480.40 + 350 = 870.10.
#[tokio::test]
async fn income_tax_update_is_sent_to_hmrc_from_the_books() {
    type Sent = (String, Value, HashMap<String, String>);
    let sent: Arc<Mutex<Vec<Sent>>> = Arc::default();
    let polls = Arc::new(Mutex::new(0));
    let (s2, p2) = (sent.clone(), polls.clone());
    let hmrc = serve(Router::new()
        .route("/oauth/token", post(|| async { axum::Json(json!({"access_token":"t1","refresh_token":"r1","expires_in":3600})) }))
        .route("/individuals/business/details/{nino}/list", get(|axum::extract::Path(nino): axum::extract::Path<String>| async move {
            assert_eq!(nino, "AB123456C");
            axum::Json(json!({"listOfBusinesses":[{"typeOfBusiness":"uk-property","businessId":"XPIS12345678901"},{"typeOfBusiness":"self-employment","businessId":"XAIS12345678910","tradingName":"Tidy Joinery"}]}))
        }))
        .route("/obligations/details/{nino}/income-and-expenditure", get(|q: axum::extract::Query<HashMap<String, String>>| async move {
            assert_eq!(q["businessId"], "XAIS12345678910");
            assert_eq!(q["typeOfBusiness"], "self-employment");
            axum::Json(json!({"obligations":[{"typeOfBusiness":"self-employment","businessId":"XAIS12345678910","obligationDetails":[{"periodStartDate":"2026-04-06","periodEndDate":"2026-07-05","dueDate":"2026-08-07","status":"fulfilled","receivedDate":"2026-07-20"},{"periodStartDate":"2026-04-06","periodEndDate":"2026-10-05","dueDate":"2026-11-07","status":"open"}]}]}))
        }))
        .route("/individuals/business/self-employment/{nino}/{business}/cumulative/{year}", axum::routing::put(move |axum::extract::Path((nino, business, year)): axum::extract::Path<(String, String, String)>, headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| { let s = s2.clone(); async move {
            let h: HashMap<String, String> = headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string())).collect();
            s.lock().unwrap().push((format!("{nino}/{business}/{year}"), body, h));
            (StatusCode::NO_CONTENT, [("X-CorrelationId", "corr-77")])
        }}))
        .route("/individuals/calculations/{nino}/self-assessment/{year}/trigger/{kind}", post(|axum::extract::Path((_, _, kind)): axum::extract::Path<(String, String, String)>| async move {
            assert_eq!(kind, "in-year");
            (StatusCode::ACCEPTED, axum::Json(json!({"calculationId":"f2fb30e5-4ab6-4a29-b3c1-c7264259ff1c"})))
        }))
        .route("/individuals/calculations/{nino}/self-assessment/{year}/{calc}", get(move || { let p = p2.clone(); async move {
            *p.lock().unwrap() += 1;
            // Not ready the first time it is asked for, as HMRC says.
            if *p.lock().unwrap() == 1 {
                return (StatusCode::NOT_FOUND, axum::Json(json!({"code":"MATCHING_RESOURCE_NOT_FOUND","message":"Matching resource not found"})));
            }
            (StatusCode::OK, axum::Json(json!({"metadata":{},"inputs":{},"calculation":{"incomeSummaryTotals":{"totalSelfEmploymentProfit":870},
                "taxCalculation":{"totalIncomeTaxAndNicsDue":0,"incomeTax":{"totalTaxableIncome":0,"totalIncomeTaxDue":0},"nics":{"class4Nics":{"totalAmount":0}}}}})))
        }}))).await;
    let st = with_cfg(&state().await, |c| {
        c.hmrc_client_id = Some("hmrc-id".into());
        c.hmrc_client_secret = Some("hmrc-secret".into());
        c.hmrc_api_base = Some(hmrc.clone());
        c.hmrc_calc_wait_ms = Some(20);
    });
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let y = if today < chrono::NaiveDate::from_ymd_opt(chrono::Datelike::year(&today), 4, 6).unwrap() { chrono::Datelike::year(&today) - 1 } else { chrono::Datelike::year(&today) };
    let year = format!("{y}-{:02}", (y + 1) % 100);
    // The quarter today falls in: HMRC takes an update up to ten days before it ends.
    let mut end = today;
    while !keelson::income_tax::is_quarter_end(end) {
        end += chrono::Duration::days(1);
    }

    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Shelving","qty":"1","unit_price":"1000.50","tax_code_id":w.std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let office = w.c.lookup_id("accounts", "6300").await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"reference":"SW-1","lines":[{"description":"Software","qty":"1","unit_price":"120.40","account_id":office,"tax_code_id":w.std}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let fun = w.c.make("accounts", json!({"code":"6800","name":"Client entertaining","type":"expense","section":"Overheads"})).await;
    let fun_row = w.c.read("accounts", &fun).await;
    assert_eq!(fun_row["income_tax_category"], "entertainment", "a new account gets a first guess");
    assert_eq!(num(&fun_row["income_tax_disallowable"]), d("100"));
    let [dep, accum, bank, fx, disposal] = [w.c.lookup_id("accounts", "7000").await, w.c.lookup_id("accounts", "1510").await, w.c.lookup_id("accounts", "1000").await, w.c.lookup_id("accounts", "4910").await, w.c.lookup_id("accounts", "4930").await];
    let j = w.c.make("journals", json!({"date":today,"description":"Month end","lines":[
        {"account_id":dep,"debit":"300","credit":"0"},{"account_id":accum,"debit":"0","credit":"300"},
        {"account_id":fun,"debit":"50","credit":"0"},{"account_id":fx,"debit":"10","credit":"0"},{"account_id":bank,"debit":"20","credit":"0"},
        {"account_id":disposal,"debit":"0","credit":"80"}]})).await;
    w.c.act("journals", &j, "post", json!({})).await;

    let wrong = w.c.make("income_tax_updates", json!({"period_end":"2026-08-31"})).await;
    let (s, v) = w.c.act_raw("income_tax_updates", &wrong, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not a quarter end: {v}");
    let up = w.c.make("income_tax_updates", json!({"period_end":end})).await;
    let row = w.c.act("income_tax_updates", &up, "calculate", json!({})).await;
    let r = w.c.read("income_tax_updates", &up).await;
    assert_eq!(r["tax_year"], year, "{row}");
    assert_eq!(r["period_start"], format!("{y}-04-06"), "every update runs from 6 April");
    assert_eq!(num(&r["turnover"]), d("1000.50"));
    assert_eq!(num(&r["expenses"]), d("480.40"));
    assert_eq!(num(&r["disallowable"]), d("350"));
    assert_eq!(num(&r["profit"]), d("870.10"));
    let lines = r["lines"].as_array().unwrap();
    let line = |label: &str| lines.iter().find(|l| l["label"] == label).cloned().unwrap_or_else(|| panic!("no {label} in {lines:?}"));
    assert_eq!(num(&line("Other business expenses")["amount"]), d("10"), "an exchange loss is an expense");
    assert_eq!(num(&line("Left out: not trading income or expense")["amount"]), d("80"));
    assert_eq!(line("Depreciation, and gains or losses on selling assets")["accounts"], "7000");

    // Not until the owner and the business are known, and HMRC is connected.
    w.c.act("income_tax_updates", &up, "finalise", json!({})).await;
    let (s, v) = w.c.act_raw("income_tax_updates", &up, "send_update", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (s, _) = w.c.call("POST", "/api/hmrc/itsa/settings", Some(json!({"nino":"AB 12 34 56 E"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not a real NI number suffix");
    w.c.post("/api/hmrc/itsa/settings", json!({"nino":"ab 12 34 56 c"})).await;
    let url = w.c.post("/api/hmrc/connect", json!({})).await["url"].as_str().unwrap().to_string();
    let q: HashMap<String, String> = reqwest::Url::parse(&url).unwrap().query_pairs().into_owned().collect();
    assert!(q["scope"].contains("write:self-assessment") && q["scope"].contains("read:self-assessment"), "{}", q["scope"]);
    let (s, v) = w.c.call("GET", &format!("/api/hmrc/callback?code=c&state={}", q["state"]), None).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{v}");
    let found = w.c.get("/api/hmrc/itsa/businesses").await;
    assert_eq!(found["businesses"], json!([{"business_id":"XAIS12345678910","name":"Tidy Joinery"}]), "only sole-trader businesses");
    w.c.post("/api/hmrc/itsa/settings", json!({"nino":"AB123456C","business_id":"XAIS12345678910"})).await;
    let hm = w.c.get("/api/hmrc").await;
    assert_eq!(hm["nino"], "AB123456C");
    let due = w.c.get("/api/hmrc/itsa/obligations").await;
    assert_eq!(due["obligations"][1], json!({"from":"2026-04-06","to":"2026-10-05","due":"2026-11-07","status":"open","received":null}));

    let done = w.c.act("income_tax_updates", &up, "send_update", json!({"device_id":"dev-1","timezone":"UTC+00:00"})).await;
    assert_eq!(done["record"]["status"], "sent");
    assert_eq!(done["record"]["filing_reference"], "corr-77");
    let got = sent.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    let (path, body, headers) = &got[0];
    assert_eq!(path, &format!("AB123456C/XAIS12345678910/{year}"));
    assert_eq!(headers["accept"], "application/vnd.hmrc.5.0+json");
    assert_eq!(headers["gov-client-device-id"], "dev-1");
    assert_eq!(body["periodDates"], json!({"periodStartDate": format!("{y}-04-06"), "periodEndDate": end.to_string()}));
    assert_eq!(num(&body["periodIncome"]["turnover"]), d("1000.50"));
    assert_eq!(num(&body["periodIncome"]["other"]), d("0"));
    assert_eq!(num(&body["periodExpenses"]["adminCosts"]), d("120.40"));
    assert_eq!(num(&body["periodExpenses"]["otherExpenses"]), d("10"));
    assert_eq!(num(&body["periodExpenses"]["businessEntertainmentCosts"]), d("50"));
    assert_eq!(num(&body["periodDisallowableExpenses"]["businessEntertainmentCostsDisallowable"]), d("50"));
    assert_eq!(num(&body["periodDisallowableExpenses"]["depreciationDisallowable"]), d("300"));
    assert_eq!(num(&body["periodExpenses"]["costOfGoods"]), d("0"), "every category is sent, at nothing if need be");
    assert_eq!(body["periodExpenses"].as_object().unwrap().len(), 15);
    let (s, _) = w.c.act_raw("income_tax_updates", &up, "send_update", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "sent once");
    assert_eq!(sent.lock().unwrap().len(), 1);

    let est = w.c.act("income_tax_updates", &up, "tax_estimate", json!({})).await;
    let m = est["message"].as_str().unwrap();
    assert!(m.contains("profit from self-employment £870.00") && m.contains("not a bill"), "{m}");
    assert!(*polls.lock().unwrap() >= 2, "waited until HMRC had worked it out");

    // A small business may send its expenses as one figure: only what tax allows, 480.40 - 350.
    let one = w.c.make("income_tax_updates", json!({"period_end":end,"consolidated":true})).await;
    w.c.act("income_tax_updates", &one, "calculate", json!({})).await;
    w.c.act("income_tax_updates", &one, "finalise", json!({})).await;
    w.c.act("income_tax_updates", &one, "send_update", json!({})).await;
    let body = sent.lock().unwrap()[1].1.clone();
    assert_eq!(body["periodExpenses"].as_object().unwrap().len(), 1);
    assert_eq!(num(&body["periodExpenses"]["consolidatedExpenses"]), d("130.40"));
    assert!(body.get("periodDisallowableExpenses").is_none());
}

// ---------- bank files, feeds and rules

#[tokio::test]
async fn bank_files_import_once_and_rules_book_the_rest() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let ymd = today.format("%Y%m%d").to_string();
    let fees = w.c.lookup_id("accounts", "6900").await;
    let rent = w.c.lookup_id("accounts", "6100").await;
    let t = w.c.make("cash_txns", json!({"bank_account_id":w.bank,"direction":"out","amount":"123.45","account_id":rent})).await;
    w.c.act("cash_txns", &t, "release", json!({})).await;
    let ofx = format!("OFXHEADER:100\n\n<OFX><BANKTRANLIST>\n<STMTTRN>\n<DTPOSTED>{ymd}\n<TRNAMT>-123.45\n<FITID>F1\n<NAME>Landlord\n<STMTTRN>\n<DTPOSTED>{ymd}\n<TRNAMT>-9.99\n<FITID>F2\n<NAME>MONTHLY FEE\n<STMTTRN>\n<DTPOSTED>{ymd}\n<TRNAMT>25.00\n<FITID>F3\n<NAME>Unknown credit\n</BANKTRANLIST></OFX>");
    let m = w.c.post("/api/r/bank_statement_lines/actions/import_statement", json!({"bank_account_id":w.bank,"csv":ofx})).await;
    assert_eq!(m["message"], "Imported 3 statement lines.");
    let m = w.c.post("/api/r/bank_statement_lines/actions/import_statement", json!({"bank_account_id":w.bank,"csv":ofx})).await;
    assert_eq!(m["message"], "Imported 0 statement lines. 3 were already here.");
    w.c.make("bank_rules", json!({"match_text":"monthly fee","account_id":fees})).await;
    let m = w.c.post("/api/r/bank_statement_lines/actions/auto_match", json!({"bank_account_id":w.bank})).await;
    assert_eq!(m["message"], "Matched 1 of 3 statement lines, and booked 1 more by rule.");
    assert_eq!(w.c.get("/api/r/bank_statement_lines?filter.status=matched").await["total"], 2);
    let tb = w.c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "6900").unwrap()["debit"]), d("9.99"));
    assert_books_balance(&mut w.c).await;

    // A file this cannot read is refused with a reason and adds nothing.
    let (s, v) = w.c.call("POST", "/api/r/bank_statement_lines/actions/import_statement", Some(json!({"bank_account_id":w.bank,"csv":"<OFX><STMTTRN><TRNAMT>1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // Any provider can push in with a token. Ids are remembered, and another company's account is out of reach.
    let t = w.c.post("/api/admin/tokens", json!({"name":"feed"})).await["token"].as_str().unwrap().to_string();
    let mut api = anon(&st);
    api.bearer = Some(t);
    let feed = json!({"transactions":[{"id":"T9","date":today,"amount":"-5","description":"Pushed"}]});
    assert_eq!(api.post(&format!("/api/bank-feed/{}", w.bank), feed.clone()).await["imported"], 1);
    assert_eq!(api.post(&format!("/api/bank-feed/{}", w.bank), feed.clone()).await["skipped"], 1);
    let mut other = world(&st).await;
    let (s, _) = other.c.call("POST", &format!("/api/bank-feed/{}", w.bank), Some(feed)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bank_feed_links_and_fetches_through_the_provider() {
    let today = chrono::Local::now().date_naive().to_string();
    let t2 = today.clone();
    let gc = serve(Router::new()
        .route("/token/new/", post(|axum::Json(b): axum::Json<Value>| async move { assert_eq!(b["secret_id"], "gid"); axum::Json(json!({"access":"tok"})) }))
        .route("/requisitions/", post(|axum::Json(b): axum::Json<Value>| async move { assert_eq!(b["institution_id"], "BANK_X"); axum::Json(json!({"id":"req1","link":"https://bank.example/consent"})) }))
        .route("/requisitions/req1/", get(|| async { axum::Json(json!({"accounts":["acc1"]})) }))
        .route("/accounts/acc1/transactions/", get(move || { let t = t2.clone(); async move { axum::Json(json!({"transactions":{"booked":[
            {"transactionId":"G1","bookingDate":t,"transactionAmount":{"amount":"-12.50","currency":"GBP"},"remittanceInformationUnstructured":"Stationery"},
            {"transactionId":"G2","bookingDate":t,"transactionAmount":{"amount":"80.00","currency":"GBP"},"debtorName":"A client"}],"pending":[{"transactionId":"G3"}]}})) } }))).await;
    let st = with_cfg(&state().await, |c| {
        c.gocardless_secret_id = Some("gid".into());
        c.gocardless_secret_key = Some("gkey".into());
        c.gocardless_api_base = Some(gc.clone());
    });
    let mut w = world(&st).await;
    let (s, v) = w.c.act_raw("bank_accounts", &w.bank.clone(), "sync_feed", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not linked yet: {v}");
    let r = w.c.act("bank_accounts", &w.bank.clone(), "connect_feed", json!({"institution_id":"BANK_X"})).await;
    assert_eq!(r["url"], "https://bank.example/consent");
    let r = w.c.act("bank_accounts", &w.bank.clone(), "sync_feed", json!({})).await;
    assert_eq!(r["message"], "Fetched 2 new transactions. 0 were already here.", "booked only, never pending");
    let r = w.c.act("bank_accounts", &w.bank.clone(), "sync_feed", json!({})).await;
    assert_eq!(r["message"], "Fetched 0 new transactions. 2 were already here.");
    let unconfigured = state().await;
    let mut u = world(&unconfigured).await;
    let (s, v) = u.c.act_raw("bank_accounts", &u.bank.clone(), "connect_feed", json!({"institution_id":"X"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

// ---------- card payments on invoices

#[tokio::test]
async fn card_payment_settles_an_invoice_once_and_only_when_signed() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s2 = seen.clone();
    let stripe = serve(Router::new().route("/v1/checkout/sessions", post(move |headers: axum::http::HeaderMap, body: String| { let s = s2.clone(); async move {
        let expected = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("sk_company:"));
        assert_eq!(headers["authorization"].to_str().unwrap(), expected, "the company's own key, read back from encrypted storage");
        s.lock().unwrap().push(body);
        axum::Json(json!({"url":"https://pay.example/checkout"}))
    }}))).await;
    let st = with_cfg(&state().await, |c| c.stripe_api_base = Some(stripe.clone()));
    let mut w = world(&st).await;
    let tenant = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Work","qty":"1","unit_price":"120.50"}]})).await;
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "pay_link", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not set up yet");
    w.c.call("PUT", "/api/admin/online-payments", Some(json!({"stripe_secret_key":"sk_company","webhook_secret":"whsec_c","bank_account_id":w.bank}))).await;
    let got = w.c.get("/api/admin/online-payments").await;
    assert!(got["webhook_url"].as_str().unwrap().contains(&tenant));
    assert!(!got.to_string().contains("sk_company"), "secrets are never returned");
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "pay_link", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not released");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let r = w.c.act("ar_invoices", &inv, "pay_link", json!({})).await;
    assert_eq!(r["url"], "https://pay.example/checkout");
    let form = seen.lock().unwrap()[0].clone();
    assert!(form.contains("12050"), "120.50 in pennies: {form}");
    assert!(form.contains(&inv));

    // A customer in the portal can pay their own invoice, and nobody else's.
    let other_c = w.c.make("customers", json!({"code":"C2","name":"Other"})).await;
    let theirs = w.c.make("ar_invoices", json!({"party_id":other_c,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.act("ar_invoices", &theirs, "release", json!({})).await;
    let i = w.c.post("/api/admin/portal-invite", json!({"customer_id":w.customer,"email":format!("{}@c.example", uuid::Uuid::new_v4())})).await;
    let mut p = anon(&st);
    p.post("/api/auth/accept-invite", json!({"token":i["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    assert_eq!(p.post(&format!("/api/portal/invoices/{inv}/pay"), json!({})).await["url"], "https://pay.example/checkout");
    let (s, _) = p.call("POST", &format!("/api/portal/invoices/{theirs}/pay"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let hook = |secret: &'static str, body: Value| {
        let st = st.clone();
        let tenant = tenant.clone();
        async move {
            let text = body.to_string();
            let req = Request::builder().method("POST").uri(format!("/api/pay/webhook/{tenant}")).header("stripe-signature", signed(secret, &text)).header(header::HOST, "erp.test").body(axum::body::Body::from(text)).unwrap();
            keelson::router(st).oneshot(req).await.unwrap().status()
        }
    };
    let session = format!("cs_{}", uuid::Uuid::new_v4());
    let evt = json!({"id":"evt","type":"checkout.session.completed","data":{"object":{"id":session,"payment_status":"paid","amount_total":12050,"currency":"gbp","metadata":{"invoice_id":inv}}}});
    assert_eq!(hook("wrong", evt.clone()).await, StatusCode::BAD_REQUEST, "forged");
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("120.50"));
    assert_eq!(hook("whsec_c", evt.clone()).await, StatusCode::OK);
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    assert_books_balance(&mut w.c).await;
    let tb = w.c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "1000").unwrap()["debit"]), d("120.50"));
    // Stripe retries: nothing is recorded twice.
    assert_eq!(hook("whsec_c", evt).await, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/ar_payments").await["total"], 1);
    // Paid twice over: the extra stays as credit on the customer, not lost.
    let again = json!({"id":"evt2","type":"checkout.session.completed","data":{"object":{"id":format!("cs_{}", uuid::Uuid::new_v4()),"payment_status":"paid","amount_total":12050,"currency":"gbp","metadata":{"invoice_id":inv}}}});
    assert_eq!(hook("whsec_c", again).await, StatusCode::OK);
    assert_eq!(num(&w.c.read("customers", &w.customer.clone()).await["balance"]), d("-120.50"));
    assert_books_balance(&mut w.c).await;
    // Unpaid sessions and other events do nothing.
    let unpaid = json!({"id":"evt3","type":"checkout.session.completed","data":{"object":{"id":"cs_u","payment_status":"unpaid","amount_total":100,"currency":"gbp","metadata":{"invoice_id":inv}}}});
    assert_eq!(hook("whsec_c", unpaid).await, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/ar_payments").await["total"], 2);
}

// ---------- EDI

const X850: &str = "ISA*00*          *00*          *ZZ*BUYERCO        *ZZ*KEELSON        *261104*1200*U*00401*000000123*0*P*>~\nGS*PO*BUYERCO*KEELSON*20261104*1200*123*X*004010~\nST*850*0001~\nBEG*00*SA*PO-7788**20261104~\nPO1*1*3*EA*12.50**VP*W1~\nPO1*2*2*EA***VP*S1~\nCTT*2~\nSE*6*0001~\nGE*1*123~\nIEA*1*000000123~\n";

#[tokio::test]
async fn edi_orders_become_sales_orders_and_documents_go_back() {
    let st = state().await;
    let mut w = world(&st).await;
    let code = format!("B{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    let file = X850.replace("BUYERCO        ", &format!("{code:<15}"));
    let recv = |c: &mut Client, f: String| { let mut c2 = c.clone(); async move { c2.post("/api/r/edi_messages/actions/receive", json!({"content":f})).await["message"].as_str().unwrap().to_string() } };
    let m = recv(&mut w.c, file.clone()).await;
    assert!(m.contains("not set up as a trading partner"), "a stranger's order is refused: {m}");
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 0);
    assert_eq!(w.c.get("/api/r/edi_messages?filter.status=refused").await["total"], 1, "and kept, with why");

    w.c.make("edi_partners", json!({"customer_id":w.customer,"standard":"x12","partner_code":code,"warehouse_id":w.wh})).await;
    let m = recv(&mut w.c, file.clone()).await;
    assert_eq!(m, "Created 1 sales orders.");
    let so = w.c.get("/api/r/sales_orders").await["rows"][0].clone();
    assert_eq!(so["reference"], "PO-7788");
    assert_eq!(so["status"], "draft");
    let so_id = so["id"].as_str().unwrap().to_string();
    let row = w.c.read("sales_orders", &so_id).await;
    assert_eq!(num(&row["lines"][0]["unit_price"]), d("12.50"), "their price");
    assert_eq!(num(&row["lines"][1]["unit_price"]), d("500"), "no price sent: ours");
    assert!(w.c.get("/api/r/edi_messages?filter.doc_type=997").await["total"].as_i64().unwrap() >= 1, "acknowledged");
    let m = recv(&mut w.c, file.clone()).await;
    assert!(m.contains("already here"), "sent twice, made once: {m}");
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1);
    let bad = file.replace("VP*W1", "VP*NOPE");
    let bad = bad.replace("PO-7788", "PO-1");
    let m = recv(&mut w.c, bad).await;
    assert!(m.contains("NOPE"), "names what it could not find: {m}");
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1, "a refused order leaves nothing");
    let (s, _) = w.c.call("POST", "/api/r/edi_messages/actions/receive", Some(json!({"content":"garbage"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not EDI at all");

    // Through to shipping and invoicing, with the files that go back.
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "4").await;
    w.c.act("sales_orders", &so_id, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so_id, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let (s, _) = w.c.call("GET", &format!("/api/edi/outbound/shipment/{sh}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "not released");
    w.c.act("shipments", &sh, "release", json!({})).await;
    let asn = w.c.get(&format!("/api/edi/outbound/shipment/{sh}")).await;
    assert!(asn.as_str().unwrap().contains("ST*856*"), "{asn}");
    let inv = w.c.act("sales_orders", &so_id, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let e = w.c.get(&format!("/api/edi/outbound/invoice/{inv}")).await;
    let text = e.as_str().unwrap();
    assert!(text.contains("ST*810*") && text.contains("PO-7788") && text.contains("VP*W1"), "{text}");
    assert_books_balance(&mut w.c).await;

    // A customer with no partner setup gets a clear refusal; other companies get nothing.
    let plain_c = w.c.make("customers", json!({"code":"PL","name":"Plain"})).await;
    let plain = w.c.make("ar_invoices", json!({"party_id":plain_c,"lines":[{"description":"X","qty":"1","unit_price":"1"}]})).await;
    w.c.act("ar_invoices", &plain, "release", json!({})).await;
    let (s, _) = w.c.call("GET", &format!("/api/edi/outbound/invoice/{plain}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let mut b = world(&st).await;
    let (s, _) = b.c.call("GET", &format!("/api/edi/outbound/invoice/{inv}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

// ---------- web shops

fn shop_sig(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

pub(crate) async fn shop_post(st: &keelson::AppState, path: &str, header_name: &str, secret: &str, body: &str) -> StatusCode {
    let req = Request::builder().method("POST").uri(path).header(header_name, shop_sig(secret, body)).header(header::HOST, "erp.test").body(axum::body::Body::from(body.to_string())).unwrap();
    keelson::router(st.clone()).oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn shop_orders_arrive_signed_once_with_customers_and_tax_right() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "4").await;
    let ship = w.c.make("items", json!({"sku":"SHIP","name":"Delivery","type":"service"})).await;
    let conn = w.c.make("shop_connections", json!({"name":"Web","platform":"shopify","warehouse_id":w.wh,"shipping_item_id":ship,"prices_include_tax":true})).await;
    let row = w.c.read("shop_connections", &conn).await;
    assert!(row.get("secret_enc").is_none(), "the secret is never returned");
    let path = row["webhook_path"].as_str().unwrap().to_string();
    let order = json!({"id":555,"name":"#1001","email":"Ann@Shop.example","currency":"GBP","customer":{"first_name":"Ann","last_name":"Lee"},"line_items":[{"sku":"W1","quantity":2,"price":"120.00"}],"shipping_lines":[{"price":"5.00"}]}).to_string();
    assert_eq!(shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order).await, StatusCode::NOT_FOUND, "no secret set: closed");
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"shh"})).await;
    assert_eq!(shop_post(&st, &path, "x-shopify-hmac-sha256", "wrong", &order).await, StatusCode::UNAUTHORIZED);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 0);
    assert_eq!(shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order).await, StatusCode::OK);
    let list = w.c.get("/api/r/sales_orders").await;
    assert_eq!(list["total"], 1);
    let so_id = list["rows"][0]["id"].as_str().unwrap().to_string();
    let so = w.c.read("sales_orders", &so_id).await;
    assert_eq!(so["status"], "open", "confirmed automatically");
    assert_eq!(so["reference"], "#1001");
    assert_eq!(num(&so["lines"][0]["unit_price"]), d("100"), "120 including 20% tax is 100 net");
    assert_eq!(num(&so["total"]), d("245"), "two at 120 plus delivery of 5");
    let cust = so["party_id"].as_str().unwrap().to_string();
    assert_eq!(w.c.read("customers", &cust).await["name"], "Ann Lee");

    // A retry changes nothing. A second order from the same email joins the same customer.
    assert_eq!(shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order).await, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 1);
    let second = json!({"id":556,"name":"#1002","email":"ann@shop.example","currency":"GBP","customer":{"first_name":"Ann","last_name":"Lee"},"line_items":[{"sku":"S1","quantity":1,"price":"600"}]}).to_string();
    shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &second).await;
    assert_eq!(w.c.get(&format!("/api/r/sales_orders?filter.party_id={cust}")).await["total"], 2);

    // An unknown SKU is recorded, not bounced forever, and leaves no half order. Once fixed, the shop's retry lands.
    let odd = json!({"id":557,"name":"#1003","email":"x@y.example","line_items":[{"sku":"LATER","quantity":1,"price":"1"}]}).to_string();
    assert_eq!(shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &odd).await, StatusCode::OK);
    let refused = w.c.get("/api/r/shop_orders?filter.status=refused").await;
    assert_eq!(refused["total"], 1);
    assert!(refused["rows"][0]["error"].as_str().unwrap().contains("LATER"));
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 2);
    w.c.make("items", json!({"sku":"LATER","name":"Later","type":"service"})).await;
    shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &odd).await;
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 3);
    assert_eq!(w.c.get("/api/r/shop_orders?filter.status=refused").await["total"], 0);
    let stock = w.c.get("/api/shop/stock").await;
    let w1 = stock["rows"].as_array().unwrap().iter().find(|r| r["sku"] == "W1").unwrap().clone();
    assert_eq!(num(&w1["on_hand"]), d("10"));
    assert_eq!(num(&w1["available"]), d("8"), "two are spoken for");
    assert_books_balance(&mut w.c).await;

    // WooCommerce signs with its own header. A company that lapsed stops taking orders, without damage.
    let woo = w.c.make("shop_connections", json!({"name":"Woo","platform":"woocommerce","warehouse_id":w.wh})).await;
    w.c.act("shop_connections", &woo, "set_secret", json!({"secret":"woo"})).await;
    let wp = w.c.read("shop_connections", &woo).await["webhook_path"].as_str().unwrap().to_string();
    let wb = json!({"id":9,"number":"9","currency":"GBP","billing":{"first_name":"Bo","last_name":"Ng","email":"bo@x.example"},"line_items":[{"sku":"W1","quantity":1,"price":"50"}]}).to_string();
    assert_eq!(shop_post(&st, &wp, "x-shopify-hmac-sha256", "woo", &wb).await, StatusCode::UNAUTHORIZED, "the other platform's header is not accepted");
    assert_eq!(shop_post(&st, &wp, "x-wc-webhook-signature", "woo", &wb).await, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 4);
    assert_eq!(shop_post(&st, &wp, "x-wc-webhook-signature", "woo", "webhook_id=1").await, StatusCode::OK, "the setup ping");
    let me = w.c.get("/api/me").await;
    let admin = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("update tenants set trial_ends_at = now() - interval '1 day' where id = $1::uuid").bind(me["tenant"]["id"].as_str()).execute(&admin).await.unwrap();
    let late = json!({"id":10,"number":"10","currency":"GBP","billing":{"email":"bo@x.example"},"line_items":[{"sku":"W1","quantity":1,"price":"50"}]}).to_string();
    assert_eq!(shop_post(&st, &wp, "x-wc-webhook-signature", "woo", &late).await, StatusCode::FORBIDDEN);
    assert_eq!(w.c.get("/api/r/sales_orders").await["total"], 4);
}

// ---------- documents

pub(crate) async fn get_bytes(c: &Client, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder().uri(path).header(header::COOKIE, c.cookie.clone().unwrap()).header(header::HOST, "erp.test").body(axum::body::Body::empty()).unwrap();
    let res = c.app.clone().oneshot(req).await.unwrap();
    let (s, h) = (res.status(), res.headers().clone());
    let body = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes().to_vec();
    (s, h, body)
}

fn assert_valid_pdf(b: &[u8]) {
    assert!(b.starts_with(b"%PDF-1.4"), "starts like a PDF");
    assert!(b.ends_with(b"%%EOF\n"));
}

#[tokio::test]
async fn documents_come_out_as_pdfs_for_those_allowed_to_see_them() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.call("PUT", "/api/admin/branding", Some(json!({"address":"1 High St\nTown","bank_details":"Sort 00-00-00","footer":"Registered in England"}))).await;
    assert_eq!(w.c.get("/api/admin/branding").await["bank_details"], "Sort 00-00-00");
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"PO-1","lines":[{"description":"A very long description that keeps on going and going so that it has to wrap onto another line of the page","qty":"2","unit_price":"100","tax_code_id":w.std}]})).await;
    let (s, h, b) = get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "application/pdf");
    assert_valid_pdf(&b);
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let so = w.c.make("sales_quotes", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"1"}]})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"1","unit_price":"1"}]})).await;
    for path in [format!("/api/pdf/sales_quotes/{so}"), format!("/api/pdf/purchase_orders/{po}"), format!("/api/pdf/statement/{}", w.customer)] {
        let (s, _, b) = get_bytes(&w.c, &path).await;
        assert_eq!(s, StatusCode::OK, "{path}");
        assert_valid_pdf(&b);
    }
    // A long invoice runs to more pages rather than off the bottom.
    let many: Vec<serde_json::Value> = (0..80).map(|i| json!({"description":format!("Line {i}"),"qty":"1","unit_price":"1"})).collect();
    let long = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":many})).await;
    let (_, _, b) = get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{long}")).await;
    assert!(!String::from_utf8_lossy(&b).contains("/Count 1"), "more than one page");

    // Another company gets nothing, a role without the module gets refused, and an unknown kind does not exist.
    let b2 = world(&st).await;
    assert_eq!(get_bytes(&b2.c, &format!("/api/pdf/ar_invoices/{inv}")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get_bytes(&b2.c, &format!("/api/pdf/statement/{}", w.customer)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get_bytes(&w.c, &format!("/api/pdf/customers/{}", w.customer)).await.0, StatusCode::NOT_FOUND);
    // Portal people get their own, and not the bill behind it.
    let i = w.c.post("/api/admin/portal-invite", json!({"customer_id":w.customer,"email":format!("{}@c.example", uuid::Uuid::new_v4())})).await;
    let mut p = anon(&st);
    p.post("/api/auth/accept-invite", json!({"token":i["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    assert_eq!(get_bytes(&p, &format!("/api/portal/invoices/{inv}/pdf")).await.0, StatusCode::OK);
    assert_eq!(get_bytes(&p, &format!("/api/portal/invoices/{long}/pdf")).await.0, StatusCode::NOT_FOUND, "still a draft");
    assert_eq!(get_bytes(&p, &format!("/api/pdf/ar_invoices/{inv}")).await.0, StatusCode::FORBIDDEN);

    // Logos must be JPEGs.
    let up = |body: Vec<u8>| { let c = w.c.clone(); async move {
        let req = Request::builder().method("PUT").uri("/api/admin/branding/logo").header(header::COOKIE, c.cookie.clone().unwrap()).header(header::HOST, "erp.test").body(axum::body::Body::from(body)).unwrap();
        c.app.clone().oneshot(req).await.unwrap().status()
    }};
    assert_eq!(up(b"<svg onload=alert(1)>".to_vec()).await, StatusCode::UNPROCESSABLE_ENTITY);
    let jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 20, 0, 40, 3, 0, 0, 0, 0xff, 0xd9];
    assert_eq!(up(jpeg).await, StatusCode::OK);
    assert_eq!(w.c.get("/api/admin/branding").await["has_logo"], true);
    let (s, _, b) = get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(String::from_utf8_lossy(&b).contains("/DCTDecode"));
}

#[tokio::test]
async fn overdue_customers_get_letters_at_the_right_level_and_not_too_often() {
    let mut st = state().await;
    let outbox = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut cfg = (*st.cfg).clone();
    cfg.public_origin = Some("https://erp.test".into());
    st.cfg = Arc::new(cfg);
    let mut c = anon(&st);
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    c.post("/api/auth/signup", json!({"name":"N","email":email,"password":"correct-horse-battery","company":"Co"})).await;
    let body = outbox.lock().unwrap().last().unwrap().body.clone();
    let token = body.split("/#/verify/").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    c.post("/api/auth/verify-email", json!({"token":token})).await;
    c.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;

    let today = chrono::Local::now().date_naive();
    let cust = c.make("customers", json!({"code":"C","name":"Late Payer","email":"late@c.example"})).await;
    let fine = c.make("customers", json!({"code":"F","name":"Fine"})).await;
    let due = today - chrono::Duration::days(40);
    let inv = c.make("ar_invoices", json!({"party_id":cust,"date":due,"due_date":due,"lines":[{"description":"W","qty":"1","unit_price":"100"}]})).await;
    c.act("ar_invoices", &inv, "release", json!({})).await;
    let ok = c.make("ar_invoices", json!({"party_id":fine,"due_date":today + chrono::Duration::days(10),"lines":[{"description":"W","qty":"1","unit_price":"100"}]})).await;
    c.act("ar_invoices", &ok, "release", json!({})).await;

    let m = c.post("/api/r/dunning_letters/actions/run", json!({"date":today})).await;
    assert_eq!(m["message"], "Wrote 1 reminder letters.");
    let list = c.get("/api/r/dunning_letters").await;
    assert_eq!(list["rows"][0]["level"], 2, "40 days late reaches level two, not the final one");
    assert_eq!(num(&list["rows"][0]["total_overdue"]), d("100"));
    let id = list["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(c.post("/api/r/dunning_letters/actions/run", json!({"date":today})).await["message"], "Wrote 0 reminder letters.", "not again this week");
    let (s, _, b) = get_bytes(&c, &format!("/api/pdf/dunning_letters/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_valid_pdf(&b);
    c.act("dunning_letters", &id, "email_letter", json!({})).await;
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.to, "late@c.example");
    assert_eq!(sent.subject, "Your account is overdue");
    assert!(sent.attachment.unwrap().1.starts_with(b"%PDF"));
    assert_eq!(c.read("dunning_letters", &id).await["emailed_to"], "late@c.example");

    // Invoices and statements go out with their PDFs too.
    c.act("ar_invoices", &inv, "email", json!({})).await;
    assert!(outbox.lock().unwrap().last().unwrap().attachment.as_ref().unwrap().0.ends_with(".pdf"));
    c.act("customers", &cust, "email_statement", json!({"from":"2000-01-01"})).await;
    let st_mail = outbox.lock().unwrap().last().unwrap().clone();
    assert!(st_mail.subject.starts_with("Statement"));
    assert!(st_mail.attachment.is_some());
}

#[tokio::test]
async fn someone_set_up_in_advance_arrives_through_single_sign_on_with_their_role_ready() {
    let st = with_cfg(&state().await, |c| {
        c.allow_private_urls = true;
        c.self_hosted = true;
    });
    let (issuer, provider) = idp().await;
    let mut admin = company(&st, "GBP").await;
    let tenant = admin.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let roles = admin.get("/api/r/roles?limit=100").await;
    let role_named = |n: &str| roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == n).unwrap()["id"].clone();
    let domain = format!("sso{}.test", uuid::Uuid::new_v4().simple());
    let d = admin.post("/api/admin/domains", json!({"domain":domain})).await["id"].as_str().unwrap().to_string();
    admin.post(&format!("/api/admin/domains/{d}/verify"), json!({})).await;
    let email = format!("kim@{domain}");
    // Nothing to sign in through yet.
    let body = json!({"email":email,"name":"Kim","role_id":role_named("Sales"),"sign_in":"sso"});
    assert_eq!(admin.call("POST", "/api/admin/users/managed", Some(body.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Adding strangers automatically is off and the usual role is a weak one, so only being set up gets Kim in, as Sales.
    admin.call("PUT", "/api/admin/sso", Some(json!({"issuer":issuer,"client_id":"app","client_secret":"topsecret","default_role_id":role_named("Viewer"),"auto_provision":false}))).await;
    assert_eq!(admin.call("POST", "/api/admin/users/managed", Some(body)).await.0, StatusCode::OK);
    // They have no password here.
    let mut direct = anon(&st);
    assert_eq!(direct.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"!sso-only"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    let exp = chrono::Utc::now().timestamp() + 300;
    *provider.claims.lock().unwrap() = json!({"iss":issuer,"aud":"app","exp":exp,"sub":"kim-1","email":email,"email_verified":true,"name":"Kim"});
    let (target, cookie) = sso_login(&st, &tenant, &provider, false).await;
    assert_eq!(target, "/#/");
    let mut kim = anon(&st);
    kim.cookie = cookie;
    assert_eq!(kim.get("/api/me").await["tenant"]["role"], "Sales");
    assert_eq!(kim.call("GET", "/api/r/sales_orders", None).await.0, StatusCode::OK);

    // Another company, adding whoever its provider vouches for, can't take a new address on a domain this one owns.
    let mut other = company(&st, "GBP").await;
    let there = other.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let viewer = other.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Viewer").unwrap()["id"].clone();
    other.call("PUT", "/api/admin/sso", Some(json!({"issuer":issuer,"client_id":"app","client_secret":"topsecret","default_role_id":viewer,"auto_provision":true}))).await;
    *provider.claims.lock().unwrap() = json!({"iss":issuer,"aud":"app","exp":exp,"sub":"new-1","email":format!("new@{domain}"),"email_verified":true,"name":"New"});
    let (target, cookie) = sso_login(&st, &there, &provider, false).await;
    assert_eq!(target, "/#/sso-error/not-invited");
    assert!(cookie.is_none());
}
