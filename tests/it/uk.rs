use crate::support::*;
use axum::http::StatusCode;
use axum::{Json, Router, routing::{get, post, put}};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// (gross, net, employee NI, employer NI, PAYE) for one person on a first-of-year monthly run.
async fn monthly(w: &mut World, code: &str, body: Value) -> (rust_decimal::Decimal, rust_decimal::Decimal, rust_decimal::Decimal, rust_decimal::Decimal, rust_decimal::Decimal) {
    let mut b = json!({"code":code,"name":code,"pay_basis":"salary","tax_code":"1257L"});
    for (k, v) in body.as_object().unwrap() {
        b[k] = v.clone();
    }
    let e = w.c.make("payroll_employees", b).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    let row = w.c.read("pay_runs", &run).await;
    let line = row["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == json!(e)).unwrap().clone();
    let slip = w.c.report("payslips", &format!("run_id={run}")).await;
    let _ = slip;
    let amounts = amounts_for(w, line["id"].as_str().unwrap()).await;
    let sum = |prefix: &str| amounts.iter().filter(|(c, _)| c.starts_with(prefix)).map(|(_, a)| *a).sum();
    let out = (num(&line["gross"]), num(&line["net"]), sum("NI-EE"), sum("NI-ER"), sum("PAYE"));
    w.c.call("DELETE", &format!("/api/r/pay_runs/{run}"), None).await;
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"payroll_active":false}))).await;
    out
}

async fn amounts_for(w: &mut World, line: &str) -> Vec<(String, rust_decimal::Decimal)> {
    let me = w.c.get("/api/me").await;
    let tenant: uuid::Uuid = me["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let user: uuid::Uuid = me["id"].as_str().unwrap().parse().unwrap();
    let pool = keelson::db::connect(&app_url(), 1).await.unwrap();
    let mut tx = keelson::db::tenant_tx(&pool, tenant, user).await.unwrap();
    let rows: Vec<(String, rust_decimal::Decimal)> = sqlx::query_as("select r.code, a.amount from pay_run_amounts a join payroll_rates r on r.id = a.rate_id where a.line_id = $1::uuid").bind(line).fetch_all(&mut *tx).await.unwrap();
    drop(tx);
    pool.close().await;
    rows
}

// Worked by hand from GOV.UK's 2026 to 2027 tables. 36,000 a year is 3,000 a month.
// Primary threshold 1,048, upper earnings limit 4,189, secondary threshold 417, Freeport 2,083.
/// Sending to shops looks across every company, so two tests doing it at once would pick up each other's work.
static SHOP_SENDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn each_national_insurance_letter_charges_what_the_tables_say() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let cases = [
        ("A", "36000", "156.16", "387.45"), // 1,952 at 8%; 2,583 at 15%
        ("B", "36000", "36.11", "387.45"),  // 1,952 at 1.85%
        ("C", "36000", "0", "387.45"),      // over state pension age: none for them
        ("J", "36000", "39.04", "387.45"),  // 1,952 at 2%
        ("M", "36000", "156.16", "0"),      // under 21: employer pays nothing below 4,189
        ("H", "36000", "156.16", "0"),
        ("V", "36000", "156.16", "0"),
        ("Z", "36000", "39.04", "0"),
        ("F", "36000", "156.16", "137.55"), // Freeport: 917 at 15%
        ("I", "36000", "36.11", "137.55"),
        ("L", "36000", "39.04", "137.55"),
        ("S", "36000", "0", "137.55"),
        ("D", "36000", "39.04", "137.55"),
        ("E", "36000", "36.11", "137.55"),
        ("K", "36000", "0", "137.55"),
        ("N", "36000", "156.16", "137.55"),
        ("X", "36000", "0", "0"),
    ];
    for (letter, salary, ee, er) in cases {
        let got = monthly(&mut w, &format!("E{letter}"), json!({"annual_salary":salary,"ni_category":letter})).await;
        assert_eq!((got.2, got.3), (d(ee), d(er)), "letter {letter}");
    }
    // Over the top: 5,000 a month. 3,141 at 8% and 811 at 2% for them; 811 at 15% from the employer of someone under 21.
    let top = monthly(&mut w, "TOP", json!({"annual_salary":"60000","ni_category":"M"})).await;
    assert_eq!((top.2, top.3), (d("267.50"), d("121.65")));
    let bad = w.c.call("POST", "/api/r/payroll_employees", Some(json!({"code":"Q","name":"Q","ni_category":"Q"}))).await;
    assert_ne!(bad.0, StatusCode::OK);
}

