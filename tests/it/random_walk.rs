//! Throws long random sequences of awkward business operations at one company. Individual steps may be
//! refused by a business rule, which is fine. What must never happen is a server error, or books that stop
//! reconciling. Each seed is fixed, so a failure can be replayed.
use crate::support::*;
use axum::http::StatusCode;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PRICES: &[&str] = &["33.33", "0.07", "19.99", "1234.56", "7.77", "100", "0.33"];
const QTYS: &[&str] = &["1", "2", "3", "0.333", "7", "1.5", "11"];
const RATES: &[&str] = &["0.8333", "1.1719", "0.79", "0.8571", "1.3333"];

fn pick<'a>(r: &mut StdRng, v: &'a [&'a str]) -> &'a str {
    v[r.random_range(0..v.len())]
}

fn pick_id(r: &mut StdRng, v: &[String]) -> Option<String> {
    if v.is_empty() { None } else { Some(v[r.random_range(0..v.len())].clone()) }
}

/// Counts how often each step really happened, so a step that never succeeds cannot pass unnoticed.
#[derive(Default)]
struct Tally(BTreeMap<&'static str, (u32, u32)>);

impl Tally {
    /// Returns the reply. A refusal is allowed; a server error is a bug.
    fn ok(&mut self, step: &'static str, reply: &(StatusCode, Value)) -> bool {
        assert!(!reply.0.is_server_error(), "{step} caused a server error: {}", reply.1);
        let e = self.0.entry(step).or_default();
        if reply.0.is_success() { e.0 += 1 } else { e.1 += 1 }
        reply.0.is_success()
    }
}

async fn walk(seed: u64, steps: usize, require_coverage: bool) {
    walk_on(seed, steps, require_coverage, false).await
}

async fn walk_on(seed: u64, steps: usize, require_coverage: bool, cash_vat: bool) {
    let st = state().await;
    let mut w = world(&st).await;
    let mut r = StdRng::seed_from_u64(seed);
    let c = &mut w.c;
    if cash_vat {
        c.post("/api/admin/company", json!({"vat_scheme":"cash"})).await;
    }

    let eur_gl = c.lookup_id("accounts", "1010").await;
    let eur_bank = c.make("bank_accounts", json!({"code":"BE","name":"Euro bank","account_id":eur_gl,"currency":"EUR"})).await;
    let eur_cust = c.make("customers", json!({"code":"CE","name":"Euro customer","currency":"EUR"})).await;
    let eur_vend = c.make("vendors", json!({"code":"VE","name":"Euro vendor","currency":"EUR"})).await;
    let wh2 = c.make("warehouses", json!({"code":"W2","name":"Second"})).await;
    let items: Vec<String> = vec![w.widget.clone(), c.make("items", json!({"sku":"W2","name":"Gadget","type":"stock","sale_price":"19.99","tax_code_id":w.std})).await, c.make("items", json!({"sku":"W3","name":"Thing","type":"stock","sale_price":"7.77"})).await];
    let fg = c.make("items", json!({"sku":"FG","name":"Assembly","type":"stock","sale_price":"99"})).await;
    let bom = c.make("boms", json!({"code":"BM","item_id":fg,"output_qty":"3","lines":[{"item_id":items[0],"qty":"2"},{"item_id":items[1],"qty":"0.5"}]})).await;
    let (rent, adj) = (c.lookup_id("accounts", "6100").await, c.lookup_id("accounts", "5200").await);
    let lotted = c.make("items", json!({"sku":"TL","name":"Lot item","type":"stock","tracking":"lot"})).await;
    let serialled = c.make("items", json!({"sku":"TS","name":"Serial item","type":"stock","tracking":"serial"})).await;
    let standard = c.make("items", json!({"sku":"TD","name":"Standard item","type":"stock","cost_method":"standard"})).await;
    c.act("items", &standard, "set_standard_cost", json!({"cost":"12.34"})).await;
    c.post("/api/r/payroll_rates/actions/load_uk", json!({})).await;
    c.make("payroll_employees", json!({"code":"P1","name":"Payee one","annual_salary":"28000","tax_code":"1257L"})).await;
    c.make("payroll_employees", json!({"code":"P2","name":"Payee two","annual_salary":"61000.33","tax_code":"K100"})).await;
    let wc = c.make("work_centers", json!({"code":"WC","name":"Bench","labor_rate":"17.77","overhead_rate":"3.33"})).await;
    c.make("routing_steps", json!({"bom_id":bom,"work_center_id":wc,"setup_hours":"0.5","run_hours_per_unit":"0.37"})).await;
    c.make("routing_steps", json!({"bom_id":bom,"seq":20,"work_center_id":wc,"vendor_id":w.vendor,"unit_cost":"1.333"})).await;
    let floor_center = wc.clone();
    let mut payroll_period = 1;
    let paid_by_time = c.make("payroll_employees", json!({"code":"P4","name":"Payee by the hour","pay_basis":"hourly","hourly_wage":"13.37","tax_code":"1257L","overtime_multiplier":"1.5","timesheets_from":"2026-01-01"})).await;
    let time_job = c.make("projects", json!({"code":"TIME","name":"Timesheets"})).await;
    let time_code = c.make("cost_codes", json!({"code":"T","name":"Time"})).await;
    let cis_vendor = c.make("vendors", json!({"code":"CIS1","name":"Subbie","cis_status":"standard","cis_utr":"1234567890"})).await;
    let mut received: Vec<String> = vec![];
    let mut road: Vec<String> = vec![];
    let mut held: Vec<(&str, String)> = vec![];
    let kit = c.make("items", json!({"sku":"WKIT","name":"Walk kit","type":"kit","sale_price":"75","lines":[{"component_id":w.widget,"qty":"1"}]})).await;
    let blanket_s = c.make("blanket_sales", json!({"party_id":w.customer,"lines":[{"item_id":w.service,"qty":"100000","unit_price":"12.34"}]})).await;
    c.act("blanket_sales", &blanket_s, "activate", json!({})).await;
    let blanket_p = c.make("blanket_purchases", json!({"party_id":w.vendor,"lines":[{"item_id":w.widget,"qty":"100000","unit_price":"4.56"}]})).await;
    c.act("blanket_purchases", &blanket_p, "activate", json!({})).await;
    let terms = c.make("payment_terms", json!({"code":"SD","name":"Settlement","net_days":30,"discount_days":10,"discount_percent":"2.5"})).await;
    let plist = c.make("price_lists", json!({"code":"PL","name":"List","lines":[{"item_id":w.service,"min_qty":"0","price":"333.33"},{"item_id":w.service,"min_qty":"3","price":"299.99"}]})).await;
    let trade = c.make("customers", json!({"code":"CT","name":"Trade","terms_id":terms,"price_list_id":plist,"discount_percent":"2"})).await;
    let fifo = c.make("items", json!({"sku":"TF","name":"Fifo item","type":"stock","cost_method":"fifo","sale_price":"9"})).await;
    c.make("item_uoms", json!({"item_id":fifo,"uom":"box","factor":"6"})).await;
    c.make("payroll_employees", json!({"code":"P3","name":"Payee three","annual_salary":"44000.77","tax_code":"S1257L","student_loan_plan":"2","postgraduate_loan":true,"pension_member":true})).await;
    let rep = c.make("employees", json!({"code":"RP","name":"Rep","commission_rate":"7.5"})).await;

    let (mut sos, mut pos, mut ar, mut ap, mut credits_ar, mut pays_ar, mut pays_ap, mut journals) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut released = 0;
    let drawer_gl = c.lookup_id("accounts", "1010").await;
    let drawer = c.make("bank_accounts", json!({"code":"DRW","name":"Drawer","account_id":drawer_gl,"currency":"GBP"})).await;
    let walk_in = c.make("customers", json!({"code":"WLK","name":"Walk in"})).await;
    let till = c.make("pos_registers", json!({"code":"T1","name":"Till","cash_account_id":drawer,"card_account_id":w.bank,"warehouse_id":w.wh,"customer_id":walk_in})).await;
    let mut session = c.make("pos_sessions", json!({"register_id":till,"opening_float":"20"})).await;
    let mut tally = Tally::default();
    let mut unapplied: Vec<(&str, String)> = vec![];
    let sales_gl = c.lookup_id("accounts", "4000").await;
    let rc_code = c.make("tax_codes", json!({"code":"WRC","name":"Walk reverse charge","rate":"20","reverse_charge":true})).await;

    for i in 0..steps {
        let op = r.random_range(0..47);
        let item = items[r.random_range(0..items.len())].clone();
        let (q, p, rate) = (pick(&mut r, QTYS), pick(&mut r, PRICES), pick(&mut r, RATES));
        let foreign = r.random_bool(0.4);
        let wh = if r.random_bool(0.8) { w.wh.clone() } else { wh2.clone() };
        match op {
            0 => {
                let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":wh,"offset_account_id":adj,"lines":[{"item_id":item,"qty":q,"unit_cost":p}]}))).await;
                if tally.ok("stock receipt", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    released += tally.ok("release stock receipt", &c.act_raw("stock_docs", &id, "release", json!({})).await) as i32;
                }
            }
            1 => {
                let body = json!({"type": if r.random_bool(0.5) { "issue" } else { "transfer" }, "warehouse_id":w.wh,"to_warehouse_id":wh2,"offset_account_id":adj,"lines":[{"item_id":item,"qty":q}]});
                let d = c.call("POST", "/api/r/stock_docs", Some(body)).await;
                if tally.ok("stock move", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    tally.ok("release stock move", &c.act_raw("stock_docs", &id, "release", json!({})).await);
                }
            }
            2 => {
                let party = if foreign { &eur_vend } else { &w.vendor };
                let d = c.call("POST", "/api/r/purchase_orders", Some(json!({"party_id":party,"warehouse_id":wh,"rate": if foreign { Some(rate) } else { None },"lines":[{"item_id":item,"qty":q,"unit_price":p,"tax_code_id":w.std}]}))).await;
                if tally.ok("purchase order", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("approve", &c.act_raw("purchase_orders", &id, "approve", json!({})).await) { pos.push(id); }
                }
            }
            3 => {
                let Some(po) = pick_id(&mut r, &pos) else { continue };
                let d = c.act_raw("purchase_orders", &po, "create_receipt", json!({})).await;
                if tally.ok("create receipt", &d) {
                    let id = d.1["redirect"]["id"].as_str().unwrap().to_string();
                    if tally.ok("release receipt", &c.act_raw("receipts", &id, "release", json!({})).await) {
                        released += 1;
                        received.push(po.clone());
                    }
                }
            }
            4 => {
                // Mostly what has arrived, so billing is reached however many orders are still waiting.
                let from = if r.random_bool(0.8) { &received } else { &pos };
                let Some(po) = pick_id(&mut r, from) else { continue };
                let d = c.act_raw("purchase_orders", &po, "create_bill", json!({})).await;
                if tally.ok("create bill", &d) {
                    let id = d.1["redirect"]["id"].as_str().unwrap().to_string();
                    // Sometimes the vendor charges a different price, or bills only part.
                    let mut b = c.read("ap_bills", &id).await;
                    if r.random_bool(0.5) { b["lines"][0]["unit_price"] = json!(p); }
                    if r.random_bool(0.3) { let half = num(&b["lines"][0]["qty"]) / d_two(); b["lines"][0]["qty"] = json!(half.round_dp(4).to_string()); }
                    tally.ok("edit bill", &c.call("PUT", &format!("/api/r/ap_bills/{id}"), Some(b)).await);
                    if tally.ok("release bill", &c.act_raw("ap_bills", &id, "release", json!({})).await) { ap.push(id); released += 1; }
                }
            }
            5 => {
                let party = if foreign { &eur_cust } else { &w.customer };
                let d = c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":party,"warehouse_id":wh,"lines":[{"item_id":item,"qty":q},{"item_id":w.service,"qty":"1"}]}))).await;
                if tally.ok("sales order", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("confirm", &c.act_raw("sales_orders", &id, "confirm", json!({})).await) { sos.push(id); }
                }
            }
            6 => {
                let Some(so) = pick_id(&mut r, &sos) else { continue };
                let d = c.act_raw("sales_orders", &so, "create_shipment", json!({})).await;
                if tally.ok("create shipment", &d) {
                    let id = d.1["redirect"]["id"].as_str().unwrap().to_string();
                    if r.random_bool(0.3) {
                        let mut s = c.read("shipments", &id).await;
                        let half = num(&s["lines"][0]["qty"]) / d_two();
                        s["lines"][0]["qty"] = json!(half.round_dp(4).to_string());
                        tally.ok("part ship", &c.call("PUT", &format!("/api/r/shipments/{id}"), Some(s)).await);
                    }
                    released += tally.ok("release shipment", &c.act_raw("shipments", &id, "release", json!({})).await) as i32;
                }
            }
            7 => {
                let Some(so) = pick_id(&mut r, &sos) else { continue };
                let d = c.act_raw("sales_orders", &so, "create_invoice", json!({})).await;
                if tally.ok("create invoice", &d) {
                    let id = d.1["redirect"]["id"].as_str().unwrap().to_string();
                    let mut inv = c.read("ar_invoices", &id).await;
                    if inv["currency"] == "EUR" { inv["rate"] = json!(rate); tally.ok("set rate", &c.call("PUT", &format!("/api/r/ar_invoices/{id}"), Some(inv)).await); }
                    if tally.ok("release invoice", &c.act_raw("ar_invoices", &id, "release", json!({})).await) { ar.push(id); released += 1; }
                }
            }
            8 => {
                let party = if foreign { &eur_cust } else { &w.customer };
                let credit = r.random_bool(0.3);
                let d = c.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":party,"rate": if foreign { Some(rate) } else { None },"doc_type": if credit { "credit" } else { "invoice" },"lines":[{"description":"Work","qty":q,"unit_price":p,"tax_code_id":w.std}]}))).await;
                if tally.ok("direct invoice", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release direct", &c.act_raw("ar_invoices", &id, "release", json!({})).await) { if credit { credits_ar.push(id) } else { ar.push(id) } released += 1; }
                }
            }
            9 => {
                let party = if foreign { &eur_vend } else { &w.vendor };
                let d = c.call("POST", "/api/r/ap_bills", Some(json!({"party_id":party,"rate": if foreign { Some(rate) } else { None },"lines":[{"description":"Fees","qty":q,"unit_price":p,"account_id":rent}]}))).await;
                if tally.ok("direct bill", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release direct bill", &c.act_raw("ap_bills", &id, "release", json!({})).await) { ap.push(id); released += 1; }
                }
            }
            10 | 11 => {
                let side_ar = op == 10;
                let (res, list, payres) = if side_ar { ("ar_invoices", &ar, "ar_payments") } else { ("ap_bills", &ap, "ap_payments") };
                let Some(inv) = pick_id(&mut r, list) else { continue };
                let row = c.read(res, &inv).await;
                let open = num(&row["open_balance"]);
                if open <= d("0") { continue; }
                let bank = if row["currency"] == "EUR" { &eur_bank } else { &w.bank };
                let part = (open * d(if r.random_bool(0.5) { "1" } else { "0.37" })).round_dp(2);
                if part <= d("0") { continue; }
                // Sometimes overpay, leaving cash unapplied.
                let amount = if r.random_bool(0.2) { part + d("5.55") } else { part };
                // And sometimes record cash now and apply it later.
                let later = r.random_bool(0.5);
                let lines = if later { json!([]) } else { json!([{"invoice_id":inv,"amount":part.to_string()}]) };
                let d2 = c.call("POST", &format!("/api/r/{payres}"), Some(json!({"party_id":row["party_id"],"bank_account_id":bank,"rate": if row["currency"] == "EUR" { Some(rate) } else { None },"amount":amount.to_string(),"lines":lines}))).await;
                if tally.ok("payment", &d2) {
                    let id = d2.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release payment", &c.act_raw(payres, &id, "release", json!({})).await) {
                        released += 1;
                        // Half of the later ones stay unapplied, for voids to find.
                        if later && r.random_bool(0.5) {
                            tally.ok("apply payment", &c.act_raw(payres, &id, "apply", json!({"invoice_id":inv,"amount":part.to_string()})).await);
                        } else if later {
                            unapplied.push((payres, id.clone()));
                        }
                        if side_ar { pays_ar.push(id) } else { pays_ap.push(id) }
                    }
                }
            }
            12 => {
                let Some(cr) = pick_id(&mut r, &credits_ar) else { continue };
                let Some(inv) = pick_id(&mut r, &ar) else { continue };
                let open = num(&c.read("ar_invoices", &cr).await["open_balance"]);
                let amt = (open * d("0.5")).round_dp(2);
                tally.ok("apply credit", &c.act_raw("ar_invoices", &cr, "apply_credit", json!({"invoice_id":inv,"amount":amt.to_string()})).await);
            }
            13 => {
                // Voids: of invoices, bills and payments, often refused because something is applied.
                if !unapplied.is_empty() && r.random_bool(0.8) {
                    let (res, x) = unapplied.swap_remove(r.random_range(0..unapplied.len()));
                    tally.ok("void payment", &c.act_raw(res, &x, "void", json!({})).await);
                    continue;
                }
                match r.random_range(0..3) {
                    0 => if let Some(x) = pick_id(&mut r, &ar) { tally.ok("void invoice", &c.act_raw("ar_invoices", &x, "void", json!({})).await); },
                    1 => if let Some(x) = pick_id(&mut r, &ap) { tally.ok("void bill", &c.act_raw("ap_bills", &x, "void", json!({})).await); },
                    _ => {
                        if r.random_bool(0.6) && !unapplied.is_empty() {
                            let (res, x) = unapplied.swap_remove(r.random_range(0..unapplied.len()));
                            tally.ok("void payment", &c.act_raw(res, &x, "void", json!({})).await);
                        } else if r.random_bool(0.5) {
                            if let Some(x) = pick_id(&mut r, &pays_ar) { tally.ok("void payment", &c.act_raw("ar_payments", &x, "void", json!({})).await); }
                        } else if let Some(x) = pick_id(&mut r, &pays_ap) { tally.ok("void payment", &c.act_raw("ap_payments", &x, "void", json!({})).await); }
                    }
                }
            }
            23 => {
                // A pay run per period, some paid and some not.
                let n = payroll_period.min(12);
                payroll_period += 1;
                let d = c.call("POST", "/api/r/pay_runs", Some(json!({"tax_year_start":"2026-04-06","period_no":n,"bank_account_id":w.bank}))).await;
                if tally.ok("pay run", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    tally.ok("calculate pay run", &c.act_raw("pay_runs", &id, "calculate", json!({})).await);
                    if tally.ok("release pay run", &c.act_raw("pay_runs", &id, "release", json!({})).await) && r.random_bool(0.7) {
                        tally.ok("pay", &c.act_raw("pay_runs", &id, "pay", json!({})).await);
                    }
                }
            }
            24 => {
                let d = c.call("POST", "/api/r/service_orders", Some(json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":q},{"item_id":w.service,"qty":"1"}]}))).await;
                if tally.ok("service order", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    c.act_raw("service_orders", &id, "open", json!({})).await;
                    if tally.ok("complete service", &c.act_raw("service_orders", &id, "complete", json!({})).await) {
                        let inv = c.act_raw("service_orders", &id, "create_invoice", json!({})).await;
                        if tally.ok("service invoice", &inv) {
                            let iid = inv.1["redirect"]["id"].as_str().unwrap().to_string();
                            if tally.ok("release service invoice", &c.act_raw("ar_invoices", &iid, "release", json!({})).await) { ar.push(iid); }
                        }
                    }
                }
            }
            25 => {
                // Deferred lines, and taking months of them.
                let party = w.customer.clone();
                let d = c.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":party,"salesperson_id":rep,"lines":[{"description":"Support","qty":q,"unit_price":p,"defer_months":r.random_range(1..14)}]}))).await;
                if tally.ok("deferred invoice", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release deferred", &c.act_raw("ar_invoices", &id, "release", json!({})).await) { ar.push(id); }
                }
                let through = chrono::Local::now().date_naive() + chrono::Duration::days(r.random_range(0..400));
                tally.ok("recognize", &c.call("POST", "/api/r/deferrals/actions/recognize", Some(json!({"through":through}))).await);
            }
            26 => {
                let d = c.call("POST", "/api/r/expense_claims", Some(json!({"employee_id":rep,"lines":[{"account_id":rent,"amount":p,"tax_code_id":w.std},{"account_id":rent,"amount":"3.33"}]}))).await;
                if tally.ok("claim", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release claim", &c.act_raw("expense_claims", &id, "release", json!({})).await) && r.random_bool(0.6) {
                        tally.ok("pay claim", &c.act_raw("expense_claims", &id, "pay", json!({"bank_account_id":w.bank})).await);
                    }
                }
            }
            27 => {
                let today = chrono::Local::now().date_naive();
                tally.ok("settle", &c.call("POST", "/api/r/commission_entries/actions/settle", Some(json!({"through":today,"bank_account_id":w.bank}))).await);
            }
            28 => {
                // FIFO and box-sized movements.
                let d = if r.random_bool(0.6) {
                    c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":fifo,"qty":q,"unit_cost":p,"uom": if r.random_bool(0.5) { "box" } else { "each" }}]}))).await
                } else {
                    c.call("POST", "/api/r/stock_docs", Some(json!({"type": if r.random_bool(0.7) { "issue" } else { "transfer" },"warehouse_id":w.wh,"to_warehouse_id":wh2,"offset_account_id":adj,"lines":[{"item_id":fifo,"qty":q}]}))).await
                };
                if tally.ok("fifo doc", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release fifo", &c.act_raw("stock_docs", &id, "release", json!({})).await); }
            }
            29 => {
                // Orders in another unit, through to a shipment.
                let so = c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":fifo,"qty":"1","uom":"box"}]}))).await;
                if tally.ok("box order", &so) { let id = so.1["id"].as_str().unwrap().to_string(); c.act_raw("sales_orders", &id, "confirm", json!({})).await; sos.push(id); }
                let po = c.call("POST", "/api/r/purchase_orders", Some(json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":fifo,"qty":q,"uom":"box","unit_price":p}]}))).await;
                if tally.ok("box purchase", &po) { let id = po.1["id"].as_str().unwrap().to_string(); c.act_raw("purchase_orders", &id, "approve", json!({})).await; pos.push(id); }
            }
            30 => {
                // Writing off part or all of something, on either side.
                if r.random_bool(0.5) {
                    if let Some(x) = pick_id(&mut r, &ar) { tally.ok("write off", &c.act_raw("ar_invoices", &x, "write_off", if r.random_bool(0.5) { json!({"amount":"0.37"}) } else { json!({}) }).await); }
                } else if let Some(x) = pick_id(&mut r, &ap) { tally.ok("write off", &c.act_raw("ap_bills", &x, "write_off", json!({})).await); }
            }
            31 => {
                // Sold on a price list and customer discount, with settlement terms.
                let d = c.call("POST", "/api/r/ar_invoices", Some(json!({"party_id":trade,"lines":[{"item_id":w.service,"qty":q,"discount_percent":"7.5"}]}))).await;
                if tally.ok("trade invoice", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release trade", &c.act_raw("ar_invoices", &id, "release", json!({})).await) {
                        let row = c.read("ar_invoices", &id).await;
                        let (total, disc) = (num(&row["total"]), num(&row["discount_amount"]));
                        if disc > d0() && total > disc {
                            let p = c.call("POST", "/api/r/ar_payments", Some(json!({"party_id":trade,"bank_account_id":w.bank,"amount":(total - disc).to_string(),"lines":[{"invoice_id":id,"amount":(total - disc).to_string(),"discount":disc.to_string()}]}))).await;
                            if tally.ok("settle early", &p) { let pid = p.1["id"].as_str().unwrap().to_string(); tally.ok("release early", &c.act_raw("ar_payments", &pid, "release", json!({})).await); }
                        }
                        ar.push(id);
                    }
                }
            }
            34 => {
                // A count of whatever is on the shelf, with some wrong, some right and some not counted.
                let d2 = c.call("POST", "/api/r/stock_counts", Some(json!({"warehouse_id":wh}))).await;
                if tally.ok("stock count", &d2) {
                    let id = d2.1["id"].as_str().unwrap().to_string();
                    if tally.ok("start count", &c.act_raw("stock_counts", &id, "start", if r.random_bool(0.5) { json!({"limit":2}) } else { json!({}) }).await) {
                        let mut row = c.read("stock_counts", &id).await;
                        if let Some(lines) = row["lines"].as_array_mut() {
                            for l in lines.iter_mut() {
                                let expected = num(&l["expected"]);
                                match r.random_range(0..4) {
                                    0 => {}
                                    1 => l["counted"] = json!(expected.to_string()),
                                    2 => l["counted"] = json!((expected + d("1")).to_string()),
                                    _ => l["counted"] = json!(((expected - d("1")).max(d("0"))).to_string()),
                                }
                            }
                        }
                        let saved = c.call("PUT", &format!("/api/r/stock_counts/{id}"), Some(json!({"lines":row["lines"]}))).await;
                        if tally.ok("save count", &saved) {
                            tally.ok("release count", &c.act_raw("stock_counts", &id, "release", json!({})).await);
                        }
                    }
                }
            }
            35 => {
                // A kit order, shipped and invoiced like any other.
                let d2 = c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":w.customer,"warehouse_id":wh,"lines":[{"item_id":kit,"qty":"1"}]}))).await;
                if tally.ok("kit order", &d2) {
                    let id = d2.1["id"].as_str().unwrap().to_string();
                    if tally.ok("confirm kit", &c.act_raw("sales_orders", &id, "confirm", json!({})).await) {
                        let sh = c.act_raw("sales_orders", &id, "create_shipment", json!({})).await;
                        if tally.ok("kit shipment", &sh) {
                            let sid = sh.1["redirect"]["id"].as_str().unwrap().to_string();
                            if tally.ok("ship kit", &c.act_raw("shipments", &sid, "release", json!({})).await) {
                                let inv = c.act_raw("sales_orders", &id, "create_invoice", json!({})).await;
                                if tally.ok("invoice kit", &inv) {
                                    let iid = inv.1["redirect"]["id"].as_str().unwrap().to_string();
                                    tally.ok("release kit invoice", &c.act_raw("ar_invoices", &iid, "release", json!({})).await);
                                }
                            }
                        }
                    }
                }
            }
            36 => {
                // Call off a blanket order for a little, on either side, then confirm it.
                let sales = r.random_bool(0.5);
                let (res, order, confirm) = if sales { ("blanket_sales", "sales_orders", "confirm") } else { ("blanket_purchases", "purchase_orders", "approve") };
                let b = if sales { &blanket_s } else { &blanket_p };
                let call = c.act_raw(res, b, "call_off", json!({})).await;
                if tally.ok("call off", &call) {
                    let id = call.1["redirect"]["id"].as_str().unwrap().to_string();
                    let mut lines = c.read(order, &id).await["lines"].clone();
                    lines[0]["qty"] = json!("1");
                    let body = c.call("PUT", &format!("/api/r/{order}/{id}"), Some(json!({"lines":lines,"warehouse_id":w.wh}))).await;
                    if tally.ok("edit call off", &body) {
                        tally.ok("confirm call off", &c.act_raw(order, &id, confirm, json!({})).await);
                    }
                }
            }
            37 => {
                // Stock on the road, some of which sometimes goes missing.
                let d2 = c.call("POST", "/api/r/transfer_orders", Some(json!({"from_warehouse_id":w.wh,"to_warehouse_id":wh2,"lines":[{"item_id":items[0],"qty":q}]}))).await;
                if tally.ok("transfer", &d2) {
                    let id = d2.1["id"].as_str().unwrap().to_string();
                    if tally.ok("ship transfer", &c.act_raw("transfer_orders", &id, "ship", json!({})).await) {
                        road.push(id);
                    }
                }
                if !road.is_empty() && r.random_bool(0.7) {
                    let id = road.swap_remove(r.random_range(0..road.len()));
                    if r.random_bool(0.4) {
                        let mut row = c.read("transfer_orders", &id).await;
                        let short = (num(&row["lines"][0]["qty"]) * d("0.37")).round_dp(4);
                        row["lines"][0]["received_qty"] = json!(short.to_string());
                        tally.ok("short transfer", &c.call("PUT", &format!("/api/r/transfer_orders/{id}"), Some(json!({"lines":row["lines"]}))).await);
                    }
                    tally.ok("receive transfer", &c.act_raw("transfer_orders", &id, "receive", json!({})).await);
                }
            }
            38 => {
                // One settlement off a payment, leaving the others.
                if let (Some(x), Some(inv)) = (pick_id(&mut r, &pays_ar), pick_id(&mut r, &ar)) {
                    tally.ok("undo one", &c.act_raw("ar_payments", &x, "undo", json!({"invoice_id":inv})).await);
                }
            }
            39 => {
                // A held share on either side, in any currency, paid around and released later.
                let (res, party, bank_cur) = if r.random_bool(0.5) { ("ar_invoices", if foreign { &eur_cust } else { &w.customer }, foreign) } else { ("ap_bills", if foreign { &eur_vend } else { &w.vendor }, foreign) };
                let d2 = c.call("POST", &format!("/api/r/{res}"), Some(json!({"party_id":party,"retainage_percent":"7.5","rate": if bank_cur { Some(rate) } else { None },"lines":[{"description":"staged","qty":q,"unit_price":p}]}))).await;
                if tally.ok("retention doc", &d2) {
                    let id = d2.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release retention doc", &c.act_raw(res, &id, "release", json!({})).await) {
                        held.push((res, id));
                    }
                }
                if !held.is_empty() && r.random_bool(0.5) {
                    let (res, id) = held.swap_remove(r.random_range(0..held.len()));
                    tally.ok("release held", &c.act_raw(res, &id, "release_retention", json!({})).await);
                }
            }
            45 => {
                // Taking finished goods apart, when there are any. Value moves to the parts and stays in stock.
                let d = c.call("POST", "/api/r/disassemblies", Some(json!({"bom_id":bom,"warehouse_id":w.wh,"date":"2026-05-10","qty":"1"}))).await;
                if tally.ok("disassembly", &d) {
                    tally.ok("release disassembly", &c.act_raw("disassemblies", d.1["id"].as_str().unwrap(), "release", json!({})).await);
                }
            }
            43 => {
                // Hours, some overtime, some holiday, for the next pay run to pick up exactly once.
                let t = c.call("POST", "/api/r/time_entries", Some(json!({"employee_id":paid_by_time,"project_id":time_job,"date":"2026-04-10","hours":"3.5","overtime":r.random_bool(0.3),"cost_code_id":if r.random_bool(0.5) { Some(&time_code) } else { None }}))).await;
                if tally.ok("time entry", &t) {
                    tally.ok("release time", &c.act_raw("time_entries", t.1["id"].as_str().unwrap(), "release", json!({})).await);
                }
                if r.random_bool(0.3) {
                    let day = r.random_range(1..=27);
                    let h = c.call("POST", "/api/r/holiday_requests", Some(json!({"employee_id":paid_by_time,"start_date":format!("2026-06-{day:02}"),"end_date":format!("2026-06-{day:02}"),"amount":"1"}))).await;
                    if tally.ok("holiday request", &h) {
                        tally.ok("approve holiday", &c.act_raw("holiday_requests", h.1["id"].as_str().unwrap(), "approve", json!({})).await);
                    }
                }
            }
            44 => {
                // A subcontractor is paid net, in one go or part by part.
                let b = c.call("POST", "/api/r/ap_bills", Some(json!({"party_id":cis_vendor,"date":"2026-05-10","lines":[{"description":"Labour","qty":"1","unit_price":"333.33"},{"description":"Bricks","qty":"1","unit_price":"77.77","is_materials":true}]}))).await;
                if tally.ok("cis bill", &b) {
                    let id = b.1["id"].as_str().unwrap().to_string();
                    tally.ok("release cis bill", &c.act_raw("ap_bills", &id, "release", json!({})).await);
                    let cash = if r.random_bool(0.5) { json!({"date":"2026-05-20"}) } else { json!({"paying":"100","date":"2026-05-20"}) };
                    tally.ok("deduct cis", &c.act_raw("ap_bills", &id, "deduct_cis", cash).await);
                }
            }
            42 => {
                // The till: some sales go through, some are short or out of stock, and now and then it is counted, rarely exactly right.
                let cash = if r.random_bool(0.85) { "100000" } else { "0.01" };
                let sold = c.call("POST", "/api/pos/sale", Some(json!({"session_id":session,"lines":[{"item_id":item,"qty":q},{"item_id":w.service,"qty":"1"}],"cash":cash,"card":"0"}))).await;
                released += tally.ok("till sale", &sold) as i32;
                if sold.0.is_success() && r.random_bool(0.3) {
                    let found = c.call("GET", &format!("/api/pos/sales/{}", sold.1["number"].as_str().unwrap()), None).await;
                    if tally.ok("find sale", &found) {
                        let method = if r.random_bool(0.5) { "cash" } else { "card" };
                        let line = &found.1["lines"][0];
                        tally.ok("till refund", &c.call("POST", "/api/pos/refund", Some(json!({"session_id":session,"sale_id":found.1["sale_id"],"lines":[{"item_id":line["item_id"],"qty":line["qty"]}],"method":method}))).await);
                    }
                }
                if r.random_bool(0.2) {
                    let counted = format!("{}", r.random_range(0..500));
                    if tally.ok("close till", &c.act_raw("pos_sessions", &session, "close", json!({"counted":counted})).await) {
                        session = c.make("pos_sessions", json!({"register_id":till,"opening_float":"20"})).await;
                    }
                }
            }
            41 => {
                // A service contract: bills, usage, and sometimes stopping part way, with or without a credit.
                let spread = r.random_bool(0.4);
                let frequency = ["monthly", "quarterly", "yearly"][r.random_range(0..3)];
                let billing = if spread || r.random_bool(0.5) { "advance" } else { "arrears" };
                let k = c.call("POST", "/api/r/contracts", Some(json!({"party_id":w.customer,"start_date":"2026-01-01","frequency":frequency,"billing":billing,"defer_revenue":spread,"auto_release":r.random_bool(0.8),"lines":[{"item_id":w.service,"qty":q,"unit_price":p,"usage_price":"0.33","included_usage":"2"}]}))).await;
                if tally.ok("contract", &k) {
                    let id = k.1["id"].as_str().unwrap().to_string();
                    if tally.ok("start contract", &c.act_raw("contracts", &id, "activate", json!({})).await) {
                        tally.ok("contract usage", &c.call("POST", "/api/r/contract_usage", Some(json!({"contract_id":id,"item_id":w.service,"qty":q,"date":"2026-01-15"}))).await);
                        released += tally.ok("bill contract", &c.act_raw("contracts", &id, "bill_now", json!({})).await) as i32;
                        if r.random_bool(0.5) {
                            let credit = r.random_bool(0.7);
                            tally.ok("cancel contract", &c.act_raw("contracts", &id, "cancel", json!({"last_day":"2026-02-14","credit_unused":credit})).await);
                        }
                    }
                }
            }
            40 => {
                // A shop floor order: time logged, some scrapped, some done outside and billed.
                let mo = c.call("POST", "/api/r/production_orders", Some(json!({"bom_id":bom,"qty":"3","warehouse_id":wh}))).await;
                if tally.ok("floor order", &mo) {
                    let id = mo.1["id"].as_str().unwrap().to_string();
                    let log = c.call("POST", "/api/r/shop_floor_logs", Some(json!({"order_id":id,"work_center_id":floor_center}))).await;
                    if tally.ok("clock on", &log) {
                        let l = log.1["id"].as_str().unwrap().to_string();
                        tally.ok("clock off", &c.act_raw("shop_floor_logs", &l, "clock_out", json!({"hours":"1.25","scrap_qty": if r.random_bool(0.5) { "1" } else { "0" }})).await);
                    }
                    if tally.ok("complete floor", &c.act_raw("production_orders", &id, "complete", json!({})).await) {
                        let b = c.act_raw("production_orders", &id, "bill_subcontract", json!({})).await;
                        if tally.ok("bill outside", &b) {
                            let bill = b.1["redirect"]["id"].as_str().unwrap().to_string();
                            tally.ok("release outside bill", &c.act_raw("ap_bills", &bill, "release", json!({})).await);
                        }
                    }
                }
            }
            33 => {
                // Undo whatever was settled, and sometimes pay it again later.
                if r.random_bool(0.5) {
                    if let Some(x) = pick_id(&mut r, &pays_ar) { tally.ok("undo", &c.act_raw("ar_payments", &x, "undo", json!({})).await); }
                } else if r.random_bool(0.5) {
                    if let Some(x) = pick_id(&mut r, &pays_ap) { tally.ok("undo", &c.act_raw("ap_payments", &x, "undo", json!({})).await); }
                } else if let Some(x) = pick_id(&mut r, &ar) { tally.ok("undo", &c.act_raw("ar_invoices", &x, "undo", json!({})).await); }
            }
            32 => {
                let today = chrono::Local::now().date_naive();
                let m = c.call("POST", "/api/r/payment_runs/actions/propose", Some(json!({"bank_account_id":w.bank,"date":today,"through":today + chrono::Duration::days(60)}))).await;
                tally.ok("propose run", &m);
                let list = c.get("/api/r/payment_runs?filter.status=draft").await;
                if let Some(id) = list["rows"][0]["id"].as_str() { tally.ok("release run", &c.act_raw("payment_runs", id, "release", json!({})).await); }
            }
            17 => {
                // A backdated receipt or issue, so later issues get recosted.
                let when = chrono::Local::now().date_naive() - chrono::Duration::days(r.random_range(1..40));
                let is_in = r.random_bool(0.6);
                let lines = if is_in { json!([{"item_id":item,"qty":q,"unit_cost":p}]) } else { json!([{"item_id":item,"qty":q}]) };
                let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type": if is_in { "receipt" } else { "issue" },"date":when,"warehouse_id":wh,"offset_account_id":adj,"lines":lines}))).await;
                if tally.ok("backdated stock", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    tally.ok("release backdated", &c.act_raw("stock_docs", &id, "release", json!({})).await);
                }
            }
            18 => {
                // Tracked and standard cost items through receipts and issues.
                let serial = format!("S{i}");
                let lot = format!("L{}", i % 5);
                match r.random_range(0..4) {
                    0 => {
                        let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":lotted,"qty":q,"unit_cost":p,"lots":lot,"expires_on":"2099-01-01"}]}))).await;
                        if tally.ok("lot in", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release lot in", &c.act_raw("stock_docs", &id, "release", json!({})).await); }
                    }
                    1 => {
                        let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type": if r.random_bool(0.5) { "issue" } else { "transfer" },"warehouse_id":w.wh,"to_warehouse_id":wh2,"offset_account_id":adj,"lines":[{"item_id":lotted,"qty":q}]}))).await;
                        if tally.ok("lot out", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release lot out", &c.act_raw("stock_docs", &id, "release", json!({})).await); }
                    }
                    2 => {
                        let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":serialled,"qty":"1","unit_cost":p,"lots":serial}]}))).await;
                        if tally.ok("serial in", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release serial in", &c.act_raw("stock_docs", &id, "release", json!({})).await); }
                    }
                    _ => {
                        let d = c.call("POST", "/api/r/stock_docs", Some(json!({"type":"receipt","warehouse_id":w.wh,"offset_account_id":adj,"lines":[{"item_id":standard,"qty":q,"unit_cost":p}]}))).await;
                        if tally.ok("standard in", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release standard in", &c.act_raw("stock_docs", &id, "release", json!({})).await); }
                        if r.random_bool(0.3) { tally.ok("new standard", &c.act_raw("items", &standard, "set_standard_cost", json!({"cost":p})).await); }
                    }
                }
            }
            19 => {
                // Landed cost on a released receipt.
                let rows = c.get("/api/r/receipts?limit=100&filter.status=released").await;
                let list: Vec<String> = rows["rows"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect();
                let Some(rc) = pick_id(&mut r, &list) else { continue };
                let d = c.call("POST", "/api/r/landed_costs", Some(json!({"receipt_id":rc,"amount":p,"method": if r.random_bool(0.5) { "value" } else { "quantity" }}))).await;
                if tally.ok("landed", &d) { let id = d.1["id"].as_str().unwrap().to_string(); tally.ok("release landed", &c.act_raw("landed_costs", &id, "release", json!({})).await); }
            }
            20 => {
                let d = c.call("POST", "/api/r/customer_returns", Some(json!({"party_id":w.customer,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":q,"unit_price":p,"restock":r.random_bool(0.7)}]}))).await;
                if tally.ok("customer return", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release customer return", &c.act_raw("customer_returns", &id, "release", json!({})).await) && r.random_bool(0.7) {
                        let cr = c.act_raw("customer_returns", &id, "create_credit", json!({})).await;
                        if tally.ok("return credit", &cr) { let cid = cr.1["redirect"]["id"].as_str().unwrap().to_string(); if tally.ok("release return credit", &c.act_raw("ar_invoices", &cid, "release", json!({})).await) { credits_ar.push(cid); } }
                    }
                }
            }
            21 => {
                let d = c.call("POST", "/api/r/vendor_returns", Some(json!({"party_id":w.vendor,"warehouse_id":w.wh,"lines":[{"item_id":item,"qty":q,"unit_price":p}]}))).await;
                if tally.ok("vendor return", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("release vendor return", &c.act_raw("vendor_returns", &id, "release", json!({})).await) && r.random_bool(0.7) {
                        let cr = c.act_raw("vendor_returns", &id, "create_credit", json!({})).await;
                        if tally.ok("vendor credit", &cr) { let cid = cr.1["redirect"]["id"].as_str().unwrap().to_string(); tally.ok("release vendor credit", &c.act_raw("ap_bills", &cid, "release", json!({})).await); }
                    }
                }
            }
            22 => {
                // A drop shipment, through to the receipt.
                let d = c.call("POST", "/api/r/sales_orders", Some(json!({"party_id":w.customer,"lines":[{"item_id":item,"qty":q,"drop_ship":true,"vendor_id":w.vendor}]}))).await;
                if tally.ok("drop order", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    c.act_raw("sales_orders", &id, "confirm", json!({})).await;
                    let po = c.act_raw("sales_orders", &id, "create_drop_ship", json!({})).await;
                    if tally.ok("drop po", &po) {
                        let pid = po.1["redirect"]["id"].as_str().unwrap().to_string();
                        c.act_raw("purchase_orders", &pid, "approve", json!({})).await;
                        pos.push(pid);
                        sos.push(id);
                    }
                }
            }
            16 => {
                let today = chrono::Local::now().date_naive();
                let (s1, _) = c.call("GET", &format!("/api/r/exchange_rates?filter.currency=EUR&filter.rate_date={today}"), None).await;
                assert!(s1.is_success());
                let rows = c.get(&format!("/api/r/exchange_rates?filter.currency=EUR&filter.rate_date={today}")).await;
                if let Some(id) = rows["rows"][0]["id"].as_str() {
                    tally.ok("set rate", &c.call("PUT", &format!("/api/r/exchange_rates/{id}"), Some(json!({"rate":rate}))).await);
                } else {
                    tally.ok("set rate", &c.call("POST", "/api/r/exchange_rates", Some(json!({"currency":"EUR","rate_date":today,"rate":rate}))).await);
                }
                tally.ok("revalue", &c.call("POST", "/api/r/fx_revaluations/actions/run", Some(json!({"date":today}))).await);
            }
            46 => {
                // Money straight through the bank: a purchase, a supplier's refund or a sale, with or without VAT.
                let (dir, acct) = match r.random_range(0..4) { 0 => ("in", rent.clone()), 1 => ("in", sales_gl.clone()), 2 => ("out", sales_gl.clone()), _ => ("out", rent.clone()) };
                let code = match r.random_range(0..5) { 0 => None, 1 => Some(rc_code.clone()), _ => Some(w.std.clone()) };
                let bank = if foreign { eur_bank.clone() } else { w.bank.clone() };
                let d = c.call("POST", "/api/r/cash_txns", Some(json!({"bank_account_id":bank,"direction":dir,"amount":p,"account_id":acct,"tax_code_id":code,"rate": if foreign { Some(rate) } else { None }}))).await;
                if tally.ok("bank txn", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    tally.ok("release bank txn", &c.act_raw("cash_txns", &id, "release", json!({})).await);
                }
            }
            14 => {
                let d = c.call("POST", "/api/r/production_orders", Some(json!({"bom_id":bom,"qty":q,"warehouse_id":w.wh}))).await;
                if tally.ok("production", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    tally.ok("complete", &c.act_raw("production_orders", &id, "complete", json!({})).await);
                }
            }
            _ => {
                let d = c.call("POST", "/api/r/journals", Some(json!({"description":"Manual","lines":[{"account_id":rent,"debit":p},{"account_id":eur_gl,"credit":p}]}))).await;
                if tally.ok("journal", &d) {
                    let id = d.1["id"].as_str().unwrap().to_string();
                    if tally.ok("post", &c.act_raw("journals", &id, "post", json!({})).await) { journals.push(id); }
                }
                if r.random_bool(0.3) && let Some(j) = pick_id(&mut r, &journals) {
                    tally.ok("reverse", &c.act_raw("journals", &j, "reverse", json!({})).await);
                }
            }
        }
        
        let every: usize = std::env::var("WALK_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(25);
        if std::env::var("WALK_EVERY").is_ok() {
            eprintln!("step {i} op {op}");
        }
        if i % every == every - 1 {
            assert_books_balance(c).await;
            assert_grni(c).await;
            assert_vat_ledger(c).await;
        }
    }
    assert_books_balance(c).await;
    assert_grni(c).await;
    assert_vat_ledger(c).await;
    println!("seed {seed}: {:?}", tally.0);
    // Whatever happened, the job's cost by code adds up to the job's cost.
    let by_code: rust_decimal::Decimal = c.report("job_cost", &format!("project_id={time_job}")).await.iter().map(|x| num(&x["actual"])).sum();
    let job = c.report("project_profitability", "").await;
    assert_eq!(by_code, num(&job.iter().find(|x| x["code"] == "TIME").unwrap()["cost"]), "seed {seed}");
    if !require_coverage {
        return;
    }
    for step in ["release receipt", "release bill", "release shipment", "release invoice", "release direct", "release direct bill", "release payment", "complete", "release stock move", "post", "bill contract", "till sale", "close till", "till refund", "apply payment", "void payment", "revalue", "release backdated", "release landed", "release customer return", "release vendor return", "drop po", "release pay run", "pay", "complete service", "release service invoice", "release deferred", "recognize", "release claim", "settle", "release fifo", "write off", "release early", "release run", "undo", "release count", "release kit invoice", "confirm call off", "receive transfer", "release held", "complete floor", "release outside bill", "release bank txn"] {
        assert!(tally.0.get(step).is_some_and(|x| x.0 > 0), "seed {seed}: '{step}' never succeeded, so this walk proves little: {:?}", tally.0);
    }
    assert!(released > steps as i32 / 8, "seed {seed}: too few steps did anything ({released}), so this walk proves little");
}

fn d0() -> rust_decimal::Decimal {
    d("0")
}

fn d_two() -> rust_decimal::Decimal {
    d("2")
}

/// The VAT the return is built from must be the VAT in the ledger: output tax (reverse charges included) on its
/// account, input tax on its own. What waits for the money on cash accounting sits elsewhere and is left out of both.
async fn assert_vat_ledger(c: &mut Client) {
    let tb = c.report("trial_balance", "as_of=2100-01-01").await;
    let bal = |code: &str| tb.iter().find(|r| r["code"] == code).map(|r| num(&r["debit"]) - num(&r["credit"])).unwrap_or_default();
    let sum = c.report("tax_summary", "from=2000-01-01&to=2100-01-01").await;
    let total = sum.iter().find(|r| r["name"] == "Total").unwrap();
    assert_eq!(-bal("2100"), num(&total["output_tax"]), "output tax in the ledger does not match the tax lines");
    assert_eq!(bal("1300"), num(&total["input_tax"]), "input tax in the ledger does not match the tax lines");
}

/// Received but not billed goods must equal the balance of their control account.
async fn assert_grni(c: &mut Client) {
    let tb = c.report("trial_balance", "").await;
    let gl = tb.iter().find(|r| r["code"] == "2010").map(|r| num(&r["credit"]) - num(&r["debit"])).unwrap_or_default();
    let mut unbilled = d("0");
    let list = c.get("/api/r/receipts?limit=500&filter.status=released").await;
    for row in list["rows"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap().to_string();
        let rc = c.read("receipts", &id).await;
        for l in rc["lines"].as_array().unwrap() {
            unbilled += num(&l["value"]) - num(&l["billed_value"]);
        }
    }
    assert_eq!(gl, unbilled, "goods received not invoiced does not match its ledger account");
}

#[tokio::test(flavor = "multi_thread")]
async fn random_business_days_seed_1() {
    walk(1, 1400, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn random_business_days_seed_2() {
    walk(2, 1400, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn random_business_days_seed_3() {
    walk(20261104, 1400, true).await;
}

/// The same business on VAT cash accounting, where every settlement moves VAT as well.
#[tokio::test(flavor = "multi_thread")]
async fn random_business_days_on_cash_accounting() {
    walk_on(7, 1000, false, true).await;
}

/// A longer soak, run by hand: WALK_SEEDS=50 cargo test --test it soak -- --ignored
/// WALK_FROM sets the first seed, so several can run side by side.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "long running"]
async fn soak() {
    let n: u64 = std::env::var("WALK_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
    let from: u64 = std::env::var("WALK_FROM").ok().and_then(|s| s.parse().ok()).unwrap_or(100);
    for seed in from..from + n {
        walk(seed, 400, false).await;
    }
}
