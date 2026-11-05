use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn stock_of_invoices(w: &mut World) {
    for (party, price, qty) in [("A", "100", "1"), ("A", "50", "2"), ("B", "30", "1")] {
        let c = match w.c.get(&format!("/api/r/customers?q=Cust{party}")).await["rows"][0]["id"].as_str() {
            Some(id) => id.to_string(),
            None => w.c.make("customers", json!({"code":format!("K{party}"),"name":format!("Cust{party}")})).await,
        };
        let inv = w.c.make("ar_invoices", json!({"party_id":c,"lines":[{"description":"x","qty":qty,"unit_price":price}]})).await;
        w.c.act("ar_invoices", &inv, "release", json!({})).await;
    }
}

fn rows(v: &Value) -> Vec<Value> {
    v["rows"].as_array().unwrap().clone()
}

#[tokio::test]
async fn any_screen_can_be_reported_on_with_its_records_a_click_away_and_nothing_hidden() {
    let st = state().await;
    let mut w = world(&st).await;
    let sets = w.c.get("/api/designer/datasets").await;
    let list = sets["rows"].as_array().unwrap();
    let customers = list.iter().find(|d| d["key"] == "screen:customers").expect("every screen is here");
    let cols: Vec<&str> = customers["columns"].as_array().unwrap().iter().map(|c| c["key"].as_str().unwrap()).collect();
    assert!(cols.contains(&"name") && cols.contains(&"balance"));
    assert!(!cols.contains(&"iban") && !cols.contains(&"sort_code"), "hidden stays hidden: {cols:?}");
    assert!(!list.iter().any(|d| ["screen:roles", "screen:memberships", "screen:api_tokens", "screen:audit_log"].contains(&d["key"].as_str().unwrap())), "no administration in reports");
    // A column that is not offered cannot be asked for.
    let (s, _) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:customers","columns":[{"key":"iban"}]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let out = w.c.post("/api/designer/run", json!({"dataset":"screen:customers","columns":[{"key":"code"},{"key":"name"}]})).await;
    assert_eq!(out["link"], "customers");
    let first = &rows(&out)[0];
    assert_eq!(first["_id"], json!(w.customer), "a row knows its record: {first}");
    // Vendors do not show up on the customers screen's report.
    assert!(rows(&out).iter().all(|r| r["c1"] != "Vendor One"));
    // A reference shows its label, not its id.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    let _ = so;
    let out = w.c.post("/api/designer/run", json!({"dataset":"screen:sales_orders","columns":[{"key":"number"},{"key":"party_id"}]})).await;
    assert!(rows(&out)[0]["c1"].as_str().unwrap().contains("Customer One"), "{out}");
}

#[tokio::test]
async fn groups_subtotal_and_the_totals_are_right() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let out = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"customer"},{"key":"number"},{"key":"net_base"}],"group_by":["customer"]})).await;
    let r = rows(&out);
    let label = |x: &Value| x["c0"].as_str().unwrap_or("").to_string();
    let sub = r.iter().find(|x| label(x) == "Total CustA").expect("a subtotal for each group");
    assert_eq!(num(&sub["c2"]), d("200"), "100 + 2 x 50");
    assert_eq!(sub["_style"], "total");
    assert_eq!(num(&r.iter().find(|x| label(x) == "Total CustB").unwrap()["c2"]), d("30"));
    let grand = r.last().unwrap();
    assert_eq!(label(grand), "Total");
    assert_eq!(num(&grand["c2"]), d("230"));
    // Grouping by something not shown is refused, and averages are not added up.
    assert_eq!(w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","columns":[{"key":"number"}],"group_by":["customer"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let out = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[{"key":"customer"},{"key":"net_base","agg":"avg"}]})).await;
    assert!(rows(&out).iter().all(|x| x["_style"].is_null()), "nothing to total: {out}");
}

#[tokio::test]
async fn a_pivot_lays_figures_out_across_with_totals_both_ways() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let out = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","columns":[],"pivot":{"row":"customer","column":"type","value":"net_base","agg":"sum"}})).await;
    let cols = out["columns"].as_array().unwrap();
    assert_eq!(cols[0]["label"], "Customer");
    assert_eq!(cols.last().unwrap()["label"], "Total");
    let r = rows(&out);
    let a = r.iter().find(|x| x["r"] == "CustA").unwrap();
    assert_eq!(num(&a["total"]), d("200"));
    let last = r.last().unwrap();
    assert_eq!(last["r"], "Total");
    assert_eq!(num(&last["total"]), d("230"));
    // Too many columns says so rather than drawing nonsense.
    for i in 0..45 {
        let c = w.c.make("customers", json!({"code":format!("M{i}"),"name":format!("Many {i}")})).await;
        let inv = w.c.make("ar_invoices", json!({"party_id":c,"lines":[{"description":"x","qty":"1","unit_price":"1"}]})).await;
        w.c.act("ar_invoices", &inv, "release", json!({})).await;
    }
    let (s, v) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","columns":[],"pivot":{"row":"type","column":"customer","value":"net_base"}}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

