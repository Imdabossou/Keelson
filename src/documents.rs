//! The papers a business sends: invoices, statements, orders, delivery notes, payslips and overdue letters, with its own branding.
use crate::doc_layouts::Of;
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use crate::pdf::{PAGE_H, PAGE_W, Pdf, read_jpeg, wrap};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

const LEFT: f32 = 40.0;
const RIGHT: f32 = PAGE_W - 40.0;
const BOTTOM: f32 = PAGE_H - 60.0;

/// 1234.5 as 1,234.50, in as many places as the currency uses.
pub fn fmt_money(d: Decimal, dp: u32) -> String {
    let s = crate::calc::round_dp(d, dp).abs();
    let text = format!("{s:.prec$}", prec = dp as usize);
    let (whole, frac) = text.split_once('.').map_or((text.as_str(), ""), |(a, b)| (a, b));
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let sign = if d < Decimal::ZERO && !s.is_zero() { "-" } else { "" };
    if frac.is_empty() { format!("{sign}{grouped}") } else { format!("{sign}{grouped}.{frac}") }
}

fn fmt_qty(d: Decimal) -> String {
    d.normalize().to_string()
}

pub fn fmt_date(d: NaiveDate) -> String {
    d.format("%-d %b %Y").to_string()
}

pub struct Branding {
    pub name: String,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub tax_number: Option<String>,
    pub bank_details: Option<String>,
    pub footer: Option<String>,
    pub logo: Option<Vec<u8>>,
}

pub async fn branding(c: &mut PgConnection, tenant: Uuid) -> Result<Branding> {
    let r = sqlx::query("select name, doc_address, doc_phone, doc_email, doc_tax_number, doc_bank_details, doc_footer, logo_jpeg from tenants where id = $1").bind(tenant).fetch_one(&mut *c).await?;
    Ok(Branding {
        name: r.get("name"),
        address: r.get("doc_address"),
        phone: r.get("doc_phone"),
        email: r.get("doc_email"),
        tax_number: r.get("doc_tax_number"),
        bank_details: r.get("doc_bank_details"),
        footer: r.get("doc_footer"),
        logo: r.get("logo_jpeg"),
    })
}

struct Sheet {
    pdf: Pdf,
    y: f32,
    brand: Branding,
    title: String,
    number: String,
}

struct Col<'a> {
    label: &'a str,
    x: f32,
    width: f32,
    right: bool,
}

impl Sheet {
    fn new(brand: Branding, title: &str, number: &str) -> Self {
        let mut pdf = Pdf::new(&format!("{title} {number}"));
        if let Some(j) = brand.logo.as_deref().and_then(read_jpeg) {
            pdf.set_logo(j);
        }
        let mut s = Sheet { pdf, y: 0.0, brand, title: title.to_string(), number: number.to_string() };
        s.head();
        s
    }

    /// Company on the left, document on the right, with the double rule that closes every total.
    fn head(&mut self) {
        let mut y = 40.0;
        if self.pdf.has_logo() {
            y += self.pdf.logo(LEFT, 40.0, 150.0, 50.0) + 14.0;
        } else {
            let name = self.brand.name.clone();
            self.pdf.text(LEFT, y + 12.0, &name, 15.0, true);
            y += 28.0;
        }
        let title = self.title.clone();
        self.pdf.text_right(RIGHT, 54.0, &title, 20.0, true);
        let number = self.number.clone();
        self.pdf.text_right(RIGHT, 70.0, &number, 10.0, false);
        let mut small = vec![];
        if self.pdf.has_logo() {
            small.push(self.brand.name.clone());
        }
        if let Some(a) = &self.brand.address {
            small.extend(a.lines().map(str::to_string));
        }
        if let Some(p) = &self.brand.phone {
            small.push(p.clone());
        }
        if let Some(e) = &self.brand.email {
            small.push(e.clone());
        }
        if let Some(t) = &self.brand.tax_number {
            small.push(format!("VAT number: {t}"));
        }
        for line in small {
            self.pdf.text(LEFT, y, &line, 8.5, false);
            y += 11.0;
        }
        self.y = y.max(88.0) + 10.0;
        self.pdf.line(LEFT, self.y, RIGHT, self.y, 0.75);
        self.pdf.line(LEFT, self.y + 2.5, RIGHT, self.y + 2.5, 0.75);
        self.y += 20.0;
    }

    fn page_break(&mut self) {
        self.foot();
        self.pdf.new_page();
        self.head();
    }

    fn foot(&mut self) {
        if let Some(f) = self.brand.footer.clone() {
            let mut y = PAGE_H - 38.0;
            for line in wrap(&f, RIGHT - LEFT - 80.0, 8.0, false).into_iter().take(2) {
                self.pdf.text(LEFT, y, &line, 8.0, false);
                y += 10.0;
            }
        }
    }

    fn need(&mut self, height: f32) {
        if self.y + height > BOTTOM {
            self.page_break();
        }
    }

    /// Two columns of details: who it is for, and the dates and references.
    fn parties(&mut self, heading: &str, name: &str, address: Option<&str>, facts: &[(String, String)]) {
        let top = self.y;
        self.pdf.text(LEFT, top, heading, 8.5, false);
        self.pdf.text(LEFT, top + 13.0, name, 11.0, true);
        let mut left = top + 26.0;
        for line in address.unwrap_or("").lines() {
            self.pdf.text(LEFT, left, line, 9.5, false);
            left += 12.0;
        }
        let mut right = top;
        for (k, v) in facts {
            self.pdf.text(340.0, right, k, 9.5, false);
            self.pdf.text_right(RIGHT, right, v, 9.5, true);
            right += 14.0;
        }
        self.y = left.max(right) + 14.0;
    }

    fn table_head(&mut self, cols: &[Col]) {
        for c in cols {
            if c.right {
                self.pdf.text_right(c.x + c.width, self.y, c.label, 8.5, true);
            } else {
                self.pdf.text(c.x, self.y, c.label, 8.5, true);
            }
        }
        self.y += 5.0;
        self.pdf.line(LEFT, self.y, RIGHT, self.y, 0.75);
        self.y += 13.0;
    }

    /// One row, wrapping any long text, and starting a new page with the headings again when it runs out of room.
    fn row(&mut self, cols: &[Col], cells: &[String], bold: bool) {
        let wrapped: Vec<Vec<String>> = cols.iter().zip(cells).map(|(c, s)| if c.right { vec![s.clone()] } else { wrap(s, c.width, 9.5, bold) }).collect();
        let lines = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let height = lines as f32 * 12.0 + 4.0;
        if self.y + height > BOTTOM {
            self.page_break();
            self.table_head(cols);
        }
        for (c, ls) in cols.iter().zip(&wrapped) {
            for (i, l) in ls.iter().enumerate() {
                let y = self.y + i as f32 * 12.0;
                if c.right {
                    self.pdf.text_right(c.x + c.width, y, l, 9.5, bold);
                } else {
                    self.pdf.text(c.x, y, l, 9.5, bold);
                }
            }
        }
        self.y += height;
    }

    fn totals(&mut self, rows: &[(String, String)], grand: (String, String)) {
        self.need(rows.len() as f32 * 14.0 + 40.0);
        self.y += 8.0;
        for (k, v) in rows {
            self.pdf.text(340.0, self.y, k, 9.5, false);
            self.pdf.text_right(RIGHT, self.y, v, 9.5, false);
            self.y += 14.0;
        }
        self.pdf.line(340.0, self.y - 9.0, RIGHT, self.y - 9.0, 0.75);
        self.y += 4.0;
        self.pdf.text(340.0, self.y, &grand.0, 11.0, true);
        self.pdf.text_right(RIGHT, self.y, &grand.1, 11.0, true);
        self.y += 5.0;
        self.pdf.line(340.0, self.y, RIGHT, self.y, 0.75);
        self.pdf.line(340.0, self.y + 2.5, RIGHT, self.y + 2.5, 0.75);
        self.y += 18.0;
    }

    fn paragraph(&mut self, heading: Option<&str>, text: &str) {
        let lines = wrap(text, RIGHT - LEFT, 9.5, false);
        self.need(lines.len() as f32 * 12.0 + 20.0);
        if let Some(h) = heading {
            self.pdf.text(LEFT, self.y, h, 9.5, true);
            self.y += 13.0;
        }
        for l in lines {
            self.need(12.0);
            self.pdf.text(LEFT, self.y, &l, 9.5, false);
            self.y += 12.0;
        }
        self.y += 8.0;
    }

    fn done(mut self) -> Vec<u8> {
        self.foot();
        self.pdf.finish()
    }
}

