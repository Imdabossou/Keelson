use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

struct Flow { new: String, checked: String, done: String, check: String, finish: String }

async fn flow(w: &mut World, role: Option<&Value>) -> Flow {
    let f = w.c.make("workflows", json!({"name":"Review","resource":"sales_orders","lines":[{"name":"New"},{"name":"Checked"},{"name":"Done"}]})).await;
    let row = w.c.read("workflows", &f).await;
    let id = |n: &str| row["lines"].as_array().unwrap().iter().find(|l| l["name"] == n).unwrap()["id"].as_str().unwrap().to_string();
    let (new, checked, done) = (id("New"), id("Checked"), id("Done"));
    let check = w.c.make("workflow_transitions", json!({"workflow_id":f,"from_state":new,"to_state":checked,"label":"Check it"})).await;
    let finish = w.c.make("workflow_transitions", json!({"workflow_id":f,"from_state":checked,"to_state":done,"label":"Finish","role_id":role})).await;
    Flow { new, checked, done, check, finish }
}

#[tokio::test]
async fn records_move_only_along_the_lines_a_company_drew() {
    let st = state().await;
    let mut w = world(&st).await;
    let f = flow(&mut w, None).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    let path = format!("/api/workflow/sales_orders/{so}");
    let at = w.c.get(&path).await;
    assert_eq!(at["stage"], "New", "starts at the first stage: {at}");
    assert_eq!(at["moves"].as_array().unwrap().len(), 1);
    assert_eq!(at["moves"][0]["label"], "Check it");
    // Skipping ahead is refused.
    assert_eq!(w.c.call("POST", &path, Some(json!({"transition_id":f.finish}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.c.call("POST", &path, Some(json!({"transition_id":uuid::Uuid::new_v4()}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.post(&path, json!({"transition_id":f.check,"note":"looks fine"})).await;
    let at = w.c.get(&path).await;
    assert_eq!(at["stage"], "Checked");
    assert_eq!(at["history"][0]["note"], "looks fine");
    assert_eq!(w.c.call("POST", &path, Some(json!({"transition_id":f.check}))).await.0, StatusCode::UNPROCESSABLE_ENTITY, "a stale button says so");
    // Records without a flow say so, and only one flow per screen.
    assert!(w.c.get(&format!("/api/workflow/customers/{}", w.customer)).await["stage"].is_null());
    assert_ne!(w.c.call("POST", "/api/r/workflows", Some(json!({"name":"Two","resource":"sales_orders"}))).await.0, StatusCode::OK);
    // A move cannot point at another workflow's stage, or at itself.
    let other = w.c.make("workflows", json!({"name":"Other","resource":"ar_invoices","lines":[{"name":"X"}]})).await;
    let wf = w.c.read("workflows", &other).await;
    let x = wf["lines"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(w.c.call("POST", "/api/r/workflow_transitions", Some(json!({"workflow_id":other,"from_state":x,"to_state":f.new,"label":"bad"}))).await.0, StatusCode::OK);
    assert_ne!(w.c.call("POST", "/api/r/workflow_transitions", Some(json!({"workflow_id":other,"from_state":x,"to_state":x,"label":"bad"}))).await.0, StatusCode::OK);
    let _ = (&f.checked, &f.done);
}

#[tokio::test]
async fn a_role_can_be_required_and_rules_can_lean_on_the_stage() {
    let st = state().await;
    let mut w = world(&st).await;
    let roles = w.c.get("/api/r/roles?limit=100").await;
    let by = |n: &str| roles["rows"].as_array().unwrap().iter().find(|r| r["name"] == n).unwrap()["id"].clone();
    let (acct, sales) = (by("Accountant"), by("Sales"));
    let f = flow(&mut w, Some(&acct)).await;
    let join = async |w: &mut World, role: &Value| {
        let inv = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
        let mut t = anon(&st);
        t.post("/api/auth/accept-invite", json!({"token":inv["token"],"name":"T","password":"correct-horse-battery"})).await;
        t
    };
    let mut seller = join(&mut w, &sales).await;
    let so = w.c.make("sales_orders", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"1"}]})).await;
    let path = format!("/api/workflow/sales_orders/{so}");
    // Nothing can be confirmed until it has reached Checked.
    w.c.make("automation_rules", json!({"name":"Check first","resource":"sales_orders","action":"confirm","field":"_stage","op":"eq","value":"New","effect":"block","message":"Check this order first."})).await;
    let (s, v) = w.c.act_raw("sales_orders", &so, "confirm", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Check this order"));
    seller.post(&path, json!({"transition_id":f.check})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    // This move belongs to accountants: sales neither sees it nor can make it.
    assert_eq!(seller.get(&path).await["moves"].as_array().unwrap().len(), 0);
    let (s, _) = seller.call("POST", &path, Some(json!({"transition_id":f.finish}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Rules can stop entering a stage, too.
    w.c.make("automation_rules", json!({"name":"Not yet","resource":"sales_orders","action":"enter:Done","field":"status","op":"ne","value":"closed","effect":"block","message":"Close it first."})).await;
    let (s, v) = w.c.call("POST", &path, Some(json!({"transition_id":f.finish}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(w.c.get(&path).await["stage"], "Checked");
    // Another company's records stay out of reach.
    let mut other = company(&st, "GBP").await;
    assert_ne!(other.call("GET", &path, None).await.0, StatusCode::OK);
    assert_ne!(other.call("POST", &path, Some(json!({"transition_id":f.check}))).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_bill_of_material_changes_only_through_an_approved_change_and_keeps_its_past() {
    let st = state().await;
    let mut w = world(&st).await;
    let widget = w.widget.clone();
    let part = w.c.make("items", json!({"sku":"P2","name":"New part","type":"stock"})).await;
    w.stock_in(&widget, "100", "2").await;
    w.stock_in(&part, "100", "5").await;
    let fg = w.c.make("items", json!({"sku":"FG","name":"Made","type":"stock"})).await;
    let bom = w.c.make("boms", json!({"code":"B","item_id":fg,"lines":[{"item_id":widget,"qty":"1"}]})).await;
    assert_eq!(w.c.read("boms", &bom).await["revision"], 1);
    let empty = w.c.make("engineering_changes", json!({"bom_id":bom,"reason":"Nothing"})).await;
    assert_eq!(w.c.act_raw("engineering_changes", &empty, "approve", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let eco = w.c.make("engineering_changes", json!({"bom_id":bom,"reason":"Stronger part","lines":[{"item_id":part,"qty":"2"}]})).await;
    let mo = w.c.make("production_orders", json!({"bom_id":bom,"qty":"1","warehouse_id":w.wh})).await;
    assert_eq!(num(&w.c.read("boms", &bom).await["lines"][0]["qty"]), d("1"), "not until approved");
    w.c.act("engineering_changes", &eco, "approve", json!({})).await;
    let row = w.c.read("boms", &bom).await;
    assert_eq!(row["revision"], 2);
    assert_eq!(row["lines"].as_array().unwrap().len(), 1);
    assert_eq!(row["lines"][0]["item_id"], json!(part));
    assert_eq!(w.c.read("engineering_changes", &eco).await["revision"], 2);
    assert_eq!(w.c.act_raw("engineering_changes", &eco, "approve", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "not twice");
    // An order not yet made uses the new list.
    w.c.act("production_orders", &mo, "complete", json!({})).await;
    assert_eq!(num(&w.c.read("production_orders", &mo).await["total_cost"]), d("10"));
    assert_eq!(num(&w.c.read("items", &widget).await["on_hand"]), d("100"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_scan_sent_twice_counts_once() {
    let st = state().await;
    let mut w = world(&st).await;
    let (widget, wh) = (w.widget.clone(), w.wh.clone());
    w.stock_in(&widget, "5", "1").await;
    let count = w.c.make("stock_counts", json!({"warehouse_id":wh})).await;
    w.c.act("stock_counts", &count, "start", json!({})).await;
    let code = w.c.read("items", &widget).await["sku"].as_str().unwrap().to_string();
    let id = uuid::Uuid::new_v4();
    let first = w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":code,"scan_id":id})).await;
    assert_eq!(num(&first["counted"]), d("1"));
    let again = w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":code,"scan_id":id})).await;
    assert_eq!(again["duplicate"], true);
    let next = w.c.post(&format!("/api/stock-counts/{count}/scan"), json!({"code":code,"scan_id":uuid::Uuid::new_v4()})).await;
    assert_eq!(num(&next["counted"]), d("2"));
}
