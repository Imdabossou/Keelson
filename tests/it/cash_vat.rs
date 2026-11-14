//! VAT on money paid or received straight through the bank, and on bank rules.
use crate::support::*;
use serde_json::{Value, json};

async fn gl(c: &mut Client, code: &str) -> rust_decimal::Decimal {
    let tb = c.get("/api/reports/trial_balance").await;
    tb["rows"].as_array().unwrap().iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default()
}

async fn cash(c: &mut Client, body: Value) -> String {
    let id = c.make("cash_txns", body).await;
    c.act("cash_txns", &id, "release", json!({})).await;
    id
}

async fn vat_return(c: &mut Client, from: &str, to: &str) -> Value {
    let id = c.make("tax_returns", json!({"from_date":from,"to_date":to})).await;
    c.act("tax_returns", &id, "calculate", json!({})).await;
    c.read("tax_returns", &id).await
}

#[tokio::test]
async fn bank_transactions_take_vat_out_of_what_moved_and_reach_the_return() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bank, std) = (w.bank.clone(), w.std.clone());
    let c = &mut w.c;
    let rent = c.lookup_id("accounts", "6100").await;
    let sales = c.lookup_id("accounts", "4000").await;
    let capital = c.lookup_id("accounts", "3000").await;
    let zero = c.lookup_id("tax_codes", "ZERO").await;
    let rc = c.make("tax_codes", json!({"code":"RC","name":"Reverse charge","rate":"20","reverse_charge":true})).await;
    let job = c.make("projects", json!({"code":"PJ","name":"Job"})).await;
    let ops = c.make("cost_centers", json!({"code":"OPS","name":"Operations"})).await;
    let day = "2026-03-10";

    // The split shows on the draft, and follows the amount when it changes. 100 at 20%: 83.33 net and 16.67 VAT, as 100 / 6 = 16.666.
    let draft = c.make("cash_txns", json!({"bank_account_id":bank,"date":day,"direction":"out","amount":"120","account_id":rent,"tax_code_id":std,"project_id":job,"cost_center_id":ops})).await;
    let r = c.read("cash_txns", &draft).await;
    assert_eq!((num(&r["net_amount"]), num(&r["tax_amount"])), (d("100"), d("20")), "{r}");
    let v = r["version"].clone();
    c.call("PUT", &format!("/api/r/cash_txns/{draft}"), Some(json!({"amount":"100","version":v}))).await;
    let r = c.read("cash_txns", &draft).await;
    assert_eq!((num(&r["net_amount"]), num(&r["tax_amount"])), (d("83.33"), d("16.67")), "{r}");
    let v = r["version"].clone();
    c.call("PUT", &format!("/api/r/cash_txns/{draft}"), Some(json!({"amount":"120","version":v}))).await;
    c.act("cash_txns", &draft, "release", json!({})).await;

    // Rent: out 120, so 100 to rent on the job and centre, 20 input VAT.
    assert_eq!(gl(c, "6100").await, d("100"));
    assert_eq!(gl(c, "1300").await, d("20"));
    let pp = c.report("project_profitability", "").await;
    assert_eq!(num(&pp.iter().find(|x| x["code"] == "PJ").unwrap()["cost"]), d("100"), "the job carries the net, not the VAT");
    let by_centre = c.report("income_statement", &format!("from=2000-01-01&to=2100-01-01&cost_center_id={ops}")).await;
    assert_eq!(num(&by_centre.iter().find(|x| x["code"] == "6100").unwrap()["amount"]), d("100"));

    // Out 100: 83.33 and 16.67.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"out","amount":"100","account_id":rent,"tax_code_id":std})).await;
    // In 60 on an expense account is a supplier's refund: purchases go down by 50 and input VAT by 10.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"in","amount":"60","account_id":rent,"tax_code_id":std})).await;
    // In 240 on sales: 200 of sales and 40 output VAT.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"in","amount":"240","account_id":sales,"tax_code_id":std})).await;
    // Out 12 on sales is a refund to a customer: sales down 10, output VAT down 2.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"out","amount":"12","account_id":sales,"tax_code_id":std})).await;
    // Zero rated: all 50 is net, and it still counts as a purchase.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"out","amount":"50","account_id":rent,"tax_code_id":zero})).await;
    // No code: nothing on the return, as before. Money from the owner is not a sale.
    cash(c, json!({"bank_account_id":bank,"date":day,"direction":"in","amount":"1000","account_id":capital})).await;
    // A reverse charged service: all 100 is paid to the seller, and 20 goes on both sides of the return.
    let imp = cash(c, json!({"bank_account_id":bank,"date":day,"direction":"out","amount":"100","account_id":rent,"tax_code_id":rc})).await;
    let r = c.read("cash_txns", &imp).await;
    assert_eq!((num(&r["net_amount"]), num(&r["tax_amount"])), (d("100"), d("0")), "{r}");

    // Output: 40 - 2 + 20 reverse charge = 58. Input: 20 + 16.67 - 10 + 0 + 20 = 46.67.
    assert_eq!(gl(c, "2100").await, d("-58"));
    assert_eq!(gl(c, "1300").await, d("46.67"));
    // Rent: 100 + 83.33 - 50 + 50 + 100 = 283.33. Sales: 200 - 10 = 190 credit.
    assert_eq!(gl(c, "6100").await, d("283.33"));
    assert_eq!(gl(c, "4000").await, d("-190"));
    // Bank: -120 - 100 + 60 + 240 - 12 - 50 + 1000 - 100 = 918.
    assert_eq!(gl(c, "1000").await, d("918"));
    assert_books_balance(c).await;

    let ret = vat_return(c, "2026-03-01", "2026-03-31").await;
    assert_eq!(num(&ret["box1"]), d("58"), "{ret}");
    assert_eq!(num(&ret["box4"]), d("46.67"));
    assert_eq!(num(&ret["box5"]), d("11.33"));
    assert_eq!(num(&ret["box6"]), d("190"));
    assert_eq!(num(&ret["box7"]), d("283"), "283.33 in whole pounds");

    // The detail report names each one.
    let detail = c.report("tax_detail", "from=2026-03-01&to=2026-03-31").await;
    assert_eq!(detail.len(), 7, "one line each, the untaxed one left off: {detail:?}");
    assert!(detail.iter().all(|x| x["party"] == "Bank transaction" && x["number"].as_str().is_some_and(|n| n.starts_with("CASH-"))), "{detail:?}");
}

