use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn every_tenant_table_has_forced_row_level_security() {
    let st = state().await;
    let bad: Vec<String> = sqlx::query_scalar(
        "select c.relname::text from pg_class c join pg_attribute a on a.attrelid = c.oid
         join pg_namespace n on n.oid = c.relnamespace
         where n.nspname = 'public' and c.relkind = 'r' and a.attname = 'tenant_id' and not a.attisdropped
           and not (c.relrowsecurity and c.relforcerowsecurity
                    and exists (select 1 from pg_policy p where p.polrelid = c.oid and p.polname = 'tenant_isolation'))",
    )
    .fetch_all(&st.pool)
    .await
    .unwrap();
    assert!(bad.is_empty(), "tables without tenant isolation: {bad:?}");
}

#[tokio::test]
async fn every_defined_resource_lists_without_error() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    for r in ledgerwright::meta::RESOURCES.iter() {
        let (s, v) = c.call("GET", &format!("/api/r/{}", r.name), None).await;
        assert_eq!(s, StatusCode::OK, "{}: {v}", r.name);
        let (s, v) = c.call("GET", &format!("/api/r/{}/lookup", r.name), None).await;
        assert_eq!(s, StatusCode::OK, "{} lookup: {v}", r.name);
        let (s, v) = c.call("GET", &format!("/api/r/{}/export.csv", r.name), None).await;
        assert_eq!(s, StatusCode::OK, "{} export: {v}", r.name);
    }
    let doc = c.get("/api/openapi.json").await;
    assert!(doc["paths"].as_object().unwrap().len() > 100);
    c.get("/api/admin/export").await;
}

