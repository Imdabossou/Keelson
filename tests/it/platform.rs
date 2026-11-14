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
async fn every_link_between_a_companys_rows_has_an_index() {
    // Without one, following a link reads every row the company has, and grows with it.
    let st = state().await;
    let bad: Vec<String> = sqlx::query_scalar(
        "with fk as (
           select c.conrelid, c.conrelid::regclass::text as tbl, array_agg(a.attname::text order by k.ord) as cols
           from pg_constraint c cross join lateral unnest(c.conkey) with ordinality k(attnum, ord)
           join pg_attribute a on a.attrelid = c.conrelid and a.attnum = k.attnum
           where c.contype = 'f' and c.connamespace = 'public'::regnamespace group by c.oid, c.conrelid)
         select tbl || '(' || array_to_string(cols, ', ') || ')' from fk
         where cols[1] = 'tenant_id' and array_length(cols, 1) > 1
           and not exists (select 1 from pg_index i where i.indrelid = fk.conrelid
             and (select array_agg(a.attname::text order by k.ord) from unnest(i.indkey) with ordinality k(attnum, ord)
                  join pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.attnum where k.ord <= array_length(fk.cols, 1)) = fk.cols)
         order by 1",
    )
    .fetch_all(&st.pool)
    .await
    .unwrap();
    assert!(bad.is_empty(), "links with no index: {bad:?}");
}

#[tokio::test]
async fn every_defined_resource_lists_without_error() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    for r in keelson::meta::RESOURCES.iter() {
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
    let mut tx = keelson::db::tenant_tx(&st.pool, me["tenant"]["id"].as_str().unwrap().parse().unwrap(), me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("delete from audit_log").execute(&mut *tx).await.is_err(), "the app role has no delete right");
    drop(tx);
    let mut tx = keelson::db::tenant_tx(&st.pool, me["tenant"]["id"].as_str().unwrap().parse().unwrap(), me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("update audit_log set action = 'x'").execute(&mut *tx).await.is_err());
}

