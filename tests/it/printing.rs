use crate::support::*;
use axum::http::StatusCode;
use keelson::print_agent::Agent;
use serde_json::{Value, json};
use std::path::PathBuf;

async fn key(w: &mut World, name: &str) -> (String, String) {
    let m = w.c.post("/api/r/print_agents/actions/add", json!({"name":name})).await;
    let text = m.to_string();
    let token = text.split("again: ").nth(1).unwrap().trim_matches(|c: char| c == '"' || c == '}').split('"').next().unwrap().to_string();
    let id = w.c.get(&format!("/api/r/print_agents?search={name}")).await["rows"][0]["id"].as_str().unwrap().to_string();
    (id, token)
}

struct Station {
    token: String,
    printer: String,
}

async fn station(w: &mut World, name: &str, device: &str) -> Station {
    let (agent, token) = key(w, name).await;
    let printer = w.c.make("printers", json!({"name":format!("{name} printer"),"agent_id":agent,"device_name":device})).await;
    Station { token, printer }
}

async fn confirmed_order(w: &mut World) -> String {
    let (party, wh, item) = (w.customer.clone(), w.wh.clone(), w.widget.clone());
    let o = w.c.make("sales_orders", json!({"party_id":party,"warehouse_id":wh,"lines":[{"item_id":item,"qty":"3","unit_price":"10"}]})).await;
    w.c.act("sales_orders", &o, "confirm", json!({})).await;
    o
}

async fn jobs(w: &mut World) -> Vec<Value> {
    w.c.get("/api/r/print_jobs?limit=100").await["rows"].as_array().unwrap().clone()
}

