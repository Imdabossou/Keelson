use crate::support::*;
use axum::http::StatusCode;
use keelson::AppState;
use serde_json::json;
use std::sync::Arc;

async fn with_role(st: &AppState, w: &mut World, name: &str, perms: Vec<&str>) -> Client {
    let role = w.c.make("roles", json!({"name":name,"perms":perms})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":name,"password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn a_field_can_be_hidden_or_read_only_for_a_role_on_every_route() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut t = with_role(&st, &mut w, "Limited", vec!["ar.*", "reports.read", "field:customers.credit_limit=none", "field:customers.name=view"]).await;
    let c = w.c.make("customers", json!({"code":"S1","name":"Secret Ltd","credit_limit":"7777"})).await;

    // Reading it, one at a time or in a list or a file.
    let one = t.get(&format!("/api/r/customers/{c}")).await;
    assert!(one.get("credit_limit").is_none(), "{one}");
    assert_eq!(one["name"], "Secret Ltd", "a read-only field is still read");
    let list = t.get("/api/r/customers?limit=100").await;
    assert!(!list.to_string().contains("7777"), "{list}");
    let csv = t.get("/api/r/customers/export.csv").await;
    assert!(!csv.to_string().contains("7777") && !csv.to_string().contains("Credit limit"), "{csv}");
    // Nor can it be worked out by filtering or sorting on it.
    let stored = w.c.get(&format!("/api/r/customers/{c}")).await["credit_limit"].to_string().replace('"', "");
    assert_eq!(w.c.get(&format!("/api/r/customers?filter.credit_limit={stored}")).await["total"], json!(1), "the filter works for those who may see it");
    assert_eq!(w.c.get("/api/r/customers?filter.credit_limit=99").await["total"], json!(0));
    let everyone = t.get("/api/r/customers?limit=100").await["total"].clone();
    assert_eq!(t.get(&format!("/api/r/customers?filter.credit_limit={stored}")).await["total"], everyone, "and is ignored for those who may not");
    assert_eq!(t.get("/api/r/customers?filter.credit_limit=99").await["total"], everyone);
    // Nor by searching for it, where the screen searches that field.
    w.c.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"email":"hush@secret.example"}))).await;
    let mut hides_mail = with_role(&st, &mut w, "No mail", vec!["ar.*", "field:customers.email=none"]).await;
    assert_eq!(hides_mail.get("/api/r/customers?q=hush@secret").await["total"], json!(0));
    assert_eq!(t.get("/api/r/customers?q=hush@secret").await["total"], json!(1));
    assert_eq!(hides_mail.get("/api/r/customers?q=Secret%20Ltd").await["total"], json!(1), "the rest still search");
    let (_, _, file) = crate::external::get_bytes(&hides_mail, "/api/r/customers/export.csv?q=hush@secret").await;
    assert!(!String::from_utf8_lossy(&file).contains("Secret Ltd"));
    w.c.make("customers", json!({"code":"A0","name":"Zero","credit_limit":"1"})).await;
    let by_code = t.get("/api/r/customers?sort=code&limit=100").await;
    let by_secret = t.get("/api/r/customers?sort=credit_limit&dir=desc&limit=100").await;
    let order = |v: &serde_json::Value| v["rows"].as_array().unwrap().iter().map(|r| r["code"].clone()).collect::<Vec<_>>();
    let default_order = t.get("/api/r/customers?limit=100").await;
    assert_eq!(order(&by_secret), order(&default_order), "sorting on it is ignored");
    assert_ne!(order(&by_code).first(), None);
    // Nor reported on.
    let sets = t.get("/api/designer/datasets").await;
    let customers = sets["rows"].as_array().unwrap().iter().find(|d| d["key"] == "screen:customers").unwrap();
    assert!(!customers["columns"].to_string().contains("credit_limit"));
    for def in [
        json!({"dataset":"screen:customers","columns":[{"key":"credit_limit"}]}),
        json!({"dataset":"screen:customers","columns":[{"key":"code"}],"filters":[{"key":"credit_limit","op":"gt","value":"7000"}]}),
        json!({"dataset":"screen:customers","columns":[{"key":"credit_limit"}],"sort":"credit_limit"}),
        json!({"dataset":"screen:customers","columns":[],"pivot":{"row":"code","column":"name","value":"credit_limit"}}),
    ] {
        assert_eq!(t.call("POST", "/api/designer/run", Some(def.clone())).await.0, StatusCode::FORBIDDEN, "{def}");
    }
    // And the screen tells the browser, so the form leaves it out.
    assert_eq!(t.get("/api/meta").await["field_rules"], json!({"customers.credit_limit":"none","customers.name":"view"}));

    // Writing: what is sent is ignored, and the rest of the change goes through. The value is still there.
    let (s, _) = t.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"name":"Changed","credit_limit":"1","email":"new@example.com"}))).await;
    assert_eq!(s, StatusCode::OK);
    let after = w.c.get(&format!("/api/r/customers/{c}")).await;
    assert_eq!(after["name"], "Secret Ltd");
    assert_eq!(num(&after["credit_limit"]), d("7777"));
    assert_eq!(after["email"], "new@example.com");
    // The administrator's own view is untouched.
    assert!(w.c.get("/api/r/customers?limit=100").await.to_string().contains("7777"));
    assert_eq!(w.c.get("/api/meta").await["field_rules"], json!({}));
}

fn proxied(st: &AppState) -> AppState {
    let mut cfg = (*st.cfg).clone();
    cfg.trust_proxy = true;
    let mut st = st.clone();
    st.cfg = Arc::new(cfg);
    st
}

