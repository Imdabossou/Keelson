use crate::support::*;
use serde_json::{Value, json};

async fn contract(w: &mut World, extra: Value) -> String {
    let item = w.service.clone();
    let mut body = json!({"party_id":w.customer,"start_date":"2027-01-01","lines":[{"item_id":item,"description":"Support","qty":"2","unit_price":"50"}]});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    w.c.make("contracts", body).await
}

async fn invoices(w: &mut World, reference: &str) -> Vec<Value> {
    w.c.get(&format!("/api/r/ar_invoices?filter.reference={reference}&limit=100&sort=date")).await["rows"].as_array().unwrap().clone()
}

async fn full(w: &mut World, id: &Value) -> Value {
    w.c.get(&format!("/api/r/ar_invoices/{}", id.as_str().unwrap())).await
}

fn number(w: &Value) -> String {
    w["number"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn advance_billing_raises_each_period_once_and_books_it_through_the_sales_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let id = contract(&mut w, json!({"frequency":"monthly","end_date":"2027-03-31","auto_release":true})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let k = w.c.get(&format!("/api/r/contracts/{id}")).await;
    assert_eq!(k["next_bill_date"], "2027-01-01");
    assert_eq!(num(&k["period_value"]), d("100"), "2 at 50");
    let n = number(&k);

    let said = w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-02-15"})).await;
    assert!(said.to_string().contains("Raised 2"), "{said}");
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 2, "January and February");
    assert_eq!(num(&rows[0]["subtotal"]), d("100"));
    assert_eq!(rows[0]["status"], "released");
    assert_eq!(rows[0]["date"], "2027-01-01");
    // Run again and nothing doubles.
    let again = w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-02-15"})).await;
    assert!(again.to_string().contains("Raised 0"), "{again}");
    assert_eq!(invoices(&mut w, &n).await.len(), 2);
    assert_eq!(w.c.get(&format!("/api/r/contracts/{id}")).await["next_bill_date"], "2027-03-01");
    assert_books_balance(&mut w.c).await;
    // Past the end, with no renewal: March is billed and it ends.
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-05-01"})).await;
    assert_eq!(invoices(&mut w, &n).await.len(), 3);
    assert_eq!(w.c.get(&format!("/api/r/contracts/{id}")).await["status"], "ended");
}

#[tokio::test]
async fn a_term_must_be_whole_periods_and_what_was_agreed_cannot_quietly_change() {
    let st = state().await;
    let mut w = world(&st).await;
    let bad = contract(&mut w, json!({"frequency":"quarterly","end_date":"2027-02-28"})).await;
    let (s, v) = w.c.act_raw("contracts", &bad, "activate", json!({})).await;
    assert_eq!(s.as_u16(), 422, "{v}");
    assert!(v.to_string().contains("2027-03-31"), "says where a period does end: {v}");
    let empty = w.c.make("contracts", json!({"party_id":w.customer,"start_date":"2027-01-01"})).await;
    assert_eq!(w.c.act_raw("contracts", &empty, "activate", json!({})).await.0.as_u16(), 422);
    let arrears_spread = contract(&mut w, json!({"billing":"arrears","defer_revenue":true})).await;
    assert_eq!(w.c.act_raw("contracts", &arrears_spread, "activate", json!({})).await.0.as_u16(), 422);

    let id = contract(&mut w, json!({})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    for change in [json!({"start_date":"2027-02-01"}), json!({"frequency":"yearly"}), json!({"billing":"arrears"})] {
        assert_eq!(w.c.call("PUT", &format!("/api/r/contracts/{id}"), Some(change.clone())).await.0.as_u16(), 422, "{change}");
    }
    assert_eq!(w.c.call("DELETE", &format!("/api/r/contracts/{id}"), None).await.0.as_u16(), 422);
}

#[tokio::test]
async fn usage_above_the_allowance_is_billed_in_the_period_after_and_never_twice() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.service.clone();
    let id = contract(&mut w, json!({"auto_release":true,"lines":[{"item_id":item,"description":"Copies","qty":"1","unit_price":"20","usage_price":"0.5","included_usage":"100"}]})).await;
    let other = w.c.make("items", json!({"sku":"NOUSE","name":"Not on it","type":"service","sale_price":"1"})).await;

    // Not until it is running, not an item without a usage price, not before the start.
    assert_eq!(w.c.call("POST", "/api/r/contract_usage", Some(json!({"contract_id":id,"item_id":item,"qty":"1","date":"2027-01-05"}))).await.0.as_u16(), 422);
    w.c.act("contracts", &id, "activate", json!({})).await;
    assert_eq!(w.c.call("POST", "/api/r/contract_usage", Some(json!({"contract_id":id,"item_id":other,"qty":"1","date":"2027-01-05"}))).await.0.as_u16(), 422);
    assert_eq!(w.c.call("POST", "/api/r/contract_usage", Some(json!({"contract_id":id,"item_id":item,"qty":"1","date":"2026-12-31"}))).await.0.as_u16(), 422);

    let n = number(&w.c.get(&format!("/api/r/contracts/{id}")).await);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
    let u1 = w.c.make("contract_usage", json!({"contract_id":id,"item_id":item,"qty":"90","date":"2027-01-10"})).await;
    w.c.make("contract_usage", json!({"contract_id":id,"item_id":item,"qty":"40","date":"2027-01-20"})).await;
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-02-01"})).await;
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 2);
    // 130 used, 100 included, 30 over at 0.50 is 15, on top of the 20 charge.
    assert_eq!(num(&rows[1]["subtotal"]), d("35"), "{}", rows[1]);
    let inv = full(&mut w, &rows[1]["id"]).await;
    assert!(inv.to_string().contains("130 used, 100 included"), "{inv}");
    // Billed usage is closed, and does not come round again.
    assert_eq!(w.c.call("DELETE", &format!("/api/r/contract_usage/{u1}"), None).await.0.as_u16(), 422);
    assert_eq!(w.c.call("PUT", &format!("/api/r/contract_usage/{u1}"), Some(json!({"qty":"1"}))).await.0.as_u16(), 422);
    // Under the allowance: just the fixed charge, and those units are used up.
    w.c.make("contract_usage", json!({"contract_id":id,"item_id":item,"qty":"99","date":"2027-02-10"})).await;
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-04-01"})).await;
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 4);
    assert_eq!(num(&rows[2]["subtotal"]), d("20"));
    assert_eq!(num(&rows[3]["subtotal"]), d("20"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn renewal_moves_the_end_raises_the_price_and_gives_notice_first() {
    let st = state().await;
    let mut w = world(&st).await;
    let id = contract(&mut w, json!({"frequency":"quarterly","end_date":"2027-06-30","auto_renew":true,"renewal_periods":2,"uplift_percent":"10","auto_release":true,"notice_days":30})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let n = number(&w.c.get(&format!("/api/r/contracts/{id}")).await);

    // Well before the end, no reminder.
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-03-01"})).await;
    let task = format!("q=Contract%20{n}");
    assert_eq!(w.c.get(&format!("/api/r/activities?{task}")).await["total"], 0);
    // 30 days before 30 June is 31 May.
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-05-31"})).await;
    assert_eq!(w.c.get(&format!("/api/r/activities?{task}")).await["total"], 1);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-06-15"})).await;
    assert_eq!(w.c.get(&format!("/api/r/activities?{task}")).await["total"], 1, "just the once");

    // Not yet renewed on its last day, renewed the day after, and billed at the new price.
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-06-30"})).await;
    assert_eq!(w.c.get(&format!("/api/r/contracts/{id}")).await["end_date"], "2027-06-30");
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-07-01"})).await;
    let k = w.c.get(&format!("/api/r/contracts/{id}")).await;
    assert_eq!(k["end_date"], "2027-12-31", "two more quarters");
    assert_eq!(k["status"], "active");
    assert_eq!(num(&k["period_value"]), d("110"), "2 at 55");
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(num(&rows[1]["subtotal"]), d("100"));
    assert_eq!(num(&rows[2]["subtotal"]), d("110"));
    // Reminded again about the new end when it comes round.
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-12-01"})).await;
    assert_eq!(w.c.get(&format!("/api/r/activities?{task}")).await["total"], 2);
}

#[tokio::test]
async fn billing_in_arrears_charges_after_the_period_and_stops_part_way_when_cancelled() {
    let st = state().await;
    let mut w = world(&st).await;
    let id = contract(&mut w, json!({"billing":"arrears","auto_release":true})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let k = w.c.get(&format!("/api/r/contracts/{id}")).await;
    assert_eq!(k["next_bill_date"], "2027-02-01", "January is billed when it is over");
    let n = number(&k);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-31"})).await;
    assert_eq!(invoices(&mut w, &n).await.len(), 0);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-02-01"})).await;
    assert_eq!(invoices(&mut w, &n).await.len(), 1);
    // Service ends 14 February: 14 of 28 days, so half of 100.
    w.c.act("contracts", &id, "cancel", json!({"last_day":"2027-02-14"})).await;
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(num(&rows[1]["subtotal"]), d("50"));
    let k = w.c.get(&format!("/api/r/contracts/{id}")).await;
    assert_eq!(k["status"], "cancelled");
    assert_eq!(k["cancelled_on"], "2027-02-14");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn cancelling_credits_what_was_billed_beyond_the_last_day() {
    let st = state().await;
    let mut w = world(&st).await;
    let id = contract(&mut w, json!({"frequency":"yearly","auto_release":true})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let n = number(&w.c.get(&format!("/api/r/contracts/{id}")).await);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
    // 2027 has 365 days. Last day 31 March is day 90, leaving 275: 100 x 275 / 365 = 75.34.
    w.c.act("contracts", &id, "cancel", json!({"last_day":"2027-03-31","credit_unused":true})).await;
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 2);
    let credit = rows.iter().find(|r| r["doc_type"] == "credit").expect("a credit note");
    assert_eq!(num(&credit["subtotal"]), d("75.34"));
    assert_eq!(credit["status"], "released");
    assert_books_balance(&mut w.c).await;

    // Asked not to, it credits nothing, and a contract stopped once cannot stop again.
    let plain = contract(&mut w, json!({"frequency":"yearly","auto_release":true})).await;
    w.c.act("contracts", &plain, "activate", json!({})).await;
    let pn = number(&w.c.get(&format!("/api/r/contracts/{plain}")).await);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
    w.c.act("contracts", &plain, "cancel", json!({"last_day":"2027-03-31"})).await;
    assert_eq!(invoices(&mut w, &pn).await.len(), 1);
    assert_eq!(w.c.act_raw("contracts", &plain, "cancel", json!({"last_day":"2027-04-01"})).await.0.as_u16(), 422);
}

#[tokio::test]
async fn a_spread_charge_earns_month_by_month_and_cancelling_returns_only_the_unearned_part() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.service.clone();
    let id = contract(&mut w, json!({"frequency":"yearly","defer_revenue":true,"auto_release":true,"lines":[{"item_id":item,"description":"Licence","qty":"1","unit_price":"1200"}]})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let n = number(&w.c.get(&format!("/api/r/contracts/{id}")).await);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-01"})).await;
    let held = |tb: &Value, code: &str| tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["credit"]) - num(&r["debit"])).unwrap_or(d("0"));
    let code = "2300";
    let tb = w.c.get("/api/reports/trial_balance?as_of=2027-01-01").await;
    assert_eq!(held(&tb, code), d("1200"), "all of it held at first");

    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2027-03-31"})).await;
    let tb = w.c.get("/api/reports/trial_balance?as_of=2027-03-31").await;
    assert_eq!(held(&tb, code), d("900"), "three months earned");

    // A date before what has been recognised has to be sorted out by hand.
    assert_eq!(w.c.act_raw("contracts", &id, "cancel", json!({"last_day":"2027-02-10","credit_unused":true})).await.0.as_u16(), 422);
    // Last day mid April: April is not over, so three months are earned and nine go back.
    w.c.act("contracts", &id, "cancel", json!({"last_day":"2027-04-15","credit_unused":true})).await;
    let rows = invoices(&mut w, &n).await;
    let credit = rows.iter().find(|r| r["doc_type"] == "credit").expect("a credit note");
    assert_eq!(num(&credit["subtotal"]), d("900"));
    let tb = w.c.get("/api/reports/trial_balance?as_of=2027-12-31").await;
    assert_eq!(held(&tb, code), d("0"), "nothing left held");
    // Nothing further gets recognised, so revenue stays at the three months.
    w.c.post("/api/r/deferrals/actions/recognize", json!({"through":"2027-12-31"})).await;
    let tb2 = w.c.get("/api/reports/trial_balance?as_of=2027-12-31").await;
    assert_eq!(held(&tb2, code), d("0"));
    let income = w.c.get("/api/reports/income_statement?from=2027-01-01&to=2027-12-31").await;
    assert!(income.to_string().contains("300"), "{income}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn usage_still_unbilled_goes_out_when_a_contract_stops() {
    let st = state().await;
    let mut w = world(&st).await;
    let item = w.service.clone();
    let lines = json!([{"item_id":item,"description":"Copies","qty":"1","unit_price":"20","usage_price":"2","included_usage":"10"}]);
    // Cancelled before any bill has even been raised: the last day itself counts.
    let id = contract(&mut w, json!({"auto_release":true,"lines":lines})).await;
    w.c.act("contracts", &id, "activate", json!({})).await;
    let n = number(&w.c.get(&format!("/api/r/contracts/{id}")).await);
    w.c.make("contract_usage", json!({"contract_id":id,"item_id":item,"qty":"15","date":"2027-01-10"})).await;
    w.c.act("contracts", &id, "cancel", json!({"last_day":"2027-01-10"})).await;
    let rows = invoices(&mut w, &n).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(num(&rows[0]["subtotal"]), d("10"), "5 over at 2");
    // Reaching the end of a term does the same.
    let end = contract(&mut w, json!({"auto_release":true,"end_date":"2027-01-31","lines":lines})).await;
    w.c.act("contracts", &end, "activate", json!({})).await;
    let en = number(&w.c.get(&format!("/api/r/contracts/{end}")).await);
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-01-15"})).await;
    w.c.make("contract_usage", json!({"contract_id":end,"item_id":item,"qty":"12","date":"2027-01-31"})).await;
    w.c.post("/api/r/contracts/actions/run_due", json!({"through":"2027-02-01"})).await;
    assert_eq!(w.c.get(&format!("/api/r/contracts/{end}")).await["status"], "ended");
    let rows = invoices(&mut w, &en).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(num(&rows[1]["subtotal"]), d("4"), "2 over at 2");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn reports_show_what_is_coming_up_and_what_recurs() {
    let st = state().await;
    let mut w = world(&st).await;
    let a = contract(&mut w, json!({"frequency":"yearly","end_date":"2027-12-31"})).await;
    w.c.act("contracts", &a, "activate", json!({})).await;
    let b = contract(&mut w, json!({"frequency":"quarterly"})).await;
    w.c.act("contracts", &b, "activate", json!({})).await;
    let draft = contract(&mut w, json!({})).await;
    let _ = draft;
    let r = w.c.get("/api/reports/contract_renewals").await;
    assert_eq!(r["rows"].as_array().unwrap().len(), 1);
    assert_eq!(r["rows"][0]["what"], "Ends");
    let r = w.c.get("/api/reports/recurring_revenue").await;
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "drafts do not count");
    // 100 a year is 8.33 a month. 100 a quarter is 33.33 a month and 400 a year.
    let y = rows.iter().find(|x| num(&x["yearly"]) == d("100")).unwrap();
    assert_eq!(num(&y["monthly"]), d("8.33"));
    let q = rows.iter().find(|x| num(&x["yearly"]) == d("400")).unwrap();
    assert_eq!(num(&q["monthly"]), d("33.33"));
}
