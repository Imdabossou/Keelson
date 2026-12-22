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

pub(crate) async fn join(st: &keelson::AppState, c: &mut Client, role: &str) -> (Client, Value) {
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

#[tokio::test]
async fn every_dataset_runs_by_itself_and_beside_another() {
    let st = state().await;
    let mut w = world(&st).await;
    let sets = w.c.get("/api/designer/datasets").await;
    let list = sets["rows"].as_array().unwrap().clone();
    assert!(list.iter().any(|d| d["key"] == "lines:sales_orders"), "the lines of a document are data too");
    for d in &list {
        let key = d["key"].as_str().unwrap();
        let cols: Vec<Value> = d["columns"].as_array().unwrap().iter().map(|c| json!({"key": c["key"]})).collect();
        // All of its columns at once, so one that can't be worked out shows here.
        let (s, out) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset": key, "columns": cols, "limit": 3}))).await;
        assert_eq!(s, StatusCode::OK, "{key}: {out}");
        // And wrapped up beside another, matched by its first column, which is how it is read once combined.
        let first = d["columns"][0]["key"].as_str().unwrap();
        let wrapped: Vec<Value> = d["columns"].as_array().unwrap().iter().map(|c| json!({"key": format!("j1.{}", c["key"].as_str().unwrap())})).collect();
        let (s, out) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset": key, "joins": [{"dataset": key, "left": first, "right": first}], "columns": wrapped, "limit": 3}))).await;
        assert_eq!(s, StatusCode::OK, "{key} combined: {out}");
    }
}

#[tokio::test]
async fn data_from_several_places_is_combined_by_how_it_relates() {
    let st = state().await;
    let mut w = world(&st).await;
    let other = w.c.make("customers", json!({"code":"QUIET","name":"Quiet & Co"})).await;
    let _ = other;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"3","unit_price":"20"},{"item_id":w.service,"qty":"1","unit_price":"5"}]})).await;
    let number = w.c.read("sales_orders", &so).await["number"].as_str().unwrap().to_string();
    // Lines, the order each belongs to, and that order's customer: three places, each matched on the record itself.
    let def = json!({"dataset":"lines:sales_orders","joins":[
        {"dataset":"screen:sales_orders","left":"_parent","right":"_id"},
        {"dataset":"screen:customers","left":"j1.party_id","right":"_id"}],
        "columns":[{"key":"j1.number"},{"key":"j2.name"},{"key":"j2.code"},{"key":"item_id"},{"key":"qty"}],
        "filters":[{"key":"j1.number","op":"eq","value":number}],"sorts":[{"key":"qty","descending":true}]});
    let out = w.c.post("/api/designer/run", def.clone()).await;
    let r: Vec<Value> = rows(&out).into_iter().filter(|x| x["_style"].is_null()).collect();
    assert_eq!(r.len(), 2, "{out}");
    assert_eq!(r[0]["c0"], json!(number));
    assert_eq!(r[0]["c1"], "Customer One", "the customer comes from the customers screen: {out}");
    assert_eq!(num(&r[0]["c4"]), d("3"), "largest first");
    assert_eq!(num(&r[1]["c4"]), d("1"));
    assert!(out["link"].is_null(), "a row of several records opens none of them");
    assert!(r[0].get("_id").is_none());
    // Counting across a match, keeping those with nothing to count.
    let count = json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"_id","right":"party_id","keep_unmatched":true}],
        "columns":[{"key":"code"},{"key":"j1.number","agg":"count"}],"filters":[{"key":"code","op":"starts","value":"qui"},{"key":"j1.number","op":"eq","value":number}],"match_any":true});
    let out = w.c.post("/api/designer/run", count).await;
    let r = rows(&out);
    let of = |code: &str| r.iter().find(|x| x["c0"] == code).map(|x| num(&x["c1"]));
    assert_eq!(of("QUIET"), Some(d("0")), "kept with nothing matched: {out}");
    assert_eq!(r.iter().filter(|x| x["_style"].is_null()).count(), 2, "either filter lets a row in: {out}");
    // Without keeping the unmatched, only customers with orders are left.
    let inner = w.c.post("/api/designer/run", json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"_id","right":"party_id"}],"columns":[{"key":"code"}],"filters":[{"key":"code","op":"eq","value":"QUIET"}]})).await;
    assert_eq!(rows(&inner).len(), 0);
    // Matched on what two columns show, where neither is a record: a report beside a screen.
    let by_text = w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","joins":[{"dataset":"screen:customers","left":"customer_code","right":"code"}],"columns":[{"key":"number"},{"key":"j1.name"}]}))).await;
    assert_eq!(by_text.0, StatusCode::OK, "{}", by_text.1);
    // The other tests a filter can make.
    for (f, n) in [(json!({"key":"qty","op":"between","value":"2,4"}), 1), (json!({"key":"qty","op":"between","value":"1,3"}), 2), (json!({"key":"j2.name","op":"ends","value":"ONE"}), 2),
        (json!({"key":"j2.name","op":"not_contains","value":"customer"}), 0), (json!({"key":"j1.reference","op":"empty"}), 2), (json!({"key":"j1.reference","op":"not_empty"}), 0)] {
        let mut dd = def.clone();
        dd["filters"].as_array_mut().unwrap().push(f.clone());
        let out = w.c.post("/api/designer/run", dd).await;
        assert_eq!(rows(&out).iter().filter(|x| x["_style"].is_null()).count(), n, "{f}: {out}");
    }
    // Another company combining the same data sees none of this one's.
    let mut b = world(&st).await;
    let theirs = b.c.post("/api/designer/run", json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"_id"}],"columns":[{"key":"j1.number"}]})).await;
    assert_eq!(rows(&theirs).len(), 0, "{theirs}");
    // Nothing sent becomes part of the query: names are only ever ones the screens define.
    for bad in [
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent; drop table x","right":"_id"}],"columns":[{"key":"qty"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"id\" or 1=1 --"}],"columns":[{"key":"qty"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"users","left":"_parent","right":"_id"}],"columns":[{"key":"qty"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"j1.number","right":"_id"}],"columns":[{"key":"qty"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"j1.number"}],"columns":[{"key":"qty"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"_id"}],"columns":[{"key":"j2.number"}]}),
        json!({"dataset":"sales_invoices","joins":[{"dataset":"screen:customers","left":"_id","right":"_id"}],"columns":[{"key":"number"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"_id"}],"columns":[{"key":"qty"}],"sorts":[{"key":"j1.number"}]}),
        json!({"dataset":"lines:sales_orders","columns":[{"key":"qty"}],"filters":[{"key":"qty","op":"between","value":"1"}]}),
    ] {
        assert_eq!(w.c.call("POST", "/api/designer/run", Some(bad.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
}

#[tokio::test]
async fn combining_data_never_lends_rights() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.make("sales_orders", json!({"party_id":w.customer,"reference":"HUSH","lines":[{"item_id":w.service,"qty":"1","unit_price":"20"}]})).await;
    let orders_and_customers = json!({"dataset":"screen:sales_orders","joins":[{"dataset":"screen:customers","left":"party_id","right":"_id"}],"columns":[{"key":"number"},{"key":"j1.name"}]});
    // Sales orders alone are open to this person; customers are not, and coming in beside an order doesn't change that.
    let (mut no_customers, _) = crate::access::with_perms(&st, &mut w.c, json!(["sales.*","ar.*","reports.*","screen:customers=none"])).await;
    assert_eq!(no_customers.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:sales_orders","columns":[{"key":"number"}]}))).await.0, StatusCode::OK);
    assert_eq!(no_customers.call("POST", "/api/designer/run", Some(orders_and_customers.clone())).await.0, StatusCode::FORBIDDEN);
    let listed = no_customers.get("/api/designer/datasets").await;
    assert!(!listed.to_string().contains("screen:customers\""), "and it isn't offered");
    // Nor a whole area: purchasing data beside sales data.
    let (mut sales_only, _) = crate::access::with_perms(&st, &mut w.c, json!(["sales.*","ar.*","reports.*"])).await;
    assert_eq!(sales_only.call("POST", "/api/designer/run", Some(orders_and_customers.clone())).await.0, StatusCode::OK);
    for closed in ["screen:purchase_orders", "lines:purchase_orders", "purchase_bills", "payroll"] {
        let right = if closed == "lines:purchase_orders" { "no_such_column" } else if closed.contains("purchase_orders") { "party_id" } else if closed == "payroll" { "employee" } else { "vendor" };
        let d = json!({"dataset":"screen:sales_orders","joins":[{"dataset":closed,"left":"party_id","right":right}],"columns":[{"key":"number"}]});
        assert_eq!(sales_only.call("POST", "/api/designer/run", Some(d)).await.0, StatusCode::FORBIDDEN, "{closed}");
    }
    // A field closed by a rule can't be shown, filtered on, sorted by or matched on, in whichever place it sits.
    let (mut no_ref, _) = crate::access::with_perms(&st, &mut w.c, json!(["sales.*","ar.*","reports.*","field:sales_orders.reference=none","field:customers.name=none"])).await;
    for d in [
        json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"_id","right":"party_id"}],"columns":[{"key":"code"},{"key":"j1.reference"}]}),
        json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"_id","right":"party_id"}],"columns":[{"key":"code"}],"filters":[{"key":"j1.reference","op":"starts","value":"H"}]}),
        json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"code","right":"reference"}],"columns":[{"key":"code"}]}),
        json!({"dataset":"screen:sales_orders","joins":[{"dataset":"screen:customers","left":"reference","right":"code"}],"columns":[{"key":"number"}]}),
        json!({"dataset":"screen:sales_orders","joins":[{"dataset":"screen:customers","left":"party_id","right":"_id"}],"columns":[{"key":"number"},{"key":"j1.name"}]}),
        json!({"dataset":"lines:sales_orders","joins":[{"dataset":"screen:sales_orders","left":"_parent","right":"_id"}],"columns":[{"key":"qty"}],"pivot":{"row":"j1.reference","column":"item_id","value":"qty"}}),
    ] {
        assert_eq!(no_ref.call("POST", "/api/designer/run", Some(d.clone())).await.0, StatusCode::FORBIDDEN, "{d}");
    }
    assert_eq!(no_ref.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:customers","joins":[{"dataset":"screen:sales_orders","left":"_id","right":"party_id"}],"columns":[{"key":"code"},{"key":"j1.number"}]}))).await.0, StatusCode::OK);
    // A saved report combining data is checked against whoever runs it, not whoever made it.
    let id = w.c.make("custom_reports", json!({"name":"Orders and customers","dataset":"screen:sales_orders","definition":orders_and_customers})).await;
    assert_eq!(sales_only.call("GET", &format!("/api/designer/{id}/run"), None).await.0, StatusCode::OK);
    assert_eq!(no_customers.call("GET", &format!("/api/designer/{id}/run"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(no_customers.call("GET", &format!("/api/designer/{id}/export.csv"), None).await.0, StatusCode::FORBIDDEN);
    // And nobody can save one over data they can't see.
    let (s, _) = sales_only.call("POST", "/api/r/custom_reports", Some(json!({"name":"Sneaky","dataset":"screen:sales_orders","definition":{"dataset":"screen:sales_orders","joins":[{"dataset":"payroll","left":"number","right":"employee"}],"columns":[{"key":"number"}]}}))).await;
    assert_ne!(s, StatusCode::OK);
    assert_ne!(s, StatusCode::CREATED);
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02X}")).collect()
}

#[tokio::test]
async fn a_report_prints_on_a_page_laid_out_by_hand() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let layout = json!({"margin": 36, "bands": {
        "page_header": {"height": 30, "items": [{"kind":"field","key":"@title","x":0,"y":0,"w":300,"h":16,"size":14,"bold":true}, {"kind":"text","text":"Hand made heading","x":0,"y":18,"w":200,"h":10}]},
        "group_header": {"height": 16, "items": [{"kind":"field","key":"customer","x":0,"y":2,"w":200,"h":12,"bold":true}]},
        "detail": {"height": 14, "items": [{"kind":"field","key":"number","x":10,"y":1,"w":120,"h":12}, {"kind":"field","key":"net_base","x":400,"y":1,"w":100,"h":12,"align":"right"}]},
        "group_footer": {"height": 16, "items": [{"kind":"field","key":"net_base","x":400,"y":1,"w":100,"h":12,"align":"right","bold":true}]},
        "report_footer": {"height": 20, "items": [{"kind":"line","x":0,"y":2,"w":500,"h":0}, {"kind":"field","key":"net_base","x":400,"y":6,"w":100,"h":12,"align":"right","bold":true}]},
        "page_footer": {"height": 16, "items": [{"kind":"field","key":"@page","x":0,"y":2,"w":200,"h":12}]}}});
    let def = json!({"dataset":"sales_invoices","title":"Sales by hand","columns":[{"key":"customer"},{"key":"number"},{"key":"net_base"}],"group_by":["customer"],"filters":[{"key":"customer","op":"starts","value":"Cust"}],"layout":layout});
    let id = w.c.make("custom_reports", json!({"name":"Laid out","dataset":"sales_invoices","definition":def})).await;
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/designer/{id}/export.pdf")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
    let text = String::from_utf8_lossy(&pdf).to_string();
    for want in ["Sales by hand", "Hand made heading", "CustA", "CustB", "200.00", "30.00", "230.00", "Page 1 of 1"] {
        assert!(text.contains(&hex(want)), "the page says {want}");
    }
    assert!(!text.contains(&hex("Total CustA")), "the page adds up its own totals, where its design says");
    // The same page before it is saved, to look at while laying it out.
    let (s, body) = w.c.call("POST", "/api/designer/preview.pdf", Some(def.clone())).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // A page can't show a column the report doesn't have, or anything that isn't a column at all.
    for (band, item) in [("detail", json!({"kind":"field","key":"tax_base","x":0,"y":0,"w":50,"h":10})), ("detail", json!({"kind":"field","key":"l.amount","x":0,"y":0,"w":50,"h":10})),
        ("detail", json!({"kind":"field","key":"c0; drop","x":0,"y":0,"w":50,"h":10})), ("detail", json!({"kind":"text","text":"x","x":9000,"y":0,"w":50,"h":10}))] {
        let mut bad = def.clone();
        bad["layout"]["bands"][band]["items"].as_array_mut().unwrap().push(item.clone());
        let (s, _) = w.c.call("POST", "/api/r/custom_reports", Some(json!({"name":"Bad page","dataset":"sales_invoices","definition":bad.clone()}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{item}");
        assert_eq!(w.c.call("POST", "/api/designer/preview.pdf", Some(bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{item}");
    }
    // A page lends no rights either: it is drawn from the rows its report gives whoever asks.
    let (mut buyer, _) = join(&st, &mut w.c, "Purchasing").await;
    assert_eq!(buyer.call("POST", "/api/designer/preview.pdf", Some(def.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(buyer.call("GET", &format!("/api/designer/{id}/export.pdf"), None).await.0, StatusCode::FORBIDDEN);
    // Without a layout a report still prints as a plain table.
    let plain = w.c.make("custom_reports", json!({"name":"Plain","dataset":"sales_invoices","definition":{"dataset":"sales_invoices","columns":[{"key":"customer"},{"key":"net_base","agg":"sum"}]}})).await;
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/designer/{plain}/export.pdf")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
}

#[tokio::test]
async fn a_dashboard_shows_each_person_only_the_panels_their_role_allows() {
    let st = state().await;
    let mut w = world(&st).await;
    stock_of_invoices(&mut w).await;
    let sales_report = w.c.make("custom_reports", json!({"name":"Sales by customer","dataset":"sales_invoices","definition":{"dataset":"sales_invoices","columns":[{"key":"customer"},{"key":"net_base","agg":"sum"}],"filters":[{"key":"customer","op":"starts","value":"Cust"}]}})).await;
    let pay_report = w.c.make("custom_reports", json!({"name":"Pay","dataset":"payroll","definition":{"dataset":"payroll","columns":[{"key":"employee"},{"key":"gross","agg":"sum"}]}})).await;
    let panels = json!([
        {"kind":"figure","report_id":sales_report,"title":"Sales","column":"c1","width":"quarter"},
        {"kind":"chart","report_id":sales_report,"width":"half"},
        {"kind":"table","report_id":pay_report,"title":"Pay by person","rows":10,"width":"full"}]);
    let id = w.c.make("dashboards", json!({"name":"Overview","widgets":panels})).await;
    assert!(w.c.get("/api/meta").await["dashboards"].as_array().unwrap().iter().any(|d| d["name"] == "Overview"));
    let full = w.c.get(&format!("/api/dashboards/{id}/data")).await;
    assert_eq!(full["widgets"].as_array().unwrap().len(), 3);
    let sales = &full["reports"][sales_report.as_str()];
    assert_eq!(sales["name"], "Sales by customer");
    let total: rust_decimal::Decimal = sales["rows"].as_array().unwrap().iter().filter(|r| r["_style"].is_null()).map(|r| num(&r["c1"])).sum();
    assert_eq!(total, d("230"), "100 + 2 x 50 + 30: {sales}");
    assert!(full["reports"][pay_report.as_str()]["error"].is_null(), "an administrator sees every panel");

    // Someone in sales opens the same dashboard: their panels draw, and the payroll one says why it can't.
    let (mut seller, sales_role) = join(&st, &mut w.c, "Sales").await;
    let d2 = seller.get(&format!("/api/dashboards/{id}/data")).await;
    assert!(d2["reports"][sales_report.as_str()]["rows"].as_array().is_some_and(|r| !r.is_empty()), "{d2}");
    let closed = &d2["reports"][pay_report.as_str()];
    assert_eq!(closed["error"], "Your role can't see the data this panel shows.");
    assert!(closed.get("rows").is_none() && !d2.to_string().contains("gross"), "and nothing of it comes with the reason: {d2}");
    // A dashboard kept for one role is out of sight for the others, by its id and in their menu.
    let (mut buyer, _) = join(&st, &mut w.c, "Purchasing").await;
    let private = w.c.make("dashboards", json!({"name":"Sales only","role_id":sales_role,"widgets":[{"kind":"table","report_id":sales_report}]})).await;
    assert_eq!(seller.call("GET", &format!("/api/dashboards/{private}/data"), None).await.0, StatusCode::OK);
    assert_eq!(buyer.call("GET", &format!("/api/dashboards/{private}/data"), None).await.0, StatusCode::NOT_FOUND);
    assert!(!buyer.get("/api/meta").await["dashboards"].to_string().contains("Sales only"));
    // A report kept for another role is a panel with a reason, not an error for the whole dashboard.
    let hidden = w.c.make("custom_reports", json!({"name":"For sales eyes","dataset":"screen:customers","definition":{"dataset":"screen:customers","columns":[{"key":"name"}]},"role_id":sales_role})).await;
    let mixed = w.c.make("dashboards", json!({"name":"Mixed","widgets":[{"kind":"table","report_id":hidden},{"kind":"table","report_id":uuid::Uuid::new_v4().to_string()}]})).await;
    let d3 = buyer.get(&format!("/api/dashboards/{mixed}/data")).await;
    assert!(d3["reports"].as_object().unwrap().values().all(|r| r["error"] == "This panel's report has been removed, or is kept for another role."), "{d3}");
    // Only those who may write reports can make or change one, and only those who may read them can open one.
    assert_ne!(seller.call("POST", "/api/r/dashboards", Some(json!({"name":"Mine","widgets":[]}))).await.0, StatusCode::CREATED);
    let (mut none, _) = crate::access::with_perms(&st, &mut w.c, json!(["sales.*"])).await;
    assert_eq!(none.call("GET", &format!("/api/dashboards/{id}/data"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(none.get("/api/meta").await["dashboards"], json!([]));
    // A panel is a saved report and how to show it; anything else is refused.
    let many: Vec<Value> = (0..41).map(|_| json!({"kind":"table","report_id":sales_report})).collect();
    for bad in [json!([{"kind":"sql","report_id":sales_report}]), json!([{"kind":"table","report_id":"select 1"}]), json!([{"kind":"table","report_id":sales_report,"query":"select * from users"}]),
        json!([{"kind":"table","report_id":sales_report,"width":"huge"}]), json!([{"kind":"table","report_id":sales_report,"rows":100000}]), json!({"kind":"table"}), json!(many)] {
        let (s, _) = w.c.call("POST", "/api/r/dashboards", Some(json!({"name":format!("Bad {}", uuid::Uuid::new_v4()),"widgets":bad.clone()}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    // Another company can't open it at all.
    let mut other = world(&st).await;
    assert_eq!(other.c.call("GET", &format!("/api/dashboards/{id}/data"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_company_lays_out_its_own_invoice_and_every_copy_prints_on_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"PO-778","lines":[{"description":"Oak shelf","qty":"2","unit_price":"50"}]})).await;
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    let (_, _, before) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert!(pdf_text(before).contains(&hex("Bill to")), "the standard page until a company makes its own");
    let listed = w.c.get("/api/admin/document-layouts").await;
    let kinds: Vec<&str> = listed["documents"].as_array().unwrap().iter().map(|d| d["key"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["ar_invoice", "sales_quote", "sales_order", "purchase_order", "delivery_note", "statement", "reminder_letter", "remittance", "receipt", "payslip", "pension_letter"]);
    assert!(listed["documents"][0]["layout"].is_null());

    let layout = json!({"margin": 40, "bands": {
        "page_header": {"height": 40, "items": [{"kind":"field","key":"@doc.title","x":0,"y":0,"w":200,"h":20,"size":16,"bold":true}, {"kind":"field","key":"@doc.number","x":300,"y":0,"w":200,"h":14,"align":"right"}, {"kind":"text","text":"Our own heading","x":0,"y":24,"w":200,"h":12}]},
        "report_header": {"height": 70, "items": [{"kind":"field","key":"@doc.party","x":0,"y":0,"w":250,"h":14,"bold":true}, {"kind":"field","key":"@doc.reference","x":300,"y":0,"w":200,"h":12,"align":"right"}]},
        "detail": {"height": 16, "items": [{"kind":"field","key":"description","x":0,"y":2,"w":250,"h":12}, {"kind":"field","key":"qty","x":260,"y":2,"w":60,"h":12,"align":"right"}, {"kind":"field","key":"amount","x":400,"y":2,"w":100,"h":12,"align":"right"}]},
        "report_footer": {"height": 30, "items": [{"kind":"field","key":"@doc.total","x":400,"y":6,"w":100,"h":14,"align":"right","bold":true}]},
        "page_footer": {"height": 16, "items": [{"kind":"field","key":"@page","x":0,"y":2,"w":200,"h":12}]}}});
    let (s, m) = w.c.call("PUT", "/api/admin/document-layouts/ar_invoice", Some(json!({"layout":layout}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (s, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert_eq!(s, StatusCode::OK);
    let text = pdf_text(bytes);
    for want in ["Our own heading", "Invoice", "Customer One", "PO-778", "Oak shelf", "100.00", "Page 1 of 1"] {
        assert!(text.contains(&hex(want)), "the company's page says {want}");
    }
    assert!(!text.contains(&hex("Bill to")), "and the standard page is gone");
    assert!(text.contains(&hex("DRAFT: this document has not been issued.")), "a draft still says it is one, though the design gave that no place");
    // Released, the notice goes. The pro forma of a draft says what it is on the company's page too.
    let draft2 = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Pine shelf","qty":"1","unit_price":"30"}]})).await;
    let (_, _, pf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pro-forma/{draft2}")).await;
    let pf = pdf_text(pf);
    assert!(pf.contains(&hex("Pro forma invoice")) && pf.contains(&hex("This is not a tax invoice")), "a pro forma");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert!(!pdf_text(bytes).contains(&hex("DRAFT")));
    // One kind of document's page leaves the others as they were.
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1","unit_price":"20"}]})).await;
    let (_, _, order) = crate::external::get_bytes(&w.c, &format!("/api/pdf/sales_orders/{so}")).await;
    assert!(!pdf_text(order).contains(&hex("Our own heading")));
    let mut order_layout = layout.clone();
    order_layout["bands"]["report_header"]["items"][1]["key"] = json!("@doc.valid_until");
    assert_ne!(w.c.call("PUT", "/api/admin/document-layouts/sales_order", Some(json!({"layout":order_layout.clone()}))).await.0, StatusCode::OK, "an order has no valid-until date to show");
    assert_eq!(w.c.call("PUT", "/api/admin/document-layouts/sales_quote", Some(json!({"layout":order_layout}))).await.0, StatusCode::OK);
    let (_, _, order) = crate::external::get_bytes(&w.c, &format!("/api/pdf/sales_orders/{so}")).await;
    assert!(!pdf_text(order).contains(&hex("Our own heading")), "a quotation's page isn't an order's");
    // A page can only show what that document has, and only an administrator can change one.
    for (band, item) in [("detail", json!({"kind":"field","key":"cost","x":0,"y":0,"w":50,"h":10})), ("page_header", json!({"kind":"field","key":"@doc.iban","x":0,"y":0,"w":50,"h":10})),
        ("page_header", json!({"kind":"field","key":"@users.password_hash","x":0,"y":0,"w":50,"h":10})), ("detail", json!({"kind":"image","x":0,"y":0,"w":50,"h":10}))] {
        let mut bad = layout.clone();
        bad["bands"][band]["items"].as_array_mut().unwrap().push(item.clone());
        assert_eq!(w.c.call("PUT", "/api/admin/document-layouts/ar_invoice", Some(json!({"layout":bad.clone()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{item}");
        assert_eq!(w.c.call("POST", "/api/admin/document-layouts/ar_invoice/preview.pdf", Some(json!({"layout":bad}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{item}");
    }
    assert_eq!(w.c.call("PUT", "/api/admin/document-layouts/p45", Some(json!({"layout":layout.clone()}))).await.0, StatusCode::NOT_FOUND);
    let (mut seller, _) = join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.call("PUT", "/api/admin/document-layouts/ar_invoice", Some(json!({"layout":layout.clone()}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(seller.call("DELETE", "/api/admin/document-layouts/ar_invoice", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(seller.call("GET", "/api/admin/document-layouts", None).await.0, StatusCode::FORBIDDEN);
    // Looked at before it is saved, with the newest real invoice.
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/ar_invoice/preview.pdf", Some(json!({"layout":layout.clone()}))).await.0, StatusCode::OK);
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/purchase_order/preview.pdf", Some(json!({"layout":layout.clone()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to show it with yet");
    // Another company still prints on the standard page.
    let mut other = world(&st).await;
    let theirs = other.c.make("ar_invoices", json!({"party_id":other.customer,"lines":[{"description":"x","qty":"1","unit_price":"1"}]})).await;
    let (_, _, bytes) = crate::external::get_bytes(&other.c, &format!("/api/pdf/ar_invoices/{theirs}")).await;
    assert!(pdf_text(bytes).contains(&hex("Bill to")));
    // And taking the layout away puts the standard page back.
    assert_eq!(w.c.call("DELETE", "/api/admin/document-layouts/ar_invoice", None).await.0, StatusCode::OK);
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{inv}")).await;
    assert!(pdf_text(bytes).contains(&hex("Bill to")));
}

#[tokio::test]
async fn a_column_can_be_worked_out_from_others_row_by_row_or_from_their_totals() {
    let st = state().await;
    let mut w = world(&st).await;
    // CustA: 1 at 100 and 2 at 50, so 3 sold for 200. CustB: 1 at 30.
    stock_of_invoices(&mut w).await;
    let only = json!([{"key":"customer","op":"starts","value":"Cust"}]);
    let def = json!({"dataset":"sales_invoices","filters":only,
        "calcs":[
            {"key":"levy","label":"Levy at 10 each","left":"qty","op":"mul","value":"10","kind":"money"},
            {"key":"after","label":"Net after levy","left":"net_base","op":"sub","right":"=levy"},
            {"key":"each","label":"Average price","left":"net_base","op":"div","right":"qty","of_totals":true,"kind":"money"},
            {"key":"share","label":"Levy as % of net","left":"=levy","op":"pct","right":"net_base","of_totals":true}],
        "columns":[{"key":"customer"},{"key":"net_base","agg":"sum"},{"key":"=levy","agg":"sum"},{"key":"=after","agg":"sum"},{"key":"=each"},{"key":"=share"}],
        "sorts":[{"key":"=each","descending":true}]});
    let out = w.c.post("/api/designer/run", def.clone()).await;
    let r = rows(&out);
    let labels: Vec<&str> = out["columns"].as_array().unwrap().iter().map(|c| c["label"].as_str().unwrap()).collect();
    assert_eq!(labels[4..], ["Average price", "Levy as % of net"]);
    let a = r.iter().find(|x| x["c0"] == "CustA").unwrap();
    let b = r.iter().find(|x| x["c0"] == "CustB").unwrap();
    assert_eq!((num(&a["c1"]), num(&a["c2"]), num(&a["c3"])), (d("200"), d("30"), d("170")), "3 sold: levy 30, leaving 170: {a}");
    assert_eq!(num(&a["c4"]), d("66.67"), "200 over 3, from the totals and to the penny");
    assert_eq!(num(&a["c5"]), d("15"), "30 as a percentage of 200");
    assert_eq!((num(&b["c2"]), num(&b["c4"]), num(&b["c5"])), (d("10"), d("30"), d("33.3333")), "{b}");
    assert_eq!(r[0]["c0"], "CustA", "sorted by a worked-out column, largest first");
    // The total row adds up what can be added, and leaves an average and a percentage alone.
    let total = r.iter().find(|x| x["_style"] == "total").expect("a total row");
    assert_eq!((num(&total["c1"]), num(&total["c2"]), num(&total["c3"])), (d("230"), d("40"), d("190")));
    assert!(total["c4"].is_null() && total["c5"].is_null(), "{total}");
    // Row by row, a worked-out column filters and lists like any other.
    let lines = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","calcs":def["calcs"],"columns":[{"key":"number"},{"key":"net_base"},{"key":"=after"}],
        "filters":[{"key":"customer","op":"starts","value":"Cust"},{"key":"=after","op":"ge","value":"80"}]})).await;
    let kept: Vec<_> = rows(&lines).into_iter().filter(|x| x["_style"].is_null()).collect();
    assert_eq!(kept.len(), 2, "100 less 10, and 100 less 20: {lines}");
    assert!(kept.iter().all(|x| num(&x["c2"]) >= d("80")));
    // Nothing divides by nothing: it is left empty rather than failing.
    let none = w.c.post("/api/designer/run", json!({"dataset":"sales_invoices","calcs":[{"key":"z","label":"Over nothing","left":"net_base","op":"div","value":"0"}],"columns":[{"key":"number"},{"key":"=z"}],"filters":only})).await;
    assert!(rows(&none).iter().filter(|x| x["_style"].is_null()).all(|x| x["c1"].is_null()), "{none}");
    // What can't be worked out is refused, and nothing typed becomes part of the query.
    for calcs in [
        json!([{"key":"a","label":"A","left":"net_base","op":"mul","right":"=b"},{"key":"b","label":"B","left":"net_base","op":"mul","right":"=a"}]),
        json!([{"key":"a","label":"A","left":"=a","op":"add","value":"1"}]),
        json!([{"key":"a","label":"A","left":"customer","op":"add","value":"1"}]),
        json!([{"key":"a","label":"A","left":"net_base","op":"power","value":"2"}]),
        json!([{"key":"a","label":"A","left":"net_base","op":"mul","value":"2); drop table invoices; --"}]),
        json!([{"key":"a","label":"A","left":"net_base); drop table invoices; --","op":"mul","value":"2"}]),
        json!([{"key":"a b","label":"A","left":"net_base","op":"mul","value":"2"}]),
        json!([{"key":"a","label":"","left":"net_base","op":"mul","value":"2"}]),
        json!([{"key":"a","label":"A","left":"net_base","op":"mul"}]),
        json!([{"key":"t","label":"T","left":"net_base","op":"div","right":"qty","of_totals":true},{"key":"a","label":"A","left":"=t","op":"mul","value":"2"}]),
    ] {
        let last = calcs.as_array().unwrap().last().unwrap()["key"].as_str().unwrap().to_string();
        let (s, m) = w.c.call("POST", "/api/designer/run", Some(json!({"dataset":"sales_invoices","calcs":calcs,"columns":[{"key":"customer"},{"key":format!("={last}")}]}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{calcs}: {m}");
    }
    for bad in [json!({"filters":[{"key":"=each","op":"gt","value":"1"}]}), json!({"columns":[{"key":"=gone"}]}), json!({"pivot":{"row":"customer","column":"type","value":"=each"}})] {
        let mut dd = def.clone();
        for (k, v) in bad.as_object().unwrap() {
            dd[k] = v.clone();
        }
        assert_eq!(w.c.call("POST", "/api/designer/run", Some(dd)).await.0, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    // A worked-out column is only for someone who may see every column it rests on, however many steps down.
    w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"2","unit_price":"20"}]})).await;
    let hidden = json!({"dataset":"screen:sales_orders","calcs":[{"key":"x","label":"Doubled","left":"total","op":"mul","value":"2"},{"key":"y","label":"And one","left":"=x","op":"add","value":"1"}],"columns":[{"key":"number"},{"key":"=y"}]});
    assert_eq!(w.c.call("POST", "/api/designer/run", Some(hidden.clone())).await.0, StatusCode::OK);
    let (mut no_total, _) = crate::access::with_perms(&st, &mut w.c, json!(["sales.*","reports.*","field:sales_orders.total=none"])).await;
    assert_eq!(no_total.call("POST", "/api/designer/run", Some(json!({"dataset":"screen:sales_orders","columns":[{"key":"number"}]}))).await.0, StatusCode::OK);
    assert_eq!(no_total.call("POST", "/api/designer/run", Some(hidden)).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn delivery_notes_statements_and_reminders_print_on_the_companys_own_page_too() {
    let st = state().await;
    let mut w = world(&st).await;
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    let page = |heading: &str, top: Value, cols: [&str; 3], foot: Value| json!({"margin": 40, "bands": {
        "page_header": {"height": 60, "items": [{"kind":"text","text":heading,"x":0,"y":0,"w":300,"h":16,"size":12,"bold":true}, {"kind":"field","key":"@doc.title","x":0,"y":20,"w":200,"h":12},
            {"kind":"field","key":"@doc.number","x":300,"y":0,"w":200,"h":12,"align":"right"}, {"kind":"field","key":"@doc.party","x":0,"y":36,"w":300,"h":12}]},
        "report_header": {"height": 40, "items": top},
        "detail": {"height": 16, "items": [{"kind":"field","key":cols[0],"x":0,"y":2,"w":150,"h":12}, {"kind":"field","key":cols[1],"x":160,"y":2,"w":150,"h":12,"grow":true}, {"kind":"field","key":cols[2],"x":400,"y":2,"w":100,"h":12,"align":"right"}]},
        "report_footer": {"height": 30, "items": foot}}});
    let put = |doc: &str, l: &Value| (format!("/api/admin/document-layouts/{doc}"), json!({"layout": l}));

    // A delivery note. While the shipment is being picked it is the warehouse's pick list, on the standard page.
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    w.stock_in(&widget, "10", "10").await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"warehouse_id":wh,"reference":"THEIR-55","lines":[{"item_id":widget,"qty":"3"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let note = page("Our delivery heading", json!([{"kind":"field","key":"@doc.reference","x":0,"y":0,"w":200,"h":12}, {"kind":"field","key":"@doc.warehouse","x":250,"y":0,"w":200,"h":12}]), ["sku", "description", "qty"], json!([{"kind":"text","text":"Signed for","x":0,"y":4,"w":100,"h":12}]));
    let (path, body) = put("delivery_note", &note);
    let (s, m) = w.c.call("PUT", &path, Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (_, _, picking) = crate::external::get_bytes(&w.c, &format!("/api/pdf/shipments/{sh}")).await;
    let picking = pdf_text(picking);
    assert!(picking.contains(&hex("Pick list")) && !picking.contains(&hex("Our delivery heading")), "a pick list stays as it was");
    w.c.act("shipments", &sh, "release", json!({})).await;
    let (s, _, sent) = crate::external::get_bytes(&w.c, &format!("/api/pdf/shipments/{sh}")).await;
    assert_eq!(s, StatusCode::OK);
    let sent = pdf_text(sent);
    let sku = w.c.read("items", &widget).await["sku"].as_str().unwrap().to_string();
    for want in ["Our delivery heading", "Delivery note", "Customer One", "THEIR-55", sku.as_str(), "Signed for"] {
        assert!(sent.contains(&hex(want)), "the delivery note says {want}");
    }
    assert!(!sent.contains(&hex("Received by")), "and the standard page is gone");
    // A delivery note has no prices to show, whatever the page asks for.
    let mut priced = note.clone();
    priced["bands"]["detail"]["items"][2]["key"] = json!("amount");
    let (path, body) = put("delivery_note", &priced);
    assert_eq!(w.c.call("PUT", &path, Some(body)).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // A statement: the same figures as the standard one, on the company's page.
    let today = chrono::Local::now().date_naive();
    let due = today - chrono::Duration::days(40);
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"date":due,"due_date":due,"lines":[{"description":"Oak shelf","qty":"2","unit_price":"50"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let invoice = w.c.read("ar_invoices", &inv).await;
    let (number, total) = (invoice["number"].as_str().unwrap().to_string(), crate::support::num(&invoice["total"]));
    let owed = keelson::documents::fmt_money(total, 2);
    let (_, _, standard) = crate::external::get_bytes(&w.c, &format!("/api/pdf/statement/{}", w.customer)).await;
    let standard = pdf_text(standard);
    assert!(standard.contains(&hex(&owed)) && standard.contains(&hex("Balance due")), "the standard statement");
    let stmt = page("Our statement heading", json!([{"kind":"field","key":"@doc.from","x":0,"y":0,"w":100,"h":12}, {"kind":"field","key":"@doc.to","x":120,"y":0,"w":100,"h":12}]), ["number", "kind", "balance"],
        json!([{"kind":"text","text":"You owe","x":300,"y":4,"w":90,"h":12}, {"kind":"field","key":"@doc.total","x":400,"y":4,"w":100,"h":12,"align":"right"}]));
    let (path, body) = put("statement", &stmt);
    let (s, m) = w.c.call("PUT", &path, Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (s, _, own) = crate::external::get_bytes(&w.c, &format!("/api/pdf/statement/{}", w.customer)).await;
    assert_eq!(s, StatusCode::OK);
    let own = pdf_text(own);
    for want in ["Our statement heading", "Statement", "Customer One", number.as_str(), "Opening balance", "Closing balance", "You owe", owed.as_str()] {
        assert!(own.contains(&hex(want)), "the statement says {want}");
    }
    assert!(!own.contains(&hex("Balance due")));
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/statement/preview.pdf", Some(json!({"layout":stmt}))).await.0, StatusCode::OK);

    // A reminder letter: its words take the room they need, and the list of what is late follows them.
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/reminder_letter/preview.pdf", Some(json!({"layout":stmt.clone()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a statement's page isn't a letter's, and there is no letter yet");
    let letter = page("Our reminder heading", json!([{"kind":"field","key":"@doc.subject","x":0,"y":0,"w":400,"h":12,"bold":true}, {"kind":"field","key":"@doc.body","x":0,"y":14,"w":60,"h":12,"grow":true}, {"kind":"text","text":"What is late","x":0,"y":28,"w":200,"h":12}]),
        ["number", "due_date", "days_late"], json!([{"kind":"field","key":"@doc.total","x":400,"y":4,"w":100,"h":12,"align":"right"}]));
    let (path, body) = put("reminder_letter", &letter);
    let (s, m) = w.c.call("PUT", &path, Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    w.c.post("/api/r/dunning_letters/actions/run", json!({"date":today})).await;
    let list = w.c.get("/api/r/dunning_letters").await;
    let id = list["rows"][0]["id"].as_str().unwrap().to_string();
    let (s, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/dunning_letters/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    let text = pdf_text(bytes);
    for want in ["Our reminder heading", "Reminder", "Customer One", "What is late", number.as_str(), "40", owed.as_str()] {
        assert!(text.contains(&hex(want)), "the reminder says {want}");
    }
    assert!(!text.contains(&hex("How to pay")));
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/reminder_letter/preview.pdf", Some(json!({"layout":letter}))).await.0, StatusCode::OK);
    assert_eq!(w.c.call("DELETE", "/api/admin/document-layouts/reminder_letter", None).await.0, StatusCode::OK);
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/dunning_letters/{id}")).await;
    assert!(!pdf_text(bytes).contains(&hex("Our reminder heading")), "and taking the page away puts the standard letter back");
}

#[tokio::test]
async fn a_payment_tells_the_other_side_what_it_covered() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    // Two bills, 200 and 50, and 300 paid: 250 settles them and 50 is left over.
    let big = w.c.make("ap_bills", json!({"party_id":w.vendor,"reference":"THEIRS-9","lines":[{"description":"Timber","qty":"1","unit_price":"200"}]})).await;
    let small = w.c.make("ap_bills", json!({"party_id":w.vendor,"reference":"THEIRS-12","lines":[{"description":"Glue","qty":"1","unit_price":"50"}]})).await;
    for b in [&big, &small] {
        w.c.act("ap_bills", b, "release", json!({})).await;
    }
    let big_no = w.c.read("ap_bills", &big).await["number"].as_str().unwrap().to_string();
    let pay = w.c.make("ap_payments", json!({"party_id":w.vendor,"bank_account_id":w.bank,"amount":"300","reference":"BACS 42","lines":[{"invoice_id":big,"amount":"200","discount":0},{"invoice_id":small,"amount":"50","discount":0}]})).await;
    assert_eq!(w.c.call("GET", &format!("/api/pdf/ap_payments/{pay}"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to tell anyone until it is released");
    w.c.act("ap_payments", &pay, "release", json!({})).await;
    let (s, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ap_payments/{pay}")).await;
    assert_eq!(s, StatusCode::OK);
    let text = pdf_text(bytes);
    for want in ["Remittance advice", "Paid to", "Vendor One", "BACS 42", big_no.as_str(), "THEIRS-9", "THEIRS-12", "200.00", "50.00", "300.00", "Not yet set against an invoice"] {
        assert!(text.contains(&hex(want)), "the remittance advice says {want}");
    }
    // Taken back off one bill, that bill is no longer on it and more is left over.
    w.c.act("ap_payments", &pay, "undo", json!({"invoice_id":small,"date":chrono::Local::now().date_naive()})).await;
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ap_payments/{pay}")).await;
    let text = pdf_text(bytes);
    assert!(text.contains(&hex("THEIRS-9")) && !text.contains(&hex("THEIRS-12")) && text.contains(&hex("100.00")), "only what it still settles");
    // Emailed to the vendor with the page attached.
    let m = w.c.act("ap_payments", &pay, "email", json!({"to":"accounts@vendor.example"})).await;
    assert_eq!(m["message"], "Sent to accounts@vendor.example.");
    let sent = outbox.lock().unwrap().last().unwrap().clone();
    assert_eq!(sent.to, "accounts@vendor.example");
    assert!(sent.subject.starts_with("Remittance advice PAY-") && sent.body.contains("300.00"), "{} / {}", sent.subject, sent.body);
    assert!(sent.attachment.unwrap().1.starts_with(b"%PDF"));

    // A customer's receipt shows the discount they took: 1000 less 2% settled with 980.
    let terms = w.c.make("payment_terms", json!({"code":"2-10","name":"2% 10 net 30","net_days":30,"discount_days":10,"discount_percent":"2"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"terms_id":terms,"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let rcpt = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"980","lines":[{"invoice_id":inv,"amount":"980","discount":"20"}]})).await;
    w.c.act("ar_payments", &rcpt, "release", json!({})).await;
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_payments/{rcpt}")).await;
    let text = pdf_text(bytes);
    for want in ["Receipt", "Received from", "Customer One", "1,000.00", "20.00", "980.00"] {
        assert!(text.contains(&hex(want)), "the receipt says {want}");
    }
    assert!(!text.contains(&hex("Not yet set against an invoice")), "nothing is left over");

    // The company's own page for one, and the other stays as it was.
    let layout = json!({"margin": 40, "bands": {
        "page_header": {"height": 40, "items": [{"kind":"text","text":"Our payment heading","x":0,"y":0,"w":300,"h":16,"size":12}, {"kind":"field","key":"@doc.party","x":0,"y":20,"w":300,"h":12}]},
        "detail": {"height": 16, "items": [{"kind":"field","key":"reference","x":0,"y":2,"w":150,"h":12}, {"kind":"field","key":"paid","x":400,"y":2,"w":100,"h":12,"align":"right"}]},
        "report_footer": {"height": 40, "items": [{"kind":"field","key":"@doc.total","x":400,"y":4,"w":100,"h":12,"align":"right"}, {"kind":"field","key":"@doc.unapplied","x":100,"y":20,"w":400,"h":12,"align":"right"}]}}});
    let (s, m) = w.c.call("PUT", "/api/admin/document-layouts/remittance", Some(json!({"layout":layout.clone()}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ap_payments/{pay}")).await;
    let text = pdf_text(bytes);
    for want in ["Our payment heading", "Vendor One", "THEIRS-9", "200.00", "300.00", "Not yet set against an invoice: 100.00"] {
        assert!(text.contains(&hex(want)), "the company's remittance page says {want}");
    }
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_payments/{rcpt}")).await;
    assert!(!pdf_text(bytes).contains(&hex("Our payment heading")));
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/receipt/preview.pdf", Some(json!({"layout":layout}))).await.0, StatusCode::OK);
    // Reversed, it says so.
    w.c.act("ar_payments", &rcpt, "undo", json!({"date":chrono::Local::now().date_naive()})).await;
    w.c.act("ar_payments", &rcpt, "void", json!({"date":chrono::Local::now().date_naive()})).await;
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_payments/{rcpt}")).await;
    assert!(pdf_text(bytes).contains(&hex("VOID: this payment was reversed.")));
    // Someone who can't see vendor payments can't have the page either.
    let (mut seller, _) = join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.call("GET", &format!("/api/pdf/ap_payments/{pay}"), None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn payslips_print_on_the_companys_own_page_one_person_to_a_page() {
    let st = state().await;
    let mut w = world(&st).await;
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.make("payroll_employees", json!({"code":"E1","name":"Morag Bell","annual_salary":"36000","tax_code":"1257L"})).await;
    w.c.make("payroll_employees", json!({"code":"E2","name":"Idris Cole","annual_salary":"24000","tax_code":"1257L"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":"2026-04-30","bank_account_id":w.bank})).await;
    let layout = json!({"margin": 40, "bands": {
        "page_header": {"height": 50, "items": [{"kind":"text","text":"Our payslip heading","x":0,"y":0,"w":300,"h":16,"size":12}, {"kind":"field","key":"@doc.party","x":0,"y":20,"w":300,"h":12}, {"kind":"field","key":"@page","x":300,"y":20,"w":200,"h":12,"align":"right"}]},
        "detail": {"height": 16, "items": [{"kind":"field","key":"description","x":0,"y":2,"w":300,"h":12}, {"kind":"field","key":"amount","x":400,"y":2,"w":100,"h":12,"align":"right"}]},
        "report_footer": {"height": 50, "items": [{"kind":"text","text":"Take home","x":300,"y":4,"w":90,"h":12}, {"kind":"field","key":"@doc.total","x":400,"y":4,"w":100,"h":12,"align":"right"}, {"kind":"field","key":"@doc.employer_paid","x":0,"y":22,"w":500,"h":12,"grow":true}]}}});
    let (s, m) = w.c.call("PUT", "/api/admin/document-layouts/payslip", Some(json!({"layout":layout.clone()}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(w.c.call("GET", &format!("/api/pdf/pay_runs/{run}"), None).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not before the run is released");
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/payslip/preview.pdf", Some(json!({"layout":layout.clone()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let (s, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pay_runs/{run}")).await;
    assert_eq!(s, StatusCode::OK);
    let text = pdf_text(bytes);
    assert_eq!(text.matches(&hex("Our payslip heading")).count(), 2, "a page each");
    assert_eq!(text.matches(&hex("Page 1 of 1")).count(), 2, "and each numbers its own pages");
    // The same figures as the report on screen: 36,000 a year is 3,000 a month, taxed 390.20 on code 1257L.
    let slips = w.c.report("payslips", &format!("run_id={run}")).await;
    assert_eq!(num(&slips.iter().find(|r| r["item"] == "Income tax").unwrap()["amount"]), d("-390.20"));
    for want in ["Morag Bell", "Idris Cole", "Gross pay", "3,000.00", "2,000.00", "Income tax", "-390.20", "Take home", "Paid by employer"] {
        assert!(text.contains(&hex(want)), "the payslips say {want}");
    }
    let row = w.c.read("pay_runs", &run).await;
    for l in row["lines"].as_array().unwrap() {
        assert!(text.contains(&hex(&keelson::documents::fmt_money(num(&l["net"]), 2))), "each person's take-home pay is as the run worked it out");
    }
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/payslip/preview.pdf", Some(json!({"layout":layout}))).await.0, StatusCode::OK);
    assert_eq!(w.c.call("DELETE", "/api/admin/document-layouts/payslip", None).await.0, StatusCode::OK);
    let (_, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pay_runs/{run}")).await;
    let text = pdf_text(bytes);
    assert!(!text.contains(&hex("Our payslip heading")) && text.contains(&hex("Net pay")), "the standard payslip again");
}

#[tokio::test]
async fn a_payment_run_emails_every_vendor_what_it_paid_them() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let with = w.c.make("vendors", json!({"code":"VE","name":"Emailed Vendor","email":"ledger@emailed.example"})).await;
    let without = w.c.make("vendors", json!({"code":"VN","name":"Silent Vendor"})).await;
    for (v, what, price) in [(&with, "Paint", "80"), (&with, "Brushes", "20"), (&without, "Rags", "30")] {
        let b = w.c.make("ap_bills", json!({"party_id":v,"date":today,"due_date":today,"reference":format!("REF-{what}"),"lines":[{"description":what,"qty":"1","unit_price":price}]})).await;
        w.c.act("ap_bills", &b, "release", json!({})).await;
    }
    let bank = w.bank.clone();
    w.c.post("/api/r/payment_runs/actions/propose", json!({"bank_account_id":bank,"date":today,"through":today})).await;
    let id = w.c.get("/api/r/payment_runs?limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(w.c.act_raw("payment_runs", &id, "email_remittances", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing has been paid until the run is released");
    w.c.act("payment_runs", &id, "release", json!({})).await;
    let before = outbox.lock().unwrap().len();
    let m = w.c.act("payment_runs", &id, "email_remittances", json!({})).await;
    assert_eq!(m["message"], "Sent 1 remittance advice. No email address for: Silent Vendor.");
    let mail = outbox.lock().unwrap().clone();
    assert_eq!(mail.len(), before + 1);
    let sent = mail.last().unwrap();
    // One payment covers both of that vendor's bills: 80 + 20.
    assert_eq!(sent.to, "ledger@emailed.example");
    assert!(sent.body.contains("100.00"), "{}", sent.body);
    let page = String::from_utf8_lossy(&sent.attachment.as_ref().unwrap().1).to_string();
    assert!(page.contains(&hex("REF-Paint")) && page.contains(&hex("REF-Brushes")) && !page.contains(&hex("REF-Rags")), "a vendor is told about their own bills only");
    // Someone who may not post payments can't send them.
    let (mut seller, _) = join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.act_raw("payment_runs", &id, "email_remittances", json!({})).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_pension_letter_keeps_its_words_on_the_companys_own_page() {
    let st = state().await;
    let mut w = world(&st).await;
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.make("payroll_employees", json!({"code":"E1","name":"Morag Bell","annual_salary":"36000","tax_code":"1257L","date_of_birth":"1990-01-01"})).await;
    let m = w.c.post("/api/r/pension_letters/actions/enrol_due", json!({"date":"2026-04-10"})).await;
    assert!(m["message"].as_str().unwrap().contains("Enrolled 1"), "{m}");
    let id = w.c.get("/api/r/pension_letters?limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    let (_, _, standard) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pension_letters/{id}")).await;
    assert!(pdf_text(standard).contains(&hex("Your workplace pension")));
    let layout = json!({"margin": 40, "bands": {
        "page_header": {"height": 40, "items": [{"kind":"text","text":"Our pension heading","x":0,"y":0,"w":300,"h":16,"size":12}, {"kind":"field","key":"@doc.party","x":0,"y":20,"w":300,"h":12}]},
        "report_header": {"height": 60, "items": [{"kind":"field","key":"@doc.body","x":0,"y":0,"w":500,"h":12,"grow":true}, {"kind":"text","text":"Ask the office if anything is unclear","x":0,"y":20,"w":400,"h":12}]},
        "report_footer": {"height": 20, "items": []}}});
    let mut with_lines = layout.clone();
    with_lines["bands"]["detail"] = json!({"height": 16, "items": [{"kind":"field","key":"amount","x":0,"y":0,"w":50,"h":10}]});
    assert_eq!(w.c.call("PUT", "/api/admin/document-layouts/pension_letter", Some(json!({"layout":with_lines}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a letter has no lines");
    let (s, m) = w.c.call("PUT", "/api/admin/document-layouts/pension_letter", Some(json!({"layout":layout.clone()}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (s, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pension_letters/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    let text = pdf_text(bytes);
    for want in ["Our pension heading", "Morag Bell", "has enrolled you into its workplace pension", "You can opt out within one month", "Ask the office if anything is unclear"] {
        assert!(text.contains(&hex(want)), "the pension letter says {want}");
    }
    assert_eq!(w.c.call("POST", "/api/admin/document-layouts/pension_letter/preview.pdf", Some(json!({"layout":layout}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_vendors_statement_is_checked_against_the_bills_on_the_books() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let mut bill = async |reference: &str, price: &str, date: chrono::NaiveDate| {
        let b = w.c.make("ap_bills", json!({"party_id":w.vendor,"date":date,"reference":reference,"lines":[{"description":"Goods","qty":"1","unit_price":price}]})).await;
        w.c.act("ap_bills", &b, "release", json!({})).await;
        b
    };
    let then = today - chrono::Duration::days(20);
    let stated = today - chrono::Duration::days(10);
    bill("INV-1", "100", then).await;
    bill("INV-2", "250", then).await;
    let paid = bill("INV-3", "40", then).await;
    bill("INV-4", "60", then).await;
    bill("INV-5", "999", today + chrono::Duration::days(5)).await;
    let pay = w.c.make("ap_payments", json!({"party_id":w.vendor,"bank_account_id":w.bank,"amount":"40","lines":[{"invoice_id":paid,"amount":"40","discount":0}]})).await;
    w.c.act("ap_payments", &pay, "release", json!({})).await;
    // Their statement, dated ten days ago: one right (typed loosely), one 25 more than our bill, one we have paid since, one we have never seen.
    // They did not list INV-4, and their balance of 500 is not what the lines add up to (430).
    let s = w.c.make("vendor_statements", json!({"party_id":w.vendor,"date":stated,"closing_balance":"500","lines":[
        {"reference":" inv-1","amount":"100"}, {"reference":"INV-2","amount":"275"}, {"reference":"INV-3","amount":"40"}, {"reference":"INV-9","amount":"15"}]})).await;
    // On the statement's date INV-3 was still unpaid, so it agrees: they say 430, we say 100 + 250 + 40 + 60 = 450.
    let then_rows = w.c.report("vendor_statement_check", &format!("statement_id={s}")).await;
    let at = |r: &str| then_rows.iter().find(|x| x["reference"].as_str().map(str::trim) == Some(r)).unwrap_or_else(|| panic!("{r} in {then_rows:?}"));
    assert_eq!((at("INV-3")["result"].as_str().unwrap(), num(&at("INV-3")["we"])), ("Agrees", d("40")));
    assert_eq!((num(&at("Total")["they"]), num(&at("Total")["we"]), num(&at("Total")["difference"])), (d("430"), d("450"), d("-20")));
    assert_eq!(at("INV-2")["result"], "Amounts differ");
    // As things stand today, the payment made since shows.
    let rows = w.c.report("vendor_statement_check", &format!("statement_id={s}&today=true")).await;
    let row = |r: &str| rows.iter().find(|x| x["reference"].as_str().map(str::trim) == Some(r)).unwrap_or_else(|| panic!("{r} in {rows:?}"));
    assert_eq!(row("inv-1")["result"], "Agrees");
    assert_eq!((row("INV-2")["result"].as_str().unwrap(), num(&row("INV-2")["we"]), num(&row("INV-2")["difference"])), ("Amounts differ", d("250"), d("25")));
    assert_eq!((row("INV-3")["result"].as_str().unwrap(), num(&row("INV-3")["difference"])), ("Paid or settled on our books", d("40")));
    assert_eq!((row("INV-9")["result"].as_str().unwrap(), num(&row("INV-9")["difference"])), ("Not on our books", d("15")));
    assert_eq!((row("INV-4")["result"].as_str().unwrap(), num(&row("INV-4")["we"]), num(&row("INV-4")["difference"])), ("Not on their statement", d("60"), d("-60")));
    assert!(!rows.iter().any(|x| x["reference"] == "INV-5"), "a bill dated after the statement isn't expected on it");
    // They say 430; we say 100 + 250 + 0 + 60 = 410; the differences above come to the same 20.
    let total = row("Total");
    assert_eq!((num(&total["they"]), num(&total["we"]), num(&total["difference"]), total["result"].as_str().unwrap()), (d("430"), d("410"), d("20"), "Does not agree"));
    // The balance is set against everything the books say is owed, so a statement that doesn't itemise still gets an answer.
    let balance = row("Balance the statement shows");
    assert_eq!((num(&balance["they"]), num(&balance["we"]), num(&balance["difference"]), balance["result"].as_str().unwrap()), (d("500"), d("410"), d("90"), "Does not agree with what the books say is owed"));
    assert_eq!(num(&row("Lines entered")["difference"]), d("70"), "and the lines keyed in fall 70 short of the statement's own balance");
    // A statement whose balance is right agrees on it, whatever its lines say.
    let right = w.c.make("vendor_statements", json!({"party_id":w.vendor,"date":stated,"closing_balance":"450","lines":[{"reference":"INV-1","amount":"100"}]})).await;
    let rows = w.c.report("vendor_statement_check", &format!("statement_id={right}")).await;
    assert_eq!(rows.iter().find(|x| x["reference"] == "Balance the statement shows").unwrap()["result"], "Agrees with what the books say is owed");
    // Nothing was posted by looking.
    assert_books_balance(&mut w.c).await;
    // Only people who can see payables, and only this company.
    let (mut seller, _) = join(&st, &mut w.c, "Sales").await;
    assert_eq!(seller.call("GET", &format!("/api/reports/vendor_statement_check?statement_id={s}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(seller.call("GET", "/api/r/vendor_statements", None).await.0, StatusCode::FORBIDDEN);
    let mut other = world(&st).await;
    assert_eq!(other.c.call("GET", &format!("/api/reports/vendor_statement_check?statement_id={s}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn receipts_for_a_day_go_to_everyone_who_paid_that_day() {
    let mut st = state().await;
    let outbox = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let with = w.c.make("customers", json!({"code":"CE","name":"Emailed Customer","email":"pay@emailed.example"})).await;
    let without = w.c.make("customers", json!({"code":"CN","name":"Silent Customer"})).await;
    for (who, amount, date) in [(&with, "70", today), (&without, "15", today), (&with, "999", yesterday)] {
        let p = w.c.make("ar_payments", json!({"party_id":who,"bank_account_id":w.bank,"date":date,"amount":amount})).await;
        w.c.act("ar_payments", &p, "release", json!({})).await;
    }
    w.c.make("ar_payments", json!({"party_id":with,"bank_account_id":w.bank,"date":today,"amount":"5"})).await;
    let before = outbox.lock().unwrap().len();
    let m = w.c.post("/api/r/ar_payments/actions/email_receipts", json!({"date":today})).await;
    assert_eq!(m["message"], "Sent 1 receipt. No email address for: Silent Customer.");
    let mail = outbox.lock().unwrap().clone();
    assert_eq!(mail.len(), before + 1, "not yesterday's, and not the one still a draft");
    assert_eq!(mail.last().unwrap().to, "pay@emailed.example");
    assert!(mail.last().unwrap().body.contains("70.00"));
    let (s, m) = w.c.call("POST", "/api/r/ar_payments/actions/email_receipts", Some(json!({"date":today - chrono::Duration::days(30)}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert_eq!(w.c.call("POST", "/api/r/ap_payments/actions/email_receipts", Some(json!({"date":today}))).await.0, StatusCode::NOT_FOUND, "vendors are told by remittance advice");
}

#[tokio::test]
async fn an_invoice_in_another_currency_says_its_vat_in_the_companys_own() {
    let pdf_text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).to_string();
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    w.c.make("exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.85"})).await;
    let (customer, std) = (w.customer.clone(), w.c.lookup_id("tax_codes", "STD").await);
    let sold = w.c.lookup_id("accounts", "4000").await;
    let mut page = async |currency: &str, tax: bool| {
        let line = json!({"description":"Work","qty":"1","unit_price":"33.33","account_id":sold,"tax_code_id":if tax { json!(std) } else { json!(null) }});
        let id = w.c.make("ar_invoices", json!({"party_id":customer,"currency":currency,"date":today,"lines":[line.clone(), line]})).await;
        let (s, _, draft) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{id}")).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!pdf_text(draft).contains(&hex("In GBP, for VAT")), "the rate isn't settled until it is released");
        w.c.act("ar_invoices", &id, "release", json!({})).await;
        let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{id}")).await;
        assert_eq!(s, StatusCode::OK);
        pdf_text(pdf)
    };
    // 6.67 of VAT on each line, 5.67 in pounds: as it was posted, line by line.
    assert!(page("EUR", true).await.contains(&hex("In GBP, for VAT: 56.66 net at 20%, VAT 11.34.")));
    assert!(!page("EUR", false).await.contains(&hex("In GBP, for VAT")), "no VAT, nothing to say");
    assert!(!page("GBP", true).await.contains(&hex("In GBP, for VAT")));
    // What the customer accounts for themselves isn't among what was charged.
    let rc = w.c.make("tax_codes", json!({"code":"RC","name":"Reverse charge","rate":"20","reverse_charge":true})).await;
    let line = |tax: &str| json!({"description":"Work","qty":"1","unit_price":"100","account_id":sold,"tax_code_id":tax});
    let id = w.c.make("ar_invoices", json!({"party_id":customer,"currency":"EUR","date":today,"lines":[line(&std), line(&rc)]})).await;
    w.c.act("ar_invoices", &id, "release", json!({})).await;
    let pdf = pdf_text(crate::external::get_bytes(&w.c, &format!("/api/pdf/ar_invoices/{id}")).await.2);
    assert!(pdf.contains(&hex("In GBP, for VAT: 85.00 net at 20%, VAT 17.00.")), "{pdf}");
}
