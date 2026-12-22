//! EDI with trading partners: ANSI X12 and UN/EDIFACT. Orders come in and become sales orders; invoices and despatch
//! advices go out as files. `edi_transport` moves them; a partner set to `manual` gets files by download.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Row};
use std::str::FromStr;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub struct OrderLine {
    pub sku: String,
    pub qty: Decimal,
    pub price: Option<Decimal>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub partner: String,
    pub receiver: String,
    pub po_number: String,
    pub control: String,
    pub lines: Vec<OrderLine>,
}

type Segs = Vec<Vec<String>>;

/// Splits X12 using the separators the file itself declares, in the fixed-width ISA segment.
fn x12_segments(text: &str) -> std::result::Result<Segs, String> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if !t.starts_with("ISA") || t.len() < 106 {
        return Err("This does not start with a complete X12 ISA segment.".into());
    }
    let b = t.as_bytes();
    let (el, term) = (b[3] as char, b[105] as char);
    Ok(t.split(term).map(|s| s.trim_matches(['\r', '\n', ' ']).split(el).map(|x| x.trim().to_string()).collect::<Vec<_>>()).filter(|s: &Vec<String>| !s[0].is_empty()).collect())
}

/// Every purchase order (850) in an X12 interchange.
pub fn parse_x12(text: &str) -> std::result::Result<Vec<Order>, String> {
    let segs = x12_segments(text)?;
    let isa = &segs[0];
    let (partner, receiver) = (isa.get(6).cloned().unwrap_or_default(), isa.get(8).cloned().unwrap_or_default());
    let mut out = vec![];
    let mut cur: Option<Order> = None;
    for s in &segs {
        match s[0].as_str() {
            "ST" => {
                if s.get(1).map(String::as_str) != Some("850") {
                    return Err(format!("This handles purchase orders (850), not {}.", s.get(1).map(String::as_str).unwrap_or("?")));
                }
                cur = Some(Order { partner: partner.clone(), receiver: receiver.clone(), po_number: String::new(), control: s.get(2).cloned().unwrap_or_default(), lines: vec![] });
            }
            "BEG" => {
                if let Some(o) = cur.as_mut() {
                    o.po_number = s.get(3).cloned().unwrap_or_default();
                }
            }
            "PO1" => {
                let o = cur.as_mut().ok_or("A PO1 line came before its ST segment.")?;
                let n = o.lines.len() + 1;
                let qty = s.get(2).and_then(|q| Decimal::from_str(q).ok()).ok_or(format!("Line {n}: no readable quantity."))?;
                let price = s.get(4).filter(|p| !p.is_empty()).and_then(|p| Decimal::from_str(p).ok());
                // Qualifier and id pairs from PO106 on. Our own part number is preferred, as it is what we can look up.
                let mut pairs = vec![];
                let mut i = 6;
                while i + 1 < s.len() {
                    pairs.push((s[i].as_str(), s[i + 1].as_str()));
                    i += 2;
                }
                let sku = ["VP", "VN", "SK", "BP", "IN", "UP"].iter().find_map(|q| pairs.iter().find(|(a, b)| a == q && !b.is_empty()).map(|x| x.1.to_string())).ok_or(format!("Line {n}: no part number."))?;
                o.lines.push(OrderLine { sku, qty, price });
            }
            "SE" => {
                if let Some(o) = cur.take() {
                    if o.po_number.is_empty() {
                        return Err("A purchase order has no number in its BEG segment.".into());
                    }
                    if o.lines.is_empty() {
                        return Err(format!("Purchase order {} has no lines.", o.po_number));
                    }
                    out.push(o);
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err("No purchase orders found.".into());
    }
    Ok(out)
}

/// Splits EDIFACT, honouring the release character and a UNA segment if there is one.
fn edifact_segments(text: &str) -> Segs {
    let mut t = text.trim_start_matches('\u{feff}').trim_start();
    let (mut comp, mut el, mut rel, mut term) = (':', '+', '?', '\'');
    if let Some(rest) = t.strip_prefix("UNA") {
        let c: Vec<char> = rest.chars().take(6).collect();
        if c.len() == 6 {
            (comp, el, rel, term) = (c[0], c[1], c[3], c[5]);
            t = &rest[c.iter().map(|x| x.len_utf8()).sum::<usize>()..];
        }
    }
    let mut segs: Segs = vec![];
    let mut seg: Vec<String> = vec![];
    let mut cur = String::new();
    let mut chars = t.chars();
    while let Some(ch) = chars.next() {
        if ch == rel {
            if let Some(n) = chars.next() {
                cur.push(n);
            }
        } else if ch == el {
            seg.push(std::mem::take(&mut cur));
        } else if ch == comp {
            cur.push('\u{1f}');
        } else if ch == term {
            seg.push(std::mem::take(&mut cur));
            segs.push(std::mem::take(&mut seg));
        } else if ch != '\r' && ch != '\n' {
            cur.push(ch);
        }
    }
    segs
}

fn comp(v: Option<&String>, i: usize) -> String {
    v.and_then(|s| s.split('\u{1f}').nth(i)).unwrap_or("").to_string()
}

/// Every ORDERS message in an EDIFACT interchange.
pub fn parse_edifact(text: &str) -> std::result::Result<Vec<Order>, String> {
    let segs = edifact_segments(text);
    let unb = segs.iter().find(|s| s[0] == "UNB").ok_or("This has no UNB segment.")?;
    let (partner, receiver) = (comp(unb.get(2), 0), comp(unb.get(3), 0));
    let mut out = vec![];
    let mut cur: Option<Order> = None;
    let mut pending: Option<(String, Decimal, Option<Decimal>)> = None;
    let flush = |o: &mut Order, p: &mut Option<(String, Decimal, Option<Decimal>)>| {
        if let Some((sku, qty, price)) = p.take() {
            o.lines.push(OrderLine { sku, qty, price });
        }
    };
    for s in &segs {
        match s[0].as_str() {
            "UNH" => {
                let kind = comp(s.get(2), 0);
                if kind != "ORDERS" {
                    return Err(format!("This handles ORDERS messages, not {kind}."));
                }
                cur = Some(Order { partner: partner.clone(), receiver: receiver.clone(), po_number: String::new(), control: s.get(1).cloned().unwrap_or_default(), lines: vec![] });
            }
            "BGM" => {
                if let Some(o) = cur.as_mut() {
                    o.po_number = s.get(2).map(|x| comp(Some(x), 0)).unwrap_or_default();
                }
            }
            "LIN" => {
                if let Some(o) = cur.as_mut() {
                    flush(o, &mut pending);
                    pending = Some((comp(s.get(3), 0), Decimal::ZERO, None));
                }
            }
            "PIA" => {
                // Additional product ids. A supplier's article number (SA) is our own code, so it wins.
                if let Some(p) = pending.as_mut() {
                    for el in s.iter().skip(2) {
                        if comp(Some(el), 1) == "SA" || p.0.is_empty() {
                            p.0 = comp(Some(el), 0);
                        }
                    }
                }
            }
            "QTY" => {
                if let Some(p) = pending.as_mut()
                    && comp(s.get(1), 0) == "21"
                {
                    p.1 = Decimal::from_str(&comp(s.get(1), 1)).map_err(|_| "A line has no readable quantity.".to_string())?;
                }
            }
            "PRI" => {
                if let Some(p) = pending.as_mut()
                    && comp(s.get(1), 0) == "AAA"
                {
                    p.2 = Decimal::from_str(&comp(s.get(1), 1)).ok();
                }
            }
            "UNT" => {
                if let Some(mut o) = cur.take() {
                    flush(&mut o, &mut pending);
                    if o.po_number.is_empty() || o.lines.iter().any(|l| l.sku.is_empty() || l.qty <= Decimal::ZERO) || o.lines.is_empty() {
                        return Err("An order is missing its number, or a line's part number or quantity.".into());
                    }
                    out.push(o);
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err("No orders found.".into());
    }
    Ok(out)
}

/// Removes anything that would end an element or segment early, so document text cannot forge structure in a file.
fn x12(v: &str) -> String {
    v.chars().filter(|c| !matches!(c, '*' | '~' | '>' | '\r' | '\n')).collect()
}

fn ef(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars().filter(|c| !matches!(c, '\r' | '\n')) {
        if matches!(c, '?' | '+' | ':' | '\'') {
            out.push('?');
        }
        out.push(c);
    }
    out
}

fn pad(v: &str, n: usize) -> String {
    format!("{:<width$}", x12(v).chars().take(n).collect::<String>(), width = n)
}

fn isa(from: &str, to: &str, ctl: &str, group: &str) -> (String, String) {
    let now = chrono::Utc::now();
    let n = format!("{:0>9}", ctl);
    (
        format!("ISA*00*          *00*          *ZZ*{}*ZZ*{}*{}*{}*U*00401*{n}*0*P*>~", pad(from, 15), pad(to, 15), now.format("%y%m%d"), now.format("%H%M")),
        format!("GS*{group}*{}*{}*{}*{}*{ctl}*X*004010~", x12(from), x12(to), now.format("%Y%m%d"), now.format("%H%M")),
    )
}

fn wrap_x12(from: &str, to: &str, ctl: &str, group: &str, set: &str, body: Vec<String>) -> String {
    let (i, g) = isa(from, to, ctl, group);
    let count = body.len() + 2;
    let n = format!("{:0>9}", ctl);
    format!("{i}\n{g}\nST*{set}*{ctl}~\n{}\nSE*{count}*{ctl}~\nGE*1*{ctl}~\nIEA*1*{n}~\n", body.join("\n"))
}

/// Functional acknowledgement telling the partner their orders were read.
pub fn x12_997(from: &str, to: &str, ctl: &str, of: &str, accepted: bool) -> String {
    let code = if accepted { "A" } else { "R" };
    wrap_x12(from, to, ctl, "FA", "997", vec![format!("AK1*PO*{}~", x12(of)), format!("AK9*{code}*1*1*{}~", if accepted { 1 } else { 0 })])
}

pub struct DocLine {
    pub sku: String,
    pub description: String,
    pub qty: Decimal,
    pub price: Decimal,
    pub amount: Decimal,
}

pub struct Doc {
    pub number: String,
    pub reference: String,
    /// What the reference is: ON an order, IV an invoice, CR anything else of the customer's.
    pub reference_is: &'static str,
    /// A credit note rather than an invoice.
    pub credit: bool,
    pub date: String,
    pub currency: String,
    pub subtotal: Decimal,
    pub tax: Decimal,
    pub total: Decimal,
    pub lines: Vec<DocLine>,
}

/// The price to state for a line: the one on the document, or what a discount left of it, so quantity times price is the amount.
fn net_price(qty: Decimal, price: Decimal, amount: Decimal) -> Decimal {
    if qty.is_zero() || (qty * price - amount).abs() < Decimal::new(1, 2) { price } else { (amount / qty).round_dp(6) }
}

fn cents(d: Decimal) -> String {
    (d * Decimal::ONE_HUNDRED).round().trunc().to_string()
}

pub fn x12_810(from: &str, to: &str, ctl: &str, d: &Doc) -> String {
    let mut b = vec![format!("BIG*{}*{}**{}~", d.date.replace('-', ""), x12(&d.number), x12(&d.reference)), format!("CUR*SE*{}~", x12(&d.currency))];
    for (i, l) in d.lines.iter().enumerate() {
        b.push(format!("IT1*{}*{}*EA*{}**VP*{}~", i + 1, l.qty.normalize(), l.price.normalize(), x12(&l.sku)));
        b.push(format!("PID*F****{}~", x12(&l.description)));
    }
    b.push(format!("TDS*{}~", cents(d.total)));
    b.push(format!("TXI*TX*{}~", d.tax.round_dp(2)));
    b.push(format!("CTT*{}~", d.lines.len()));
    wrap_x12(from, to, ctl, "IN", "810", b)
}

pub fn x12_856(from: &str, to: &str, ctl: &str, d: &Doc) -> String {
    let mut b = vec![format!("BSN*00*{}*{}*0000~", x12(&d.number), d.date.replace('-', "")), "HL*1**S~".to_string(), format!("PRF*{}~", x12(&d.reference))];
    for (i, l) in d.lines.iter().enumerate() {
        b.push(format!("HL*{}*1*I~", i + 2));
        b.push(format!("LIN**VP*{}~", x12(&l.sku)));
        b.push(format!("SN1**{}*EA~", l.qty.normalize()));
    }
    b.push(format!("CTT*{}~", d.lines.len()));
    wrap_x12(from, to, ctl, "SH", "856", b)
}

pub fn edifact_doc(from: &str, to: &str, ctl: &str, kind: &str, d: &Doc) -> String {
    let now = chrono::Utc::now();
    let code = if kind != "INVOIC" { "351" } else if d.credit { "381" } else { "380" };
    let mut b = vec![
        format!("UNH+{ctl}+{kind}:D:96A:UN'"),
        format!("BGM+{code}+{}+9'", ef(&d.number)),
        format!("DTM+137:{}:102'", d.date.replace('-', "")),
    ];
    if !d.reference.is_empty() {
        b.push(format!("RFF+{}:{}'", d.reference_is, ef(&d.reference)));
    }
    if kind == "INVOIC" {
        b.push(format!("CUX+2:{}:4'", ef(&d.currency)));
    }
    for (i, l) in d.lines.iter().enumerate() {
        b.push(format!("LIN+{}++{}:SA'", i + 1, ef(&l.sku)));
        b.push(format!("IMD+F++:::{}'", ef(&l.description)));
        b.push(format!("QTY+{}:{}'", if kind == "INVOIC" { "47" } else { "12" }, l.qty.normalize()));
        if kind == "INVOIC" {
            b.push(format!("MOA+203:{}'", l.amount.round_dp(2)));
            b.push(format!("PRI+AAA:{}'", l.price.normalize()));
        }
    }
    if kind == "INVOIC" {
        b.push("UNS+S'".into());
        b.push(format!("MOA+79:{}'", d.subtotal.round_dp(2)));
        b.push(format!("MOA+176:{}'", d.tax.round_dp(2)));
        b.push(format!("MOA+77:{}'", d.total.round_dp(2)));
    }
    let count = b.len() + 1;
    format!("UNA:+.? 'UNB+UNOC:3+{}+{}+{}:{}+{ctl}'\n{}\nUNT+{count}+{ctl}'\nUNZ+1+{ctl}'\n", ef(from), ef(to), now.format("%y%m%d"), now.format("%H%M"), b.join("\n"))
}

#[allow(clippy::too_many_arguments)]
async fn log(c: &mut PgConnection, direction: &str, standard: &str, kind: &str, partner: &str, reference: &str, content: &str, error: Option<&str>, document: Option<Uuid>) -> Result<()> {
    // Anything going out to a partner with a way to send it joins the queue, acknowledgements included.
    let send: bool = direction == "out"
        && error.is_none()
        && sqlx::query_scalar("select exists(select 1 from edi_partners where standard = $1 and partner_code = $2 and transport <> 'manual' and auto_send)").bind(standard).bind(partner).fetch_one(&mut *c).await?;
    sqlx::query("insert into edi_messages (direction, standard, doc_type, partner_code, reference, status, error, content, document_id, send_status) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(direction)
        .bind(standard)
        .bind(kind)
        .bind(partner)
        .bind(reference)
        .bind(if error.is_some() { "refused" } else { "done" })
        .bind(error)
        .bind(content)
        .bind(document)
        .bind(if send { "pending" } else { "none" })
        .execute(&mut *c)
        .await?;
    Ok(())
}

async fn make_order(c: &mut PgConnection, ctx: &Ctx, standard: &str, o: &Order) -> Result<Uuid> {
    let p = sqlx::query("select customer_id, warehouse_id, our_code from edi_partners where standard = $1 and partner_code = $2").bind(standard).bind(&o.partner).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("{} is not set up as a trading partner.", o.partner)))?;
    let customer: Uuid = p.get("customer_id");
    let dup: bool = sqlx::query_scalar("select exists(select 1 from sales_orders where party_id = $1 and reference = $2 and status <> 'cancelled')").bind(customer).bind(&o.po_number).fetch_one(&mut *c).await?;
    if dup {
        return rule(format!("Order {} from this partner is already here.", o.po_number));
    }
    let mut lines = vec![];
    for l in &o.lines {
        let item: Option<Uuid> = sqlx::query_scalar("select id from items where sku = $1 and active").bind(&l.sku).fetch_optional(&mut *c).await?;
        let Some(item) = item else { return rule(format!("Order {}: no item with code {}.", o.po_number, l.sku)) };
        lines.push(json!({"item_id": item, "qty": l.qty.to_string(), "unit_price": l.price.map(|x| x.to_string())}));
    }
    let Value::Object(body) = json!({"party_id": customer, "reference": o.po_number, "warehouse_id": p.get::<Option<Uuid>, _>("warehouse_id"), "notes": format!("From EDI {}", o.control), "lines": lines}) else { unreachable!("built above") };
    crud::create_record(c, ctx, crud::res("sales_orders")?, body).await
}

/// Reads an interchange. Each order stands alone, and a refused one is recorded with its reason, and acknowledged as refused.
pub async fn receive(c: &mut PgConnection, ctx: &Ctx, text: &str) -> Result<String> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    let standard = if t.starts_with("ISA") { "x12" } else if t.starts_with("UNB") || t.starts_with("UNA") { "edifact" } else { return rule("This is neither X12 nor EDIFACT.") };
    let parsed = if standard == "x12" { parse_x12(t) } else { parse_edifact(t) };
    let orders = match parsed {
        Ok(o) => o,
        Err(e) => {
            log(c, "in", standard, "orders", "", "", t, Some(&e), None).await?;
            return Ok(format!("Refused: {e}"));
        }
    };
    let (mut made, mut refused) = (0, vec![]);
    for o in &orders {
        let mut sp = Connection::begin(&mut *c).await?;
        let result = make_order(&mut sp, ctx, standard, o).await;
        let accepted = result.is_ok();
        match result {
            Ok(id) => {
                sp.commit().await?;
                log(c, "in", standard, "orders", &o.partner, &o.po_number, t, None, Some(id)).await?;
                made += 1;
            }
            Err(e) => {
                sp.rollback().await?;
                log(c, "in", standard, "orders", &o.partner, &o.po_number, t, Some(&e.to_string()), None).await?;
                refused.push(e.to_string());
            }
        }
        if standard == "x12" {
            let ctl = gl::next_number(c, "edi_control", "").await?;
            let ack = x12_997(&o.receiver, &o.partner, ctl.trim_start_matches('0'), &o.control, accepted);
            log(c, "out", standard, "997", &o.partner, &o.po_number, &ack, None, None).await?;
        }
    }
    Ok(if refused.is_empty() { format!("Created {made} sales orders.") } else { format!("Created {made} sales orders. Refused {}: {}", refused.len(), refused.join(" ")) })
}

/// Produces an invoice or despatch document for the customer's trading partner setup.
pub async fn outbound(ctx: Ctx, State(st): State<AppState>, Path((kind, id)): Path<(String, Uuid)>) -> Result<Response> {
    ctx.need(if kind == "invoice" { "ar.read" } else { "inventory.read" })?;
    let mut tx = ctx.begin(&st).await?;
    let (name, number, content) = make_outbound(&mut tx, &kind, id).await?;
    tx.commit().await?;
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}-{number}.edi\""))], content).into_response())
}

