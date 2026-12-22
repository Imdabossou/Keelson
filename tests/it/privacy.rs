use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn find(c: &mut Client, q: &str) -> Vec<Value> {
    c.get(&format!("/api/privacy/search?q={q}")).await["rows"].as_array().unwrap().clone()
}

async fn erase(c: &mut Client, kind: &str, id: &str) -> (StatusCode, Value) {
    c.call("POST", &format!("/api/privacy/{kind}/{id}/erase"), Some(json!({"confirm":true}))).await
}

#[tokio::test]
async fn a_person_can_be_found_copied_and_erased_with_the_trail_cleaned() {
    let st = state().await;
    let mut w = world(&st).await;
    let party = w.customer.clone();
    let c = w.c.make("contacts", json!({"account_id":party,"name":"Priya Patel","email":"priya@example.com","phone":"07700900123"})).await;
    let lead = w.c.make("leads", json!({"name":"Priya Patel","company":"Patel Ltd","email":"priya@example.com","notes":"Met at show"})).await;
    // Something was emailed to them.
    let tenant0: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant0, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("insert into email_log (task, to_address, subject, status) values ('sales','PRIYA@example.com','Hello Priya','sent'),('sales','other@example.com','Hello Other','sent')").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let found = find(&mut w.c, "PRIYA@example").await;
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|r| r["kept_until"].is_null()));
    let (s, _) = w.c.call("GET", "/api/privacy/search?q=pr", None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "too broad");
    assert_eq!(find(&mut w.c, "%%%").await.len(), 0, "a wildcard is just a character");
    // The copy has everything.
    let copy = w.c.get(&format!("/api/privacy/lead/{lead}")).await;
    assert_eq!(copy["held"]["lead"][0]["notes"], "Met at show");
    w.c.post(&format!("/api/r/leads/{lead}/notes"), json!({"body":"Priya called"})).await;
    // Change something, so the trail holds the old details twice over.
    let mut rec = w.c.read("leads", &lead).await;
    rec["phone"] = json!("07700900999");
    w.c.call("PUT", &format!("/api/r/leads/{lead}"), Some(rec)).await;
    // Needs confirming.
    let (s, _) = w.c.call("POST", &format!("/api/privacy/lead/{lead}/erase"), Some(json!({"confirm":false}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, m) = erase(&mut w.c, "lead", &lead).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let gone = w.c.read("leads", &lead).await;
    assert_eq!(gone["name"], "Erased person");
    assert!(gone["email"].is_null() && gone["phone"].is_null() && gone["notes"].is_null() && gone["company"].is_null());
    assert_eq!(gone["do_not_contact"], true);
    // The audit trail still shows that things happened, without the details.
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
    let trail: Vec<(String, Option<Value>)> = sqlx::query_as("select action, after from audit_log where entity = 'leads' and entity_id = $1").bind(lead.parse::<uuid::Uuid>().unwrap()).fetch_all(&mut *tx).await.unwrap();
    assert!(trail.len() >= 2, "{trail:?}");
    assert!(!format!("{trail:?}").contains("Priya") && !format!("{trail:?}").contains("07700900"), "{trail:?}");
    let notes: i64 = sqlx::query_scalar("select count(*) from notes where entity_id = $1").bind(lead.parse::<uuid::Uuid>().unwrap()).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(notes, 0);
    // That it was erased is on record.
    let logged: i64 = sqlx::query_scalar("select count(*) from audit_log where entity = 'privacy' and action = 'erased' and entity_id = $1").bind(lead.parse::<uuid::Uuid>().unwrap()).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(logged, 1);
    drop(tx);
    assert_eq!(find(&mut w.c, "priya@example").await.len(), 1, "the contact is still there, and it isn't found any more");
    let (s, m) = erase(&mut w.c, "contact", &c).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(find(&mut w.c, "priya").await.len(), 0);
    let log = w.c.get("/api/r/email_log").await.to_string();
    assert!(!log.to_lowercase().contains("priya"), "{log}");
    assert!(log.contains("other@example.com"), "only theirs goes");
}

#[tokio::test]
async fn the_audit_trail_stays_append_only_apart_from_erasing_details() {
    let st = state().await;
    let mut w = world(&st).await;
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let c = w.c.make("contacts", json!({"name":"Trail Test"})).await;
    let id: uuid::Uuid = c.parse().unwrap();
    for sql in [
        "update audit_log set action = 'hidden' where entity_id = $1",
        "update audit_log set before = '{\"x\":1}' where entity_id = $1",
        "update audit_log set before = '{\"erased\": true}', after = '{\"erased\": true}', user_name = 'Nobody' where entity_id = $1",
        "update audit_log set before = '{\"erased\": true}', after = '{\"erased\": true}', at = now() - interval '9 years' where entity_id = $1",
        "delete from audit_log where entity_id = $1",
    ] {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        assert!(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).execute(&mut *tx).await.is_err(), "{sql}");
    }
}