pub const VOID_NOTICE: &str = "VOID: this document was cancelled. Nothing is owed on it.";

/// The code a payslip was worked out on: the employee's own, unless this was paid after they left.
pub fn slip_tax_code(l: &sqlx::postgres::PgRow) -> Option<String> {
    let own: Option<String> = l.get("tax_code");
    if l.get("after_leaving") { Some(crate::rti::code_after_leaving(own.as_deref())) } else { own }
}

/// What an invoice must say about its VAT besides the figures: in another currency, what was sold at each rate and its VAT
/// in the company's own, and under a reverse charge, who accounts for it. Nothing until it is released, when the rate is
/// settled.
pub async fn vat_notice(c: &mut PgConnection, invoice: Uuid) -> Result<Option<String>> {
    let rows = sqlx::query(
        "select t.base_currency as base, app_base_dp() as dp, coalesce(p.pct, 0) as pct, sum(round(l.amount * i.rate, app_base_dp()))::numeric as net, sum(round(l.tax_amount * i.rate, app_base_dp()))::numeric as tax
         from invoices i join tenants t on t.id = i.tenant_id join invoice_lines l on l.invoice_id = i.id
         left join lateral (select coalesce(sum(k.rate), max(x.rate)) as pct from tax_codes x left join tax_components k on k.tax_code_id = x.id where x.id = l.tax_code_id) p on true
         where i.id = $1 and i.side = 'ar' and i.status = 'released' and i.currency <> t.base_currency and i.tax_total <> 0 and l.tax_code_id is not null
           and not exists (select 1 from tax_codes x where x.id = l.tax_code_id and x.reverse_charge)
         group by t.base_currency, coalesce(p.pct, 0) order by pct desc",
    )
    .bind(invoice)
    .fetch_all(&mut *c)
    .await?;
    let own = rows.first().map(|first| {
        let dp = first.get::<i32, _>("dp") as u32;
        let each: Vec<String> = rows.iter().map(|r| format!("{} net at {}%, VAT {}", fmt_money(r.get("net"), dp), r.get::<Decimal, _>("pct").normalize(), fmt_money(r.get("tax"), dp))).collect();
        let total: Decimal = rows.iter().map(|r| r.get::<Decimal, _>("tax")).sum();
        let sum = if rows.len() > 1 { format!(". Total VAT {}", fmt_money(total, dp)) } else { String::new() };
        format!("In {}, for VAT: {}{sum}.", first.get::<String, _>("base"), each.join("; "))
    });
    let said: Vec<String> = [own, reverse_charge_notice(c, invoice).await?].into_iter().flatten().collect();
    Ok((!said.is_empty()).then(|| said.join(" ")))
}

/// What a sale under a reverse charge must say: that the customer accounts for the VAT, and how much it is.
async fn reverse_charge_notice(c: &mut PgConnection, invoice: Uuid) -> Result<Option<String>> {
    let r = sqlx::query(
        "select i.currency, i.doc_type, ks_dp(i.currency) as dp, sum(p.tax)::numeric as tax from invoices i join invoice_lines l on l.invoice_id = i.id
         cross join lateral ks_tax_parts(l.tax_code_id, l.amount, ks_dp(i.currency)) p where i.id = $1 and i.side = 'ar' and p.reverse_charge group by i.id, i.currency, i.doc_type",
    )
    .bind(invoice)
    .fetch_optional(&mut *c)
    .await?;
    Ok(r.map(|r| {
        let amount = format!("{} {}", fmt_money(r.get("tax"), r.get::<i32, _>("dp") as u32), r.get::<String, _>("currency"));
        if r.get::<String, _>("doc_type") == "credit" {
            format!("Reverse charge: the VAT you account for on this supply goes down by {amount}.")
        } else {
            format!("Reverse charge: you, the customer, must account for the VAT of {amount} to the tax authority. It is not included in the total.")
        }
    }))
}

/// What a line on a sales order was let off, put after its description so quantity times price still explains the amount.
pub const LESS_DISCOUNT: &str = "case when coalesce(l.discount_percent, 0) > 0 then ' (less ' || trim_scale(l.discount_percent) || '%)' else '' end";

/// An invoice or credit note, for the customer or a vendor's copy.
pub async fn invoice_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    invoice_sheet(c, tenant, id, false).await
}

/// A draft sent for agreement before it is billed. It carries a clear statement that it is not a tax invoice.
pub async fn pro_forma(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    let r = crud::res("ar_invoices")?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    let row = crud::read_row(&mut tx, r, id).await?;
    if row["status"] != "draft" || row["doc_type"] != "invoice" {
        return rule("A pro forma is for a draft invoice. Once released, the invoice itself is the document.");
    }
    let (name, body) = invoice_sheet(&mut tx, ctx.tenant_id, id, true).await?;
    tx.commit().await?;
    Ok(pdf_response(&name.replacen("invoice", "pro-forma", 1), body))
}