/// When a document is released and its customer's partner has a way to receive it, it goes without anyone pressing anything.
pub async fn auto_send(c: &mut PgConnection, kind: &str, id: Uuid, party: Uuid) -> Result<()> {
    let wanted: bool = sqlx::query_scalar("select exists(select 1 from edi_partners where customer_id = $1 and transport <> 'manual' and auto_send)").bind(party).fetch_one(&mut *c).await?;
    // Nothing stops a credit note being released: one an X12 partner can't take is sent another way.
    let refused = kind == "invoice"
        && sqlx::query_scalar("select doc_type = 'credit' from invoices where id = $1").bind(id).fetch_one(&mut *c).await?
        && partner(c, party).await?.is_some_and(|p| p.0 == "x12");
    if wanted && !refused {
        make_outbound(c, kind, id).await?;
    }
    Ok(())
}

/// How a customer trades: the standard, their code and ours. A partner set to send by itself comes first.
async fn partner(c: &mut PgConnection, party: Uuid) -> Result<Option<(String, String, String)>> {
    Ok(sqlx::query_as("select standard, partner_code, our_code from edi_partners where customer_id = $1 order by (transport <> 'manual' and auto_send) desc, transport = 'manual', partner_code limit 1").bind(party).fetch_optional(&mut *c).await?)
}