// 2,100 a month gives up 79 (5% of 2,100 less 520), leaving 2,021. Five days of 7.5 hours is 162.5 hours a month,
// which at 12.71 is 2,065.38: too little is left. At 35 hours a week it is 151.67 hours and 1,927.68, which is fine.
#[tokio::test]
async fn pay_given_up_for_a_pension_cannot_take_what_is_left_below_the_minimum_wage() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let rates = w.c.get("/api/r/minimum_wages").await;
    assert_eq!(rates["rows"].as_array().unwrap().len(), 3, "{rates}");
    let e = w.c.make("payroll_employees", json!({"code":"LOW","name":"Low Paid","pay_basis":"salary","annual_salary":"25200","tax_code":"1257L","pension_member":true,"pension_method":"salary_sacrifice"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"bank_account_id":w.bank})).await;
    let (s, m) = w.c.act_raw("pay_runs", &run, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m.to_string().contains("Low Paid") && m.to_string().contains("12.71") && m.to_string().contains("12.44"), "{m}");
    // Fewer contracted hours, and the same pay clears it.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"hours_per_week":"35"}))).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    // Back on full hours but aged 19, the lower rate applies: 162.5 hours at 10.85 is 1,763.13.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"hours_per_week":null,"date_of_birth":"2007-01-15"}))).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    // Paid another way, nothing is given up, so there is nothing to check.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"date_of_birth":null,"pension_method":"net_pay"}))).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    // By the hour: 100 hours at 12.80 is 1,280, giving up 38 leaves 12.42 an hour.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"payroll_active":false}))).await;
    let h = w.c.make("payroll_employees", json!({"code":"HR","name":"Hourly Low","pay_basis":"hourly","hourly_wage":"12.80","tax_code":"1257L","pension_member":true,"pension_method":"salary_sacrifice"})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    let r0 = w.c.read("pay_runs", &run).await;
    let lines: Vec<Value> = r0["lines"].as_array().unwrap().iter().map(|l| { let mut l = l.clone(); if l["employee_id"] == json!(h) { l["hours"] = json!("100"); } l }).collect();
    let (s, m) = w.c.call("PUT", &format!("/api/r/pay_runs/{run}"), Some(json!({"version": r0["version"], "lines": lines}))).await;
    assert_eq!(s, StatusCode::OK, "{m}");
    let (s, m) = w.c.act_raw("pay_runs", &run, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    assert!(m.to_string().contains("12.42"), "{m}");
}

// 3,000 a month, pension on 3,000 less 520 at 5%: 124. On code 1257L, 1,048.25 a month is free of tax.
#[tokio::test]
async fn the_three_pension_methods_each_come_out_right() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let net_pay = monthly(&mut w, "NP", json!({"annual_salary":"36000","pension_member":true,"pension_method":"net_pay"})).await;
    // Taxed on 2,876, so tax on 1,827 at 20% is 365.40. NI on all 3,000.
    assert_eq!(net_pay.4, d("365.40"));
    assert_eq!(net_pay.2, d("156.16"));
    assert_eq!(net_pay.1, d("2354.44"), "3,000 - 124 - 365.40 - 156.16");

    let ras = monthly(&mut w, "RS", json!({"annual_salary":"36000","pension_member":true,"pension_method":"relief_at_source"})).await;
    // Taxed on all of it: 1,951 at 20%. Pays 99.20, and the scheme claims the rest of the 124.
    assert_eq!(ras.4, d("390.20"));
    assert_eq!(ras.1, d("2354.44"), "at the basic rate both methods leave the same in hand: {ras:?}");

    let sac = monthly(&mut w, "SS", json!({"annual_salary":"36000","pension_member":true,"pension_method":"salary_sacrifice"})).await;
    // Gives up 124 before tax and NI. Pay is 2,876: NI on 1,828, employer NI on 2,459, tax as net pay.
    assert_eq!(sac.0, d("2876"));
    assert_eq!(sac.2, d("146.24"));
    assert_eq!(sac.3, d("368.85"));
    assert_eq!(sac.4, d("365.40"));
    assert_eq!(sac.1, d("2364.36"), "more in hand, because NI fell");

    // On a flat code, tax follows taxable pay, not gross.
    let br = monthly(&mut w, "BR", json!({"annual_salary":"36000","tax_code":"BR","pension_member":true})).await;
    assert_eq!(br.4, d("575.20"), "20% of 2,876");

    // A real run posts and balances, with the sacrificed amount owed to the pension.
    let e = w.c.make("payroll_employees", json!({"code":"RUN","name":"Run","pay_basis":"salary","annual_salary":"36000","tax_code":"1257L","pension_member":true,"pension_method":"salary_sacrifice"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    let owed = num(&tb.iter().find(|r| r["code"] == "2225").unwrap()["credit"]);
    assert_eq!(owed, d("198.40"), "124 given up plus 74.40 from the employer on the agreed salary");
    assert_books_balance(&mut w.c).await;
    // Relief at source: only what the member actually pays is owed to the scheme.
    let ras_e = w.c.make("payroll_employees", json!({"code":"RS2","name":"R","pay_basis":"salary","annual_salary":"36000","tax_code":"1257L","pension_member":true,"pension_method":"relief_at_source"})).await;
    let _ = ras_e;
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"payroll_active":false}))).await;
    let run2 = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":2,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run2, "calculate", json!({})).await;
    w.c.act("pay_runs", &run2, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "as_of=2100-01-01").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "2225").unwrap()["credit"]), d("372.00"), "198.40 + 99.20 + 74.40");
    assert_books_balance(&mut w.c).await;
}