async fn invoice_sheet(c: &mut PgConnection, tenant: Uuid, id: Uuid, pro_forma: bool) -> Result<(String, Vec<u8>)> {
    let h = sqlx::query(
        "select i.side, i.doc_type, i.number, i.date, i.due_date, i.currency, i.reference, i.notes, i.subtotal, i.tax_total, i.total, i.open_balance, i.status,
                b.name as party, b.address, ks_dp(i.currency) as dp
         from invoices i join business_accounts b on b.id = i.party_id where i.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let dp = h.get::<i32, _>("dp") as u32;
    let brand = branding(c, tenant).await?;
    let bank = brand.bank_details.clone();
    let credit = h.get::<String, _>("doc_type") == "credit";
    let ar = h.get::<String, _>("side") == "ar";
    let title = match (ar, credit) {
        (true, true) => "Credit note",
        (true, false) if pro_forma => "Pro forma invoice",
        (true, false) => "Invoice",
        (false, true) => "Vendor credit",
        (false, false) => "Bill",
    };
    // A company that has laid out its own invoice prints on that, wherever the invoice is asked for.
    if ar && let Some(l) = crate::doc_layouts::saved(c, "ar_invoice").await? {
        return crate::doc_layouts::render(c, tenant, "ar_invoice", if pro_forma { Of::ProForma(id) } else { Of::Record(id) }, &l).await;
    }
    let number: String = h.get("number");
    let mut s = Sheet::new(brand, title, &number);
    if pro_forma {
        s.paragraph(None, "This is not a tax invoice and is not a demand for payment. The amounts may change until the invoice is issued.");
    }
    let mut facts = vec![("Date".to_string(), fmt_date(h.get("date")))];
    if let Some(d) = h.get::<Option<NaiveDate>, _>("due_date").filter(|_| !credit) {
        facts.push(("Due".to_string(), fmt_date(d)));
    }
    if let Some(r) = h.get::<Option<String>, _>("reference").filter(|r| !r.is_empty()) {
        facts.push(("Your reference".to_string(), r));
    }
    facts.push(("Currency".to_string(), h.get("currency")));
    s.parties(if ar { "Bill to" } else { "From" }, &h.get::<String, _>("party"), h.get::<Option<String>, _>("address").as_deref(), &facts);
    if h.get::<String, _>("status") == "draft" {
        s.paragraph(None, "DRAFT: this document has not been issued.");
    }
    let void = h.get::<String, _>("status") == "void";
    if void {
        s.paragraph(None, VOID_NOTICE);
    }
    let cols = [
        Col { label: "Description", x: LEFT, width: 215.0, right: false },
        Col { label: "Quantity", x: 260.0, width: 45.0, right: true },
        Col { label: "Unit price", x: 310.0, width: 55.0, right: true },
        Col { label: "VAT rate", x: 370.0, width: 40.0, right: true },
        Col { label: "VAT", x: 415.0, width: 50.0, right: true },
        Col { label: "Amount", x: 470.0, width: 85.0, right: true },
    ];
    s.table_head(&cols);
    let lines = sqlx::query("select coalesce(l.description, i.name, '') || case when coalesce(l.discount_percent, 0) > 0 then ' (less ' || trim_scale(l.discount_percent) || '%)' else '' end as description, l.qty, l.uom, coalesce(l.unit_price, 0) as price, l.tax_amount, l.amount, t.rate as vat_rate from invoice_lines l left join items i on i.id = l.item_id left join tax_codes t on t.id = l.tax_code_id where l.invoice_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    for l in &lines {
        let qty = fmt_qty(l.get("qty"));
        let qty = match l.get::<Option<String>, _>("uom").filter(|u| u != "each") {
            Some(u) => format!("{qty} {u}"),
            None => qty,
        };
        let rate = l.get::<Option<Decimal>, _>("vat_rate").map(|r| format!("{}%", r.normalize())).unwrap_or_default();
        s.row(&cols, &[l.get("description"), qty, l.get::<Decimal, _>("price").normalize().to_string(), rate, fmt_money(l.get("tax_amount"), dp), fmt_money(l.get("amount"), dp)], false);
    }
    let currency: String = h.get("currency");
    let total: Decimal = h.get("total");
    let open: Decimal = h.get("open_balance");
    s.totals(&[("Subtotal".to_string(), fmt_money(h.get("subtotal"), dp)), ("VAT".to_string(), fmt_money(h.get("tax_total"), dp))], (format!("Total {currency}"), fmt_money(total, dp)));
    if !void && let Some(n) = vat_notice(c, id).await? {
        s.paragraph(None, &n);
    }
    if ar && !credit && h.get::<String, _>("status") == "released" && open != total {
        s.paragraph(None, &format!("Still to pay: {} {currency}", fmt_money(open, dp)));
    }
    if let Some(n) = h.get::<Option<String>, _>("notes").filter(|n| !n.is_empty()) {
        s.paragraph(Some("Notes"), &n);
    }
    if ar && !credit && !void && let Some(b) = bank {
        s.paragraph(Some("How to pay"), &b);
    }
    Ok((format!("{number}.pdf"), s.done()))
}

async fn order_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid, sales: bool) -> Result<(String, Vec<u8>)> {
    let (hdr, lines_table) = if sales { ("sales_orders", "sales_order_lines") } else { ("purchase_orders", "purchase_order_lines") };
    let (kind, valid) = if sales { ("o.order_type", "o.valid_until") } else { ("'order'", "null::date") };
    let h = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select o.number, o.date, o.currency, o.reference, o.notes, o.subtotal, o.tax_total, o.total, {kind} as kind, {valid} as valid_until, o.due_date, b.name as party, b.address, ks_dp(o.currency) as dp
         from {hdr} o join business_accounts b on b.id = o.party_id where o.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let dp = h.get::<i32, _>("dp") as u32;
    let brand = branding(c, tenant).await?;
    let title = if !sales { "Purchase order" } else if h.get::<String, _>("kind") == "quote" { "Quotation" } else { "Order confirmation" };
    let doc = if !sales { "purchase_order" } else if h.get::<String, _>("kind") == "quote" { "sales_quote" } else { "sales_order" };
    if let Some(l) = crate::doc_layouts::saved(c, doc).await? {
        return crate::doc_layouts::render(c, tenant, doc, Of::Record(id), &l).await;
    }
    let number: String = h.get("number");
    let mut s = Sheet::new(brand, title, &number);
    let mut facts = vec![("Date".to_string(), fmt_date(h.get("date"))), ("Currency".to_string(), h.get::<String, _>("currency"))];
    if let Some(v) = h.get::<Option<NaiveDate>, _>("valid_until") {
        facts.push(("Valid until".to_string(), fmt_date(v)));
    }
    if let Some(v) = h.get::<Option<NaiveDate>, _>("due_date") {
        facts.push((if sales { "Wanted by" } else { "Deliver by" }.to_string(), fmt_date(v)));
    }
    if let Some(r) = h.get::<Option<String>, _>("reference").filter(|r| !r.is_empty()) {
        facts.push(("Reference".to_string(), r));
    }
    s.parties(if sales { "For" } else { "To" }, &h.get::<String, _>("party"), h.get::<Option<String>, _>("address").as_deref(), &facts);
    let cols = [
        Col { label: "Description", x: LEFT, width: 255.0, right: false },
        Col { label: "Quantity", x: 300.0, width: 45.0, right: true },
        Col { label: "Unit price", x: 350.0, width: 55.0, right: true },
        Col { label: "VAT", x: 410.0, width: 50.0, right: true },
        Col { label: "Amount", x: 465.0, width: 90.0, right: true },
    ];
    s.table_head(&cols);
    // A vendor looks things up by their own code.
    let their_code = if sales { LESS_DISCOUNT } else { "coalesce((select ' (' || v.vendor_sku || ')' from vendor_items v where v.item_id = l.item_id and v.party_id = (select party_id from purchase_orders where id = l.order_id) and v.vendor_sku is not null limit 1), '')" };
    let lines = sqlx::query(sqlx::AssertSqlSafe(format!("select coalesce(l.description, i.name, '') || {their_code} || coalesce(' (by ' || to_char(l.due_date, 'FMDD Mon YYYY') || ')', '') as description, l.qty, l.uom, coalesce(l.unit_price, 0) as price, l.tax_amount, l.amount from {lines_table} l join items i on i.id = l.item_id where l.order_id = $1 order by l.line_no"))).bind(id).fetch_all(&mut *c).await?;
    for l in &lines {
        let qty = fmt_qty(l.get("qty"));
        let qty = match l.get::<Option<String>, _>("uom").filter(|u| u != "each") {
            Some(u) => format!("{qty} {u}"),
            None => qty,
        };
        s.row(&cols, &[l.get("description"), qty, l.get::<Decimal, _>("price").normalize().to_string(), fmt_money(l.get("tax_amount"), dp), fmt_money(l.get("amount"), dp)], false);
    }
    let currency: String = h.get("currency");
    s.totals(&[("Subtotal".to_string(), fmt_money(h.get("subtotal"), dp)), ("VAT".to_string(), fmt_money(h.get("tax_total"), dp))], (format!("Total {currency}"), fmt_money(h.get("total"), dp)));
    if let Some(n) = h.get::<Option<String>, _>("notes").filter(|n| !n.is_empty()) {
        s.paragraph(Some("Notes"), &n);
    }
    Ok((format!("{number}.pdf"), s.done()))
}

/// A delivery note doubling as a pick list: where to find each thing, and space to tick it.
/// A letter about the workplace pension. The words are a plain starting point: The Pensions Regulator publishes the information that must be given.
async fn pension_letter_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    let p = pension_letter(c, tenant, id).await?;
    if let Some(l) = crate::doc_layouts::saved(c, "pension_letter").await? {
        return crate::doc_layouts::render(c, tenant, "pension_letter", Of::Record(id), &l).await;
    }
    let brand = branding(c, tenant).await?;
    let mut s = Sheet::new(brand, PENSION_TITLE, &p.reference);
    s.parties("To", &p.name, p.address.as_deref(), &[("Date".to_string(), fmt_date(p.date))]);
    s.paragraph(Some(PENSION_HEADING), &p.body);
    Ok((format!("pension-{}.pdf", p.reference), s.done()))
}

pub const PENSION_TITLE: &str = "Workplace pension";
pub const PENSION_HEADING: &str = "Your workplace pension";

/// What a pension letter says. The words are what the law asks an employer to tell someone, so they are the same on any page.
pub struct PensionLetter {
    pub reference: String,
    pub date: NaiveDate,
    pub name: String,
    pub address: Option<String>,
    pub body: String,
}