async fn make_outbound(tx: &mut PgConnection, kind: &str, id: Uuid) -> Result<(&'static str, String, String)> {
    let (party, doc) = match kind {
        "invoice" => {
            let h = sqlx::query("select party_id, number, coalesce((select o.reference from sales_orders o where o.id = invoices.source_order_id), reference) as reference,
                   exists(select 1 from invoices x where x.side = 'ar' and x.party_id = invoices.party_id and x.doc_type = 'invoice' and x.number = invoices.reference) as of_invoice, source_order_id is not null as of_order, date, currency, subtotal, tax_total, total, status, doc_type from invoices where id = $1 and side = 'ar'").bind(id).fetch_one(&mut *tx).await?;
            if h.get::<String, _>("status") != "released" {
                return rule("Release the invoice first.");
            }
            let credit = h.get::<String, _>("doc_type") == "credit";
            // EDIFACT has a number for a credit note. X12 leaves it to each pair of partners, and an 810 would be read as money owed.
            if credit && partner(tx, h.get("party_id")).await?.is_some_and(|p| p.0 == "x12") {
                return rule("A credit note can't go to an X12 partner as an EDI file, because each one takes them differently. Send it another way.");
            }
            let lines = sqlx::query("select coalesce(i.sku, '') as sku, coalesce(l.description, '') as description, l.qty, coalesce(l.unit_price, 0) as price, l.amount from invoice_lines l left join items i on i.id = l.item_id where l.invoice_id = $1 order by l.line_no").bind(id).fetch_all(&mut *tx).await?;
            (h.get::<Uuid, _>("party_id"), Doc {
                number: h.get("number"),
                reference: h.get::<Option<String>, _>("reference").unwrap_or_default(),
                reference_is: if !credit || h.get("of_order") { "ON" } else if h.get("of_invoice") { "IV" } else { "CR" },
                credit,
                date: h.get::<chrono::NaiveDate, _>("date").to_string(),
                currency: h.get("currency"),
                subtotal: h.get("subtotal"),
                tax: h.get("tax_total"),
                total: h.get("total"),
                lines: lines.iter().map(|l| DocLine { sku: l.get("sku"), description: l.get("description"), qty: l.get("qty"), price: net_price(l.get("qty"), l.get("price"), l.get("amount")), amount: l.get("amount") }).collect(),
            })
        }
        "shipment" => {
            let h = sqlx::query("select s.party_id, s.number, s.date, s.status, o.reference, o.currency from shipments s join sales_orders o on o.id = s.order_id where s.id = $1").bind(id).fetch_one(&mut *tx).await?;
            if h.get::<String, _>("status") != "released" {
                return rule("Release the shipment first.");
            }
            let lines = sqlx::query("select i.sku, i.name, l.qty from shipment_lines l join items i on i.id = l.item_id where l.shipment_id = $1 order by l.line_no").bind(id).fetch_all(&mut *tx).await?;
            (h.get::<Uuid, _>("party_id"), Doc {
                number: h.get("number"),
                reference: h.get::<Option<String>, _>("reference").unwrap_or_default(),
                reference_is: "ON",
                credit: false,
                date: h.get::<chrono::NaiveDate, _>("date").to_string(),
                currency: h.get("currency"),
                subtotal: Decimal::ZERO,
                tax: Decimal::ZERO,
                total: Decimal::ZERO,
                lines: lines.iter().map(|l| DocLine { sku: l.get("sku"), description: l.get("name"), qty: l.get("qty"), price: Decimal::ZERO, amount: Decimal::ZERO }).collect(),
            })
        }
        _ => return Err(AppError::NotFound),
    };
    let Some((standard, to, from)) = partner(tx, party).await? else { return rule("This customer is not set up as a trading partner.") };
    let ctl = gl::next_number(&mut *tx, "edi_control", "").await?;
    let ctl = ctl.trim_start_matches('0').to_string();
    let (name, content) = match (standard.as_str(), kind) {
        ("x12", "invoice") => ("810", x12_810(&from, &to, &ctl, &doc)),
        ("x12", _) => ("856", x12_856(&from, &to, &ctl, &doc)),
        (_, "invoice") => ("INVOIC", edifact_doc(&from, &to, &ctl, "INVOIC", &doc)),
        _ => ("DESADV", edifact_doc(&from, &to, &ctl, "DESADV", &doc)),
    };
    log(&mut *tx, "out", &standard, name, &to, &doc.number, &content, None, Some(id)).await?;
    Ok((name, doc.number.clone(), content))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    pub const X850: &str = "ISA*00*          *00*          *ZZ*BUYERCO        *ZZ*KEELSON        *261104*1200*U*00401*000000123*0*P*>~\nGS*PO*BUYERCO*KEELSON*20261104*1200*123*X*004010~\nST*850*0001~\nBEG*00*SA*PO-7788**20261104~\nPO1*1*3*EA*12.50**BP*THEIRS-1*VP*W1~\nPO1*2*2*EA***IN*X9*VN*W2~\nCTT*2~\nSE*6*0001~\nGE*1*123~\nIEA*1*000000123~\n";

    #[test]
    fn reads_x12_850_with_its_declared_separators() {
        let o = parse_x12(X850).unwrap();
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].partner, "BUYERCO");
        assert_eq!(o[0].po_number, "PO-7788");
        assert_eq!(o[0].lines[0], OrderLine { sku: "W1".into(), qty: d("3"), price: Some(d("12.50")) });
        assert_eq!(o[0].lines[1], OrderLine { sku: "W2".into(), qty: d("2"), price: None });
        // The same file with other separators.
        let other = X850.replace('*', "|").replace('~', "^");
        assert_eq!(parse_x12(&other).unwrap()[0].lines.len(), 2);
    }

    #[test]
    fn x12_problems_are_explained() {
        assert!(parse_x12("nope").is_err());
        assert!(parse_x12(&X850.replace("ST*850", "ST*810")).unwrap_err().contains("810"));
        assert!(parse_x12(&X850.replace("BEG*00*SA*PO-7788", "BEG*00*SA*")).unwrap_err().contains("no number"));
        assert!(parse_x12(&X850.replace("*BP*THEIRS-1*VP*W1", "")).unwrap_err().contains("part number"));
        assert!(parse_x12(&X850.replace("PO1*1*3*EA", "PO1*1**EA")).unwrap_err().contains("quantity"));
    }

    #[test]
    fn reads_edifact_orders_with_release_characters() {
        let e = "UNA:+.? 'UNB+UNOC:3+BUYERCO:14+KEELSON:14+261104:1200+1'UNH+1+ORDERS:D:96A:UN'BGM+220+PO?+99+9'DTM+137:20261104:102'LIN+1++W1:SA'QTY+21:3'PRI+AAA:12.50'LIN+2++:'PIA+1+W2:SA'QTY+21:2'UNS+S'UNT+9+1'UNZ+1+1'";
        let o = parse_edifact(e).unwrap();
        assert_eq!(o[0].partner, "BUYERCO");
        assert_eq!(o[0].po_number, "PO+99", "a released plus is data, not a separator");
        assert_eq!(o[0].lines[0], OrderLine { sku: "W1".into(), qty: d("3"), price: Some(d("12.50")) });
        assert_eq!(o[0].lines[1], OrderLine { sku: "W2".into(), qty: d("2"), price: None });
        assert!(parse_edifact(&e.replace("ORDERS", "INVOIC")).unwrap_err().contains("INVOIC"));
        assert!(parse_edifact(&e.replace("QTY+21:3'", "")).is_err(), "a line with no quantity is refused");
    }

    fn doc() -> Doc {
        Doc { number: "INV*1~".into(), reference: "PO+7'88".into(), reference_is: "ON", credit: false, date: "2026-11-04".into(), currency: "GBP".into(), subtotal: d("37.50"), tax: d("7.50"), total: d("45"),
            lines: vec![DocLine { sku: "W1".into(), description: "Bolt*big~".into(), qty: d("3"), price: d("12.50"), amount: d("37.50") }] }
    }

    #[test]
    fn outgoing_text_cannot_forge_structure() {
        let x = x12_810("KEELSON", "BUYERCO", "7", &doc());
        assert!(x.contains("BIG*20261104*INV1**PO+7'88~"), "{x}");
        assert!(x.contains("PID*F****Boltbig~"), "{x}");
        assert!(x.contains("TDS*4500~"), "total in cents: {x}");
        // It reads back as a well-formed interchange: 16 fixed ISA elements, and its segment count is right.
        let segs = x12_segments(&x).unwrap();
        assert_eq!(segs[0].len(), 17);
        let st = segs.iter().position(|s| s[0] == "ST").unwrap();
        let se = segs.iter().position(|s| s[0] == "SE").unwrap();
        assert_eq!(segs[se][1], (se - st + 1).to_string(), "SE counts its own segments");
        let e = edifact_doc("KEELSON", "BUYERCO", "7", "INVOIC", &doc());
        let parsed = edifact_segments(&e);
        let bgm = parsed.iter().find(|s| s[0] == "BGM").unwrap();
        assert_eq!(bgm[2], "INV*1~");
        let rff = parsed.iter().find(|s| s[0] == "RFF").unwrap();
        assert_eq!(comp(rff.get(1), 1), "PO+7'88", "survives the round trip");
        let unh = parsed.iter().position(|s| s[0] == "UNH").unwrap();
        let unt = parsed.iter().position(|s| s[0] == "UNT").unwrap();
        assert_eq!(parsed[unt][1], (unt - unh + 1).to_string(), "UNT counts its own segments");
    }
}
