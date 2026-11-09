use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

/// `name@domain` moved under a subdomain unique to this test run, so the tests also pass
/// on a database that earlier runs have used. Letter case is kept for the case checks.
fn addr(a: &str) -> String {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let run = RUN.get_or_init(|| uuid::Uuid::new_v4().simple().to_string()[..10].to_string());
    let (name, domain) = a.split_once('@').unwrap();
    format!("{name}@r{run}.{domain}")
}

async fn clerk_role(c: &mut Client) -> String {
    c.make("roles", json!({"name":"Clerk","perms":["ar.*"]})).await
}

async fn invite(st: &keelson::AppState, w: &mut Client, email: &str, role: &str, name: Option<&str>) -> Client {
    let inv = w.post("/api/admin/invites", json!({"email":email,"role_id":role,"name":name})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":name.unwrap_or("Someone"),"password":"correct-horse-battery"})).await;
    t
}

async fn person(c: &mut Client, email: &str) -> Value {
    let d = c.get("/api/admin/users").await;
    d["people"].as_array().unwrap().iter().find(|p| p["email"] == email).cloned().unwrap_or_else(|| panic!("{email}: {d}"))
}

#[tokio::test]
async fn people_are_listed_invited_and_edited() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = clerk_role(&mut w.c).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":&*addr("Pat@Example.com"),"role_id":role,"name":"Pat Lee"})).await;
    let d = w.c.get("/api/admin/users").await;
    assert_eq!(d["invites"][0]["email"], addr("pat@example.com"));
    assert_eq!(d["invites"][0]["name"], "Pat Lee");
    // The name given by the administrator is used if they don't type one.
    let mut pat = anon(&st);
    pat.post("/api/auth/accept-invite", json!({"token":inv["token"],"password":"correct-horse-battery"})).await;
    assert_eq!(pat.get("/api/me").await["name"], "Pat Lee");
    let p = person(&mut w.c, &addr("pat@example.com")).await;
    assert_eq!((p["role"].as_str().unwrap(), p["active"].as_bool().unwrap(), p["shared"].as_bool().unwrap(), p["you"].as_bool().unwrap()), ("Clerk", true, false, false));
    assert_eq!(w.c.get("/api/admin/users").await["invites"].as_array().unwrap().len(), 0);
    let mine = w.c.get("/api/me").await["email"].as_str().unwrap().to_string();
    assert!(person(&mut w.c, &mine).await["you"].as_bool().unwrap());
    // Edit name and email: they sign in with the new one, and the old session ends.
    let id = p["id"].as_str().unwrap().to_string();
    let (s, m) = w.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"name":"Patricia Lee","email":&*addr("Patricia@Example.com")}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(pat.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    let mut again = anon(&st);
    again.post("/api/auth/login", json!({"email":&*addr("patricia@example.com"),"password":"correct-horse-battery"})).await;
    assert_eq!(again.get("/api/me").await["name"], "Patricia Lee");
    // Bad or taken addresses are refused.
    for bad in [json!({"email":"nope"}), json!({"email":mine}), json!({"name":"  "}), json!({"role_id":uuid::Uuid::new_v4()})] {
        assert_eq!(w.c.call("PUT", &format!("/api/admin/users/{id}"), Some(bad.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    // Switched off, they can't get in.
    w.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"active":false}))).await;
    assert_ne!(again.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    w.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"active":true}))).await;
}