#[tokio::test]
async fn customers_with_recent_records_stay_until_the_retention_period_ends() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let party = w.c.make("customers", json!({"code":"PP","name":"Sam Trader","email":"sam@example.com","address":"1 High St","sort_code":"123456","account_number":"12345678"})).await;
    w.c.make("customer_sites", json!({"party_id":party,"code":"H","name":"Sam home","address":"1 High St","email":"sam@example.com"})).await;
    let item = w.service.clone();
    let date = (today - chrono::Duration::days(400)).to_string();
    let inv = w.c.make("ar_invoices", json!({"party_id":party,"date":date,"lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let found = find(&mut w.c, "sam@example").await;
    assert_eq!(found.len(), 1);
    assert!(!found[0]["kept_until"].is_null());
    let (s, m) = erase(&mut w.c, "account", &party).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("have to be kept until"), "{m}");
    // The company chose a shorter period, but money still owed means it stays.
    w.c.post("/api/admin/company", json!({"retention_years":1})).await;
    let (s, m) = erase(&mut w.c, "account", &party).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m.to_string().contains("open"), "{m}");
    w.c.act("ar_invoices", &inv, "write_off", json!({"date":today})).await;
    let (s, m) = erase(&mut w.c, "account", &party).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "the write-off is today, so a year starts again: {m}");
}