pub async fn pension_letter(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<PensionLetter> {
    let l = sqlx::query("select p.kind, p.date, e.name, e.address, e.pension_postponed_until from pension_letters p join employees e on e.id = p.employee_id where p.id = $1").bind(id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    let company = branding(c, tenant).await?.name;
    let date: NaiveDate = l.get("date");
    let body = match l.get::<String, _>("kind").as_str() {
        "enrolled" => format!("{company} has enrolled you into its workplace pension from {}. You pay 5% of your qualifying earnings, including tax relief, and {company} pays 3%. You can opt out within one month of this letter and get back what you have paid. After that you can still stop, and what has been paid stays in your pension.", fmt_date(date)),
        "postponed" => format!("{company} is postponing your enrolment into its workplace pension until {}. You can ask to join sooner at any time, and {company} will then enrol you.", l.get::<Option<NaiveDate>, _>("pension_postponed_until").map(fmt_date).unwrap_or_default()),
        _ => format!("You do not currently meet the age and earnings rules to be enrolled automatically into {company}'s workplace pension. You can ask to join at any time."),
    };
    Ok(PensionLetter { reference: date.format("%Y%m%d").to_string(), date, name: l.get("name"), address: l.get("address"), body })
}

/// Any report as a printed page, in the company's letterhead. Columns share the width, and text wraps inside its own.
pub async fn report_pdf(c: &mut PgConnection, tenant: Uuid, title: &str, period: Option<String>, t: &crate::data_io::Table) -> Result<Vec<u8>> {
    let brand = branding(c, tenant).await?;
    let today = chrono::Local::now().date_naive();
    // What period a report covers is the first thing anyone asks of it.
    let mut s = Sheet::new(brand, title, &period.unwrap_or_else(|| fmt_date(today)));
    let width = (RIGHT - LEFT) / t.columns.len().max(1) as f32;
    let cols: Vec<Col> = t.columns.iter().enumerate().map(|(i, c)| Col { label: &c.1, x: LEFT + i as f32 * width, width: width - 6.0, right: matches!(c.2.as_str(), "money" | "qty") }).collect();
    s.table_head(&cols);
    for r in &t.rows {
        let cells: Vec<String> = t.columns.iter().map(|c| match (&r[&c.0], c.2.as_str()) {
            (serde_json::Value::Null, _) => String::new(),
            (serde_json::Value::String(v), "money") => v.parse::<Decimal>().map(|d| fmt_money(d, 2)).unwrap_or_else(|_| v.clone()),
            (serde_json::Value::String(v), _) => v.clone(),
            (v, "money") => v.to_string().parse::<Decimal>().map(|d| fmt_money(d, 2)).unwrap_or_default(),
            (v, _) => v.to_string(),
        }).collect();
        s.row(&cols, &cells, r.get("_style").is_some());
    }
    Ok(s.done())
}

/// One walk round the shelves: everything the wave's shipments need, added together and in bin order.
async fn wave_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    let h = sqlx::query("select v.number, v.date, v.warehouse_id, w.name as warehouse, (select count(*) from shipments s where s.wave_id = v.id) as n from pick_waves v join warehouses w on w.id = v.warehouse_id where v.id = $1").bind(id).fetch_one(&mut *c).await?;
    let brand = branding(c, tenant).await?;
    let number: String = h.get("number");
    let mut s = Sheet::new(brand, "Pick list", &number);
    let facts = vec![("Date".to_string(), fmt_date(h.get("date"))), ("Shipments".to_string(), h.get::<i64, _>("n").to_string())];
    s.parties("Pick from", &h.get::<String, _>("warehouse"), None, &facts);
    let cols = [
        Col { label: "Bin", x: LEFT, width: 70.0, right: false },
        Col { label: "SKU", x: 115.0, width: 80.0, right: false },
        Col { label: "Item", x: 200.0, width: 170.0, right: false },
        Col { label: "For", x: 375.0, width: 110.0, right: false },
        Col { label: "Quantity", x: 490.0, width: 65.0, right: true },
    ];
    s.table_head(&cols);
    let rows = sqlx::query(
        "with wanted as (
           select coalesce(k.component_id, l.item_id) as item, l.qty * o.uom_factor * coalesce(k.qty, 1) as qty, h.number
           from shipment_lines l join shipments h on h.id = l.shipment_id join sales_order_lines o on o.id = l.order_line_id left join kit_components k on k.kit_id = l.item_id
           where h.wave_id = $1)
         select coalesce((select x.bin from stock_locations x where x.item_id = w.item and x.warehouse_id = $2 and x.qty > 0 and x.bin <> '' order by x.expires_on nulls last, x.bin limit 1), '') as bin,
                i.sku, i.name, sum(w.qty) as qty, string_agg(distinct w.number, ', ') as shipments
         from wanted w join items i on i.id = w.item group by w.item, i.sku, i.name order by 1, i.sku",
    )
    .bind(id)
    .bind(h.get::<Uuid, _>("warehouse_id"))
    .fetch_all(&mut *c)
    .await?;
    for r in &rows {
        s.row(&cols, &[r.get::<String, _>("bin"), r.get::<String, _>("sku"), r.get::<String, _>("name"), r.get::<String, _>("shipments"), r.get::<Decimal, _>("qty").normalize().to_string()], false);
    }
    Ok((format!("{number}.pdf"), s.done()))
}

async fn shipment_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    let h = sqlx::query("select s.number, s.date, s.warehouse_id, s.status, s.ship_name, s.ship_address, o.reference, b.name as party, b.address, w.name as warehouse from shipments s join sales_orders o on o.id = s.order_id join business_accounts b on b.id = s.party_id join warehouses w on w.id = s.warehouse_id where s.id = $1").bind(id).fetch_one(&mut *c).await?;
    let brand = branding(c, tenant).await?;
    let number: String = h.get("number");
    let picking = h.get::<String, _>("status") == "draft";
    // A pick list is the warehouse's own working paper: only the note that goes with the goods is the company's to lay out.
    if !picking && let Some(l) = crate::doc_layouts::saved(c, "delivery_note").await? {
        return crate::doc_layouts::render(c, tenant, "delivery_note", Of::Record(id), &l).await;
    }
    let mut s = Sheet::new(brand, if picking { "Pick list" } else { "Delivery note" }, &number);
    let mut facts = vec![("Date".to_string(), fmt_date(h.get("date"))), ("From".to_string(), h.get::<String, _>("warehouse"))];
    if let Some(r) = h.get::<Option<String>, _>("reference").filter(|r| !r.is_empty()) {
        facts.push(("Your order".to_string(), r));
    }
    // The site it went to, as it was then, or the customer's main address.
    let party = h.get::<String, _>("party");
    let shown = match h.get::<Option<String>, _>("ship_name") {
        Some(site) => format!("{party}, {site}"),
        None => party,
    };
    let address = h.get::<Option<String>, _>("ship_address").or(h.get("address"));
    s.parties("Deliver to", &shown, address.as_deref(), &facts);
    let cols = [
        Col { label: "SKU", x: LEFT, width: 80.0, right: false },
        Col { label: "Item", x: 125.0, width: 190.0, right: false },
        Col { label: "Where", x: 320.0, width: 150.0, right: false },
        Col { label: "Quantity", x: 475.0, width: 80.0, right: true },
    ];
    s.table_head(&cols);
    let wh: Uuid = h.get("warehouse_id");
    let lines = sqlx::query("select i.sku, i.name, i.id as item, l.qty * o.uom_factor as qty, l.lots, l.bin from shipment_lines l join items i on i.id = l.item_id join sales_order_lines o on o.id = l.order_line_id where l.shipment_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    for l in &lines {
        // A pick list shows the stock to take, soonest expiry first, unless one has been named.
        let mut place = vec![];
        if let Some(b) = l.get::<Option<String>, _>("bin").filter(|b| !b.is_empty()) {
            place.push(format!("Bin {b}"));
        }
        if let Some(lot) = l.get::<Option<String>, _>("lots").filter(|b| !b.is_empty()) {
            place.push(lot);
        }
        if place.is_empty() && picking {
            let found = sqlx::query("select bin, lot, qty from stock_locations where item_id = $1 and warehouse_id = $2 and qty > 0 order by expires_on nulls last, lot, bin limit 4").bind(l.get::<Uuid, _>("item")).bind(wh).fetch_all(&mut *c).await?;
            for r in &found {
                let (bin, lot): (String, String) = (r.get("bin"), r.get("lot"));
                let mut parts = vec![];
                if !bin.is_empty() {
                    parts.push(format!("Bin {bin}"));
                }
                if !lot.is_empty() {
                    parts.push(format!("Lot {lot}"));
                }
                parts.push(format!("({})", fmt_qty(r.get("qty"))));
                place.push(parts.join(" "));
            }
        }
        s.row(&cols, &[l.get("sku"), l.get("name"), place.join(", "), fmt_qty(l.get("qty"))], false);
    }
    s.y += 24.0;
    s.need(40.0);
    s.pdf.text(LEFT, s.y, "Received by: ______________________________", 9.5, false);
    s.pdf.text(340.0, s.y, "Date: ______________", 9.5, false);
    Ok((format!("{number}.pdf"), s.done()))
}

