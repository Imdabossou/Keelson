use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// A model server that answers whatever it's asked with a page the person may not open, one that doesn't exist and a link
/// of its own, and remembers what it was shown.
async fn stand_in() -> (u16, Arc<Mutex<Vec<String>>>) {
    use axum::{Json, Router, routing::post};
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s = seen.clone();
    let app = Router::new().route("/v1/chat/completions", post(move |Json(b): Json<Value>| {
        let s = s.clone();
        async move {
            s.lock().unwrap().push(b["messages"][0]["content"].as_str().unwrap_or("").to_string());
            let reply = json!({"answer": "Go to r:payroll_employees, or see [this](http://evil.example) and Bills.", "pages": ["r:payroll_employees", "r:ap_bills", "made:up"], "sure": true});
            Json(json!({"choices": [{"message": {"content": reply.to_string()}}]}))
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, seen)
}

fn cfg(st: &keelson::AppState, f: impl FnOnce(&mut keelson::config::Config)) -> keelson::AppState {
    let mut s = st.clone();
    let mut c = (*s.cfg).clone();
    f(&mut c);
    s.cfg = Arc::new(c);
    s
}

async fn someone(st: &keelson::AppState, w: &mut World, perms: Vec<&str>) -> Client {
    let role = w.c.make("roles", json!({"name":format!("Role {}", uuid::Uuid::new_v4()),"perms":perms})).await;
    let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut t = anon(st);
    t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"Someone","password":"correct-horse-battery"})).await;
    t
}