// 60,000 a year, 5,000 a month. On the annual method nothing is due until the year's pay passes each threshold.
#[tokio::test]
async fn a_directors_national_insurance_follows_the_year() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    w.c.make("payroll_employees", json!({"code":"DIR","name":"Dee","pay_basis":"salary","annual_salary":"60000","tax_code":"1257L","director":true})).await;
    let mut seen = vec![];
    for period in 1..=3 {
        let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":period,"bank_account_id":w.bank})).await;
        w.c.act("pay_runs", &run, "calculate", json!({})).await;
        w.c.act("pay_runs", &run, "release", json!({})).await;
        let row = w.c.read("pay_runs", &run).await;
        let a = amounts_for(&mut w, row["lines"][0]["id"].as_str().unwrap()).await;
        let sum = |p: &str| a.iter().filter(|(c, _)| c.starts_with(p)).map(|(_, x)| *x).sum::<rust_decimal::Decimal>();
        seen.push((sum("NI-EE"), sum("NI-ER")));
    }
    assert_eq!(seen[0], (d("0"), d("0")), "5,000 so far: at the employer's threshold, under theirs");
    assert_eq!(seen[1], (d("0"), d("750")), "10,000 so far: 5,000 over the employer's threshold");
    assert_eq!(seen[2], (d("194.40"), d("750")), "15,000 so far: 2,430 over theirs at 8%");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn northern_ireland_goods_reach_boxes_two_eight_and_nine() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let acq = w.c.make("tax_codes", json!({"code":"NIA","name":"NI acquisition from the EU","rate":"20","reverse_charge":true,"ni_eu_goods":true})).await;
    let out = w.c.make("tax_codes", json!({"code":"NIS","name":"NI goods to the EU","rate":"0","ni_eu_goods":true})).await;
    let rc = w.c.make("tax_codes", json!({"code":"RC","name":"Ordinary reverse charge","rate":"20","reverse_charge":true})).await;
    for (res, party, price, code) in [("ap_bills", &w.vendor, "1000", &acq), ("ar_invoices", &w.customer, "500", &out), ("ar_invoices", &w.customer, "100", &w.std), ("ap_bills", &w.vendor, "50", &rc)] {
        let id = w.c.make(res, json!({"party_id":party,"lines":[{"description":"x","qty":"1","unit_price":price,"tax_code_id":code}]})).await;
        w.c.act(res, &id, "release", json!({})).await;
    }
    let ret = w.c.make("tax_returns", json!({"from_date":today,"to_date":today})).await;
    w.c.act("tax_returns", &ret, "calculate", json!({})).await;
    let r = w.c.read("tax_returns", &ret).await;
    assert_eq!(num(&r["box1"]), d("30"), "20 on the sale and 10 ordinary reverse charge; not the acquisition");
    assert_eq!(num(&r["box2"]), d("200"));
    assert_eq!(num(&r["box3"]), d("230"));
    assert_eq!(num(&r["box4"]), d("210"), "200 and 10 reclaimed");
    assert_eq!(num(&r["box5"]), d("20"));
    assert_eq!(num(&r["box6"]), d("600"));
    assert_eq!(num(&r["box7"]), d("1050"));
    assert_eq!(num(&r["box8"]), d("500"));
    assert_eq!(num(&r["box9"]), d("1000"));
    assert_books_balance(&mut w.c).await;
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn private_ok(st: &keelson::AppState) -> keelson::AppState {
    let mut s = st.clone();
    let mut cfg = (*s.cfg).clone();
    cfg.allow_private_urls = true;
    s.cfg = Arc::new(cfg);
    s
}

