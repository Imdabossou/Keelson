//! A company's own page for the documents it sends: invoices and credit notes, quotations, order confirmations,
//! purchase orders, delivery notes, statements, reminder letters, remittance advice, receipts, payslips and pension letters. The page is laid out in the browser with the same bands and boxes as a report's, and drawn by
//! the same code. Without a layout of its own, a document prints on the standard page as before.
use crate::AppState;
use crate::ctx::Ctx;
use crate::documents::{branding, fmt_date, fmt_money};
use crate::error::{AppError, Result, rule};
use crate::layout::{Layout, Source};
use axum::Json;
use axum::extract::{Path, State};
use axum::response::Response;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;

/// (key, what it is called, the screen whose records it prints).
pub const DOCS: &[(&str, &str, &str)] = &[
    ("ar_invoice", "Invoices and credit notes", "ar_invoices"),
    ("sales_quote", "Quotations", "sales_quotes"),
    ("sales_order", "Order confirmations", "sales_orders"),
    ("purchase_order", "Purchase orders", "purchase_orders"),
    ("delivery_note", "Delivery notes", "shipments"),
    ("statement", "Customer statements", "customers"),
    ("reminder_letter", "Reminder letters", "dunning_letters"),
    ("remittance", "Remittance advice", "ap_payments"),
    ("receipt", "Customer receipts", "ar_payments"),
    ("payslip", "Payslips", "pay_runs"),
    ("pension_letter", "Pension letters", "pension_letters"),
];

/// Which one to print.
#[derive(Clone, Copy)]
pub enum Of {
    Record(Uuid),
    /// An invoice not yet issued, shown as what it will be.
    ProForma(Uuid),
    Statement { party: Uuid, from: NaiveDate, to: NaiveDate },
}

/// What each line of a document can show, as (key, label, whether it is a figure).
fn line_fields(doc: &str) -> Vec<(&'static str, &'static str, bool)> {
    match doc {
        "delivery_note" => return vec![("sku", "SKU", false), ("description", "Item", false), ("place", "Bin and lot", false), ("qty", "Quantity", true)],
        "statement" => return vec![("date", "Date", false), ("number", "Number", false), ("kind", "Type", false), ("amount", "Amount", true), ("balance", "Balance", true)],
        "remittance" | "receipt" => {
            return vec![("number", "Invoice", false), ("reference", if doc == "receipt" { "Customer's reference" } else { "Vendor's invoice number" }, false), ("date", "Date", false), ("total", "Invoice total", true), ("discount", "Discount", true), ("paid", "Paid", true)];
        }
        "payslip" => return vec![("description", "Item", false), ("amount", "Amount", true)],
        // A letter has no lines: everything it says is in its words.
        "pension_letter" => return vec![],
        "reminder_letter" => return vec![("number", "Invoice", false), ("date", "Date", false), ("due_date", "Was due", false), ("days_late", "Days late", true), ("owed", "Owed", true)],
        _ => {}
    }
    let mut v = vec![("description", "Description", false), ("qty", "Quantity", true), ("unit_price", "Unit price", true)];
    if doc == "ar_invoice" {
        v.push(("vat_rate", "VAT rate", true));
    }
    v.extend([("vat", "VAT", true), ("amount", "Amount", true)]);
    v
}

