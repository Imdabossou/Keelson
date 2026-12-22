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
    // Lines chosen before starting are counted with what the books hold for them, on that shelf and lot where one is
    // given, else in the whole warehouse. Left at nothing, counting the real number would book it all again as a gain.
    sqlx::query(
        "update stock_count_lines l set expected = case
            when l.bin is not null or l.lot is not null then coalesce((select sum(s.qty) from stock_locations s where s.item_id = l.item_id and s.warehouse_id = $2 and s.bin = coalesce(l.bin, '') and s.lot = coalesce(l.lot, '')), 0)
            else coalesce((select b.qty from stock_balances b where b.item_id = l.item_id and b.warehouse_id = $2), 0) end
         where l.count_id = $1",
    )
    .bind(id)
    .bind(wh)
    .execute(&mut *c)
    .await?;
    // Chosen items and no limit: just those. Otherwise the longest uncounted, up to the limit, or everything.
    let picked: i64 = sqlx::query_scalar("select count(*) from stock_count_lines where count_id = $1").bind(id).fetch_one(&mut *c).await?;
    if picked > 0 && limit.is_none() {
        sqlx::query("update stock_counts set status = 'counting', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
        return Ok(());
    }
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
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lot"), expires: l.get("expires_on"), kit: None };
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
    let shipments: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'number', number) from shipments where status = 'draft' order by date, number limit 50").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"shipments": shipments, "id": id, "sku": item.get::<String, _>("sku"), "name": item.get::<String, _>("name"), "barcode": item.get::<Option<String>, _>("barcode"), "uom": item.get::<String, _>("uom"), "places": places, "counts": counts})))
}

#[derive(Deserialize)]
pub struct ScanCount {
    /// Set by a device that queues scans when offline, so a resend after a lost answer is not counted twice.
    pub scan_id: Option<Uuid>,
    pub code: String,
    pub qty: Option<Decimal>,
    pub bin: Option<String>,
    pub lot: Option<String>,
}

/// True if this scan has already been applied. Recorded in the same transaction as the scan, so it cannot be half true.
async fn already_seen(c: &mut PgConnection, scan: Option<Uuid>) -> Result<bool> {
    let Some(scan) = scan else { return Ok(false) };
    let done = sqlx::query("insert into scan_receipts (scan_id) values ($1) on conflict do nothing").bind(scan).execute(&mut *c).await?;
    Ok(done.rows_affected() == 0)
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
    if already_seen(&mut tx, b.scan_id).await? {
        return Ok(Json(json!({"sku": item.get::<String, _>("sku"), "name": item.get::<String, _>("name"), "duplicate": true})));
    }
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
        // An item nobody listed is still measured against what the books hold for it, as those chosen beforehand are.
        None => sqlx::query_scalar(
            "insert into stock_count_lines (count_id, line_no, item_id, bin, lot, counted, expected)
             select $1, (select coalesce(max(line_no), 0) + 1 from stock_count_lines where count_id = $1), $2, $3, $4, $5,
               case when $3::text is not null or $4::text is not null
                 then coalesce((select sum(s.qty) from stock_locations s where s.item_id = $2 and s.warehouse_id = k.warehouse_id and s.bin = coalesce($3, '') and s.lot = coalesce($4, '')), 0)
                 else coalesce((select b.qty from stock_balances b where b.item_id = $2 and b.warehouse_id = k.warehouse_id), 0) end
             from stock_counts k where k.id = $1 returning counted",
        )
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
        // A requisition is in the company's own currency, whoever it ends up being bought from.
        let rate = party_rate(c, ctx, vendor).await?;
        let body = json!({"party_id": vendor, "reference": number, "lines": group.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "description": l.get::<Option<String>, _>("description"), "qty": l.get::<Decimal, _>("qty").to_string(), "unit_price": l.get::<Option<Decimal>, _>("unit_price").map(|p| gl::from_base(p, rate).to_string())})).collect::<Vec<_>>()});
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