#[tokio::test]
async fn tracking_goes_back_to_the_shop_once_the_whole_order_has_shipped() {
    let _one_at_a_time = SHOP_SENDING.lock().await;
    let log: Arc<Mutex<Vec<(String, Value, String)>>> = Arc::default();
    let fail = Arc::new(Mutex::new(1));
    let (l1, l2, l3, l4, f) = (log.clone(), log.clone(), log.clone(), log.clone(), fail.clone());
    let shop = Router::new()
        .route("/admin/api/2024-10/orders/{id}/fulfillment_orders.json", get(move |h: axum::http::HeaderMap| {
            let (l, f) = (l1.clone(), f.clone());
            async move {
                let mut left = f.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                l.lock().unwrap().push(("lookup".into(), Value::Null, h["x-shopify-access-token"].to_str().unwrap().to_string()));
                Ok(Json(json!({"fulfillment_orders":[{"id":77,"status":"open","line_items":[{"id":701,"line_item_id":5001,"fulfillable_quantity":3}]},{"id":78,"status":"closed","line_items":[{"id":702,"line_item_id":5001,"fulfillable_quantity":0}]}]})))
            }
        }))
        .route("/admin/api/2024-10/fulfillments.json", post(move |Json(b): Json<Value>| { let l = l2.clone(); async move { l.lock().unwrap().push(("fulfil".into(), b, String::new())); Json(json!({})) } }))
        .route("/wp-json/wc/v3/orders/{id}", put(move |h: axum::http::HeaderMap, Json(b): Json<Value>| { let l = l3.clone(); async move { l.lock().unwrap().push(("woo status".into(), b, h["authorization"].to_str().unwrap().to_string())); Json(json!({})) } }))
        .route("/wp-json/wc/v3/orders/{id}/notes", post(move |Json(b): Json<Value>| { let l = l4.clone(); async move { l.lock().unwrap().push(("woo note".into(), b, String::new())); Json(json!({})) } }));
    let base = serve(shop).await;

    let st = private_ok(&state().await);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "4").await;
    let conn = w.c.make("shop_connections", json!({"name":"Web","platform":"shopify","warehouse_id":w.wh,"shop_url":base})).await;
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"shh"})).await;
    w.c.act("shop_connections", &conn, "set_shop_token", json!({"token":"tok-1"})).await;
    assert!(!w.c.read("shop_connections", &conn).await.to_string().contains("api_token"), "the token is never shown");
    let path = w.c.read("shop_connections", &conn).await["webhook_path"].as_str().unwrap().to_string();
    let order = json!({"id":555,"name":"#1001","email":"a@shop.example","currency":"GBP","customer":{"first_name":"A","last_name":"B"},"line_items":[{"id":5001,"sku":"W1","quantity":3,"price":"10.00"}],"shipping_lines":[]}).to_string();
    assert_eq!(crate::external::shop_post(&st, &path, "x-shopify-hmac-sha256", "shh", &order).await, StatusCode::OK);
    let so = w.c.get("/api/r/sales_orders").await["rows"][0]["id"].as_str().unwrap().to_string();
    // Part of it ships, and the shop hears about exactly that part.
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut row = w.c.read("shipments", &sh).await;
    row["lines"][0]["qty"] = json!("1");
    w.c.call("PUT", &format!("/api/r/shipments/{sh}"), Some(json!({"lines":row["lines"],"carrier":"Parcel Co","tracking_number":"TRK8"}))).await;
    w.c.act("shipments", &sh, "release", json!({})).await;
    let rows = w.c.get("/api/r/shop_fulfilments").await;
    assert_eq!(rows["total"], 1);
    let f_id = rows["rows"][0]["id"].as_str().unwrap().to_string();
    // The shop is down: kept, and tried again later.
    let before: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("select now()").fetch_one(&owner).await.unwrap();
    keelson::shop::send_due(&st, &owner).await.unwrap();
    let row = w.c.read("shop_fulfilments", &f_id).await;
    assert_eq!(row["status"], "pending");
    assert!(row["last_error"].as_str().unwrap().contains("503"), "{row}");
    // Not due yet: its next try is put a minute on from when it failed. Measured from before the attempt on the
    // database's own clock, not against the time now, so a slow machine can't make a minute pass in between; and
    // asked of this one row, since a pass covers every company.
    let ahead: bool = sqlx::query_scalar("select next_at >= $2 + interval '59 seconds' from shop_fulfilments where id = $1::uuid").bind(&f_id).bind(before).fetch_one(&owner).await.unwrap();
    assert!(ahead, "not due yet");
    sqlx::query("update shop_fulfilments set next_at = now() where id = $1::uuid").bind(&f_id).execute(&owner).await.unwrap();
    assert_eq!(keelson::shop::send_due(&st, &owner).await.unwrap(), 1);
    assert_eq!(w.c.read("shop_fulfilments", &f_id).await["status"], "sent");
    {
        let seen = log.lock().unwrap();
        assert_eq!(seen[0].2, "tok-1");
        let sent = &seen[1].1["fulfillment"];
        assert_eq!(sent["tracking_info"]["number"], "TRK8");
        assert_eq!(sent["tracking_info"]["company"], "Parcel Co");
        assert_eq!(sent["line_items_by_fulfillment_order"], json!([{"fulfillment_order_id":77,"fulfillment_order_line_items":[{"id":701,"quantity":1}]}]), "only what is on this shipment, from what is still open");
    }
    // The rest ships under its own tracking number.
    let sh2 = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/r/shipments/{sh2}"), Some(json!({"carrier":"Parcel Co","tracking_number":"TRK9"}))).await;
    w.c.act("shipments", &sh2, "release", json!({})).await;
    keelson::shop::send_due(&st, &owner).await.unwrap();
    {
        let seen = log.lock().unwrap();
        let sent = &seen.last().unwrap().1["fulfillment"];
        assert_eq!(sent["tracking_info"]["number"], "TRK9");
        assert_eq!(sent["line_items_by_fulfillment_order"][0]["fulfillment_order_line_items"][0]["quantity"], 2);
    }
    assert_books_balance(&mut w.c).await;

    // WooCommerce.
    log.lock().unwrap().clear();
    let conn2 = w.c.make("shop_connections", json!({"name":"Woo","platform":"woocommerce","warehouse_id":w.wh,"shop_url":base})).await;
    w.c.act("shop_connections", &conn2, "set_secret", json!({"secret":"s2"})).await;
    w.c.act("shop_connections", &conn2, "set_shop_token", json!({"token":"ck_a:cs_b"})).await;
    let path2 = w.c.read("shop_connections", &conn2).await["webhook_path"].as_str().unwrap().to_string();
    let woo = json!({"id":900,"number":"900","currency":"GBP","billing":{"first_name":"W","last_name":"X","email":"w@shop.example"},"line_items":[{"sku":"W1","quantity":1,"total":"10.00","price":10}],"shipping_total":"0.00"}).to_string();
    assert_eq!(crate::external::shop_post(&st, &path2, "x-wc-webhook-signature", "s2", &woo).await, StatusCode::OK);
    let so2 = w.c.get("/api/r/sales_orders?sort=number&dir=desc").await["rows"][0]["id"].as_str().unwrap().to_string();
    let sh3 = w.c.act("sales_orders", &so2, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/r/shipments/{sh3}"), Some(json!({"tracking_number":"W1"}))).await;
    w.c.act("shipments", &sh3, "release", json!({})).await;
    keelson::shop::send_due(&st, &owner).await.unwrap();
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen[0].1["status"], "completed");
    assert!(seen[0].2.starts_with("Basic "));
    assert_eq!(seen[1].1["customer_note"], true);
    assert!(seen[1].1["note"].as_str().unwrap().contains("W1"));

    // A shop address cannot point inside the network when that is not allowed.
    let safe = state().await;
    assert!(!safe.cfg.allow_private_urls);
    sqlx::query("update shop_fulfilments set status = 'pending', next_at = now(), attempts = 0 where external_id = '900'").execute(&owner).await.unwrap();
    keelson::shop::send_due(&safe, &owner).await.unwrap();
    let list = w.c.get("/api/r/shop_fulfilments?filter.status=pending").await;
    assert!(list["rows"][0]["last_error"].as_str().unwrap().contains("cannot be used"), "{list}");
}

