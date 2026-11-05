//! Stock counts and scanning, requisitions, blanket orders, and project milestones and changes.
use crate::AppState;
use crate::calc::round_dp;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use crate::meta;
use crate::orders;
use crate::stock;
use axum::Json;
use axum::extract::{Path, State};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::BTreeMap;
use uuid::Uuid;

// ---------- stock counts

/// Takes the book figures into the count. With a limit, it picks the items counted longest ago, which makes a cycle count.
pub async fn start_count(c: &mut PgConnection, id: Uuid, limit: Option<i64>) -> Result<()> {
    let d = sqlx::query("select status, warehouse_id from stock_counts where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if d.get::<String, _>("status") != "draft" {
        return rule("Only a draft count can be started.");
    }
    let wh: Uuid = d.get("warehouse_id");
    let chosen: Vec<Uuid> = sqlx::query_scalar(
        "select i.id from items i where i.type = 'stock' and exists (select 1 from stock_balances s where s.item_id = i.id and s.warehouse_id = $1 and s.qty > 0)
         order by i.last_counted_on nulls first, i.sku limit $2",
    )
    .bind(wh)
    .bind(limit.unwrap_or(i64::MAX))
    .fetch_all(&mut *c)
    .await?;
    let already: i64 = sqlx::query_scalar("select coalesce(max(line_no), 0)::bigint from stock_count_lines where count_id = $1").bind(id).fetch_one(&mut *c).await?;
    sqlx::query(
        "insert into stock_count_lines (count_id, line_no, item_id, bin, lot, expected)
         select $1, $4 + row_number() over (order by i.sku, s.bin, s.lot), s.item_id, nullif(s.bin, ''), nullif(s.lot, ''), s.qty
         from stock_locations s join items i on i.id = s.item_id
         where s.warehouse_id = $2 and s.qty > 0 and s.item_id = any($3)
           and not exists (select 1 from stock_count_lines x where x.count_id = $1 and x.item_id = s.item_id and coalesce(x.bin, '') = s.bin and coalesce(x.lot, '') = s.lot)",
    )
    .bind(id)
    .bind(wh)
    .bind(&chosen)
    .bind(already as i32)
    .execute(&mut *c)
    .await?;
    // Items kept without bins or lots are held only as a warehouse total.
    sqlx::query(
        "insert into stock_count_lines (count_id, line_no, item_id, expected)
         select $1, (select coalesce(max(line_no), 0) from stock_count_lines where count_id = $1) + row_number() over (order by i.sku), b.item_id, b.qty
         from stock_balances b join items i on i.id = b.item_id
         where b.warehouse_id = $2 and b.qty > 0 and b.item_id = any($3)
           and not exists (select 1 from stock_count_lines x where x.count_id = $1 and x.item_id = b.item_id)",
    )
    .bind(id)
    .bind(wh)
    .bind(&chosen)
    .execute(&mut *c)
    .await?;
    sqlx::query("update stock_counts set status = 'counting', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Books the differences. Lines nobody counted are left alone. Only the difference moves stock, so anything shipped since the count began still stands.
pub async fn release_count(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let d = sqlx::query("select status, number, warehouse_id, date from stock_counts where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if d.get::<String, _>("status") != "counting" {
        return rule("Start the count before releasing it.");
    }
    let (number, wh, date): (String, Uuid, NaiveDate) = (d.get("number"), d.get("warehouse_id"), d.get("date"));
    let lines = sqlx::query("select l.id, l.item_id, l.bin, l.lot, l.expected, l.counted, i.last_cost, i.type, (select b.value / nullif(b.qty, 0) from stock_balances b where b.item_id = l.item_id and b.warehouse_id = $2) as avg_cost, (select s.expires_on from stock_locations s where s.item_id = l.item_id and s.warehouse_id = $2 and s.lot = coalesce(l.lot, '') limit 1) as expires_on from stock_count_lines l join items i on i.id = l.item_id where l.count_id = $1 and l.counted is not null order by l.line_no")
        .bind(id)
        .bind(wh)
        .fetch_all(&mut *c)
        .await?;
    if lines.is_empty() {
        return rule("Nothing has been counted yet.");
    }
    let adjust = gl::default_account(c, "inventory_adjustment").await?;
    let mut gl_lines = vec![];
    for l in &lines {
        if l.get::<String, _>("type") != "stock" {
            return rule("Only stock items can be counted.");
        }
        let (item, expected, counted): (Uuid, Decimal, Decimal) = (l.get("item_id"), l.get("expected"), l.get("counted"));
        let delta = counted - expected;
        let inv = orders::item_gl(c, item, "inventory_account_id", "inventory").await?;
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lot"), expires: l.get("expires_on") };
        let mut value = Decimal::ZERO;
        if delta > Decimal::ZERO {
            let cost = l.get::<Option<Decimal>, _>("avg_cost").unwrap_or(l.get("last_cost"));
            let at = round_dp(delta * cost, ctx.base_dp);
            let got = stock::receive(c, ctx, item, wh, date, delta, at, "stock_counts", Some(id), &loc).await?;
            gl_lines.push(Line::new(inv, got.stock_value).desc(number.clone()));
            gl_lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(format!("Standard cost variance {number}")));
            gl_lines.push(Line::new(adjust, -at).desc(format!("Stock count {number}")));
            value = got.stock_value;
        } else if delta < Decimal::ZERO {
            let out = stock::issue(c, ctx, item, wh, date, -delta, "stock_counts", Some(id), &loc).await?.value;
            gl_lines.push(Line::new(adjust, out).desc(format!("Stock count {number}")));
            gl_lines.push(Line::new(inv, -out).desc(number.clone()));
            value = -out;
        }
        sqlx::query("update stock_count_lines set variance = $2, value = $3 where id = $1").bind(l.get::<Uuid, _>("id")).bind(delta).bind(value).execute(&mut *c).await?;
        sqlx::query("update items set last_counted_on = $2 where id = $1").bind(item).bind(date).execute(&mut *c).await?;
    }
    let j = if gl_lines.is_empty() { None } else { gl::post(c, ctx, Journal { date, description: format!("Stock count {number}"), source: "stock_counts", source_id: Some(id), lines: gl_lines }).await? };
    sqlx::query("update stock_counts set status = 'released', journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

async fn find_item(c: &mut PgConnection, code: &str) -> Result<sqlx::postgres::PgRow> {
    let code = code.trim();
    sqlx::query("select id, sku, name, barcode, uom, type, sale_price from items where barcode = $1 or sku = $1 order by (barcode = $1) desc nulls last limit 1")
        .bind(code)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| AppError::Rule(format!("Nothing has the code {code}.")))
}

/// What a scanner reads: which item it is, and where it is.
pub async fn lookup(ctx: Ctx, State(st): State<AppState>, Path(code): Path<String>) -> Result<Json<Value>> {
    ctx.need("inventory.read")?;
    let mut tx = ctx.begin(&st).await?;
    let item = find_item(&mut tx, &code).await?;
    let id: Uuid = item.get("id");
    let places: Vec<Value> = sqlx::query_scalar(
        "select x.place from (
           select w.code, s.bin, s.lot, jsonb_build_object('warehouse', w.code, 'bin', s.bin, 'lot', s.lot, 'qty', s.qty, 'expires_on', s.expires_on) as place
           from stock_locations s join warehouses w on w.id = s.warehouse_id where s.item_id = $1 and s.qty > 0
           union all
           -- Items kept without bins or lots are held only as a warehouse total.
           select w.code, '', '', jsonb_build_object('warehouse', w.code, 'bin', '', 'lot', '', 'qty', b.qty, 'expires_on', null)
           from stock_balances b join warehouses w on w.id = b.warehouse_id
           where b.item_id = $1 and b.qty > 0 and not exists (select 1 from stock_locations s where s.item_id = $1 and s.warehouse_id = b.warehouse_id and s.qty > 0)
         ) x order by x.code, x.bin, x.lot",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let counts: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'number', number) from stock_counts where status = 'counting' order by date desc, number desc limit 20").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"id": id, "sku": item.get::<String, _>("sku"), "name": item.get::<String, _>("name"), "barcode": item.get::<Option<String>, _>("barcode"), "uom": item.get::<String, _>("uom"), "places": places, "counts": counts})))
}