/// What a document can show about itself and the company sending it, as (key, label).
fn doc_fields(doc: &str) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![("doc.title", "What the document is"), ("doc.number", if doc == "statement" { "Account code" } else { "Number" })];
    match doc {
        "delivery_note" => v.extend([
            ("doc.date", "Date"), ("doc.reference", "Customer's order reference"), ("doc.party", "Customer"), ("doc.address", "Delivery address"),
            ("doc.warehouse", "Sent from"), ("doc.carrier", "Carrier"), ("doc.tracking_number", "Tracking number"),
        ]),
        "statement" => v.extend([("doc.from", "From"), ("doc.to", "To"), ("doc.currency", "Currency"), ("doc.party", "Customer"), ("doc.address", "Customer's address"), ("doc.total", "Balance due")]),
        "remittance" | "receipt" => v.extend([
            ("doc.date", "Date"), ("doc.reference", "Reference"), ("doc.currency", "Currency"), ("doc.party", if doc == "receipt" { "Customer" } else { "Vendor" }),
            ("doc.address", if doc == "receipt" { "Customer's address" } else { "Vendor's address" }), ("doc.total", if doc == "receipt" { "Amount received" } else { "Amount paid" }),
            ("doc.unapplied", "Not yet set against an invoice"), ("doc.notice", "Notice that it was reversed"),
        ]),
        "pension_letter" => v.extend([("doc.date", "Date"), ("doc.party", "Employee"), ("doc.address", "Employee's address"), ("doc.subject", "Heading of the letter"), ("doc.body", "Words of the letter")]),
        "payslip" => v.extend([
            ("doc.date", "Pay date"), ("doc.period", "Period"), ("doc.party", "Employee"), ("doc.address", "Employee's address"), ("doc.employee_code", "Employee code"), ("doc.tax_code", "Tax code"),
            ("doc.ni_number", "NI number"), ("doc.gross", "Gross pay"), ("doc.total", "Net pay"), ("doc.employer_paid", "What the employer paid on top"),
        ]),
        "reminder_letter" => v.extend([
            ("doc.date", "Date"), ("doc.party", "Customer"), ("doc.address", "Customer's address"), ("doc.subject", "Heading of the letter"), ("doc.body", "Words of the letter"),
            ("doc.currency", "Currency"), ("doc.total", "Total overdue"),
        ]),
        _ => {
            let party = if doc == "purchase_order" { "Vendor" } else { "Customer" };
            v.push(("doc.date", "Date"));
            match doc {
                "ar_invoice" => v.extend([("doc.due_date", "Due date"), ("doc.still_to_pay", "Still to pay, when part is paid")]),
                "sales_quote" => v.push(("doc.valid_until", "Valid until")),
                "sales_order" => v.push(("doc.due_date", "Wanted by")),
                "purchase_order" => v.push(("doc.due_date", "Deliver by")),
                _ => {}
            }
            v.extend([
                ("doc.reference", "Reference"), ("doc.currency", "Currency"), ("doc.party", party), ("doc.address", if doc == "purchase_order" { "Vendor's address" } else { "Customer's address" }),
                ("doc.subtotal", "Subtotal"), ("doc.tax_total", "VAT total"), ("doc.total", "Total"), ("doc.notes", "Notes"), ("doc.notice", "Draft, pro forma or VAT notice"),
            ]);
        }
    }
    v.extend([("co.name", "Company name"), ("co.address", "Company address"), ("co.phone", "Company phone"), ("co.email", "Company email"), ("co.tax_number", "VAT number")]);
    if !matches!(doc, "delivery_note" | "remittance" | "receipt" | "payslip" | "pension_letter") {
        v.push(("co.bank_details", "How to pay"));
    }
    v.push(("co.footer", "Company footer"));
    v
}

fn known(doc: &str) -> Result<&'static (&'static str, &'static str, &'static str)> {
    DOCS.iter().find(|d| d.0 == doc).ok_or(AppError::NotFound)
}

/// A layout with its fields checked against what this kind of document has.
fn checked(doc: &str, l: &Layout) -> Result<Layout> {
    let cols: Vec<&str> = line_fields(doc).iter().map(|f| f.0).collect();
    let extras: Vec<&str> = doc_fields(doc).iter().map(|f| f.0).collect();
    l.placed(&cols, &extras)
}

/// The company's own page for a kind of document, if it has made one.
pub async fn saved(c: &mut PgConnection, doc: &str) -> Result<Option<Layout>> {
    let v: Option<Value> = sqlx::query_scalar("select layout from document_layouts where document = $1").bind(doc).fetch_optional(&mut *c).await?;
    // A layout that can no longer be read falls back to the standard page rather than stopping a document going out.
    Ok(v.and_then(|v| serde_json::from_value::<Layout>(v).ok()).filter(|l| checked(doc, l).is_ok()))
}

