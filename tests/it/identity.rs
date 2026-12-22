//! Managed people and guests: proving a domain, setting people up in advance, and bringing them in from a file or a directory.
use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

const PASSWORD: &str = "correct-horse-battery";

fn cfg(st: &keelson::AppState, f: impl FnOnce(&mut keelson::config::Config)) -> keelson::AppState {
    let mut s = st.clone();
    let mut c = (*s.cfg).clone();
    f(&mut c);
    s.cfg = Arc::new(c);
    s
}
fn unique(prefix: &str) -> String {
    format!("{prefix}{}.test", uuid::Uuid::new_v4().simple())
}
/// A company holding a domain. Running your own server, proving it is a formality.
async fn with_domain(st: &keelson::AppState) -> (World, String, keelson::AppState) {
    let own = cfg(st, |c| c.self_hosted = true);
    let mut w = world(&own).await;
    let domain = unique("co");
    let id = w.c.post("/api/admin/domains", json!({"domain":domain})).await["id"].as_str().unwrap().to_string();
    w.c.post(&format!("/api/admin/domains/{id}/verify"), json!({})).await;
    (w, domain, own)
}
async fn role(c: &mut Client, name: &str) -> String {
    let rows = c.get("/api/r/roles?limit=100").await;
    rows["rows"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
}
async fn login(st: &keelson::AppState, email: &str, password: &str) -> (Client, StatusCode, Value) {
    let mut c = anon(st);
    let (s, v) = c.call("POST", "/api/auth/login", Some(json!({"email":email,"password":password}))).await;
    (c, s, v)
}
async fn person(c: &mut Client, email: &str) -> Value {
    let d = c.get("/api/admin/users").await;
    d["people"].as_array().unwrap().iter().find(|p| p["email"] == email).cloned().unwrap_or_else(|| panic!("{email}: {d}"))
}

#[tokio::test]
async fn a_domain_has_to_be_proved_and_only_one_company_can_hold_it() {
    use axum::{Router, extract::Query, routing::get};
    let published: Arc<std::sync::Mutex<String>> = Arc::default();
    let p = published.clone();
    let app = Router::new().route("/dns", get(move |Query(q): Query<std::collections::HashMap<String, String>>| {
        let p = p.clone();
        async move {
            assert_eq!(q["type"], "TXT");
            axum::Json(json!({"Answer":[{"name":q["name"],"data":format!("\"{}\"", p.lock().unwrap())}]}))
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let st = cfg(&state().await, |c| c.dns_api_base = Some(format!("http://127.0.0.1:{port}/dns")));
    let mut w = world(&st).await;

    for bad in ["nope", "", "has space.com", "-bad.com", "gmail.com", "HOTMAIL.CO.UK"] {
        assert_eq!(w.c.call("POST", "/api/admin/domains", Some(json!({"domain":bad}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let domain = unique("proved");
    let id = w.c.post("/api/admin/domains", json!({"domain":domain})).await["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("POST", "/api/admin/domains", Some(json!({"domain":domain}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    let token = w.c.get("/api/admin/domains").await["rows"][0]["token"].as_str().unwrap().to_string();

    // Claiming isn't owning: until the record is there, nobody on it can be set up.
    let admin = role(&mut w.c, "Administrator").await;
    let new = |email: String| json!({"email":email,"name":"Some One","role_id":admin,"sign_in":"link"});
    assert_eq!(w.c.call("POST", "/api/admin/users/managed", Some(new(format!("a@{domain}")))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, v) = w.c.call("POST", &format!("/api/admin/domains/{id}/verify"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains(&token), "says what to publish: {v}");
    *published.lock().unwrap() = "keelson-verify=somebody-elses".to_string();
    assert_eq!(w.c.call("POST", &format!("/api/admin/domains/{id}/verify"), Some(json!({}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    *published.lock().unwrap() = format!("keelson-verify={token}");
    assert_eq!(w.c.call("POST", &format!("/api/admin/domains/{id}/verify"), Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/admin/domains").await["rows"][0]["verified"], true);
    assert_eq!(w.c.call("POST", "/api/admin/users/managed", Some(new(format!("a@{domain}")))).await.0, StatusCode::OK);

    // Another company can claim it and even publish a record, but can't take it.
    let mut other = company(&st, "GBP").await;
    let theirs = other.post("/api/admin/domains", json!({"domain":domain})).await["id"].as_str().unwrap().to_string();
    let t2 = other.get("/api/admin/domains").await["rows"][0]["token"].as_str().unwrap().to_string();
    assert!(!w.c.get("/api/admin/domains").await.to_string().contains(&t2), "each sees only its own");
    *published.lock().unwrap() = format!("keelson-verify={t2}");
    let (s, v) = other.call("POST", &format!("/api/admin/domains/{theirs}/verify"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains("Another company"), "{v}");
    let other_admin = role(&mut other, "Administrator").await;
    assert_eq!(other.call("POST", "/api/admin/users/managed", Some(json!({"email":format!("b@{domain}"),"name":"B","role_id":other_admin,"sign_in":"link"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Once a company holds a domain, addresses on it can't sign themselves up.
    let mut nobody = anon(&st);
    let (s, v) = nobody.call("POST", "/api/auth/signup", Some(json!({"name":"X","email":format!("x@{domain}"),"password":PASSWORD,"company":"Rogue"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    // A domain with people on it stays; without them it can go.
    assert_eq!(w.c.call("DELETE", &format!("/api/admin/domains/{id}"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let clerk = person(&mut w.c, &format!("a@{domain}")).await["id"].as_str().unwrap().to_string();
    w.c.call("DELETE", &format!("/api/admin/users/{clerk}"), None).await;
    assert_eq!(w.c.call("DELETE", &format!("/api/admin/domains/{id}"), None).await.0, StatusCode::OK);
    let mut signup = anon(&st);
    assert_eq!(signup.call("POST", "/api/auth/signup", Some(json!({"name":"X","email":format!("x@{domain}"),"password":PASSWORD,"company":"Now fine"}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_managed_person_is_ready_from_the_moment_they_are_added() {
    let st = state().await;
    let (mut w, domain, st) = with_domain(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let role_id = w.c.make("roles", json!({"name":"Limited","perms":["ar.read","sales.read"]})).await;
    let email = format!("pat@{domain}");

    // Access is decided first, and nothing further is needed.
    let (s, v) = w.c.call("POST", "/api/admin/users/managed", Some(json!({"email":email,"name":"Pat Lee","role_id":role_id,"branch_ids":[north],"sign_in":"password","password":"given-by-admin-1"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let p = person(&mut w.c, &email).await;
    assert_eq!((p["managed"].clone(), p["active"].clone(), p["role"].clone(), p["signs_in_with"].clone()), (json!(true), json!(true), json!("Limited"), json!("password")));
    let limits = w.c.get("/api/r/branch_access?limit=10").await;
    assert_eq!(limits["total"], json!(1), "{limits}");
    assert_eq!(limits["rows"][0]["branch_id"], json!(north));

    // First sign-in: their own password before anything else, and not the one they were given.
    let (mut pat, s, _) = login(&st, &email, "given-by-admin-1").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pat.get("/api/me").await["must_change_password"], true);
    let (s, v) = pat.call("GET", "/api/r/ar_invoices", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v.to_string().contains("own password"), "{v}");
    assert_eq!(pat.call("POST", "/api/auth/password", Some(json!({"current":"given-by-admin-1","new":"given-by-admin-1"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pat.call("POST", "/api/auth/password", Some(json!({"current":"wrong-password-1","new":"chosen-by-pat-11"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pat.call("POST", "/api/auth/password", Some(json!({"current":"given-by-admin-1","new":"chosen-by-pat-11"}))).await.0, StatusCode::OK);
    assert_eq!(pat.get("/api/me").await["must_change_password"], false);
    // Then exactly what the role says, from the start.
    assert_eq!(pat.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK);
    assert_eq!(pat.call("GET", "/api/r/vendors", None).await.0, StatusCode::FORBIDDEN);

    // Forgotten it? The administrator sets one by hand, and whoever was signed in is out.
    let id = person(&mut w.c, &email).await["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("POST", &format!("/api/admin/users/{id}/set-password"), Some(json!({"password":"short"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", &format!("/api/admin/users/{id}/set-password"), Some(json!({"password":"second-from-admin"}))).await.0, StatusCode::OK);
    assert_eq!(pat.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(login(&st, &email, "chosen-by-pat-11").await.1, StatusCode::UNPROCESSABLE_ENTITY);
    let (mut pat, s, _) = login(&st, &email, "second-from-admin").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(pat.get("/api/me").await["must_change_password"], true);

    // Only an administrator can do any of this.
    assert_eq!(pat.call("POST", "/api/auth/password", Some(json!({"current":"second-from-admin","new":"chosen-again-1234"}))).await.0, StatusCode::OK);
    assert_eq!(pat.call("POST", &format!("/api/admin/users/{id}/set-password"), Some(json!({"password":"pat-resets-self-1"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(pat.call("POST", "/api/admin/users/managed", Some(json!({"email":format!("q@{domain}"),"name":"Q","role_id":role_id,"sign_in":"link"}))).await.0, StatusCode::FORBIDDEN);

    // A link instead of a password: chosen by them, at first use.
    let v = w.c.post("/api/admin/users/managed", json!({"email":format!("link@{domain}"),"name":"Link","role_id":role_id,"sign_in":"link"})).await;
    let token = v["path"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let mut fresh = anon(&st);
    assert_eq!(fresh.call("POST", "/api/auth/reset", Some(json!({"token":token,"password":"linked-password-1"}))).await.0, StatusCode::OK);
    let (mut linked, s, _) = login(&st, &format!("link@{domain}"), "linked-password-1").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(linked.get("/api/me").await["must_change_password"], false);
    assert_eq!(linked.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK);
    // Nothing else can be used to sign in until then, and no password means no way in.
    w.c.post("/api/admin/users/managed", json!({"email":format!("nopw@{domain}"),"name":"No","role_id":role_id,"sign_in":"link"})).await;
    for attempt in ["!no-password", "", "password"] {
        assert_eq!(login(&st, &format!("nopw@{domain}"), attempt).await.1, StatusCode::UNPROCESSABLE_ENTITY, "{attempt}");
    }
}

#[tokio::test]
async fn guests_and_other_peoples_accounts_stay_their_own() {
    let st = state().await;
    let (mut w, domain, st) = with_domain(&st).await;
    let role_id = w.c.make("roles", json!({"name":"Guest role","perms":["ar.read"]})).await;
    let other_role = w.c.make("roles", json!({"name":"Better","perms":["ar.read","sales.read"]})).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;

    // Personal addresses are never managed, however it's asked.
    assert_eq!(w.c.call("POST", "/api/admin/users/managed", Some(json!({"email":"someone@gmail.com","name":"X","role_id":role_id,"sign_in":"link"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Someone on the company's domain is added, not invited.
    let (s, v) = w.c.call("POST", "/api/admin/invites", Some(json!({"email":format!("staff@{domain}"),"role_id":role_id}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // A guest's access is decided in advance too, and can change until they accept.
    let guest = format!("{}@personal.example", uuid::Uuid::new_v4().simple());
    let inv = w.c.post("/api/admin/invites", json!({"email":guest,"role_id":role_id,"name":"Guest One","branch_ids":[]})).await;
    let invite = w.c.get("/api/admin/users").await["invites"].as_array().unwrap().iter().find(|i| i["email"] == guest.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.call("PUT", &format!("/api/admin/invites/{invite}/edit"), Some(json!({"role_id":other_role,"name":"Guest One","branch_ids":[north]}))).await.0, StatusCode::OK);
    let mut g = anon(&st);
    g.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Guest One","password":PASSWORD})).await;
    assert_eq!(g.call("GET", "/api/r/sales_orders", None).await.0, StatusCode::OK, "ready at once, with what was decided");
    let p = person(&mut w.c, &guest).await;
    assert_eq!((p["managed"].clone(), p["role"].clone()), (json!(false), json!("Better")));
    assert_eq!(w.c.get("/api/r/branch_access?limit=10").await["rows"][0]["branch_id"], json!(north), "limits from the first moment");
    assert_eq!(w.c.call("PUT", &format!("/api/admin/invites/{invite}/edit"), Some(json!({"role_id":role_id,"branch_ids":[]}))).await.0, StatusCode::NOT_FOUND, "too late once accepted");

    // Their password is theirs: an administrator can't set it.
    let id = p["id"].as_str().unwrap().to_string();
    let (s, v) = w.c.call("POST", &format!("/api/admin/users/{id}/set-password"), Some(json!({"password":"taken-over-pass-1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(login(&st, &guest, PASSWORD).await.1, StatusCode::OK);

    // Nor someone on the domain who signed up before the company claimed it: they join by invitation, with their own account.
    let early_domain = unique("early");
    let early = format!("early@{early_domain}");
    let mut own = anon(&st);
    own.post("/api/auth/signup", json!({"name":"Early","email":early,"password":PASSWORD,"company":"Early Co"})).await;
    let d = w.c.post("/api/admin/domains", json!({"domain":early_domain})).await["id"].as_str().unwrap().to_string();
    w.c.post(&format!("/api/admin/domains/{d}/verify"), json!({})).await;
    let (s, v) = w.c.call("POST", "/api/admin/users/managed", Some(json!({"email":early,"name":"X","role_id":role_id,"sign_in":"password","password":"taken-over-pass-1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains("already has an account"), "{v}");
    assert_eq!(login(&st, &early, PASSWORD).await.1, StatusCode::OK, "still theirs");
    assert_eq!(w.c.call("POST", "/api/admin/invites", Some(json!({"email":early,"role_id":role_id}))).await.0, StatusCode::OK, "and can be invited");

    // Someone who already has an account can't be taken over by adding them as managed.
    let (mut other, _) = (company(&st, "GBP").await, 0);
    let theirs = other.get("/api/me").await["email"].as_str().unwrap().to_string();
    let (s, v) = w.c.call("POST", "/api/admin/users/managed", Some(json!({"email":theirs,"name":"X","role_id":role_id,"sign_in":"link"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // A managed person who also joins a company you don't administer can't have their password reset by you,
    // since that would open the other company too.
    let email = format!("both@{domain}");
    let v = w.c.post("/api/admin/users/managed", json!({"email":email,"name":"Both","role_id":role_id,"sign_in":"password","password":"given-by-admin-1"})).await;
    let both = v["id"].as_str().unwrap().to_string();
    let other_role = other.make("roles", json!({"name":"R","perms":["ar.read"]})).await;
    let inv = other.post("/api/admin/invites", json!({"email":email,"role_id":other_role})).await;
    let mut b = anon(&st);
    let (s, v) = b.call("POST", "/api/auth/accept-invite", Some(json!({"token":inv["token"],"password":"given-by-admin-1"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = w.c.call("POST", &format!("/api/admin/users/{both}/set-password"), Some(json!({"password":"taken-over-pass-1"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains("don't administer"), "{v}");
    assert_eq!(login(&st, &email, "given-by-admin-1").await.1, StatusCode::OK);
}

#[tokio::test]
async fn a_file_brings_people_in_after_showing_what_it_will_do() {
    let st = state().await;
    let (mut w, domain, st) = with_domain(&st).await;
    let limited = w.c.make("roles", json!({"name":"Clerks","perms":["ar.read"]})).await;
    w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let csv = format!("email,name,role,branches\na@{domain},Ann,Clerks,N\nb@{domain},Ben,clerks,\n");
    let v = w.c.post("/api/admin/users/import", json!({"csv":csv,"sign_in":"link"})).await;
    assert_eq!((v["errors"].clone(), v["committed"].clone()), (json!(0), json!(false)), "{v}");
    assert_eq!(v["rows"][0]["action"], "add");
    assert_eq!(w.c.get("/api/admin/users").await["people"].as_array().unwrap().iter().filter(|p| p["email"].as_str().unwrap().ends_with(&domain)).count(), 0, "looking changes nothing");

    let v = w.c.post("/api/admin/users/import", json!({"csv":csv,"sign_in":"link","commit":true})).await;
    assert_eq!(v["links"].as_array().unwrap().len(), 2, "{v}");
    let ann = person(&mut w.c, &format!("a@{domain}")).await;
    assert_eq!((ann["role"].clone(), ann["managed"].clone()), (json!("Clerks"), json!(true)));
    assert_eq!(w.c.get("/api/r/branch_access").await["total"], json!(1));
    let token = v["links"][0]["path"].as_str().unwrap().rsplit('/').next().unwrap().to_string();
    let mut f = anon(&st);
    assert_eq!(f.call("POST", "/api/auth/reset", Some(json!({"token":token,"password":"ann-chose-this-1"}))).await.0, StatusCode::OK);
    assert_eq!(login(&st, &format!("a@{domain}"), "ann-chose-this-1").await.1, StatusCode::OK);

    // Run again: nothing to do, or just the change.
    let again = format!("email,name,role\na@{domain},Ann,Administrator\nb@{domain},Ben,Clerks\n");
    let v = w.c.post("/api/admin/users/import", json!({"csv":again,"sign_in":"link"})).await;
    assert_eq!((v["rows"][0]["action"].clone(), v["rows"][1]["action"].clone()), (json!("change_role"), json!("same")));

    // One bad line stops the whole file, each problem named, and nothing is half done.
    let bad = format!("email,name,role,branches\nc@{domain},Cat,Clerks,\nd@{domain},,Clerks,\ne@{domain},Eve,Nobody,\nf@gmail.com,Fay,Clerks,\ng@{domain},Gus,Clerks,ZZ\nc@{domain},Cat,Clerks,\nnot-an-address,H,Clerks,\n");
    let (s, v) = w.c.call("POST", "/api/admin/users/import", Some(json!({"csv":bad,"sign_in":"link"}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["errors"], json!(6), "{v}");
    let (s, v) = w.c.call("POST", "/api/admin/users/import", Some(json!({"csv":bad,"sign_in":"link","commit":true}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(!w.c.get("/api/admin/users").await.to_string().contains(&format!("c@{domain}")), "nobody was added");

    assert_eq!(w.c.call("POST", "/api/admin/users/import", Some(json!({"csv":"name,role\nx,y","sign_in":"link"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "says which columns");
    assert_eq!(w.c.call("POST", "/api/admin/users/import", Some(json!({"csv":csv,"sign_in":"sso"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "no single sign-on set up");
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@p.example", uuid::Uuid::new_v4().simple()),"role_id":limited})).await;
    let mut clerk = anon(&st);
    clerk.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"C","password":PASSWORD})).await;
    assert_eq!(clerk.call("POST", "/api/admin/users/import", Some(json!({"csv":csv,"sign_in":"link"}))).await.0, StatusCode::FORBIDDEN);
}

// ---------- a real directory. Needs LDAP_TEST_URL, and the people in tests/ldap/seed.ldif.

fn ldap_url() -> Option<String> {
    std::env::var("LDAP_TEST_URL").ok().filter(|u| !u.is_empty())
}
const BASE_DN: &str = "ou=people,dc=acme,dc=test";

/// A company whose domain is the directory's. Domains are held by one company, so these run one at a time and hand it on.
static DIRECTORY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
async fn directory_company(st: &keelson::AppState) -> (World, keelson::AppState) {
    let own = cfg(st, |c| c.self_hosted = true);
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("delete from memberships where user_id in (select id from users where lower(email) like '%@acme.test')").execute(&owner).await.unwrap();
    sqlx::query("delete from users where lower(email) like '%@acme.test'").execute(&owner).await.unwrap();
    sqlx::query("delete from managed_domains where domain = 'acme.test'").execute(&owner).await.unwrap();
    let mut w = world(&own).await;
    let id = w.c.post("/api/admin/domains", json!({"domain":"acme.test"})).await["id"].as_str().unwrap().to_string();
    w.c.post(&format!("/api/admin/domains/{id}/verify"), json!({})).await;
    (w, own)
}

#[tokio::test]
async fn a_directory_brings_people_in_and_checks_their_passwords() {
    let Some(url) = ldap_url() else { eprintln!("skipped: LDAP_TEST_URL isn't set"); return };
    let _one = DIRECTORY.lock().await;
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let (mut w, st) = directory_company(&st).await;
    let sales = role(&mut w.c, "Sales").await;
    let staff = w.c.make("roles", json!({"name":"Staff","perms":["ar.read"]})).await;

    // The connection is checked, and its password never comes back.
    let config = |password: &str| json!({"url":url,"bind_dn":"cn=admin,dc=acme,dc=test","bind_password":password,"base_dn":BASE_DN,"user_filter":"(objectClass=inetOrgPerson)","default_role_id":staff,"maps":[{"group_dn":"cn=sales,ou=groups,dc=acme,dc=test","role_id":sales}]});
    assert_eq!(w.c.call("PUT", "/api/admin/ldap", Some(config("wrong-password"))).await.0, StatusCode::OK);
    let (s, v) = w.c.call("POST", "/api/admin/ldap/preview", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains("didn't accept"), "{v}");
    assert_eq!(w.c.call("PUT", "/api/admin/ldap", Some(config("ldap-admin-pass"))).await.0, StatusCode::OK);
    let shown = w.c.get("/api/admin/ldap").await;
    assert!(!shown.to_string().contains("ldap-admin-pass") && !shown.to_string().contains("bind_password_enc"), "{shown}");

    // Looking changes nothing, and shows who, with what role, and who can't come.
    let p = w.c.post("/api/admin/ldap/preview", json!({})).await;
    let row = |p: &Value, email: &str| p["rows"].as_array().unwrap().iter().find(|r| r["email"] == email).unwrap_or_else(|| panic!("{email}: {p}")).clone();
    let alice = row(&p, "alice@acme.test");
    let bob = row(&p, "bob@acme.test");
    assert_eq!((alice["action"].clone(), alice["role_id"].clone()), (json!("add"), json!(sales)), "the group decides the role");
    assert_eq!((bob["action"].clone(), bob["role_id"].clone()), (json!("add"), json!(staff)), "otherwise the default");
    assert_eq!(row(&p, "carol@elsewhere.test")["action"], "skip", "not our domain");
    assert_eq!(login(&st, "alice@acme.test", "alice-directory-pass").await.1, StatusCode::UNPROCESSABLE_ENTITY, "not in yet");

    // Brought in: ready at once, with the directory's password, and no other.
    let picks = json!({"people":[{"dn":alice["dn"],"role_id":sales},{"dn":bob["dn"],"role_id":staff}]});
    let v = w.c.post("/api/admin/ldap/import", picks).await;
    assert_eq!(v["added"], json!(2), "{v}");
    let (mut a, s, v) = login(&st, "alice@acme.test", "alice-directory-pass").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(a.get("/api/me").await["must_change_password"], false);
    assert_eq!(a.call("GET", "/api/r/sales_orders", None).await.0, StatusCode::OK);
    for wrong in ["wrong", "", "!directory", "bob-directory-pass"] {
        assert_eq!(login(&st, "alice@acme.test", wrong).await.1, StatusCode::UNPROCESSABLE_ENTITY, "{wrong:?}");
    }
    let ap = person(&mut w.c, "alice@acme.test").await;
    assert_eq!((ap["managed"].clone(), ap["signs_in_with"].clone()), (json!(true), json!("ldap")));
    // Their password lives in the directory, so it can't be set here.
    let (s, v) = w.c.call("POST", &format!("/api/admin/users/{}/set-password", ap["id"].as_str().unwrap()), Some(json!({"password":"not-for-here-123"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // Next time: nothing to do, and someone who has left the directory is offered for switching off.
    let again = w.c.post("/api/admin/ldap/preview", json!({})).await;
    assert_eq!(row(&again, "alice@acme.test")["action"], "same");
    assert_eq!(again["gone"], json!([]));
    w.c.call("PUT", "/api/admin/ldap", Some(json!({"url":url,"bind_dn":"cn=admin,dc=acme,dc=test","base_dn":BASE_DN,"user_filter":"(uid=alice)","default_role_id":staff,"maps":[]}))).await;
    let narrower = w.c.post("/api/admin/ldap/preview", json!({})).await;
    let gone = narrower["gone"].as_array().unwrap();
    assert_eq!(gone.len(), 1, "{narrower}");
    assert_eq!(gone[0]["email"], "bob@acme.test");
    let (mut b, s, _) = login(&st, "bob@acme.test", "bob-directory-pass").await;
    assert_eq!(s, StatusCode::OK);
    let v = w.c.post("/api/admin/ldap/import", json!({"people":[],"switch_off":[gone[0]["user_id"]]})).await;
    assert_eq!(v["switched_off"], json!(1));
    assert_ne!(b.call("GET", "/api/r/ar_invoices", None).await.0, StatusCode::OK, "out at once");

    // Someone made up can't be imported: the directory decides who exists.
    let (s, v) = w.c.call("POST", "/api/admin/ldap/import", Some(json!({"people":[{"dn":"uid=invented,ou=people,dc=acme,dc=test","role_id":staff}]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // And only an administrator gets near it.
    assert_eq!(a.call("GET", "/api/admin/ldap", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(a.call("POST", "/api/admin/ldap/preview", Some(json!({}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_hosted_service_only_talks_to_a_directory_safely() {
    let st = state().await;
    let mut w = world(&st).await;
    let body = |url: &str| json!({"url":url,"bind_dn":"cn=a","bind_password":"p","base_dn":"dc=a"});
    for bad in ["ldap://directory.example.com", "ldaps://127.0.0.1", "ldaps://10.0.0.5", "ldaps://[::1]", "http://directory.example.com", "nonsense"] {
        let (s, v) = w.c.call("PUT", "/api/admin/ldap", Some(body(bad))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {v}");
    }
}

#[tokio::test]
async fn a_scheduled_sync_keeps_up_and_never_does_anything_rash() {
    let Some(url) = ldap_url() else { eprintln!("skipped: LDAP_TEST_URL isn't set"); return };
    let _one = DIRECTORY.lock().await;
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let (mut w, st) = directory_company(&st).await;
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let sales = role(&mut w.c, "Sales").await;
    let staff = w.c.make("roles", json!({"name":"Staff","perms":["ar.read"]})).await;
    let boss = w.c.make("roles", json!({"name":"Chosen by hand","perms":["ar.*"]})).await;
    let config = |filter: &str, default: Option<&String>, off: bool, hours: Option<i32>| json!({"url":url,"bind_dn":"cn=admin,dc=acme,dc=test","bind_password":"ldap-admin-pass","base_dn":BASE_DN,"user_filter":filter,"default_role_id":default,"sync_hours":hours,"sync_switch_off":off,"maps":[{"group_dn":"cn=sales,ou=groups,dc=acme,dc=test","role_id":sales}]});
    let everyone = "(objectClass=inetOrgPerson)";

    // No default role: the group's person comes in, and the others wait rather than getting a guess.
    w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, None, false, None))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("1 added") && r.contains("3 waiting"), "{r}");
    assert_eq!(person(&mut w.c, "alice@acme.test").await["role"], "Sales");

    // With a default, everyone is ready, and can sign in with their directory password.
    w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, Some(&staff), true, None))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("3 added"), "{r}");
    assert_eq!(login(&st, "dave@acme.test", "dave-directory-pass").await.1, StatusCode::OK);

    // A role chosen by hand stands unless a group says otherwise.
    let bob = person(&mut w.c, "bob@acme.test").await["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/admin/users/{bob}"), Some(json!({"role_id":boss}))).await;
    let alice = person(&mut w.c, "alice@acme.test").await["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/admin/users/{alice}"), Some(json!({"role_id":boss}))).await;
    keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert_eq!(person(&mut w.c, "bob@acme.test").await["role"], "Chosen by hand");
    assert_eq!(person(&mut w.c, "alice@acme.test").await["role"], "Sales", "the group wins");

    // A directory gone quiet, or most people vanishing, is a fault: nobody is switched off.
    w.c.call("PUT", "/api/admin/ldap", Some(config("(uid=nobody-at-all)", Some(&staff), true, None))).await;
    let e = keelson::identity::sync_one(&st, tenant).await.unwrap_err();
    assert!(e.to_string().contains("returned nobody"), "{e}");
    w.c.call("PUT", "/api/admin/ldap", Some(config("(uid=alice)", Some(&staff), true, None))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("too many"), "{r}");
    assert_eq!(person(&mut w.c, "dave@acme.test").await["active"], true);

    // One person leaving is believable: they're out at once. Coming back, they're back. But not someone an administrator switched off.
    w.c.call("PUT", "/api/admin/ldap", Some(config("(|(uid=alice)(uid=bob)(uid=dave))", Some(&staff), true, None))).await;
    let (mut erin, s, _) = login(&st, "erin@acme.test", "erin-directory-pass").await;
    assert_eq!(s, StatusCode::OK);
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("1 switched off"), "{r}");
    assert_eq!(person(&mut w.c, "erin@acme.test").await["active"], false);
    assert_eq!(erin.call("GET", "/api/me", None).await.0, StatusCode::UNAUTHORIZED);
    let dave = person(&mut w.c, "dave@acme.test").await["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/admin/users/{dave}"), Some(json!({"active":false}))).await;
    w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, Some(&staff), true, None))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("1 switched back on"), "{r}");
    assert_eq!(person(&mut w.c, "erin@acme.test").await["active"], true);
    assert_eq!(person(&mut w.c, "dave@acme.test").await["active"], false, "an administrator's decision stands");

    // Without being asked to, nobody is switched off.
    w.c.call("PUT", "/api/admin/ldap", Some(config("(|(uid=alice)(uid=bob))", Some(&staff), false, None))).await;
    assert!(keelson::identity::sync_one(&st, tenant).await.unwrap().contains("0 switched off"));
    assert_eq!(person(&mut w.c, "erin@acme.test").await["active"], true);

    // Someone with an account of their own is left alone, even with their address in the directory.
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("update users set managed_by = null, auth_source = 'password', name = 'Erin Herself' where lower(email) = 'erin@acme.test'").execute(&owner).await.unwrap();
    w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, Some(&staff), false, None))).await;
    keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert_eq!(person(&mut w.c, "erin@acme.test").await["name"], "Erin Herself");

    // The server's own round: only what is due, and it remembers how it went.
    assert_eq!(w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, Some(&staff), false, Some(5)))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "from the list");
    w.c.call("PUT", "/api/admin/ldap", Some(config(everyone, Some(&staff), false, Some(6)))).await;
    keelson::identity::sync_due(&st, &owner).await.unwrap();
    let got = w.c.get("/api/admin/ldap").await;
    assert!(got["config"]["last_sync_result"].as_str().unwrap().contains("added"), "{got}");
    let first = got["config"]["last_sync_at"].clone();
    keelson::identity::sync_due(&st, &owner).await.unwrap();
    assert_eq!(w.c.get("/api/admin/ldap").await["config"]["last_sync_at"], first, "not due again yet");
}

#[tokio::test]
async fn a_full_plan_keeps_new_people_waiting_but_still_switches_off_who_has_left() {
    let Some(url) = ldap_url() else { eprintln!("skipped: LDAP_TEST_URL isn't set"); return };
    let _one = DIRECTORY.lock().await;
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let (mut w, own) = directory_company(&st).await;
    // The trial's five places count here, as they would on the shared service.
    let st = cfg(&own, |c| {
        c.self_hosted = false;
        c.allow_private_urls = true;
    });
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let staff = w.c.make("roles", json!({"name":"Staff","perms":["ar.read"]})).await;
    let config = |filter: &str| json!({"url":url,"bind_dn":"cn=admin,dc=acme,dc=test","bind_password":"ldap-admin-pass","base_dn":BASE_DN,"user_filter":filter,"default_role_id":staff,"maps":[],"sync_switch_off":true,"sync_hours":null});
    w.c.call("PUT", "/api/admin/ldap", Some(config("(|(uid=alice)(uid=bob)(uid=dave))"))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("3 added"), "{r}");
    w.c.post("/api/admin/users/managed", json!({"name":"Fifth","email":"fifth@acme.test","role_id":staff,"sign_in":"password","password":"a-good-long-one"})).await;

    // Bob leaves as Erin arrives. She waits, and he is out all the same.
    w.c.call("PUT", "/api/admin/ldap", Some(config("(|(uid=alice)(uid=dave)(uid=erin))"))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("0 added") && r.contains("1 switched off") && r.contains("1 waiting for a free seat"), "{r}");
    assert_eq!(person(&mut w.c, "bob@acme.test").await["active"], false);
    // His place is hers the next time round.
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("1 added") && r.contains("0 switched off") && !r.contains("free seat"), "{r}");
    assert_eq!(person(&mut w.c, "erin@acme.test").await["active"], true, "and she isn't switched off as she arrives");
    // And with none left, he waits when he comes back.
    w.c.call("PUT", "/api/admin/ldap", Some(config("(objectClass=inetOrgPerson)"))).await;
    let r = keelson::identity::sync_one(&st, tenant).await.unwrap();
    assert!(r.contains("0 switched back on") && r.contains("1 waiting for a free seat"), "{r}");
    assert_eq!(person(&mut w.c, "bob@acme.test").await["active"], false);
}

#[tokio::test]
async fn on_a_shared_service_a_directory_name_cannot_lead_into_the_hosts_own_network() {
    let st = state().await;
    let st = keelson::AppState { vault: keelson::secrets::Vault::from_hex(Some(&"ab".repeat(32))).unwrap(), ..st };
    let st = cfg(&st, |c| {
        c.self_hosted = false;
        c.allow_private_urls = false;
    });
    let mut w = world(&st).await;
    // A name, not a number, so only looking it up shows where it goes.
    let config = json!({"url":"ldaps://localhost:636","bind_dn":"cn=admin,dc=x","bind_password":"p","base_dn":"dc=x","user_filter":"(objectClass=person)"});
    let (s, v) = w.c.call("PUT", "/api/admin/ldap", Some(config)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = w.c.call("POST", "/api/admin/ldap/preview", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v.to_string().contains("isn't reachable from here"), "{v}");
}