async fn invite_user(st: &keelson::AppState, admin: &mut Client, role: &str) -> Client {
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
    // Sales raises a shipment but cannot confirm it; the warehouse can, and cannot sell.
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "10").await;
    let so = sales.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    sales.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let (s, _) = sales.act_raw("shipments", &sh, "release", json!({})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let mut warehouse = invite_user(&st, &mut w.c, "Warehouse").await;
    warehouse.act("shipments", &sh, "release", json!({})).await;
    let (s, _) = warehouse.act_raw("sales_orders", &so, "create_invoice", json!({})).await;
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
    api.bearer = Some("ks_wrong".into());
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
        // Five units are enough for the first two orders and half the third. After that, there is nothing to send.
        let made = w.c.act_raw("sales_orders", &so, "create_shipment", json!({})).await;
        if made.0 == StatusCode::OK {
            shipments.push(made.1["redirect"]["id"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(shipments.len(), 3);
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
    assert_eq!(ok, 3, "2, 2 and the 1 left");
    let v = w.c.report("stock_valuation", "").await;
    assert!(v.iter().all(|r| num(&r["qty"]) >= d("0")), "{v:?}");
    assert!(v.is_empty() || num(&v[0]["qty"]) == d("0"), "{v:?}");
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

async fn mail_state() -> (keelson::AppState, std::sync::Arc<std::sync::Mutex<Vec<keelson::mail::Sent>>>) {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut cfg = (*st.cfg).clone();
    cfg.public_origin = Some("https://erp.test".into());
    st.cfg = std::sync::Arc::new(cfg);
    (st, outbox)
}

/// A company on a server with email, past the confirm-your-address step.
async fn confirmed_company(st: &keelson::AppState, outbox: &std::sync::Arc<std::sync::Mutex<Vec<keelson::mail::Sent>>>) -> Client {
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    let mut c = anon(st);
    c.post("/api/auth/signup", json!({"name":"N","email":email,"password":"correct-horse-battery","company":"Co"})).await;
    let body = outbox.lock().unwrap().iter().rev().find(|m| m.to == email).unwrap().body.clone();
    let token = body.split("/#/verify/").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    c.post("/api/auth/verify-email", json!({"token":token})).await;
    c.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    c
}

#[tokio::test]
async fn password_reset_works_once_and_reveals_nothing_about_accounts() {
    let (st, outbox) = mail_state().await;
    let mut c = confirmed_company(&st, &outbox).await;
    let email = c.get("/api/me").await["email"].as_str().unwrap().to_string();
    outbox.lock().unwrap().clear();

    let mut anon1 = anon(&st);
    let known = anon1.post("/api/auth/forgot", json!({"email":email})).await;
    let unknown = anon1.post("/api/auth/forgot", json!({"email":"nobody@test.example"})).await;
    assert_eq!(known, unknown, "the same answer whether or not the account exists");
    let sent = outbox.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, email);
    let token = sent[0].body.split("/#/reset/").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(sent[0].body.contains("https://erp.test/#/reset/"), "the link uses the configured address, not a request header");

    let (s, _) = anon1.call("POST", "/api/auth/reset", Some(json!({"token":token,"password":"short"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    anon1.post("/api/auth/reset", json!({"token":token,"password":"a-brand-new-password"})).await;
    let (s, _) = anon1.call("POST", "/api/auth/reset", Some(json!({"token":token,"password":"another-new-password"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the link only works once");
    let (s, _) = c.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "existing sessions end");
    let mut fresh = anon(&st);
    fresh.post("/api/auth/login", json!({"email":email,"password":"a-brand-new-password"})).await;
}

#[tokio::test]
async fn invoices_and_invitations_can_be_emailed() {
    let (st, outbox) = mail_state().await;
    let mut c = confirmed_company(&st, &outbox).await;
    let cust = c.make("customers", json!({"code":"C","name":"Cust","email":"cust@test.example"})).await;
    let inv = c.make("ar_invoices", json!({"party_id":cust,"lines":[{"description":"Work","qty":"1","unit_price":"50"}]})).await;
    let (s, _) = c.act_raw("ar_invoices", &inv, "email", json!({})).await;
    assert_eq!(s, StatusCode::OK);
    let last = outbox.lock().unwrap().last().unwrap().clone();
    assert_eq!(last.to, "cust@test.example");
    assert!(last.body.contains("Work"), "{}", last.body);
    let roles = c.get("/api/r/roles?limit=100").await;
    let role = roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Viewer").unwrap()["id"].clone();
    let i = c.post("/api/admin/invites", json!({"email":"new@test.example","role_id":role})).await;
    assert_eq!(i["emailed"], true);
}

#[tokio::test]
async fn attachments_are_private_to_a_company_and_download_only() {
    let st = state().await;
    let mut a = company(&st, "GBP").await;
    let cust = a.make("customers", json!({"code":"C","name":"Cust"})).await;
    let up = |c: Client, path: String, body: Vec<u8>| async move {
        use tower::ServiceExt;
        let req = axum::http::Request::builder().method("POST").uri(path).header("cookie", c.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from(body)).unwrap();
        c.app.clone().oneshot(req).await.unwrap()
    };
    let res = up(a.clone(), format!("/api/r/customers/{cust}/attachments?name=..%2F..%2Fcontract.html"), b"<script>alert(1)</script>".to_vec()).await;
    assert_eq!(res.status(), StatusCode::OK);
    let list = a.get(&format!("/api/r/customers/{cust}/attachments")).await;
    assert_eq!(list["rows"][0]["filename"], "contract.html", "path parts are dropped");
    let id = list["rows"][0]["id"].as_str().unwrap().to_string();

    let (s, body) = a.call("GET", &format!("/api/attachments/{id}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.as_str().unwrap().contains("alert"));
    {
        use tower::ServiceExt;
        let req = axum::http::Request::builder().uri(format!("/api/attachments/{id}")).header("cookie", a.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::empty()).unwrap();
        let res = a.app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.headers()["content-type"], "application/octet-stream", "never served as a page");
        assert!(res.headers()["content-disposition"].to_str().unwrap().starts_with("attachment"));
    }
    let mut b = company(&st, "GBP").await;
    let (s, _) = b.call("GET", &format!("/api/attachments/{id}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "other companies cannot fetch it");
    let (s, _) = b.call("DELETE", &format!("/api/attachments/{id}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let res = up(b.clone(), format!("/api/r/customers/{cust}/attachments?name=x"), b"x".to_vec()).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "nor attach to another company's records");
    let res = up(a.clone(), format!("/api/r/customers/{cust}/attachments?name=big"), vec![0u8; 6 * 1024 * 1024]).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "size limit");
    a.call("DELETE", &format!("/api/attachments/{id}"), None).await;
    assert_eq!(a.get(&format!("/api/r/customers/{cust}/attachments")).await["rows"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn duplicate_makes_a_fresh_draft_and_computed_balances_show() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"R1","lines":[{"description":"Work","qty":"2","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let copy = w.c.act("ar_invoices", &inv, "duplicate", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_ne!(copy, inv);
    let row = w.c.read("ar_invoices", &copy).await;
    assert_eq!(row["status"], "draft");
    assert_eq!(row["reference"], "R1");
    assert_eq!(num(&row["total"]), d("20"));
    assert_ne!(row["number"], w.c.read("ar_invoices", &inv).await["number"]);
    assert_books_balance(&mut w.c).await;

    assert_eq!(num(&w.c.read("customers", &w.customer.clone()).await["balance"]), d("20"));
    let widget = w.widget.clone();
    w.stock_in(&widget, "7", "1").await;
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("7"));
    // Computed figures can't be sorted or filtered as if they were columns, but the screens still work.
    w.c.get("/api/r/items?sort=on_hand&dir=desc").await;
    w.c.get("/api/r/items?filter.on_hand=7").await;
}

#[tokio::test]
async fn income_statement_can_be_limited_to_a_branch() {
    let st = state().await;
    let mut w = world(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let south = w.c.make("branches", json!({"code":"S","name":"South"})).await;
    for (branch, amount) in [(&north, "100"), (&south, "30")] {
        let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"branch_id":branch,"lines":[{"description":"Work","qty":"1","unit_price":amount}]})).await;
        w.c.act("ar_invoices", &inv, "release", json!({})).await;
    }
    let net = |rows: Vec<serde_json::Value>| num(&rows.iter().find(|r| r["name"] == "Net profit").unwrap()["amount"]);
    assert_eq!(net(w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await), d("130"));
    assert_eq!(net(w.c.report("income_statement", &format!("from=2000-01-01&to=2100-01-01&branch_id={north}")).await), d("100"));
}

fn totp_now(secret_b32: &str) -> String {
    // Decodes the key as an authenticator app would, then asks the library for the current code.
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
async fn two_factor_guards_sign_in_and_cannot_be_replayed() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let email = c.get("/api/me").await["email"].as_str().unwrap().to_string();
    let setup = c.post("/api/auth/2fa/setup", json!({})).await;
    let secret = setup["secret"].as_str().unwrap().to_string();
    assert!(setup["uri"].as_str().unwrap().starts_with("otpauth://totp/Keelson:"));
    let (s, _) = c.call("POST", "/api/auth/2fa/enable", Some(json!({"code":"000000"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.get("/api/me").await["two_factor"], false, "not on until a real code proves the device");
    let used = totp_now(&secret);
    let en = c.post("/api/auth/2fa/enable", json!({"code":used})).await;
    let codes: Vec<String> = en["recovery_codes"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    assert_eq!(codes.len(), 10);

    // The password alone only gets a challenge, which opens nothing.
    let mut l = anon(&st);
    let step1 = l.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    assert_eq!(step1["two_factor"], true);
    assert!(l.cookie.is_none(), "no session yet");
    let (s, _) = l.call("GET", "/api/me", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let ch = step1["challenge"].clone();
    let (s, _) = l.call("POST", "/api/auth/2fa/verify", Some(json!({"challenge":ch,"code":"123456"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // The code that enabled it was already used, so it cannot sign in too: replay is refused.
    let (s, _) = l.call("POST", "/api/auth/2fa/verify", Some(json!({"challenge":ch,"code":used}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a used code cannot be replayed");
    // A recovery code works, once.
    let mut r = anon(&st);
    let c1 = r.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    r.post("/api/auth/2fa/verify", json!({"challenge":c1["challenge"],"code":codes[0]})).await;
    r.get("/api/me").await;
    let mut r2 = anon(&st);
    let c2 = r2.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    let (s, _) = r2.call("POST", "/api/auth/2fa/verify", Some(json!({"challenge":c2["challenge"],"code":codes[0]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "recovery codes work once");
    r2.post("/api/auth/2fa/verify", json!({"challenge":c2["challenge"],"code":codes[1]})).await;

    // Guessing is rate limited across fresh challenges.
    let mut g = anon(&st);
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        let c3 = g.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
        last = g.call("POST", "/api/auth/2fa/verify", Some(json!({"challenge":c3["challenge"],"code":"000000"}))).await.0;
        if last == StatusCode::TOO_MANY_REQUESTS { break; }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_company_can_require_two_factor() {
    let st = state().await;
    let mut admin = company(&st, "GBP").await;
    let (s, v) = admin.call("POST", "/api/admin/company", Some(json!({"require_2fa":true}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "would lock the admin out: {v}");
    let setup = admin.post("/api/auth/2fa/setup", json!({})).await;
    admin.post("/api/auth/2fa/enable", json!({"code":totp_now(setup["secret"].as_str().unwrap())})).await;
    let mut staff = invite_user(&st, &mut admin, "Viewer").await;
    staff.get("/api/r/customers").await;
    admin.post("/api/admin/company", json!({"require_2fa":true})).await;
    let (s, v) = staff.call("GET", "/api/r/customers", None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("two-factor"), "{v}");
    staff.get("/api/me").await;
    let s2 = staff.post("/api/auth/2fa/setup", json!({})).await;
    staff.post("/api/auth/2fa/enable", json!({"code":totp_now(s2["secret"].as_str().unwrap())})).await;
    staff.get("/api/r/customers").await;
}

#[tokio::test]
async fn sign_up_with_email_must_be_confirmed_first() {
    let (st, outbox) = mail_state().await;
    let email = format!("{}@test.example", uuid::Uuid::new_v4());
    let mut c = anon(&st);
    let r = c.post("/api/auth/signup", json!({"name":"N","email":email,"password":"correct-horse-battery","company":"Co"})).await;
    assert_eq!(r["verify_email"], true);
    assert!(c.cookie.is_none(), "no session until confirmed");
    let (s, v) = c.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"correct-horse-battery"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Confirm"), "{v}");
    // A wrong password learns nothing about the state of the account.
    let (_, v2) = c.call("POST", "/api/auth/login", Some(json!({"email":email,"password":"wrong-password-here"}))).await;
    assert!(v2["error"].as_str().unwrap().contains("wrong"), "{v2}");
    let body = outbox.lock().unwrap().last().unwrap().body.clone();
    let token = body.split("/#/verify/").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(body.contains("https://erp.test/#/verify/"));
    c.post("/api/auth/verify-email", json!({"token":token})).await;
    let (s, _) = c.call("POST", "/api/auth/verify-email", Some(json!({"token":token}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "one use");
    c.post("/api/auth/login", json!({"email":email,"password":"correct-horse-battery"})).await;
    c.get("/api/me").await;
    // Asking to resend answers the same whether or not the address exists.
    let a = c.post("/api/auth/resend-verification", json!({"email":email})).await;
    let b = c.post("/api/auth/resend-verification", json!({"email":"nobody@test.example"})).await;
    assert_eq!(a, b);
}

#[tokio::test]
async fn custom_fields_validate_save_export_and_stay_inside_their_company() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    c.make("custom_fields", json!({"resource":"customers","name":"region","label":"Sales region","kind":"enum","options":"North, South","required":true,"show_in_list":true})).await;
    c.make("custom_fields", json!({"resource":"customers","name":"renewal","label":"Renewal date","kind":"date"})).await;
    c.make("custom_fields", json!({"resource":"customers","name":"score","label":"Score","kind":"number"})).await;
    let (s, _) = c.call("POST", "/api/r/custom_fields", Some(json!({"resource":"customers","name":"Bad Name; drop","label":"x"}))).await;
    assert_ne!(s, StatusCode::OK, "names are restricted");
    let meta = c.get("/api/meta").await;
    assert_eq!(meta["custom_fields"].as_array().unwrap().len(), 3);

    let (s, v) = c.call("POST", "/api/r/customers", Some(json!({"code":"A","name":"A"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "required: {v}");
    assert!(v["error"].as_str().unwrap().contains("Sales region"));
    for bad in [json!({"region":"East"}), json!({"region":"North","renewal":"soon"}), json!({"region":"North","score":"lots"}), json!({"region":"North","nope":"x"})] {
        let (s, v) = c.call("POST", "/api/r/customers", Some(json!({"code":"A","name":"A","custom":bad}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {v}");
    }
    let id = c.make("customers", json!({"code":"A","name":"Alpha","custom":{"region":"North","renewal":"2027-01-31","score":"4.5"}})).await;
    let row = c.read("customers", &id).await;
    assert_eq!(row["custom"]["region"], "North");

    // Saving part keeps the rest. Filtering and CSV work both ways.
    c.call("PUT", &format!("/api/r/customers/{id}"), Some(json!({"custom":{"score":"9"}}))).await;
    let row = c.read("customers", &id).await;
    assert_eq!(row["custom"]["score"], "9");
    assert_eq!(row["custom"]["region"], "North");
    assert_eq!(c.get("/api/r/customers?custom.region=North").await["total"], 1);
    assert_eq!(c.get("/api/r/customers?custom.region=South").await["total"], 0);
    assert_eq!(c.get("/api/r/customers?custom.region=x%27%20or%201%3D1--").await["total"], 0);
    let csv = c.get("/api/r/customers/export.csv").await;
    assert!(csv.as_str().unwrap().contains("Sales region"), "{csv}");
    let req = axum::http::Request::builder().method("POST").uri("/api/r/customers/import").header("cookie", c.cookie.clone().unwrap()).header("host", "erp.test").body(axum::body::Body::from("Code,Name,Sales region\nB,Beta,South\n")).unwrap();
    use tower::ServiceExt;
    assert_eq!(c.app.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    assert_eq!(c.get("/api/r/customers?custom.region=South").await["total"], 1);

    // Another company has its own fields and cannot read these.
    let mut other = company(&st, "GBP").await;
    assert!(other.get("/api/meta").await["custom_fields"].as_array().unwrap().is_empty());
    let oid = other.make("customers", json!({"code":"Z","name":"Z"})).await;
    assert_eq!(other.read("customers", &oid).await["custom"], json!({}));
    assert_eq!(other.get("/api/r/customers?custom.region=North").await["total"], 0);
    let n: i64 = sqlx::query_scalar("select count(*) from custom_values").fetch_one(&st.pool).await.unwrap();
    assert_eq!(n, 0, "no company set, nothing visible");
    // Deleting a record takes its values with it.
    c.call("DELETE", &format!("/api/r/customers/{id}"), None).await;
    assert_eq!(c.get("/api/r/customers?custom.region=North").await["total"], 0);
}

#[tokio::test]
async fn report_designer_builds_grouped_reports_within_a_roles_rights() {
    let st = state().await;
    let mut w = world(&st).await;
    let other = w.c.make("customers", json!({"code":"C2","name":"Second"})).await;
    for (party, amount) in [(&w.customer, "100"), (&w.customer, "50"), (&other, "30")] {
        let i = w.c.make("ar_invoices", json!({"party_id":party,"lines":[{"description":"W","qty":"1","unit_price":amount}]})).await;
        w.c.act("ar_invoices", &i, "release", json!({})).await;
    }
    let def = json!({"dataset":"sales_invoices","columns":[{"key":"customer"},{"key":"net_base","agg":"sum"},{"key":"number","agg":"count"}],"sort":"net_base","descending":true});
    let out = w.c.post("/api/designer/run", def.clone()).await;
    let rows = out["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "two customers and a total");
    assert_eq!(rows[2]["c0"], "Total");
    assert_eq!(num(&rows[2]["c1"]), d("180"));
    assert_eq!(rows[0]["c0"], "Customer One");
    assert_eq!(num(&rows[0]["c1"]), d("150"));
    assert_eq!(rows[0]["c2"], 2);
    assert_eq!(out["columns"][1]["label"], "Total net, base currency");

    let filtered = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"number"},{"key":"net_base"}],"filters":[{"key":"net_base","op":"gt","value":"40"},{"key":"customer","op":"contains","value":"one"}]})).await;
    assert_eq!(filtered["rows"].as_array().unwrap().len(), 3, "the 100, the 50 and their total");
    // Bad values are refused plainly, and an attempt at SQL is just a value that matches nothing.
    let (s, _) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","columns":[{"key":"number"}],"filters":[{"key":"net_base","op":"gt","value":"not a number"}]}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let inj = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"number"}],"filters":[{"key":"customer","op":"eq","value":"x' or '1'='1"}]})).await;
    assert_eq!(inj["rows"].as_array().unwrap().len(), 0);

    // Saved and rerun. Only one company's data ever appears.
    let id = w.c.make("custom_reports", json!({"name":"By customer","dataset":"sales_invoices","definition":def})).await;
    assert_eq!(w.c.get(&format!("/api/designer/{id}/run")).await["rows"].as_array().unwrap().len(), 3);
    let csv = w.c.get(&format!("/api/designer/{id}/export.csv")).await;
    assert!(csv.as_str().unwrap().contains("Customer One"), "{csv}");
    assert!(w.c.get("/api/meta").await["custom_reports"].as_array().unwrap().iter().any(|r| r["name"] == "By customer"));
    let (s, _) = w.c.call("POST", "/api/r/custom_reports", Some(json!({"name":"Broken","dataset":"x","definition":{"dataset":"users","columns":[{"key":"email"}]}}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let mut b = world(&st).await;
    let (s, _) = b.c.call("GET", &format!("/api/designer/{id}/run"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(b.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"number"}]})).await["rows"].as_array().unwrap().is_empty());

    // Someone without ledger rights cannot get at it through the designer, or through a saved report.
    let gl_report = w.c.make("custom_reports", json!({"name":"Ledger","dataset":"ledger","definition":{"dataset":"ledger","columns":[{"key":"account"},{"key":"net","agg":"sum"}]}})).await;
    let mut sales = invite_user(&st, &mut w.c, "Sales").await;
    let sets = sales.get("/api/designer/datasets").await;
    assert!(sets["rows"].as_array().unwrap().iter().all(|s| s["key"] != "ledger"), "not offered");
    let (s, _) = sales.call("POST", "/api/designer/run", Some(json!({"dataset":"ledger","columns":[{"key":"account"}]}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = sales.call("GET", &format!("/api/designer/{gl_report}/run"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a saved report does not widen anyone's rights");
    let (s, _) = sales.call("POST", "/api/r/custom_reports", Some(json!({"name":"Mine","dataset":"sales_orders","definition":{"dataset":"sales_orders","columns":[{"key":"number"}]}}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only some roles may save");
}