/// Today's rate for the currency a customer or vendor deals in.
pub(crate) async fn party_rate(c: &mut PgConnection, ctx: &Ctx, party: Uuid) -> Result<Decimal> {
    let currency: Option<String> = sqlx::query_scalar("select currency from business_accounts where id = $1").bind(party).fetch_one(&mut *c).await?;
    gl::resolve_rate(c, ctx, currency.as_deref().unwrap_or(&ctx.base_currency), chrono::Local::now().date_naive(), None).await
}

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
    // Agreed in the company's own currency, as the project's budget is.
    let amount = gl::from_base(m.get("amount"), party_rate(c, ctx, customer).await?);
    let code: String = m.get("code");
    let name: String = m.get("name");
    let body = json!({"party_id": customer, "reference": code, "lines": [{"description": format!("{code}: {name}"), "qty": "1", "unit_price": amount.to_string(), "account_id": acct, "project_id": project, "tax_code_id": tax}]});
    let Value::Object(body) = body else { unreachable!("built above") };
    let inv = crud::create_record(c, ctx, meta::find("ar_invoices").expect("defined"), body).await?;
    sqlx::query("update project_milestones set status = 'billed', invoice_id = $2, version = version + 1 where id = $1").bind(id).bind(inv).execute(&mut *c).await?;
    Ok(inv)
}