/// Everything on a customer's account over a period, with what is owed by age.
pub async fn statement_pdf(c: &mut PgConnection, ctx: &Ctx, party: Uuid, from: NaiveDate, to: NaiveDate) -> Result<(String, Vec<u8>)> {
    let p = sqlx::query("select code, name, address from business_accounts where id = $1 and is_customer").bind(party).fetch_one(&mut *c).await?;
    if let Some(l) = crate::doc_layouts::saved(c, "statement").await? {
        return crate::doc_layouts::render(c, ctx.tenant_id, "statement", Of::Statement { party, from, to }, &l).await;
    }
    let mut q = HashMap::new();
    q.insert("party_id".to_string(), party.to_string());
    q.insert("from".to_string(), from.to_string());
    q.insert("to".to_string(), to.to_string());
    let data = crate::reports::customer_statement(c, &q).await?;
    let dp = ctx.base_dp;
    let brand = branding(c, ctx.tenant_id).await?;
    let bank = brand.bank_details.clone();
    let code: String = p.get("code");
    let mut s = Sheet::new(brand, "Statement", &code);
    s.parties("Account", &p.get::<String, _>("name"), p.get::<Option<String>, _>("address").as_deref(), &[("From".to_string(), fmt_date(from)), ("To".to_string(), fmt_date(to)), ("Currency".to_string(), ctx.base_currency.clone())]);
    let cols = [
        Col { label: "Date", x: LEFT, width: 70.0, right: false },
        Col { label: "Number", x: 115.0, width: 100.0, right: false },
        Col { label: "Type", x: 220.0, width: 130.0, right: false },
        Col { label: "Amount", x: 355.0, width: 90.0, right: true },
        Col { label: "Balance", x: 450.0, width: 105.0, right: true },
    ];
    s.table_head(&cols);
    let money = |v: &Value| crate::reports::decimal(v).map(|d| fmt_money(d, dp)).unwrap_or_default();
    let mut closing = Decimal::ZERO;
    for r in data["rows"].as_array().into_iter().flatten() {
        let date = r["date"].as_str().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).map(fmt_date).unwrap_or_default();
        let bold = r["_style"] == "total";
        if let Some(b) = crate::reports::decimal(&r["balance"]) {
            closing = b;
        }
        s.row(&cols, &[date, r["number"].as_str().unwrap_or("").to_string(), r["kind"].as_str().unwrap_or("").to_string(), money(&r["amount"]), money(&r["balance"])], bold);
    }
    s.totals(&[], (format!("Balance due {}", ctx.base_currency), fmt_money(closing, dp)));
    if let Some(b) = bank {
        s.paragraph(Some("How to pay"), &b);
    }
    Ok((format!("statement-{code}.pdf"), s.done()))
}

/// What a payment says to whoever was paid, or whoever paid: a remittance advice to a vendor, a receipt to a customer.
pub struct PaymentSheet {
    pub ar: bool,
    pub number: String,
    pub date: NaiveDate,
    pub reference: String,
    pub currency: String,
    pub party: String,
    pub address: Option<String>,
    pub email: Option<String>,
    pub void: bool,
    pub amount: String,
    /// Left over after everything it settled, if anything is.
    pub unapplied: Option<String>,
    /// For each invoice it settled: number, the other side's reference, date, invoice total, discount taken, paid.
    pub lines: Vec<[String; 6]>,
}

impl PaymentSheet {
    pub fn title(&self) -> &'static str {
        if self.ar { "Receipt" } else { "Remittance advice" }
    }
    pub fn notice(&self) -> &'static str {
        if self.void { "VOID: this payment was reversed." } else { "" }
    }
}

pub async fn payment_sheet(c: &mut PgConnection, id: Uuid) -> Result<PaymentSheet> {
    let h = sqlx::query(
        "select p.side, p.number, p.date, p.reference, coalesce(p.currency, t.base_currency) as currency, p.amount, p.unapplied, p.status, b.name, b.address, b.email, ks_dp(coalesce(p.currency, t.base_currency)) as dp
         from payments p join business_accounts b on b.id = p.party_id join tenants t on t.id = p.tenant_id where p.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *c)
    .await?
    .ok_or(AppError::NotFound)?;
    let status: String = h.get("status");
    if status == "draft" {
        return rule("Release the payment first.");
    }
    let dp = h.get::<i32, _>("dp") as u32;
    // What it settled as things stand: an application that was undone and its opposite come to nothing and are left out.
    let rows = sqlx::query(
        "select i.number, i.reference, i.date, i.total, sum(a.amount) as paid,
                coalesce((select sum(j.amount) from invoice_adjustments j where j.payment_id = $1 and j.invoice_id = i.id and j.kind = 'discount'), 0) as discount
         from applications a join invoices i on i.id = a.invoice_id where a.payment_id = $1
         group by i.id, i.number, i.reference, i.date, i.total having sum(a.amount) <> 0 order by i.date, i.number",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let lines = rows
        .iter()
        .map(|r| {
            let discount: Decimal = r.get("discount");
            [r.get("number"), r.get::<Option<String>, _>("reference").unwrap_or_default(), fmt_date(r.get("date")), fmt_money(r.get("total"), dp), if discount.is_zero() { String::new() } else { fmt_money(discount, dp) }, fmt_money(r.get("paid"), dp)]
        })
        .collect();
    let unapplied: Decimal = h.get("unapplied");
    Ok(PaymentSheet {
        ar: h.get::<String, _>("side") == "ar",
        number: h.get("number"),
        date: h.get("date"),
        reference: h.get::<Option<String>, _>("reference").unwrap_or_default(),
        currency: h.get("currency"),
        party: h.get("name"),
        address: h.get("address"),
        email: h.get("email"),
        void: status == "void",
        amount: fmt_money(h.get("amount"), dp),
        unapplied: (!unapplied.is_zero() && status == "released").then(|| fmt_money(unapplied, dp)),
        lines,
    })
}

/// A remittance advice for a payment to a vendor, or a receipt for one from a customer.
pub async fn payment_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    let p = payment_sheet(c, id).await?;
    let doc = if p.ar { "receipt" } else { "remittance" };
    if let Some(l) = crate::doc_layouts::saved(c, doc).await? {
        return crate::doc_layouts::render(c, tenant, doc, Of::Record(id), &l).await;
    }
    let brand = branding(c, tenant).await?;
    let mut s = Sheet::new(brand, p.title(), &p.number);
    let mut facts = vec![("Date".to_string(), fmt_date(p.date))];
    if !p.reference.is_empty() {
        facts.push(("Reference".to_string(), p.reference.clone()));
    }
    facts.push(("Currency".to_string(), p.currency.clone()));
    s.parties(if p.ar { "Received from" } else { "Paid to" }, &p.party, p.address.as_deref(), &facts);
    if p.void {
        s.paragraph(None, p.notice());
    }
    let cols = [
        Col { label: "Invoice", x: LEFT, width: 95.0, right: false },
        Col { label: if p.ar { "Your reference" } else { "Your invoice" }, x: 140.0, width: 105.0, right: false },
        Col { label: "Date", x: 250.0, width: 65.0, right: false },
        Col { label: "Invoice total", x: 320.0, width: 80.0, right: true },
        Col { label: "Discount", x: 405.0, width: 65.0, right: true },
        Col { label: "Paid", x: 475.0, width: 80.0, right: true },
    ];
    s.table_head(&cols);
    for l in &p.lines {
        s.row(&cols, l, false);
    }
    let rows: Vec<(String, String)> = p.unapplied.iter().map(|u| ("Not yet set against an invoice".to_string(), u.clone())).collect();
    s.totals(&rows, (format!("{} {}", if p.ar { "Received" } else { "Paid" }, p.currency), p.amount.clone()));
    Ok((format!("{}.pdf", p.number), s.done()))
}

/// Sends whoever was paid their remittance advice, or whoever paid their receipt, with the PDF attached.
pub async fn email_payment(ctx: &Ctx, st: &AppState, r: &crate::meta::Res, id: Uuid, p: &Value) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    crud::read_row(&mut tx, r, id).await?;
    let sheet = payment_sheet(&mut tx, id).await?;
    let to = p.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).or(sheet.email.clone());
    let Some(to) = to else { return rule(format!("This {} has no email address. Enter one to send to.", if sheet.ar { "customer" } else { "vendor" })) };
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let (file, pdf) = payment_pdf(&mut tx, ctx.tenant_id, id).await?;
    let (subject, body) = if sheet.ar {
        (format!("Receipt {} from {company}", sheet.number), format!("Thank you for your payment of {} {} on {}. Your receipt is attached.", sheet.amount, sheet.currency, fmt_date(sheet.date)))
    } else {
        (format!("Remittance advice {} from {company}", sheet.number), format!("{company} paid you {} {} on {}. The remittance advice attached shows which invoices it covers.", sheet.amount, sheet.currency, fmt_date(sheet.date)))
    };
    let details = json!({"number": sheet.number, "company": company, "amount": sheet.amount, "currency": sheet.currency});
    let (subject, body, task) = crate::emailing::wording(&mut tx, r.name, id, subject, body, &details).await?;
    gl::audit(&mut tx, ctx, r.name, Some(id), "email", None, Some(&json!({"to": to}))).await?;
    tx.commit().await?;
    crate::mailbox::send(st, ctx.tenant_id, &task, &to, &subject, body, Some((file, pdf))).await.map_err(|e| {
        tracing::error!("payment email failed: {e:#}");
        AppError::Rule(crate::mailbox::refusal(&e))
    })?;
    Ok(Json(json!({"message": format!("Sent to {to}.")})))
}