#[tokio::test]
async fn a_company_always_keeps_an_administrator() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = clerk_role(&mut w.c).await;
    let email = w.c.get("/api/me").await["email"].as_str().unwrap().to_string();
    let me = person(&mut w.c, &email).await["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("PUT", &format!("/api/admin/users/{me}"), Some(json!({"active":false}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, m) = w.c.call("PUT", &format!("/api/admin/users/{me}"), Some(json!({"role_id":role}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the last one can't step down");
    assert!(m.to_string().contains("administrator"), "{m}");
    assert_eq!(w.c.call("DELETE", &format!("/api/admin/users/{me}"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nor delete themselves");
    assert_eq!(person(&mut w.c, &email).await["role"], "Administrator");
}

#[tokio::test]
async fn deleting_removes_access_and_the_account_if_it_was_only_here() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = clerk_role(&mut w.c).await;
    let mut gone = invite(&st, &mut w.c, &addr("gone@example.com"), &role, Some("Gone")).await;
    let id = person(&mut w.c, &addr("gone@example.com")).await["id"].as_str().unwrap().to_string();
    // Their work stays on record.
    let p = w.customer.clone();
    let inv = gone.make("ar_invoices", json!({"party_id":p,"lines":[{"description":"Mine","qty":"1","unit_price":"5"}]})).await;
    let branch = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    w.c.make("branch_access", json!({"membership_id":id,"branch_id":branch})).await;
    let (s, m) = w.c.call("DELETE", &format!("/api/admin/users/{id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["account_deleted"], true);
    assert_ne!(gone.call("GET", "/api/me", None).await.0, StatusCode::OK);
    assert_eq!(w.c.read("ar_invoices", &inv).await["lines"][0]["description"], "Mine");
    let mut again = anon(&st);
    assert_ne!(again.call("POST", "/api/auth/login", Some(json!({"email":&*addr("gone@example.com"),"password":"correct-horse-battery"}))).await.0, StatusCode::OK);
    assert_eq!(w.c.call("DELETE", &format!("/api/admin/users/{id}"), None).await.0, StatusCode::NOT_FOUND);
    // Invited again, it's a new person.
    let back = invite(&st, &mut w.c, &addr("gone@example.com"), &role, Some("Back")).await;
    assert_eq!(back.clone().get("/api/me").await["name"], "Back");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn someone_in_two_companies_only_changes_themselves() {
    let st = state().await;
    let mut a = world(&st).await;
    let mut b = world(&st).await;
    let (ra, rb) = (clerk_role(&mut a.c).await, clerk_role(&mut b.c).await);
    let mut shared = invite(&st, &mut a.c, &addr("both@example.com"), &ra, Some("Both")).await;
    let inv = b.c.post("/api/admin/invites", json!({"email":&*addr("both@example.com"),"role_id":rb})).await;
    let mut t = anon(&st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"password":"correct-horse-battery"})).await;
    let p = person(&mut a.c, &addr("both@example.com")).await;
    assert_eq!(p["shared"], true);
    let id = p["id"].as_str().unwrap().to_string();
    // None of these could take over their access to the other company.
    for bad in [json!({"email":&*addr("attacker@example.com")}), json!({"name":"Renamed"})] {
        let (s, m) = a.c.call("PUT", &format!("/api/admin/users/{id}"), Some(bad.clone())).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert!(m.to_string().contains("another company"), "{m}");
    }
    assert_eq!(a.c.call("POST", &format!("/api/admin/users/{id}/reset-password"), Some(json!({}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(a.c.call("POST", &format!("/api/admin/users/{id}/reset-two-factor"), Some(json!({}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Sending their current details unchanged is fine, and the role is this company's to set.
    assert_eq!(a.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"name":"Both","email":&*addr("both@example.com")}))).await.0, StatusCode::OK);
    let (s, m) = a.c.call("DELETE", &format!("/api/admin/users/{id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(m["account_deleted"], false, "still in the other company");
    assert_eq!(shared.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::FORBIDDEN, "no longer in this one");
    // Now in one company, the other administrator can manage them.
    let id2 = person(&mut b.c, &addr("both@example.com")).await["id"].as_str().unwrap().to_string();
    assert_eq!(b.c.call("POST", &format!("/api/admin/users/{id2}/reset-password"), Some(json!({}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_reset_link_works_once_and_only_administrators_get_this_far() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = clerk_role(&mut w.c).await;
    invite(&st, &mut w.c, &addr("c@example.com"), &role, Some("Clerk")).await;
    let id = person(&mut w.c, &addr("c@example.com")).await["id"].as_str().unwrap().to_string();
    let r = w.c.post(&format!("/api/admin/users/{id}/reset-password"), json!({})).await;
    let token = r["path"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let mut user = anon(&st);
    user.post("/api/auth/reset", json!({"token":token,"password":"another-good-password-1"})).await;
    let mut login = anon(&st);
    login.post("/api/auth/login", json!({"email":&*addr("c@example.com"),"password":"another-good-password-1"})).await;
    assert_eq!(anon(&st).call("POST", "/api/auth/reset", Some(json!({"token":token,"password":"another-good-password-2"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // A clerk gets nowhere, and another company's administrator can't reach this person.
    for (m, p, b) in [("GET", "/api/admin/users".to_string(), None), ("PUT", format!("/api/admin/users/{id}"), Some(json!({"active":false}))), ("DELETE", format!("/api/admin/users/{id}"), None), ("POST", format!("/api/admin/users/{id}/reset-password"), Some(json!({})))] {
        assert_eq!(login.call(m, &p, b).await.0, StatusCode::FORBIDDEN, "{p}");
    }
    let mut other = world(&st).await;
    assert_eq!(other.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"active":false}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other.c.call("DELETE", &format!("/api/admin/users/{id}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other.c.call("POST", &format!("/api/admin/users/{id}/reset-password"), Some(json!({}))).await.0, StatusCode::NOT_FOUND);
    assert!(other.c.get("/api/admin/users").await["people"].as_array().unwrap().iter().all(|p| p["email"] != *addr("c@example.com")));
    // Cancelling an invitation makes the link useless.
    let inv = w.c.post("/api/admin/invites", json!({"email":&*addr("late@example.com"),"role_id":role})).await;
    let iid = w.c.get("/api/admin/users").await["invites"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(other.c.call("DELETE", &format!("/api/admin/invites/{iid}"), None).await.0, StatusCode::NOT_FOUND);
    w.c.call("DELETE", &format!("/api/admin/invites/{iid}"), None).await;
    assert_ne!(anon(&st).call("POST", "/api/auth/accept-invite", Some(json!({"token":inv["token"],"name":"L","password":"correct-horse-battery"}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn favourites_are_each_persons_own_and_stay_inside_the_app() {
    let st = state().await;
    let mut w = world(&st).await;
    let role = clerk_role(&mut w.c).await;
    let mut clerk = invite(&st, &mut w.c, &addr("fav@example.com"), &role, Some("Fav")).await;
    assert_eq!(w.c.get("/api/meta").await["favourites"], json!([]));
    let (s, m) = w.c.call("PUT", "/api/favourites", Some(json!([{"path":"#/report/job_cost","label":"Job cost"},{"path":"#/r/customers","label":"Customers"}]))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let f = w.c.get("/api/meta").await["favourites"].clone();
    assert_eq!(f[0]["label"], "Job cost", "in the order given");
    assert_eq!(f[1]["path"], "#/r/customers");
    assert_eq!(clerk.get("/api/meta").await["favourites"], json!([]), "not anyone else's");
    clerk.call("PUT", "/api/favourites", Some(json!([{"path":"#/r/ar_invoices","label":"Invoices"}]))).await;
    assert_eq!(w.c.get("/api/meta").await["favourites"].as_array().unwrap().len(), 2);
    // Reordering and removing is just saving the list.
    w.c.call("PUT", "/api/favourites", Some(json!([{"path":"#/r/customers","label":"Customers"}]))).await;
    assert_eq!(w.c.get("/api/meta").await["favourites"].as_array().unwrap().len(), 1);
    for bad in [json!([{"path":"javascript:alert(1)","label":"x"}]), json!([{"path":"https://evil.example","label":"x"}]), json!([{"path":"#/r/x","label":" "}])] {
        assert_eq!(w.c.call("PUT", "/api/favourites", Some(bad.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let many: Vec<Value> = (0..51).map(|i| json!({"path":format!("#/r/x{i}"),"label":"x"})).collect();
    assert_eq!(w.c.call("PUT", "/api/favourites", Some(json!(many))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(anon(&st).call("PUT", "/api/favourites", Some(json!([]))).await.0, StatusCode::UNAUTHORIZED);
}