#[tokio::test]
async fn a_companys_own_rules_stop_things_raise_tasks_and_send_email() {
    let mut st = state().await;
    let mut w = world(&st).await;
    let outbox = Arc::new(Mutex::new(vec![]));
    st.mailer = keelson::mail::Mailer::Capture(outbox.clone());
    w.c.app = keelson::router(st.clone());
    w.c.make("automation_rules", json!({"name":"Needs a reference","resource":"ar_invoices","action":"release","field":"reference","op":"empty","effect":"block","message":"Add the customer's order number first."})).await;
    w.c.make("automation_rules", json!({"name":"Big sale","resource":"ar_invoices","action":"release","field":"total","op":"gt","value":"900","effect":"task","message":"Thank the customer"})).await;
    w.c.make("automation_rules", json!({"name":"Tell finance","resource":"ar_invoices","action":"release","field":"total","op":"gt","value":"900","effect":"email","message":"Big invoice","email_to":"fin@t.example"})).await;
    w.c.make("automation_rules", json!({"name":"Off","resource":"ar_invoices","action":"release","effect":"block","active":false})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"x","qty":"1","unit_price":"1000"}]})).await;
    let (s, v) = w.c.act_raw("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("order number"), "{v}");
    assert_eq!(w.c.read("ar_invoices", &inv).await["status"], "draft");
    assert!(outbox.lock().unwrap().is_empty(), "stopped, so nobody is told");
    w.c.call("PUT", &format!("/api/r/ar_invoices/{inv}"), Some(json!({"reference":"PO1"}))).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let tasks = w.c.get("/api/r/activities").await;
    assert_eq!(tasks["total"], 1);
    assert!(tasks["rows"][0]["subject"].as_str().unwrap().starts_with("Thank the customer"));
    let sent = outbox.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, "fin@t.example");
    assert!(sent[0].subject.contains("Big invoice"));
    // Below the line, neither fires.
    let small = w.c.make("ar_invoices", json!({"party_id":w.customer,"reference":"PO2","lines":[{"description":"x","qty":"1","unit_price":"10"}]})).await;
    w.c.act("ar_invoices", &small, "release", json!({})).await;
    assert_eq!(w.c.get("/api/r/activities").await["total"], 1);
    assert_eq!(outbox.lock().unwrap().len(), 1);
    // Rules are for administrators.
    let role = w.c.get("/api/r/roles?limit=100").await["rows"].as_array().unwrap().iter().find(|r| r["name"] == "Accountant").unwrap()["id"].clone();
    let inv2 = w.c.post("/api/admin/invites", json!({"email":format!("{}@t.example", uuid::Uuid::new_v4()),"role_id":role})).await;
    let mut acct = anon(&st);
    acct.post("/api/auth/accept-invite", json!({"token":inv2["token"],"name":"A","password":"correct-horse-battery"})).await;
    assert_eq!(acct.call("POST", "/api/r/automation_rules", Some(json!({"name":"X","resource":"ar_invoices","action":"release","effect":"block"}))).await.0, StatusCode::FORBIDDEN);
    assert_books_balance(&mut w.c).await;
}