/// A receipt to every customer whose payment is dated that day. Those with no email address are named.
pub async fn email_receipts(ctx: &Ctx, st: &AppState, date: NaiveDate) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let paid: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "select p.id, b.name, nullif(trim(b.email), '') from payments p join business_accounts b on b.id = p.party_id where p.side = 'ar' and p.status = 'released' and p.date = $1 order by b.name, p.number",
    )
    .bind(date)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if paid.is_empty() {
        return rule(format!("No customer payments are dated {}.", fmt_date(date)));
    }
    send_each(ctx, st, crud::res("ar_payments")?, paid, "receipt", "receipts").await
}

/// Each goes on its own, so one bad address does not stop the rest.
async fn send_each(ctx: &Ctx, st: &AppState, r: &crate::meta::Res, paid: Vec<(Uuid, String, Option<String>)>, one: &str, many: &str) -> Result<Json<Value>> {
    let (mut sent, mut without, mut failed) = (0, vec![], vec![]);
    for (id, name, email) in paid {
        if email.is_none() {
            if !without.contains(&name) {
                without.push(name);
            }
            continue;
        }
        match email_payment(ctx, st, r, id, &Value::Null).await {
            Ok(_) => sent += 1,
            Err(AppError::Rule(why)) => failed.push(format!("{name} ({why})")),
            Err(e) => return Err(e),
        }
    }
    let mut message = format!("Sent {sent} {}.", if sent == 1 { one } else { many });
    if !without.is_empty() {
        message.push_str(&format!(" No email address for: {}.", without.join(", ")));
    }
    if !failed.is_empty() {
        message.push_str(&format!(" Could not send to: {}.", failed.join("; ")));
    }
    Ok(Json(json!({"message": message})))
}

/// Every vendor paid in a run is sent their remittance advice. Those with no email address are named, not skipped in silence.
pub async fn email_run_remittances(ctx: &Ctx, st: &AppState, run: Uuid) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let payments = crud::res("ap_payments")?;
    ctx.need_res(payments, "read")?;
    let mut tx = ctx.begin(st).await?;
    let paid: Vec<(Uuid, String, Option<String>, String)> = sqlx::query_as(
        "select distinct p.id, b.name, nullif(trim(b.email), ''), p.number from payment_run_lines l join payments p on p.id = l.payment_id join business_accounts b on b.id = p.party_id
         where l.run_id = $1 and p.status = 'released' order by b.name, p.number",
    )
    .bind(run)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if paid.is_empty() {
        return rule("This run has no payments to tell anyone about.");
    }
    send_each(ctx, st, payments, paid.into_iter().map(|(id, name, email, _)| (id, name, email)).collect(), "remittance advice", "remittance advices").await
}

pub const REMINDER_SUBJECT: &str = "Overdue account";
pub const REMINDER_BODY: &str = "These invoices are overdue. Please pay them now.";
/// The invoices a reminder lists: what a customer ($1) owed and was late with on the letter's date ($2).
pub const REMINDER_INVOICES: &str = "select number, date, due_date, currency, open_balance, ks_dp(currency) as dp from invoices where side = 'ar' and party_id = $1 and status = 'released' and doc_type = 'invoice' and open_balance > 0 and due_date < $2 order by due_date";

/// A letter about overdue invoices, using the words set for its level.
pub async fn dunning_pdf(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<(String, String, String, Vec<u8>)> {
    let l = sqlx::query(
        "select d.number, d.level, d.date, d.party_id, b.name, b.address, b.email, v.subject, v.body from dunning_letters d join business_accounts b on b.id = d.party_id
         left join dunning_levels v on v.level = d.level where d.id = $1",
    )
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    let date: NaiveDate = l.get("date");
    let party: Uuid = l.get("party_id");
    let brand = branding(c, ctx.tenant_id).await?;
    let bank = brand.bank_details.clone();
    let number: String = l.get("number");
    let subject = l.get::<Option<String>, _>("subject").unwrap_or_else(|| REMINDER_SUBJECT.into());
    let body = l.get::<Option<String>, _>("body").unwrap_or_else(|| REMINDER_BODY.into());
    if let Some(own) = crate::doc_layouts::saved(c, "reminder_letter").await? {
        let (file, bytes) = crate::doc_layouts::render(c, ctx.tenant_id, "reminder_letter", Of::Record(id), &own).await?;
        return Ok((file, subject, body, bytes));
    }
    let name: String = l.get("name");
    let mut s = Sheet::new(brand, "Reminder", &number);
    s.parties("To", &name, l.get::<Option<String>, _>("address").as_deref(), &[("Date".to_string(), fmt_date(date))]);
    s.paragraph(Some(&subject), &body);
    let cols = [
        Col { label: "Invoice", x: LEFT, width: 120.0, right: false },
        Col { label: "Date", x: 165.0, width: 80.0, right: false },
        Col { label: "Was due", x: 250.0, width: 80.0, right: false },
        Col { label: "Days late", x: 335.0, width: 60.0, right: true },
        Col { label: "Owed", x: 400.0, width: 155.0, right: true },
    ];
    s.table_head(&cols);
    let rows = sqlx::query(REMINDER_INVOICES).bind(party).bind(date).fetch_all(&mut *c).await?;
    for r in &rows {
        let due: NaiveDate = r.get("due_date");
        let dp = r.get::<i32, _>("dp") as u32;
        s.row(&cols, &[r.get("number"), fmt_date(r.get("date")), fmt_date(due), (date - due).num_days().to_string(), format!("{} {}", fmt_money(r.get("open_balance"), dp), r.get::<String, _>("currency"))], false);
    }
    s.y += 10.0;
    if let Some(b) = bank {
        s.paragraph(Some("How to pay"), &b);
    }
    Ok((format!("{number}.pdf"), subject, body, s.done()))
}

/// One page for each person paid in a run.
async fn payslips_pdf(c: &mut PgConnection, ctx: &Ctx, run: Uuid) -> Result<(String, Vec<u8>)> {
    let r = sqlx::query("select number, pay_date, period_no, status from pay_runs where id = $1").bind(run).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") == "draft" {
        return rule("Release the pay run first.");
    }
    if let Some(l) = crate::doc_layouts::saved(c, "payslip").await? {
        return crate::doc_layouts::render(c, ctx.tenant_id, "payslip", Of::Record(run), &l).await;
    }
    let brand = branding(c, ctx.tenant_id).await?;
    let number: String = r.get("number");
    let dp = ctx.base_dp;
    let lines = sqlx::query("select l.id, l.gross, l.net, l.overtime_pay, l.holiday_pay, l.after_leaving, e.code, e.name, e.tax_code, e.tax_reference, e.address from pay_run_lines l join employees e on e.id = l.employee_id where l.run_id = $1 order by e.code").bind(run).fetch_all(&mut *c).await?;
    let mut s = Sheet::new(brand, "Payslip", &number);
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            s.page_break();
        }
        let mut facts = vec![("Pay date".to_string(), fmt_date(r.get("pay_date"))), ("Period".to_string(), r.get::<i32, _>("period_no").to_string())];
        if let Some(t) = slip_tax_code(l) {
            facts.push(("Tax code".to_string(), t));
        }
        if let Some(t) = l.get::<Option<String>, _>("tax_reference") {
            facts.push(("NI number".to_string(), t));
        }
        s.parties("Employee", &l.get::<String, _>("name"), l.get::<Option<String>, _>("address").as_deref(), &facts);
        let cols = [Col { label: "Item", x: LEFT, width: 380.0, right: false }, Col { label: "Amount", x: 430.0, width: 125.0, right: true }];
        s.table_head(&cols);
        for (key, label) in [("overtime_pay", "Of which overtime"), ("holiday_pay", "Of which holiday pay")] {
            let amount: Decimal = l.get(key);
            if !amount.is_zero() {
                s.row(&cols, &[label.to_string(), fmt_money(amount, dp)], false);
            }
        }
        s.row(&cols, &["Gross pay".to_string(), fmt_money(l.get("gross"), dp)], false);
        let parts = sqlx::query("select p.name, p.paid_by, a.amount from pay_run_amounts a join payroll_rates p on p.id = a.rate_id where a.line_id = $1 order by p.paid_by desc, p.code").bind(l.get::<Uuid, _>("id")).fetch_all(&mut *c).await?;
        for p in parts.iter().filter(|p| p.get::<String, _>("paid_by") == "employee") {
            s.row(&cols, &[p.get("name"), fmt_money(-p.get::<Decimal, _>("amount"), dp)], false);
        }
        s.totals(&[], ("Net pay".to_string(), fmt_money(l.get("net"), dp)));
        for p in parts.iter().filter(|p| p.get::<String, _>("paid_by") == "employer") {
            s.row(&cols, &[format!("Paid by employer: {}", p.get::<String, _>("name")), fmt_money(p.get("amount"), dp)], false);
        }
    }
    Ok((format!("payslips-{number}.pdf"), s.done()))
}

