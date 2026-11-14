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
    keelson::mailbox::send(&st, tenant, "notices", "tester@example.com", "You are invited", "Hello".to_string(), None).await.unwrap();
    assert!(keelson::mailbox::send(&st, tenant, "invoices", "customer@example.com", "Invoice", "Hello".to_string(), None).await.is_err());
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

// ---------- copying a company

fn with_admin(st: &keelson::AppState) -> keelson::AppState {
    let mut s = st.clone();
    let mut cfg = (*s.cfg).clone();
    cfg.admin_database_url = Some(admin_url());
    s.cfg = Arc::new(cfg);
    s
}
async fn owner_db() -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap()
}
/// A full company: a year of invoices, bills, stock, projects and pay.
async fn demo_company(st: &keelson::AppState) -> Client {
    let email = format!("{}@demo.example", uuid::Uuid::new_v4());
    keelson::demo::seed(st, &email, PASSWORD).await.unwrap();
    let mut c = anon(st);
    let (s, v) = c.call("POST", "/api/auth/login", Some(json!({"email":email,"password":PASSWORD}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    c
}

#[tokio::test]
async fn every_table_and_every_sensitive_column_has_been_decided_on() {
    use keelson::company_copy::*;
    let owner = owner_db().await;
    state().await;
    let tables: Vec<String> = sqlx::query_scalar("select c.table_name::text from information_schema.columns c join information_schema.tables t using (table_schema, table_name) where c.column_name = 'tenant_id' and c.table_schema = 'public' and t.table_type = 'BASE TABLE'").fetch_all(&owner).await.unwrap();
    for t in &tables {
        assert!(COPIED.contains(&t.as_str()) != LEFT_OUT.contains(&t.as_str()), "{t} must be on exactly one of COPIED and LEFT_OUT");
    }
    for t in COPIED.iter().chain(LEFT_OUT) {
        assert!(tables.iter().any(|x| x == t), "{t} isn't a table");
    }
    // Anything that looks secret or personal in a copied table has to be blanked, or a named exception.
    let safe = ["bank_account_id", "from_bank_account_id", "to_bank_account_id"];
    let columns: Vec<(String, String)> = sqlx::query_as("select table_name::text, column_name::text from information_schema.columns where table_schema = 'public' and column_name ~* '(enc$|secret|token|password|bank|sort_code|iban|account_number|swift|bic|ni_number|national_insurance|nino|utr|date_of_birth|salary|wage|hash|certificate|private_key|api_key|tax_reference)'").fetch_all(&owner).await.unwrap();
    for (table, column) in columns {
        if !COPIED.contains(&table.as_str()) || safe.contains(&column.as_str()) {
            continue;
        }
        let blanked = BLANKED.iter().any(|(t, cols)| *t == table && cols.contains(&column.as_str()));
        assert!(blanked, "{table}.{column} looks sensitive and would be copied");
    }
    // The company's own row: decided column by column too.
    let own: Vec<String> = sqlx::query_scalar("select column_name::text from information_schema.columns where table_schema = 'public' and table_name = 'tenants'").fetch_all(&owner).await.unwrap();
    for c in &own {
        assert!(COMPANY_COPIED.contains(&c.as_str()) != COMPANY_LEFT_OUT.contains(&c.as_str()), "tenants.{c} must be on exactly one list");
    }
}

#[tokio::test]
async fn a_copy_matches_its_original_to_the_penny_and_then_goes_its_own_way() {
    let st = with_admin(&state().await);
    let mut c = demo_company(&st).await;
    let prod = c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let reports = ["trial_balance", "balance_sheet", "ar_aging", "ap_aging", "income_statement"];
    let period = "from=2000-01-01&to=2100-01-01&as_of=2100-01-01";
    let mut before = vec![];
    for r in reports {
        before.push(c.get(&format!("/api/reports/{r}?{period}")).await["rows"].clone());
    }
    let lists = ["ar_invoices", "ap_bills", "sales_orders", "purchase_orders", "items", "customers", "vendors", "journals", "employees", "projects", "stock_moves"];
    let mut counts = vec![];
    for l in lists {
        let (s, v) = c.call("GET", &format!("/api/r/{l}?limit=1"), None).await;
        counts.push(if s == StatusCode::OK { v["total"].clone() } else { json!(null) });
    }
    assert!(counts[0].as_i64().unwrap() > 10, "a real company to copy: {counts:?}");

    let (s, v) = c.call("POST", "/api/admin/company/copy", Some(json!({"name":"Demo Test"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let copy = v["id"].as_str().unwrap().to_string();

    // You are put in it, and it says what it is.
    let me = c.get("/api/me").await;
    assert_eq!(me["tenant"]["id"], copy.as_str());
    assert_eq!(me["tenant"]["kind"], "test");
    assert!(me["tenant"]["copied_from"].as_str().is_some(), "{me}");
    assert_eq!(c.get("/api/me").await["companies"].as_array().unwrap().len(), 2);

    // The same records and the same figures, report by report.
    for (r, was) in reports.iter().zip(&before) {
        assert_eq!(&c.get(&format!("/api/reports/{r}?{period}")).await["rows"], was, "{r}");
    }
    for (l, was) in lists.iter().zip(&counts) {
        let (s, v) = c.call("GET", &format!("/api/r/{l}?limit=1"), None).await;
        if s == StatusCode::OK {
            assert_eq!(&v["total"], was, "{l}");
        }
    }
    assert_books_balance(&mut c).await;

    // What must not travel, didn't.
    let owner = owner_db().await;
    for (table, column) in [("bank_accounts", "iban"), ("business_accounts", "iban"), ("business_accounts", "sort_code"), ("business_accounts", "account_number"), ("employees", "date_of_birth"), ("employees", "annual_salary"), ("employees", "tax_reference"), ("employees", "address")] {
        let filled: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table} where tenant_id = $1::uuid and {column} is not null and {column}::text !~ '^(0(\\.0+)?)?$'"))).bind(&copy).fetch_one(&owner).await.unwrap();
        assert_eq!(filled, 0, "{table}.{column}");
    }
    for table in keelson::company_copy::LEFT_OUT.iter().filter(|t| **t != "memberships" && **t != "custom_themes") {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table} where tenant_id = $1::uuid"))).bind(&copy).fetch_one(&owner).await.unwrap();
        // Anything here was written since the copy, by the app, and that's only ever the copy's own history.
        assert!(n == 0 || *table == "audit_log", "{table} has {n} rows");
    }
    let members: i64 = sqlx::query_scalar("select count(*) from memberships where tenant_id = $1::uuid").bind(&copy).fetch_one(&owner).await.unwrap();
    assert_eq!(members, 1, "only the person who made it can get in");
    let bare: (Option<String>, Option<String>, Option<String>) = sqlx::query_as("select doc_bank_details, rti_password_enc, stripe_subscription_id from tenants where id = $1::uuid").bind(&copy).fetch_one(&owner).await.unwrap();
    assert_eq!(bare, (None, None, None));

    // It works: new documents carry on the numbering, post properly, and only touch the copy.
    let customer = c.get("/api/r/customers?limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    let inv = c.make("ar_invoices", json!({"party_id":customer,"lines":[{"description":"Only in the copy","qty":"1","unit_price":"123.45"}]})).await;
    c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_books_balance(&mut c).await;
    let copied_customer = customer.clone();
    c.call("PUT", &format!("/api/r/customers/{copied_customer}"), Some(json!({"name":"Renamed in the copy"}))).await;
    assert_ne!(c.get(&format!("/api/reports/ar_aging?{period}")).await["rows"], before[2], "the copy moved");

    switch(&mut c, &prod).await;
    for (r, was) in reports.iter().zip(&before) {
        assert_eq!(&c.get(&format!("/api/reports/{r}?{period}")).await["rows"], was, "{r} in the original didn't move");
    }
    assert_eq!(c.call("GET", &format!("/api/r/ar_invoices/{inv}"), None).await.0, StatusCode::NOT_FOUND, "the copy's invoice isn't here");
    assert_ne!(c.read("customers", &customer).await["name"], "Renamed in the copy", "the same id here is its own record");
    // And work in the original doesn't reach the copy.
    let later = c.make("customers", json!({"code":"LATER","name":"After the copy"})).await;
    switch(&mut c, &copy).await;
    assert_eq!(c.call("GET", &format!("/api/r/customers/{later}"), None).await.0, StatusCode::NOT_FOUND);

    // A copy can't become production, however it is asked.
    let (s, v) = c.call("POST", "/api/admin/company", Some(json!({"kind":"production"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(c.get("/api/me").await["tenant"]["kind"], "test");
}

#[tokio::test]
async fn only_an_administrator_copies_or_deletes_and_only_test_companies_go() {
    let st = with_admin(&state().await);
    let mut w = world(&st).await;
    let prod = tenant_id(&mut w.c).await;
    let name = w.c.get("/api/me").await["tenant"]["name"].as_str().unwrap().to_string();
    let (mut clerk, _, clerk_id) = invited(&st, &mut w.c, vec!["ar.*"]).await;
    assert_eq!(clerk.call("POST", "/api/admin/company/copy", Some(json!({"name":"Mine"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.get("/api/me").await["companies"].as_array().unwrap().len(), 1);
    assert_eq!(w.c.call("POST", "/api/admin/company/copy", Some(json!({"name":"  "}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Production can't be deleted, even with the right name typed.
    let (s, v) = w.c.call("POST", "/api/admin/company/delete", Some(json!({"name":name}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(tenant_id(&mut w.c).await, prod);

    let copy = w.c.post("/api/admin/company/copy", json!({"name":"Doomed"})).await["id"].as_str().unwrap().to_string();
    // The clerk wasn't brought along.
    assert_eq!(clerk.call("POST", "/api/auth/switch", Some(json!({"tenant_id":copy}))).await.0, StatusCode::NOT_FOUND);
    // Letting them in works as for any company, and they can't delete it with a clerk's role.
    let access = w.c.get("/api/admin/access").await;
    let role = access["companies"].as_array().unwrap().iter().find(|c| c["id"] == copy.as_str()).unwrap()["roles"].as_array().unwrap().iter().find(|r| r["name"] != "Administrator" && r["name"] != "Owner").unwrap()["id"].clone();
    assert_eq!(w.c.call("PUT", "/api/admin/access", Some(json!({"user_id":clerk_id,"tenant_id":copy,"role_id":role}))).await.0, StatusCode::OK);
    switch(&mut clerk, &copy).await;
    if clerk.get("/api/me").await["perms"].to_string().contains("admin.write") { panic!("picked a role with admin rights"); }
    assert_eq!(clerk.call("POST", "/api/admin/company/delete", Some(json!({"name":"Doomed"}))).await.0, StatusCode::FORBIDDEN);

    // The wrong name changes nothing.
    assert_eq!(w.c.call("POST", "/api/admin/company/delete", Some(json!({"name":"doomed"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, v) = w.c.call("POST", "/api/admin/company/delete", Some(json!({"name":"Doomed"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Gone completely, and everyone in it is put back to choosing.
    let owner = owner_db().await;
    let tables: Vec<String> = sqlx::query_scalar("select c.table_name::text from information_schema.columns c join information_schema.tables t using (table_schema, table_name) where c.column_name = 'tenant_id' and c.table_schema = 'public' and t.table_type = 'BASE TABLE'").fetch_all(&owner).await.unwrap();
    for t in tables {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {t} where tenant_id = $1::uuid"))).bind(&copy).fetch_one(&owner).await.unwrap();
        assert_eq!(n, 0, "{t}");
    }
    let left: i64 = sqlx::query_scalar("select count(*) from sessions where active_tenant_id = $1::uuid").bind(&copy).fetch_one(&owner).await.unwrap();
    assert_eq!(left, 0, "no sign-in still points at it");
    assert_eq!(clerk.get("/api/me").await["tenant"], Value::Null);
    assert_eq!(clerk.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.c.get("/api/me").await["companies"].as_array().unwrap().len(), 1);
    // The original is untouched by the copy coming and going.
    switch(&mut w.c, &prod).await;
    assert_eq!(w.c.call("GET", &format!("/api/r/customers/{}", w.customer.clone()), None).await.0, StatusCode::OK);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn inside_a_company_you_only_ever_see_that_company() {
    let st = with_admin(&state().await);
    let mut c = demo_company(&st).await;
    let prod = tenant_id(&mut c).await;
    let staff_before = c.get("/api/system/status").await["counts"]["staff"].clone();
    invited(&st, &mut c, vec!["ar.*"]).await;
    new_company(&mut c, "Elsewhere", "production").await;
    switch(&mut c, &prod).await;
    c.post("/api/admin/company/copy", json!({"name":"Copy"})).await;
    switch(&mut c, &prod).await;
    let me = c.get("/api/me").await["id"].as_str().unwrap().to_string();

    // A person in three companies, one a copy with the very same role ids: the database shows only this one.
    let owner_app = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&app_url()).await.unwrap();
    let mut tx = owner_app.begin().await.unwrap();
    sqlx::query("select set_config('app.tenant_id', $1, true), set_config('app.user_id', $2, true)").bind(&prod).bind(&me).execute(&mut *tx).await.unwrap();
    let mine: Vec<uuid::Uuid> = sqlx::query_scalar("select tenant_id from memberships where user_id = $1::uuid").bind(&me).fetch_all(&mut *tx).await.unwrap();
    assert_eq!(mine, vec![prod.parse::<uuid::Uuid>().unwrap()], "only this company's row");
    let tenants: i64 = sqlx::query_scalar("select count(*) from tenants").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(tenants, 1);
    tx.rollback().await.unwrap();
    // Before choosing, you see all of yours, and that is all you see.
    let mut tx = owner_app.begin().await.unwrap();
    sqlx::query("select set_config('app.user_id', $1, true)").bind(&me).execute(&mut *tx).await.unwrap();
    let all: i64 = sqlx::query_scalar("select count(*) from memberships").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(all, 3, "yours in each of your companies");
    tx.rollback().await.unwrap();

    // So the guards hold however many companies you are in. The last administrator can't step down here, even
    // though the same person is an administrator with the same role id in the copy.
    let plain = c.make("roles", json!({"name":"Plain","perms":["ar.read"]})).await;
    let (s, v) = c.call("PUT", "/api/admin/access", Some(json!({"user_id":me,"tenant_id":prod,"role_id":plain}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let memberships = c.get("/api/r/memberships?limit=100").await;
    let mine = memberships["rows"].as_array().unwrap().iter().find(|m| m["user_id"] == me.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    let (s, v) = c.call("PUT", &format!("/api/r/memberships/{mine}"), Some(json!({"role_id":plain}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    // Counts are this company's.
    let staff = c.get("/api/system/status").await["counts"]["staff"].as_i64().unwrap();
    assert_eq!(staff, staff_before.as_i64().unwrap() + 1, "this company's people, not everyone's elsewhere");
    let people = c.get("/api/admin/users").await["people"].as_array().unwrap().len();
    assert_eq!(people as i64, staff, "listed once each, despite the copy");
    // You look after every company you're in here, so nothing about your own account is off limits.
    let shared = c.get("/api/admin/users").await["people"].as_array().unwrap().iter().find(|p| p["you"] == true).unwrap()["shared"].clone();
    assert_eq!(shared, false);
}

#[tokio::test]
async fn each_person_orders_their_own_companies() {
    let st = state().await;
    let (mut c, email) = signed_up(&st, "Beta").await;
    let beta = tenant_id(&mut c).await;
    let alpha = new_company(&mut c, "Alpha", "production").await;
    let test = new_company(&mut c, "Aardvark test", "test").await;
    let names = |me: &Value| me["companies"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&c.get("/api/me").await), ["Alpha", "Beta", "Aardvark test"], "until someone chooses: production first, by name");

    assert_eq!(c.call("PUT", "/api/auth/company-order", Some(json!({"order":[test,beta,alpha]}))).await.0, StatusCode::OK);
    assert_eq!(names(&c.get("/api/me").await), ["Aardvark test", "Beta", "Alpha"]);
    // It lasts, and is the same when signing in afresh with a choice to make.
    let mut again = anon(&st);
    again.post("/api/auth/login", json!({"email":email,"password":PASSWORD})).await;
    assert_eq!(names(&again.get("/api/me").await), ["Aardvark test", "Beta", "Alpha"]);
    // A company joined later simply goes at the end.
    let later = new_company(&mut c, "Zed", "production").await;
    assert_eq!(names(&c.get("/api/me").await).last().unwrap(), "Zed", "{later}");
    // Someone else's company in the list gains nothing, and someone else's order is their own.
    let (mut other, _) = signed_up(&st, "Other").await;
    let theirs = tenant_id(&mut other).await;
    assert_eq!(c.call("PUT", "/api/auth/company-order", Some(json!({"order":[theirs,alpha]}))).await.0, StatusCode::OK);
    assert!(!names(&c.get("/api/me").await).contains(&"Other".to_string()));
    assert_eq!(names(&c.get("/api/me").await)[0], "Alpha");
    assert_eq!(names(&other.get("/api/me").await), ["Other"]);
    assert_eq!(anon(&st).call("PUT", "/api/auth/company-order", Some(json!({"order":[]}))).await.0, StatusCode::UNAUTHORIZED);
}