// Woo has no part shipments: each gets a note, and only the last completes the order.
#[tokio::test]
async fn woocommerce_hears_each_shipment_and_completes_on_the_last() {
    let _one_at_a_time = SHOP_SENDING.lock().await;
    let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let (l1, l2) = (log.clone(), log.clone());
    let shop = Router::new()
        .route("/wp-json/wc/v3/orders/{id}", put(move |Json(b): Json<Value>| { let l = l1.clone(); async move { l.lock().unwrap().push(("status".into(), b)); Json(json!({})) } }))
        .route("/wp-json/wc/v3/orders/{id}/notes", post(move |Json(b): Json<Value>| { let l = l2.clone(); async move { l.lock().unwrap().push(("note".into(), b)); Json(json!({})) } }));
    let base = serve(shop).await;
    let st = private_ok(&state().await);
    let mut w = world(&st).await;
    let owner = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap();
    let widget = w.widget.clone();
    w.stock_in(&widget, "10", "4").await;
    let conn = w.c.make("shop_connections", json!({"name":"Woo","platform":"woocommerce","warehouse_id":w.wh,"shop_url":base})).await;
    w.c.act("shop_connections", &conn, "set_secret", json!({"secret":"s2"})).await;
    w.c.act("shop_connections", &conn, "set_shop_token", json!({"token":"ck_a:cs_b"})).await;
    let path = w.c.read("shop_connections", &conn).await["webhook_path"].as_str().unwrap().to_string();
    let order = json!({"id":901,"number":"901","currency":"GBP","billing":{"first_name":"W","last_name":"X","email":"w2@shop.example"},"line_items":[{"id":1,"sku":"W1","quantity":2,"total":"20.00","price":10}],"shipping_total":"0.00"}).to_string();
    assert_eq!(crate::external::shop_post(&st, &path, "x-wc-webhook-signature", "s2", &order).await, StatusCode::OK);
    let so = w.c.get("/api/r/sales_orders").await["rows"][0]["id"].as_str().unwrap().to_string();
    let sh = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    let mut row = w.c.read("shipments", &sh).await;
    row["lines"][0]["qty"] = json!("1");
    w.c.call("PUT", &format!("/api/r/shipments/{sh}"), Some(json!({"lines":row["lines"],"tracking_number":"T1"}))).await;
    w.c.act("shipments", &sh, "release", json!({})).await;
    keelson::shop::send_due(&st, &owner).await.unwrap();
    assert_eq!(log.lock().unwrap().iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["note"], "not completed yet");
    let sh2 = w.c.act("sales_orders", &so, "create_shipment", json!({})).await["redirect"]["id"].as_str().unwrap().to_string();
    w.c.call("PUT", &format!("/api/r/shipments/{sh2}"), Some(json!({"tracking_number":"T2"}))).await;
    w.c.act("shipments", &sh2, "release", json!({})).await;
    keelson::shop::send_due(&st, &owner).await.unwrap();
    assert_eq!(log.lock().unwrap().iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), vec!["note", "status", "note"]);
}

async fn salaried(w: &mut World, code: &str, more: Value) -> String {
    let mut b = json!({"code":code,"name":code,"pay_basis":"salary","annual_salary":"36000","tax_code":"1257L","date_of_birth":"1990-02-03","start_date":"2020-01-01"});
    for (k, v) in more.as_object().unwrap() {
        b[k] = v.clone();
    }
    w.c.make("payroll_employees", b).await
}

async fn release_month(w: &mut World, period: i32, date: &str) -> Value {
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":period,"pay_date":date,"bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "calculate", json!({})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    w.c.read("pay_runs", &run).await
}

