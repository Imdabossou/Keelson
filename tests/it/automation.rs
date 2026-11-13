use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// The scheduling pass covers every company, so these tests take turns.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn saved_report(w: &mut World) -> String {
    w.c.make("custom_reports", json!({"name":"Invoices","dataset":"sales_invoices","definition":{"dataset":"sales_invoices","columns":[{"key":"number"},{"key":"customer"}]}})).await
}

fn mail_state(st: &mut keelson::AppState) -> Arc<Mutex<Vec<keelson::mail::Sent>>> {
    let outbox = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    outbox
}

async fn due_now(owner: &sqlx::PgPool, id: &str) {
    sqlx::query("update automation_schedules set next_run_at = now() - interval '1 minute' where id = $1::uuid").bind(id).execute(owner).await.unwrap();
}

#[tokio::test]
async fn schedules_run_when_due_as_the_person_who_set_them_up() {
    let _turn = ONE_AT_A_TIME.lock().await;
    let mut st = state().await;
    let outbox = mail_state(&mut st);
    let mut plain = state().await;
    plain.mailer = keelson::mail::Mailer::None;
    let mut w = world(&plain).await;
    w.c.app = keelson::router(st.clone());
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let report = saved_report(&mut w).await;
    let soon = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();

    // The pass covers every company, and a database used by earlier runs still holds their schedules, which come
    // due again a day later. So this run's mail goes to an address of its own, and only that is counted.
    let boss = format!("boss-{}@t.example", uuid::Uuid::new_v4());
    let mine = |box_: &Arc<Mutex<Vec<keelson::mail::Sent>>>| box_.lock().unwrap().iter().filter(|m| m.to == boss).cloned().collect::<Vec<_>>();
    // An alert stays quiet until the report finds something.
    let alert = w.c.make("automation_schedules", json!({"name":"Any invoices","what":"report_alert","saved_report_id":report,"email_to":boss,"frequency":"daily","next_run_at":soon})).await;
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    assert_eq!(w.c.read("automation_schedules", &alert).await["last_run_at"], Value::Null, "not due yet");
    due_now(&owner, &alert).await;
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    let row = w.c.read("automation_schedules", &alert).await;
    assert_eq!(row["last_message"], "Nothing to report.");
    assert!(mine(&outbox).is_empty());
    assert!(row["next_run_at"].as_str().unwrap() > chrono::Utc::now().to_rfc3339().as_str(), "moves on");

    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    due_now(&owner, &alert).await;
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    {
        let sent = mine(&outbox);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].attachment.as_ref().unwrap().0.ends_with(".csv"));
    }
    // A job runs, and leaves a record.
    let job = w.c.make("automation_schedules", json!({"name":"Replenish","what":"action","action_key":"requisitions.replenish","frequency":"weekly","next_run_at":soon})).await;
    due_now(&owner, &job).await;
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    assert_eq!(w.c.read("automation_schedules", &job).await["last_status"], "ok");
    let log = w.c.get("/api/r/job_runs").await;
    assert!(log["rows"].as_array().unwrap().iter().any(|r| r["name"] == "Replenish"), "{log}");
    // Something that is not on the list cannot be scheduled.
    assert_ne!(w.c.call("POST", "/api/r/automation_schedules", Some(json!({"name":"Bad","what":"action","action_key":"ar_payments.release","next_run_at":soon}))).await.0, StatusCode::OK);
    // A long stop runs it once, not once for every time it missed.
    sqlx::query("update automation_schedules set next_run_at = now() - interval '40 days' where id = $1::uuid").bind(&job).execute(&owner).await.unwrap();
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    let row = w.c.read("automation_schedules", &job).await;
    assert!(row["next_run_at"].as_str().unwrap() > chrono::Utc::now().to_rfc3339().as_str());
    // If the person who set it up loses the right, it fails and says so, rather than carrying on.
    let role = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Viewer").unwrap()["id"].clone();
    let inv2 = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut viewer = anon(&st);
    viewer.post("/api/auth/accept-invite", json!({"token":inv2["token"],"name":"V","password":"correct-horse-battery"})).await;
    assert_eq!(viewer.call("GET", "/api/r/automation_schedules", None).await.0, StatusCode::FORBIDDEN, "administrators only");
    let viewer_id = viewer.get("/api/me").await["id"].as_str().unwrap().to_string();
    sqlx::query("update automation_schedules set created_by = $2::uuid where id = $1::uuid").bind(&job).bind(&viewer_id).execute(&owner).await.unwrap();
    due_now(&owner, &job).await;
    keelson::scenarios::schedules_due(&st, &owner).await.unwrap();
    let row = w.c.read("automation_schedules", &job).await;
    assert_eq!(row["last_status"], "failed", "{row}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn exports_go_where_they_are_told_in_the_format_asked_for() {
    let _turn = ONE_AT_A_TIME.lock().await;
    let mut st = state().await;
    let outbox = mail_state(&mut st);
    let mut plain = state().await;
    plain.mailer = keelson::mail::Mailer::None;
    let mut w = world(&plain).await;
    w.c.app = keelson::router(st.clone());
    w.c.make("customers", json!({"code":"F1","name":"=HYPERLINK(\"http://evil\")"})).await;
    let csv = w.c.make("export_scenarios", json!({"name":"Customers","source_kind":"screen","source":"customers","format":"csv"})).await;
    let r = w.c.act("export_scenarios", &csv, "run", json!({})).await;
    assert!(r["message"].as_str().unwrap().contains("rows ready"), "{r}");
    let (s, h, body) = crate::external::get_bytes(&w.c, &format!("/api/export-scenarios/{csv}/download")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/csv"));
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("Customer One"), "{text}");
    assert!(!text.contains(",=HYPERLINK") && text.contains("'=HYPERLINK"), "a formula is defused: {text}");

    let xl = w.c.make("export_scenarios", json!({"name":"Book","source_kind":"report","source":"trial_balance","format":"xlsx","destination":"email","email_to":"acc@t.example"})).await;
    w.c.act("export_scenarios", &xl, "run", json!({})).await;
    {
        let sent = outbox.lock().unwrap();
        let (file, bytes) = sent[0].attachment.as_ref().unwrap();
        assert!(file.ends_with(".xlsx"));
        assert!(bytes.starts_with(b"PK"), "an Excel file is a zip");
    }
    let js = w.c.make("export_scenarios", json!({"name":"Json","source_kind":"screen","source":"customers","format":"json"})).await;
    let (_, _, body) = crate::external::get_bytes(&w.c, &format!("/api/export-scenarios/{js}/download")).await;
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(v.as_array().unwrap().iter().any(|r| r["code"] == "C1"));
    // A screen this role cannot read cannot be exported by it, and a stored secret never comes back.
    let hook = w.c.make("export_scenarios", json!({"name":"Hook","source_kind":"screen","source":"customers","destination":"https","url":"https://127.0.0.1/x"})).await;
    w.c.act("export_scenarios", &hook, "set_export_secret", json!({"secret":"hush"})).await;
    assert!(!w.c.read("export_scenarios", &hook).await.to_string().contains("secret_enc"));
    let (s, v) = w.c.act_raw("export_scenarios", &hook, "run", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "private networks stay closed: {v}");
    assert_eq!(w.c.read("export_scenarios", &hook).await["last_status"], "failed");
    // The Excel route on reports.
    let (s, _, b) = crate::external::get_bytes(&w.c, "/api/reports/trial_balance/export.xlsx").await;
    assert_eq!(s, StatusCode::OK);
    assert!(b.starts_with(b"PK"));
}