#[tokio::test]
async fn the_assistant_only_ever_links_pages_the_person_can_open() {
    let (port, seen) = stand_in().await;
    let st = cfg(&state().await, |c| {
        c.ai_url = Some(format!("http://127.0.0.1:{port}"));
        c.ai_model = Some("test".into());
    });
    let mut w = world(&st).await;
    let ask = json!({"question":"How do I pay a supplier or an employee?","page":"#/r/ap_bills"});

    // Off until an administrator turns it on.
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], false);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(ask.clone())).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await.0, StatusCode::OK);
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], true);

    let a = w.c.post("/api/assistant", ask.clone()).await;
    let ids: Vec<&str> = a["links"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str()).collect();
    assert!(ids.contains(&"r:ap_bills") && ids.contains(&"r:payroll_employees"), "an administrator can open both: {a}");
    assert!(!ids.contains(&"made:up"), "a page that doesn't exist never shows");
    let text = a["answer"].as_str().unwrap();
    assert!(!text.contains("http") && !text.contains("r:payroll_employees"), "no links of its own, and pages by their names: {text}");
    assert!(text.contains("Payroll employees"));

    // Someone who only sells is never shown other areas, and nothing from them gets through even if the model names them.
    let mut seller = someone(&st, &mut w, vec!["sales.*"]).await;
    let a = seller.post("/api/assistant", ask.clone()).await;
    assert!(a["links"].as_array().unwrap().is_empty(), "{a}");
    let shown = seen.lock().unwrap().last().cloned().unwrap();
    assert!(!shown.contains("r:payroll_employees") && !shown.contains("r:ap_bills") && !shown.contains("page:users"), "the model was only told about what they can open");
    seller.post("/api/assistant", json!({"question":"Where do I enter a sales order?"})).await;
    assert!(seen.lock().unwrap().last().unwrap().contains("r:sales_orders"), "but does hear about their own area");

    // Only staff, and nothing about the model files unless this is someone's own server.
    let s = w.c.get("/api/admin/assistant").await;
    assert_eq!(s["manage"], false);
    assert_eq!(w.c.call("POST", "/api/admin/assistant/download", Some(json!({"model":"qwen3.5-9b"}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(seller.call("PUT", "/api/admin/assistant", Some(json!({"on":false}))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(json!({"question":"x".repeat(600)}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);

    // Another company has it off until its own administrator decides.
    let mut other = company(&st, "GBP").await;
    assert_eq!(other.get("/api/meta").await["features"]["assistant"], false);
}

#[tokio::test]
async fn without_an_engine_there_is_no_assistant() {
    let st = state().await;
    let mut w = world(&st).await;
    assert_eq!(w.c.get("/api/meta").await["features"]["assistant"], false);
    assert_eq!(w.c.call("POST", "/api/assistant", Some(json!({"question":"hello"}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "nothing to answer with");
}

/// A model server for drafting reports: it picks whatever set and columns the test tells it to, allowed or not, answers
/// questions about pages with nothing useful, and remembers everything it was shown.
async fn drafter() -> (u16, Arc<Mutex<Vec<String>>>, Arc<Mutex<(String, Value)>>) {
    use axum::{Json, Router, routing::post};
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let plan: Arc<Mutex<(String, Value)>> = Arc::default();
    let (s, p) = (seen.clone(), plan.clone());
    let app = Router::new().route("/v1/chat/completions", post(move |Json(b): Json<Value>| {
        let (s, p) = (s.clone(), p.clone());
        async move {
            s.lock().unwrap().push(b["messages"][0]["content"].as_str().unwrap_or("").to_string());
            let shape = &b["response_format"]["json_schema"]["schema"]["properties"];
            let (set, build) = p.lock().unwrap().clone();
            let reply = if !shape["set"].is_null() { json!({"set": set}) } else if !shape["columns"].is_null() { build } else { json!({"answer": "Look around.", "pages": [], "sure": false}) };
            Json(json!({"choices": [{"message": {"content": reply.to_string()}}]}))
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, seen, plan)
}

#[tokio::test]
async fn the_assistant_drafts_a_report_only_from_what_the_person_could_build_themselves() {
    let (port, seen, plan) = drafter().await;
    let st = cfg(&state().await, |c| {
        c.ai_url = Some(format!("http://127.0.0.1:{port}"));
        c.ai_model = Some("test".into());
    });
    let mut w = world(&st).await;
    w.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"2","unit_price":"50"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let ask = json!({"question":"Show me sales by customer this month"});
    let build = json!({"title":"Sales by customer","columns":[{"key":"customer","show":"each"},{"key":"net_base","show":"sum"}],"period":"this_month","date_column":"date","filters":[],"sort_by":"net_base","largest_first":true});
    *plan.lock().unwrap() = ("sales_invoices".into(), build.clone());

    let saved_before = w.c.get("/api/r/custom_reports").await["total"].clone();
    let a = w.c.post("/api/assistant", ask.clone()).await;
    let def = a["report"].clone();
    assert_eq!(def["dataset"], "sales_invoices", "{a}");
    assert_eq!(def["columns"], json!([{"key":"customer"},{"key":"net_base","agg":"sum"}]));
    assert_eq!(def["filters"][0]["op"], "between");
    assert_eq!(def["filters"][0]["ask"], true);
    let text = a["answer"].as_str().unwrap();
    assert!(text.starts_with("I have drafted a report from Sales invoice lines, showing customer, total net, base currency, for this month") && text.contains("It finds one row."), "{text}");
    assert!(a["links"].as_array().unwrap().iter().any(|l| l["id"] == "report:sales_by_customer"), "a report already made for this is offered beside the draft: {a}");
    // What it drafted is an ordinary report: the person runs it themselves, and the figure is theirs.
    let out = w.c.post("/api/designer/run", def.clone()).await;
    assert_eq!(num(&out["rows"][0]["c1"]), d("100"), "{out}");
    assert_eq!(w.c.get("/api/r/custom_reports").await["total"], saved_before, "nothing is saved for them");
    // The model was told names of data and columns, and never a word of what is in them.
    let shown = seen.lock().unwrap().join("\n");
    assert!(shown.contains("sales_invoices: Sales invoice lines") && shown.contains("net_base: Net, base currency, money"));
    assert!(!shown.contains("Customer One") && !shown.contains("100"), "no data reaches the model");
    seen.lock().unwrap().clear();

    // Someone who only sells: payables, payroll and the ledger are never named to the model…
    let mut seller = someone(&st, &mut w, vec!["sales.*", "ar.*", "reports.read", "field:sales_orders.reference=none"]).await;
    seller.post("/api/assistant", json!({"question":"Give me a list of vendor bills and pay run totals by employee and ledger account"})).await;
    let shown = seen.lock().unwrap().join("\n");
    for closed in ["purchase_bills", "payroll:", "Pay run lines", "ledger:", "Ledger lines", "screen:ap_bills", "screen:vendors", "screen:purchase_orders", "Vendor bill lines", "gross", "Employer cost"] {
        assert!(!shown.contains(closed), "{closed} was shown to the model");
    }
    // Nor a column a rule closes to them, on a screen they can otherwise use.
    seen.lock().unwrap().clear();
    *plan.lock().unwrap() = ("screen:sales_orders".into(), json!({"columns":[{"key":"number","show":"each"}]}));
    seller.post("/api/assistant", json!({"question":"Give me a list of sales orders"})).await;
    let shown = seen.lock().unwrap().join("\n");
    let orders: Vec<&str> = shown.lines().filter(|l| l.starts_with("screen:sales_orders:")).collect();
    assert!(!orders.is_empty() && orders.iter().all(|l| l.contains("Number") && !l.contains("Customer reference")), "{orders:?}");
    assert!(!shown.contains("reference: Customer reference"), "and it isn't among the columns to choose from");
    // …and if it names them anyway, nothing comes of it: they get directions instead of a report.
    for closed in ["payroll", "purchase_bills", "ledger", "screen:ap_bills", "lines:purchase_orders", "users"] {
        *plan.lock().unwrap() = (closed.into(), json!({"title":"x","columns":[{"key":"employee","show":"each"},{"key":"gross","show":"sum"},{"key":"vendor","show":"each"},{"key":"number","show":"each"}],"period":"none","date_column":"none","filters":[],"sort_by":"none","largest_first":false}));
        let a = seller.post("/api/assistant", json!({"question":"Give me a list of pay run totals by employee"})).await;
        assert!(a["report"].is_null(), "{closed}: {a}");
    }
    // A set they may use, with a column closed to them slipped in: the column is dropped, and so is a filter on it.
    *plan.lock().unwrap() = ("screen:sales_orders".into(), json!({"title":"Orders","columns":[{"key":"number","show":"each"},{"key":"reference","show":"each"}],"period":"none","date_column":"none","filters":[{"key":"reference","test":"starts","value":"S"}],"sort_by":"reference","largest_first":false}));
    let a = seller.post("/api/assistant", json!({"question":"Give me a list of sales orders with their customer reference"})).await;
    assert_eq!(a["report"]["columns"], json!([{"key":"number"}]), "{a}");
    assert!(a["links"].as_array().unwrap().iter().all(|l| !["report:purchases_by_vendor", "report:trial_balance"].contains(&l["id"].as_str().unwrap_or(""))));
    assert_eq!(a["report"]["filters"], json!([]));
    assert!(a["report"].get("sorts").is_none());
    // The same request from the administrator keeps it.
    let a = w.c.post("/api/assistant", json!({"question":"Give me a list of sales orders with their customer reference"})).await;
    assert_eq!(a["report"]["columns"], json!([{"key":"number"},{"key":"reference"}]), "{a}");

    // Asked for something only the customer's record holds, the draft brings that record in beside the order…
    let with_email = json!({"title":"Orders","columns":[{"key":"number","show":"each"},{"key":"j1.email","show":"each"}],"period":"none","date_column":"none","filters":[],"sort_by":"none","largest_first":false});
    *plan.lock().unwrap() = ("screen:sales_orders".into(), with_email.clone());
    seen.lock().unwrap().clear();
    w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1","unit_price":"20"}]})).await;
    let wants = json!({"question":"Give me a list of sales orders with the customer email"});
    let a = w.c.post("/api/assistant", wants.clone()).await;
    assert_eq!(a["report"]["joins"], json!([{"dataset":"screen:customers","left":"party_id","right":"_id","keep_unmatched":true}]), "{a}");
    assert_eq!(a["report"]["columns"], json!([{"key":"number"},{"key":"j1.email"}]));
    assert!(seen.lock().unwrap().join("\n").contains("j1.email: Customer: Email"));
    assert_eq!(w.c.call("POST", "/api/designer/run", Some(a["report"].clone())).await.0, StatusCode::OK);
    // …but never for someone whose role keeps customers shut: the model isn't told of them, and naming them gets nothing.
    let mut no_customers = someone(&st, &mut w, vec!["sales.*", "ar.*", "reports.read", "screen:customers=none"]).await;
    seen.lock().unwrap().clear();
    let a = no_customers.post("/api/assistant", wants).await;
    let shown = seen.lock().unwrap().join("\n");
    assert!(!shown.contains("Customer: ") && !shown.contains("screen:customers"), "nothing of the customers screen is offered");
    // Another record the order points at may stand in where their role allows it (a delivery site has an email
    // too), but the customers screen itself is never what gets brought in, and the draft runs as them.
    assert!(!a["report"].to_string().contains("screen:customers"), "{a}");
    if !a["report"].is_null() {
        assert_eq!(no_customers.call("POST", "/api/designer/run", Some(a["report"].clone())).await.0, StatusCode::OK);
    }

    // Without the right to reports at all, nothing is drafted and the model is only asked for directions.
    seen.lock().unwrap().clear();
    *plan.lock().unwrap() = ("sales_invoices".into(), build.clone());
    let mut plain = someone(&st, &mut w, vec!["sales.*", "ar.*"]).await;
    let a = plain.post("/api/assistant", ask.clone()).await;
    assert!(a["report"].is_null(), "{a}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    // A question about where something is goes straight to directions for everyone.
    seen.lock().unwrap().clear();
    let a = w.c.post("/api/assistant", json!({"question":"Where is the sales by customer report?"})).await;
    assert!(a["report"].is_null());
    assert_eq!(seen.lock().unwrap().len(), 1);
    // A draft that names nothing real is dropped rather than shown.
    *plan.lock().unwrap() = ("sales_invoices".into(), json!({"columns":[{"key":"made_up","show":"each"}]}));
    assert!(w.c.post("/api/assistant", ask.clone()).await["report"].is_null());
    // Another company's assistant drafts over its own data only: the same report there finds nothing.
    let mut other = world(&st).await;
    other.c.call("PUT", "/api/admin/assistant", Some(json!({"on":true}))).await;
    *plan.lock().unwrap() = ("sales_invoices".into(), build);
    let a = other.c.post("/api/assistant", ask).await;
    assert!(a["answer"].as_str().unwrap().contains("It finds no rows"), "{a}");
}

#[tokio::test]
async fn help_is_there_to_read_without_the_assistant_and_follows_each_persons_rights() {
    let st = state().await;
    let mut boss = company(&st, "GBP").await;
    let all = boss.get("/api/help").await["guides"].as_array().unwrap().clone();
    assert!(all.len() >= 30, "every guide, for someone who can open everything");
    let bank = all.iter().find(|g| g["key"] == "bank").unwrap();
    assert!(bank["body"].as_str().unwrap().contains("bank rules"));
    assert!(bank["pages"].as_array().unwrap().iter().any(|p| p["href"] == "#/r/cash_txns" && p["title"] == "Cash transactions"));
    // Someone in sales sees the sales guides, with only the pages they can open, and nothing about payroll.
    let (mut sales, _) = crate::access::with_perms(&st, &mut boss, json!(["sales.read"])).await;
    let theirs = sales.get("/api/help").await["guides"].as_array().unwrap().clone();
    assert!(theirs.len() < all.len());
    assert!(theirs.iter().any(|g| g["key"] == "selling"));
    assert!(!theirs.iter().any(|g| g["key"] == "payroll" || g["key"] == "employees-and-holidays"), "{theirs:?}");
    for g in &theirs {
        for p in g["pages"].as_array().unwrap() {
            assert!(!p["id"].as_str().unwrap().starts_with("r:pay"), "{p}");
        }
    }
}