#[derive(Deserialize)]
pub struct ScanCount {
    pub code: String,
    pub qty: Option<Decimal>,
    pub bin: Option<String>,
    pub lot: Option<String>,
}

/// One scan on a count: adds to the line for that item and place, or starts a line for something the books say is not there.
pub async fn scan_count(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<ScanCount>) -> Result<Json<Value>> {
    ctx.need("inventory.post")?;
    let mut tx = ctx.begin(&st).await?;
    let status: String = sqlx::query_scalar("select status from stock_counts where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if status != "counting" {
        return rule("That count is not open for counting.");
    }
    let qty = b.qty.unwrap_or(Decimal::ONE);
    if qty <= Decimal::ZERO {
        return rule("The quantity must be greater than zero.");
    }
    let item = find_item(&mut tx, &b.code).await?;
    let item_id: Uuid = item.get("id");
    let bin = b.bin.filter(|s| !s.trim().is_empty());
    let lot = b.lot.filter(|s| !s.trim().is_empty());
    let matches: Vec<Uuid> = sqlx::query_scalar("select id from stock_count_lines where count_id = $1 and item_id = $2 and ($3::text is null or bin = $3) and ($4::text is null or lot = $4) order by line_no")
        .bind(id)
        .bind(item_id)
        .bind(&bin)
        .bind(&lot)
        .fetch_all(&mut *tx)
        .await?;
    if matches.len() > 1 {
        return rule(format!("{} is in several places on this count. Say which bin and lot.", item.get::<String, _>("sku")));
    }
    let counted: Decimal = match matches.first() {
        Some(line) => sqlx::query_scalar("update stock_count_lines set counted = coalesce(counted, 0) + $2 where id = $1 returning counted").bind(line).bind(qty).fetch_one(&mut *tx).await?,
        None => sqlx::query_scalar("insert into stock_count_lines (count_id, line_no, item_id, bin, lot, counted) values ($1, (select coalesce(max(line_no), 0) + 1 from stock_count_lines where count_id = $1), $2, $3, $4, $5) returning counted")
            .bind(id)
            .bind(item_id)
            .bind(&bin)
            .bind(&lot)
            .bind(qty)
            .fetch_one(&mut *tx)
            .await?,
    };
    tx.commit().await?;
    Ok(Json(json!({"sku": item.get::<String, _>("sku"), "name": item.get::<String, _>("name"), "counted": counted})))
}