// Baby due Sunday 10 January 2027. Fifteen weeks back, the qualifying week is 27 September to 3 October 2026.
// Two monthly paydays fall in the relevant period, 3,000 each: 6,000 x 12 / 2 / 52 = 692.31 a week.
#[tokio::test]
async fn statutory_pay_works_out_earnings_and_checks_the_tests() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let long = salaried(&mut w, "L", json!({})).await;
    let new = salaried(&mut w, "N", json!({"start_date":"2026-06-01"})).await;
    let low = salaried(&mut w, "P", json!({"annual_salary":"6000"})).await;
    for (p, date) in [(4, "2026-07-31"), (5, "2026-08-31"), (6, "2026-09-30"), (7, "2026-10-30")] {
        release_month(&mut w, p, date).await;
    }
    let absence = async |w: &mut World, e: &str, kind: &str, due: Option<&str>| -> String {
        w.c.make("statutory_absences", json!({"employee_id":e,"kind":kind,"start_date":"2026-12-01","end_date":"2027-03-01","expected_date":due})).await
    };
    let a = absence(&mut w, &long, "smp", None).await;
    assert_eq!(w.c.act_raw("statutory_absences", &a, "check", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "needs the due date");
    w.c.call("PUT", &format!("/api/r/statutory_absences/{a}"), Some(json!({"expected_date":"2027-01-10"}))).await;
    w.c.act("statutory_absences", &a, "check", json!({})).await;
    let row = w.c.read("statutory_absences", &a).await;
    assert_eq!(num(&row["average_weekly_earnings"]), d("692.31"), "the October pay is after the qualifying week, so it does not count");
    assert!(row["eligibility"].as_str().unwrap().starts_with("Passes"), "{row}");

    let b = absence(&mut w, &new, "spp", Some("2027-01-10")).await;
    w.c.act("statutory_absences", &b, "check", json!({})).await;
    let why = w.c.read("statutory_absences", &b).await["eligibility"].as_str().unwrap().to_string();
    assert!(why.contains("26 weeks") && why.contains("2026-04-04"), "3 October less 26 weeks: {why}");

    let c = absence(&mut w, &low, "smp", Some("2027-01-10")).await;
    w.c.act("statutory_absences", &c, "check", json!({})).await;
    let row = w.c.read("statutory_absences", &c).await;
    assert_eq!(num(&row["average_weekly_earnings"]), d("115.38"), "500 a month");
    assert!(row["eligibility"].as_str().unwrap().contains("below 129"), "{row}");

    // Sick pay has no earnings test, and looks back from the day before.
    let e = absence(&mut w, &low, "ssp", None).await;
    w.c.act("statutory_absences", &e, "check", json!({})).await;
    let row = w.c.read("statutory_absences", &e).await;
    assert_eq!(num(&row["average_weekly_earnings"]), d("115.38"));
    assert!(row["eligibility"].as_str().unwrap().starts_with("Passes"));
    // Adoption has its own rules, and says so rather than guessing.
    let f = absence(&mut w, &long, "sap", None).await;
    assert_eq!(w.c.act_raw("statutory_absences", &f, "check", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;
}

#[test]
fn average_earnings_look_back_eight_weeks_from_the_last_payday() {
    let dt = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
    // Weekly: eight Fridays, and one before that which falls out. 80 x 8 / 8.
    let mut week = vec![(dt("2026-07-31"), d("999"))];
    for i in 1..=8 {
        week.push((dt("2026-07-31") + chrono::Duration::weeks(i), d("80")));
    }
    assert_eq!(keelson::payroll::average_weekly(&week, dt("2026-09-26"), 52, 2), d("80"));
    assert_eq!(keelson::payroll::average_weekly(&[], dt("2026-09-26"), 52, 2), d("0"));
    assert_eq!(keelson::payroll::qualifying_week(dt("2027-01-13")), (dt("2026-09-27"), dt("2026-10-03")), "any day in the week");
}

// 3,000 a month, net pay: 124 from them and 74.40 from the employer in month one.
#[tokio::test]
async fn enrolling_postponing_and_opting_out_follow_the_rules_and_the_money_comes_back() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let due = salaried(&mut w, "D", json!({})).await;
    let young = salaried(&mut w, "Y", json!({"date_of_birth":"2010-01-01"})).await;
    let little = salaried(&mut w, "L", json!({"annual_salary":"9000"})).await;
    let waits = salaried(&mut w, "W", json!({})).await;
    let today = chrono::Local::now().date_naive();
    let too_far = (today + chrono::Duration::days(120)).to_string();
    assert_eq!(w.c.act_raw("payroll_employees", &waits, "postpone_pension", json!({"until":too_far})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "three months at most");
    let until = (today + chrono::Duration::days(60)).to_string();
    w.c.act("payroll_employees", &waits, "postpone_pension", json!({"until":until})).await;
    let m = w.c.post("/api/r/pension_letters/actions/enrol_due", json!({"date":"2026-04-10"})).await;
    assert!(m["message"].as_str().unwrap().contains("Enrolled 1"), "only the one due: the young, the low paid and the postponed wait: {m}");
    assert_eq!(w.c.read("payroll_employees", &waits).await["pension_member"], false);
    let _ = (&young, &little);
    // Letters are kept and print.
    let letters = w.c.get("/api/r/pension_letters").await;
    let enrolled = letters["rows"].as_array().unwrap().iter().find(|l| l["kind"] == "enrolled").unwrap()["id"].as_str().unwrap().to_string();
    let (s, _, pdf) = crate::external::get_bytes(&w.c, &format!("/api/pdf/pension_letters/{enrolled}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(pdf.starts_with(b"%PDF"));
    assert_eq!(w.c.read("payroll_employees", &young).await["pension_member"], false, "under 22");
    assert_eq!(w.c.read("payroll_employees", &little).await["pension_member"], false, "under 10,000");
    assert!(w.c.post("/api/r/pension_letters/actions/enrol_due", json!({"date":"2026-04-10"})).await["message"].as_str().unwrap().contains("Enrolled 0"), "only once");
    w.c.call("PUT", &format!("/api/r/payroll_employees/{young}"), Some(json!({"payroll_active":false}))).await;
    w.c.call("PUT", &format!("/api/r/payroll_employees/{little}"), Some(json!({"payroll_active":false}))).await;
    w.c.call("PUT", &format!("/api/r/payroll_employees/{waits}"), Some(json!({"payroll_active":false}))).await;

    let first = release_month(&mut w, 1, "2026-04-30").await;
    let line = first["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == json!(due)).unwrap().clone();
    assert_eq!(num(&line["net"]), d("2354.44"));
    let owed = |tb: &[Value]| tb.iter().find(|r| r["code"] == "2225").map_or(d("0"), |r| num(&r["credit"]) - num(&r["debit"]));
    assert_eq!(owed(&w.c.report("trial_balance", "as_of=2100-01-01").await), d("198.40"));

    // Opts out in time: it all comes back. Taxable is now 3,124, so year to date 6,000: 3,903 taxed at 20% is 780.60, less 365.40 paid.
    w.c.act("payroll_employees", &due, "opt_out_pension", json!({"date":"2026-05-01"})).await;
    let second = release_month(&mut w, 2, "2026-05-29").await;
    let line = second["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == json!(due)).unwrap().clone();
    assert_eq!(num(&line["net"]), d("2552.64"), "3,000 + 124 - 415.20 - 156.16");
    assert_eq!(owed(&w.c.report("trial_balance", "as_of=2100-01-01").await), d("0"), "nothing left owed to the scheme");
    assert_books_balance(&mut w.c).await;
    // Once only, and no more contributions.
    let third = release_month(&mut w, 3, "2026-06-30").await;
    let line = third["lines"].as_array().unwrap().iter().find(|l| l["employee_id"] == json!(due)).unwrap().clone();
    let a = amounts_for(&mut w, line["id"].as_str().unwrap()).await;
    assert!(a.iter().all(|(c, _)| !c.starts_with("PEN")), "{a:?}");
    assert_eq!(owed(&w.c.report("trial_balance", "as_of=2100-01-01").await), d("0"));
    assert!(w.c.post("/api/r/pension_letters/actions/enrol_due", json!({"date":"2026-07-01"})).await["message"].as_str().unwrap().contains("Enrolled 0"), "not put straight back");

    // Stopping later keeps what was paid.
    let late = salaried(&mut w, "Z", json!({"pension_member":true})).await;
    sqlx::query("update employees set pension_enrolled_on = '2026-01-01' where id = $1::uuid").bind(&late).execute(&sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.unwrap()).await.unwrap();
    let r = w.c.act("payroll_employees", &late, "opt_out_pension", json!({"date":"2026-07-10"})).await;
    assert_eq!(r["record"]["pension_refund_due"].as_bool(), None, "not shown");
    assert_books_balance(&mut w.c).await;
}

// Appointed 5 October 2026, tax week 27, leaving 26 weeks. Limits from the weekly figures:
// primary 242 x 26 = 6,292; secondary 96 x 26 = 2,496.
#[tokio::test]
async fn a_director_appointed_part_way_through_has_smaller_limits() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    salaried(&mut w, "DIR", json!({"annual_salary":"60000","director":true,"director_from":"2026-10-05"})).await;
    let mut seen = vec![];
    for (p, date) in [(7, "2026-10-30"), (8, "2026-11-30")] {
        let row = release_month(&mut w, p, date).await;
        let a = amounts_for(&mut w, row["lines"][0]["id"].as_str().unwrap()).await;
        let sum = |x: &str| a.iter().filter(|(c, _)| c.starts_with(x)).map(|(_, v)| *v).sum::<rust_decimal::Decimal>();
        seen.push((sum("NI-EE"), sum("NI-ER")));
    }
    assert_eq!(seen[0], (d("0"), d("375.60")), "2,504 over at 15%");
    assert_eq!(seen[1], (d("296.64"), d("750")), "10,000 so far: 3,708 over theirs at 8%, and another 5,000 at 15%");
    assert_books_balance(&mut w.c).await;
}
