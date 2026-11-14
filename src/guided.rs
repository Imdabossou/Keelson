//! Walking the warehouse by scanner: what to pick next and where, and putting away what has arrived.
//! Scans are checked against the shelf, so a wrong item or an empty bin is caught there rather than at the customer's.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, Query, State};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

/// Shipments waiting to be picked, most urgent first, with who has each.
pub async fn queue(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("inventory.read")?;
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (select s.id, s.number, s.date, b.name as customer, w.code as warehouse, o.priority, s.picker_id, u.name as picker,
                (select count(*) from shipment_lines l where l.shipment_id = s.id) as lines
         from shipments s join sales_orders o on o.id = s.order_id join business_accounts b on b.id = s.party_id join warehouses w on w.id = s.warehouse_id left join users u on u.id = s.picker_id
         where s.status = 'draft' and s.picked_at is null order by o.priority desc nulls last, s.date, s.number limit 200) x",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

/// What is left to pick on a shipment, in walking order. Kits are picked as their parts.
async fn tasks(c: &mut PgConnection, shipment: Uuid, warehouse: Uuid) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "with wanted as (
           select l.id as line_id, l.line_no, coalesce(k.component_id, l.item_id) as item_id, l.qty * o.uom_factor * coalesce(k.qty, 1) as qty
           from shipment_lines l join sales_order_lines o on o.id = l.order_line_id left join kit_components k on k.kit_id = l.item_id where l.shipment_id = $1),
         left_over as (
           select w.line_id, w.line_no, w.item_id, w.qty - coalesce((select sum(p.qty) from shipment_picks p where p.line_id = w.line_id and p.item_id = w.item_id), 0) as qty from wanted w)
         select to_jsonb(x) from (
           select t.line_id, t.item_id, i.sku, i.name, i.uom, i.tracking, t.qty, s.bin, s.lot, s.on_shelf, s.aisle
           from left_over t join items i on i.id = t.item_id
           left join lateral (
             select x.bin, x.lot, x.qty as on_shelf, n.aisle, n.pick_seq from stock_locations x left join bins n on n.warehouse_id = x.warehouse_id and n.code = x.bin
             where x.item_id = t.item_id and x.warehouse_id = $2 and x.qty > 0 order by x.expires_on nulls last, n.pick_seq nulls last, x.bin, x.lot limit 1) s on true
           where t.qty > 0 order by s.pick_seq nulls last, s.bin nulls last, i.sku, t.line_no) x",
    )
    .bind(shipment)
    .bind(warehouse)
    .fetch_all(&mut *c)
    .await?)
}

