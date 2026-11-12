//! Faults found by reading the code rather than by using it, each pinned here so it stays fixed.
use crate::support::*;
use axum::http::StatusCode;
use serde_json::json;

async fn gl(w: &mut Client, code: &str) -> rust_decimal::Decimal {
    let tb = w.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

#[tokio::test]
async fn tax_already_paid_follows_someone_onto_the_scottish_table() {
    let st = state().await;
    let mut w = world(&st).await;
    w.c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    let e = w.c.make("payroll_employees", json!({"code":"E1","name":"Morag Bell","annual_salary":"36000","tax_code":"1257L"})).await;
    let run = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":1,"pay_date":"2026-04-30","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run, "release", json!({})).await;
    let slips = w.c.report("payslips", &format!("run_id={run}")).await;
    assert_eq!(num(&slips.iter().find(|r| r["item"] == "Income tax").expect("taxed")["amount"]), d("-390.20"));

    // HMRC moves them to a Scottish code in month 2. Pay to date is 6,000 and free pay 2,096.50, so 3,903 is taxable:
    // 661.17 at 19% is 125.62, the next 2,164.83 at 20% is 432.97 and the last 1,077 at 21% is 226.17. That is 784.76
    // for the year so far, of which 390.20 was paid last month.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"tax_code":"S1257L"}))).await;
    let run2 = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":2,"pay_date":"2026-05-29","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run2, "release", json!({})).await;
    let slips = w.c.report("payslips", &format!("run_id={run2}")).await;
    assert_eq!(num(&slips.iter().find(|r| r["item"] == "Income tax, Scotland").expect("taxed in Scotland")["amount"]), d("-394.56"), "only the difference, not the whole year again: {slips:?}");

    // And back again: 9,000 to date less 3,144.75 free is 5,855 at 20%, which is 1,171.00, less the 784.76 paid on both tables.
    w.c.call("PUT", &format!("/api/r/payroll_employees/{e}"), Some(json!({"tax_code":"1257L"}))).await;
    let run3 = w.c.make("pay_runs", json!({"tax_year_start":"2026-04-06","period_no":3,"pay_date":"2026-06-30","bank_account_id":w.bank})).await;
    w.c.act("pay_runs", &run3, "release", json!({})).await;
    let slips = w.c.report("payslips", &format!("run_id={run3}")).await;
    assert_eq!(num(&slips.iter().find(|r| r["item"] == "Income tax").expect("taxed")["amount"]), d("-386.24"), "{slips:?}");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn money_coming_home_from_a_foreign_account_is_worth_what_arrived() {
    let st = state().await;
    let mut w = world(&st).await;
    let today = chrono::Local::now().date_naive();
    let funds = w.c.lookup_id("accounts", "3000").await;
    let bank = w.bank.clone();
    let paid_in = w.c.make("cash_txns", json!({"bank_account_id":bank,"date":today,"direction":"in","amount":"1000","account_id":funds})).await;
    w.c.act("cash_txns", &paid_in, "release", json!({})).await;
    let euro_gl = w.c.make("accounts", json!({"code":"1030","name":"Euro bank","type":"asset","section":"Cash and bank"})).await;
    let euro = w.c.make("bank_accounts", json!({"code":"EUR","name":"Euro","account_id":euro_gl,"currency":"EUR"})).await;
    w.c.make("exchange_rates", json!({"currency":"EUR","rate_date":today,"rate":"0.87"})).await;
    let out = w.c.make("bank_transfers", json!({"from_bank_account_id":bank,"to_bank_account_id":euro,"date":today,"amount":"100","to_amount":"115"})).await;
    w.c.act("bank_transfers", &out, "release", json!({})).await;
    let before = gl(&mut w.c, "1000").await;

    // All 115 euros come back, and the bank gives 98 pounds for them. 98 is what is in the account, whatever the rate on file says.
    let back = w.c.make("bank_transfers", json!({"from_bank_account_id":euro,"to_bank_account_id":bank,"date":today,"amount":"115","to_amount":"98"})).await;
    w.c.act("bank_transfers", &back, "release", json!({})).await;
    assert_eq!(gl(&mut w.c, "1000").await - before, d("98"), "the pound account holds what arrived");
    assert_eq!(num(&w.c.read("bank_accounts", &bank).await["balance"]), gl(&mut w.c, "1000").await, "and its balance is its ledger balance");
    assert_eq!(num(&w.c.read("bank_accounts", &euro).await["balance"]), d("0"), "no euros are left");
    assert_eq!(gl(&mut w.c, "1030").await, d("2"), "the two pounds lost on the way are still on the euro account");

    // Revaluing writes that off as an exchange loss. It moves no euros, so the euro balance and the reconciliation stay at nothing.
    w.c.post("/api/r/fx_revaluations/actions/run", json!({"date":today})).await;
    assert_eq!(gl(&mut w.c, "1030").await, d("0"));
    assert_eq!(num(&w.c.read("bank_accounts", &euro).await["balance"]), d("0"), "a revaluation is not money in the account");
    let rec = w.c.report("bank_reconciliation", &format!("bank_account_id={euro}")).await;
    assert_eq!(num(&rec[0]["amount"]), d("0"), "ledger balance in euros: {rec:?}");
    assert!(rec.iter().all(|r| r["description"].as_str().is_none_or(|s| !s.starts_with("Revalue"))), "nothing to look for on a statement: {rec:?}");
    assert_books_balance(&mut w.c).await;

    // A revaluation dated before the last one would put balances back to an older rate.
    let (s, v) = w.c.call("POST", "/api/r/fx_revaluations/actions/run", Some(json!({"date":today - chrono::Duration::days(1)}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

#[tokio::test]
async fn disposal_proceeds_go_to_an_account_in_the_companys_own_currency() {
    let st = state().await;
    let mut w = world(&st).await;
    let (a, b, e) = (w.c.lookup_id("accounts", "1500").await, w.c.lookup_id("accounts", "1510").await, w.c.lookup_id("accounts", "7000").await);
    let class = w.c.make("asset_classes", json!({"code":"K","name":"Kit","method":"straight_line","useful_life_months":10,"asset_account_id":a,"accumulated_account_id":b,"expense_account_id":e})).await;
    let today = chrono::Local::now().date_naive();
    let bank = w.bank.clone();
    let cash = w.c.make("cash_txns", json!({"bank_account_id":bank,"date":today,"direction":"out","amount":"1000","account_id":a})).await;
    w.c.act("cash_txns", &cash, "release", json!({})).await;
    let asset = w.c.make("assets", json!({"code":"A1","name":"Lathe","class_id":class,"acquired_on":today,"cost":"1000"})).await;
    let euro_gl = w.c.make("accounts", json!({"code":"1030","name":"Euro bank","type":"asset","section":"Cash and bank"})).await;
    let euro = w.c.make("bank_accounts", json!({"code":"EUR","name":"Euro","account_id":euro_gl,"currency":"EUR"})).await;
    let (s, v) = w.c.act_raw("assets", &asset, "dispose", json!({"date":today,"proceeds":"100","bank_account_id":euro})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "pounds can't be booked as if they were euros: {v}");
    let (s, v) = w.c.act_raw("assets", &asset, "dispose", json!({"date":today,"proceeds":"-5","bank_account_id":bank})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(w.c.read("assets", &asset).await["status"], "active", "a refusal leaves it as it was");
    w.c.act("assets", &asset, "dispose", json!({"date":today,"proceeds":"100","bank_account_id":bank})).await;
    assert_eq!(gl(&mut w.c, "1000").await, d("-900"));
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn a_document_cannot_post_straight_to_a_control_account() {
    let st = state().await;
    let mut w = world(&st).await;
    let (receivables, payables, stock) = (w.c.lookup_id("accounts", "1100").await, w.c.lookup_id("accounts", "2000").await, w.c.lookup_id("accounts", "1200").await);
    let refused = |r: Reply, what: &str| {
        assert_eq!(r.0, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {}", r.1);
        assert!(r.1["error"].as_str().unwrap_or_default().contains("control account"), "{what}: {}", r.1);
    };
    // An invoice line pointed at receivables would add to the control account with no document behind it.
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Oops","qty":"1","unit_price":"100","account_id":receivables}]})).await;
    refused(w.c.act_raw("ar_invoices", &inv, "release", json!({})).await, "invoice line");
    let bill = w.c.make("ap_bills", json!({"party_id":w.vendor,"lines":[{"description":"Oops","qty":"1","unit_price":"100","account_id":stock}]})).await;
    refused(w.c.act_raw("ap_bills", &bill, "release", json!({})).await, "bill line");
    // Stock written off against receivables, or an expense claimed to payables.
    w.stock_in(&w.widget.clone(), "5", "10").await;
    let issue = w.c.make("stock_docs", json!({"type":"issue","warehouse_id":w.wh,"offset_account_id":receivables,"lines":[{"item_id":w.widget,"qty":"1"}]})).await;
    refused(w.c.act_raw("stock_docs", &issue, "release", json!({})).await, "stock adjustment");
    let emp = w.c.make("employees", json!({"code":"E","name":"Sam"})).await;
    let claim = w.c.make("expense_claims", json!({"employee_id":emp,"lines":[{"account_id":payables,"description":"Train","amount":"100"}]})).await;
    refused(w.c.act_raw("expense_claims", &claim, "release", json!({})).await, "expense claim");
    // A debt written off to stock.
    let good = w.c.make("ar_invoices", json!({"party_id":w.customer,"lines":[{"description":"Work","qty":"1","unit_price":"100"}]})).await;
    w.c.act("ar_invoices", &good, "release", json!({})).await;
    refused(w.c.act_raw("ar_invoices", &good, "write_off", json!({"account_id":stock})).await, "write-off");
    assert_books_balance(&mut w.c).await;
}

#[tokio::test]
async fn an_early_settlement_discount_is_given_once_however_many_payments_there_are() {
    let st = state().await;
    let mut w = world(&st).await;
    let terms = w.c.make("payment_terms", json!({"code":"2-10","name":"2% 10 net 30","net_days":30,"discount_days":10,"discount_percent":"2"})).await;
    let today = chrono::Local::now().date_naive();
    let inv = w.c.make("ar_invoices", json!({"party_id":w.customer,"terms_id":terms,"date":today,"lines":[{"description":"W","qty":"1","unit_price":"1000"}]})).await;
    w.c.act("ar_invoices", &inv, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["discount_amount"]), d("20"));
    let (customer, bank, doc) = (w.customer.clone(), w.bank.clone(), inv.clone());
    let pay = move |amount: &str, discount: &str| json!({"party_id":customer,"bank_account_id":bank,"amount":amount,"lines":[{"invoice_id":doc,"amount":amount,"discount":discount}]});
    let first = w.c.make("ar_payments", pay("400", "12")).await;
    w.c.act("ar_payments", &first, "release", json!({})).await;
    // 12 of the 20 has gone. Another 20 would make 32 on an offer of 20.
    let again = w.c.make("ar_payments", pay("500", "20")).await;
    let (s, v) = w.c.act_raw("ar_payments", &again, "release", json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("588"), "a refusal leaves nothing behind");
    let rest = w.c.make("ar_payments", pay("580", "8")).await;
    w.c.act("ar_payments", &rest, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    // Taking a payment back gives its share of the offer back too.
    w.c.act("ar_payments", &rest, "undo", json!({})).await;
    let retry = w.c.make("ar_payments", pay("580", "8")).await;
    w.c.act("ar_payments", &retry, "release", json!({})).await;
    assert_eq!(num(&w.c.read("ar_invoices", &inv).await["open_balance"]), d("0"));
    assert_books_balance(&mut w.c).await;
}