#[tokio::test]
async fn on_cash_accounting_bank_vat_is_due_on_the_day_and_foreign_banks_convert_each_part() {
    let st = state().await;
    let mut w = world(&st).await;
    let std = w.std.clone();
    let c = &mut w.c;
    c.post("/api/admin/company", json!({"vat_scheme":"cash"})).await;
    let rent = c.lookup_id("accounts", "6100").await;
    // The money has moved, so nothing waits on the holding account.
    cash(c, json!({"bank_account_id":w.bank,"date":"2026-03-10","direction":"out","amount":"120","account_id":rent,"tax_code_id":std})).await;
    assert_eq!(gl(c, "1300").await, d("20"));
    assert_eq!(gl(c, "1305").await, d("0"));

    // A euro bank at 0.8571: 100 EUR is 85.71. VAT is 16.67 EUR, so 14.29 (16.67 x 0.8571 = 14.2879), and the net takes the rest, 71.42.
    let eur_gl = c.lookup_id("accounts", "1010").await;
    let eur = c.make("bank_accounts", json!({"code":"BE","name":"Euro bank","account_id":eur_gl,"currency":"EUR"})).await;
    cash(c, json!({"bank_account_id":eur,"date":"2026-03-11","direction":"out","amount":"100","rate":"0.8571","account_id":rent,"tax_code_id":std})).await;
    assert_eq!(gl(c, "1010").await, d("-85.71"));
    assert_eq!(gl(c, "1300").await, d("34.29"));
    assert_eq!(gl(c, "6100").await, d("171.42"));
    assert_books_balance(c).await;
    let ret = vat_return(c, "2026-03-01", "2026-03-31").await;
    assert_eq!(num(&ret["box4"]), d("34.29"), "{ret}");
    assert_eq!(num(&ret["box7"]), d("171"), "100 + 71.42");
}

#[tokio::test]
async fn bank_rules_book_vat_project_and_cost_centre() {
    let st = state().await;
    let mut w = world(&st).await;
    let (bank, std) = (w.bank.clone(), w.std.clone());
    let c = &mut w.c;
    let fees = c.lookup_id("accounts", "6900").await;
    let job = c.make("projects", json!({"code":"PJ","name":"Job"})).await;
    let ops = c.make("cost_centers", json!({"code":"OPS","name":"Operations"})).await;
    c.make("bank_rules", json!({"match_text":"card fee","account_id":fees,"tax_code_id":std,"project_id":job,"cost_center_id":ops,"description":"Card fees"})).await;
    let csv = "date,description,amount\n2026-03-12,Monthly CARD FEE,-6.00\n";
    c.post("/api/r/bank_statement_lines/actions/import_statement", json!({"bank_account_id":bank,"csv":csv})).await;
    let m = c.post("/api/r/bank_statement_lines/actions/auto_match", json!({"bank_account_id":bank})).await;
    assert!(m["message"].as_str().unwrap().contains("booked 1 more by rule"), "{m}");
    let made = c.get("/api/r/cash_txns").await["rows"][0].clone();
    assert_eq!(made["tax_code_id"], json!(std));
    assert_eq!(made["project_id"], json!(job));
    assert_eq!(made["cost_center_id"], json!(ops));
    // 6.00 is 5.00 and 1.00 of VAT.
    assert_eq!(gl(c, "6900").await, d("5"));
    assert_eq!(gl(c, "1300").await, d("1"));
    assert_eq!(gl(c, "1000").await, d("-6"));
    let ret = vat_return(c, "2026-03-01", "2026-03-31").await;
    assert_eq!(num(&ret["box4"]), d("1"));
    assert_eq!(num(&ret["box7"]), d("5"));
    assert_books_balance(c).await;
}