pub async fn next(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need("inventory.read")?;
    let mut tx = ctx.begin(&st).await?;
    let s = sqlx::query("select s.number, s.warehouse_id, b.name as customer, s.status, s.picked_at is not null as picked from shipments s join business_accounts b on b.id = s.party_id where s.id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let list = tasks(&mut tx, id, s.get("warehouse_id")).await?;
    tx.commit().await?;
    Ok(Json(json!({"number": s.get::<String, _>("number"), "customer": s.get::<String, _>("customer"), "status": s.get::<String, _>("status"), "next": list.first(), "left": list.len()})))
}

#[derive(Deserialize)]
pub struct Pick {
    pub bin: Option<String>,
    pub code: String,
    pub lot: Option<String>,
    pub qty: Option<Decimal>,
    pub scan_id: Option<Uuid>,
}

async fn seen(c: &mut PgConnection, scan: Option<Uuid>) -> Result<bool> {
    let Some(scan) = scan else { return Ok(false) };
    Ok(sqlx::query("insert into scan_receipts (scan_id) values ($1) on conflict do nothing").bind(scan).execute(&mut *c).await?.rows_affected() == 0)
}

/// One pick. The item has to be wanted, and that much has to be on that shelf.
pub async fn pick(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<Pick>) -> Result<Json<Value>> {
    ctx.need("inventory.post")?;
    let mut tx = ctx.begin(&st).await?;
    let s = sqlx::query("select status, warehouse_id, picker_id from shipments where id = $1 for update").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if s.get::<String, _>("status") != "draft" {
        return rule("That shipment has already gone.");
    }
    let wh: Uuid = s.get("warehouse_id");
    if seen(&mut tx, b.scan_id).await? {
        return Ok(Json(json!({"duplicate": true})));
    }
    let code = b.code.trim();
    let item = sqlx::query("select id, sku, tracking from items where barcode = $1 or sku = $1 order by (barcode = $1) desc nulls last limit 1").bind(code).fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule(format!("Nothing has the code {code}.")))?;
    let (item_id, sku): (Uuid, String) = (item.get("id"), item.get("sku"));
    let qty = b.qty.unwrap_or(Decimal::ONE);
    if qty <= Decimal::ZERO {
        return rule("The quantity must be greater than zero.");
    }
    let list = tasks(&mut tx, id, wh).await?;
    let line = list.iter().find(|t| t["item_id"].as_str() == Some(item_id.to_string().as_str()));
    let Some(line) = line else { return rule(format!("{sku} isn't needed on this shipment, or has all been picked.")) };
    let want: Decimal = line["qty"].to_string().trim_matches('"').parse().unwrap_or_default();
    if qty > want {
        return rule(format!("{sku}: only {} still to pick.", want.normalize()));
    }
    let line_id: Uuid = line["line_id"].as_str().and_then(|s| s.parse().ok()).ok_or(AppError::NotFound)?;
    let (use_bins, tracking): (bool, String) = (sqlx::query_scalar("select use_bins from warehouses where id = $1").bind(wh).fetch_one(&mut *tx).await?, item.get("tracking"));
    let bin = b.bin.as_deref().map(str::trim).unwrap_or("").to_string();
    let lot = b.lot.as_deref().map(str::trim).unwrap_or("").to_string();
    if use_bins && bin.is_empty() {
        return rule("Scan the bin first.");
    }
    if tracking != "none" && lot.is_empty() {
        return rule(format!("{sku}: scan the {} number.", if tracking == "serial" { "serial" } else { "lot" }));
    }
    if use_bins || tracking != "none" {
        // Already spoken for by other picks on shipments that haven't gone yet.
        let free: Decimal = sqlx::query_scalar(
            "select coalesce((select sum(x.qty) from stock_locations x where x.item_id = $1 and x.warehouse_id = $2 and ($3 = '' or x.bin = $3) and ($4 = '' or x.lot = $4)), 0)
                  - coalesce((select sum(p.qty) from shipment_picks p join shipments h on h.id = p.shipment_id where h.status = 'draft' and p.item_id = $1 and h.warehouse_id = $2 and ($3 = '' or p.bin = $3) and ($4 = '' or p.lot = $4)), 0)",
        )
        .bind(item_id)
        .bind(wh)
        .bind(&bin)
        .bind(&lot)
        .fetch_one(&mut *tx)
        .await?;
        if qty > free {
            let where_is: Vec<String> = sqlx::query_scalar("select bin from stock_locations where item_id = $1 and warehouse_id = $2 and qty > 0 order by expires_on nulls last, bin limit 3").bind(item_id).bind(wh).fetch_all(&mut *tx).await?;
            return rule(format!("{sku}: {} free there. {}", free.max(Decimal::ZERO).normalize(), if where_is.is_empty() { "None is in stock.".to_string() } else { format!("Try {}.", where_is.join(", ")) }));
        }
    }
    sqlx::query("insert into shipment_picks (shipment_id, line_id, item_id, bin, lot, qty, picked_by) values ($1,$2,$3,$4,$5,$6,$7)").bind(id).bind(line_id).bind(item_id).bind(&bin).bind(&lot).bind(qty).bind(&ctx.user_name).execute(&mut *tx).await?;
    if s.get::<Option<Uuid>, _>("picker_id").is_none() {
        sqlx::query("update shipments set picker_id = $2 where id = $1").bind(id).bind(ctx.user_id).execute(&mut *tx).await?;
    }
    // The shipment goes out from exactly what was picked, wherever a whole line came from one place.
    write_back(&mut tx, line_id).await?;
    let left = tasks(&mut tx, id, wh).await?;
    if left.is_empty() {
        sqlx::query("update shipments set picked_at = now(), version = version + 1 where id = $1").bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"sku": sku, "picked": qty, "left": left.len(), "next": left.first()})))
}

async fn write_back(c: &mut PgConnection, line: Uuid) -> Result<()> {
    let l = sqlx::query("select i.type, i.tracking, l.qty * o.uom_factor as qty from shipment_lines l join items i on i.id = l.item_id join sales_order_lines o on o.id = l.order_line_id where l.id = $1").bind(line).fetch_one(&mut *c).await?;
    if l.get::<String, _>("type") == "kit" {
        return Ok(());
    }
    let picks = sqlx::query("select bin, lot, sum(qty)::numeric as qty from shipment_picks where line_id = $1 group by bin, lot order by bin, lot").bind(line).fetch_all(&mut *c).await?;
    // Only a line that has been picked in full says where the whole of it came from.
    let done: Decimal = picks.iter().map(|p| p.get::<Decimal, _>("qty")).sum();
    if done < l.get::<Decimal, _>("qty") {
        return Ok(());
    }
    let bins: std::collections::HashSet<String> = picks.iter().map(|p| p.get("bin")).collect();
    let bin = if bins.len() == 1 { bins.into_iter().next().filter(|b| !b.is_empty()) } else { None };
    let serial = l.get::<String, _>("tracking") == "serial";
    let lots: Vec<String> = picks.iter().filter(|p| !p.get::<String, _>("lot").is_empty()).map(|p| if serial { p.get::<String, _>("lot") } else { format!("{}:{}", p.get::<String, _>("lot"), p.get::<Decimal, _>("qty").normalize()) }).collect();
    sqlx::query("update shipment_lines set bin = $2, lots = $3 where id = $1").bind(line).bind(bin).bind(if lots.is_empty() { None } else { Some(lots.join(",")) }).execute(&mut *c).await?;
    Ok(())
}

