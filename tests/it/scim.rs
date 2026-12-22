//! An identity provider keeping a company's people up to date. The requests follow what Entra and Okta send, quirks included.
use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

const USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";

struct Set {
    admin: World,
    idp: Client,
    domain: String,
    st: keelson::AppState,
}

async fn set_up() -> Set {
    let base = state().await;
    let mut st = base.clone();
    let mut c = (*st.cfg).clone();
    c.self_hosted = true;
    st.cfg = Arc::new(c);
    let mut admin = world(&st).await;
    let domain = format!("idp{}.test", uuid::Uuid::new_v4().simple());
    let d = admin.c.post("/api/admin/domains", json!({"domain":domain})).await["id"].as_str().unwrap().to_string();
    admin.c.post(&format!("/api/admin/domains/{d}/verify"), json!({})).await;
    let role = role_id(&mut admin.c, "Viewer").await;
    admin.c.call("PUT", "/api/admin/scim", Some(json!({"default_role_id":role}))).await;
    let token = admin.c.post("/api/admin/scim/token", json!({})).await["token"].as_str().unwrap().to_string();
    let mut idp = anon(&st);
    idp.bearer = Some(token);
    Set { admin, idp, domain, st }
}
async fn role_id(c: &mut Client, name: &str) -> String {
    let rows = c.get("/api/r/roles?limit=100").await;
    rows["rows"].as_array().unwrap().iter().find(|r| r["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
}
async fn add(s: &mut Set, local: &str) -> Value {
    let (st, v) = s.idp.call("POST", "/api/scim/v2/Users", Some(json!({"schemas":[USER],"userName":format!("{local}@{}", s.domain),"name":{"givenName":"Sam","familyName":local},"externalId":format!("ext-{local}"),"active":true}))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v
}
async fn role_of(s: &mut Set, email: &str) -> String {
    let d = s.admin.c.get("/api/admin/users").await;
    d["people"].as_array().unwrap().iter().find(|p| p["email"] == email).unwrap_or_else(|| panic!("{email}: {d}"))["role"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn it_needs_a_good_token_and_says_what_it_can_do() {
    let mut s = set_up().await;
    let mut nobody = anon(&s.st);
    assert_eq!(nobody.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::UNAUTHORIZED);
    nobody.bearer = Some("wrong".into());
    let (st, v) = nobody.call("GET", "/api/scim/v2/Users", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(v["schemas"][0], "urn:ietf:params:scim:api:messages:2.0:Error", "{v}");
    // An ordinary API token, or being signed in, is no use here.
    let api = s.admin.c.post("/api/admin/tokens", json!({"name":"x"})).await["token"].as_str().unwrap().to_string();
    let mut other = anon(&s.st);
    other.bearer = Some(api);
    assert_eq!(other.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(s.admin.c.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::UNAUTHORIZED);
    // Its token is never shown again, and a new one replaces it.
    let shown = s.admin.c.get("/api/admin/scim").await;
    assert_eq!(shown["has_token"], true);
    assert!(!shown.to_string().contains(s.idp.bearer.as_deref().unwrap()));
    let cfg = s.idp.get("/api/scim/v2/ServiceProviderConfig").await;
    assert_eq!(cfg["patch"]["supported"], true);
    assert_eq!(s.idp.get("/api/scim/v2/ResourceTypes").await["totalResults"], 2);
    assert_eq!(s.idp.get("/api/scim/v2/Schemas").await["totalResults"], 2);
    let old = s.idp.bearer.clone();
    let fresh = s.admin.c.post("/api/admin/scim/token", json!({})).await["token"].as_str().unwrap().to_string();
    assert_eq!(s.idp.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::UNAUTHORIZED, "the old one has stopped");
    s.idp.bearer = Some(fresh);
    assert_eq!(s.idp.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::OK);
    s.admin.c.call("DELETE", "/api/admin/scim/token", None).await;
    assert_eq!(s.idp.call("GET", "/api/scim/v2/Users", None).await.0, StatusCode::UNAUTHORIZED);
    let _ = old;
    // Only an administrator gets near the settings.
    let viewer = role_id(&mut s.admin.c, "Viewer").await;
    let inv = s.admin.c.post("/api/admin/invites", json!({"email":format!("{}@p.example", uuid::Uuid::new_v4().simple()),"role_id":viewer})).await;
    let mut t = anon(&s.st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
    assert_eq!(t.call("POST", "/api/admin/scim/token", Some(json!({}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn people_arrive_ready_change_and_leave_as_the_identity_provider_says() {
    let mut s = set_up().await;
    let email = format!("kim@{}", s.domain);

    // The provider checks first, as they all do, then adds.
    let none = s.idp.get(&format!("/api/scim/v2/Users?filter=userName%20eq%20%22{email}%22")).await;
    assert_eq!((none["totalResults"].clone(), none["Resources"].clone()), (json!(0), json!([])));
    let v = add(&mut s, "kim").await;
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!((v["userName"].as_str().unwrap(), v["active"].clone(), v["displayName"].as_str().unwrap()), (email.as_str(), json!(true), "Sam kim"));
    assert_eq!(v["meta"]["resourceType"], "User");
    assert_eq!(role_of(&mut s, &email).await, "Viewer", "ready, with the usual role");
    let d = s.admin.c.get("/api/admin/users").await;
    let p = d["people"].as_array().unwrap().iter().find(|p| p["email"] == email.as_str()).unwrap();
    assert_eq!((p["managed"].clone(), p["signs_in_with"].clone()), (json!(true), json!("sso")));
    let mut direct = anon(&s.st);
    assert_eq!(direct.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"!sso-only"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "no password of their own");

    // Found again, by each thing a provider looks up by, and listed in pages.
    for q in [format!("userName%20eq%20%22{email}%22"), "externalId%20eq%20%22ext-kim%22".to_string(), format!("emails.value%20eq%20%22{email}%22"), format!("USERNAME%20EQ%20%22{}%22", email.to_uppercase())] {
        assert_eq!(s.idp.get(&format!("/api/scim/v2/Users?filter={q}")).await["totalResults"], 1, "{q}");
    }
    assert_eq!(s.idp.call("GET", "/api/scim/v2/Users?filter=userName%20co%20%22k%22", None).await.0, StatusCode::BAD_REQUEST, "says it can't");
    add(&mut s, "lee").await;
    let page = s.idp.get("/api/scim/v2/Users?startIndex=2&count=1").await;
    assert_eq!((page["totalResults"].clone(), page["startIndex"].clone(), page["itemsPerPage"].clone()), (json!(2), json!(2), json!(1)), "{page}");
    assert_eq!(s.idp.get(&format!("/api/scim/v2/Users/{id}")).await["id"], id.as_str());

    // Added twice, or on the wrong address, is refused in the way providers understand.
    let (st, v) = s.idp.call("POST", "/api/scim/v2/Users", Some(json!({"userName":email}))).await;
    assert_eq!((st, v["scimType"].clone()), (StatusCode::CONFLICT, json!("uniqueness")), "{v}");
    let (st, v) = s.idp.call("POST", "/api/scim/v2/Users", Some(json!({"userName":"someone@gmail.com","displayName":"X"}))).await;
    assert_eq!((st, v["scimType"].clone()), (StatusCode::BAD_REQUEST, json!("invalidValue")), "{v}");

    // Entra's way of patching: capital letters, and booleans as words. Okta's way: value with no path.
    let (st, v) = s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"Replace","path":"displayName","value":"Kim Park"},{"op":"Add","path":"name.familyName","value":"Park"}]}))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["displayName"].as_str().unwrap().contains("Park"), "{v}");
    let mut kim = anon(&s.st);
    let _ = &mut kim;
    let (st, v) = s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"Replace","path":"active","value":"False"}]}))).await;
    assert_eq!((st, v["active"].clone()), (StatusCode::OK, json!(false)), "{v}");
    let (st, v) = s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"replace","value":{"active":true}}]}))).await;
    assert_eq!((st, v["active"].clone()), (StatusCode::OK, json!(true)), "{v}");
    // Things it doesn't keep don't get in the way.
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"Add","path":"title","value":"Boss"}]}))).await.0, StatusCode::OK);
    // A new address has to be on the domain too, and not taken.
    let moved = format!("kim.park@{}", s.domain);
    let (st, v) = s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"replace","path":"userName","value":moved}]}))).await;
    assert_eq!((st, v["userName"].as_str().unwrap()), (StatusCode::OK, moved.as_str()), "{v}");
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"replace","path":"userName","value":"x@gmail.com"}]}))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Users/{id}"), Some(json!({"Operations":[{"op":"replace","path":"userName","value":format!("lee@{}", s.domain)}]}))).await.0, StatusCode::CONFLICT);

    // A full replacement, and then gone. Gone means gone.
    let (st, v) = s.idp.call("PUT", &format!("/api/scim/v2/Users/{id}"), Some(json!({"userName":moved,"displayName":"Kim P","active":true,"externalId":"new-ext"}))).await;
    assert_eq!((st, v["externalId"].clone(), v["displayName"].clone()), (StatusCode::OK, json!("new-ext"), json!("Kim P")), "{v}");
    assert_eq!(s.idp.call("DELETE", &format!("/api/scim/v2/Users/{id}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(s.idp.call("GET", &format!("/api/scim/v2/Users/{id}"), None).await.0, StatusCode::NOT_FOUND);
    assert!(!s.admin.c.get("/api/admin/users").await.to_string().contains(&moved));
}

#[tokio::test]
async fn it_reaches_only_this_companys_managed_people() {
    let mut s = set_up().await;
    let me = s.admin.c.get("/api/me").await["id"].as_str().unwrap().to_string();
    let mine = add(&mut s, "ok").await["id"].as_str().unwrap().to_string();

    // The founder has an account of their own, and a guest does too. They can't be seen or touched.
    let viewer = role_id(&mut s.admin.c, "Viewer").await;
    let guest_mail = format!("{}@p.example", uuid::Uuid::new_v4().simple());
    let inv = s.admin.c.post("/api/admin/invites", json!({"email":guest_mail,"role_id":viewer})).await;
    let mut g = anon(&s.st);
    g.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"G","password":"correct-horse-battery"})).await;
    let guest = g.get("/api/me").await["id"].as_str().unwrap().to_string();
    assert_eq!(s.idp.get("/api/scim/v2/Users").await["totalResults"], 1, "just the managed one");
    for u in [&me, &guest] {
        assert_eq!(s.idp.call("GET", &format!("/api/scim/v2/Users/{u}"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Users/{u}"), Some(json!({"Operations":[{"op":"replace","path":"active","value":false}]}))).await.0, StatusCode::NOT_FOUND);
        assert_eq!(s.idp.call("DELETE", &format!("/api/scim/v2/Users/{u}"), None).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(g.call("GET", "/api/me", None).await.0, StatusCode::OK);
    // Nor put in a group.
    let (st, v) = s.idp.call("POST", "/api/scim/v2/Groups", Some(json!({"displayName":"G1","members":[{"value":guest}]}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");

    // Another company's provider can't see this company's people, or take its domain.
    let other = set_up().await;
    let mut other_idp = other.idp;
    assert_eq!(other_idp.call("GET", &format!("/api/scim/v2/Users/{mine}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other_idp.call("DELETE", &format!("/api/scim/v2/Users/{mine}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other_idp.call("POST", "/api/scim/v2/Users", Some(json!({"userName":format!("new@{}", s.domain)}))).await.0, StatusCode::BAD_REQUEST);
    // Someone who already has their own account isn't taken over by an address on the domain.
    let early_domain = format!("early{}.test", uuid::Uuid::new_v4().simple());
    let mut own = anon(&s.st);
    own.post("/api/auth/signup", json!({"name":"E","email":format!("e@{early_domain}"),"password":"correct-horse-battery","company":"E Co"})).await;
    let d = s.admin.c.post("/api/admin/domains", json!({"domain":early_domain})).await["id"].as_str().unwrap().to_string();
    s.admin.c.post(&format!("/api/admin/domains/{d}/verify"), json!({})).await;
    assert_eq!(s.idp.call("POST", "/api/scim/v2/Users", Some(json!({"userName":format!("e@{early_domain}")}))).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn groups_decide_roles_and_leaving_one_takes_the_role_away() {
    let mut s = set_up().await;
    let (viewer, sales, accountant) = (role_id(&mut s.admin.c, "Viewer").await, role_id(&mut s.admin.c, "Sales").await, role_id(&mut s.admin.c, "Accountant").await);
    s.admin.c.call("PUT", "/api/admin/scim", Some(json!({"default_role_id":viewer,"maps":[{"group_name":"Sales team","role_id":sales},{"group_name":"Accounts team","role_id":accountant}]}))).await;
    let a = add(&mut s, "ann").await["id"].as_str().unwrap().to_string();
    let email = format!("ann@{}", s.domain);

    // Entra adds the group empty, then patches people in. Case doesn't matter for the mapping.
    let (st, v) = s.idp.call("POST", "/api/scim/v2/Groups", Some(json!({"displayName":"SALES TEAM","externalId":"g1"}))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let g = v["id"].as_str().unwrap().to_string();
    assert_eq!(s.idp.get("/api/scim/v2/Groups?filter=displayName%20eq%20%22sales%20team%22").await["totalResults"], 1);
    assert_eq!(s.idp.call("POST", "/api/scim/v2/Groups", Some(json!({"displayName":"Sales Team"}))).await.0, StatusCode::CONFLICT);
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Groups/{g}"), Some(json!({"Operations":[{"op":"Add","path":"members","value":[{"value":a}]}]}))).await.0, StatusCode::OK);
    assert_eq!(role_of(&mut s, &email).await, "Sales");
    assert_eq!(s.idp.get(&format!("/api/scim/v2/Groups/{g}")).await["members"][0]["value"], a.as_str());

    // Okta names who to remove in the path. Leaving drops them to the usual role, not leaving them with it.
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Groups/{g}"), Some(json!({"Operations":[{"op":"remove","path":format!("members[value eq \"{a}\"]")}]}))).await.0, StatusCode::OK);
    assert_eq!(role_of(&mut s, &email).await, "Viewer");

    // A role an administrator gave by hand, with no group involved, is left alone.
    let id = s.admin.c.get("/api/admin/users").await["people"].as_array().unwrap().iter().find(|p| p["email"] == email.as_str()).unwrap()["id"].as_str().unwrap().to_string();
    s.admin.c.call("PUT", &format!("/api/admin/users/{id}"), Some(json!({"role_id":accountant}))).await;
    s.idp.call("PATCH", &format!("/api/scim/v2/Users/{a}"), Some(json!({"Operations":[{"op":"replace","path":"displayName","value":"Ann B"}]}))).await;
    assert_eq!(role_of(&mut s, &email).await, "Accountant");

    // Nor does coming and going from a group that gives no role change it.
    let v = s.idp.call("POST", "/api/scim/v2/Groups", Some(json!({"displayName":"Football","members":[{"value":a}]}))).await.1;
    let football = v["id"].as_str().unwrap().to_string();
    assert_eq!(s.idp.call("DELETE", &format!("/api/scim/v2/Groups/{football}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(role_of(&mut s, &email).await, "Accountant");

    // A group renamed since it gave a role, or whose role was unset, still takes the role back.
    let maps = json!({"default_role_id":viewer,"maps":[{"group_name":"Sales team","role_id":sales},{"group_name":"Accounts team","role_id":accountant}]});
    let group = format!("/api/scim/v2/Groups/{g}");
    for renamed in [true, false] {
        s.idp.call("PATCH", &group, Some(json!({"Operations":[{"op":"add","path":"members","value":[{"value":a}]}]}))).await;
        assert_eq!(role_of(&mut s, &email).await, "Sales");
        if renamed {
            s.idp.call("PATCH", &group, Some(json!({"Operations":[{"op":"replace","path":"displayName","value":"Sales UK"}]}))).await;
        } else {
            s.admin.c.call("PUT", "/api/admin/scim", Some(json!({"default_role_id":viewer,"maps":[]}))).await;
        }
        assert_eq!(role_of(&mut s, &email).await, "Sales", "a rename alone takes nothing from anyone");
        s.idp.call("PATCH", &group, Some(json!({"Operations":[{"op":"remove","path":format!("members[value eq \"{a}\"]")}]}))).await;
        assert_eq!(role_of(&mut s, &email).await, "Viewer", "renamed: {renamed}");
        s.idp.call("PATCH", &group, Some(json!({"Operations":[{"op":"replace","path":"displayName","value":"Sales team"}]}))).await;
        s.admin.c.call("PUT", "/api/admin/scim", Some(maps.clone())).await;
    }

    // Replacing a group's members, and deleting a group, work the same way.
    let (st, _) = s.idp.call("PUT", &format!("/api/scim/v2/Groups/{g}"), Some(json!({"displayName":"Sales team","members":[{"value":a}]}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(role_of(&mut s, &email).await, "Sales");
    assert_eq!(s.idp.call("DELETE", &format!("/api/scim/v2/Groups/{g}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(role_of(&mut s, &email).await, "Viewer");
    assert_eq!(s.idp.call("GET", &format!("/api/scim/v2/Groups/{g}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.admin.c.get("/api/admin/scim").await["groups"], json!([]));
}

#[tokio::test]
async fn the_last_administrator_cant_be_removed_from_outside() {
    let mut s = set_up().await;
    let admin_role = role_id(&mut s.admin.c, "Administrator").await;
    let viewer = role_id(&mut s.admin.c, "Viewer").await;
    let a = add(&mut s, "boss").await["id"].as_str().unwrap().to_string();
    let email = format!("boss@{}", s.domain);
    // Make the managed person the only administrator.
    let d = s.admin.c.get("/api/admin/users").await;
    let id_of = |e: &str| d["people"].as_array().unwrap().iter().find(|p| p["email"] == e).unwrap()["id"].as_str().unwrap().to_string();
    let boss = id_of(&email);
    let me_mail = s.admin.c.get("/api/me").await["email"].as_str().unwrap().to_string();
    let me = id_of(&me_mail);
    s.admin.c.call("PUT", &format!("/api/admin/users/{boss}"), Some(json!({"role_id":admin_role}))).await;
    assert_eq!(s.admin.c.call("PUT", &format!("/api/admin/users/{me}"), Some(json!({"role_id":viewer}))).await.0, StatusCode::OK);
    assert_eq!(s.idp.call("PATCH", &format!("/api/scim/v2/Users/{a}"), Some(json!({"Operations":[{"op":"replace","path":"active","value":false}]}))).await.0, StatusCode::CONFLICT);
    assert_eq!(s.idp.call("DELETE", &format!("/api/scim/v2/Users/{a}"), None).await.0, StatusCode::CONFLICT);
    assert_eq!(s.idp.get(&format!("/api/scim/v2/Users/{a}")).await["active"], true, "nothing changed");
}