#[tokio::test]
async fn saved_reports_ask_their_questions_and_go_out_as_pdf_and_excel() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let def = json!({"dataset":"sales_invoices","title":"By customer","columns":[{"key":"customer"},{"key":"net_base","agg":"sum"}],"filters":[{"key":"customer","op":"contains","value":"","ask":true}],"chart":{"kind":"bar","x":"customer","y":"net_base"}});
    let id = w.c.make("custom_reports", json!({"name":"Sales by customer","dataset":"sales_invoices","definition":def})).await;
    let all = w.c.get(&format!("/api/designer/{id}/run")).await;
    assert_eq!(rows(&all).len(), 3, "unanswered, the question is not applied, so both and a total: {all}");
    assert_eq!(all["chart"], json!({"kind":"bar","x":"c0","y":"c1"}));
    // Left blank, even an exact-match question is skipped rather than matching nothing.
    let exact = w.c.make("custom_reports", json!({"name":"Exact","dataset":"sales_invoices","definition":{"dataset":"sales_invoices","columns":[{"key":"customer"}],"filters":[{"key":"customer","op":"eq","value":"","ask":true}]}})).await;
    assert!(!rows(&w.c.get(&format!("/api/designer/{exact}/run")).await).is_empty());
    assert_eq!(rows(&w.c.get(&format!("/api/designer/{exact}/run?f0=CustA")).await).len(), 2);
    let one = w.c.get(&format!("/api/designer/{id}/run?f0=CustB")).await;
    assert_eq!(rows(&one).len(), 1);
    assert_eq!(num(&rows(&one)[0]["c1"]), d("30"));
    // An answer is a value, never part of the query.
    let evil = w.c.get(&format!("/api/designer/{id}/run?f0=%27%3Bdrop%20table%20invoices%3B--")).await;
    assert_eq!(rows(&evil).len(), 0);
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/designer/{id}/export.pdf?f0=CustA")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
    let path = std::env::temp_dir().join(format!("{}.pdf", uuid::Uuid::new_v4()));
    std::fs::write(&path, &pdf).unwrap();
    if let Ok(o) = std::process::Command::new("pdftotext").args([path.to_str().unwrap(), "-"]).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        assert!(text.contains("CustA") && !text.contains("CustB") && text.contains("By customer"), "{text}");
    }
    let (s, _, xl) = crate::external::get_bytes(&w.c, &format!("/api/designer/{id}/export.xlsx")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(xl.starts_with(b"PK"));
    // Any built-in report prints too.
    let (s, _, pdf) = crate::external::get_bytes(&w.c, "/api/reports/trial_balance/export.pdf").await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
}

async fn join(st: &keelson::AppState, c: &mut Client, role: &str) -> (Client, Value) {
    let id = c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == role).unwrap()["id"].clone();
    let inv = c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":id})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
    (t, id)
}

#[tokio::test]
async fn reports_share_by_role_and_never_show_more_than_the_role_can_see() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let (mut sales, sales_role) = join(&st, &mut w.c, "Sales").await;
    let (mut buyer, _) = join(&st, &mut w.c, "Purchasing").await;
    let def = json!({"dataset":"screen:customers","columns":[{"key":"name"}]});
    let shared = w.c.make("custom_reports", json!({"name":"For sales","dataset":"screen:customers","definition":def,"role_id":sales_role})).await;
    assert_eq!(sales.call("GET", &format!("/api/designer/{shared}/run"), None).await.0, StatusCode::OK);
    assert_eq!(buyer.call("GET", &format!("/api/designer/{shared}/run"), None).await.0, StatusCode::NOT_FOUND, "another role's report");
    assert!(!buyer.get("/api/meta").await["custom_reports"].to_string().contains("For sales"), "and it is not in their menu");
    assert_eq!(buyer.call("GET", &format!("/api/designer/{shared}/export.xlsx"), None).await.0, StatusCode::NOT_FOUND);
    // A shared report cannot lend rights: payables data stays shut to sales even in a report meant for everyone.
    let bills = w.c.make("custom_reports", json!({"name":"Bills","dataset":"screen:ap_bills","definition":{"dataset":"screen:ap_bills","columns":[{"key":"number"}]}})).await;
    assert_eq!(sales.call("GET", &format!("/api/designer/{bills}/run"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(sales.call("POST", "/api/designer/run", Some(json!({"dataset":"payroll","columns":[{"key":"employee"}]}))).await.0, StatusCode::FORBIDDEN);
    // A screen closed to a role is closed in reports too.
    let (mut narrowed, _) = {
        let role = w.c.make("roles", json!({"name":"NoCustomers","perms":["ar.*","screen:customers=none"]})).await;
        let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
        let mut t = anon(&st);
        t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"N","password":"correct-horse-battery"})).await;
        (t, role)
    };
    assert_eq!(narrowed.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:customers","columns":[{"key":"name"}]}))).await.0, StatusCode::FORBIDDEN);
    assert!(!narrowed.get("/api/designer/datasets").await.to_string().contains("screen:customers"));
}