struct Data {
    title: String,
    number: String,
    notice: String,
    extras: Vec<(String, String)>,
    rows: Vec<Value>,
}

fn qty_with_unit(qty: Decimal, uom: Option<String>) -> String {
    let q = qty.normalize().to_string();
    match uom.filter(|u| u != "each") {
        Some(u) => format!("{q} {u}"),
        None => q,
    }
}

/// Everything one document says, already in the words and figures it prints: the same as the standard page shows.
/// One for each person paid in a run, with the same figures as the standard payslip.
async fn payslips(c: &mut PgConnection, tenant: Uuid, run: Uuid) -> Result<Vec<Data>> {
    let r = sqlx::query("select number, pay_date, period_no, status, (select app_base_dp()) as dp from pay_runs where id = $1").bind(run).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    if r.get::<String, _>("status") == "draft" {
        return rule("Release the pay run first.");
    }
    let brand = branding(c, tenant).await?;
    let dp = r.get::<i32, _>("dp") as u32;
    let number: String = r.get("number");
    let lines = sqlx::query("select l.id, l.gross, l.net, l.overtime_pay, l.holiday_pay, l.after_leaving, e.code, e.name, e.tax_code, e.tax_reference, e.address from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 order by e.code").bind(run).fetch_all(&mut *c).await?;
    let mut out = vec![];
    for l in &lines {
        let mut rows = vec![];
        for (key, label) in [("overtime_pay", "Of which overtime"), ("holiday_pay", "Of which holiday pay")] {
            let amount: Decimal = l.get(key);
            if !amount.is_zero() {
                rows.push(json!({"c0": label, "c1": fmt_money(amount, dp)}));
            }
        }
        rows.push(json!({"c0": "Gross pay", "c1": fmt_money(l.get("gross"), dp)}));
        let parts = sqlx::query("select p.name, p.paid_by, a.amount from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = $1 order by p.paid_by desc, p.code").bind(l.get::<Uuid, _>("id")).fetch_all(&mut *c).await?;
        for p in parts.iter().filter(|p| p.get::<String, _>("paid_by") == "employee") {
            rows.push(json!({"c0": p.get::<String, _>("name"), "c1": fmt_money(-p.get::<Decimal, _>("amount"), dp)}));
        }
        let employer: Vec<String> = parts.iter().filter(|p| p.get::<String, _>("paid_by") == "employer").map(|p| format!("Paid by employer: {} {}", p.get::<String, _>("name"), fmt_money(p.get("amount"), dp))).collect();
        let text = |o: Option<String>| o.unwrap_or_default();
        let extras = vec![
            ("doc.title", "Payslip".to_string()), ("doc.number", number.clone()), ("doc.date", fmt_date(r.get("pay_date"))), ("doc.period", r.get::<i32, _>("period_no").to_string()),
            ("doc.party", l.get("name")), ("doc.address", text(l.get("address"))), ("doc.employee_code", l.get("code")), ("doc.tax_code", text(crate::documents::slip_tax_code(l))), ("doc.ni_number", text(l.get("tax_reference"))),
            ("doc.gross", fmt_money(l.get("gross"), dp)), ("doc.total", fmt_money(l.get("net"), dp)), ("doc.employer_paid", employer.join("\n")),
            ("co.name", brand.name.clone()), ("co.address", text(brand.address.clone())), ("co.phone", text(brand.phone.clone())), ("co.email", text(brand.email.clone())),
            ("co.tax_number", brand.tax_number.clone().map(|t| format!("VAT number: {t}")).unwrap_or_default()), ("co.footer", text(brand.footer.clone())),
        ];
        out.push(Data { title: "Payslip".into(), number: number.clone(), notice: String::new(), extras: extras.into_iter().map(|(k, v)| (k.to_string(), v)).collect(), rows });
    }
    Ok(out)
}

