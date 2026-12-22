//! Sales and purchase order flows: order, shipment or receipt, then invoice or bill.
use crate::calc::round_dp;
use sqlx::AssertSqlSafe;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use crate::meta;
use crate::stock;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub async fn item_gl(c: &mut PgConnection, item: Uuid, col: &str, role: &str) -> Result<Uuid> {
    let a: Option<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!("select {col} from items where id = $1"))).bind(item).fetch_one(&mut *c).await?;
    match a {
        Some(a) => Ok(a),
        None => gl::default_account(c, role).await,
    }
}

// ---------- Sales

/// Found out now, while the order can still be changed, rather than when the goods are at the door.
/// Lines going straight from vendor to customer pass through no warehouse.
async fn needs_a_warehouse(c: &mut PgConnection, lines: &str, direct: &str, head: &str, id: Uuid, label: &str) -> Result<()> {
    let missing: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select h.warehouse_id is null and exists(select 1 from {lines} l join items i on i.id = l.item_id where l.order_id = h.id and i.type in ('stock','kit') and not ({direct})) from {head} h where h.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if missing {
        return rule(format!("Choose a {label} warehouse first: this order has stock on it."));
    }
    Ok(())
}

/// Moves a quote on, but only from where it can be.
pub async fn quote_status(c: &mut PgConnection, id: Uuid, from: &[&str], to: &str) -> Result<()> {
    let status: String = sqlx::query_scalar("select status from sales_orders where id = $1 and order_type = 'quote' for update").bind(id).fetch_one(&mut *c).await?;
    if !from.contains(&status.as_str()) {
        return rule(format!("A quote that is {status} can't be marked {to}."));
    }
    if to == "sent" {
        let n: i64 = sqlx::query_scalar("select count(*) from sales_order_lines where order_id = $1").bind(id).fetch_one(&mut *c).await?;
        if n == 0 {
            return rule("Add at least one line before sending the quote.");
        }
    }
    sqlx::query("update sales_orders set status = $2, version = version + 1 where id = $1").bind(id).bind(to).execute(&mut *c).await?;
    Ok(())
}

/// The customer said yes: a new draft order with the quote's customer, prices and lines, dated today. The quote stays as it
/// was sent, marked accepted, and each points at the other. Prices are copied as quoted, not looked up again.
pub async fn accept_quote(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let quotes = meta::find("sales_quotes").expect("defined");
    let orders = meta::find("sales_orders").expect("defined");
    let row = crud::read_row(c, quotes, id).await?;
    let status = row["status"].as_str().unwrap_or("");
    if !["draft", "sent"].contains(&status) {
        return rule(format!("This quote is {status}, so it can't be accepted."));
    }
    let lines = row["lines"].as_array().cloned().unwrap_or_default();
    if lines.is_empty() {
        return rule("Add at least one line first.");
    }
    let mut body = serde_json::Map::new();
    for f in orders.fields.iter().filter(|f| !f.readonly && f.name != "status") {
        if let Some(v) = row.get(f.name).filter(|v| !v.is_null()) {
            body.insert(f.name.to_string(), v.clone());
        }
    }
    let today: chrono::NaiveDate = sqlx::query_scalar("select current_date").fetch_one(&mut *c).await?;
    body.insert("date".into(), serde_json::json!(today));
    if body.get("reference").is_none_or(|v| v.as_str().is_none_or(str::is_empty)) {
        body.insert("reference".into(), serde_json::json!(row["number"]));
    }
    let l = orders.lines.as_ref().expect("orders have lines");
    let copied: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::Value::Object(l.fields.iter().filter(|f| !f.readonly).filter_map(|f| line.get(f.name).filter(|v| !v.is_null()).map(|v| (f.name.to_string(), v.clone()))).collect()))
        .collect();
    body.insert("lines".into(), serde_json::Value::Array(copied));
    let order = crud::create_record(c, ctx, orders, body).await?;
    sqlx::query("update sales_orders set quote_id = $2 where id = $1").bind(order).bind(id).execute(&mut *c).await?;
    sqlx::query("update sales_orders set status = 'accepted', order_id = $2, version = version + 1 where id = $1").bind(id).bind(order).execute(&mut *c).await?;
    Ok(order)
}