/// Everything the print queue can print, for a job that names it.
pub async fn print_document(c: &mut PgConnection, tenant: Uuid, document: &str, id: Uuid) -> Result<(String, Vec<u8>)> {
    match document {
        "pick_list" => pick_list_pdf(c, tenant, id).await,
        "sales_order" => order_pdf(c, tenant, id, true).await,
        "shipment" => shipment_pdf(c, tenant, id).await,
        "pick_wave" => wave_pdf(c, tenant, id).await,
        "ar_invoice" => invoice_pdf(c, tenant, id).await,
        _ => rule("This can't be printed."),
    }
}

/// What is still to go out on an order, in walking order round the warehouse. Kits show as what is picked.
async fn pick_list_pdf(c: &mut PgConnection, tenant: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
    let h = sqlx::query("select o.number, o.date, o.warehouse_id, o.reference, b.name as customer, w.name as warehouse from sales_orders o join business_accounts b on b.id = o.party_id left join warehouses w on w.id = o.warehouse_id where o.id = $1").bind(id).fetch_one(&mut *c).await?;
    let brand = branding(c, tenant).await?;
    let number: String = h.get("number");
    let mut s = Sheet::new(brand, "Pick list", &number);
    let mut facts = vec![("Date".to_string(), fmt_date(h.get("date"))), ("Customer".to_string(), h.get::<String, _>("customer"))];
    if let Some(r) = h.get::<Option<String>, _>("reference") {
        facts.push(("Reference".to_string(), r));
    }
    s.parties("Pick from", &h.get::<Option<String>, _>("warehouse").unwrap_or_else(|| "Any warehouse".to_string()), None, &facts);
    let cols = [
        Col { label: "Bin", x: LEFT, width: 90.0, right: false },
        Col { label: "SKU", x: 135.0, width: 100.0, right: false },
        Col { label: "Item", x: 240.0, width: 235.0, right: false },
        Col { label: "Quantity", x: 480.0, width: 75.0, right: true },
    ];
    s.table_head(&cols);
    let rows = sqlx::query(
        "with wanted as (
           select coalesce(k.component_id, l.item_id) as item, (l.qty - l.shipped_qty) * l.uom_factor * coalesce(k.qty, 1) as qty
           from sales_order_lines l join items t on t.id = l.item_id left join kit_components k on k.kit_id = l.item_id
           where l.order_id = $1 and l.qty > l.shipped_qty and t.type in ('stock','kit') and not l.drop_ship)
         select coalesce((select x.bin from stock_locations x where x.item_id = w.item and x.warehouse_id = $2 and x.qty > 0 and x.bin <> '' order by x.expires_on nulls last, x.bin limit 1), '') as bin,
                i.sku, i.name, sum(w.qty) as qty
         from wanted w join items i on i.id = w.item group by w.item, i.sku, i.name order by 1, i.sku",
    )
    .bind(id)
    .bind(h.get::<Option<Uuid>, _>("warehouse_id"))
    .fetch_all(&mut *c)
    .await?;
    for r in &rows {
        s.row(&cols, &[r.get::<String, _>("bin"), r.get::<String, _>("sku"), r.get::<String, _>("name"), r.get::<Decimal, _>("qty").normalize().to_string()], false);
    }
    Ok((format!("pick-list-{number}.pdf"), s.done()))
}

/// The PDF for a record, if that kind of record has one.
pub async fn pdf_for(c: &mut PgConnection, ctx: &Ctx, res: &str, id: Uuid) -> Result<Option<(String, Vec<u8>)>> {
    Ok(match res {
        "ar_invoices" => Some(invoice_pdf(c, ctx.tenant_id, id).await?),
        "sales_orders" | "sales_quotes" => Some(order_pdf(c, ctx.tenant_id, id, true).await?),
        "purchase_orders" => Some(order_pdf(c, ctx.tenant_id, id, false).await?),
        "shipments" => Some(shipment_pdf(c, ctx.tenant_id, id).await?),
        "ar_payments" | "ap_payments" => Some(payment_pdf(c, ctx.tenant_id, id).await?),
        _ => None,
    })
}

fn pdf_response(name: &str, body: Vec<u8>) -> Response {
    let safe: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect();
    ([(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, format!("inline; filename=\"{safe}\""))], body).into_response()
}

pub async fn document(ctx: Ctx, State(st): State<AppState>, Path((res, id)): Path<(String, Uuid)>) -> Result<Response> {
    let r = crud::res(&res)?;
    ctx.need_res(r, "read")?;
    let mut tx = ctx.begin(&st).await?;
    crud::read_row(&mut tx, r, id).await?;
    let (name, body) = match res.as_str() {
        "ar_invoices" | "ap_bills" => invoice_pdf(&mut tx, ctx.tenant_id, id).await?,
        "sales_orders" | "sales_quotes" => order_pdf(&mut tx, ctx.tenant_id, id, true).await?,
        "purchase_orders" => order_pdf(&mut tx, ctx.tenant_id, id, false).await?,
        "shipments" => shipment_pdf(&mut tx, ctx.tenant_id, id).await?,
        "ar_payments" | "ap_payments" => payment_pdf(&mut tx, ctx.tenant_id, id).await?,
        "pick_waves" => wave_pdf(&mut tx, ctx.tenant_id, id).await?,
        "pension_letters" => pension_letter_pdf(&mut tx, ctx.tenant_id, id).await?,
        "pay_runs" => payslips_pdf(&mut tx, &ctx, id).await?,
        "print_jobs" => {
            let job = sqlx::query("select document, record_id from print_jobs where id = $1").bind(id).fetch_one(&mut *tx).await?;
            print_document(&mut tx, ctx.tenant_id, &job.get::<String, _>("document"), job.get("record_id")).await?
        }
        "dunning_letters" => {
            let (n, _, _, b) = dunning_pdf(&mut tx, &ctx, id).await?;
            (n, b)
        }
        _ => return Err(AppError::NotFound),
    };
    tx.commit().await?;
    Ok(pdf_response(&name, body))
}

fn range(q: &HashMap<String, String>) -> (NaiveDate, NaiveDate) {
    let today = chrono::Local::now().date_naive();
    let read = |k: &str| q.get(k).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
    (read("from").unwrap_or(today - chrono::Duration::days(90)), read("to").unwrap_or(today))
}