#[tokio::test]
async fn a_report_for_one_role_is_out_of_sight_however_another_asks_for_it() {
    let st = state().await;
    let mut w = world(&st).await;
    // The sharing is what shuts them out here: both of these roles can read customers.
    let mut two = Vec::new();
    for n in ["Desk A", "Desk B"] {
        let role = w.c.make("roles", json!({"name":n,"perms":["ar.read","reports.read"]})).await;
        let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
        let mut t = anon(&st);
        t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":n,"password":"correct-horse-battery"})).await;
        two.push((t, role));
    }
    let desk = w.c.make("custom_reports", json!({"name":"For desk A","dataset":"screen:customers","definition":{"dataset":"screen:customers","columns":[{"key":"name"}]},"role_id":two[0].1})).await;
    assert_eq!(two[0].0.call("GET", &format!("/api/designer/{desk}/run"), None).await.0, StatusCode::OK);
    assert_eq!(two[1].0.call("GET", &format!("/api/designer/{desk}/run"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(two[1].0.call("GET", &format!("/api/designer/{desk}/export.pdf"), None).await.0, StatusCode::NOT_FOUND);
    // Every other way of asking gets the same answer.
    assert_eq!(two[1].0.call("GET", &format!("/api/r/custom_reports/{desk}"), None).await.0, StatusCode::NOT_FOUND);
    assert!(!two[1].0.get("/api/r/custom_reports?limit=100").await.to_string().contains("For desk A"));
    assert_eq!(two[0].0.call("GET", &format!("/api/r/custom_reports/{desk}"), None).await.0, StatusCode::OK);
    assert!(w.c.get("/api/r/custom_reports?limit=100").await.to_string().contains("For desk A"), "the administrator looks after them all");
    // Without the right to reports at all, even a report for everyone stays shut.
    let plain = w.c.make("roles", json!({"name":"No reports","perms":["ar.read"]})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":plain})).await;
    let mut none = anon(&st);
    none.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"P","password":"correct-horse-battery"})).await;
    let open = w.c.make("custom_reports", json!({"name":"Open","dataset":"screen:customers","definition":{"dataset":"screen:customers","columns":[{"key":"name"}]}})).await;
    assert_eq!(two[1].0.call("GET", &format!("/api/designer/{open}/run"), None).await.0, StatusCode::OK);
    assert_eq!(none.call("GET", &format!("/api/designer/{open}/run"), None).await.0, StatusCode::FORBIDDEN);
    assert!(two[0].0.get("/api/meta").await["custom_reports"].to_string().contains("For desk A"));
    assert!(!two[1].0.get("/api/meta").await["custom_reports"].to_string().contains("For desk A"));
}

#[tokio::test]
async fn a_role_can_be_given_a_home_screen_that_people_can_still_change() {
    let st = state().await;
    let mut w = world(&st).await;
    let (mut sales, role) = join(&st, &mut w.c, "Sales").await;
    assert!(sales.get("/api/dashboard").await["layout"].is_null());
    assert_eq!(sales.call("PUT", "/api/dashboard/role-layout", Some(json!({"role_id":role,"widgets":["tiles"]}))).await.0, StatusCode::FORBIDDEN, "administrators only");
    w.c.call("PUT", "/api/dashboard/role-layout", Some(json!({"role_id":role,"widgets":["overdue","tiles"]}))).await;
    assert_eq!(sales.get("/api/dashboard").await["layout"], json!(["overdue","tiles"]));
    assert!(w.c.get("/api/dashboard").await["layout"].is_null(), "other roles are untouched");
    sales.call("PUT", "/api/dashboard/layout", Some(json!(["tiles"]))).await;
    assert_eq!(sales.get("/api/dashboard").await["layout"], json!(["tiles"]), "their own wins");
    assert_eq!(w.c.call("PUT", "/api/dashboard/role-layout", Some(json!({"role_id":role,"widgets":["<script>"]}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}