/// What's sitting in a receiving bin or the warehouse's default bin, and where it should go: beside the same item if it's already somewhere, or the first empty shelf.
pub async fn put_away_list(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("inventory.read")?;
    let wh: Option<Uuid> = q.get("warehouse_id").and_then(|s| s.parse().ok());
    let mut tx = ctx.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (
           select s.id, s.item_id, i.sku, i.name, s.warehouse_id, w.code as warehouse, s.bin, s.lot, s.qty,
                  coalesce(
                    (select o.bin from stock_locations o join bins b on b.warehouse_id = o.warehouse_id and b.code = o.bin where o.item_id = s.item_id and o.warehouse_id = s.warehouse_id and o.qty > 0 and not b.receiving and o.bin <> coalesce(w.default_bin, '') order by b.pick_seq nulls last, o.bin limit 1),
                    (select b.code from bins b where b.warehouse_id = s.warehouse_id and not b.receiving and b.code <> coalesce(w.default_bin, '') and not exists (select 1 from stock_locations o where o.warehouse_id = b.warehouse_id and o.bin = b.code and o.qty > 0) order by b.pick_seq nulls last, b.code limit 1)) as suggested
           from stock_locations s join items i on i.id = s.item_id join warehouses w on w.id = s.warehouse_id
           where s.qty > 0 and w.use_bins and ($1::uuid is null or s.warehouse_id = $1)
             and (s.bin = w.default_bin or exists (select 1 from bins b where b.warehouse_id = s.warehouse_id and b.code = s.bin and b.receiving))
           order by w.code, i.sku, s.lot limit 200) x",
    )
    .bind(wh)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

#[derive(Deserialize)]
pub struct Move {
    pub location_id: Uuid,
    pub to_bin: String,
    pub qty: Option<Decimal>,
    pub scan_id: Option<Uuid>,
}

/// Moves stock between shelves in one warehouse. Value doesn't change, so nothing reaches the ledger.
pub async fn move_stock(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Move>) -> Result<Json<Value>> {
    ctx.need("inventory.post")?;
    let mut tx = ctx.begin(&st).await?;
    let done = move_between(&mut tx, &ctx, &b).await?;
    tx.commit().await?;
    Ok(Json(done))
}

/// The move itself, in the caller's transaction.
pub async fn move_between(c: &mut PgConnection, ctx: &Ctx, b: &Move) -> Result<Value> {
    if seen(c, b.scan_id).await? {
        return Ok(json!({"duplicate": true}));
    }
    let s = sqlx::query("select item_id, warehouse_id, bin, lot, qty, expires_on from stock_locations where id = $1 for update").bind(b.location_id).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
    let (item, wh, from, lot, have): (Uuid, Uuid, String, String, Decimal) = (s.get("item_id"), s.get("warehouse_id"), s.get("bin"), s.get("lot"), s.get("qty"));
    let qty = b.qty.unwrap_or(have);
    let to = b.to_bin.trim();
    if qty <= Decimal::ZERO || qty > have {
        return rule(format!("There's {} here to move.", have.normalize()));
    }
    let known: bool = sqlx::query_scalar("select exists(select 1 from bins where warehouse_id = $1 and code = $2)").bind(wh).bind(to).fetch_one(&mut *c).await?;
    if !known {
        return rule(format!("Bin {to} doesn't exist in this warehouse."));
    }
    if to == from {
        return rule("It's already in that bin.");
    }
    let spoken: Decimal = sqlx::query_scalar("select coalesce(sum(p.qty), 0)::numeric from shipment_picks p join shipments h on h.id = p.shipment_id where h.status = 'draft' and p.item_id = $1 and h.warehouse_id = $2 and p.bin = $3 and p.lot = $4").bind(item).bind(wh).bind(&from).bind(&lot).fetch_one(&mut *c).await?;
    if qty > have - spoken {
        return rule(format!("{} of this has been picked for a shipment that hasn't gone yet.", spoken.normalize()));
    }
    sqlx::query("update stock_locations set qty = qty - $2 where id = $1").bind(b.location_id).bind(qty).execute(&mut *c).await?;
    sqlx::query("insert into stock_locations (item_id, warehouse_id, bin, lot, qty, expires_on) values ($1,$2,$3,$4,$5,$6) on conflict (tenant_id, item_id, warehouse_id, bin, lot) do update set qty = stock_locations.qty + $5").bind(item).bind(wh).bind(to).bind(&lot).bind(qty).bind(s.get::<Option<chrono::NaiveDate>, _>("expires_on")).execute(&mut *c).await?;
    sqlx::query("insert into bin_moves (item_id, warehouse_id, from_bin, to_bin, lot, qty, moved_by) values ($1,$2,$3,$4,$5,$6,$7)").bind(item).bind(wh).bind(&from).bind(to).bind(&lot).bind(qty).bind(&ctx.user_name).execute(&mut *c).await?;
    gl::audit(c, ctx, "stock_locations", Some(b.location_id), "moved", None, Some(&json!({"to": to, "qty": qty}))).await?;
    Ok(json!({"moved": qty, "to": to}))
}