#[tokio::test]
async fn a_company_can_limit_where_its_staff_work_from_and_cannot_lock_itself_out() {
    let plain = state().await;
    let st = proxied(&plain);
    let mut w = world(&st).await;
    w.c.forwarded = Some("203.0.113.7".into());
    // Refused: bad ranges, and any list that leaves out the person saving it.
    for ranges in [json!(["nonsense"]), json!(["10.0.0.0/33"]), json!(["198.51.100.0/24"])] {
        assert_eq!(w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":ranges}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{ranges}");
    }
    let mut staff = with_role(&st, &mut w, "Staff", vec!["ar.*"]).await;
    staff.forwarded = Some("198.51.100.20".into());
    let token = w.c.post("/api/admin/tokens", json!({"name":"box"})).await;
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK, "no limit yet");

    assert_eq!(w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":["203.0.113.0/24"]}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/system/allowed-addresses").await["you"], "203.0.113.7");
    assert_eq!(w.c.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN, "off site");
    staff.forwarded = None;
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN, "an address it cannot read does not pass");
    staff.forwarded = Some("203.0.113.99".into());
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK, "on site");

    // An API token is held to the same limit.
    let mut bot = anon(&st);
    bot.bearer = Some(token["token"].as_str().unwrap().to_string());
    bot.forwarded = Some("198.51.100.20".into());
    assert_eq!(bot.call("GET", "/api/r/customers", None).await.0, StatusCode::FORBIDDEN);
    bot.forwarded = Some("203.0.113.5".into());
    assert_eq!(bot.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);

    // Another company is untouched, and so is its own list.
    let mut other = world(&st).await;
    other.c.forwarded = Some("192.0.2.1".into());
    assert_eq!(other.c.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    // Taking the limit off lets everyone back.
    w.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":[]}))).await;
    staff.forwarded = Some("198.51.100.20".into());
    assert_eq!(staff.call("GET", "/api/r/customers", None).await.0, StatusCode::OK);
    // Only administrators can change it.
    assert_eq!(staff.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":[]}))).await.0, StatusCode::FORBIDDEN);
    // With no proxy to read addresses from, a limit cannot be set at all.
    let mut bare = world(&plain).await;
    let (s, v) = bare.c.call("PUT", "/api/system/allowed-addresses", Some(json!({"ranges":["203.0.113.0/24"]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

#[tokio::test]
async fn someone_limited_to_a_branch_sees_only_its_documents_however_they_ask() {
    let st = state().await;
    let mut w = world(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let south = w.c.make("branches", json!({"code":"S","name":"South"})).await;
    let mut t = with_role(&st, &mut w, "Branch clerk", vec!["ar.*", "sales.*", "gl.read", "reports.read"]).await;
    let member = w.c.get("/api/r/memberships?limit=100").await["rows"].as_array().unwrap().iter().find(|m| m["user_id__label"].as_str().unwrap().contains("@t.example")).unwrap()["id"].as_str().unwrap().to_string();

    let invoice = |branch: Option<&String>, price: &str| json!({"party_id":w.customer,"date":"2026-03-10","branch_id":branch,"lines":[{"description":"X","qty":"1","unit_price":price,"account_id":null}]});
    let (a, b, c) = (invoice(Some(&north), "100"), invoice(Some(&south), "30"), invoice(None, "7"));
    let mine = w.c.make("ar_invoices", a).await;
    let theirs = w.c.make("ar_invoices", b).await;
    let shared = w.c.make("ar_invoices", c).await;
    for id in [&mine, &theirs, &shared] {
        w.c.act("ar_invoices", id, "release", json!({})).await;
    }
    // Until limited they see all three.
    assert_eq!(t.get("/api/r/ar_invoices?limit=100").await["total"], json!(3));
    assert_eq!(t.call("GET", "/api/reports/trial_balance", None).await.0, StatusCode::OK);

    let picker = w.c.get("/api/r/memberships/lookup").await;
    assert!(picker.to_string().contains("@t.example"), "users are named in the picker: {picker}");
    w.c.make("branch_access", json!({"membership_id":member,"branch_id":north})).await;

    // Lists, single records, actions, files and reports.
    let list = t.get("/api/r/ar_invoices?limit=100").await;
    assert_eq!(list["total"], json!(2), "their branch and the whole company's: {list}");
    assert_eq!(t.call("GET", &format!("/api/r/ar_invoices/{theirs}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(t.call("GET", &format!("/api/r/ar_invoices/{mine}"), None).await.0, StatusCode::OK);
    assert_eq!(t.act_raw("ar_invoices", &theirs, "void", json!({})).await.0, StatusCode::NOT_FOUND);
    assert_eq!(t.call("PUT", &format!("/api/r/ar_invoices/{theirs}"), Some(json!({"reference":"x"}))).await.0, StatusCode::NOT_FOUND);
    let sales = t.get("/api/reports/sales_by_customer?from=2026-01-01&to=2026-12-31").await;
    assert_eq!(num(&sales["rows"][0]["net"]), d("107"), "{sales}");
    let built = t.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"net_base","agg":"sum"}]})).await;
    assert_eq!(num(&built["rows"][0]["c0"]), d("107"));
    let csv = t.get("/api/r/ar_invoices/export.csv").await.to_string();
    assert_eq!(csv.matches("INV-").count(), 2, "{csv}");

    // New documents: their branch by default, never another or none.
    let new = t.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"1"}]})).await;
    assert_eq!(w.c.get(&format!("/api/r/ar_invoices/{new}")).await["branch_id"], json!(north));
    assert_eq!(t.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":w.customer,"branch_id":south,"lines":[{"description":"X","qty":"1","unit_price":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(t.call("PUT", &format!("/api/r/ar_invoices/{new}"), Some(json!({"branch_id":south}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(t.call("PUT", &format!("/api/r/ar_invoices/{new}"), Some(json!({"branch_id":null}))).await.0, StatusCode::OK, "blank means their own, not the whole company");
    assert_eq!(w.c.get(&format!("/api/r/ar_invoices/{new}")).await["branch_id"], json!(north));

    // The ledger is the whole company, so it is shut, but for an income statement cut to their branch.
    assert_eq!(t.call("GET", "/api/reports/trial_balance", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.call("GET", "/api/reports/balance_sheet", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.call("GET", "/api/r/journals", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.call("POST", "/api/designer/run", Some(json!({"dataset":"ledger","columns":[{"key":"account"}]}))).await.0, StatusCode::FORBIDDEN);
    let income = t.get("/api/reports/income_statement?from=2026-01-01&to=2026-12-31").await.to_string();
    assert!(income.contains("100") && !income.contains("130") && !income.contains("137"), "{income}");
    assert_eq!(t.call("GET", &format!("/api/reports/income_statement?branch_id={south}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.call("GET", &format!("/api/reports/income_statement/export.csv?branch_id={south}"), None).await.0, StatusCode::FORBIDDEN);

    // With two branches, they have to say which.
    w.c.make("branch_access", json!({"membership_id":member,"branch_id":south})).await;
    assert_eq!(t.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"1"}]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(t.call("GET", "/api/reports/income_statement", None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(t.get("/api/r/ar_invoices?limit=100").await["total"], json!(4));
    // The administrator sees everything throughout.
    assert_eq!(w.c.get("/api/r/ar_invoices?limit=100").await["total"], json!(4));
}

#[tokio::test]
async fn a_credit_limit_counts_what_other_branches_are_owed() {
    let st = state().await;
    let mut w = world(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let south = w.c.make("branches", json!({"code":"S","name":"South"})).await;
    let mut t = with_role(&st, &mut w, "Branch sales", vec!["ar.*", "sales.*"]).await;
    let member = w.c.get("/api/r/memberships?limit=100").await["rows"].as_array().unwrap().iter().find(|m| m["user_id__label"].as_str().unwrap().contains("@t.example")).unwrap()["id"].as_str().unwrap().to_string();
    w.c.make("branch_access", json!({"membership_id":member,"branch_id":north})).await;
    let customer = w.c.make("customers", json!({"code":"LIM","name":"Limited","credit_limit":"100"})).await;
    let elsewhere = w.c.make("ar_invoices", json!({"party_id":customer,"branch_id":south,"lines":[{"description":"X","qty":"1","unit_price":"90"}]})).await;
    w.c.act("ar_invoices", &elsewhere, "release", json!({})).await;
    let order = t.make("sales_orders", json!({"party_id":customer,"lines":[{"item_id":w.service,"qty":"1","unit_price":"20"}]})).await;
    let (s, v) = t.act_raw("sales_orders", &order, "confirm", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "90 owed in the south and 20 more is over 100: {v}");
    // The limit goes back on straight after: they still can't see the invoice.
    assert_eq!(t.call("GET", &format!("/api/r/ar_invoices/{elsewhere}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn hiding_an_area_tidies_the_menu_and_changes_nothing_else() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut other = world(&st).await;
    assert_eq!(w.c.get("/api/meta").await["hidden_modules"], json!([]), "everything shows by default");
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    w.c.post("/api/admin/company", json!({"hidden_modules":["ar","payroll"]})).await;
    let meta = w.c.get("/api/meta").await;
    assert_eq!(meta["hidden_modules"], json!(["ar","payroll"]));
    // The screens are still described, as other screens need them, and they still work with their records.
    assert!(meta["resources"].as_array().unwrap().iter().any(|r| r["name"] == "customers"));
    assert_eq!(w.c.call("GET", &format!("/api/r/ar_invoices/{inv}"), None).await.0, StatusCode::OK);
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    // Only for this company, and only an administrator can do it.
    assert_eq!(other.c.get("/api/meta").await["hidden_modules"], json!([]));
    let mut t = with_role(&st, &mut w, "Clerk", vec!["ar.*"]).await;
    assert_eq!(t.call("POST", "/api/admin/company", Some(json!({"hidden_modules":[]}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(t.get("/api/meta").await["hidden_modules"], json!(["ar","payroll"]), "and it applies to everyone there");
    // Administration can't go, or nobody could undo it, and nonsense is refused.
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"hidden_modules":["admin"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"hidden_modules":["nonsense"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.get("/api/meta").await["hidden_modules"], json!(["ar","payroll"]));
    w.c.post("/api/admin/company", json!({"hidden_modules":[]})).await;
    assert_eq!(w.c.get("/api/meta").await["hidden_modules"], json!([]));
    // Setting something else leaves it alone.
    w.c.post("/api/admin/company", json!({"hidden_modules":["crm"]})).await;
    w.c.post("/api/admin/company", json!({"require_2fa":false})).await;
    assert_eq!(w.c.get("/api/meta").await["hidden_modules"], json!(["crm"]));
}

#[tokio::test]
async fn lists_narrow_by_date_and_nonsense_dates_are_ignored() {
    let st = state().await;
    let mut w = world(&st).await;
    for date in ["2026-01-10", "2026-02-10", "2026-03-10"] {
        w.c.make("ar_invoices", json!({"party_id":w.customer,"date":date,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    }
    let total = |v: serde_json::Value| v["total"].as_i64().unwrap();
    assert_eq!(total(w.c.get("/api/r/ar_invoices?from.date=2026-02-01").await), 2);
    assert_eq!(total(w.c.get("/api/r/ar_invoices?to.date=2026-02-10").await), 2, "the end date counts");
    assert_eq!(total(w.c.get("/api/r/ar_invoices?from.date=2026-02-01&to.date=2026-02-28").await), 1);
    assert_eq!(total(w.c.get("/api/r/ar_invoices?from.date=x'%20or%201=1--").await), 3, "ignored, not an error or a hole");
    assert_eq!(total(w.c.get("/api/r/ar_invoices?from.nonsense=2026-01-01").await), 3);
    assert_eq!(total(w.c.get("/api/r/ar_invoices?from.number=2026-01-01").await), 3, "only date columns");
    let csv = w.c.get("/api/r/ar_invoices/export.csv?from.date=2026-03-01").await.to_string();
    assert_eq!(csv.matches("INV-").count(), 1, "a file follows the filter: {csv}");
}

#[tokio::test]
async fn a_record_shows_what_is_connected_to_it_within_what_you_may_see() {
    let st = state().await;
    let mut w = world(&st).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1","unit_price":"100"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let inv = w.c.act("sales_orders", &so, "create_invoice", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let total = w.c.get(&format!("/api/r/ar_invoices/{inv}")).await["total"].clone();
    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":total,"lines":[{"invoice_id":inv,"amount":total,"discount":0}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    let group = |v: &serde_json::Value, res: &str| v["groups"].as_array().unwrap().iter().find(|g| g["res"] == res).cloned();
    // Order to invoice, invoice to payment and back, and the customer sees all of it.
    let r = w.c.get(&format!("/api/r/sales_orders/{so}/related")).await;
    assert_eq!(group(&r, "ar_invoices").expect("the invoice")["rows"][0]["id"], json!(inv), "{r}");
    let r = w.c.get(&format!("/api/r/ar_invoices/{inv}/related")).await;
    assert_eq!(group(&r, "ar_payments").expect("the payment")["rows"][0]["id"], json!(pay), "{r}");
    let r = w.c.get(&format!("/api/r/ar_payments/{pay}/related")).await;
    assert_eq!(group(&r, "ar_invoices").expect("the invoice")["rows"][0]["id"], json!(inv));
    let r = w.c.get(&format!("/api/r/customers/{}/related", w.customer)).await;
    assert_eq!(group(&r, "sales_orders").expect("orders")["total"], json!(1), "{r}");
    assert_eq!(group(&r, "ar_invoices").expect("invoices")["total"], json!(1));
    // A role sees only the groups it could open, and another company's record is not there at all.
    let mut t = with_role(&st, &mut w, "Sales only", vec!["sales.*"]).await;
    let r = t.get(&format!("/api/r/sales_orders/{so}/related")).await;
    assert!(group(&r, "ar_invoices").is_none(), "{r}");
    assert_eq!(t.call("GET", &format!("/api/r/ar_invoices/{inv}/related"), None).await.0, StatusCode::FORBIDDEN);
    let mut books = with_role(&st, &mut w, "Books only", vec!["ar.*"]).await;
    let r = books.get(&format!("/api/r/customers/{}/related", w.customer)).await;
    assert!(group(&r, "ar_invoices").is_some(), "{r}");
    assert!(group(&r, "sales_orders").is_none(), "orders are not theirs to see: {r}");
    let mut other = world(&st).await;
    assert_eq!(other.c.call("GET", &format!("/api/r/sales_orders/{so}/related"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn one_box_finds_records_but_only_those_you_may_see() {
    let st = state().await;
    let mut w = world(&st).await;
    let found = |v: &serde_json::Value, res: &str| v["rows"].as_array().unwrap().iter().filter(|r| r["res"] == res).count();
    w.c.make("customers", json!({"code":"ZZZ1","name":"Zebra Holdings","email":"hush@zebra.example"})).await;
    let v = w.c.make("vendors", json!({"code":"ZZZ2","name":"Zebra Supplies"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"X","qty":"1","unit_price":"5"}]})).await;
    let number = w.c.get(&format!("/api/r/ar_invoices/{inv}")).await["number"].as_str().unwrap().to_string();
    let r = w.c.get("/api/search?q=zebra").await;
    assert_eq!(found(&r, "customers"), 1, "{r}");
    assert_eq!(found(&r, "vendors"), 1, "and vendors are not mixed up with customers");
    let r = w.c.get(&format!("/api/search?q={number}")).await;
    assert_eq!(r["rows"][0]["id"], json!(inv), "{r}");
    assert_eq!(w.c.get("/api/search?q=z").await["rows"], json!([]), "too short to mean anything");
    assert_eq!(w.c.get("/api/search?q=%25%25").await["rows"], json!([]), "a wildcard is just text");
    let _ = v;
    // Rights, field rules, and other companies.
    let mut t = with_role(&st, &mut w, "Sales finder", vec!["ar.read", "field:customers.email=none"]).await;
    let r = t.get("/api/search?q=zebra").await;
    assert_eq!(found(&r, "customers"), 1);
    assert_eq!(found(&r, "vendors"), 0, "no payables right: {r}");
    assert_eq!(t.get("/api/search?q=hush@zebra").await["rows"], json!([]), "a hidden field can't be searched");
    let mut other = world(&st).await;
    assert_eq!(other.c.get("/api/search?q=zebra").await["rows"], json!([]));
}

#[tokio::test]
async fn balances_come_across_from_the_old_system_and_prove_they_agree() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    c.make("customers", json!({"code":"C1","name":"Owes us","discount_percent":"10"})).await;
    c.make("vendors", json!({"code":"V1","name":"We owe"})).await;
    c.make("warehouses", json!({"code":"WH","name":"Shed"})).await;
    c.make("items", json!({"sku":"S1","name":"Stuff","type":"stock"})).await;
    let tax = c.get("/api/r/tax_codes?limit=1").await["rows"][0]["id"].clone();
    let owes = c.lookup_id("customers", "C1").await;
    c.call("PUT", &format!("/api/r/customers/{owes}"), Some(json!({"tax_code_id":tax}))).await;
    let date = chrono::Local::now().date_naive();
    let url = |k: &str| format!("/api/opening/{k}?date={date}");
    // Mistakes say which row, and load nothing at all.
    let (s, v) = c.call_text("POST", &url("customers"), "customer,reference,due_date,amount\nC1,OLD-1,2026-01-31,300\nNOPE,OLD-2,2026-01-31,10\n").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("Row 3") , "{v}");
    assert_eq!(c.get("/api/r/ar_invoices").await["total"], json!(0), "the good row did not stay");
    let (s, v) = c.call_text("POST", &url("ledger"), "account,debit,credit\n1100,5,\n").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "receivables come from the customers file: {v}");
    // Everything, as worked by hand. Bank 5,000, owed 300 less a 50 credit, stock 10 at 7, owing 200, so capital is 5,120.
    let (s, v) = c.call_text("POST", &url("customers"), "customer,reference,due_date,amount\nC1,OLD-1,2026-01-31,300\nC1,OLD-CR,,-50\n").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(c.call_text("POST", &url("vendors"), "vendor,reference,due_date,amount\nV1,B-1,2026-02-28,200\n").await.0, StatusCode::OK);
    assert_eq!(c.call_text("POST", &url("stock"), "sku,warehouse,qty,unit_cost\nS1,WH,10,7\n").await.0, StatusCode::OK);
    assert_ne!(num(&c.get("/api/opening/status").await["difference"]), d("0"), "not agreed yet");
    assert_eq!(c.call_text("POST", &url("ledger"), "account,debit,credit\n1000,5000,\n3000,,5120\n").await.0, StatusCode::OK);
    assert_eq!(num(&c.get("/api/opening/status").await["difference"]), d("0"), "the old books and the new agree");
    let tb = c.get("/api/reports/trial_balance").await;
    let bal = |code: &str| tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or(d("0"));
    assert_eq!(bal("1000"), d("5000"));
    assert_eq!(bal("1100"), d("250"));
    assert_eq!(bal("1200"), d("70"));
    assert_eq!(bal("2000"), d("-200"));
    assert_eq!(bal("3000"), d("-5120"));
    assert_eq!(bal("3900"), d("0"));
    assert_books_balance(&mut c).await;
    // No tax, no customer discount and no sales in the year, and the invoice keeps its reference and real due date.
    let rows = c.get("/api/r/ar_invoices?filter.reference=OLD-1").await;
    let inv = c.get(&format!("/api/r/ar_invoices/{}", rows["rows"][0]["id"].as_str().unwrap())).await;
    assert_eq!(num(&inv["total"]), d("300"), "{inv}");
    assert_eq!(num(&inv["tax_total"]), d("0"));
    assert_eq!(inv["due_date"], "2026-01-31");
    let (from, to) = (date, date);
    let ret = c.make("tax_returns", json!({"from_date":from,"to_date":to})).await;
    c.act("tax_returns", &ret, "calculate", json!({})).await;
    let filed = c.get(&format!("/api/r/tax_returns/{ret}")).await;
    assert_eq!(num(&filed["box6"]), d("0"), "not sales on any tax return: {filed}");
    assert_eq!(num(&filed["box7"]), d("0"), "nor purchases");
    let income = c.get(&format!("/api/reports/income_statement?from={from}&to={to}")).await;
    assert!(!income.to_string().contains("300"), "{income}");
    // Overdue in the aging straight away, and it can be paid like any invoice.
    let aging = c.report("ar_aging", &format!("as_of={date}")).await;
    assert_eq!(num(&aging.last().unwrap()["total"]), d("250"));
    // Not twice.
    assert_eq!(c.call_text("POST", &url("customers"), "customer,reference,due_date,amount\nC1,OLD-1,2026-01-31,300\n").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.call_text("POST", &url("ledger"), "account,debit,credit\n1000,1,\n").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.get("/api/opening/status").await["batches"].as_array().unwrap().len(), 4);
    assert_eq!(c.call_text("POST", "/api/opening/nonsense?date=2026-01-01", "a\n").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_new_company_is_shown_what_to_do_first_until_it_is_done_or_hidden() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let g = c.get("/api/getting-started").await;
    assert_eq!(g["show"], true);
    let step = |g: &serde_json::Value, k: &str| g["steps"].as_array().unwrap().iter().find(|s| s["key"] == k).unwrap()["done"].clone();
    assert_eq!(step(&g, "customers"), false);
    c.make("customers", json!({"code":"C1","name":"First"})).await;
    assert_eq!(step(&c.get("/api/getting-started").await, "customers"), true);
    c.post("/api/getting-started/dismiss", json!({})).await;
    assert_eq!(c.get("/api/getting-started").await["show"], false);
    let mut w = world(&st).await;
    let mut t = with_role(&st, &mut w, "Clerk", vec!["ar.read"]).await;
    assert_eq!(t.get("/api/getting-started").await["show"], false, "only for administrators");
    assert_eq!(t.call("POST", "/api/getting-started/dismiss", Some(json!({}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_currency_left_to_default_is_the_companys_own() {
    let st = state().await;
    let mut w = world(&st).await;
    // The word "base" must never reach the browser's form or the database as a currency.
    let ret = w.c.make("customer_returns", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.service,"qty":"1","unit_price":"1"}]})).await;
    assert_eq!(w.c.get(&format!("/api/r/customer_returns/{ret}")).await["currency"], "GBP");
}

#[tokio::test]
async fn a_new_company_has_a_usual_tax_and_stock_orders_ask_for_a_warehouse_while_they_can() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let meta = c.get("/api/meta").await;
    let std = c.get("/api/r/tax_codes?filter.code=STD").await["rows"][0]["id"].clone();
    assert_eq!(meta["default_tax_code"], std, "standard rate to begin with");
    let zero = c.get("/api/r/tax_codes?filter.code=ZERO").await["rows"][0]["id"].clone();
    c.post("/api/admin/company", json!({"default_tax_code_id":zero})).await;
    assert_eq!(c.get("/api/meta").await["default_tax_code"], zero);
    assert_eq!(c.call("POST", "/api/admin/company", Some(json!({"default_tax_code_id":uuid::Uuid::new_v4()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Nothing fills the tax in on the server: a form shows it, and whoever saves it chooses.
    let item = c.make("items", json!({"sku":"X1","name":"X","type":"stock","sale_price":"10"})).await;
    assert!(c.get(&format!("/api/r/items/{item}")).await["tax_code_id"].is_null());

    let v = c.make("vendors", json!({"code":"V1","name":"V"})).await;
    let cust = c.make("customers", json!({"code":"C1","name":"C"})).await;
    // One warehouse: nothing to ask.
    let po = c.make("purchase_orders", json!({"party_id":v,"lines":[{"item_id":item,"qty":"1","unit_price":"1"}]})).await;
    assert!(!c.get(&format!("/api/r/purchase_orders/{po}")).await["warehouse_id"].is_null());
    // Two: it has to be chosen, and it says so at approval, not at the door.
    c.make("warehouses", json!({"code":"W2","name":"Second"})).await;
    let po = c.make("purchase_orders", json!({"party_id":v,"lines":[{"item_id":item,"qty":"1","unit_price":"1"}]})).await;
    let (s, m) = c.act_raw("purchase_orders", &po, "approve", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("Deliver to"), "{m}");
    let so = c.make("sales_orders", json!({"party_id":cust,"lines":[{"item_id":item,"qty":"1"}]})).await;
    assert_eq!(c.act_raw("sales_orders", &so, "confirm", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // A service needs none.
    let svc = c.make("items", json!({"sku":"S1","name":"S","type":"service","sale_price":"10"})).await;
    let so = c.make("sales_orders", json!({"party_id":cust,"lines":[{"item_id":svc,"qty":"1"}]})).await;
    c.act("sales_orders", &so, "confirm", json!({})).await;
}

#[tokio::test]
async fn a_field_rule_reaches_lines_and_saving_does_not_wipe_what_was_hidden() {
    let st = state().await;
    let mut w = world(&st).await;
    let mut t = with_role(&st, &mut w, "No prices", vec!["sales.*", "field:sales_orders.unit_price=none", "field:sales_orders.description=view"]).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"description":"Original","qty":"2","unit_price":"33.50"}]})).await;
    let row = t.get(&format!("/api/r/sales_orders/{so}")).await;
    assert!(row["lines"][0].get("unit_price").is_none(), "{row}");
    assert_eq!(row["lines"][0]["description"], "Original");
    // They change the quantity and try the rest, and send back what they were given.
    let mut lines = row["lines"].clone();
    lines[0]["qty"] = json!("3");
    lines[0]["description"] = json!("Changed");
    lines[0]["unit_price"] = json!("1");
    assert_eq!(t.call("PUT", &format!("/api/r/sales_orders/{so}"), Some(json!({"lines":lines}))).await.0, StatusCode::OK);
    let after = w.c.get(&format!("/api/r/sales_orders/{so}")).await;
    assert_eq!(num(&after["lines"][0]["qty"]), d("3"), "the change that was allowed");
    assert_eq!(num(&after["lines"][0]["unit_price"]), d("33.50"), "a hidden price survives");
    assert_eq!(after["lines"][0]["description"], "Original", "a read-only one too");
    // A reference on a line takes its name with it.
    let tax = w.c.get("/api/r/tax_codes?limit=1").await["rows"][0]["id"].clone();
    let taxed = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1","unit_price":"1","tax_code_id":tax}]})).await;
    let mut h = with_role(&st, &mut w, "No tax shown", vec!["sales.*", "field:sales_orders.tax_code_id=none"]).await;
    let row = h.get(&format!("/api/r/sales_orders/{taxed}")).await;
    assert!(row["lines"][0].get("tax_code_id").is_none() && row["lines"][0].get("tax_code_id__label").is_none(), "{row}");
    assert_eq!(num(&after["subtotal"]), d("100.50"));
}

#[tokio::test]
async fn branch_limits_follow_warehouses_bank_accounts_and_projects() {
    let st = state().await;
    let mut w = world(&st).await;
    let north = w.c.make("branches", json!({"code":"N","name":"North"})).await;
    let south = w.c.make("branches", json!({"code":"S","name":"South"})).await;
    let shed_n = w.c.make("warehouses", json!({"code":"WN","name":"North shed","branch_id":north})).await;
    let shed_s = w.c.make("warehouses", json!({"code":"WS","name":"South shed","branch_id":south})).await;
    let gl = w.c.lookup_id("accounts", "1010").await;
    let bank_n = w.c.make("bank_accounts", json!({"code":"BN","name":"North bank","account_id":gl,"currency":"GBP","branch_id":north})).await;
    let bank_s = w.c.make("bank_accounts", json!({"code":"BS","name":"South bank","account_id":gl,"currency":"GBP","branch_id":south})).await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let item = w.c.make("items", json!({"sku":"BR","name":"Branch item","type":"stock"})).await;
    let doc = |wh: &String| json!({"type":"receipt","warehouse_id":wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":"2","unit_cost":"3"}]});
    let (dn, ds) = (doc(&shed_n), doc(&shed_s));
    let in_n = w.c.make("stock_docs", dn).await;
    let in_s = w.c.make("stock_docs", ds).await;
    w.c.act("stock_docs", &in_n, "release", json!({})).await;
    w.c.act("stock_docs", &in_s, "release", json!({})).await;
    let pay = |bank: &String| json!({"party_id":w.customer,"bank_account_id":bank,"amount":"5"});
    let (pn, ps) = (pay(&bank_n), pay(&bank_s));
    let pay_n = w.c.make("ar_payments", pn).await;
    let pay_s = w.c.make("ar_payments", ps).await;
    let pr_n = w.c.make("projects", json!({"code":"PN","name":"North job","branch_id":north,"customer_id":w.customer})).await;
    let pr_s = w.c.make("projects", json!({"code":"PS","name":"South job","branch_id":south,"customer_id":w.customer})).await;

    let mut t = with_role(&st, &mut w, "North clerk", vec!["ar.*", "inventory.*", "projects.read", "cash.read"]).await;
    let member = w.c.get("/api/r/memberships?limit=100").await["rows"].as_array().unwrap().iter().find(|m| m["user_id__label"].as_str().unwrap().contains("@t.example")).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(t.call("GET", &format!("/api/r/stock_docs/{in_s}"), None).await.0, StatusCode::OK, "before the limit");
    w.c.make("branch_access", json!({"membership_id":member,"branch_id":north})).await;

    for (res, mine, theirs) in [("stock_docs", &in_n, &in_s), ("warehouses", &shed_n, &shed_s), ("bank_accounts", &bank_n, &bank_s), ("ar_payments", &pay_n, &pay_s), ("projects", &pr_n, &pr_s)] {
        assert_eq!(t.call("GET", &format!("/api/r/{res}/{mine}"), None).await.0, StatusCode::OK, "{res}");
        assert_eq!(t.call("GET", &format!("/api/r/{res}/{theirs}"), None).await.0, StatusCode::NOT_FOUND, "{res}");
    }
    assert!(!t.get("/api/r/warehouses/lookup").await.to_string().contains("South shed"), "not offered in pickers");
    // The world's own warehouse has no branch, so it stays open, and a stock report shows only what they can see.
    let stock = t.get("/api/reports/stock_valuation").await.to_string();
    assert!(stock.contains("WN") && !stock.contains("WS"), "{stock}");
    assert_eq!(t.call("GET", "/api/reports/cash_forecast", None).await.0, StatusCode::FORBIDDEN, "it adds up accounts they can't see");
    // Everyone else is unaffected, and the books still agree.
    assert_eq!(w.c.call("GET", &format!("/api/r/stock_docs/{in_s}"), None).await.0, StatusCode::OK);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_financial_year_splits_the_balance_sheet_and_closes_as_one() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/admin/company", json!({"year_start_month":4})).await;
    assert_eq!(w.c.call("POST", "/api/admin/company", Some(json!({"year_start_month":13}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Last year's sale is in March 2026, this year's in May, for a year that starts in April.
    let sell = |date: &str, price: &str, w: &World| json!({"party_id":w.customer,"date":date,"lines":[{"description":"X","qty":"1","unit_price":price}]});
    let a = w.c.make("ar_invoices", sell("2026-03-15", "100", &w)).await;
    w.c.act("ar_invoices", &a, "release", json!({})).await;
    let b = w.c.make("ar_invoices", sell("2026-05-01", "30", &w)).await;
    w.c.act("ar_invoices", &b, "release", json!({})).await;
    let bs = w.c.get("/api/reports/balance_sheet?as_of=2026-06-01").await;
    let rows = bs["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}"));
    assert_eq!(num(&row("Profit from earlier years")["amount"]), d("100"), "{bs}");
    assert_eq!(num(&row("Profit this year")["amount"]), d("30"));
    assert_books_balance(&mut w.c).await;

    let close = |end: &str| json!({"year_end":end});
    // Not before it has finished, and not with something left in it.
    assert_eq!(w.c.call("POST", "/api/r/fiscal_periods/actions/close_year", Some(close("2099-03-31"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let draft = w.c.make("ar_invoices", sell("2026-02-10", "5", &w)).await;
    let (s, v) = w.c.call("POST", "/api/r/fiscal_periods/actions/close_year", Some(close("2026-03-31"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("Feb 2026"), "says which month: {v}");
    assert_eq!(w.c.get("/api/r/fiscal_periods?filter.status=closed").await["total"], json!(0), "and closes none of it");
    w.c.call("DELETE", &format!("/api/r/ar_invoices/{draft}"), None).await;
    let spread = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":"2026-03-01","lines":[{"description":"Spread","qty":"1","unit_price":"12","defer_months":12,"defer_start":"2026-03-01"}]})).await;
    w.c.act("ar_invoices", &spread, "release", json!({})).await;
    let (s, v) = w.c.call("POST", "/api/r/fiscal_periods/actions/close_year", Some(close("2026-03-31"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "March has not been recognised: {v}");
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2026-03-31"})).await;
    let said = w.c.post("/api/r/fiscal_periods/actions/close_year", close("2026-03-31")).await;
    assert!(said.to_string().contains("Closed 12 periods"), "April to March: {said}");
    // Shut: the last month of that year, but not the next one.
    let late = w.c.make("ar_invoices", sell("2026-03-20", "1", &w)).await;
    assert_eq!(w.c.act_raw("ar_invoices", &late, "release", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let ok = w.c.make("ar_invoices", sell("2026-04-02", "1", &w)).await;
    w.c.act("ar_invoices", &ok, "release", json!({})).await;
}

#[tokio::test]
async fn a_uk_companys_first_pay_run_needs_no_rates_set_up() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let gl = c.lookup_id("accounts", "1000").await;
    let bank = c.make("bank_accounts", json!({"code":"B","name":"Bank","account_id":gl,"currency":"GBP"})).await;
    let e = c.make("employees", json!({"code":"E1","name":"Sam"})).await;
    c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"payroll_active":true,"annual_salary":"30000","tax_code":"1257L","ni_number":"QQ123456C","date_of_birth":"1990-05-01","hired_on":"2020-01-01"}))).await;
    let run = c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":"2026-04-28","bank_account_id":bank})).await;
    c.act("pay_runs", &run, "calculate", json!({})).await;
    let row = c.get(&format!("/api/r/pay_runs/{run}")).await;
    assert_eq!(num(&row["lines"][0]["gross"]), d("2500"), "{row}");
    assert!(num(&row["lines"][0]["deductions"]) > d("0"), "tax and NI came off: {row}");
    assert!(c.get("/api/r/payroll_rates?limit=1").await["total"].as_i64().unwrap() > 0);
    assert_books_balance(&mut c).await;
    // Somewhere else, the rates are not assumed.
    let mut usd = company(&st, "USD").await;
    let gl = usd.lookup_id("accounts", "1000").await;
    let bank = usd.make("bank_accounts", json!({"code":"B","name":"Bank","account_id":gl,"currency":"USD"})).await;
    let e = usd.make("employees", json!({"code":"E1","name":"Sam"})).await;
    usd.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"payroll_active":true,"annual_salary":"30000"}))).await;
    let run = usd.make("pay_runs", json!({"tax_year_start":"2026-01-01","period_no":1,"pay_date":"2026-01-28","bank_account_id":bank})).await;
    assert_eq!(usd.act_raw("pay_runs", &run, "calculate", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn time_with_no_bill_rate_says_so_instead_of_billing_nothing() {
    let st = state().await;
    let mut w = world(&st).await;
    let e = w.c.make("employees", json!({"code":"E9","name":"No Rate"})).await;
    let p = w.c.make("projects", json!({"code":"P9","name":"Job","customer_id":w.customer})).await;
    let t = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"hours":"2"})).await;
    w.c.act("time_entries", &t, "release", json!({})).await;
    let (s, v) = w.c.act_raw("projects", &p, "bill_time", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v.to_string().contains("No Rate"), "{v}");
    assert_eq!(w.c.get("/api/r/ar_invoices").await["total"], json!(0));
    w.c.call("PUT", &format!("/api/r/employees/{e}"), Some(json!({"bill_rate":"50"}))).await;
    let t2 = w.c.make("time_entries", json!({"employee_id":e,"project_id":p,"hours":"1"})).await;
    w.c.act("time_entries", &t2, "release", json!({})).await;
    let inv = w.c.act("projects", &p, "bill_time", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    assert_eq!(num(&w.c.get(&format!("/api/r/ar_invoices/{inv}")).await["subtotal"]), d("150"), "3 hours at 50, the rate as it is now");
}

#[tokio::test]
async fn the_warehouse_ships_and_receives_and_sales_does_not() {
    let st = state().await;
    let mut w = world(&st).await;
    let adj = w.c.lookup_id("accounts", "5200").await;
    let d = w.c.make("stock_docs", json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":w.widget,"qty":"5","unit_cost":"2"}]})).await;
    w.c.act("stock_docs", &d, "release", json!({})).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"1"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let v = w.c.make("vendors", json!({"code":"VW","name":"V"})).await;
    let po = w.c.make("purchase_orders", json!({"party_id":v,"warehouse_id":w.wh,"lines":[{"item_id":w.widget,"qty":"1","unit_price":"2"}]})).await;
    w.c.act("purchase_orders", &po, "approve", json!({})).await;
    let roles = w.c.get("/api/r/roles?limit=100").await;
    let role = |n: &str| roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == n).unwrap()["id"].clone();
    let join = |id: serde_json::Value| json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":id});
    let inv = w.c.post("/api/admin/invites", join(role("Sales"))).await;
    let mut sales = anon(&st);
    sales.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"S","password":"correct-horse-battery"})).await;
    let inv = w.c.post("/api/admin/invites", join(role("Warehouse"))).await;
    let mut shed = anon(&st);
    shed.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"W","password":"correct-horse-battery"})).await;
    assert_eq!(sales.act_raw("sales_orders", &so, "create_shipment", json!({})).await.0, StatusCode::FORBIDDEN);
    let sh = shed.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    shed.act("shipments", &sh, "release", json!({})).await;
    let rc = shed.act("purchase_orders", &po, "create_receipt", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    shed.act("receipts", &rc, "release", json!({})).await;
    // Sales can add a customer, as they often meet them first, but can't change the books.
    assert_eq!(sales.call("POST", "/api/r/customers", Some(json!({"code":"NEW","name":"New one"}))).await.0, StatusCode::OK);
    assert_eq!(sales.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":w.customer}))).await.0, StatusCode::FORBIDDEN);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn running_it_yourself_has_no_trial_and_no_limit_on_users() {
    let hosted = state().await;
    let mut own = hosted.clone();
    let mut cfg = (*hosted.cfg).clone();
    cfg.self_hosted = true;
    own.cfg = Arc::new(cfg);
    let owner_pool = sqlx::PgPool::connect(&admin_url()).await.unwrap();
    let mut c = company(&own, "GBP").await;
    let id = c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    assert_eq!(c.get("/api/me").await["self_hosted"], true);
    // Past the end of the trial.
    sqlx::query("update tenants set trial_ends_at = now() - interval '1 day' where id = $1::uuid").bind(&id).execute(&owner_pool).await.unwrap();
    assert_eq!(c.call("POST", "/api/r/customers", Some(json!({"code":"C1","name":"Still fine"}))).await.0, StatusCode::OK);
    // More people than the trial allows.
    for i in 0..7 {
        let role = c.get("/api/r/roles?limit=50").await["rows"][1]["id"].clone();
        assert_eq!(c.call("POST", "/api/admin/invites", Some(json!({"email":format!("p{i}@t.example"),"role_id":role}))).await.0, StatusCode::OK, "{i}");
    }
    // The same company on a hosted service is held to its plan.
    let mut paid = anon(&hosted);
    paid.cookie = c.cookie.clone();
    assert_eq!(paid.get("/api/me").await["self_hosted"], false);
    assert_eq!(paid.call("POST", "/api/r/customers", Some(json!({"code":"C2","name":"Read only now"}))).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_menu_is_each_persons_choice_unless_the_company_decides() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    assert!(c.get("/api/me").await["menu_style"].is_null(), "tiles until chosen");
    assert_eq!(c.call("PUT", "/api/auth/menu-style", Some(json!({"style":"list"}))).await.0, StatusCode::OK);
    assert_eq!(c.get("/api/me").await["menu_style"], "list");
    assert_eq!(c.call("PUT", "/api/auth/menu-style", Some(json!({"style":"sideways"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.get("/api/meta").await["menu_style"], "choice");
    c.post("/api/admin/company", json!({"menu_style":"tiles"})).await;
    assert_eq!(c.get("/api/meta").await["menu_style"], "tiles", "the company's rule, which the app follows over the person's");
    assert_eq!(c.call("POST", "/api/admin/company", Some(json!({"menu_style":"sideways"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn animations_follow_the_theme_unless_the_person_says_otherwise() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    assert_eq!(c.get("/api/meta").await["theme"]["motion"], true, "Harbour moves");
    c.post("/api/admin/company", json!({"theme":"basic"})).await;
    assert_eq!(c.get("/api/meta").await["theme"]["motion"], false, "Basic is still");
    assert!(c.get("/api/me").await["motion"].is_null());
    assert_eq!(c.call("PUT", "/api/auth/motion", Some(json!({"motion":"on"}))).await.0, StatusCode::OK);
    assert_eq!(c.get("/api/me").await["motion"], "on");
    assert_eq!(c.call("PUT", "/api/auth/motion", Some(json!({"motion":"sometimes"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(c.call("PUT", "/api/auth/motion", Some(json!({"motion":null}))).await.0, StatusCode::OK);
    assert!(c.get("/api/me").await["motion"].is_null(), "back to the theme's choice");
}

#[tokio::test]
async fn only_someone_running_their_own_server_sees_the_machine() {
    let st = state().await;
    let mut shared = company(&st, "GBP").await;
    assert_eq!(shared.call("GET", "/api/system/machine", None).await.0, StatusCode::NOT_FOUND, "a company on a shared server never sees the host");
    let mut own = st.clone();
    let mut c = (*own.cfg).clone();
    c.self_hosted = true;
    own.cfg = Arc::new(c);
    let mut mine = company(&own, "GBP").await;
    let m = mine.get("/api/system/machine").await;
    assert!(m["memory"]["total"].as_u64().unwrap_or(0) > 0, "{m}");
    assert!(m["cpu"]["cores"].as_u64().unwrap_or(0) > 0);
    assert!(m["disk"]["total"].as_u64().unwrap_or(0) > 0);
    assert!(m["database"].as_i64().unwrap_or(0) > 0);
}
