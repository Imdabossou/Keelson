//! Attacks found by reviewing the whole system. Each failed before its fix.
use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

fn totp_now(secret_b32: &str) -> String {
    let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let (mut buf, mut bits, mut out) = (0u32, 0, vec![]);
    for ch in secret_b32.bytes() {
        let v = alpha.iter().position(|x| *x == ch).unwrap() as u32;
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            out.push((buf >> (bits - 8)) as u8);
            bits -= 8;
            buf &= (1 << bits) - 1;
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    keelson::totp::code_at(&out, now / 30)
}

#[tokio::test]
async fn a_stolen_password_and_a_self_made_invite_cannot_skip_two_factor() {
    let st = state().await;
    // The victim has two-factor on.
    let mut victim = company(&st, "GBP").await;
    let email = victim.get("/api/me").await["email"].as_str().unwrap().to_string();
    let private = victim.make("branches", json!({"code":"SECRET","name":"Victim's private branch"})).await;
    let setup = victim.post("/api/auth/2fa/setup", json!({})).await;
    victim.post("/api/auth/2fa/enable", json!({"code":totp_now(setup["secret"].as_str().unwrap())})).await;

    // The attacker knows the password, runs their own company, and invites the victim's address.
    let mut attacker = company(&st, "GBP").await;
    let role = attacker.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Viewer").unwrap()["id"].clone();
    let inv = attacker.post("/api/admin/invites", json!({"email":email,"role_id":role})).await;
    let mut session = anon(&st);
    let (_, reply) = session.call("POST", "/api/auth/accept-invite", Some(json!({"token":inv["token"],"password":"correct-horse-battery"}))).await;
    assert!(session.cookie.is_none(), "no session without the second factor: {reply}");
    let (s, _) = session.call("GET", &format!("/api/r/branches/{private}"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_plain_employee_list_does_not_leak_payroll_details() {
    let st = state().await;
    let mut w = world(&st).await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Sam","annual_salary":"91234","tax_code":"1257L","tax_reference":"AB123456C","date_of_birth":"1980-05-06","gender":"M","address":"1 Home Street","student_loan_plan":"2"})).await;
    // Project staff need to pick employees, but have no business seeing their pay.
    let roles = w.c.get("/api/r/roles?limit=100").await;
    let role = roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Projects").unwrap()["id"].clone();
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut staff = anon(&st);
    staff.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"P","password":"correct-horse-battery"})).await;
    let list = staff.get("/api/r/employees").await.to_string();
    let one = staff.get(&format!("/api/r/employees/{e}")).await.to_string();
    let csv = staff.get("/api/r/employees/export.csv").await.to_string();
    for text in [&list, &one, &csv] {
        for secret in ["91234", "AB123456C", "1980-05-06", "1 Home Street", "1257L"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
    }
    let (s, _) = staff.call("GET", &format!("/api/r/payroll_employees/{e}"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Payroll and a company's own full export still see it all.
    let full = w.c.get(&format!("/api/r/payroll_employees/{e}")).await;
    assert_eq!(full["tax_reference"], "AB123456C");
    assert!(w.c.get("/api/admin/export").await.to_string().contains("AB123456C"), "the owner's export is complete");
    // Secrets stay out of even that.
    let conn = w.c.make("shop_connections", json!({"name":"S","platform":"shopify"})).await;
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"super-secret-shop-key"})).await;
    let export = w.c.get("/api/admin/export").await.to_string();
    assert!(!export.contains("secret_enc") && !export.contains("token_hash") && !export.contains("password_hash"), "{}", &export[..200]);
}

#[tokio::test]
async fn editing_only_the_lines_of_an_approved_document_needs_a_new_approval() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Accountant").unwrap()["id"].clone();
    w.c.make("approval_rules", json!({"resource":"ar_invoices","min_amount":"0","role_id":role})).await;
    let cheap = w.c.make("items", json!({"sku":"A","name":"A","type":"service"})).await;
    let other = w.c.make("items", json!({"sku":"B","name":"B","type":"service"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"item_id":cheap,"qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let req = w.c.get("/api/r/approval_requests?filter.status=pending").await["rows"][0]["id"].as_str().unwrap().to_string();
    let inv2 = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut acct = anon(&st);
    acct.post("/api/auth/accept-invite", json!({"token":inv2["token"],"name":"A","password":"correct-horse-battery"})).await;
    acct.act("approval_requests", &req, "approve", json!({})).await;
    // Same total, different goods, sent as lines alone with no other field.
    let (s, v) = w.c.call("PUT", &format!("/api/r/ar_invoices/{inv}"), Some(json!({"lines":[{"item_id":other,"qty":"1","unit_price":"100"}]}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert!(r["message"].is_string(), "the approval was for different lines: {r}");
    assert_eq!(w.c.read("ar_invoices", &inv).await["status"], "draft");
}

#[tokio::test]
async fn numbers_too_big_to_handle_are_refused_not_crashed_on() {
    let st = state().await;
    let mut w = world(&st).await;
    let (s, _) = w.c.call("POST", "/api/r/purchase_orders", Some(json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"99999999999999","unit_price":"99999999999999"}]}))).await;
    assert!(s.is_client_error(), "too big to store is the caller's problem, plainly: {s}");
    // Negative prices on stock would put negative value into inventory.
    let (s, _) = w.c.call("POST", "/api/r/purchase_orders", Some(json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"1","unit_price":"-5"}]}))).await;
    assert_ne!(s, StatusCode::OK, "negative cost");
    let off = w.c.lookup_id("accounts", "3000").await;
    let (s, _) = w.c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":off,"lines":[{"item_id":w.widget,"qty":"1","unit_cost":"-5"}]}))).await;
    assert_ne!(s, StatusCode::OK, "negative cost");
    // The server is still fine afterwards.
    w.c.get("/api/me").await;
}