pub async fn confirm_sales(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let r = sqlx::query("select status, party_id, currency, date from sales_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "draft" {
        return rule("Only a draft order can be confirmed.");
    }
    crud::recalc(c, meta::find("sales_orders").expect("defined"), id).await?;
    needs_a_warehouse(c, "sales_order_lines", "l.drop_ship", "sales_orders", id, "Ship from").await?;
    let (n, total): (i64, Decimal) = sqlx::query_as("select count(*), coalesce(sum(amount + tax_amount), 0) from sales_order_lines where order_id = $1").bind(id).fetch_one(&mut *c).await?;
    if n == 0 {
        return rule("Add at least one line before confirming.");
    }
    let party: Uuid = r.get("party_id");
    let hold: bool = sqlx::query_scalar("select on_hold from business_accounts where id = $1").bind(party).fetch_one(&mut *c).await?;
    if hold {
        return rule("This customer is on hold. Take them off hold on their record to confirm orders.");
    }
    let limit: Option<Decimal> = sqlx::query_scalar("select credit_limit from business_accounts where id = $1").bind(party).fetch_one(&mut *c).await?;
    if let Some(limit) = limit {
        let rate = gl::resolve_rate(c, ctx, &r.get::<String, _>("currency"), r.get("date"), None).await?;
        // A customer's credit is for the whole company, whichever branch is asking.
        sqlx::query("select set_config('app.all_branches', 'on', true)").execute(&mut *c).await?;
        let open: Decimal = sqlx::query_scalar(
            "select (select coalesce(sum(case doc_type when 'credit' then -open_base else open_base end),0) from invoices where side='ar' and party_id=$1 and status='released')
                  - (select coalesce(sum(unapplied_base),0) from payments where side='ar' and party_id=$1 and status='released')",
        )
        .bind(party)
        .fetch_one(&mut *c)
        .await?;
        sqlx::query("select set_config('app.all_branches', 'off', true)").execute(&mut *c).await?;
        let exposure = open + round_dp(total * rate, ctx.base_dp);
        if exposure > limit {
            return rule(format!("This order takes the customer to {exposure}, over their credit limit of {limit}."));
        }
    }
    sqlx::query("update sales_orders set status = 'open', order_type = 'order', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

pub async fn create_shipment(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let o = sqlx::query("select o.status, o.party_id, o.warehouse_id, o.number, b.on_hold from sales_orders o join business_accounts b on b.id = o.party_id where o.id = $1 for update of o").bind(id).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("Only an open order can be shipped.");
    }
    if o.get::<bool, _>("on_hold") {
        return rule("This customer is on hold, so nothing ships to them.");
    }
    let wh: Option<Uuid> = o.get("warehouse_id");
    let Some(wh) = wh else { return rule("Set the Ship from warehouse on the order first.") };
    let lines = sqlx::query(
        "select l.id, l.item_id, l.qty - l.shipped_qty - coalesce((select sum(x.qty) from shipment_lines x join shipments s on s.id = x.shipment_id where x.order_line_id = l.id and s.status = 'draft'), 0) as open
         from sales_order_lines l join items i on i.id = l.item_id where l.order_id = $1 and i.type in ('stock','kit') and not l.drop_ship order by l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let lines: Vec<_> = lines.into_iter().filter(|l| l.get::<Decimal, _>("open") > Decimal::ZERO).collect();
    if lines.is_empty() {
        return rule("Nothing is left to ship on this order.");
    }
    // Only what is this order's turn to have. The rest stays on back order until stock comes in.
    let mut to_ship: Vec<(Uuid, Uuid, Decimal)> = vec![];
    for l in &lines {
        let (line, open): (Uuid, Decimal) = (l.get("id"), l.get("open"));
        let cap: Option<Decimal> = sqlx::query_scalar(
            "select r.reserved / l.uom_factor - coalesce((select sum(x.qty) from shipment_lines x join shipments s on s.id = x.shipment_id where x.order_line_id = l.id and s.status = 'draft'), 0)
             from stock_reservations r join sales_order_lines l on l.id = r.order_line_id where r.order_line_id = $1",
        )
        .bind(line)
        .fetch_optional(&mut *c)
        .await?;
        // Kits are not queued here: their parts are checked as they ship.
        let qty = match cap {
            Some(cap) => open.min(cap.max(Decimal::ZERO)),
            None => open,
        };
        if qty > Decimal::ZERO {
            to_ship.push((line, l.get("item_id"), qty));
        }
    }
    if to_ship.is_empty() {
        return rule("Everything left on this order is on back order: the stock there is not enough, or is promised to earlier orders.");
    }
    let site = sqlx::query("select s.id, s.name, s.address from sales_orders o join customer_sites s on s.id = o.ship_to_id where o.id = $1").bind(id).fetch_optional(&mut *c).await?;
    let number = gl::next_number(c, "shipment", "SHP-").await?;
    let sid: Uuid = sqlx::query_scalar("insert into shipments (number, order_id, party_id, warehouse_id, date, ship_to_id, ship_name, ship_address) values ($1,$2,$3,$4,current_date,$5,$6,$7) returning id")
        .bind(number)
        .bind(id)
        .bind(o.get::<Uuid, _>("party_id"))
        .bind(wh)
        .bind(site.as_ref().map(|r| r.get::<Uuid, _>("id")))
        .bind(site.as_ref().map(|r| r.get::<String, _>("name")))
        .bind(site.as_ref().and_then(|r| r.get::<Option<String>, _>("address")))
        .fetch_one(&mut *c)
        .await?;
    for (i, (line, item, qty)) in to_ship.iter().enumerate() {
        sqlx::query("insert into shipment_lines (shipment_id, line_no, order_line_id, item_id, qty) values ($1,$2,$3,$4,$5)")
            .bind(sid)
            .bind(i as i32 + 1)
            .bind(line)
            .bind(item)
            .bind(qty)
            .execute(&mut *c)
            .await?;
    }
    Ok(sid)
}

pub async fn release_shipment(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let s = sqlx::query("select number, status, warehouse_id, date, party_id, order_id from shipments where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if s.get::<String, _>("status") != "draft" {
        return rule("Only a draft shipment can be released.");
    }
    let (number, wh, date, party, order): (String, Uuid, NaiveDate, Uuid, Uuid) = (s.get("number"), s.get("warehouse_id"), s.get("date"), s.get("party_id"), s.get("order_id"));
    let o = sqlx::query("select project_id, status from sales_orders where id = $1 for update").bind(order).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("The order for this shipment is no longer open.");
    }
    let project: Option<Uuid> = o.get("project_id");
    let lines = sqlx::query("select s.id, s.order_line_id, s.item_id, s.qty, s.lots, s.bin, o.uom_factor from shipment_lines s join sales_order_lines o on o.id = s.order_line_id where s.shipment_id = $1 order by s.line_no").bind(id).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("A shipment needs at least one line.");
    }
    let theirs: bool = sqlx::query_scalar("select subcontractor_id is not null from warehouses where id = $1").bind(wh).fetch_one(&mut *c).await?;
    if theirs {
        return rule("That warehouse is held by a subcontractor, so customers' orders do not ship from it. Transfer the stock back first.");
    }
    let unpacked: bool = sqlx::query_scalar("select w.require_packing and exists(select 1 from shipment_lines l where l.shipment_id = $1 and l.packed_qty < l.qty) from warehouses w where w.id = $2").bind(id).bind(wh).fetch_one(&mut *c).await?;
    if unpacked {
        return rule("This warehouse checks everything at packing, and some of this shipment has not been scanned.");
    }
    let mut gl_lines = vec![];
    for l in &lines {
        let (item, qty, ol): (Uuid, Decimal, Uuid) = (l.get("item_id"), l.get("qty"), l.get("order_line_id"));
        // Stock promised to an earlier order is theirs, even if it is on the shelf.
        let reserved: Option<Decimal> = sqlx::query_scalar("select reserved from stock_reservations where order_line_id = $1").bind(ol).fetch_optional(&mut *c).await?;
        if let Some(reserved) = reserved
            && qty * l.get::<Decimal, _>("uom_factor") > reserved
        {
            return rule(format!("Only {} of this line is this order's turn to ship. The rest is promised to earlier orders, or not in stock. Give the order a higher priority if it should go first.", reserved.normalize()));
        }
        let upd = sqlx::query("update sales_order_lines set shipped_qty = shipped_qty + $2 where id = $1 and shipped_qty + $2 <= qty").bind(ol).bind(qty).execute(&mut *c).await?;
        if upd.rows_affected() == 0 {
            return rule("This shipment is for more than is left open on the order.");
        }
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
        let base_qty = qty * l.get::<Decimal, _>("uom_factor");
        let cogs = item_gl(c, item, "cogs_account_id", "cogs").await?;
        // A kit is sold as one thing, and its parts are what leave the shelf.
        let parts: Vec<(Uuid, Decimal)> = sqlx::query_as("select component_id, qty from kit_components where kit_id = $1 order by line_no").bind(item).fetch_all(&mut *c).await?;
        let is_kit: bool = sqlx::query_scalar("select type = 'kit' from items where id = $1").bind(item).fetch_one(&mut *c).await?;
        if is_kit && parts.is_empty() {
            return rule("This kit has no contents. Add them on the item.");
        }
        let moves = if is_kit { parts.into_iter().map(|(p, q)| (p, q * base_qty)).collect() } else { vec![(item, base_qty)] };
        let mut value = Decimal::ZERO;
        for (part, part_qty) in moves {
            let part_loc = if is_kit { stock::Loc { kit: Some(item), ..Default::default() } } else { loc.clone() };
            let moved = stock::issue(c, ctx, part, wh, date, part_qty, "shipment", Some(id), &part_loc).await?.value;
            value += moved;
            gl_lines.push(Line::new(item_gl(c, part, "inventory_account_id", "inventory").await?, -moved).desc(number.clone()));
        }
        sqlx::query("update shipment_lines set value = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(value).execute(&mut *c).await?;
        gl_lines.push(Line::new(cogs, value).desc(number.clone()).project(project).party(party));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Shipment {number}"), source: "shipments", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update shipments set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    crate::shop::queue_fulfilment(c, order, id).await?;
    crate::edi::auto_send(c, "shipment", id, party).await?;
    Ok(())
}

pub async fn create_sales_invoice(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let o = sqlx::query("select status, party_id, currency, number, branch_id, project_id from sales_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("Only an open order can be invoiced.");
    }
    // Anything already on a live invoice, draft or released, is not invoiced twice.
    let rows = sqlx::query(
        "select l.id, l.item_id, l.description, l.unit_price, l.tax_code_id, l.uom, l.discount_percent,
                (case when i.type in ('stock','kit') or l.drop_ship then l.shipped_qty else l.qty end)
                - coalesce((select sum(x.qty) from invoice_lines x join invoices v on v.id = x.invoice_id where x.so_line_id = l.id and v.status <> 'void'), 0) as open
         from sales_order_lines l join items i on i.id = l.item_id where l.order_id = $1 order by l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let rows: Vec<_> = rows.into_iter().filter(|r| r.get::<Decimal, _>("open") > Decimal::ZERO).collect();
    if rows.is_empty() {
        return rule("Nothing is ready to invoice. Stock items must ship first.");
    }
    let number = gl::next_number(c, "ar_invoice", "INV-").await?;
    let inv: Uuid = sqlx::query_scalar(
        "insert into invoices (side, number, party_id, date, currency, branch_id, source_order_id, reference, salesperson_id)
         select 'ar',$1,$2,current_date,$3,$4,$5,$6, salesperson_id from sales_orders where id = $5 returning id",
    )
    .bind(number)
    .bind(o.get::<Uuid, _>("party_id"))
    .bind(o.get::<String, _>("currency"))
    .bind(o.get::<Option<Uuid>, _>("branch_id"))
    .bind(id)
    .bind(o.get::<String, _>("number"))
    .fetch_one(&mut *c)
    .await?;
    for (i, l) in rows.iter().enumerate() {
        sqlx::query("insert into invoice_lines (invoice_id, line_no, item_id, description, qty, unit_price, tax_code_id, so_line_id, project_id, uom, discount_percent) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(inv)
            .bind(i as i32 + 1)
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Option<String>, _>("description"))
            .bind(l.get::<Decimal, _>("open"))
            .bind(l.get::<Option<Decimal>, _>("unit_price"))
            .bind(l.get::<Option<Uuid>, _>("tax_code_id"))
            .bind(l.get::<Uuid, _>("id"))
            .bind(o.get::<Option<Uuid>, _>("project_id"))
            .bind(l.get::<Option<String>, _>("uom"))
            .bind(l.get::<Option<Decimal>, _>("discount_percent"))
            .execute(&mut *c)
            .await?;
    }
    crud::recalc(c, meta::find("ar_invoices").expect("defined"), inv).await?;
    Ok(inv)
}

/// Closes a sales order once everything on it has shipped and been invoiced.
pub async fn refresh_sales_status(c: &mut PgConnection, invoice: Uuid) -> Result<()> {
    let order: Option<Uuid> = sqlx::query_scalar("select source_order_id from invoices where id = $1 and side = 'ar'").bind(invoice).fetch_one(&mut *c).await?;
    let Some(order) = order else { return Ok(()) };
    sqlx::query(
        "update sales_orders o set status = 'closed', version = version + 1 where o.id = $1 and o.status = 'open' and not exists (
           select 1 from sales_order_lines l join items i on i.id = l.item_id
           where l.order_id = o.id and (
             ((i.type in ('stock','kit') or l.drop_ship) and l.shipped_qty < l.qty)
             or l.qty > coalesce((select sum(x.qty) from invoice_lines x join invoices v on v.id = x.invoice_id where x.so_line_id = l.id and v.status = 'released'), 0)))",
    )
    .bind(order)
    .execute(&mut *c)
    .await?;
    Ok(())
}

pub async fn cancel_order(c: &mut PgConnection, table: &str, id: Uuid) -> Result<()> {
    let st: String = sqlx::query_scalar(AssertSqlSafe(format!("select status from {table} where id = $1 for update"))).bind(id).fetch_one(&mut *c).await?;
    if st != "draft" && st != "open" {
        return rule("Only a draft or open order can be cancelled.");
    }
    let started: bool = if table == "sales_orders" {
        sqlx::query_scalar(
            "select exists(select 1 from shipments where order_id = $1) or exists(select 1 from invoices where source_order_id = $1 and status <> 'void')",
        )
    } else {
        sqlx::query_scalar("select exists(select 1 from receipts where order_id = $1)")
    }
    .bind(id)
    .fetch_one(&mut *c)
    .await?;
    if started {
        return rule("This order has shipments, receipts or invoices. Close it instead of cancelling.");
    }
    sqlx::query(AssertSqlSafe(format!("update {table} set status = 'cancelled', version = version + 1 where id = $1"))).bind(id).execute(&mut *c).await?;
    Ok(())
}

pub async fn close_order(c: &mut PgConnection, table: &str, id: Uuid) -> Result<()> {
    let done = sqlx::query(AssertSqlSafe(format!("update {table} set status = 'closed', version = version + 1 where id = $1 and status = 'open'"))).bind(id).execute(&mut *c).await?;
    if done.rows_affected() == 0 {
        return rule("Only an open order can be closed.");
    }
    Ok(())
}

// ---------- Purchasing

pub async fn approve_purchase(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    needs_a_warehouse(c, "purchase_order_lines", "l.so_line_id is not null", "purchase_orders", id, "Deliver to").await?;
    let r = sqlx::query("select status, currency, date, rate from purchase_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "draft" {
        return rule("Only a draft order can be approved.");
    }
    crud::recalc(c, meta::find("purchase_orders").expect("defined"), id).await?;
    let n: i64 = sqlx::query_scalar("select count(*) from purchase_order_lines where order_id = $1").bind(id).fetch_one(&mut *c).await?;
    if n == 0 {
        return rule("Add at least one line before approving.");
    }
    let rate = gl::resolve_rate(c, ctx, &r.get::<String, _>("currency"), r.get("date"), r.get("rate")).await?;
    sqlx::query("update purchase_orders set status = 'open', rate = $2, version = version + 1 where id = $1").bind(id).bind(rate).execute(&mut *c).await?;
    Ok(())
}

pub async fn create_receipt(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let o = sqlx::query("select status, party_id, warehouse_id from purchase_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("Only an open order can be received.");
    }
    let wh: Option<Uuid> = o.get("warehouse_id");
    let lines = sqlx::query(
        "select l.id, l.item_id, l.so_line_id, l.qty - l.received_qty - coalesce((select sum(x.qty) from receipt_lines x join receipts s on s.id = x.receipt_id where x.order_line_id = l.id and s.status = 'draft'), 0) as open
         from purchase_order_lines l where l.order_id = $1 order by l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let lines: Vec<_> = lines.into_iter().filter(|l| l.get::<Decimal, _>("open") > Decimal::ZERO).collect();
    if lines.is_empty() {
        return rule("Nothing is left to receive on this order.");
    }
    if wh.is_none() && lines.iter().any(|l| l.get::<Option<Uuid>, _>("so_line_id").is_none()) {
        return rule("Set the Deliver to warehouse on the order first.");
    }
    let number = gl::next_number(c, "receipt", "RCV-").await?;
    let rid: Uuid = sqlx::query_scalar("insert into receipts (number, order_id, party_id, warehouse_id, date) values ($1,$2,$3,$4,current_date) returning id")
        .bind(number)
        .bind(id)
        .bind(o.get::<Uuid, _>("party_id"))
        .bind(wh)
        .fetch_one(&mut *c)
        .await?;
    for (i, l) in lines.iter().enumerate() {
        sqlx::query("insert into receipt_lines (receipt_id, line_no, order_line_id, item_id, qty) values ($1,$2,$3,$4,$5)")
            .bind(rid)
            .bind(i as i32 + 1)
            .bind(l.get::<Uuid, _>("id"))
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Decimal, _>("open"))
            .execute(&mut *c)
            .await?;
    }
    Ok(rid)
}

pub async fn release_receipt(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let s = sqlx::query("select number, status, warehouse_id, date, party_id, order_id from receipts where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if s.get::<String, _>("status") != "draft" {
        return rule("Only a draft receipt can be released.");
    }
    let (number, wh, date, party, order): (String, Option<Uuid>, NaiveDate, Uuid, Uuid) = (s.get("number"), s.get("warehouse_id"), s.get("date"), s.get("party_id"), s.get("order_id"));
    let o = sqlx::query("select rate, status, project_id from purchase_orders where id = $1 for update").bind(order).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("The order for this receipt is no longer open.");
    }
    let rate = o.get::<Option<Decimal>, _>("rate").unwrap_or(Decimal::ONE);
    let lines = sqlx::query(
        "select r.id, r.order_line_id, r.item_id, r.qty, r.lots, r.bin, r.expires_on, p.unit_price, p.so_line_id, p.uom_factor, p.cost_code_id, i.type, i.name from receipt_lines r
         join purchase_order_lines p on p.id = r.order_line_id join items i on i.id = r.item_id where r.receipt_id = $1 order by r.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    if lines.is_empty() {
        return rule("A receipt needs at least one line.");
    }
    let grni = gl::default_account(c, "grni").await?;
    let mut gl_lines = vec![];
    for l in &lines {
        let (item, qty, ol): (Uuid, Decimal, Uuid) = (l.get("item_id"), l.get("qty"), l.get("order_line_id"));
        let price: Option<Decimal> = l.get("unit_price");
        let price = price.unwrap_or_default();
        let upd = sqlx::query("update purchase_order_lines set received_qty = received_qty + $2 where id = $1 and received_qty + $2 <= qty").bind(ol).bind(qty).execute(&mut *c).await?;
        if upd.rows_affected() == 0 {
            return rule("This receipt is for more than is left open on the order.");
        }
        let factor: Decimal = l.get("uom_factor");
        let value = round_dp(qty * price * rate, ctx.base_dp);
        sqlx::query("update receipt_lines set value = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(value).execute(&mut *c).await?;
        sqlx::query("update items set last_cost = $2 where id = $1").bind(item).bind(round_dp(price * rate / factor, 4)).execute(&mut *c).await?;
        let so_line: Option<Uuid> = l.get("so_line_id");
        if let Some(sl) = so_line {
            // Drop shipped: the goods went straight to the customer, so it is cost of sales and the order line has shipped.
            let upd = sqlx::query("update sales_order_lines set shipped_qty = shipped_qty + $2 where id = $1 and shipped_qty + $2 <= qty").bind(sl).bind(qty).execute(&mut *c).await?;
            if upd.rows_affected() == 0 {
                return rule("This drop shipment is for more than is left open on the sales order.");
            }
            let cogs = item_gl(c, item, "cogs_account_id", "cogs").await?;
            gl_lines.push(Line::new(cogs, value).desc(format!("Drop ship {number}")));
        } else if l.get::<String, _>("type") == "kit" {
            return rule("Kits are not bought as kits. Order their parts.");
        } else if l.get::<String, _>("type") == "stock" {
            let Some(wh) = wh else { return rule("Set the warehouse on this receipt first.") };
            let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: l.get("expires_on"), kit: None };
            let got = stock::receive(c, ctx, item, wh, date, qty * factor, value, "receipt", Some(id), &loc).await?;
            gl_lines.push(Line::new(item_gl(c, item, "inventory_account_id", "inventory").await?, got.stock_value).desc(number.clone()));
            gl_lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(format!("Standard cost variance {number}")));
        } else {
            gl_lines.push(Line::new(item_gl(c, item, "expense_account_id", "expense").await?, value).desc(number.clone()).project(o.get("project_id")).cost_code(l.get("cost_code_id")));
        }
        gl_lines.push(Line::new(grni, -value).desc(number.clone()).party(party));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Receipt {number}"), source: "receipts", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update receipts set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// Raises a purchase order per vendor for the order's drop shipped lines not yet on one.
pub async fn create_drop_ship(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Option<Uuid>> {
    let o = sqlx::query("select status, number from sales_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("Only an open order can be drop shipped.");
    }
    let lines = sqlx::query(
        "select l.id, l.item_id, l.qty, l.uom, l.description, l.tax_code_id, l.vendor_id from sales_order_lines l
         where l.order_id = $1 and l.drop_ship and not exists (
           select 1 from purchase_order_lines p join purchase_orders h on h.id = p.order_id where p.so_line_id = l.id and h.status <> 'cancelled')
         order by l.vendor_id, l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    if lines.is_empty() {
        return rule("No drop shipped lines are waiting for a purchase order.");
    }
    let mut last: Option<(Uuid, Uuid)> = None;
    let mut first_po = None;
    let mut n = 0;
    for l in &lines {
        let vendor: Option<Uuid> = l.get("vendor_id");
        let Some(vendor) = vendor else { return rule("Choose a vendor on every drop shipped line.") };
        let po = match last {
            Some((v, po)) if v == vendor => po,
            _ => {
                let number = gl::next_number(c, "purchase_order", "PO-").await?;
                let cur: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(vendor).fetch_one(&mut *c).await?;
                let po: Uuid = sqlx::query_scalar("insert into purchase_orders (number, party_id, date, currency, reference, notes) values ($1,$2,current_date,$3,$4,'Drop ship') returning id")
                    .bind(number)
                    .bind(vendor)
                    .bind(cur.unwrap_or_else(|| ctx.base_currency.clone()))
                    .bind(o.get::<String, _>("number"))
                    .fetch_one(&mut *c)
                    .await?;
                first_po.get_or_insert(po);
                n = 0;
                last = Some((vendor, po));
                po
            }
        };
        n += 1;
        // In the unit it was sold in. The price is left for `recalc`, which works it out for that unit as on any other order.
        sqlx::query("insert into purchase_order_lines (order_id, line_no, item_id, description, qty, uom, tax_code_id, so_line_id) values ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(po)
            .bind(n)
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Option<String>, _>("description"))
            .bind(l.get::<Decimal, _>("qty"))
            .bind(l.get::<Option<String>, _>("uom"))
            .bind(l.get::<Option<Uuid>, _>("tax_code_id"))
            .bind(l.get::<Uuid, _>("id"))
            .execute(&mut *c)
            .await?;
        crud::recalc(c, meta::find("purchase_orders").expect("defined"), po).await?;
    }
    Ok(first_po)
}

pub async fn create_bill(c: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    let o = sqlx::query("select status, party_id, currency, rate, number, branch_id, project_id from purchase_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if o.get::<String, _>("status") != "open" {
        return rule("Only an open order can be billed.");
    }
    let rows = sqlx::query(
        "select r.id, r.item_id, p.description, p.unit_price, p.tax_code_id, p.uom, p.cost_code_id,
                r.qty - coalesce((select sum(x.qty) from invoice_lines x join invoices v on v.id = x.invoice_id where x.receipt_line_id = r.id and v.status <> 'void'), 0) as open
         from receipt_lines r join receipts h on h.id = r.receipt_id join purchase_order_lines p on p.id = r.order_line_id
         where h.order_id = $1 and h.status = 'released' order by h.number, r.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    let rows: Vec<_> = rows.into_iter().filter(|r| r.get::<Decimal, _>("open") > Decimal::ZERO).collect();
    if rows.is_empty() {
        return Err(AppError::Rule("Nothing is ready to bill. Release a receipt first.".into()));
    }
    let number = gl::next_number(c, "ap_bill", "BILL-").await?;
    let bill: Uuid = sqlx::query_scalar(
        "insert into invoices (side, number, party_id, date, currency, rate, branch_id, source_order_id, reference) values ('ap',$1,$2,current_date,$3,$4,$5,$6,$7) returning id",
    )
    .bind(number)
    .bind(o.get::<Uuid, _>("party_id"))
    .bind(o.get::<String, _>("currency"))
    .bind(o.get::<Option<Decimal>, _>("rate"))
    .bind(o.get::<Option<Uuid>, _>("branch_id"))
    .bind(id)
    .bind(o.get::<String, _>("number"))
    .fetch_one(&mut *c)
    .await?;
    for (i, l) in rows.iter().enumerate() {
        sqlx::query("insert into invoice_lines (invoice_id, line_no, item_id, description, qty, unit_price, tax_code_id, receipt_line_id, uom, project_id, cost_code_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(bill)
            .bind(i as i32 + 1)
            .bind(l.get::<Uuid, _>("item_id"))
            .bind(l.get::<Option<String>, _>("description"))
            .bind(l.get::<Decimal, _>("open"))
            .bind(l.get::<Option<Decimal>, _>("unit_price"))
            .bind(l.get::<Option<Uuid>, _>("tax_code_id"))
            .bind(l.get::<Uuid, _>("id"))
            .bind(l.get::<Option<String>, _>("uom"))
            .bind(o.get::<Option<Uuid>, _>("project_id"))
            .bind(l.get::<Option<Uuid>, _>("cost_code_id"))
            .execute(&mut *c)
            .await?;
    }
    crud::recalc(c, meta::find("ap_bills").expect("defined"), bill).await?;
    Ok(bill)
}

pub async fn refresh_purchase_status(c: &mut PgConnection, bill: Uuid) -> Result<()> {
    let order: Option<Uuid> = sqlx::query_scalar("select source_order_id from invoices where id = $1 and side = 'ap'").bind(bill).fetch_one(&mut *c).await?;
    let Some(order) = order else { return Ok(()) };
    sqlx::query(
        "update purchase_orders o set status = 'closed', version = version + 1 where o.id = $1 and o.status = 'open'
         and not exists (select 1 from purchase_order_lines l where l.order_id = o.id and l.received_qty < l.qty)
         and not exists (select 1 from receipt_lines r join receipts h on h.id = r.receipt_id where h.order_id = o.id and r.billed_qty < r.qty)",
    )
    .bind(order)
    .execute(&mut *c)
    .await?;
    Ok(())
}

/// How far each line of an order has got in the queue for stock.
pub async fn order_stock(ctx: crate::ctx::Ctx, axum::extract::State(st): axum::extract::State<crate::AppState>, axum::extract::Path(id): axum::extract::Path<Uuid>) -> Result<axum::Json<serde_json::Value>> {
    ctx.need_res(meta::find("sales_orders").expect("defined"), "read")?;
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select jsonb_build_object('item', i.sku || ' ' || i.name, 'open', r.open_qty, 'reserved', r.reserved, 'short', r.short)
         from stock_reservations r join items i on i.id = r.item_id join sales_order_lines l on l.id = r.order_line_id where r.order_id = $1 order by l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(axum::Json(serde_json::json!({"rows": rows})))
}
