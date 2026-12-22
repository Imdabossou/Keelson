//! Stock ledger per item and warehouse, at moving average or standard cost, with lots, serials and bins.
//! Invariant: the value of all balances always equals the balance of the inventory accounts.
use crate::calc::{Tracking, issue_value, parse_allocations, round_dp};
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use crate::gl::{self, Journal, Line};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// Where on a document line the stock goes or comes from, and the kit it is a part of, if it is sold in one.
#[derive(Clone, Debug, Default)]
pub struct Loc {
    pub bin: Option<String>,
    pub lots: Option<String>,
    pub expires: Option<NaiveDate>,
    pub kit: Option<Uuid>,
}

#[derive(Clone, Debug)]
pub struct Alloc {
    pub bin: String,
    pub lot: String,
    pub qty: Decimal,
    pub expires: Option<NaiveDate>,
}

pub struct Received {
    /// What the stock is carried at.
    pub stock_value: Decimal,
    /// What was paid beyond that, for standard cost items. Goes to price variance.
    pub variance: Decimal,
}

pub struct Issued {
    pub value: Decimal,
    pub allocs: Vec<Alloc>,
}

struct ItemInfo {
    label: String,
    tracking: Tracking,
    standard: bool,
    fifo: bool,
    std_cost: Decimal,
}

async fn item_info(c: &mut PgConnection, item: Uuid) -> Result<ItemInfo> {
    let r = sqlx::query("select sku || ' ' || name as label, tracking, cost_method, std_cost from items where id = $1").bind(item).fetch_one(&mut *c).await?;
    let method: String = r.get("cost_method");
    Ok(ItemInfo {
        fifo: method == "fifo",
        label: r.get("label"),
        tracking: Tracking::parse(r.get("tracking")),
        standard: method == "standard",
        std_cost: r.get("std_cost"),
    })
}

async fn warehouse_bins(c: &mut PgConnection, wh: Uuid) -> Result<(bool, Option<String>)> {
    let r = sqlx::query("select use_bins, default_bin from warehouses where id = $1").bind(wh).fetch_one(&mut *c).await?;
    Ok((r.get("use_bins"), r.get("default_bin")))
}

async fn lock_balance(c: &mut PgConnection, item: Uuid, wh: Uuid) -> Result<(Decimal, Decimal)> {
    sqlx::query("insert into stock_balances (item_id, warehouse_id) values ($1,$2) on conflict (tenant_id, item_id, warehouse_id) do nothing")
        .bind(item)
        .bind(wh)
        .execute(&mut *c)
        .await?;
    let r = sqlx::query("select qty, value from stock_balances where item_id = $1 and warehouse_id = $2 for update").bind(item).bind(wh).fetch_one(&mut *c).await?;
    Ok((r.get("qty"), r.get("value")))
}

#[allow(clippy::too_many_arguments)]
async fn record(c: &mut PgConnection, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, after_q: Decimal, after_v: Decimal, source: &str, source_id: Option<Uuid>, adjusts: Option<Uuid>, kit: Option<Uuid>) -> Result<Uuid> {
    sqlx::query("update stock_balances set qty = $3, value = $4 where item_id = $1 and warehouse_id = $2").bind(item).bind(wh).bind(after_q).bind(after_v).execute(&mut *c).await?;
    Ok(sqlx::query_scalar("insert into stock_moves (item_id, warehouse_id, date, qty, value, qty_after, value_after, source, source_id, adjusts_move_id, kit_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) returning id")
        .bind(item)
        .bind(wh)
        .bind(date)
        .bind(qty)
        .bind(value)
        .bind(after_q)
        .bind(after_v)
        .bind(source)
        .bind(source_id)
        .bind(adjusts)
        .bind(kit)
        .fetch_one(&mut *c)
        .await?)
}

