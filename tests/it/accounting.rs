use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn journal_must_balance_and_posted_entries_are_immutable() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let (cash, rent) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "6100").await);
    let bad = c.make("journals", json!({"description":"bad","lines":[{"account_id":cash,"debit":"100"},{"account_id":rent,"credit":"90"}]})).await;
    let (s, v) = c.act_raw("journals", &bad, "post", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(v["error"].as_str().unwrap().contains("out of balance"), "{v}");

    let good = c.make("journals", json!({"description":"rent","lines":[{"account_id":rent,"debit":"100"},{"account_id":cash,"credit":"100"}]})).await;
    c.act("journals", &good, "post", json!({})).await;
    assert_eq!(c.read("journals", &good).await["status"], "posted");

    let (s, _) = c.call("PUT", &format!("/api/r/journals/{good}"), Some(json!({"description":"tampered"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = c.call("DELETE", &format!("/api/r/journals/{good}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    // Even raw SQL as the application's role cannot change a posted entry.
    let me = c.get("/api/me").await;
    let tenant: uuid::Uuid = me["tenant"]["id"].as_str().unwrap().parse().unwrap();
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    let id: uuid::Uuid = good.parse().unwrap();
    assert!(sqlx::query("update journal_lines set debit = 1 where journal_id = $1").bind(id).execute(&mut *tx).await.is_err());
    drop(tx);
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("update journals set date = date + 1 where id = $1").bind(id).execute(&mut *tx).await.is_err());
    drop(tx);
    let mut tx = keelson::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("delete from journals where id = $1").bind(id).execute(&mut *tx).await.is_err());
    drop(tx);
    assert_books_balance(&mut c).await;
}

#[tokio::test]
async fn reversal_cancels_the_entry_and_can_only_happen_once() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let (cash, rent) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "6100").await);
    let j = c.make("journals", json!({"lines":[{"account_id":rent,"debit":"250.55"},{"account_id":cash,"credit":"250.55"}]})).await;
    c.act("journals", &j, "post", json!({})).await;
    c.act("journals", &j, "reverse", json!({})).await;
    assert_eq!(c.read("journals", &j).await["status"], "reversed");
    let (s, _) = c.act_raw("journals", &j, "reverse", json!({})).await;
    assert_ne!(s, StatusCode::OK);
    let tb = c.report("trial_balance", "").await;
    assert_eq!(tb.len(), 1, "everything should net to nothing: {tb:?}");
}

#[tokio::test]
async fn closed_period_refuses_postings_until_reopened() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let (cash, rent) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "6100").await);
    let today = chrono::Local::now().date_naive();
    let today_s = today.to_string();
    let periods = c.get("/api/r/fiscal_periods?limit=500").await;
    let period = periods["rows"].as_array().unwrap().iter().find(|p| p["start_date"].as_str().unwrap() <= today_s.as_str() && p["end_date"].as_str().unwrap() >= today_s.as_str()).unwrap()["id"].as_str().unwrap().to_string();

    let draft = c.make("journals", json!({"lines":[{"account_id":rent,"debit":"10"},{"account_id":cash,"credit":"10"}]})).await;
    let (s, v) = c.act_raw("fiscal_periods", &period, "close", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "drafts must block closing: {v}");
    c.call("DELETE", &format!("/api/r/journals/{draft}"), None).await;
    c.act("fiscal_periods", &period, "close", json!({})).await;

    // A closed period cannot be edited or deleted out of the way.
    let (s, _) = c.call("PUT", &format!("/api/r/fiscal_periods/{period}"), Some(json!({"name":"Moved"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = c.call("DELETE", &format!("/api/r/fiscal_periods/{period}"), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let j = c.make("journals", json!({"lines":[{"account_id":rent,"debit":"10"},{"account_id":cash,"credit":"10"}]})).await;
    let (s, v) = c.act_raw("journals", &j, "post", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("open financial period"), "{v}");
    c.act("fiscal_periods", &period, "reopen", json!({})).await;
    c.act("journals", &j, "post", json!({})).await;
}

#[tokio::test]
async fn control_accounts_cannot_be_posted_to_by_hand() {
    let st = state().await;
    let mut c = company(&st, "GBP").await;
    let (ar, cash) = (c.lookup_id("accounts", "1100").await, c.lookup_id("accounts", "1000").await);
    let j = c.make("journals", json!({"lines":[{"account_id":ar,"debit":"10"},{"account_id":cash,"credit":"10"}]})).await;
    let (s, v) = c.act_raw("journals", &j, "post", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("control account"), "{v}");
}

#[tokio::test]
async fn invoice_tax_and_partial_payment_keep_ledgers_in_step() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"2","unit_price":"500","tax_code_id":w.std}]})).await;
    let draft = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&draft["subtotal"]), d("1000"));
    assert_eq!(num(&draft["tax_total"]), d("200"));
    assert_eq!(num(&draft["total"]), d("1200"));
    w.c.act("ar_invoices", &inv, "release", json!({})).await;

    // A released invoice can no longer be edited.
    let (s, _) = w.c.call("PUT", &format!("/api/r/ar_invoices/{inv}"), Some(json!({"notes":"x"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_books_balance(&mut w.c).await;

    let pay = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"500","lines":[{"invoice_id":inv,"amount":"500"}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("700"));
    assert_books_balance(&mut w.c).await;

    // A payment cannot settle more than is open or more than it holds.
    let pay2 = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"1000"})).await;
    w.c.act("ar_payments", &pay2, "release", json!({})).await;
    let (s, _) = w.c.act_raw("ar_payments", &pay2, "apply", json!({"invoice_id":inv,"amount":"701"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    w.c.act("ar_payments", &pay2, "apply", json!({"invoice_id":inv,"amount":"700"})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    assert_eq!(num(&w.c.read("ar_payments", &pay2).await["unapplied"]), d("300"));
    assert_books_balance(&mut w.c).await;

    // An applied invoice cannot be voided; an unapplied payment can.
    let (s, _) = w.c.act_raw("ar_invoices", &inv, "void", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let pay3 = w.c.make("ar_payments", json!({"party_id":w.customer,"bank_account_id":w.bank,"amount":"50"})).await;
    w.c.act("ar_payments", &pay3, "release", json!({})).await;
    w.c.act("ar_payments", &pay3, "void", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn credit_note_reduces_an_invoice() {
    let st = state().await;
    let mut w = world(&st).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Work","qty":"1","unit_price":"300"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let cr = w.c.make("ar_invoices", json!({"party_id":w.customer,"doc_type":"credit","lines":[{"description":"Refund","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &cr, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    w.c.act("ar_invoices", &cr, "apply_credit", json!({"invoice_id":inv,"amount":"100"})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("200"));
    assert_eq!(num(&w.c.read("ar_invoices", &cr).await["open_balance"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn foreign_currency_receipt_realises_exchange_gain() {
    let st = state().await;
    let mut w = world(&st).await;
    let eur_gl = w.c.lookup_id("accounts", "1010").await;
    let eur_bank = w.c.make("bank_accounts", json!({"code":"BEUR","name":"Euro bank","account_id":eur_gl,"currency":"EUR"})).await;
    let cust = w.c.make("customers", json!({"code":"CEU","name":"Euro customer","currency":"EUR"})).await;
    // Billed at 0.80, paid at 0.90: 1000 EUR carried at 800 GBP, received as 900 GBP.
    let inv = w.c.make("ar_invoices", json!({"party_id":cust,"rate":"0.80","lines":[{"description":"Work","qty":"1","unit_price":"1000"}]})).await;
    assert_eq!(w.c.read("ar_invoices", &inv).await["currency"], "EUR", "currency should come from the customer");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":cust,"bank_account_id":eur_bank,"rate":"0.90","amount":"1000","lines":[{"invoice_id":inv,"amount":"1000"}]})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    let fx = pnl.iter().find(|r| r["code"] == "4910").unwrap();
    assert_eq!(num(&fx["amount"]), d("100"), "{pnl:?}");
    let inv_row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&inv_row["open_base"]), d("0"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn foreign_currency_payment_realises_exchange_loss_on_payables() {
    let st = state().await;
    let mut w = world(&st).await;
    let usd_gl = w.c.lookup_id("accounts", "1010").await;
    let bank = w.c.make("bank_accounts", json!({"code":"BUSD","name":"Dollar bank","account_id":usd_gl,"currency":"USD"})).await;
    let v = w.c.make("vendors", json!({"code":"VUS","name":"US vendor","currency":"USD"})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":v,"rate":"0.75","lines":[{"description":"Licence","qty":"1","unit_price":"333.33"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    // Two part payments at a worse rate, including rounding on thirds.
    for (amt, _) in [("111.11", 1), ("222.22", 2)] {
        let p = w.c.make("ap_payments", json!({"party_id":v,"bank_account_id":bank,"rate":"0.80","amount":amt,"lines":[{"invoice_id":bill,"amount":amt}]})).await;
        w.c.act("ap_payments", &p, "release", json!({})).await;
        assert_books_balance(&mut w.c).await;
    }
    let row = w.c.read("ap_bills", &bill).await;
    assert_eq!(num(&row["open_balance"]), d("0"));
    assert_eq!(num(&row["open_base"]), d("0"));
    let pnl = w.c.report("income_statement", "from=2000-01-01&to=2100-01-01").await;
    let fx = pnl.iter().find(|r| r["code"] == "4910").unwrap();
    assert!(num(&fx["amount"]) < d("0"), "paying at a worse rate is a loss: {fx}");
}

#[tokio::test]
async fn missing_exchange_rate_is_a_clear_error() {
    let st = state().await;
    let mut w = world(&st).await;
    let cust = w.c.make("customers", json!({"code":"CCH","name":"Swiss customer","currency":"CHF"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":cust,"lines":[{"description":"Work","qty":"1","unit_price":"10"}]})).await;
    let (s, v) = w.c.act_raw("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["error"].as_str().unwrap().contains("No exchange rate"), "{v}");
    w.c.make("exchange_rates", json!({"currency":"CHF","rate_date":"2000-01-01","rate":"0.9"})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total_base"]), d("9"));
}

#[tokio::test]
async fn yen_and_dinar_documents_round_to_their_own_decimals() {
    let st = state().await;
    let mut w = world(&st).await;
    let jp = w.c.make("customers", json!({"code":"CJP","name":"Tokyo customer","currency":"JPY"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":jp,"rate":"0.0051","lines":[{"description":"Work","qty":"1.5","unit_price":"333"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("500"), "1.5 x 333 = 499.5 rounds to whole yen");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total_base"]), d("2.55"));
    let kw = w.c.make("customers", json!({"code":"CKW","name":"Kuwait customer","currency":"KWD"})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":kw,"rate":"2.5","lines":[{"description":"Work","qty":"1","unit_price":"10.1239"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total"]), d("10.124"), "dinars keep three places");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["total_base"]), d("25.31"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_company_can_keep_its_books_in_yen() {
    let st = state().await;
    let mut c = company(&st, "JPY").await;
    let gl = c.lookup_id("accounts", "1000").await;
    let bank = c.make("bank_accounts", json!({"code":"B","name":"Bank","account_id":gl,"currency":"JPY"})).await;
    let cust = c.make("customers", json!({"code":"C","name":"Cust"})).await;
    let tax = c.lookup_id("tax_codes", "STD").await;
    let inv = c.make("ar_invoices", json!({"party_id":cust,"lines":[{"description":"A","qty":"1","unit_price":"1999","tax_code_id":tax},{"description":"B","qty":"3","unit_price":"33","tax_code_id":tax}]})).await;
    c.act("ar_invoices", &inv, "release", json!({})).await;
    let row = c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["tax_total"]), d("420"), "400 + 20: tax is whole yen per line");
    let pay = c.make("ar_payments", json!({"party_id":cust,"bank_account_id":bank,"amount":row["total"],"lines":[{"invoice_id":inv,"amount":row["total"]}]})).await;
    c.act("ar_payments", &pay, "release", json!({})).await;
    let me = c.get("/api/me").await;
    assert_eq!(me["tenant"]["base_decimals"], 0);
    assert_books_balance(&mut c).await;
}

#[tokio::test]
async fn revaluation_moves_open_balances_and_settlement_books_only_the_rest() {
    let st = state().await;
    let mut w = world(&st).await;
    let eur_gl = w.c.lookup_id("accounts", "1010").await;
    let bank = w.c.make("bank_accounts", json!({"code":"BE","name":"Euro bank","account_id":eur_gl,"currency":"EUR"})).await;
    let cust = w.c.make("customers", json!({"code":"CE","name":"Euro customer","currency":"EUR"})).await;
    let vend = w.c.make("vendors", json!({"code":"VE","name":"Euro vendor","currency":"EUR"})).await;
    let fx = |rows: Vec<serde_json::Value>| rows.iter().find(|r| r["code"] == "4910").map(|r| num(&r["amount"])).unwrap_or_default();
    let today = chrono::Local::now().date_naive();
    let pnl = "from=2000-01-01&to=2100-01-01";

    // 1000 receivable at 0.80, 500 payable at 0.80, and 200 unapplied cash in at 0.80.
    let inv = w.c.make("ar_invoices", json!({"party_id":cust,"rate":"0.80","lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":vend,"rate":"0.80","lines":[{"description":"W","qty":"1","unit_price":"500"}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let pay = w.c.make("ar_payments", json!({"party_id":cust,"bank_account_id":bank,"rate":"0.80","amount":"200"})).await;
    w.c.act("ar_payments", &pay, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    // The rate moves to 0.90. Refused without a rate on file, then runs.
    w.c.make("exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.90"})).await;
    let m = w.c.post("/api/r/fx_revaluations/actions/run", json!({"date":today})).await;
    assert!(m["message"].as_str().unwrap().contains("Revalued 4"), "{m}");
    // Receivable +100, payable -50, unapplied cash -20, bank (200 EUR) +20.
    assert_eq!(fx(w.c.report("income_statement", pnl).await), d("50"));
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_base"]), d("900"));
    assert_books_balance(&mut w.c).await;

    // Running again at the same rate changes nothing.
    w.c.post("/api/r/fx_revaluations/actions/run", json!({"date":today})).await;
    assert_eq!(fx(w.c.report("income_statement", pnl).await), d("50"));

    // Settling at 0.95 books only the movement since revaluation: 800 x 0.05 on the rest.
    let p2 = w.c.make("ar_payments", json!({"party_id":cust,"bank_account_id":bank,"rate":"0.95","amount":"1000","lines":[{"invoice_id":inv,"amount":"1000"}]})).await;
    w.c.act("ar_payments", &p2, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_base"]), d("0"));
    assert_eq!(fx(w.c.report("income_statement", pnl).await), d("100"), "50 from revaluation + 1000 x 0.05 on settlement");

    // A revalued document can still be voided, with no residue in the ledger.
    let v = w.c.make("ap_bills", json!({"party_id":vend,"rate":"0.80","lines":[{"description":"X","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ap_bills", &v, "release", json!({})).await;
    w.c.post("/api/r/fx_revaluations/actions/run", json!({"date":today})).await;
    w.c.act("ap_bills", &v, "void", json!({})).await;
    w.c.act("ar_payments", &pay, "void", json!({})).await;
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn compound_tax_posts_each_component() {
    let st = state().await;
    let mut w = world(&st).await;
    let (gst, qst) = (w.c.lookup_id("accounts", "2100").await, w.c.make("accounts", json!({"code":"2110","name":"QST payable","type":"liability"})).await);
    // 5% on the net, then 9.975% on the net plus the first tax.
    let code = w.c.make("tax_codes", json!({"code":"QC","name":"Quebec","rate":"0","lines":[
        {"name":"GST","rate":"5","sales_account_id":gst},
        {"name":"QST","rate":"9.975","compound":true,"sales_account_id":qst}]})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"W","qty":"1","unit_price":"100","tax_code_id":code}]})).await;
    let row = w.c.read("ar_invoices", &inv).await;
    assert_eq!(num(&row["tax_total"]), d("15.47"), "5.00 + 105 x 9.975% = 10.47");
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let tb = w.c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "2100").unwrap()["credit"]), d("5"));
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "2110").unwrap()["credit"]), d("10.47"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn tax_zone_chooses_the_code_unless_someone_picks_another() {
    let st = state().await;
    let mut w = world(&st).await;
    let zero = w.c.lookup_id("tax_codes", "ZERO").await;
    let red = w.c.lookup_id("tax_codes", "RED").await;
    let zone = w.c.make("tax_zones", json!({"code":"EXPORT","name":"Export","lines":[{"tax_code_id":zero}]})).await;
    let cust = w.c.make("customers", json!({"code":"CX","name":"Overseas","tax_zone_id":zone})).await;
    let so = w.c.make("sales_orders", json!({"party_id":cust,"lines":[{"item_id":w.widget,"qty":"1"}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &so).await["tax_total"]), d("0"), "zone rule beats the item's 20%");
    let so = w.c.make("sales_orders", json!({"party_id":cust,"lines":[{"item_id":w.widget,"qty":"1","tax_code_id":red}]})).await;
    assert_eq!(num(&w.c.read("sales_orders", &so).await["tax_total"]), d("5"), "a code chosen on the line stands");
    // A customer's default tax covers lines with no item.
    let c2 = w.c.make("customers", json!({"code":"CD","name":"Default","tax_code_id":w.std})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":c2,"lines":[{"description":"W","qty":"1","unit_price":"10"}]})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["tax_total"]), d("2"));
}

#[tokio::test]
async fn tax_return_boxes_reverse_charge_and_late_entries() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let rc = w.c.make("tax_codes", json!({"code":"RC","name":"Reverse charge","rate":"20","reverse_charge":true})).await;
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"S","qty":"1","unit_price":"1000","tax_code_id":w.std}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"P","qty":"1","unit_price":"400","tax_code_id":w.std}]})).await;
    w.c.act("ap_bills", &bill, "release", json!({})).await;
    let imp = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"Imported service","qty":"1","unit_price":"100","tax_code_id":rc}]})).await;
    assert_eq!(num(&w.c.read("ap_bills", &imp).await["total"]), d("100"), "reverse charged tax is not paid to the vendor");
    w.c.act("ap_bills", &imp, "release", json!({})).await;
    assert_books_balance(&mut w.c).await;

    let ret = w.c.make("tax_returns", json!({"from_date":today,"to_date":today})).await;
    w.c.act("tax_returns", &ret, "calculate", json!({})).await;
    let r = w.c.read("tax_returns", &ret).await;
    assert_eq!(num(&r["box1"]), d("220"), "200 output + 20 reverse charge");
    assert_eq!(num(&r["box4"]), d("100"), "80 input + 20 reverse charge");
    assert_eq!(num(&r["box5"]), d("120"));
    assert_eq!(num(&r["box6"]), d("1000"));
    assert_eq!(num(&r["box7"]), d("500"));
    w.c.act("tax_returns", &ret, "finalise", json!({})).await;
    let (s, _) = w.c.act_raw("tax_returns", &ret, "calculate", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a final return is locked");

    // Voiding after a return was final falls into the next return, and nothing is counted twice.
    w.c.act("ar_invoices", &inv, "void", json!({})).await;
    let next = w.c.make("tax_returns", json!({"from_date":today,"to_date":today})).await;
    w.c.act("tax_returns", &next, "calculate", json!({})).await;
    let n = w.c.read("tax_returns", &next).await;
    assert_eq!(num(&n["box1"]), d("-200"));
    assert_eq!(num(&n["box6"]), d("-1000"));
    let sum = w.c.report("tax_summary", "from=2000-01-01&to=2100-01-01").await;
    assert_eq!(num(&sum.iter().find(|r| r["name"] == "Total").unwrap()["output_tax"]), d("20"));
    w.c.get("/api/reports/tax_detail?from=2000-01-01&to=2100-01-01").await;
}

pub async fn two_companies(st: &keelson::AppState) -> (Client, String, String) {
    let mut c = company(st, "GBP").await;
    let parent = c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    c.post("/api/auth/company", json!({"company":"Euro Sub","base_currency":"EUR"})).await;
    let sub = c.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    c.post("/api/auth/switch", json!({"tenant_id":parent})).await;
    (c, parent, sub)
}

#[tokio::test]
async fn group_report_translates_and_eliminates_intercompany() {
    let st = state().await;
    let (mut c, parent, sub) = two_companies(&st).await;
    let today = chrono::Local::now().date_naive();
    c.make("exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.80"})).await;
    let (cash, capital) = (c.lookup_id("accounts", "1000").await, c.lookup_id("accounts", "3000").await);
    let j = c.make("journals", json!({"lines":[{"account_id":cash,"debit":"10000"},{"account_id":capital,"credit":"10000"}]})).await;
    c.act("journals", &j, "post", json!({})).await;

    // Find the sub's rent account while in it, then pay rent for it: EUR 500 at GBP 400.
    c.post("/api/auth/switch", json!({"tenant_id":sub})).await;
    let their_rent = c.lookup_id("accounts", "6100").await;
    c.post("/api/auth/switch", json!({"tenant_id":parent})).await;
    let (s, v) = c.call("POST", "/api/group/intercompany", Some(json!({"to_company":sub,"date":today,"description":"Rent for sub","amount":"400","from_account":cash,"to_account":their_rent}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "a rate is needed across currencies: {v}");
    c.post("/api/group/intercompany", json!({"to_company":sub,"date":today,"description":"Rent for sub","amount":"400","from_account":cash,"to_account":their_rent,"rate":"1.25"})).await;
    assert_books_balance(&mut c).await;
    c.post("/api/auth/switch", json!({"tenant_id":sub})).await;
    let tb = c.report("trial_balance", "").await;
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "6100").unwrap()["debit"]), d("500"));
    assert_eq!(num(&tb.iter().find(|r| r["code"] == "1400").unwrap()["credit"]), d("500"));
    assert_books_balance(&mut c).await;
    c.post("/api/auth/switch", json!({"tenant_id":parent})).await;

    let g = c.get(&format!("/api/group/report?report=balance_sheet&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}"));
    assert_eq!(num(&row("Intercompany balances")["total"]), d("0"), "owed within the group is eliminated: {rows:?}");
    assert_eq!(num(&row("Total assets")["total"]), d("9600"));
    assert_eq!(num(&row("Total assets")["total"]), num(&row("Total liabilities and equity")["total"]), "{rows:?}");
    assert_eq!(num(&row("Intercompany out of balance")["total"]), d("0"));
    let g = c.get(&format!("/api/group/report?report=income_statement&from=2000-01-01&companies={parent},{sub}")).await;
    let rows = g["rows"].as_array().unwrap();
    assert_eq!(num(&rows.iter().find(|r| r["name"] == "Net profit").unwrap()["total"]), d("-400"), "the rent, translated");
    assert_eq!(c.get("/api/group/companies").await["rows"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn group_access_needs_rights_in_every_company() {
    let st = state().await;
    let (mut c, parent, _) = two_companies(&st).await;
    let mut stranger = company(&st, "GBP").await;
    let mine = stranger.get("/api/me").await["tenant"]["id"].as_str().unwrap().to_string();
    let (s, _) = stranger.call("GET", &format!("/api/group/report?companies={mine},{parent}"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "cannot include a company you are not in");
    let cash = stranger.lookup_id("accounts", "1000").await;
    let (s, _) = stranger.call("POST", "/api/group/intercompany", Some(json!({"to_company":parent,"date":"2030-01-01","description":"x","amount":"1","from_account":cash,"to_account":cash}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "cannot post into a company you are not in");
    assert_eq!(c.get("/api/r/journals").await["total"], 0);

    // A failure on the second company's side leaves nothing on the first.
    let (cash2, sub) = (c.lookup_id("accounts", "1000").await, c.get("/api/group/companies").await["rows"].as_array().unwrap().iter().find(|r| r["id"] != parent.as_str()).unwrap()["id"].as_str().unwrap().to_string());
    let (s, _) = c.call("POST", "/api/group/intercompany", Some(json!({"to_company":sub,"date":"2031-01-01","description":"x","amount":"1","from_account":cash2,"to_account":uuid::Uuid::new_v4(),"rate":"1"}))).await;
    assert_ne!(s, StatusCode::OK);
    assert_eq!(c.get("/api/r/journals").await["total"], 0, "all or nothing");
}