/// The statement a subcontractor is owed for a tax month: blank dates mean the last month to have ended.
pub async fn cis_statement(ctx: Ctx, State(st): State<AppState>, Path(party): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    use chrono::Datelike;
    ctx.need("ap.read")?;
    let today = chrono::Local::now().date_naive();
    let on_sixth = |d: NaiveDate| NaiveDate::from_ymd_opt(d.year(), d.month(), 6).expect("valid");
    let this_start = if today.day() >= 6 { on_sixth(today) } else { on_sixth(today - chrono::Months::new(1)) };
    let read = |k: &str| q.get(k).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
    let from = read("from").unwrap_or(this_start - chrono::Months::new(1));
    let to = read("to").unwrap_or(this_start - chrono::Duration::days(1));
    let mut tx = ctx.begin(&st).await?;
    let p = sqlx::query("select name, address, cis_utr, cis_verification, cis_status from business_accounts where id = $1 and is_vendor").bind(party).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if p.get::<Option<String>, _>("cis_status").is_none() {
        return rule("This vendor is not a CIS subcontractor.");
    }
    let rows = crate::reports::cis_rows(&mut tx, from, to, Some(party)).await?;
    let row = rows.first().cloned().unwrap_or(serde_json::Value::Null);
    let brand = branding(&mut tx, ctx.tenant_id).await?;
    let reference: Option<String> = sqlx::query_scalar("select paye_reference from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let name = p.get::<String, _>("name");
    let mut s = Sheet::new(brand, "CIS payment and deduction statement", &format!("Month to {}", fmt_date(to)));
    let mut facts = vec![("Tax month ended".to_string(), fmt_date(to))];
    if let Some(r) = reference {
        facts.push(("Employer tax reference".to_string(), r));
    }
    facts.push(("Your tax reference".to_string(), p.get::<Option<String>, _>("cis_utr").unwrap_or_default()));
    if let Some(v) = p.get::<Option<String>, _>("cis_verification").filter(|_| p.get::<Option<String>, _>("cis_status").as_deref() == Some("higher")) {
        facts.push(("Verification number".to_string(), v));
    }
    s.parties("Subcontractor", &name, p.get::<Option<String>, _>("address").as_deref(), &facts);
    let money = |k: &str| row[k].to_string().trim_matches('"').parse::<Decimal>().map(|d| fmt_money(d, 2)).unwrap_or_else(|_| "0.00".to_string());
    s.totals(&[("Gross amount paid, without VAT".to_string(), money("gross")), ("Less cost of materials".to_string(), money("materials"))], ("Amount deducted".to_string(), money("deducted")));
    Ok(pdf_response(&format!("cis-{}.pdf", to), s.done()))
}

pub async fn statement(ctx: Ctx, State(st): State<AppState>, Path(party): Path<Uuid>, Query(q): Query<HashMap<String, String>>) -> Result<Response> {
    ctx.need("ar.read")?;
    let (from, to) = range(&q);
    let mut tx = ctx.begin(&st).await?;
    let (name, body) = statement_pdf(&mut tx, &ctx, party, from, to).await?;
    tx.commit().await?;
    Ok(pdf_response(&name, body))
}

/// A customer's own copy of their own invoice.
pub async fn portal_invoice(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Response> {
    let party = ctx.party_id.filter(|_| ctx.can("portal.read")).ok_or_else(|| AppError::Forbidden("This sign-in is not linked to a customer.".into()))?;
    let mut tx = ctx.begin(&st).await?;
    let mine: bool = sqlx::query_scalar("select exists(select 1 from invoices where id = $1 and party_id = $2 and side = 'ar' and status = 'released')").bind(id).bind(party).fetch_one(&mut *tx).await?;
    if !mine {
        return Err(AppError::NotFound);
    }
    let (name, body) = invoice_pdf(&mut tx, ctx.tenant_id, id).await?;
    tx.commit().await?;
    Ok(pdf_response(&name, body))
}

#[derive(Deserialize)]
pub struct BrandingBody {
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub tax_number: Option<String>,
    pub bank_details: Option<String>,
    pub footer: Option<String>,
}

pub async fn get_branding(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let b = branding(&mut tx, ctx.tenant_id).await?;
    tx.commit().await?;
    Ok(Json(json!({"address": b.address, "phone": b.phone, "email": b.email, "tax_number": b.tax_number, "bank_details": b.bank_details, "footer": b.footer, "has_logo": b.logo.is_some()})))
}

pub async fn put_branding(ctx: Ctx, State(st): State<AppState>, Json(b): Json<BrandingBody>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set doc_address = $2, doc_phone = $3, doc_email = $4, doc_tax_number = $5, doc_bank_details = $6, doc_footer = $7 where id = $1")
        .bind(ctx.tenant_id)
        .bind(b.address)
        .bind(b.phone)
        .bind(b.email)
        .bind(b.tax_number)
        .bind(b.bank_details)
        .bind(b.footer)
        .execute(&mut *tx)
        .await?;
    gl::audit(&mut tx, &ctx, "tenants", Some(ctx.tenant_id), "branding", None, None).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// A JPEG logo up to a megabyte. An empty upload removes it.
pub async fn put_logo(ctx: Ctx, State(st): State<AppState>, body: Bytes) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    if body.len() > 1024 * 1024 {
        return rule("A logo can be up to 1 MB.");
    }
    if !body.is_empty() && read_jpeg(&body).is_none() {
        return rule("A logo must be a JPEG file.");
    }
    let mut tx = ctx.begin(&st).await?;
    let v: Option<&[u8]> = if body.is_empty() { None } else { Some(body.as_ref()) };
    sqlx::query("update tenants set logo_jpeg = $2 where id = $1").bind(ctx.tenant_id).bind(v).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}

/// Sends a customer their statement, with the PDF attached.
pub async fn email_statement(ctx: &Ctx, st: &AppState, party: Uuid, p: &Value) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let to = p.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let email: Option<String> = sqlx::query_scalar("select email from business_accounts where id = $1").bind(party).fetch_one(&mut *tx).await?;
    let Some(to) = to.or(email) else { return rule("This customer has no email address. Enter one to send to.") };
    let today = chrono::Local::now().date_naive();
    let from = p.get("from").and_then(Value::as_str).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()).unwrap_or(today - chrono::Duration::days(90));
    let (name, pdf) = statement_pdf(&mut tx, ctx, party, from, today).await?;
    let company: String = sqlx::query_scalar("select name from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    gl::audit(&mut tx, ctx, "customers", Some(party), "email statement", None, Some(&json!({"to": to}))).await?;
    let (subject, body, task) = crate::emailing::wording(&mut tx, "customers", party, format!("Statement from {company}"), format!("Your statement from {company} is attached."), &json!({"company": company})).await?;
    tx.commit().await?;
    crate::mailbox::send(st, ctx.tenant_id, &task, &to, &subject, body, Some((name, pdf))).await.map_err(|e| {
        tracing::error!("statement email failed: {e:#}");
        AppError::Rule(crate::mailbox::refusal(&e))
    })?;
    Ok(Json(json!({"message": format!("Statement sent to {to}.")})))
}

/// Writes a letter for each customer with overdue invoices, at the level the oldest has reached.
/// Skips anyone already sent this level or higher in the last week.
pub async fn dunning_run(c: &mut PgConnection, date: NaiveDate) -> Result<String> {
    let levels = sqlx::query("select level, days_overdue from dunning_levels order by days_overdue desc").fetch_all(&mut *c).await?;
    if levels.is_empty() {
        return rule("Set up reminder levels first.");
    }
    let overdue = sqlx::query(
        "select party_id, min(due_date) as oldest, sum(open_base) as total from invoices
         where side = 'ar' and status = 'released' and doc_type = 'invoice' and open_balance > 0 and due_date < $1 group by party_id",
    )
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    let mut made = 0;
    for o in &overdue {
        let days = (date - o.get::<NaiveDate, _>("oldest")).num_days() as i32;
        let Some(level) = levels.iter().find(|l| l.get::<i32, _>("days_overdue") <= days).map(|l| l.get::<i32, _>("level")) else { continue };
        let party: Uuid = o.get("party_id");
        let recent: bool = sqlx::query_scalar("select exists(select 1 from dunning_letters where party_id = $1 and level >= $2 and date > $3 - 7)").bind(party).bind(level).bind(date).fetch_one(&mut *c).await?;
        if recent {
            continue;
        }
        let number = gl::next_number(c, "dunning", "REM-").await?;
        sqlx::query("insert into dunning_letters (number, party_id, level, date, total_overdue) values ($1,$2,$3,$4,$5)").bind(number).bind(party).bind(level).bind(date).bind(o.get::<Decimal, _>("total")).execute(&mut *c).await?;
        made += 1;
    }
    Ok(format!("Wrote {made} reminder letters."))
}

/// Emails a letter with its PDF, using the words set for its level.
pub async fn email_letter(ctx: &Ctx, st: &AppState, id: Uuid) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let mut tx = ctx.begin(st).await?;
    let email: Option<String> = sqlx::query_scalar("select b.email from dunning_letters d join business_accounts b on b.id = d.party_id where d.id = $1").bind(id).fetch_one(&mut *tx).await?;
    let Some(to) = email else { return rule("This customer has no email address.") };
    let (name, subject, body, pdf) = dunning_pdf(&mut tx, ctx, id).await?;
    tx.commit().await?;
    crate::mailbox::send(st, ctx.tenant_id, "reminders", &to, &subject, body, Some((name, pdf))).await.map_err(|e| {
        tracing::error!("reminder email failed: {e:#}");
        AppError::Rule(crate::mailbox::refusal(&e))
    })?;
    let mut tx = ctx.begin(st).await?;
    sqlx::query("update dunning_letters set emailed_to = $2, emailed_at = now(), version = version + 1 where id = $1").bind(id).bind(&to).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"message": format!("Sent to {to}.")})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn money_prints_by_currency() {
        let d = |s| Decimal::from_str(s).unwrap();
        assert_eq!(fmt_money(d("1234567.5"), 2), "1,234,567.50");
        assert_eq!(fmt_money(d("-1000"), 2), "-1,000.00");
        assert_eq!(fmt_money(d("999"), 0), "999");
        assert_eq!(fmt_money(d("1000"), 0), "1,000");
        assert_eq!(fmt_money(d("1.2345"), 3), "1.235");
        assert_eq!(fmt_money(d("0"), 2), "0.00");
        assert_eq!(fmt_money(d("-0.004"), 2), "0.00", "nothing, not minus nothing");
    }

}