#[tokio::test]
async fn portal_people_do_not_see_a_companys_custom_setup() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("custom_fields", json!({"resource":"customers","name":"risk_rating","label":"Internal risk rating"})).await;
    let i = w.c.post("/api/admin/portal-invite", json!({"customer_id":w.customer,"email":format!("{}@c.example", uuid::Uuid::new_v4())})).await;
    let mut p = anon(&st);
    p.post("/api/auth/accept-invite", json!({"token":i["token"],"name":"Buyer","password":"correct-horse-battery"})).await;
    assert!(!p.get("/api/meta").await.to_string().contains("risk_rating"));
}

#[tokio::test]
async fn people_can_end_all_their_sessions_and_see_recent_sign_ins() {
    let st = state().await;
    let mut a = company(&st, "GBP").await;
    let email = a.get("/api/me").await["email"].as_str().unwrap().to_string();
    let mut b = anon(&st);
    b.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    let mut wrong = anon(&st);
    wrong.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"wrong-password-here"}))).await;
    let events = a.get("/api/auth/events").await;
    let kinds: Vec<&str> = events["rows"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"signed_in") && kinds.contains(&"wrong_password"), "{kinds:?}");
    a.post("/api/auth/logout-all", json!({})).await;
    let (s, _) = b.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "every other device is out");
    let (s, _) = a.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "and this one");
}

#[tokio::test]
async fn the_api_is_rate_limited_per_credential() {
    let base = state().await;
    let mut cfg = (*base.cfg).clone();
    cfg.api_rate_per_minute = 5;
    let mut st = base.clone();
    st.cfg = std::sync::Arc::new(cfg);
    let mut c = company(&st, "GBP").await;
    let mut last = StatusCode::OK;
    for _ in 0..8 {
        last = c.call("GET", "/api/r/branches", None).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    // Someone else, and the health check, are not held up by that.
    let mut other = company(&base, "GBP").await;
    other.get("/api/r/branches").await;
}
