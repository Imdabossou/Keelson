use crate::support::*;
use axum::http::StatusCode;
use serde_json::{Value, json};

async fn gl(w: &mut Client, code: &str) -> rust_decimal::Decimal {
    let tb = w.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

fn row<'a>(rows: &'a [Value], code: &str) -> &'a Value {
    rows.iter().find(|r| r["code"] == code).unwrap_or_else(|| panic!("{code}: {rows:?}"))
}

async fn accounts(w: &mut World) -> (String, String) {
    let cash = w.c.get("/api/r/accounts?filter.type=asset&limit=1").await["rows"][0]["id"].as_str().unwrap().to_string();
    let exp = w.c.make("accounts", json!({"code":"6900X","name":"Adjusting","type":"expense"})).await;
    (cash, exp)
}

#[tokio::test]
async fn another_ledger_changes_nothing_in_the_real_books() {
    let st = state().await;
    let mut w = world(&st).await;
    let (cash, exp) = accounts(&mut w).await;
    let ifrs = w.c.make("ledgers", json!({"code":"IFRS","name":"IFRS"})).await;
    let tax = w.c.make("ledgers", json!({"code":"TAX","name":"Tax"})).await;
    let (p, svc) = (w.customer.clone(), w.service.clone());
    let inv = w.c.make("ar_invoices", json!({"party_id":p,"date":"2026-05-01","lines":[{"item_id":svc,"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let before = w.c.get("/api/reports/trial_balance").await.to_string();
    let adj = |ledger: &str, dr: &str, cr: &str, date: &str| json!({"ledger_id":ledger,"date":date,"description":"Lease","lines":[{"account_id":exp,"debit":dr,"credit":"0"},{"account_id":cash,"debit":"0","credit":cr}]});
    let bad = w.c.make("ledger_adjustments", adj(&ifrs, "50", "40", "2026-05-02")).await;
    let (s, m) = w.c.act_raw("ledger_adjustments", &bad, "post", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(m.to_string().contains("don't match"), "{m}");
    let empty = w.c.make("ledger_adjustments", json!({"ledger_id":ifrs,"date":"2026-05-02"})).await;
    assert_eq!(w.c.act_raw("ledger_adjustments", &empty, "post", json!({})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let good = w.c.make("ledger_adjustments", adj(&ifrs, "50", "50", "2026-05-02")).await;
    let on_tax = w.c.make("ledger_adjustments", adj(&tax, "7", "7", "2026-05-02")).await;
    let code = "6900X";
    let tb = |r: Vec<Value>| r.iter().find(|x| x["code"] == code).map(|x| (num(&x["books"]), num(&x["adjustments"]), num(&x["adjusted"])));
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-12-31")).await), None, "a draft counts for nothing");
    w.c.act("ledger_adjustments", &good, "post", json!({})).await;
    w.c.act("ledger_adjustments", &on_tax, "post", json!({})).await;
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-12-31")).await), Some((d("0"), d("50"), d("50"))), "only its own ledger");
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={tax}&as_of=2026-12-31")).await), Some((d("0"), d("7"), d("7"))));
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-05-01")).await), None, "not before its date");
    // The income statement and balance sheet can be asked for with a ledger's adjustments in: 50 more expense, 50 less cash.
    let named = |rows: &[Value], n: &str| rows.iter().find(|x| x["name"] == n).map(|x| num(&x["amount"])).unwrap();
    let plain = w.c.report("income_statement", "from=2026-01-01&to=2026-12-31").await;
    let with = w.c.report("income_statement", &format!("from=2026-01-01&to=2026-12-31&ledger_id={ifrs}")).await;
    assert_eq!(named(&with, "Net profit"), named(&plain, "Net profit") - d("50"));
    assert_eq!(named(&w.c.report("income_statement", &format!("from=2026-01-01&to=2026-05-01&ledger_id={ifrs}")).await, "Net profit"), named(&plain, "Net profit"), "not before its date");
    let plain = w.c.report("balance_sheet", "as_of=2026-12-31").await;
    let with = w.c.report("balance_sheet", &format!("as_of=2026-12-31&ledger_id={ifrs}")).await;
    assert_eq!(named(&with, "Total assets"), named(&plain, "Total assets") - d("50"));
    assert_eq!(named(&with, "Total assets"), named(&with, "Total liabilities and equity"), "and it still balances");
    let (s, m) = w.c.call("GET", &format!("/api/reports/income_statement?ledger_id={ifrs}&branch_id={ifrs}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    // It always balances, and the real figures come through.
    let rows = w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-12-31")).await;
    assert_eq!(rows.iter().map(|r| num(&r["adjusted"])).sum::<rust_decimal::Decimal>(), d("0"));
    assert!(rows.iter().any(|r| num(&r["books"]) != d("0")));
    // The real books haven't moved at all.
    assert_eq!(before, w.c.get("/api/reports/trial_balance").await.to_string());
    assert_books_balance(&mut w.c).await;
    // Posted means fixed; reversing is a mirror.
    let mut rec = w.c.read("ledger_adjustments", &good).await;
    rec["description"] = json!("changed");
    assert_ne!(w.c.call("PUT", &format!("/api/r/ledger_adjustments/{good}"), Some(rec)).await.0, StatusCode::OK);
    assert_ne!(w.c.call("DELETE", &format!("/api/r/ledger_adjustments/{good}"), None).await.0, StatusCode::OK);
    w.c.act("ledger_adjustments", &good, "reverse", json!({"date":"2026-06-01"})).await;
    assert_eq!(w.c.read("ledger_adjustments", &good).await["status"], "reversed");
    assert_eq!(w.c.act_raw("ledger_adjustments", &good, "reverse", json!({"date":"2026-06-01"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-05-20")).await), Some((d("0"), d("50"), d("50"))), "still there before the reversal");
    assert_eq!(tb(w.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-12-31")).await), None);
    // Another company can't read it.
    let mut other = world(&st).await;
    assert!(other.c.report("ledger_trial_balance", &format!("ledger_id={ifrs}&as_of=2026-12-31")).await.iter().all(|r| num(&r["adjustments"]) == d("0")));
}

#[tokio::test]
async fn each_branch_stays_level_when_a_company_asks_for_it() {
    let st = state().await;
    let mut w = world(&st).await;
    let (cash, exp) = accounts(&mut w).await;
    let a = w.c.make("branches", json!({"code":"A","name":"North"})).await;
    let b = w.c.make("branches", json!({"code":"B","name":"South"})).await;
    let je = |w_a: &str, w_b: &str| json!({"date":"2026-05-05","description":"Rent paid by head office","lines":[{"account_id":exp,"debit":"100","credit":"0","branch_id":w_b},{"account_id":cash,"debit":"0","credit":"100","branch_id":w_a}]});
    // Off, as before: nothing extra.
    let off = w.c.make("journals", je(&a, &b)).await;
    w.c.act("journals", &off, "post", json!({})).await;
    assert_eq!(gl(&mut w.c, "1950").await, d("0"));
    w.c.post("/api/admin/company", json!({"balance_branches":true})).await;
    let on = w.c.make("journals", je(&a, &b)).await;
    w.c.act("journals", &on, "post", json!({})).await;
    assert_books_balance(&mut w.c).await;
    let rows = w.c.report("branch_balances", "as_of=2026-12-31").await;
    assert_eq!(num(&row(&rows, "A")["between_branches"]), d("100"), "{rows:?}");
    assert_eq!(num(&row(&rows, "B")["between_branches"]), d("-100"));
    assert_eq!(gl(&mut w.c, "1950").await, d("0"), "they cancel across the company");
    // Reversing undoes it all.
    w.c.act("journals", &on, "reverse", json!({"date":"2026-05-06"})).await;
    let rows = w.c.report("branch_balances", "as_of=2026-12-31").await;
    assert_eq!(num(&row(&rows, "A")["between_branches"]), d("0"), "{rows:?}");
    assert_books_balance(&mut w.c).await;
    // One branch and some lines with none need nothing: there's nobody else to owe.
    let mixed = w.c.make("journals", json!({"date":"2026-05-07","description":"Part tagged","lines":[{"account_id":exp,"debit":"10","credit":"0","branch_id":a},{"account_id":cash,"debit":"0","credit":"10"}]})).await;
    w.c.act("journals", &mixed, "post", json!({})).await;
    assert_eq!(num(&row(&w.c.report("branch_balances", "as_of=2026-12-31").await, "A")["between_branches"]), d("0"));
    // One branch on its own needs nothing.
    let single = w.c.make("journals", je(&a, &a)).await;
    w.c.act("journals", &single, "post", json!({})).await;
    assert_eq!(num(&row(&w.c.report("branch_balances", "as_of=2026-12-31").await, "A")["between_branches"]), d("0"));
}

async fn asset(w: &mut World, cost: &str, life: i32) -> (String, String, String) {
    let (a1, a2, a3) = (
        w.c.make("accounts", json!({"code":"1701","name":"Plant","type":"asset"})).await,
        w.c.make("accounts", json!({"code":"1702","name":"Plant depreciation","type":"asset"})).await,
        w.c.make("accounts", json!({"code":"7701","name":"Depreciation","type":"expense"})).await,
    );
    let class = w.c.make("asset_classes", json!({"code":"PLANT","name":"Plant","method":"straight_line","useful_life_months":life,"asset_account_id":a1,"accumulated_account_id":a2,"expense_account_id":a3})).await;
    let id = w.c.make("assets", json!({"code":"A1","name":"Lathe","class_id":class,"acquired_on":"2026-01-15","cost":cost})).await;
    (id, class, a3)
}

/// Assets go on the ledger by a bill or journal elsewhere, so a test puts the cost there itself.
async fn on_the_ledger(w: &mut World, cost: &str) {
    let plant = w.c.get("/api/r/accounts?filter.code=1701").await["rows"][0]["id"].clone();
    let cash = w.c.get("/api/r/accounts?filter.code=1000").await["rows"][0]["id"].clone();
    let j = w.c.make("journals", json!({"date":"2026-01-15","description":"Buy lathe","lines":[{"account_id":plant,"debit":cost,"credit":"0"},{"account_id":cash,"debit":"0","credit":cost}]})).await;
    w.c.act("journals", &j, "post", json!({})).await;
}

#[tokio::test]
async fn a_transfer_moves_cost_and_depreciation_between_accounts() {
    let st = state().await;
    let mut w = world(&st).await;
    let (id, _, _) = asset(&mut w, "1200", 12).await;
    on_the_ledger(&mut w, "1200").await;
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2026-03-31"})).await;
    assert_eq!(num(&w.c.read("assets", &id).await["accumulated"]), d("300"));
    let (b1, b2) = (w.c.make("accounts", json!({"code":"1711","name":"Vehicles","type":"asset"})).await, w.c.make("accounts", json!({"code":"1712","name":"Vehicles depreciation","type":"asset"})).await);
    let exp = w.c.make("accounts", json!({"code":"7711","name":"Vehicle depreciation","type":"expense"})).await;
    let class2 = w.c.make("asset_classes", json!({"code":"VEH","name":"Vehicles","method":"straight_line","useful_life_months":24,"asset_account_id":b1,"accumulated_account_id":b2,"expense_account_id":exp})).await;
    // Changing the class by editing would strand the ledger, so it's refused.
    let mut rec = w.c.read("assets", &id).await;
    rec["class_id"] = json!(class2);
    let (s, m) = w.c.call("PUT", &format!("/api/r/assets/{id}"), Some(rec.clone())).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m}");
    rec["class_id"] = w.c.read("assets", &id).await["class_id"].clone();
    rec["cost"] = json!("999");
    assert_eq!(w.c.call("PUT", &format!("/api/r/assets/{id}"), Some(rec)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("assets", &id, "transfer", json!({"class_id":class2,"date":"2026-04-01"})).await;
    assert_eq!((gl(&mut w.c, "1701").await, gl(&mut w.c, "1702").await), (d("0"), d("0")));
    assert_eq!((gl(&mut w.c, "1711").await, gl(&mut w.c, "1712").await), (d("1200"), d("-300")));
    assert_eq!(w.c.act_raw("assets", &id, "transfer", json!({"class_id":class2,"date":"2026-04-01"})).await.0, StatusCode::UNPROCESSABLE_ENTITY, "already there");
    // Depreciation carries on, by the new class's life and to its accounts.
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2026-04-30"})).await;
    assert_eq!(gl(&mut w.c, "1712").await, d("-350"), "1,200 over 24 months");
    assert_eq!(gl(&mut w.c, "7711").await, d("50"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_split_adds_back_to_what_there_was_and_the_ledger_doesnt_move() {
    let st = state().await;
    let mut w = world(&st).await;
    let (id, _, _) = asset(&mut w, "1000", 10).await;
    on_the_ledger(&mut w, "1000").await;
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2026-03-31"})).await;
    let tb = w.c.get("/api/reports/trial_balance").await.to_string();
    for bad in [json!({"code":"B","percent":"0"}), json!({"code":"B","percent":"100"}), json!({"code":"","percent":"10"}), json!({"code":"A1","percent":"10"})] {
        assert_ne!(w.c.act_raw("assets", &id, "split", bad.clone()).await.0, StatusCode::OK, "{bad}");
    }
    let r = w.c.act("assets", &id, "split", json!({"code":"A2","name":"Lathe bed","percent":"33.33"})).await;
    let new = r["redirect"]["id"].as_str().unwrap().to_string();
    let (a, b) = (w.c.read("assets", &id).await, w.c.read("assets", &new).await);
    assert_eq!(num(&a["cost"]) + num(&b["cost"]), d("1000"));
    assert_eq!(num(&a["accumulated"]) + num(&b["accumulated"]), d("300"));
    assert_eq!((num(&b["cost"]), num(&b["accumulated"]), b["name"].as_str().unwrap()), (d("333.30"), d("99.99"), "Lathe bed"), "{b}");
    assert_eq!(tb, w.c.get("/api/reports/trial_balance").await.to_string());
    // The new part doesn't start again from the beginning: only April is charged on each.
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2026-04-30"})).await;
    let (a2, b2) = (w.c.read("assets", &id).await, w.c.read("assets", &new).await);
    assert_eq!(num(&a2["accumulated"]) + num(&b2["accumulated"]), d("400"), "{a2} {b2}");
    assert_eq!(gl(&mut w.c, "1702").await, d("-400"));
    // Depreciated to the end, the two together reach the whole cost, to the penny.
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2027-12-31"})).await;
    let (a3, b3) = (w.c.read("assets", &id).await, w.c.read("assets", &new).await);
    assert_eq!(num(&a3["accumulated"]) + num(&b3["accumulated"]), d("1000"));
    assert_eq!(gl(&mut w.c, "1702").await, d("-1000"));
    assert_books_balance(&mut w.c).await;
    // Disposing of each clears the ledger.
    w.c.act("assets", &id, "dispose", json!({"date":"2026-11-01"})).await;
    w.c.act("assets", &new, "dispose", json!({"date":"2026-11-01"})).await;
    assert_eq!((gl(&mut w.c, "1701").await, gl(&mut w.c, "1702").await), (d("0"), d("0")));
    assert_eq!(w.c.act_raw("assets", &id, "split", json!({"code":"Z","percent":"10"})).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn another_depreciation_book_runs_by_its_own_rules_and_never_reaches_the_ledger() {
    let st = state().await;
    let mut w = world(&st).await;
    let (id, class, _) = asset(&mut w, "1200", 12).await;
    on_the_ledger(&mut w, "1200").await;
    let book = w.c.make("asset_books", json!({"code":"TAX","name":"Tax"})).await;
    let rules = w.c.make("asset_book_classes", json!({"book_id":book,"class_id":class,"method":"straight_line","useful_life_months":24})).await;
    let _ = rules;
    let tb = w.c.get("/api/reports/trial_balance").await.to_string();
    let m = w.c.post("/api/r/asset_books/actions/run", json!({"book_id":book,"through":"2026-03-31"})).await;
    assert!(m.to_string().contains("150"), "{m}");
    assert_eq!(tb, w.c.get("/api/reports/trial_balance").await.to_string(), "the ledger is untouched");
    assert_eq!(num(&w.c.read("assets", &id).await["accumulated"]), d("0"));
    // Running it again charges nothing more.
    w.c.post("/api/r/asset_books/actions/run", json!({"book_id":book,"through":"2026-03-31"})).await;
    w.c.post("/api/r/assets/actions/depreciate", json!({"through":"2026-03-31"})).await;
    let reg = w.c.report("asset_book_register", &format!("book_id={book}&as_of=2026-03-31")).await;
    let r = row(&reg, "A1");
    // Book: 3 of 24 months. Ledger: 3 of 12.
    assert_eq!((num(&r["book_charged"]), num(&r["book_value"]), num(&r["ledger_value"]), num(&r["difference"])), (d("150"), d("1050"), d("900"), d("-150")), "{r}");
    let early = w.c.report("asset_book_register", &format!("book_id={book}&as_of=2026-01-31")).await;
    assert_eq!(num(&row(&early, "A1")["book_charged"]), d("50"));
    // A split carries the book across, with no second run from the start.
    let made = w.c.act("assets", &id, "split", json!({"code":"A2","percent":"50"})).await;
    let _ = made;
    let reg = w.c.report("asset_book_register", &format!("book_id={book}&as_of=2026-03-31")).await;
    assert_eq!((num(&row(&reg, "A1")["book_charged"]), num(&row(&reg, "A2")["book_charged"])), (d("75"), d("75")), "{reg:?}");
    w.c.post("/api/r/asset_books/actions/run", json!({"book_id":book,"through":"2026-04-30"})).await;
    let reg = w.c.report("asset_book_register", &format!("book_id={book}&as_of=2026-04-30")).await;
    assert_eq!(num(&row(&reg, "A1")["book_charged"]) + num(&row(&reg, "A2")["book_charged"]), d("200"), "{reg:?}");
    // Disposed assets stop.
    w.c.act("assets", &id, "dispose", json!({"date":"2026-05-15"})).await;
    w.c.post("/api/r/asset_books/actions/run", json!({"book_id":book,"through":"2026-08-31"})).await;
    let reg = w.c.report("asset_book_register", &format!("book_id={book}&as_of=2026-08-31")).await;
    assert!(reg.iter().all(|r| r["code"] != "A1"));
    let tenant: uuid::Uuid = w.c.get("/api/me").await["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, uuid::Uuid::nil()).await.unwrap();
    let last: chrono::NaiveDate = sqlx::query_scalar("select max(period_end) from asset_book_entries where asset_id = $1").bind(id.parse::<uuid::Uuid>().unwrap()).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(last.to_string(), "2026-04-30", "May ends after it went, so no charge for May or later");
    drop(tx);
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn the_income_statement_compares_with_last_year_or_the_period_before() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let bank = c.lookup_id("accounts", "1000").await;
    let (sales, rent, general) = (c.lookup_id("accounts", "4000").await, c.lookup_id("accounts", "6100").await, c.lookup_id("accounts", "6900").await);
    for (date, acct, amount, income) in [
        ("2025-03-05", &sales, "300", true), ("2025-03-06", &rent, "100", false), ("2025-03-07", &general, "40", false),
        ("2026-03-05", &sales, "500", true), ("2026-03-07", &general, "50", false),
    ] {
        let lines = if income { json!([{"account_id":bank,"debit":amount},{"account_id":acct,"credit":amount}]) } else { json!([{"account_id":acct,"debit":amount},{"account_id":bank,"credit":amount}]) };
        let j = c.make("journals", json!({"date":date,"description":"Comparison","lines":lines})).await;
        c.act("journals", &j, "post", json!({})).await;
    }
    let d_ = c.get("/api/reports/income_statement?from=2026-03-01&to=2026-03-31&compare=same_period_last_year").await;
    let labels: Vec<&str> = d_["columns"].as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["Code", "Account", "1 Mar 2026 to 31 Mar 2026", "1 Mar 2025 to 31 Mar 2025", "Change"]);
    let rows = d_["rows"].as_array().unwrap();
    let line = |name: &str| rows.iter().find(|r| r["name"] == name).map(|r| (num(&r["amount"]), num(&r["compare"]), num(&r["change"]))).unwrap();
    assert_eq!(line("Sales"), (d("500"), d("300"), d("200")));
    // Rent was only paid last year, and still shows, in its place among the overheads.
    assert_eq!(line("Rent"), (d("0"), d("100"), d("-100")));
    assert_eq!(line("General expenses"), (d("50"), d("40"), d("10")));
    assert_eq!(line("Total overheads"), (d("50"), d("140"), d("-90")));
    assert_eq!(line("Net profit"), (d("450"), d("160"), d("290")));
    let order: Vec<&str> = rows.iter().filter_map(|r| r["code"].as_str()).collect();
    assert_eq!(order, ["4000", "6100", "6900"]);
    // The month before had nothing.
    let prev = c.report("income_statement", "from=2026-03-01&to=2026-03-31&compare=previous_period").await;
    let net = prev.iter().find(|r| r["name"] == "Net profit").unwrap();
    assert_eq!((num(&net["amount"]), num(&net["compare"]), num(&net["change"])), (d("450"), d("0"), d("450")));
    // Without a comparison it is the same report as before.
    let plain = c.get("/api/reports/income_statement?from=2026-03-01&to=2026-03-31").await;
    assert_eq!(plain["columns"].as_array().unwrap().len(), 3);
    assert!(plain["rows"].as_array().unwrap().iter().all(|r| r.get("compare").is_none()));
    assert_eq!(c.call("GET", "/api/reports/income_statement?compare=next_week", None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // The exports carry the extra columns.
    let q = "from=2026-03-01&to=2026-03-31&compare=same_period_last_year";
    let (s, _, csv) = crate::external::get_bytes(&c, &format!("/api/reports/income_statement/export.csv?{q}")).await;
    let csv = String::from_utf8(csv).unwrap();
    assert_eq!(s, StatusCode::OK);
    assert!(csv.lines().next().unwrap().contains("1 Mar 2025 to 31 Mar 2025") && csv.contains("Change"), "{csv}");
    assert!(csv.lines().any(|l| l.contains("Rent") && l.contains("-100")), "{csv}");
    for kind in ["pdf", "xlsx"] {
        let (s, _, bytes) = crate::external::get_bytes(&c, &format!("/api/reports/income_statement/export.{kind}?{q}")).await;
        assert_eq!(s, StatusCode::OK, "{kind}");
        assert!(bytes.len() > 500, "{kind}");
    }
}

#[tokio::test]
async fn budgets_follow_the_financial_year_month_by_month() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    c.post("/api/admin/company", json!({"year_start_month":4})).await;
    let bank = c.lookup_id("accounts", "1000").await;
    let (sales, rent) = (c.lookup_id("accounts", "4000").await, c.lookup_id("accounts", "6100").await);
    // Rent, 1200 over the year from April 2026: 100 a month.
    let rb = c.make("budgets", json!({"account_id":rent,"year":2026,"amount":"1200"})).await;
    let r = c.read("budgets", &rb).await;
    assert_eq!(r["spread"], "evenly");
    // Sales, 1000 at first: 83.33 for eleven months and 83.37 for the last.
    let sb = c.make("budgets", json!({"account_id":sales,"year":2026,"amount":"1000"})).await;
    let s = c.read("budgets", &sb).await;
    let lines = s["lines"].as_array().unwrap().clone();
    assert_eq!(lines.len(), 12);
    assert_eq!(lines[0]["month_label"], "April 2026");
    assert_eq!(lines[11]["month_label"], "March 2027");
    assert_eq!(num(&lines[0]["amount"]), d("83.33"));
    assert_eq!(num(&lines[11]["amount"]), d("83.37"));
    // Then entered by month: 500 in April, 300 in May, nothing else. The year becomes 800.
    let by_month: Vec<Value> = lines.iter().enumerate().map(|(i, l)| json!({"id": l["id"], "amount": match i { 0 => "500", 1 => "300", _ => "0" }})).collect();
    let (st_, body) = c.call("PUT", &format!("/api/r/budgets/{sb}"), Some(json!({"spread":"by_month","version":s["version"],"lines":by_month}))).await;
    assert!(st_.is_success(), "{body}");
    assert_eq!(num(&c.read("budgets", &sb).await["amount"]), d("800"));
    // Leaving May off the lines does not lose a month: it comes back at nothing, and the year is what is left, 500.
    let s = c.read("budgets", &sb).await;
    let without_may: Vec<Value> = s["lines"].as_array().unwrap().iter().filter(|l| l["month_label"] != "May 2026").map(|l| json!({"id": l["id"], "amount": l["amount"]})).collect();
    assert_eq!(without_may.len(), 11);
    c.call("PUT", &format!("/api/r/budgets/{sb}"), Some(json!({"version":s["version"],"lines":without_may}))).await;
    let s = c.read("budgets", &sb).await;
    let lines = s["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 12, "{s}");
    assert_eq!((lines[1]["month_label"].as_str(), num(&lines[1]["amount"])), (Some("May 2026"), d("0")), "{s}");
    assert_eq!(num(&s["amount"]), d("500"));
    // Put back as it was for the rest.
    let back: Vec<Value> = lines.iter().map(|l| json!({"id": l["id"], "amount": if l["month_label"] == "May 2026" { json!("300") } else { l["amount"].clone() }})).collect();
    c.call("PUT", &format!("/api/r/budgets/{sb}"), Some(json!({"version":s["version"],"lines":back}))).await;
    assert_eq!(num(&c.read("budgets", &sb).await["amount"]), d("800"));

    for (date, acct, amount, income) in [("2026-03-15", &rent, "50", false), ("2026-04-10", &rent, "90", false), ("2026-05-10", &rent, "120", false), ("2026-04-20", &sales, "450", true)] {
        let lines = if income { json!([{"account_id":bank,"debit":amount},{"account_id":acct,"credit":amount}]) } else { json!([{"account_id":acct,"debit":amount},{"account_id":bank,"credit":amount}]) };
        let j = c.make("journals", json!({"date":date,"description":"Budget check","lines":lines})).await;
        c.act("journals", &j, "post", json!({})).await;
    }
    let line = |rows: &[Value], code: &str| rows.iter().find(|r| r["code"] == code).map(|r| (num(&r["budget"]), num(&r["actual"]), num(&r["variance"]), num(&r["year_budget"])));
    // April and May: the March rent belongs to the year before.
    let two = c.report("budget_vs_actual", "from=2026-04-01&to=2026-05-31").await;
    assert_eq!(line(&two, "6100"), Some((d("200"), d("210"), d("10"), d("1200"))));
    assert_eq!(line(&two, "4000"), Some((d("800"), d("450"), d("-350"), d("800"))));
    // Part way through May, May's budget counts in full.
    let part = c.report("budget_vs_actual", "from=2026-04-01&to=2026-05-10").await;
    assert_eq!(line(&part, "6100"), Some((d("200"), d("210"), d("10"), d("1200"))));
    // The year before has no budgets, so nothing to set against.
    assert!(c.report("budget_vs_actual", "from=2025-04-01&to=2026-03-31").await.is_empty());

    // Moving a budget to another year moves its months; entered amounts keep their order.
    let r = c.read("budgets", &rb).await;
    c.call("PUT", &format!("/api/r/budgets/{rb}"), Some(json!({"year":2027,"version":r["version"]}))).await;
    assert_eq!(c.read("budgets", &rb).await["lines"][0]["month_label"], "April 2027");
    let s = c.read("budgets", &sb).await;
    c.call("PUT", &format!("/api/r/budgets/{sb}"), Some(json!({"year":2027,"version":s["version"]}))).await;
    let s = c.read("budgets", &sb).await;
    assert_eq!((s["lines"][0]["month_label"].as_str(), num(&s["lines"][0]["amount"])), (Some("April 2027"), d("500")));
    // A new year start lines them up again when the budget is next saved.
    c.post("/api/admin/company", json!({"year_start_month":1})).await;
    c.call("PUT", &format!("/api/r/budgets/{sb}"), Some(json!({"version":s["version"]}))).await;
    let s = c.read("budgets", &sb).await;
    assert_eq!((s["lines"][0]["month_label"].as_str(), num(&s["lines"][0]["amount"])), (Some("January 2027"), d("500")));
    assert_eq!((s["lines"][1]["month_label"].as_str(), num(&s["lines"][1]["amount"])), (Some("February 2027"), d("300")));
    assert_eq!(num(&s["amount"]), d("800"));
    assert_eq!(c.call("POST", "/api/r/budgets", Some(json!({"account_id":rent,"year":1800,"amount":"1"}))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
}
