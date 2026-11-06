//! Several companies under one sign-in: which one you're in, keeping them apart, and who gets into which.
use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "correct-horse-battery";

async fn signed_up(st: &keelson::AppState, company: &str) -> (Client, String) {
    let mut c = anon(st);
    let email = format!("{}@t.example", uuid::Uuid::new_v4());
    let (s, v) = c.call("POST", "/api/auth/signup", Some(json!({"name":"Owner","email":email,"password":PASSWORD,"company":company}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    (c, email)
}
async fn invited(st: &keelson::AppState, admin: &mut Client, perms: Vec<&str>) -> (Client, String, String) {
    let role = admin.make("roles", json!({"name":format!("Role {}", uuid::Uuid::new_v4()),"perms":perms})).await;
    let email = format!("{}@t.example", uuid::Uuid::new_v4());
    let inv = admin.post("/api/admin/invites", json!({"email":email,"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Someone","password":PASSWORD})).await;
    let id = t.get("/api/me").await["id"].as_str().unwrap().to_string();
    (t, email, id)
}
async fn tenant_id(c: &mut Client) -> String {
    c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string()
}
async fn switch(c: &mut Client, to: &str) {
    c.post("/api/auth/switch", json!({"tenant_id":to})).await;
}
async fn new_company(c: &mut Client, name: &str, kind: &str) -> String {
    c.post("/api/auth/company", json!({"company":name,"kind":kind})).await["id"].as_str().unwrap().to_string()
}
fn admin_role(access: &Value, company: &str) -> String {
    access["companies"].as_array().unwrap().iter().find(|c| c["id"] == company).unwrap()["roles"].as_array().unwrap().iter().find(|r| r["name"] == "Administrator" || r["name"] == "Admin" || r["name"] == "Owner").unwrap_or_else(|| panic!("{access}"))["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn with_several_companies_you_choose_one_before_doing_anything() {
    let st = state().await;
    let (mut c, email) = signed_up(&st, "Main").await;
    let main = tenant_id(&mut c).await;

    // One company: straight in.
    let mut one = anon(&st);
    one.post("/api/auth/login", json!({"email":email,"password":PASSWORD})).await;
    assert_eq!(tenant_id(&mut one).await, main);

    let test = new_company(&mut c, "Main test", "test").await;
    assert_eq!(tenant_id(&mut c).await, test, "starting a company takes you there");

    // Two: nothing is chosen for you, and nothing works until you do.
    let mut two = anon(&st);
    two.post("/api/auth/login", json!({"email":email,"password":PASSWORD})).await;
    let me = two.get("/api/me").await;
    assert_eq!(me["tenant"], Value::Null, "{me}");
    let names: Vec<(&str, &str)> = me["companies"].as_array().unwrap().iter().map(|c| (c["name"].as_str().unwrap(), c["kind"].as_str().unwrap())).collect();
    assert_eq!(names, vec![("Main", "production"), ("Main test", "test")]);
    for path in ["/api/r/ar_invoices", "/api/meta", "/api/reports/trial_balance"] {
        assert_eq!(two.call("GET", path, None).await.0, StatusCode::FORBIDDEN, "{path}");
    }
    switch(&mut two, &test).await;
    let me = two.get("/api/me").await;
    assert_eq!((me["tenant"]["id"].as_str().unwrap(), me["tenant"]["kind"].as_str().unwrap()), (test.as_str(), "test"));
    assert_eq!(two.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK);
    // Only a company you belong to.
    let (mut stranger, _) = signed_up(&st, "Stranger").await;
    let theirs = tenant_id(&mut stranger).await;
    assert_eq!(two.call("POST", "/api/auth/switch", Some(json!({"tenant_id":theirs}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(tenant_id(&mut two).await, test);
}

#[tokio::test]
async fn a_tab_showing_another_company_cannot_change_anything() {
    let st = state().await;
    let mut w = world(&st).await;
    let production = tenant_id(&mut w.c).await;
    let customer = w.customer.clone();
    let test = new_company(&mut w.c, "Testing", "test").await;

    // Another tab has moved this sign-in to the test company; this tab still shows production.
    w.c.shown_company = Some(production.clone());
    let (s, v) = w.c.call("POST", "/api/r/customers", Some(json!({"code":"OOPS","name":"Oops"}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("another tab"), "{v}");
    assert_eq!(w.c.call("GET", "/api/r/customers", None).await.0, StatusCode::CONFLICT, "and it can't read the wrong company as if it were the right one");

    // The right company, or no claim at all, as an API client makes: fine.
    w.c.shown_company = Some(test.clone());
    assert_eq!(w.c.get("/api/r/customers?limit=100").await["total"], json!(0), "nothing landed in the test company");
    w.c.shown_company = None;
    switch(&mut w.c, &production).await;
    assert_eq!(w.c.call("GET", &format!("/api/r/customers/{customer}"), None).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/customers?q=OOPS").await["total"], json!(0));
}

#[tokio::test]
async fn test_and_production_share_nothing() {
    let st = state().await;
    let mut w = world(&st).await;
    let production = tenant_id(&mut w.c).await;
    let customer = w.customer.clone();
    let inv = w.c.make("ar_invoices", json!({"party_id":customer,"lines":[{"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let number = w.c.read("ar_invoices", &inv).await["number"].as_str().unwrap().to_string();
    let aged = num(&w.c.report("ar_aging", "").await.last().unwrap()["total"]);
    assert!(aged > d("0"));

    new_company(&mut w.c, "Testing", "test").await;
    // Nothing from production can be seen, by listing, by id, by searching or in a report.
    assert_eq!(w.c.get("/api/r/ar_invoices").await["total"], json!(0));
    assert_eq!(w.c.get("/api/r/customers").await["total"], json!(0));
    assert_eq!(w.c.call("GET", &format!("/api/r/ar_invoices/{inv}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.call("GET", &format!("/api/r/customers/{customer}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.get(&format!("/api/search?q={number}")).await["rows"], json!([]));
    assert_eq!(num(&w.c.report("ar_aging", "").await.last().unwrap()["total"]), d("0"));
    // Nor used or changed from here.
    assert_ne!(w.c.call("PUT", &format!("/api/r/customers/{customer}"), Some(json!({"name":"Hacked"}))).await.0, StatusCode::OK);
    assert_eq!(w.c.act_raw("ar_invoices", &inv, "void", json!({})).await.0, StatusCode::NOT_FOUND);
    let (s, v) = w.c.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":customer,"lines":[{"description":"X","qty":"1","unit_price":"1"}]}))).await;
    assert_ne!(s, StatusCode::OK, "another company's customer can't be used: {v}");

    // Its own numbering, its own books, and its own settings.
    let there = w.c.make("customers", json!({"code":"T1","name":"Test customer"})).await;
    let test_inv = w.c.make("ar_invoices", json!({"party_id":there,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.act("ar_invoices", &test_inv, "release", json!({})).await;
    assert_eq!(w.c.read("ar_invoices", &test_inv).await["number"], json!(number.clone()), "numbering starts afresh, so the same number is no clash");
    assert_books_balance(&mut w.c).await;
    w.c.post("/api/admin/company", json!({"theme":"basic"})).await;

    switch(&mut w.c, &production).await;
    assert_eq!(num(&w.c.report("ar_aging", "").await.last().unwrap()["total"]), aged, "production's figures haven't moved");
    assert_eq!(w.c.read("customers", &customer).await["name"].as_str().map(|n| n != "Hacked"), Some(true));
    assert_eq!(w.c.get("/api/meta").await["theme"]["key"], "harbour", "settings are each company's own");
    assert_eq!(w.c.get("/api/r/ar_invoices").await["total"], json!(1));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn only_those_allowed_can_start_a_company_or_change_its_kind() {
    let st = state().await;
    let (mut owner, _) = signed_up(&st, "Main").await;
    assert_eq!(owner.get("/api/me").await["tenant"]["kind"], "production", "real unless you say otherwise");
    assert_eq!(owner.get("/api/me").await["can_create_company"], true);
    assert_eq!(owner.call("POST", "/api/auth/company", Some(json!({"company":"Odd","kind":"sandbox"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    let (mut clerk, _, _) = invited(&st, &mut owner, vec!["ar.*"]).await;
    assert_eq!(clerk.get("/api/me").await["can_create_company"], false);
    assert_eq!(clerk.call("POST", "/api/auth/company", Some(json!({"company":"Mine"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", "/api/admin/company", Some(json!({"kind":"test"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.get("/api/me").await["companies"].as_array().unwrap().len(), 1);

    // A role can be given just this.
    let (mut founder, _, _) = invited(&st, &mut owner, vec!["ar.read", "companies.create"]).await;
    assert_eq!(founder.get("/api/me").await["can_create_company"], true);
    let theirs = new_company(&mut founder, "Founder's own", "production").await;
    assert_eq!(tenant_id(&mut founder).await, theirs);
    assert!(founder.get("/api/me").await["tenant"]["role"].as_str().is_some());

    // An administrator can change a company's kind, and it shows at once.
    owner.post("/api/admin/company", json!({"kind":"test"})).await;
    assert_eq!(owner.get("/api/me").await["tenant"]["kind"], "test");
    assert_eq!(owner.call("POST", "/api/admin/company", Some(json!({"kind":"live"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn people_get_into_the_companies_they_are_given_and_no_others() {
    let st = state().await;
    let (mut owner, _) = signed_up(&st, "Main").await;
    let main = tenant_id(&mut owner).await;
    let (mut clerk, clerk_email, clerk_id) = invited(&st, &mut owner, vec!["ar.*"]).await;
    let second = new_company(&mut owner, "Second", "production").await;
    let test = new_company(&mut owner, "Testing", "test").await;

    // The clerk has just the one company, and can't see or switch to the others.
    assert_eq!(clerk.get("/api/me").await["companies"].as_array().unwrap().len(), 1);
    assert_eq!(clerk.call("POST", "/api/auth/switch", Some(json!({"tenant_id":second}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(clerk.call("GET", "/api/admin/access", None).await.0, StatusCode::FORBIDDEN);

    // Their administrator sees all three, and everyone in them.
    let a = owner.get("/api/admin/access").await;
    assert_eq!(a["companies"].as_array().unwrap().len(), 3, "{a}");
    let person = a["people"].as_array().unwrap().iter().find(|p| p["id"] == clerk_id.as_str()).unwrap_or_else(|| panic!("{a}"));
    assert_eq!(person["email"], clerk_email.as_str());
    assert!(person["access"][&main].is_object() && person["access"][&second].is_null());

    // Let them into the test company, with a limited role made there.
    switch(&mut owner, &test).await;
    let readonly = owner.make("roles", json!({"name":"Look only","perms":["ar.read"]})).await;
    let (s, v) = owner.call("PUT", "/api/admin/access", Some(json!({"user_id":clerk_id,"tenant_id":test,"role_id":readonly}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let me = clerk.get("/api/me").await;
    assert_eq!(me["companies"].as_array().unwrap().len(), 2);
    switch(&mut clerk, &test).await;
    // The role is the one for this company: they could write at Main, but not here.
    assert_eq!(clerk.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK);
    assert_eq!(clerk.call("POST", "/api/r/ar_invoices", Some(json!({"lines":[]}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("GET", "/api/r/vendors", None).await.0, StatusCode::FORBIDDEN);

    // Still nothing for them in the company they weren't given.
    assert_eq!(clerk.call("POST", "/api/auth/switch", Some(json!({"tenant_id":second}))).await.0, StatusCode::NOT_FOUND);

    // Giving access can be done from any company the administrator is in, as long as they administer the target.
    switch(&mut owner, &main).await;
    let look = owner.get("/api/admin/access").await;
    let role = look["companies"].as_array().unwrap().iter().find(|c| c["id"] == test.as_str()).unwrap()["roles"].as_array().unwrap().iter().find(|r| r["name"] == "Look only").unwrap()["id"].clone();

    // Roles belong to one company.
    let (s, _) = owner.call("PUT", "/api/admin/access", Some(json!({"user_id":clerk_id,"tenant_id":second,"role_id":role}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a role from another company");

    // Take it away: they're out at once, even mid-session, and put back to choosing.
    let (s, v) = owner.call("PUT", "/api/admin/access", Some(json!({"user_id":clerk_id,"tenant_id":test,"role_id":null}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(clerk.get("/api/me").await["tenant"], Value::Null);
    assert_eq!(clerk.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", "/api/auth/switch", Some(json!({"tenant_id":test}))).await.0, StatusCode::NOT_FOUND);
    switch(&mut clerk, &main).await;
    assert_eq!(clerk.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK, "their other company is untouched");

    // Their only company goes through the Users page, and an administrator can't remove themselves or the last admin.
    let (s, v) = owner.call("PUT", "/api/admin/access", Some(json!({"user_id":clerk_id,"tenant_id":main,"role_id":null}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let me_id = owner.get("/api/me").await["id"].as_str().unwrap().to_string();
    assert_eq!(owner.call("PUT", "/api/admin/access", Some(json!({"user_id":me_id,"tenant_id":main,"role_id":null}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let plain = owner.make("roles", json!({"name":"Plain","perms":["ar.read"]})).await;
    let (s, v) = owner.call("PUT", "/api/admin/access", Some(json!({"user_id":me_id,"tenant_id":main,"role_id":plain}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the last administrator stays one: {v}");
}

#[tokio::test]
async fn nobody_can_be_pulled_into_a_company_or_given_access_from_outside() {
    let st = state().await;
    let (mut a, _) = signed_up(&st, "A").await;
    let a_id = tenant_id(&mut a).await;
    let (mut b, _) = signed_up(&st, "B").await;
    let b_id = tenant_id(&mut b).await;
    let b_user = b.get("/api/me").await["id"].as_str().unwrap().to_string();
    let a_user = a.get("/api/me").await["id"].as_str().unwrap().to_string();
    let a_access = a.get("/api/admin/access").await;
    let a_role = admin_role(&a_access, &a_id);
    let b_access = b.get("/api/admin/access").await;
    let b_role = admin_role(&b_access, &b_id);

    // A stranger's id is no use, even with a good role: someone A doesn't know needs an invitation.
    assert_eq!(a.call("PUT", "/api/admin/access", Some(json!({"user_id":b_user,"tenant_id":a_id,"role_id":a_role}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(b.get("/api/me").await["companies"].as_array().unwrap().len(), 1);
    // Nor can anyone give access to a company they don't administer, including themselves.
    assert_eq!(a.call("PUT", "/api/admin/access", Some(json!({"user_id":a_user,"tenant_id":b_id,"role_id":b_role}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(a.get("/api/me").await["companies"].as_array().unwrap().len(), 1);
    // Each sees only its own.
    assert_eq!(a_access["companies"].as_array().unwrap().len(), 1);
    assert!(!a_access.to_string().contains(&b_user));

    // Someone who can only read administration in the target company can look, not change.
    let viewer_role = b.make("roles", json!({"name":"Auditor","perms":["admin.read"]})).await;
    let inv = b.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":viewer_role})).await;
    let mut viewer = anon(&st);
    viewer.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Auditor","password":PASSWORD})).await;
    let v = viewer.get("/api/admin/access").await;
    assert_eq!(v["companies"][0]["can_edit"], false, "{v}");
    assert_eq!(viewer.call("PUT", "/api/admin/access", Some(json!({"user_id":b_user,"tenant_id":b_id,"role_id":viewer_role}))).await.0, StatusCode::FORBIDDEN);

    // The API's own tokens don't reach across companies at all.
    let token = a.post("/api/admin/tokens", json!({"name":"t"})).await["token"].as_str().unwrap().to_string();
    let mut api = anon(&st);
    api.bearer = Some(token);
    assert_eq!(api.call("GET", "/api/admin/access", None).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_test_company_sends_nothing_outside() {
    let plain = state().await;
    let mut st = plain.clone();
    let captured = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(captured.clone());
    let mut w = world(&st).await;

    // Production sends.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"1"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let (s, v) = w.c.act_raw("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(captured.lock().unwrap().len(), 1);

    // The same company marked as a test company doesn't, and says why.
    w.c.post("/api/admin/company", json!({"kind":"test"})).await;
    let (s, v) = w.c.act_raw("ar_invoices", &inv, "email", json!({"to":"customer@example.com"})).await;
    assert_ne!(s, StatusCode::OK, "{v}");
    assert!(v.to_string().contains("test company"), "{v}");
    assert_eq!(captured.lock().unwrap().len(), 1, "no second email");
    let log = w.c.get("/api/r/email_log?limit=5").await;
    assert_eq!(log["rows"][0]["status"], "failed", "{log}");
    assert!(log["rows"][0]["error"].to_string().contains("test company"), "{log}");

    // Inviting a colleague to try things out still works: that's for the people using it, not customers.
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    keelson::mailbox::send(&st, tenant, "notices", "tester@example.com", "You are invited", "Hello".into(), None).await.unwrap();
    assert!(keelson::mailbox::send(&st, tenant, "invoices", "customer@example.com", "Invoice", "Hello".into(), None).await.is_err());
    assert_eq!(captured.lock().unwrap().len(), 2, "only the invitation went");
}

#[tokio::test]
async fn a_test_company_leaves_other_systems_alone() {
    use axum::{Router, routing::post};
    let hits: Arc<Mutex<u32>> = Arc::default();
    let h = hits.clone();
    let app = Router::new().route("/hook", post(move || {
        let h = h.clone();
        async move { *h.lock().unwrap() += 1; StatusCode::OK }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let st = {
        let base = state().await;
        let mut cfg = (*base.cfg).clone();
        cfg.allow_private_urls = true;
        keelson::AppState { cfg: Arc::new(cfg), ..base }
    };
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    w.c.make("webhook_endpoints", json!({"name":"Mine","url":format!("http://127.0.0.1:{port}/hook"),"events":"ar_invoices.release"})).await;
    w.c.post("/api/admin/company", json!({"kind":"test"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"1"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    keelson::webhooks::deliver_due(&st, &owner).await.unwrap();
    assert_eq!(*hits.lock().unwrap(), 0, "the other system heard nothing");
    // No taking real money either.
    let ctx_money = w.c.call("POST", &format!("/api/r/ar_invoices/{inv}/actions/pay_link"), Some(json!({}))).await;
    assert!(ctx_money.1.to_string().contains("test company"), "{ctx_money:?}");
    let log = w.c.get("/api/r/webhook_deliveries?limit=10").await;
    assert!(log.to_string().contains("test company"), "{log}");
}