async fn data(c: &mut PgConnection, tenant: Uuid, doc: &str, of: Of) -> Result<Vec<Data>> {
    let (id, pro_forma) = match of {
        Of::Record(id) => (id, false),
        Of::ProForma(id) => (id, true),
        Of::Statement { party, .. } => (party, false),
    };
    if doc == "payslip" {
        return payslips(c, tenant, id).await;
    }
    let brand = branding(c, tenant).await?;
    let text = |o: Option<String>| o.unwrap_or_default();
    let mut extras: Vec<(String, String)> = vec![];
    let mut put = |k: &str, v: String| extras.push((k.to_string(), v));
    let (title, number, notice, rows): (String, String, String, Vec<Value>);
    if doc == "ar_invoice" {
        let h = sqlx::query(
            "select i.doc_type, i.number, i.date, i.due_date, i.currency, i.reference, i.notes, i.subtotal, i.tax_total, i.total, i.open_balance, i.status,
                    b.name as party, b.address, ks_dp(i.currency) as dp
             from invoices i join business_accounts b on b.id = i.party_id where i.id = $1 and i.side = 'ar'",
        )
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or(AppError::NotFound)?;
        let dp = h.get::<i32, _>("dp") as u32;
        let credit = h.get::<String, _>("doc_type") == "credit";
        let draft = h.get::<String, _>("status") == "draft";
        title = if credit { "Credit note" } else if pro_forma { "Pro forma invoice" } else { "Invoice" }.to_string();
        number = h.get("number");
        let state = if pro_forma { "This is not a tax invoice and is not a demand for payment. The amounts may change until the invoice is issued." } else if draft { "DRAFT: this document has not been issued." } else if h.get::<String, _>("status") == "void" { crate::documents::VOID_NOTICE } else { "" };
        let reverse = if h.get::<String, _>("status") == "void" { None } else { crate::documents::vat_notice(c, id).await? };
        notice = [state, reverse.as_deref().unwrap_or("")].into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>().join(" ");
        let (total, open): (Decimal, Decimal) = (h.get("total"), h.get("open_balance"));
        let currency: String = h.get("currency");
        put("doc.due_date", h.get::<Option<NaiveDate>, _>("due_date").filter(|_| !credit).map(fmt_date).unwrap_or_default());
        put("doc.still_to_pay", if !credit && h.get::<String, _>("status") == "released" && open != total { format!("Still to pay: {} {currency}", fmt_money(open, dp)) } else { String::new() });
        put("doc.date", fmt_date(h.get("date")));
        put("doc.reference", text(h.get("reference")));
        put("doc.currency", currency);
        put("doc.party", h.get("party"));
        put("doc.address", text(h.get("address")));
        put("doc.subtotal", fmt_money(h.get("subtotal"), dp));
        put("doc.tax_total", fmt_money(h.get("tax_total"), dp));
        put("doc.total", fmt_money(total, dp));
        put("doc.notes", text(h.get("notes")));
        put("co.bank_details", if credit || h.get::<String, _>("status") == "void" { String::new() } else { brand.bank_details.clone().unwrap_or_default() });
        let lines = sqlx::query("select coalesce(l.description, i.name, '') || case when coalesce(l.discount_percent, 0) > 0 then ' (less ' || trim_scale(l.discount_percent) || '%)' else '' end as description, l.qty, l.uom, coalesce(l.unit_price, 0) as price, l.tax_amount, l.amount, t.rate as vat_rate from invoice_lines l left join items i on i.id = l.item_id left join tax_codes t on t.id = l.tax_code_id where l.invoice_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
        rows = lines
            .iter()
            .map(|l| {
                json!({"c0": l.get::<String, _>("description"), "c1": qty_with_unit(l.get("qty"), l.get("uom")), "c2": l.get::<Decimal, _>("price").normalize().to_string(),
                    "c3": l.get::<Option<Decimal>, _>("vat_rate").map(|r| format!("{}%", r.normalize())).unwrap_or_default(), "c4": fmt_money(l.get("tax_amount"), dp), "c5": fmt_money(l.get("amount"), dp)})
            })
            .collect();
    } else if doc == "delivery_note" {
        let h = sqlx::query(
            "select s.number, s.date, s.ship_name, s.ship_address, s.carrier, s.tracking_number, o.reference, b.name as party, b.address, w.name as warehouse
             from shipments s join sales_orders o on o.id = s.order_id join business_accounts b on b.id = s.party_id join warehouses w on w.id = s.warehouse_id where s.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or(AppError::NotFound)?;
        title = "Delivery note".to_string();
        number = h.get("number");
        notice = String::new();
        // The site it went to, as it was then, or the customer's main address.
        let party: String = h.get("party");
        put("doc.party", match h.get::<Option<String>, _>("ship_name") {
            Some(site) => format!("{party}, {site}"),
            None => party,
        });
        put("doc.address", text(h.get::<Option<String>, _>("ship_address").or(h.get("address"))));
        put("doc.date", fmt_date(h.get("date")));
        put("doc.reference", text(h.get("reference")));
        put("doc.warehouse", h.get("warehouse"));
        put("doc.carrier", text(h.get("carrier")));
        put("doc.tracking_number", text(h.get("tracking_number")));
        let lines = sqlx::query("select i.sku, i.name, l.qty * o.uom_factor as qty, l.lots, l.bin from shipment_lines l join items i on i.id = l.item_id join sales_order_lines o on o.id = l.order_line_id where l.shipment_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
        rows = lines
            .iter()
            .map(|l| {
                let mut place = vec![];
                if let Some(b) = l.get::<Option<String>, _>("bin").filter(|b| !b.is_empty()) {
                    place.push(format!("Bin {b}"));
                }
                if let Some(lot) = l.get::<Option<String>, _>("lots").filter(|b| !b.is_empty()) {
                    place.push(lot);
                }
                json!({"c0": l.get::<String, _>("sku"), "c1": l.get::<String, _>("name"), "c2": place.join(", "), "c3": l.get::<Decimal, _>("qty").normalize().to_string()})
            })
            .collect();
    } else if doc == "pension_letter" {
        let p = crate::documents::pension_letter(c, tenant, id).await?;
        title = crate::documents::PENSION_TITLE.to_string();
        number = p.reference.clone();
        notice = String::new();
        put("doc.date", fmt_date(p.date));
        put("doc.party", p.name.clone());
        put("doc.address", text(p.address.clone()));
        put("doc.subject", crate::documents::PENSION_HEADING.to_string());
        put("doc.body", p.body.clone());
        rows = vec![];
    } else if doc == "remittance" || doc == "receipt" {
        let p = crate::documents::payment_sheet(c, id).await?;
        if p.ar != (doc == "receipt") {
            return Err(AppError::NotFound);
        }
        title = p.title().to_string();
        number = p.number.clone();
        notice = p.notice().to_string();
        put("doc.date", fmt_date(p.date));
        put("doc.reference", p.reference.clone());
        put("doc.currency", p.currency.clone());
        put("doc.party", p.party.clone());
        put("doc.address", text(p.address.clone()));
        put("doc.total", p.amount.clone());
        put("doc.unapplied", p.unapplied.as_ref().map(|u| format!("Not yet set against an invoice: {u} {}", p.currency)).unwrap_or_default());
        rows = p.lines.iter().map(|l| json!({"c0": l[0], "c1": l[1], "c2": l[2], "c3": l[3], "c4": l[4], "c5": l[5]})).collect();
    } else if doc == "statement" {
        let Of::Statement { party, from, to } = of else { return Err(AppError::NotFound) };
        let p = sqlx::query("select b.code, b.name, b.address, t.base_currency, (select app_base_dp()) as dp from business_accounts b join tenants t on t.id = b.tenant_id where b.id = $1 and b.is_customer").bind(party).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
        let dp = p.get::<i32, _>("dp") as u32;
        let mut q = std::collections::HashMap::new();
        q.insert("party_id".to_string(), party.to_string());
        q.insert("from".to_string(), from.to_string());
        q.insert("to".to_string(), to.to_string());
        // The same figures as the standard statement and the report on screen: this only sets them out.
        let report = crate::reports::customer_statement(c, &q).await?;
        let money = |v: &Value| crate::reports::decimal(v).map(|d| fmt_money(d, dp)).unwrap_or_default();
        let mut closing = Decimal::ZERO;
        rows = report["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                if let Some(b) = crate::reports::decimal(&r["balance"]) {
                    closing = b;
                }
                let date = r["date"].as_str().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).map(fmt_date).unwrap_or_default();
                json!({"c0": date, "c1": r["number"].as_str().unwrap_or(""), "c2": r["kind"].as_str().unwrap_or(""), "c3": money(&r["amount"]), "c4": money(&r["balance"])})
            })
            .collect();
        title = "Statement".to_string();
        number = p.get("code");
        notice = String::new();
        put("doc.from", fmt_date(from));
        put("doc.to", fmt_date(to));
        put("doc.currency", p.get("base_currency"));
        put("doc.party", p.get("name"));
        put("doc.address", text(p.get("address")));
        put("doc.total", fmt_money(closing, dp));
        put("co.bank_details", brand.bank_details.clone().unwrap_or_default());
    } else if doc == "reminder_letter" {
        let h = sqlx::query(
            "select d.number, d.date, d.party_id, d.total_overdue, b.name, b.address, v.subject, v.body, t.base_currency, (select app_base_dp()) as dp
             from dunning_letters d join business_accounts b on b.id = d.party_id join tenants t on t.id = d.tenant_id left join dunning_levels v on v.level = d.level where d.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or(AppError::NotFound)?;
        let date: NaiveDate = h.get("date");
        title = "Reminder".to_string();
        number = h.get("number");
        notice = String::new();
        put("doc.date", fmt_date(date));
        put("doc.party", h.get("name"));
        put("doc.address", text(h.get("address")));
        put("doc.subject", h.get::<Option<String>, _>("subject").unwrap_or_else(|| crate::documents::REMINDER_SUBJECT.into()));
        put("doc.body", h.get::<Option<String>, _>("body").unwrap_or_else(|| crate::documents::REMINDER_BODY.into()));
        put("doc.currency", h.get("base_currency"));
        put("doc.total", fmt_money(h.get("total_overdue"), h.get::<i32, _>("dp") as u32));
        put("co.bank_details", brand.bank_details.clone().unwrap_or_default());
        let lines = sqlx::query(crate::documents::REMINDER_INVOICES).bind(h.get::<Uuid, _>("party_id")).bind(date).fetch_all(&mut *c).await?;
        rows = lines
            .iter()
            .map(|r| {
                let due: NaiveDate = r.get("due_date");
                json!({"c0": r.get::<String, _>("number"), "c1": fmt_date(r.get("date")), "c2": fmt_date(due), "c3": (date - due).num_days().to_string(),
                    "c4": format!("{} {}", fmt_money(r.get("open_balance"), r.get::<i32, _>("dp") as u32), r.get::<String, _>("currency"))})
            })
            .collect();
    } else {
        let sales = doc != "purchase_order";
        let (hdr, lines_table) = if sales { ("sales_orders", "sales_order_lines") } else { ("purchase_orders", "purchase_order_lines") };
        let (kind, valid) = if sales { ("o.order_type", "o.valid_until") } else { ("'order'", "null::date") };
        let h = sqlx::query(AssertSqlSafe(format!(
            "select o.number, o.date, o.currency, o.reference, o.notes, o.subtotal, o.tax_total, o.total, {kind} as kind, {valid} as valid_until, o.due_date, b.name as party, b.address, ks_dp(o.currency) as dp
             from {hdr} o join business_accounts b on b.id = o.party_id where o.id = $1"
        )))
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or(AppError::NotFound)?;
        let dp = h.get::<i32, _>("dp") as u32;
        title = if !sales { "Purchase order" } else if h.get::<String, _>("kind") == "quote" { "Quotation" } else { "Order confirmation" }.to_string();
        number = h.get("number");
        notice = String::new();
        put("doc.valid_until", h.get::<Option<NaiveDate>, _>("valid_until").map(fmt_date).unwrap_or_default());
        put("doc.due_date", h.get::<Option<NaiveDate>, _>("due_date").map(fmt_date).unwrap_or_default());
        put("doc.date", fmt_date(h.get("date")));
        put("doc.reference", text(h.get("reference")));
        put("doc.currency", h.get("currency"));
        put("doc.party", h.get("party"));
        put("doc.address", text(h.get("address")));
        put("doc.subtotal", fmt_money(h.get("subtotal"), dp));
        put("doc.tax_total", fmt_money(h.get("tax_total"), dp));
        put("doc.total", fmt_money(h.get("total"), dp));
        put("doc.notes", text(h.get("notes")));
        put("co.bank_details", brand.bank_details.clone().unwrap_or_default());
        // A vendor looks things up by their own code.
        let their_code = if sales { crate::documents::LESS_DISCOUNT } else { "coalesce((select ' (' || v.vendor_sku || ')' from vendor_items v where v.item_id = l.item_id and v.party_id = (select party_id from purchase_orders where id = l.order_id) and v.vendor_sku is not null limit 1), '')" };
        let lines = sqlx::query(AssertSqlSafe(format!("select coalesce(l.description, i.name, '') || {their_code} as description, l.qty, l.uom, coalesce(l.unit_price, 0) as price, l.tax_amount, l.amount from {lines_table} l join items i on i.id = l.item_id where l.order_id = $1 order by l.line_no"))).bind(id).fetch_all(&mut *c).await?;
        rows = lines
            .iter()
            .map(|l| json!({"c0": l.get::<String, _>("description"), "c1": qty_with_unit(l.get("qty"), l.get("uom")), "c2": l.get::<Decimal, _>("price").normalize().to_string(), "c3": fmt_money(l.get("tax_amount"), dp), "c4": fmt_money(l.get("amount"), dp)}))
            .collect();
    }
    put("doc.title", title.clone());
    put("doc.number", number.clone());
    put("doc.notice", notice.clone());
    put("co.name", brand.name.clone());
    put("co.address", brand.address.clone().unwrap_or_default());
    put("co.phone", brand.phone.clone().unwrap_or_default());
    put("co.email", brand.email.clone().unwrap_or_default());
    put("co.tax_number", brand.tax_number.clone().map(|t| format!("VAT number: {t}")).unwrap_or_default());
    put("co.footer", brand.footer.clone().unwrap_or_default());
    Ok(vec![Data { title, number, notice, extras, rows }])
}

/// One document on a laid-out page. Gives the file's name and the file.
pub async fn render(c: &mut PgConnection, tenant: Uuid, doc: &str, of: Of, l: &Layout) -> Result<(String, Vec<u8>)> {
    let placed = checked(doc, l)?;
    let all = data(c, tenant, doc, of).await?;
    // Every figure is already written as it prints, in the document's own currency, so the page adds nothing up.
    let columns: Vec<(String, String, String)> = line_fields(doc).iter().enumerate().map(|(i, f)| (format!("c{i}"), f.1.to_string(), "text".to_string())).collect();
    let brand = branding(c, tenant).await?;
    let today = fmt_date(chrono::Local::now().date_naive());
    let titles: Vec<String> = all.iter().map(|d| format!("{} {}", d.title, d.number)).collect();
    let srcs: Vec<Source> = all.iter().zip(&titles).map(|(d, title)| Source { columns: &columns, rows: &d.rows, group: None, title, company: &brand.name, date: &today, extras: &d.extras, notice: &d.notice }).collect();
    let number = all.first().map(|d| d.number.as_str()).unwrap_or("none");
    let name = match doc {
        "statement" => format!("statement-{number}.pdf"),
        "payslip" => format!("payslips-{number}.pdf"),
        "pension_letter" => format!("pension-{number}.pdf"),
        _ => format!("{number}.pdf"),
    };
    Ok((name, crate::layout::to_pdf_many(&placed, &srcs, brand.logo.as_deref().and_then(crate::pdf::read_jpeg))))
}

/// The kinds of document, what each can show, and the company's own layout where it has one.
pub async fn list(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let mut out = vec![];
    for (key, title, _) in DOCS {
        let layout: Option<Value> = sqlx::query_scalar("select layout from document_layouts where document = $1").bind(key).fetch_optional(&mut *tx).await?;
        out.push(json!({"key": key, "title": title, "layout": layout,
            "columns": line_fields(key).iter().map(|f| json!({"key": f.0, "label": f.1, "kind": if f.2 { "qty" } else { "text" }})).collect::<Vec<_>>(),
            "fields": doc_fields(key).iter().map(|f| json!([format!("@{}", f.0), f.1])).collect::<Vec<_>>()}));
    }
    tx.commit().await?;
    Ok(Json(json!({"documents": out})))
}

#[derive(serde::Deserialize)]
pub struct Body {
    pub layout: Layout,
}

pub async fn put(ctx: Ctx, State(st): State<AppState>, Path(doc): Path<String>, Json(raw): Json<Value>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let key = known(&doc)?.0;
    let b: Body = serde_json::from_value(raw.clone()).map_err(|_| AppError::Rule("That page layout cannot be read.".into()))?;
    checked(key, &b.layout)?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("insert into document_layouts (document, layout) values ($1, $2) on conflict (tenant_id, document) do update set layout = $2, updated_at = now()").bind(key).bind(&raw["layout"]).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "document_layouts", None, &format!("laid out {key}"), None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Back to the standard page.
pub async fn remove(ctx: Ctx, State(st): State<AppState>, Path(doc): Path<String>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let key = known(&doc)?.0;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("delete from document_layouts where document = $1").bind(key).execute(&mut *tx).await?;
    crate::gl::audit(&mut tx, &ctx, "document_layouts", None, &format!("standard page for {key}"), None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// A layout that isn't saved yet, drawn with the newest real document of its kind that this person may see.
pub async fn preview(ctx: Ctx, State(st): State<AppState>, Path(doc): Path<String>, Json(b): Json<Body>) -> Result<Response> {
    ctx.need("admin.read")?;
    let (key, title, screen) = *known(&doc)?;
    ctx.need_res(crate::crud::res(screen)?, "read")?;
    let mut tx = ctx.begin(&st).await?;
    let newest = match key {
        "ar_invoice" => "select id from invoices where side = 'ar' order by date desc, number desc limit 1",
        "sales_quote" => "select id from sales_orders where order_type = 'quote' order by date desc, number desc limit 1",
        "sales_order" => "select id from sales_orders where order_type <> 'quote' order by date desc, number desc limit 1",
        "purchase_order" => "select id from purchase_orders order by date desc, number desc limit 1",
        "delivery_note" => "select id from shipments order by status = 'released' desc, date desc, number desc limit 1",
        // A statement is shown for whoever was invoiced last.
        "statement" => "select party_id from invoices where side = 'ar' and status = 'released' order by date desc, number desc limit 1",
        "remittance" => "select id from payments where side = 'ap' and status = 'released' order by date desc, number desc limit 1",
        "receipt" => "select id from payments where side = 'ar' and status = 'released' order by date desc, number desc limit 1",
        "pension_letter" => "select id from pension_letters order by date desc, created_at desc limit 1",
        "payslip" => "select id from pay_runs where status <> 'draft' order by pay_date desc, number desc limit 1",
        _ => "select id from dunning_letters order by date desc, number desc limit 1",
    };
    let Some(id) = sqlx::query_scalar::<_, Uuid>(newest).fetch_optional(&mut *tx).await? else {
        return rule(format!("There is nothing under {title} to show the page with yet. {}", if key == "statement" { "Release an invoice, then preview." } else if matches!(key, "remittance" | "receipt") { "Release a payment, then preview." } else if key == "payslip" { "Release a pay run, then preview." } else { "Make one, then preview." }));
    };
    let today = chrono::Local::now().date_naive();
    let of = if key == "statement" { Of::Statement { party: id, from: today - chrono::Duration::days(90), to: today } } else { Of::Record(id) };
    let (_, bytes) = render(&mut tx, ctx.tenant_id, key, of, &b.layout).await?;
    tx.commit().await?;
    Ok(axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, "application/pdf".to_string()), (axum::http::header::CONTENT_DISPOSITION, "inline; filename=\"preview.pdf\"".to_string())], bytes)))
}