#[tokio::test]
async fn an_import_scenario_maps_someone_elses_columns() {
    let st = state().await;
    let mut w = world(&st).await;
    let imp = w.c.make("import_scenarios", json!({"name":"From old system","resource":"customers","lines":[{"field":"code","source_column":"CustNo"},{"field":"name","source_column":"Full Name"},{"field":"email","source_column":"Mail"},{"field":"credit_limit","constant":"5000"}]})).await;
    let file = "CustNo,Full Name,Mail,Ignored\nA1,Alpha Ltd,a@t.example,x\nA2,Beta Ltd,,y\n";
    let r = w.c.act("import_scenarios", &imp, "run", json!({"csv":file})).await;
    assert_eq!(r["message"], "Imported 2 records.");
    let list = w.c.get("/api/r/customers?q=Alpha").await;
    assert_eq!(list["rows"][0]["code"], "A1");
    assert_eq!(num(&list["rows"][0]["credit_limit"]), d("5000"), "the fixed value");
    // A column that is not there says so, and one bad row stops the file.
    let (s, v) = w.c.act_raw("import_scenarios", &imp, "run", json!({"csv":"CustNo,Name\nA3,Gamma\n"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("Full Name"), "{v}");
    let (s, _) = w.c.act_raw("import_scenarios", &imp, "run", json!({"csv":"CustNo,Full Name,Mail\nA4,Delta,\nA1,Duplicate,\n"})).await;
    assert_ne!(s, StatusCode::OK);
    assert_eq!(w.c.get("/api/r/customers?q=Delta").await["total"], 0, "all or nothing");
}

#[tokio::test]
async fn business_events_fire_on_records_being_created_and_changed() {
    let mut st = state().await;
    let outbox = mail_state(&mut st);
    let mut plain = state().await;
    plain.mailer = keelson::mail::Mailer::None;
    let mut w = world(&plain).await;
    w.c.app = keelson::router(st.clone());
    w.c.make("automation_rules", json!({"name":"New customer","resource":"customers","action":"created","effect":"email","email_to":"sales@t.example","message":"Welcome {{name}}","email_body":"Code {{code}}, limit {{credit_limit}}."})).await;
    w.c.make("automation_rules", json!({"name":"Limit moved","resource":"customers","action":"changed:credit_limit","effect":"task","message":"Check limit for {{name}}"})).await;
    w.c.make("automation_rules", json!({"name":"No large limits","resource":"customers","action":"changed:credit_limit","field":"credit_limit","op":"gt","value":"100000","effect":"block","message":"Limits over 100,000 need the finance director."})).await;
    let c = w.c.make("customers", json!({"code":"E1","name":"Eve Ltd","credit_limit":"100"})).await;
    {
        let sent = outbox.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].subject.contains("Welcome Eve Ltd"), "{}", sent[0].subject);
        assert!(sent[0].body.contains("Code E1"), "{}", sent[0].body);
    }
    // An unrelated edit does nothing.
    w.c.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"name":"Eve Limited"}))).await;
    assert_eq!(w.c.get("/api/r/activities").await["total"], 0);
    w.c.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"credit_limit":"200"}))).await;
    let tasks = w.c.get("/api/r/activities").await;
    assert_eq!(tasks["total"], 1);
    assert!(tasks["rows"][0]["subject"].as_str().unwrap().contains("Check limit for Eve Limited"), "{tasks}");
    // A blocking rule stops the save, with the rule's words, and leaves nothing behind.
    let (s, v) = w.c.call("PUT", &format!("/api/r/customers/{c}"), Some(json!({"credit_limit":"500000"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("finance director"));
    assert_eq!(num(&w.c.read("customers", &c).await["credit_limit"]), d("200"));
    assert_eq!(outbox.lock().unwrap().len(), 1, "stopped, so nobody is told");
}
