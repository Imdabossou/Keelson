use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

/// Harbour's light colours, which pass every check.
fn light() -> Value {
    json!({"bg":"#eef3f5","surface":"#ffffff","ink":"#10242f","muted":"#4f6470","line":"#dce5e9","side":"#0e2a3b","side_ink":"#e6f0f4","side_on":"#1c4a62","link":"#0a6fa0","primary":"#0e3a52","on_primary":"#ffffff","good":"#1e8a55","info":"#0a6fa0","warn":"#a67c00","bad":"#c4281c"})
}
fn dark() -> Value {
    json!({"bg":"#08161f","surface":"#0f2230","ink":"#e4eef2","muted":"#9db4c0","line":"#1c3545","side":"#0a1c28","side_ink":"#e4eef2","side_on":"#1b3e52","link":"#4fb4e0","primary":"#d9b24c","on_primary":"#16202a","good":"#3fb57a","info":"#4fb4e0","warn":"#d6a419","bad":"#f4695c"})
}
fn theme(name: &str) -> Value {
    json!({"name":name,"font":"plex","light":light(),"dark":dark()})
}
async fn limited(st: &keelson::AppState, w: &mut World, perms: Vec<&str>) -> Client {
    let role = w.c.make("roles", json!({"name":format!("Role {}", uuid::Uuid::new_v4()),"perms":perms})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Someone","password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn a_company_starts_on_harbour_and_can_choose_or_make_its_own() {
    let st = state().await;
    let mut w = world(&st).await;
    assert_eq!(w.c.get("/api/meta").await["theme"], json!({"key":"harbour","motion":true}));
    assert_eq!(w.c.get("/api/admin/themes").await["current"], "harbour");

    w.c.post("/api/admin/company", json!({"theme":"basic"})).await;
    assert_eq!(w.c.get("/api/meta").await["theme"], json!({"key":"basic","motion":false}));

    let id = w.c.post("/api/admin/themes", theme("Our colours")).await["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.get("/api/meta").await["theme"], json!({"key":"basic","motion":false}), "making a theme doesn't switch to it");
    w.c.post("/api/admin/company", json!({"theme":id})).await;
    let meta = w.c.get("/api/meta").await;
    assert_eq!(meta["theme"]["key"], json!(id));
    assert_eq!(meta["theme"]["custom"]["name"], "Our colours");
    assert_eq!(meta["theme"]["custom"]["dark"]["primary"], "#d9b24c");
    assert_eq!(meta["theme"]["custom"]["motion"], true, "a theme moves unless told not to");

    // Colours are stored tidily, and a change takes effect straight away.
    let mut changed = theme("Our colours");
    changed["light"]["link"] = json!("#0A5F8A");
    let (s, v) = w.c.call("PUT", &format!("/api/admin/themes/{id}"), Some(changed)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.get("/api/meta").await["theme"]["custom"]["light"]["link"], "#0a5f8a");
    let mut still = theme("Our colours");
    still["motion"] = json!(false);
    w.c.call("PUT", &format!("/api/admin/themes/{id}"), Some(still)).await;
    assert_eq!(w.c.get("/api/meta").await["theme"]["custom"]["motion"], false);

    // The theme in use can't be deleted from under everyone.
    let (s, v) = w.c.call("DELETE", &format!("/api/admin/themes/{id}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    w.c.post("/api/admin/company", json!({"theme":"harbour"})).await;
    let (s, v) = w.c.call("DELETE", &format!("/api/admin/themes/{id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(w.c.get("/api/admin/themes").await["custom"], json!([]));
    assert_eq!(w.c.call("DELETE", &format!("/api/admin/themes/{id}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_theme_that_would_be_hard_to_read_or_is_malformed_is_refused() {
    let st = state().await;
    let mut w = world(&st).await;
    let refused = |path: &'static str, value: &'static str, words: &'static str| (path, value, words);
    for (key, value, words) in [
        refused("ink", "#eeeeee", "Text on tiles"),
        refused("muted", "#bbbbbb", "Quiet text on tiles"),
        refused("side_ink", "#0e2a3b", "Menu text"),
        refused("link", "#dddddd", "Links on tiles"),
        refused("on_primary", "#0e3a52", "Text on the main button"),
        refused("primary", "#fefefe", "main button"),
        refused("bad", "#ffcccc", "Late colour"),
        refused("good", "#ccffcc", "Good news"),
        refused("bg", "not-a-colour", "isn't a colour"),
        refused("ink", "#123", "isn't a colour"),
        refused("ink", "#000000;background:url(x)", "isn't a colour"),
    ] {
        let mut t = theme("Bad");
        t["light"][key] = json!(value);
        let (s, v) = w.c.call("POST", "/api/admin/themes", Some(t)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{key}={value}: {v}");
        assert!(v.to_string().contains(words), "{key}={value}: {v}");
    }
    let mut t = theme("Bad");
    t["light"]["primary"] = json!("#f4f4f4");
    t["light"]["on_primary"] = json!("#000000");
    let (s, v) = w.c.call("POST", "/api/admin/themes", Some(t)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("main button against"), "{v}");
    // Dark is checked just the same.
    let mut t = theme("Bad");
    t["dark"]["ink"] = json!("#10242f");
    let (s, v) = w.c.call("POST", "/api/admin/themes", Some(t)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("dark"), "{v}");

    // Every colour is needed, and only colours it knows about.
    let mut t = theme("Bad");
    t["light"].as_object_mut().unwrap().remove("warn");
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(t)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut t = theme("Bad");
    t["light"]["--sans"] = json!("#000000");
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(t)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut t = theme("Bad");
    t["font"] = json!("url(evil)");
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(t)).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Names.
    for name in ["  ", "Harbour", "BASIC", &"x".repeat(61)] {
        assert_eq!(w.c.call("POST", "/api/admin/themes", Some(theme(name))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
    }
    w.c.post("/api/admin/themes", theme("Mine")).await;
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(theme("MINE"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.get("/api/admin/themes").await["custom"].as_array().unwrap().len(), 1, "nothing refused was kept");

    // A choice has to be something this company has.
    for bad in ["nope", &uuid::Uuid::new_v4().to_string()] {
        assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"theme":bad}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    assert_eq!(w.c.get("/api/meta").await["theme"]["key"], "harbour");
}

#[tokio::test]
async fn only_admins_change_themes_and_a_company_only_sees_its_own() {
    let st = state().await;
    let mut w = world(&st).await;
    let id = w.c.post("/api/admin/themes", theme("Ours")).await["id"].as_str().unwrap().to_string();

    // Everyone gets the company's look; only administrators can change it.
    let mut clerk = limited(&st, &mut w, vec!["ar.*"]).await;
    assert_eq!(clerk.get("/api/meta").await["theme"]["key"], "harbour");
    assert_eq!(clerk.call("GET", "/api/admin/themes", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", "/api/admin/themes", Some(theme("Theirs"))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("PUT", &format!("/api/admin/themes/{id}"), Some(theme("Theirs"))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("DELETE", &format!("/api/admin/themes/{id}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", "/api/admin/company", Some(json!({"theme":"basic"}))).await.0, StatusCode::FORBIDDEN);

    // Another company can't see, use, change or delete it.
    let mut other = company(&st, "GBP").await;
    assert_eq!(other.get("/api/admin/themes").await["custom"], json!([]));
    assert_eq!(other.call("POST", "/api/admin/company", Some(json!({"theme":id}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(other.call("PUT", &format!("/api/admin/themes/{id}"), Some(theme("Taken"))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(other.call("DELETE", &format!("/api/admin/themes/{id}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.get("/api/admin/themes").await["custom"][0]["name"], "Ours");
    // The same name is fine in another company.
    other.post("/api/admin/themes", theme("Ours")).await;
}

#[tokio::test]
async fn the_summary_on_the_lists_is_the_aged_report_to_the_penny() {
    let st = state().await;
    let mut w = world(&st).await;
    let cust = w.customer.clone();
    let today = chrono::Utc::now().date_naive();
    let day = |back: i64| (today - chrono::Duration::days(back)).to_string();
    // One in every column of the report.
    for (due_back, price) in [(-10, "100.10"), (5, "20.20"), (45, "3.03"), (75, "4.04"), (120, "5.05")] {
        let i = w.c.make("ar_invoices", json!({"party_id":cust,"date":day(due_back.max(0)),"due_date":day(due_back),"lines":[{"description":"X","qty":"1","unit_price":price}]})).await;
        w.c.act("ar_invoices", &i, "release", json!({})).await;
    }
    let summary = w.c.get("/api/outstanding/ar_invoices").await;
    let report = w.c.report("ar_aging", "").await;
    let total = report.last().unwrap();
    for key in ["current", "d30", "d60", "d90", "over90", "total"] {
        assert_eq!(num(&summary[key]), num(&total[key]), "{key}: {summary}");
    }
    assert_eq!(num(&summary["late"]), num(&total["total"]) - num(&total["current"]));
    assert_eq!(summary["report"], "ar_aging");
    assert!(num(&summary["late"]) > d("0"), "{summary}");

    // Bills have their own side, which is empty here; other screens have no summary.
    assert_eq!(num(&w.c.get("/api/outstanding/ap_bills").await["total"]), d("0"));
    assert_eq!(w.c.call("GET", "/api/outstanding/customers", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_summary_is_only_for_people_who_could_see_those_figures() {
    let st = state().await;
    let mut w = world(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let south = w.c.make("branches", json!({"code":"S","name":"South"})).await;
    for (branch, price) in [(Some(&north), "100"), (Some(&south), "30"), (None, "7")] {
        let i = w.c.make("ar_invoices", json!({"party_id":w.customer,"branch_id":branch,"lines":[{"description":"X","qty":"1","unit_price":price}]})).await;
        w.c.act("ar_invoices", &i, "release", json!({})).await;
    }
    let everything = num(&w.c.get("/api/outstanding/ar_invoices").await["total"]);

    // No right to the invoices, or to the report behind the summary.
    let mut buyer = limited(&st, &mut w, vec!["purchasing.*", "reports.read"]).await;
    assert_eq!(buyer.call("GET", "/api/outstanding/ar_invoices", None).await.0, StatusCode::FORBIDDEN);

    // Limited to a branch: that branch and the whole-company documents, exactly like their list.
    let mut clerk = limited(&st, &mut w, vec!["ar.*", "reports.read"]).await;
    assert_eq!(num(&clerk.get("/api/outstanding/ar_invoices").await["total"]), everything, "before being limited");
    let rows = w.c.get("/api/r/memberships?limit=100").await;
    for m in rows["rows"].as_array().unwrap().iter().filter(|m| m["user_id__label"].as_str().unwrap().contains("@t.example")) {
        w.c.make("branch_access", json!({"membership_id":m["id"],"branch_id":north})).await;
    }
    let seen = num(&clerk.get("/api/outstanding/ar_invoices").await["total"]);
    assert!(seen < everything, "{seen} of {everything}");
    let list = clerk.get("/api/r/ar_invoices?limit=100").await;
    let by_list: rust_decimal::Decimal = list["rows"].as_array().unwrap().iter().map(|r| num(&r["open_balance"])).sum();
    assert_eq!(seen, by_list, "the summary and the list agree");
}

const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M/wHwAEBgIApD5fRAAAAABJRU5ErkJggg==";

#[tokio::test]
async fn a_theme_can_have_its_own_sign_in_screen() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut t = theme("Ours");
    t["login_style"] = json!("picture");
    // A picture screen needs a picture.
    let (s, v) = w.c.call("POST", "/api/admin/themes", Some(t.clone())).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    for bad in [
        "data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9ImFsZXJ0KDEpIi8+",
        "data:image/png;base64,PHN2ZyBvbmxvYWQ9ImFsZXJ0KDEpIi8+",
        "data:text/html;base64,PGh0bWw+",
        "https://example.com/a.png",
        "data:image/png;base64,not base64!",
    ] {
        t["login_image"] = json!(bad);
        assert_eq!(w.c.call("POST", "/api/admin/themes", Some(t.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    use base64::Engine;
    let mut huge = b"\x89PNG\r\n\x1a\n".to_vec();
    huge.resize(1536 * 1024 + 1, 0);
    t["login_image"] = json!(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&huge)));
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(t.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "too big");

    t["login_image"] = json!(PNG);
    t["login_heading"] = json!("Welcome aboard");
    t["login_message"] = json!("<b>Not markup</b>");
    let id = w.c.post("/api/admin/themes", t.clone()).await["id"].as_str().unwrap().to_string();
    w.c.post("/api/admin/company", json!({"theme":id})).await;
    let custom = w.c.get("/api/meta").await["theme"]["custom"].clone();
    assert_eq!(custom["login_style"], "picture");
    assert_eq!(custom["login_heading"], "Welcome aboard");
    assert!(custom.get("login_image").is_none(), "the picture itself stays out of every page load");
    let url = custom["login_image_url"].as_str().unwrap().to_string();

    // Shown before anyone signs in, as a picture and nothing else.
    let mut nobody = anon(&st);
    let (s, _) = nobody.call("GET", &url, None).await;
    assert_eq!(s, StatusCode::OK);
    let wrong_company = url.replace(&w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string(), &uuid::Uuid::new_v4().to_string());
    assert_eq!(nobody.call("GET", &wrong_company, None).await.0, StatusCode::NOT_FOUND, "only through its own company");

    // Saving without a new picture keeps the one there; asking to remove it means changing the style too.
    let mut again = t.clone();
    again.as_object_mut().unwrap().remove("login_image");
    assert_eq!(w.c.call("PUT", &format!("/api/admin/themes/{id}"), Some(again.clone())).await.0, StatusCode::OK);
    assert_eq!(nobody.call("GET", &url, None).await.0, StatusCode::OK);
    again["login_image"] = json!("");
    assert_eq!(w.c.call("PUT", &format!("/api/admin/themes/{id}"), Some(again.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    again["login_style"] = json!("waves");
    assert_eq!(w.c.call("PUT", &format!("/api/admin/themes/{id}"), Some(again)).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/meta").await["theme"]["custom"]["login_image_url"], Value::Null);

    // Sizes of text, and made-up styles.
    let mut long = theme("Long");
    long["login_heading"] = json!("x".repeat(61));
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(long)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let mut odd = theme("Odd");
    odd["login_style"] = json!("video");
    assert_eq!(w.c.call("POST", "/api/admin/themes", Some(odd)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_sign_in_link_shows_a_company_look_and_nothing_else() {
    let st = state().await;
    let mut w = world(&st).await;
    let slug = format!("co-{}", &uuid::Uuid::new_v4().to_string()[..8]);
    let mut nobody = anon(&st);
    assert_eq!(nobody.call("GET", &format!("/api/login-look/{slug}"), None).await.0, StatusCode::NOT_FOUND);

    assert_eq!(w.c.call("PUT", "/api/admin/login-link", Some(json!({"slug":slug.to_uppercase()}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/admin/themes").await["login_link"], json!(slug));
    let look = nobody.get(&format!("/api/login-look/{slug}")).await;
    assert_eq!(look, json!({"theme":{"key":"harbour","motion":true}}), "a look, with no names or figures");

    w.c.post("/api/admin/company", json!({"theme":"basic"})).await;
    assert_eq!(nobody.get(&format!("/api/login-look/{slug}")).await["theme"]["key"], "basic");

    for bad in ["a", "-bad", "has space", "semi;colon", &"x".repeat(42)] {
        assert_eq!(w.c.call("PUT", "/api/admin/login-link", Some(json!({"slug":bad}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    // Links are unique, and a refused change leaves the old one working.
    let mut other = company(&st, "GBP").await;
    assert_eq!(other.call("PUT", "/api/admin/login-link", Some(json!({"slug":slug}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(nobody.call("GET", &format!("/api/login-look/{slug}"), None).await.0, StatusCode::OK);

    let mut clerk = limited(&st, &mut w, vec!["ar.*"]).await;
    assert_eq!(clerk.call("PUT", "/api/admin/login-link", Some(json!({"slug":"mine"}))).await.0, StatusCode::FORBIDDEN);

    assert_eq!(w.c.call("PUT", "/api/admin/login-link", Some(json!({"slug":""}))).await.0, StatusCode::OK);
    assert_eq!(nobody.call("GET", &format!("/api/login-look/{slug}"), None).await.0, StatusCode::NOT_FOUND);
}