#[tokio::test]
async fn an_old_customer_is_erased_and_the_books_dont_change() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/admin/company", json!({"retention_years":1})).await;
    let party = w.c.make("customers", json!({"code":"OLD","name":"Old Trader","email":"old@example.com","address":"2 Low St","phone":"1","iban":"GB00","cis_utr":"123"})).await;
    let site = w.c.make("customer_sites", json!({"party_id":party,"code":"H","name":"Old home","address":"2 Low St","email":"old@example.com"})).await;
    let contact = w.c.make("contacts", json!({"account_id":party,"name":"Old Person","email":"old2@example.com"})).await;
    let item = w.service.clone();
    let old = (chrono::Local::now().date_naive() - chrono::Duration::days(400)).to_string();
    let inv = w.c.make("ar_invoices", json!({"party_id":party,"date":old,"lines":[{"item_id":item,"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let bank = w.bank.clone();
    let pay = w.c.make("ar_payments", json!({"party_id":party,"bank_account_id":bank,"date":old,"amount":"100","lines":[{"invoice_id":inv,"amount":"100","discount":0}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    // Goods went out to their home, long ago now.
    let widget = w.widget.clone();
    w.stock_in(&widget, "5", "2").await;
    let wh = w.wh.clone();
    let so = w.c.make("sales_orders", json!({"party_id":party,"date":old,"warehouse_id":wh,"lines":[{"item_id":widget,"qty":"1","unit_price":"10"}]})).await;
    w.c.act("sales_orders", &so, "confirm", json!({})).await;
    w.c.act("sales_orders", &so, "create_shipment", json!({})).await;
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        sqlx::query("update shipments set date = $1::date, ship_name = 'Old Trader', ship_address = '2 Low St' where party_id = $2").bind(&old).bind(party.parse::<uuid::Uuid>().unwrap()).execute(&mut *tx).await.unwrap();
        sqlx::query("update business_accounts set sort_code = '112233', account_number = '12345678', bank_name = 'B', iban = 'GB00', bic = 'X' where id = $1").bind(party.parse::<uuid::Uuid>().unwrap()).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    w.c.act("sales_orders", &so, "close", json!({})).await;
    let tb = |v: Value| v.to_string();
    let before = tb(w.c.get("/api/reports/trial_balance").await);
    let copy = w.c.get(&format!("/api/privacy/account/{party}")).await;
    assert_eq!(copy["held"]["documents"].as_array().unwrap().len(), 1);
    assert_eq!(copy["held"]["contacts"].as_array().unwrap().len(), 1);
    let (s, m) = erase(&mut w.c, "account", &party).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let gone = w.c.read("customers", &party).await;
    assert_eq!(gone["name"], "Erased person");
    assert_eq!(gone["active"], false);
    for k in ["email", "phone", "address"] {
        assert!(gone[k].is_null(), "{k}");
    }
    let s2 = w.c.read("customer_sites", &site).await;
    assert_eq!(s2["name"], "Erased person");
    assert!(s2["address"].is_null() && s2["email"].is_null());
    assert_eq!(w.c.read("contacts", &contact).await["name"], "Erased person");
    {
        let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
        let (a, b): (Option<String>, Option<String>) = sqlx::query_as("select ship_name, ship_address from shipments where party_id = $1").bind(party.parse::<uuid::Uuid>().unwrap()).fetch_one(&mut *tx).await.unwrap();
        assert!(a.is_none() && b.is_none());
        let bank: Vec<Option<String>> = sqlx::query_scalar("select unnest(array[sort_code, account_number, bank_name, iban, bic]) from business_accounts where id = $1").bind(party.parse::<uuid::Uuid>().unwrap()).fetch_all(&mut *tx).await.unwrap();
        assert!(bank.iter().all(Option::is_none), "{bank:?}");
    }
    // The accounts are exactly as they were, and the invoice is still there.
    assert_eq!(before, tb(w.c.get("/api/reports/trial_balance").await));
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("100"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_employee_with_recent_pay_stays_and_one_long_gone_is_erased() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Eve Long","email":"eve@example.com","tax_code":"1257L","tax_reference":"AB123456C","date_of_birth":"1980-01-01","address":"3 Way","postcode":"AB1","annual_salary":"12000"})).await;
    let bank = w.bank.clone();
    let today = chrono::Local::now().date_naive();
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":today,"bank_account_id":bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let copy = w.c.get(&format!("/api/privacy/employee/{e}")).await;
    assert_eq!(copy["held"]["employee"][0]["tax_reference"], "AB123456C");
    assert_eq!(copy["held"]["pay"].as_array().unwrap().len(), 1);
    let (s, m) = erase(&mut w.c, "employee", &e).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("kept until"), "{m}");
    let old = w.c.make("payroll_employees", json!({"code":"E2","name":"Gone Long","email":"gone@example.com","tax_reference":"AB123456D","date_of_birth":"1970-01-01","payroll_active":false,"active":true,"leave_date":"2010-01-01","address":"4 Way"})).await;
    let (s, m) = erase(&mut w.c, "employee", &old).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let g = w.c.read("payroll_employees", &old).await;
    assert_eq!(g["name"], "Erased person");
    assert!(g["tax_reference"].is_null() && g["date_of_birth"].is_null() && g["address"].is_null() && g["email"].is_null(), "{g}");
    // Still on payroll isn't a mistake that can be made.
    let on = w.c.make("payroll_employees", json!({"code":"E3","name":"Still Here"})).await;
    let (s, m) = erase(&mut w.c, "employee", &on).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("off the payroll"), "{m}");
}

#[tokio::test]
async fn only_administrators_and_only_their_own_company() {
    let st = state().await;
    let mut w = world(&st).await;
    let c = w.c.make("contacts", json!({"name":"Quiet Person","email":"quiet@example.com"})).await;
    let (mut clerk, _) = crate::access::with_perms(&st, &mut w.c, json!(["crm.*"])).await;
    assert_eq!(clerk.call("GET", "/api/privacy/search?q=quiet", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("GET", &format!("/api/privacy/contact/{c}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(clerk.call("POST", &format!("/api/privacy/contact/{c}/erase"), Some(json!({"confirm":true}))).await.0, StatusCode::FORBIDDEN);
    let mut other = world(&st).await;
    assert_eq!(find(&mut other.c, "quiet").await.len(), 0);
    assert_eq!(other.c.call("GET", &format!("/api/privacy/contact/{c}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(erase(&mut other.c, "contact", &c).await.0, StatusCode::NOT_FOUND);
    assert_eq!(w.c.read("contacts", &c).await["name"], "Quiet Person");
}

/// A new column that could hold someone's details has to be thought about: erased, or kept with a reason.
#[tokio::test]
async fn every_column_that_could_hold_personal_details_has_been_considered() {
    let st = state().await;
    let considered = [
        // Erased.
        "business_accounts.address", "business_accounts.email", "business_accounts.phone", "business_accounts.sort_code", "business_accounts.account_number", "business_accounts.iban", "business_accounts.bic", "business_accounts.cis_utr",
        "contacts.email", "contacts.phone", "customer_sites.address", "customer_sites.contact", "customer_sites.email", "customer_sites.phone", "employees.address", "employees.date_of_birth", "employees.email", "employees.postcode", "employees.tax_reference",
        "leads.email", "leads.phone", "shipments.ship_address", "shipments.ship_name", "email_log.to_address",
        // People signed in to the service: their own account, removed by the operator.
        "users.email", "users.email_verified_at", "invites.email", "auth_events.ip", "sessions.ip",
        // The company's own details, or not about a person.
        "machine_events.ref", "tenants.doc_address", "tenants.doc_email", "tenants.doc_phone", "ldap_configs.attr_email", "email_log.from_address", "bank_accounts.iban", "warehouses.address", "mailboxes.address", "campaigns.email_subject", "campaigns.email_body", "automation_rules.email_body", "automation_rules.email_to", "automation_schedules.email_to", "data_exports.email_to", "dunning_letters.emailed_to",
        // Links, not details.
        "campaign_members.contact_id", "cases.contact_id", "unsubscribe_tokens.contact_id",
    ];
    let rows: Vec<String> = sqlx::query_scalar(
        "select c.table_name || '.' || c.column_name from information_schema.columns c join information_schema.tables t on t.table_name = c.table_name and t.table_schema = c.table_schema
         where c.table_schema = 'public' and t.table_type = 'BASE TABLE' and (c.column_name ~ '(^|_)(email|phone|mobile|address|postcode|birth|sort_code|iban|bic|utr|ip)($|_)' or c.column_name in ('account_number','tax_reference','contact','ship_name','contact_id','emailed_to','email_to','date_of_birth'))",
    )
    .fetch_all(&st.pool)
    .await
    .unwrap();
    let missing: Vec<&String> = rows.iter().filter(|c| !considered.contains(&c.as_str())).collect();
    assert!(missing.is_empty(), "think about these for erasing, then add them here: {missing:?}");
}