async fn record_lots(c: &mut PgConnection, mv: Uuid, allocs: &[Alloc], sign: Decimal) -> Result<()> {
    for a in allocs {
        sqlx::query("insert into stock_move_lots (move_id, bin, lot, qty) values ($1,$2,$3,$4)").bind(mv).bind(&a.bin).bind(&a.lot).bind(sign * a.qty).execute(&mut *c).await?;
    }
    Ok(())
}

async fn put_away(c: &mut PgConnection, item: Uuid, wh: Uuid, allocs: &[Alloc], serial: bool) -> Result<()> {
    for a in allocs {
        if serial {
            let there: bool = sqlx::query_scalar("select exists(select 1 from stock_locations where item_id = $1 and lot = $2 and qty > 0)").bind(item).bind(&a.lot).fetch_one(&mut *c).await?;
            if there {
                return rule(format!("Serial number {} is already in stock.", a.lot));
            }
        }
        sqlx::query(
            "insert into stock_locations (item_id, warehouse_id, bin, lot, qty, expires_on) values ($1,$2,$3,$4,$5,$6)
             on conflict (tenant_id, item_id, warehouse_id, bin, lot)
             do update set qty = stock_locations.qty + excluded.qty, expires_on = coalesce(excluded.expires_on, stock_locations.expires_on)",
        )
        .bind(item)
        .bind(wh)
        .bind(&a.bin)
        .bind(&a.lot)
        .bind(a.qty)
        .bind(a.expires)
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// Decides where incoming stock goes, from what the document line says.
async fn incoming_allocs(c: &mut PgConnection, item: &ItemInfo, wh: Uuid, qty: Decimal, loc: &Loc) -> Result<Vec<Alloc>> {
    let (use_bins, default_bin) = warehouse_bins(c, wh).await?;
    let bin = loc.bin.clone().filter(|s| !s.trim().is_empty()).or(default_bin).unwrap_or_default();
    if use_bins {
        if bin.is_empty() {
            return rule(format!("{}: choose a bin. This warehouse uses bins.", item.label));
        }
        let known: bool = sqlx::query_scalar("select exists(select 1 from bins where warehouse_id = $1 and code = $2)").bind(wh).bind(&bin).fetch_one(&mut *c).await?;
        if !known {
            return rule(format!("Bin {bin} does not exist in this warehouse."));
        }
    }
    if !use_bins && item.tracking == Tracking::None {
        return Ok(vec![]);
    }
    if item.tracking != Tracking::None && loc.lots.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return rule(format!("{}: enter the {} numbers.", item.label, if item.tracking == Tracking::Serial { "serial" } else { "lot" }));
    }
    let parsed = parse_allocations(loc.lots.as_deref().unwrap_or(""), qty, item.tracking).map_err(|e| crate::error::AppError::Rule(format!("{}: {e}", item.label)))?;
    Ok(parsed.into_iter().map(|(lot, qty)| Alloc { bin: bin.clone(), lot, qty, expires: loc.expires }).collect())
}

/// Finds the stock to take, soonest expiry first, and reduces it.
async fn pick(c: &mut PgConnection, item: &ItemInfo, item_id: Uuid, wh: Uuid, qty: Decimal, loc: &Loc) -> Result<Vec<Alloc>> {
    let (use_bins, _) = warehouse_bins(c, wh).await?;
    if !use_bins && item.tracking == Tracking::None {
        return Ok(vec![]);
    }
    let spec = loc.lots.as_deref().unwrap_or("").trim();
    if item.tracking == Tracking::Serial && spec.is_empty() {
        return rule(format!("{}: enter the serial numbers being issued.", item.label));
    }
    let wanted: Vec<(Option<String>, Decimal)> = if spec.is_empty() {
        vec![(None, qty)]
    } else {
        parse_allocations(spec, qty, item.tracking).map_err(|e| crate::error::AppError::Rule(format!("{}: {e}", item.label)))?.into_iter().map(|(l, q)| (Some(l), q)).collect()
    };
    let bin = loc.bin.clone().filter(|s| !s.trim().is_empty());
    let mut out = vec![];
    for (lot, mut need) in wanted {
        let rows = sqlx::query(
            "select id, bin, lot, qty, expires_on from stock_locations
             where item_id = $1 and warehouse_id = $2 and qty > 0 and ($3::text is null or lot = $3) and ($4::text is null or bin = $4)
             order by expires_on nulls last, lot, bin for update",
        )
        .bind(item_id)
        .bind(wh)
        .bind(&lot)
        .bind(&bin)
        .fetch_all(&mut *c)
        .await?;
        for r in &rows {
            if need <= Decimal::ZERO {
                break;
            }
            let take = need.min(r.get::<Decimal, _>("qty"));
            sqlx::query("update stock_locations set qty = qty - $2 where id = $1").bind(r.get::<Uuid, _>("id")).bind(take).execute(&mut *c).await?;
            out.push(Alloc { bin: r.get("bin"), lot: r.get("lot"), qty: take, expires: r.get("expires_on") });
            need -= take;
        }
        if need > Decimal::ZERO {
            let what = lot.map(|l| format!(" in lot or serial {l}")).unwrap_or_default();
            let wherebin = bin.as_ref().map(|b| format!(" in bin {b}")).unwrap_or_default();
            return rule(format!("Not enough stock of {}{what}{wherebin}: {} short.", item.label, need.normalize()));
        }
    }
    Ok(out)
}

/// Brings stock in. Standard cost items are carried at standard, with any difference reported as variance.
#[allow(clippy::too_many_arguments)]
pub async fn receive(c: &mut PgConnection, ctx: &Ctx, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, source: &str, source_id: Option<Uuid>, loc: &Loc) -> Result<Received> {
    let info = item_info(c, item).await?;
    let allocs = incoming_allocs(c, &info, wh, qty, loc).await?;
    receive_inner(c, ctx, item, &info, wh, date, qty, value, source, source_id, allocs, loc.kit).await
}

/// Brings in stock whose lots and bins are already known, as the far side of a transfer.
#[allow(clippy::too_many_arguments)]
pub async fn receive_transfer(c: &mut PgConnection, ctx: &Ctx, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, source: &str, source_id: Option<Uuid>, from: &[Alloc], to_bin: Option<&str>) -> Result<Received> {
    let info = item_info(c, item).await?;
    let (use_bins, default_bin) = warehouse_bins(c, wh).await?;
    let bin = to_bin.filter(|s| !s.trim().is_empty()).map(str::to_string).or(default_bin).unwrap_or_default();
    if use_bins && bin.is_empty() {
        return rule(format!("{}: choose the bin to transfer to.", info.label));
    }
    if use_bins {
        let known: bool = sqlx::query_scalar("select exists(select 1 from bins where warehouse_id = $1 and code = $2)").bind(wh).bind(&bin).fetch_one(&mut *c).await?;
        if !known {
            return rule(format!("Bin {bin} does not exist in that warehouse."));
        }
    }
    let allocs: Vec<Alloc> = if !use_bins && info.tracking == Tracking::None {
        vec![]
    } else if from.is_empty() {
        vec![Alloc { bin, lot: String::new(), qty, expires: None }]
    } else {
        from.iter().map(|a| Alloc { bin: bin.clone(), ..a.clone() }).collect()
    };
    receive_inner(c, ctx, item, &info, wh, date, qty, value, source, source_id, allocs, None).await
}

#[allow(clippy::too_many_arguments)]
async fn receive_inner(c: &mut PgConnection, ctx: &Ctx, item: Uuid, info: &ItemInfo, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, source: &str, source_id: Option<Uuid>, allocs: Vec<Alloc>, kit: Option<Uuid>) -> Result<Received> {
    put_away(c, item, wh, &allocs, info.tracking == Tracking::Serial).await?;
    let stock_value = if info.standard { round_dp(qty * info.std_cost, ctx.base_dp) } else { value };
    let (q, v) = lock_balance(c, item, wh).await?;
    let mv = record(c, item, wh, date, qty, stock_value, q + qty, v + stock_value, source, source_id, None, kit).await?;
    record_lots(c, mv, &allocs, Decimal::ONE).await?;
    if info.fifo {
        sqlx::query("insert into stock_layers (item_id, warehouse_id, date, qty_left, value_left) values ($1,$2,$3,$4,$5)").bind(item).bind(wh).bind(date).bind(qty).bind(stock_value).execute(&mut *c).await?;
    } else if !info.standard {
        recost_if_backdated(c, ctx, item, wh, date).await?;
    }
    Ok(Received { stock_value, variance: value - stock_value })
}

/// Takes stock out at its carrying cost and returns the value removed. Refuses to go negative.
#[allow(clippy::too_many_arguments)]
pub async fn issue(c: &mut PgConnection, ctx: &Ctx, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, source: &str, source_id: Option<Uuid>, loc: &Loc) -> Result<Issued> {
    let info = item_info(c, item).await?;
    let (q, v) = lock_balance(c, item, wh).await?;
    if qty > q {
        return rule(format!("Not enough stock of {}: need {}, have {} at this warehouse.", info.label, qty.normalize(), q.normalize()));
    }
    let allocs = pick(c, &info, item, wh, qty, loc).await?;
    let value = if info.fifo { consume_layers(c, item, wh, qty, ctx.base_dp).await? } else { issue_value(q, v, qty, ctx.base_dp) };
    let mv = record(c, item, wh, date, -qty, -value, q - qty, v - value, source, source_id, None, loc.kit).await?;
    record_lots(c, mv, &allocs, Decimal::NEGATIVE_ONE).await?;
    if !info.standard && !info.fifo {
        recost_if_backdated(c, ctx, item, wh, date).await?;
    }
    Ok(Issued { value, allocs })
}

/// Takes stock from the oldest layers first. Emptying a layer takes all its value, so rounding leaves nothing behind.
async fn consume_layers(c: &mut PgConnection, item: Uuid, wh: Uuid, qty: Decimal, dp: u32) -> Result<Decimal> {
    let layers = sqlx::query("select id, qty_left, value_left from stock_layers where item_id = $1 and warehouse_id = $2 and qty_left > 0 order by date, created_at, id for update").bind(item).bind(wh).fetch_all(&mut *c).await?;
    let mut need = qty;
    let mut value = Decimal::ZERO;
    for l in &layers {
        if need <= Decimal::ZERO {
            break;
        }
        let (left, val): (Decimal, Decimal) = (l.get("qty_left"), l.get("value_left"));
        let take = need.min(left);
        let part = issue_value(left, val, take, dp);
        sqlx::query("update stock_layers set qty_left = qty_left - $2, value_left = value_left - $3 where id = $1").bind(l.get::<Uuid, _>("id")).bind(take).bind(part).execute(&mut *c).await?;
        value += part;
        need -= take;
    }
    Ok(value)
}

/// Adds value to stock with no change in quantity, as landed cost or a standard cost change does.
pub async fn adjust_value(c: &mut PgConnection, item: Uuid, wh: Uuid, date: NaiveDate, delta: Decimal, source: &str, source_id: Option<Uuid>) -> Result<()> {
    let (q, v) = lock_balance(c, item, wh).await?;
    record(c, item, wh, date, Decimal::ZERO, delta, q, v + delta, source, source_id, None, None).await?;
    // For FIFO, it stays with the newest goods, which are the likeliest to be those it belongs to.
    if item_info(c, item).await?.fifo {
        let newest: Option<Uuid> = sqlx::query_scalar("select id from stock_layers where item_id = $1 and warehouse_id = $2 and qty_left > 0 order by date desc, created_at desc limit 1").bind(item).bind(wh).fetch_optional(&mut *c).await?;
        if let Some(id) = newest {
            sqlx::query("update stock_layers set value_left = value_left + $2 where id = $1").bind(id).bind(delta).execute(&mut *c).await?;
        }
    }
    Ok(())
}

/// A movement dated before later ones changes what those later issues should have cost. This replays the
/// item's history in date order, records the difference on each affected issue, and books the total to cost of sales.
async fn recost_if_backdated(c: &mut PgConnection, ctx: &Ctx, item: Uuid, wh: Uuid, date: NaiveDate) -> Result<()> {
    let later: bool = sqlx::query_scalar("select exists(select 1 from stock_moves where item_id = $1 and warehouse_id = $2 and date > $3)").bind(item).bind(wh).bind(date).fetch_one(&mut *c).await?;
    if !later {
        return Ok(());
    }
    // A correction belongs to the movement it corrects, whatever date it was booked on. Counted by its own
    // date, one made for a later issue would be in the opening value here and in that issue's cost below.
    let open = sqlx::query(
        "select coalesce(sum(m.qty),0)::numeric as q,
                coalesce(sum(m.value + coalesce((select sum(a.value) from stock_moves a where a.adjusts_move_id = m.id), 0)),0)::numeric as v
         from stock_moves m where m.item_id = $1 and m.warehouse_id = $2 and m.date < $3 and m.adjusts_move_id is null",
    )
        .bind(item)
        .bind(wh)
        .bind(date)
        .fetch_one(&mut *c)
        .await?;
    let (mut q, mut v): (Decimal, Decimal) = (open.get("q"), open.get("v"));
    let moves = sqlx::query(
        "select m.id, m.qty, m.value + coalesce((select sum(a.value) from stock_moves a where a.adjusts_move_id = m.id), 0) as eff
         from stock_moves m where m.item_id = $1 and m.warehouse_id = $2 and m.date >= $3 and m.adjusts_move_id is null order by m.date, m.created_at, m.id",
    )
    .bind(item)
    .bind(wh)
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    let mut total = Decimal::ZERO;
    let mut corrections = vec![];
    let mut last_issue = None;
    for m in &moves {
        let (qty, eff): (Decimal, Decimal) = (m.get("qty"), m.get("eff"));
        if qty >= Decimal::ZERO {
            q += qty;
            v += eff;
        } else {
            let out = -qty;
            last_issue = Some(m.get::<Uuid, _>("id"));
            if out > q {
                // Stock was short at that point in the replay: leave its cost alone rather than invent one.
                q -= out;
                v += eff;
            } else {
                let correct = -issue_value(q, v, out, ctx.base_dp);
                let delta = correct - eff;
                if !delta.is_zero() {
                    corrections.push((m.get::<Uuid, _>("id"), delta));
                    total += delta;
                }
                q -= out;
                v += correct;
            }
        }
        // Coming back from short, a guessed cost can leave value with nothing to hold it. That belongs in the
        // cost of what went out last, so everything received is expensed once and an empty location holds nothing.
        if q.is_zero() && !v.is_zero()
            && let Some(id) = last_issue
        {
            corrections.push((id, -v));
            total -= v;
            v = Decimal::ZERO;
        }
    }
    if total.is_zero() && corrections.is_empty() {
        return Ok(());
    }
    let (bq, bv) = lock_balance(c, item, wh).await?;
    let mut running = bv;
    for (id, delta) in &corrections {
        running += *delta;
        record(c, item, wh, date, Decimal::ZERO, *delta, bq, running, "recost", Some(*id), Some(*id), None).await?;
    }
    if total.is_zero() {
        return Ok(());
    }
    let inv = crate::orders::item_gl(c, item, "inventory_account_id", "inventory").await?;
    let cogs = crate::orders::item_gl(c, item, "cogs_account_id", "cogs").await?;
    gl::post(c, ctx, Journal { date, description: "Cost correction for a backdated stock movement".into(), source: "stock_moves", source_id: None, lines: vec![Line::new(inv, total), Line::new(cogs, -total)] }).await?;
    Ok(())
}