// ---------- requisitions

pub async fn recalc_requisition(c: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query(
        "update requisition_lines l set description = coalesce(l.description, i.name), unit_price = coalesce(l.unit_price, i.last_cost), amount = round(l.qty * coalesce(l.unit_price, i.last_cost), 2), vendor_id = coalesce(l.vendor_id, i.preferred_vendor_id)
         from items i where i.id = l.item_id and l.requisition_id = $1",
    )
    .bind(id)
    .execute(&mut *c)
    .await?;
    sqlx::query("update requisitions r set total = (select coalesce(sum(amount), 0) from requisition_lines where requisition_id = r.id) where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

pub async fn approve_requisition(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let st: String = sqlx::query_scalar("select status from requisitions where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if st != "draft" {
        return rule("Only a draft requisition can be approved.");
    }
    let n: i64 = sqlx::query_scalar("select count(*) from requisition_lines where requisition_id = $1").bind(id).fetch_one(&mut *c).await?;
    if n == 0 {
        return rule("Add at least one line before approving.");
    }
    sqlx::query("update requisitions set status = 'approved', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// One purchase order per vendor, waiting for purchasing to review.
pub async fn order_requisition(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<String> {
    let r = sqlx::query("select status, number from requisitions where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "approved" {
        return rule("Only an approved requisition can be ordered.");
    }
    let number: String = r.get("number");
    let lines = sqlx::query("select l.id, l.item_id, l.description, l.qty, l.unit_price, l.vendor_id, i.sku from requisition_lines l join items i on i.id = l.item_id where l.requisition_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    let missing: Vec<String> = lines.iter().filter(|l| l.get::<Option<Uuid>, _>("vendor_id").is_none()).map(|l| l.get("sku")).collect();
    if !missing.is_empty() {
        return rule(format!("Choose a vendor for: {}.", missing.join(", ")));
    }
    let mut by_vendor: BTreeMap<Uuid, Vec<&sqlx::postgres::PgRow>> = BTreeMap::new();
    for l in &lines {
        by_vendor.entry(l.get("vendor_id")).or_default().push(l);
    }
    let res = crud::res("purchase_orders")?;
    let count = by_vendor.len();
    for (vendor, group) in by_vendor {
        let body = json!({"party_id": vendor, "reference": number, "lines": group.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "description": l.get::<Option<String>, _>("description"), "qty": l.get::<Decimal, _>("qty").to_string(), "unit_price": l.get::<Option<Decimal>, _>("unit_price").map(|p| p.to_string())})).collect::<Vec<_>>()});
        let Value::Object(body) = body else { unreachable!("built above") };
        let order = crud::create_record(c, ctx, res, body).await?;
        for l in group {
            sqlx::query("update requisition_lines set order_id = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(order).execute(&mut *c).await?;
        }
    }
    sqlx::query("update requisitions set status = 'ordered', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(format!("Raised {count} purchase order{} from {number}.", if count == 1 { "" } else { "s" }))
}

// ---------- blanket orders

/// A new draft order for what is left, at the agreed prices. Edit its quantities down to what is wanted this time.
pub async fn call_off(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<(&'static str, Uuid)> {
    let b = sqlx::query("select side, status, party_id, currency, number, valid_to from blanket_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if b.get::<String, _>("status") != "open" {
        return rule("Only an open blanket order can be called off.");
    }
    if b.get::<Option<NaiveDate>, _>("valid_to").is_some_and(|d| d < chrono::Local::now().date_naive()) {
        return rule("This blanket order has run out.");
    }
    let lines = sqlx::query("select id, item_id, qty - called_qty as open, unit_price from blanket_lines where blanket_id = $1 and qty > called_qty order by line_no").bind(id).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("All of this blanket order has been called off.");
    }
    let (name, table) = if b.get::<String, _>("side") == "ar" { ("sales_orders", "sales_order_lines") } else { ("purchase_orders", "purchase_order_lines") };
    let body = json!({"party_id": b.get::<Uuid, _>("party_id"), "currency": b.get::<String, _>("currency"), "reference": b.get::<String, _>("number"), "lines": lines.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "qty": l.get::<Decimal, _>("open").to_string(), "unit_price": l.get::<Decimal, _>("unit_price").to_string()})).collect::<Vec<_>>()});
    let Value::Object(body) = body else { unreachable!("built above") };
    let order = crud::create_record(c, ctx, crud::res(name)?, body).await?;
    // Saving the order applied the customer's usual terms. What was agreed on the blanket order replaces them.
    let less = if name == "sales_orders" { ", discount_percent = 0" } else { "" };
    for (i, l) in lines.iter().enumerate() {
        sqlx::query(sqlx::AssertSqlSafe(format!("update {table} set blanket_line_id = $3, unit_price = $4{less} where order_id = $1 and line_no = $2")))
            .bind(order)
            .bind(i as i32 + 1)
            .bind(l.get::<Uuid, _>("id"))
            .bind(l.get::<Decimal, _>("unit_price"))
            .execute(&mut *c)
            .await?;
    }
    crud::recalc(c, crud::res(name)?, order).await?;
    Ok((name, order))
}

// ---------- projects

pub async fn bill_milestone(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let m = sqlx::query("select m.name, m.status, m.amount, m.project_id, p.customer_id, p.code from project_milestones m join projects p on p.id = m.project_id where m.id = $1 for update of m").bind(id).fetch_one(&mut *c).await?;
    if m.get::<String, _>("status") != "planned" {
        return rule("This milestone has already been billed.");
    }
    let customer: Option<Uuid> = m.get("customer_id");
    let Some(customer) = customer else { return rule("Set a customer on the project before billing it.") };
    let project: Uuid = m.get("project_id");
    let acct = gl::default_account(c, "service_revenue").await?;
    let tax: Option<Uuid> = sqlx::query_scalar("select tax_code_id from business_accounts where id = $1").bind(customer).fetch_one(&mut *c).await?;
    let code: String = m.get("code");
    let name: String = m.get("name");
    let body = json!({"party_id": customer, "reference": code, "lines": [{"description": format!("{code}: {name}"), "qty": "1", "unit_price": m.get::<Decimal, _>("amount").to_string(), "account_id": acct, "project_id": project, "tax_code_id": tax}]});
    let Value::Object(body) = body else { unreachable!("built above") };
    let inv = crud::create_record(c, ctx, meta::find("ar_invoices").expect("defined"), body).await?;
    sqlx::query("update project_milestones set status = 'billed', invoice_id = $2, version = version + 1 where id = $1").bind(id).bind(inv).execute(&mut *c).await?;
    Ok(inv)
}

pub async fn approve_change(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let d = sqlx::query("select status, project_id, hours, cost, revenue from project_changes where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if d.get::<String, _>("status") != "draft" {
        return rule("This change has already been approved.");
    }
    sqlx::query("update projects set budget_hours = budget_hours + $2, budget_cost = budget_cost + $3, budget_revenue = budget_revenue + $4, version = version + 1 where id = $1")
        .bind(d.get::<Uuid, _>("project_id"))
        .bind(d.get::<Decimal, _>("hours"))
        .bind(d.get::<Decimal, _>("cost"))
        .bind(d.get::<Decimal, _>("revenue"))
        .execute(&mut *c)
        .await?;
    sqlx::query("update project_changes set status = 'approved', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

// ---------- cases

pub async fn resolve_case(c: &mut PgConnection, id: Uuid, resolution: Option<&str>) -> Result<()> {
    let st: String = sqlx::query_scalar("select status from cases where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if st == "resolved" || st == "closed" {
        return rule("This case is already resolved.");
    }
    sqlx::query("update cases set status = 'resolved', resolved_at = now(), resolution = coalesce($2, resolution), version = version + 1 where id = $1").bind(id).bind(resolution).execute(&mut *c).await?;
    Ok(())
}
