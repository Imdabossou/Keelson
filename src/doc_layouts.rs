//! A company's own page for the documents it sends: invoices and credit notes, quotations, order confirmations and
//! purchase orders. The page is laid out in the browser with the same bands and boxes as a report's, and drawn by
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
];

/// What each line of a document can show, as (key, label, whether it is a figure).
fn line_fields(doc: &str) -> Vec<(&'static str, &'static str, bool)> {
    let mut v = vec![("description", "Description", false), ("qty", "Quantity", true), ("unit_price", "Unit price", true)];
    if doc == "ar_invoice" {
        v.push(("vat_rate", "VAT rate", true));
    }
    v.extend([("vat", "VAT", true), ("amount", "Amount", true)]);
    v
}

/// What a document can show about itself and the company sending it, as (key, label).
fn doc_fields(doc: &str) -> Vec<(&'static str, &'static str)> {
    let party = if doc == "purchase_order" { "Vendor" } else { "Customer" };
    let mut v = vec![("doc.title", "What the document is"), ("doc.number", "Number"), ("doc.date", "Date")];
    match doc {
        "ar_invoice" => v.extend([("doc.due_date", "Due date"), ("doc.still_to_pay", "Still to pay, when part is paid")]),
        "sales_quote" => v.push(("doc.valid_until", "Valid until")),
        _ => {}
    }
    v.extend([
        ("doc.reference", "Reference"), ("doc.currency", "Currency"), ("doc.party", party), ("doc.address", if doc == "purchase_order" { "Vendor's address" } else { "Customer's address" }),
        ("doc.subtotal", "Subtotal"), ("doc.tax_total", "VAT total"), ("doc.total", "Total"), ("doc.notes", "Notes"), ("doc.notice", "Draft or pro forma notice"),
        ("co.name", "Company name"), ("co.address", "Company address"), ("co.phone", "Company phone"), ("co.email", "Company email"), ("co.tax_number", "VAT number"),
        ("co.bank_details", "How to pay"), ("co.footer", "Company footer"),
    ]);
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
async fn data(c: &mut PgConnection, tenant: Uuid, doc: &str, id: Uuid, pro_forma: bool) -> Result<Data> {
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
        notice = if pro_forma { "This is not a tax invoice and is not a demand for payment. The amounts may change until the invoice is issued." } else if draft { "DRAFT: this document has not been issued." } else { "" }.to_string();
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
        put("co.bank_details", if credit { String::new() } else { brand.bank_details.clone().unwrap_or_default() });
        let lines = sqlx::query("select coalesce(l.description, i.name, '') || case when coalesce(l.discount_percent, 0) > 0 then ' (less ' || trim_scale(l.discount_percent) || '%)' else '' end as description, l.qty, l.uom, coalesce(l.unit_price, 0) as price, l.tax_amount, l.amount, t.rate as vat_rate from invoice_lines l left join items i on i.id = l.item_id left join tax_codes t on t.id = l.tax_code_id where l.invoice_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
        rows = lines
            .iter()
            .map(|l| {
                json!({"c0": l.get::<String, _>("description"), "c1": qty_with_unit(l.get("qty"), l.get("uom")), "c2": l.get::<Decimal, _>("price").normalize().to_string(),
                    "c3": l.get::<Option<Decimal>, _>("vat_rate").map(|r| format!("{}%", r.normalize())).unwrap_or_default(), "c4": fmt_money(l.get("tax_amount"), dp), "c5": fmt_money(l.get("amount"), dp)})
            })
            .collect();
    } else {
        let sales = doc != "purchase_order";
        let (hdr, lines_table) = if sales { ("sales_orders", "sales_order_lines") } else { ("purchase_orders", "purchase_order_lines") };
        let (kind, valid) = if sales { ("o.order_type", "o.valid_until") } else { ("'order'", "null::date") };
        let h = sqlx::query(AssertSqlSafe(format!(
            "select o.number, o.date, o.currency, o.reference, o.notes, o.subtotal, o.tax_total, o.total, {kind} as kind, {valid} as valid_until, b.name as party, b.address, ks_dp(o.currency) as dp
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
        let their_code = if sales { "''" } else { "coalesce((select ' (' || v.vendor_sku || ')' from vendor_items v where v.item_id = l.item_id and v.party_id = (select party_id from purchase_orders where id = l.order_id) and v.vendor_sku is not null limit 1), '')" };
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
    Ok(Data { title, number, notice, extras, rows })
}

/// One document on a laid-out page. Gives the file's name and the file.
pub async fn render(c: &mut PgConnection, tenant: Uuid, doc: &str, id: Uuid, l: &Layout, pro_forma: bool) -> Result<(String, Vec<u8>)> {
    let placed = checked(doc, l)?;
    let d = data(c, tenant, doc, id, pro_forma).await?;
    // Every figure is already written as it prints, in the document's own currency, so the page adds nothing up.
    let columns: Vec<(String, String, String)> = line_fields(doc).iter().enumerate().map(|(i, f)| (format!("c{i}"), f.1.to_string(), "text".to_string())).collect();
    let brand = branding(c, tenant).await?;
    let today = fmt_date(chrono::Local::now().date_naive());
    let src = Source { columns: &columns, rows: &d.rows, group: None, title: &format!("{} {}", d.title, d.number), company: &brand.name, date: &today, extras: &d.extras, notice: &d.notice };
    Ok((format!("{}.pdf", d.number), crate::layout::to_pdf(&placed, &src, brand.logo.as_deref().and_then(crate::pdf::read_jpeg))))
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
        _ => "select id from purchase_orders order by date desc, number desc limit 1",
    };
    let Some(id) = sqlx::query_scalar::<_, Uuid>(newest).fetch_optional(&mut *tx).await? else {
        return rule(format!("There is nothing under {title} to show the page with yet. Make one, then preview."));
    };
    let (_, bytes) = render(&mut tx, ctx.tenant_id, key, id, &b.layout, false).await?;
    tx.commit().await?;
    Ok(axum::response::IntoResponse::into_response(([(axum::http::header::CONTENT_TYPE, "application/pdf".to_string()), (axum::http::header::CONTENT_DISPOSITION, "inline; filename=\"preview.pdf\"".to_string())], bytes)))
}
