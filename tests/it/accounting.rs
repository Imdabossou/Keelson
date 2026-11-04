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
    let mut tx = ledgerwright::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    let id: uuid::Uuid = good.parse().unwrap();
    assert!(sqlx::query("update journal_lines set debit = 1 where journal_id = $1").bind(id).execute(&mut *tx).await.is_err());
    drop(tx);
    let mut tx = ledgerwright::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
    assert!(sqlx::query("update journals set date = date + 1 where id = $1").bind(id).execute(&mut *tx).await.is_err());
    drop(tx);
    let mut tx = ledgerwright::db::tenant_tx(&st.pool, tenant, me["id"].as_str().unwrap().parse().unwrap()).await.unwrap();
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