#[tokio::test]
async fn one_company_can_never_see_or_touch_anothers_data() {
    let st = state().await;
    let mut a = world(&st).await;
    let mut b = world(&st).await;
    let inv = a.c.make("ar_invoices", json!({"party_id":a.customer,"lines":[{"description":"Secret","qty":"1","unit_price":"5"}]})).await;

    // Reading, listing, changing, deleting and acting across the boundary all look like "not found".
    let (s, _) = b.c.call("GET", &format!("/api/r/ar_invoices/{inv}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(b.c.get("/api/r/ar_invoices").await["total"], 0);
    let (s, _) = b.c.call("PUT", &format!("/api/r/customers/{}", a.customer), Some(json!({"name":"Hacked"}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = b.c.call("DELETE", &format!("/api/r/customers/{}", a.customer), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = b.c.act_raw("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A foreign id cannot be smuggled in as a reference.
    let (s, _) = b.c.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":a.customer,"lines":[{"description":"x","qty":"1","unit_price":"1"}]}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "foreign key across tenants must fail");
    let bill = b.c.make("ar_invoices", json!({"party_id":b.customer})).await;
    let (s, _) = b.c.call("PUT", &format!("/api/r/ar_invoices/{bill}"), Some(json!({"lines":[{"item_id":a.widget,"qty":"1"}]}))).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The fields a client can send cannot move a row between tenants.
    let (s, v) = b.c.call("POST", "/api/r/branches", Some(json!({"code":"X","name":"X","tenant_id":a.c.get("/api/me").await["tenant"]["id"]}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(a.c.get("/api/r/branches").await["total"], 0);

    // With no tenant set, the application's database role sees nothing at all.
    let n: i64 = sqlx::query_scalar("select count(*) from invoices").fetch_one(&st.pool).await.unwrap();
    assert_eq!(n, 0);
    let n: i64 = sqlx::query_scalar("select count(*) from business_accounts").fetch_one(&st.pool).await.unwrap();
    assert_eq!(n, 0);
    let n: i64 = sqlx::query_scalar("select count(*) from tenants").fetch_one(&st.pool).await.unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn audit_trail_records_changes_and_cannot_be_rewritten() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let id = c.make("branches", json!({"code":"B","name":"Before"})).await;
    c.call("PUT", &format!("/api/r/branches/{id}"), Some(json!({"name":"After"}))).await;
    let log = c.get("/api/r/audit_log?filter.entity=branches").await;
    assert_eq!(log["total"], 2);
    let row = c.get(&format!("/api/r/branches/{id}/history")).await;
    assert_eq!(row["history"][0]["action"], "update");

    let me = c.get("/api/me").await;
    let mut tx = ledgerwright::db::tenant_tx(&st.pool, me["tenant"]["id"].as_str().unwrap().parse().unwrap(), me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("delete from audit_log").execute(&mut *tx).await.is_err(), "the app role has no delete right");
    drop(tx);
    let mut tx = ledgerwright::db::tenant_tx(&st.pool, me["tenant"]["id"].as_str().unwrap().parse().unwrap(), me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("update audit_log set action = 'x'").execute(&mut *tx).await.is_err());
}

async fn invite_user(st: &ledgerwright::AppState, admin: &mut Client, role: &str) -> Client {
    let roles = admin.get("/api/r/roles?limit=100").await;
    let role_id = roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == role).unwrap()["id"].clone();
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    let inv = admin.post("/api/admin/invites", json!({"email":email,"role_id":role_id})).await;
    let mut u = anon(st);
    let (s, v) = u.call("POST", "/api/auth/accept-invite", Some(json!({"token":inv["token"],"name":"Invited","password":"correct-horse-battery"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The link only works once.
    let mut other = anon(st);
    let (s, _) = other.call("POST", "/api/auth/accept-invite", Some(json!({"token":inv["token"],"name":"Again","password":"correct-horse-battery"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    u
}

#[tokio::test]
async fn roles_limit_what_each_user_can_do() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut viewer = invite_user(&st, &mut w.c, "Viewer").await;
    let (s, _) = viewer.call("POST", "/api/r/customers", Some(json!({"code":"X","name":"X"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(viewer.get("/api/r/customers").await["total"], 1);
    let (s, _) = viewer.call("GET", "/api/r/audit_log", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "viewers do not see administration");
    let (s, _) = viewer.call("GET", "/api/admin/export", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let mut sales = invite_user(&st, &mut w.c, "Sales").await;
    let (s, _) = sales.call("GET", "/api/r/journals", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "sales staff cannot read the general ledger");
    let (s, _) = sales.call("GET", "/api/reports/balance_sheet", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Sales can pick shared master data, but not open payables documents through a picker.
    let (s, _) = sales.call("GET", "/api/r/items/lookup", None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = sales.call("GET", "/api/r/ap_bills/lookup", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let inv = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"x","qty":"1","unit_price":"1"}]})).await;
    let (s, _) = sales.act_raw("ap_bills", &inv, "release", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let meta = sales.get("/api/meta").await;
    assert!(meta["resources"].as_array().unwrap().iter().all(|r| r["module"] != "gl"), "menus only show what the role can reach");
}

#[tokio::test]
async fn a_company_always_keeps_an_administrator() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let m = c.get("/api/r/memberships").await["rows"][0]["id"].as_str().unwrap().to_string();
    let (s, v) = c.call("PUT", &format!("/api/r/memberships/{m}"), Some(json!({"active":false}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (s, _) = c.call("DELETE", &format!("/api/r/memberships/{m}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let admin_role = c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Administrator").unwrap()["id"].as_str().unwrap().to_string();
    let (s, _) = c.call("PUT", &format!("/api/r/roles/{admin_role}"), Some(json!({"perms":["gl.read"]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn api_tokens_work_and_are_stored_hashed() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let t = c.post("/api/admin/tokens", json!({"name":"integration"})).await["token"].as_str().unwrap().to_string();
    let mut api = anon(&st);
    api.bearer = Some(t.clone());
    let id = api.make("branches", json!({"code":"T","name":"Token made"})).await;
    assert_eq!(api.read("branches", &id).await["name"], "Token made");
    let rows = c.get("/api/r/api_tokens").await;
    assert!(rows["rows"][0].get("token_hash").is_none(), "the hash is never returned");
    api.bearer = Some("lw_wrong".into());
    let (s, _) = api.call("GET", "/api/r/branches", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Revoking stops it working.
    let tid = rows["rows"][0]["id"].as_str().unwrap().to_string();
    c.call("DELETE", &format!("/api/r/api_tokens/{tid}"), None).await;
    api.bearer = Some(t);
    let (s, _) = api.call("GET", "/api/r/branches", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sign_in_rules_and_cross_site_protection() {
    let st = state().await;
    let mut c = anon(&st);
    let (s, _) = c.call("GET", "/api/r/customers", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    let (s, _) = c.call("POST", "/api/auth/signup", Some(json!({"name":"A","email":email,"password":"short","company":"C"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "weak password");
    let (s, _) = c.call("POST", "/api/auth/signup", Some(json!({"name":"A","email":email,"password":"correct-horse-battery","company":"C"}))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = anon(&st).call("POST", "/api/auth/signup", Some(json!({"name":"A","email":email.to_uppercase(),"password":"correct-horse-battery","company":"D"}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "email is case-insensitive");

    let mut l = anon(&st);
    let (s, _) = l.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"wrong-password-here"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(l.cookie.is_none());
    for _ in 0..10 {
        l.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"wrong-password-here"}))).await;
    }
    let (s, _) = l.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"correct-horse-battery"}))).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "guessing is rate limited");

    c.origin = Some("https://evil.example".into());
    let (s, _) = c.call("POST", "/api/r/branches", Some(json!({"code":"X","name":"X"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a cross-site write is refused");
    c.origin = Some("https://erp.test".into());
    let (s, _) = c.call("POST", "/api/r/branches", Some(json!({"code":"X","name":"X"}))).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn logout_and_password_change_end_sessions() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let email = c.get("/api/me").await["email"].as_str().unwrap().to_string();
    let mut second = anon(&st);
    second.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    c.post("/api/auth/password", json!({"current":"correct-horse-battery","new":"a-brand-new-password"})).await;
    let (s, _) = second.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "other sessions end when the password changes");
    c.post("/api/auth/logout", json!({})).await;
    let (s, _) = c.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn one_user_can_run_several_companies() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    c.make("branches", json!({"code":"ONE","name":"First company branch"})).await;
    let first = c.get("/api/me").await["tenant"]["id"].clone();
    c.post("/api/auth/company", json!({"company":"Second Co","base_currency":"EUR"})).await;
    let me = c.get("/api/me").await;
    assert_eq!(me["tenant"]["base_currency"], "EUR");
    assert_eq!(me["companies"].as_array().unwrap().len(), 2);
    assert_eq!(c.get("/api/r/branches").await["total"], 0);
    c.post("/api/auth/switch", json!({"tenant_id":first})).await;
    assert_eq!(c.get("/api/r/branches").await["total"], 1);
    let (s, _) = c.call("POST", "/api/auth/switch", Some(json!({"tenant_id":uuid::Uuid::new_v4()}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn simultaneous_edits_are_detected() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let id = c.make("branches", json!({"code":"B","name":"One"})).await;
    let v = c.read("branches", &id).await["version"].clone();
    let (s, _) = c.call("PUT", &format!("/api/r/branches/{id}"), Some(json!({"name":"Two","version":v}))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, r) = c.call("PUT", &format!("/api/r/branches/{id}"), Some(json!({"name":"Stale","version":v}))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{r}");
    assert_eq!(c.read("branches", &id).await["name"], "Two");
}

#[tokio::test]
async fn concurrent_shipments_cannot_oversell_stock() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "10").await;
    let mut shipments = vec![];
    for _ in 0..6 {
        let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"2"}]})).await;
        w.c.act("sales_orders", &so, "confirm", json!({})).await;
        shipments.push(w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string());
    }
    let tasks: Vec<_> = shipments
        .iter()
        .map(|id| {
            let mut c = w.c.clone();
            let id = id.clone();
            tokio::spawn(async move { c.act_raw("shipments", &id, "release", json!({})).await.0 })
        })
        .collect();
    let mut ok = 0;
    for t in tasks {
        if t.await.unwrap() == StatusCode::OK {
            ok += 1;
        }
    }
    assert_eq!(ok, 2, "5 units cover exactly two shipments of 2");
    let v = w.c.report("stock_valuation", "").await;
    assert_eq!(num(&v[0]["qty"]), d("1"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn concurrent_payments_cannot_overpay_and_numbers_stay_gapless() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let mut pays = vec![];
    for _ in 0..4 {
        let p = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"60","lines":[{"invoice_id":inv,"amount":"60"}]})).await;
        pays.push(p);
    }
    let tasks: Vec<_> = pays.iter().map(|id| {
        let mut c = w.c.clone();
        let id = id.clone();
        tokio::spawn(async move { c.act_raw("ar_payments", &id, "release", json!({})).await.0 })
    }).collect();
    let mut ok = 0;
    for t in tasks {
        if t.await.unwrap() == StatusCode::OK { ok += 1; }
    }
    assert_eq!(ok, 1, "only one 60 fits in an open balance of 100");
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("40"));
    assert_books_balance(&mut w.c).await;

    // Numbers are handed out one at a time, even when requested at once and when one fails.
    let tasks: Vec<_> = (0..8).map(|_| {
        let mut c = w.c.clone();
        let party = w.customer.clone();
        tokio::spawn(async move { c.make("sales_orders", json!({"party_id":party})).await })
    }).collect();
    for t in tasks { t.await.unwrap(); }
    let rows = w.c.get("/api/r/sales_orders?sort=number&dir=asc").await;
    let nums: Vec<String> = rows["rows"].as_array().unwrap().iter().map(|r| r["number"].as_str().unwrap().to_string()).collect();
    let expected: Vec<String> = (1..=8).map(|i| format!("SO-{i:06}")).collect();
    assert_eq!(nums, expected);
}

#[tokio::test]
async fn csv_import_is_all_or_nothing_and_export_is_formula_safe() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let raw = |csv: &str| {
        let csv = csv.to_string();
        let mut cc = c.clone();
        async move {
            let req = axum::http::Request::builder().method("POST").uri("/api/r/customers/import").header("cookie", cc.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(csv)).unwrap();
            use tower::ServiceExt;
            let res = cc.app.clone().oneshot(req).await.unwrap();
            let s = res.status();
            cc.cookie.take();
            s
        }
    };
    assert_eq!(raw("Code,Name,Payment terms\nA1,Alpha,NET30\nA2,,NET30\n").await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.get("/api/r/customers").await["total"], 0, "a bad row rejects the whole file");
    let raw2 = |csv: &str| {
        let csv = csv.to_string();
        let cc = c.clone();
        async move {
            let req = axum::http::Request::builder().method("POST").uri("/api/r/customers/import").header("cookie", cc.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(csv)).unwrap();
            use tower::ServiceExt;
            cc.app.clone().oneshot(req).await.unwrap().status()
        }
    };
    assert_eq!(raw2("Code,Name,Payment terms\nA1,Alpha,NET30\nA2,=HYPERLINK(1),NET30\n").await, StatusCode::OK);
    let rows = c.get("/api/r/customers?sort=code").await;
    assert_eq!(rows["rows"][0]["terms_id__label"], "NET30", "references resolve from their code");
    let csv = c.get("/api/r/customers/export.csv").await;
    let text = csv.as_str().unwrap();
    assert!(text.contains("'=HYPERLINK"), "formulas are defused on the way out: {text}");
}

#[tokio::test]
async fn expired_trial_becomes_read_only() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    c.make("branches", json!({"code":"B","name":"Before"})).await;
    let me = c.get("/api/me").await;
    let admin = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    sqlx::query("update tenants set trial_ends_at = now() - interval '1 day' where id = $1").bind(me["tenant"]["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap()).execute(&admin).await.unwrap();
    let (s, v) = c.call("POST", "/api/r/branches", Some(json!({"code":"C","name":"After"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(c.get("/api/r/branches").await["total"], 1, "data stays readable");
    c.get("/api/admin/export").await;
}