pub async fn approve_change(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let d = sqlx::query("select status, project_id, hours, cost, revenue, cost_code_id from project_changes where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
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
    // A change that names a cost code moves that code's budget too, so the two can't disagree.
    if let Some(code) = d.get::<Option<Uuid>, _>("cost_code_id") {
        sqlx::query(
            "insert into project_budgets (project_id, cost_code_id, changes_cost, changes_revenue) values ($1,$2,$3,$4)
             on conflict (tenant_id, project_id, cost_code_id) do update set changes_cost = project_budgets.changes_cost + $3, changes_revenue = project_budgets.changes_revenue + $4, version = project_budgets.version + 1",
        )
        .bind(d.get::<Uuid, _>("project_id"))
        .bind(code)
        .bind(d.get::<Decimal, _>("cost"))
        .bind(d.get::<Decimal, _>("revenue"))
        .execute(&mut *c)
        .await?;
    }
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

// ---------- transfers with stock on the road

/// Stock leaves one warehouse and belongs to neither until it arrives, held on its own ledger account.
pub async fn ship_transfer(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let t = sqlx::query("select number, status, from_warehouse_id, date from transfer_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if t.get::<String, _>("status") != "draft" {
        return rule("Only a draft transfer can be shipped.");
    }
    let (number, wh, date): (String, Uuid, NaiveDate) = (t.get("number"), t.get("from_warehouse_id"), t.get("date"));
    let lines = sqlx::query("select l.id, l.item_id, l.qty, l.lots, l.bin, i.type from transfer_order_lines l join items i on i.id = l.item_id where l.transfer_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("Add at least one line before shipping.");
    }
    let road = gl::default_account(c, "in_transit").await?;
    let mut gl_lines = vec![];
    for l in &lines {
        if l.get::<String, _>("type") != "stock" {
            return rule("Only stock items can be transferred.");
        }
        let item: Uuid = l.get("item_id");
        let loc = stock::Loc { bin: l.get("bin"), lots: l.get("lots"), expires: None, kit: None };
        let out = stock::issue(c, ctx, item, wh, date, l.get("qty"), "transfer_orders", Some(id), &loc).await?;
        let allocs: Vec<Value> = out.allocs.iter().map(|a| json!({"bin": a.bin, "lot": a.lot, "qty": a.qty.to_string(), "expires": a.expires})).collect();
        sqlx::query("update transfer_order_lines set value = $2, allocs = $3 where id = $1").bind(l.get::<Uuid, _>("id")).bind(out.value).bind(json!(allocs)).execute(&mut *c).await?;
        gl_lines.push(Line::new(road, out.value).desc(number.clone()));
        gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, -out.value).desc(number.clone()));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Transfer {number} shipped"), source: "transfer_orders", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update transfer_orders set status = 'in_transit', ship_journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// What arrived goes on the shelf at what it cost. Anything that never arrived is written off, in the open, on the adjustment account.
pub async fn receive_transfer(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let t = sqlx::query("select number, status, to_warehouse_id, date from transfer_orders where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if t.get::<String, _>("status") != "in_transit" {
        return rule("Only a transfer on its way can be received.");
    }
    let (number, wh): (String, Uuid) = (t.get("number"), t.get("to_warehouse_id"));
    if date < t.get::<NaiveDate, _>("date") {
        return rule("It cannot arrive before it left.");
    }
    let lines = sqlx::query("select l.id, l.item_id, l.qty, l.received_qty, l.to_bin, l.value, l.allocs, i.sku, i.tracking from transfer_order_lines l join items i on i.id = l.item_id where l.transfer_id = $1 order by l.line_no").bind(id).fetch_all(&mut *c).await?;
    let road = gl::default_account(c, "in_transit").await?;
    let lost = gl::default_account(c, "inventory_adjustment").await?;
    let ppv = gl::default_account(c, "ppv").await?;
    let mut gl_lines = vec![];
    for l in &lines {
        let (item, qty, value): (Uuid, Decimal, Decimal) = (l.get("item_id"), l.get("qty"), l.get("value"));
        let arrived = l.get::<Option<Decimal>, _>("received_qty").unwrap_or(qty);
        if arrived > qty {
            return rule(format!("{}: more arrived than was sent. Record the extra with a stock adjustment.", l.get::<String, _>("sku")));
        }
        // Which lot or serial went missing is a question only a person can answer.
        if arrived < qty && l.get::<String, _>("tracking") != "none" {
            return rule(format!("{}: it is tracked by lot or serial, so receive it in full and adjust out what is missing.", l.get::<String, _>("sku")));
        }
        let allocs: Vec<stock::Alloc> = l.get::<Option<Value>, _>("allocs").and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().filter(|_| arrived == qty).map(|a| stock::Alloc {
            bin: a["bin"].as_str().unwrap_or("").to_string(),
            lot: a["lot"].as_str().unwrap_or("").to_string(),
            qty: a["qty"].as_str().and_then(|s| s.parse().ok()).unwrap_or_default(),
            expires: a["expires"].as_str().and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()),
        }).collect();
        // The last of the value goes with whatever is left, so rounding cannot strand a penny on the road.
        let kept = if arrived == qty { value } else { round_dp(value * arrived / qty, ctx.base_dp) };
        if arrived > Decimal::ZERO {
            let to_bin: Option<String> = l.get("to_bin");
            let got = stock::receive_transfer(c, ctx, item, wh, date, arrived, kept, "transfer_orders", Some(id), &allocs, to_bin.as_deref()).await?;
            gl_lines.push(Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, got.stock_value).desc(number.clone()));
            gl_lines.push(Line::new(ppv, got.variance).desc(format!("Standard cost variance {number}")));
        }
        gl_lines.push(Line::new(road, -kept).desc(number.clone()));
        if kept != value {
            gl_lines.push(Line::new(lost, value - kept).desc(format!("Lost in transit {number}")));
            gl_lines.push(Line::new(road, kept - value).desc(format!("Lost in transit {number}")));
        }
        sqlx::query("update transfer_order_lines set received_qty = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(arrived).execute(&mut *c).await?;
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Transfer {number} received"), source: "transfer_orders", source_id: Some(id), lines: gl_lines }).await?;
    sqlx::query("update transfer_orders set status = 'received', received_on = $3, receive_journal_id = $2, version = version + 1 where id = $1").bind(id).bind(j).bind(date).execute(&mut *c).await?;
    Ok(())
}

// ---------- picking and packing

/// Gathers the shipments waiting at a warehouse into one walk round the shelves.
pub async fn create_wave(c: &mut PgConnection, wh: Uuid, date: NaiveDate) -> Result<String> {
    let waiting: Vec<Uuid> = sqlx::query_scalar("select id from shipments where warehouse_id = $1 and status = 'draft' and wave_id is null order by date, number for update").bind(wh).fetch_all(&mut *c).await?;
    if waiting.is_empty() {
        return Ok("No shipments are waiting at that warehouse.".to_string());
    }
    let number = gl::next_number(c, "pick_wave", "WAV-").await?;
    let wave: Uuid = sqlx::query_scalar("insert into pick_waves (number, warehouse_id, date) values ($1,$2,$3) returning id").bind(&number).bind(wh).bind(date).fetch_one(&mut *c).await?;
    sqlx::query("update shipments set wave_id = $2 where id = any($1)").bind(&waiting).bind(wave).execute(&mut *c).await?;
    Ok(format!("{number} gathers {} shipment{}.", waiting.len(), if waiting.len() == 1 { "" } else { "s" }))
}

pub async fn wave_picked(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let st: String = sqlx::query_scalar("select status from pick_waves where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if st != "open" {
        return rule("This wave has already been picked.");
    }
    sqlx::query("update shipments set picked_at = now() where wave_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query("update pick_waves set status = 'picked', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// All or nothing: if one shipment cannot go, the error names it and none have gone.
pub async fn wave_release(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let st: String = sqlx::query_scalar("select status from pick_waves where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if st != "picked" {
        return rule("Mark the wave picked before releasing it.");
    }
    let list = sqlx::query("select id, number from shipments where wave_id = $1 and status = 'draft' order by number").bind(id).fetch_all(&mut *c).await?;
    for s in &list {
        orders::release_shipment(c, ctx, s.get("id")).await.map_err(|e| match e {
            AppError::Rule(m) => AppError::Rule(format!("{}: {m}", s.get::<String, _>("number"))),
            o => o,
        })?;
    }
    sqlx::query("update pick_waves set status = 'released', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct ScanPack {
    pub scan_id: Option<Uuid>,
    pub code: String,
    pub qty: Option<Decimal>,
}

/// One scan at the packing bench. Packing what the shipment does not ask for is exactly the mistake this is here to catch.
pub async fn scan_pack(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<ScanPack>) -> Result<Json<Value>> {
    ctx.need("inventory.post")?;
    let mut tx = ctx.begin(&st).await?;
    let status: String = sqlx::query_scalar("select status from shipments where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if status != "draft" {
        return rule("That shipment has already gone.");
    }
    let qty = b.qty.unwrap_or(Decimal::ONE);
    if qty <= Decimal::ZERO {
        return rule("The quantity must be greater than zero.");
    }
    let item = find_item(&mut tx, &b.code).await?;
    let sku: String = item.get("sku");
    if already_seen(&mut tx, b.scan_id).await? {
        return Ok(Json(json!({"sku": sku, "name": item.get::<String, _>("name"), "duplicate": true})));
    }
    let line = sqlx::query("select id, qty, packed_qty from shipment_lines where shipment_id = $1 and item_id = $2 and packed_qty < qty order by line_no limit 1").bind(id).bind(item.get::<Uuid, _>("id")).fetch_optional(&mut *tx).await?;
    let Some(line) = line else { return rule(format!("{sku} is not on this shipment, or is already fully packed.")) };
    let (need, done): (Decimal, Decimal) = (line.get("qty"), line.get("packed_qty"));
    if done + qty > need {
        return rule(format!("{sku}: only {} still to pack.", (need - done).normalize()));
    }
    sqlx::query("update shipment_lines set packed_qty = packed_qty + $2 where id = $1").bind(line.get::<Uuid, _>("id")).bind(qty).execute(&mut *tx).await?;
    let left: Decimal = sqlx::query_scalar("select coalesce(sum(qty - packed_qty), 0)::numeric from shipment_lines where shipment_id = $1").bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"sku": sku, "name": item.get::<String, _>("name"), "packed": done + qty, "of": need, "left": left})))
}

// ---------- vendor bank details

pub async fn confirm_bank(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let v = sqlx::query("select bank_changed_by, bank_changed_at, bank_confirmed_by from business_accounts where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if v.get::<Option<chrono::DateTime<chrono::Utc>>, _>("bank_changed_at").is_none() {
        return rule("This vendor has no bank details to confirm.");
    }
    if v.get::<Option<Uuid>, _>("bank_confirmed_by").is_some() {
        return rule("These bank details are already confirmed.");
    }
    // Someone working alone has nobody to ask, and locking them out of paying anyone would help nobody.
    let people: i64 = sqlx::query_scalar("select count(*) from memberships where active and party_id is null").fetch_one(&mut *c).await?;
    if v.get::<Option<Uuid>, _>("bank_changed_by") == Some(ctx.user_id) && people > 1 {
        return rule("Someone else must confirm this: you entered these details. Check them with the vendor by a route you already trust, not one from the request.");
    }
    sqlx::query("update business_accounts set bank_confirmed_by = $2, bank_confirmed_at = now() where id = $1").bind(id).bind(ctx.user_id).execute(&mut *c).await?;
    Ok(())
}

/// Nothing is paid to details nobody has checked. Vendors with no details at all are paid some other way, so they pass.
pub async fn refuse_unconfirmed(c: &mut PgConnection, run: Uuid) -> Result<()> {
    let names: Vec<String> = sqlx::query_scalar(
        "select distinct b.name from payment_run_lines l join business_accounts b on b.id = l.party_id
         where l.run_id = $1 and b.bank_changed_at is not null and b.bank_confirmed_at is null order by b.name",
    )
    .bind(run)
    .fetch_all(&mut *c)
    .await?;
    if !names.is_empty() {
        return rule(format!("New bank details are waiting for a second person to confirm: {}.", names.join(", ")));
    }
    Ok(())
}

// ---------- engineering changes

/// A bill of material changes only through an approved change. The old lines are kept, and orders not yet completed use the new ones.
pub async fn approve_engineering_change(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let e = sqlx::query("select status, bom_id from engineering_changes where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if e.get::<String, _>("status") != "draft" {
        return rule("Only a draft change can be approved.");
    }
    let bom: Uuid = e.get("bom_id");
    let revision: i32 = sqlx::query_scalar("select revision from boms where id = $1 for update").bind(bom).fetch_one(&mut *c).await?;
    let n: i64 = sqlx::query_scalar("select count(*) from engineering_change_lines where change_id = $1").bind(id).fetch_one(&mut *c).await?;
    if n == 0 {
        return rule("A change needs the new list of components.");
    }
    sqlx::query("insert into bom_revisions (bom_id, revision, lines) select $1, $2, coalesce(jsonb_agg(jsonb_build_object('item_id', item_id, 'qty', qty, 'uom', uom) order by line_no), '[]'::jsonb) from bom_lines where bom_id = $1").bind(bom).bind(revision).execute(&mut *c).await?;
    sqlx::query("delete from bom_lines where bom_id = $1").bind(bom).execute(&mut *c).await?;
    sqlx::query("insert into bom_lines (bom_id, line_no, item_id, qty, uom) select $1, line_no, item_id, qty, uom from engineering_change_lines where change_id = $2").bind(bom).bind(id).execute(&mut *c).await?;
    sqlx::query("update boms set revision = revision + 1, version = version + 1 where id = $1").bind(bom).execute(&mut *c).await?;
    sqlx::query("update engineering_changes set status = 'approved', revision = $2, version = version + 1 where id = $1").bind(id).bind(revision + 1).execute(&mut *c).await?;
    Ok(())
}