async fn serve(st: &keelson::AppState) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = keelson::router(st.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn agent(base: &str, token: &str, command: &str) -> Agent {
    Agent { base: base.to_string(), token: token.to_string(), command: command.to_string(), http: reqwest::Client::new() }
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("keelson-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

#[tokio::test]
async fn an_order_coming_in_prints_a_pick_list_at_its_warehouse_only() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = station(&mut w, "Bay", "bay_1").await;
    let wh = w.wh.clone();
    let other = w.c.make("warehouses", json!({"code":"W9","name":"Other"})).await;
    w.c.make("print_rules", json!({"print_when":"order_pick_list","warehouse_id":wh,"printer_id":s.printer,"copies":2})).await;
    w.c.make("print_rules", json!({"print_when":"order_pick_list","warehouse_id":other,"printer_id":s.printer})).await;
    // Nothing until it is confirmed: a draft isn't an order yet.
    let (party, item) = (w.customer.clone(), w.widget.clone());
    let draft = w.c.make("sales_orders", json!({"party_id":party,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":"1","unit_price":"10"}]})).await;
    assert_eq!(jobs(&mut w).await.len(), 0);
    let o = confirmed_order(&mut w).await;
    let list = jobs(&mut w).await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["status"], "queued");
    assert_eq!(list[0]["copies"], 2);
    assert!(list[0]["label"].as_str().unwrap().starts_with("Pick list"));
    // Quotes and cancelled orders don't print, and cancelling takes back what hasn't gone.
    w.c.act("sales_orders", &o, "cancel", json!({})).await;
    assert_eq!(jobs(&mut w).await[0]["status"], "cancelled");
    w.c.call("DELETE", &format!("/api/r/sales_orders/{draft}"), None).await;
}

#[tokio::test]
async fn the_agent_prints_what_it_is_given_and_says_how_it_went() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = station(&mut w, "Dock", "dock laser").await;
    w.c.make("print_rules", json!({"print_when":"order_pick_list","printer_id":s.printer,"copies":3})).await;
    confirmed_order(&mut w).await;
    let base = serve(&st).await;
    // The command gets the printer, copies and a real PDF.
    let out = temp("out");
    let script = temp("print.sh");
    std::fs::write(&script, format!("#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\" > {o}.args\ncp \"$3\" {o}.pdf\n", o = out.display())).unwrap();
    let cmd = format!("sh {} {{printer}} {{copies}} {{file}}", script.display());
    assert_eq!(agent(&base, &s.token, &cmd).run_once().await.unwrap(), 1);
    assert_eq!(std::fs::read_to_string(format!("{}.args", out.display())).unwrap().trim(), "dock laser|3");
    assert!(std::fs::read(format!("{}.pdf", out.display())).unwrap().starts_with(b"%PDF"));
    let done = jobs(&mut w).await;
    assert_eq!(done[0]["status"], "printed", "{done:?}");
    assert!(!done[0]["printed_at"].is_null());
    assert!(!w.c.get("/api/r/print_agents").await["rows"][0]["last_seen_at"].is_null());
    assert_eq!(agent(&base, &s.token, &cmd).run_once().await.unwrap(), 0, "it isn't printed twice");
}

#[tokio::test]
async fn a_failing_printer_is_retried_then_shown_and_can_be_sent_again() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = station(&mut w, "Jam", "jam").await;
    w.c.make("print_rules", json!({"print_when":"order_pick_list","printer_id":s.printer})).await;
    confirmed_order(&mut w).await;
    let base = serve(&st).await;
    let script = temp("fail.sh");
    std::fs::write(&script, "#!/bin/sh\necho 'paper jam' >&2\nexit 1\n").unwrap();
    let bad = agent(&base, &s.token, &format!("sh {} {{file}}", script.display()));
    for _ in 0..4 {
        assert_eq!(bad.run_once().await.unwrap(), 1);
        assert_eq!(jobs(&mut w).await[0]["status"], "queued");
    }
    assert_eq!(bad.run_once().await.unwrap(), 1);
    let failed = jobs(&mut w).await;
    assert_eq!(failed[0]["status"], "failed");
    assert!(failed[0]["error"].as_str().unwrap().contains("paper jam"), "{failed:?}");
    assert_eq!(bad.run_once().await.unwrap(), 0, "it stops trying");
    let id = failed[0]["id"].as_str().unwrap().to_string();
    w.c.act("print_jobs", &id, "retry", json!({})).await;
    assert_eq!(agent(&base, &s.token, "true").run_once().await.unwrap(), 1);
    assert_eq!(jobs(&mut w).await[0]["status"], "printed");
    let (code, _) = w.c.act_raw("print_jobs", &id, "cancel", json!({})).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
}

async fn raw(base: &str, method: &str, path: &str, token: Option<&str>) -> reqwest::StatusCode {
    let http = reqwest::Client::new();
    let r = match method {
        "POST" => http.post(format!("{base}{path}")).json(&json!({"ok":true})),
        _ => http.get(format!("{base}{path}")),
    };
    let r = if let Some(t) = token { r.bearer_auth(t) } else { r };
    r.send().await.unwrap().status()
}

#[tokio::test]
async fn an_agent_key_opens_nothing_but_its_own_print_jobs() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = station(&mut w, "Mine", "mine").await;
    w.c.make("print_rules", json!({"print_when":"order_pick_list","printer_id":s.printer})).await;
    confirmed_order(&mut w).await;
    let job = jobs(&mut w).await[0]["id"].as_str().unwrap().to_string();
    let base = serve(&st).await;
    // A second agent in the same company, and one in another company, can't touch it.
    let other = station(&mut w, "Second", "second").await;
    let mut w2 = world(&st).await;
    let foreign = station(&mut w2, "Theirs", "theirs").await;
    let jobs_url = "/api/print-agent/jobs";
    let body = reqwest::Client::new().get(format!("{base}{jobs_url}")).bearer_auth(&s.token).send().await.unwrap().text().await.unwrap();
    assert!(body.contains(&job), "{body}");
    for t in [&other.token, &foreign.token] {
        assert_eq!(raw(&base, "GET", &format!("{jobs_url}/{job}/pdf"), Some(t)).await, reqwest::StatusCode::NOT_FOUND);
        assert_eq!(raw(&base, "POST", &format!("{jobs_url}/{job}/done"), Some(t)).await, reqwest::StatusCode::NOT_FOUND);
    }
    assert_eq!(raw(&base, "GET", jobs_url, None).await, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(raw(&base, "GET", jobs_url, Some("kpa_wrong")).await, reqwest::StatusCode::UNAUTHORIZED);
    // It isn't a sign-in anywhere else, and a sign-in token isn't an agent key.
    assert_eq!(raw(&base, "GET", "/api/r/customers", Some(&s.token)).await, reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(raw(&base, "GET", "/api/me", Some(&s.token)).await, reqwest::StatusCode::UNAUTHORIZED);
    // A replaced key stops at once; the record never shows the key's hash.
    let id = w.c.get("/api/r/print_agents?search=Mine").await["rows"][0]["id"].as_str().unwrap().to_string();
    assert!(w.c.read("print_agents", &id).await.get("token_hash").is_none());
    let fresh = w.c.post("/api/r/print_agents/actions/new_key", json!({"agent_id":id})).await;
    assert!(fresh.to_string().contains("kpa_"));
    assert_eq!(raw(&base, "GET", jobs_url, Some(&s.token)).await, reqwest::StatusCode::UNAUTHORIZED);
    // Another company's agent can't be given a new key.
    let (code, _) = w2.c.call("POST", "/api/r/print_agents/actions/new_key", Some(json!({"agent_id":id}))).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    // Switching an agent off stops it too.
    let mut rec = w2.c.get("/api/r/print_agents").await["rows"][0].clone();
    rec["active"] = json!(false);
    let fid = rec["id"].as_str().unwrap().to_string();
    let (code, m) = w2.c.call("PUT", &format!("/api/r/print_agents/{fid}"), Some(rec)).await;
    assert_eq!(code, StatusCode::OK, "{m}");
    assert_eq!(raw(&base, "GET", jobs_url, Some(&foreign.token)).await, reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invoices_shipments_and_waves_follow_their_rules_and_anything_can_be_sent_by_hand() {
    let st = state().await;
    let mut w = world(&st).await;
    let s = station(&mut w, "Office", "office").await;
    for when in ["order_copy", "shipment_created", "invoice_released"] {
        w.c.make("print_rules", json!({"print_when":when,"printer_id":s.printer})).await;
    }
    let meta = w.c.get("/api/meta").await;
    assert_eq!(meta["features"]["printers"], true);
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "2").await;
    let o = confirmed_order(&mut w).await;
    w.c.act("sales_orders", &o, "create_shipment", json!({})).await;
    let (party, item) = (w.customer.clone(), w.service.clone());
    let inv = w.c.make("ar_invoices", json!({"party_id":party,"lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"5"}]})).await;
    assert_eq!(jobs(&mut w).await.len(), 2, "a draft invoice doesn't print");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let labels: Vec<String> = jobs(&mut w).await.iter().map(|j| j["label"].as_str().unwrap().split(' ').next().unwrap().to_string()).collect();
    for k in ["Order", "Shipment", "Invoice"] {
        assert!(labels.iter().any(|l| l == k), "{labels:?}");
    }
    let base = serve(&st).await;
    assert_eq!(agent(&base, &s.token, "true").run_once().await.unwrap(), 3);
    assert!(jobs(&mut w).await.iter().all(|j| j["status"] == "printed"));
    // By hand.
    let printer = s.printer.clone();
    w.c.act("ar_invoices", &inv, "send_to_printer", json!({"printer_id":printer,"copies":"2"})).await;
    let hand = jobs(&mut w).await.into_iter().find(|j| j["status"] == "queued").unwrap();
    assert_eq!(hand["copies"], 2);
    w.c.act("sales_orders", &o, "send_to_printer", json!({"printer_id":printer})).await;
    let (code, _) = w.c.act_raw("sales_orders", &o, "send_to_printer", json!({"printer_id":printer,"copies":"99"})).await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    // The pick list itself shows what is left to pick.
    let list = jobs(&mut w).await;
    let pick = list.iter().find(|j| j["label"].as_str().unwrap().starts_with("Pick list")).unwrap()["id"].as_str().unwrap().to_string();
    let (code, _, bytes) = crate::external::get_bytes(&w.c, &format!("/api/pdf/print_jobs/{pick}")).await;
    assert_eq!(code, StatusCode::OK);
    assert!(bytes.starts_with(b"%PDF"));
    let text = String::from_utf8_lossy(&bytes);
    let shows = |s: &str| text.contains(&format!("<{}>", s.bytes().map(|b| format!("{b:02X}")).collect::<String>()));
    assert!(shows("W1") && shows("Widget") && shows("3"), "the item and what's left to pick");
    // Voiding isn't releasing.
    let before = jobs(&mut w).await.len();
    w.c.act("ar_invoices", &inv, "void", json!({"date":"2026-11-05"})).await;
    assert_eq!(jobs(&mut w).await.len(), before);
    // No printers, no offer.
    let w2 = world(&st).await;
    let mut c2 = w2.c.clone();
    assert_eq!(c2.get("/api/meta").await["features"]["printers"], false);
}
