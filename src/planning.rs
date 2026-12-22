//! Looking ahead and looking inside: what a thing costs to make, where it's used, what to make when, and taking it apart again.
use crate::calc::round_dp;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use crate::gl::{self, Journal, Line};
use crate::orders;
use crate::stock;
use chrono::{Datelike, Months, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// What one unit costs on the books now: its standard, its average, or failing those what was last paid.
async fn held_cost(c: &mut PgConnection, item: Uuid) -> Result<Decimal> {
    let r = sqlx::query(
        "select i.cost_method, i.std_cost, i.last_cost, coalesce((select sum(b.value) from stock_balances b where b.item_id = i.id), 0)::numeric as value, coalesce((select sum(b.qty) from stock_balances b where b.item_id = i.id), 0)::numeric as qty from items i where i.id = $1",
    )
    .bind(item)
    .fetch_one(&mut *c)
    .await?;
    let (value, qty): (Decimal, Decimal) = (r.get("value"), r.get("qty"));
    Ok(match r.get::<String, _>("cost_method").as_str() {
        "standard" => r.get::<Option<Decimal>, _>("std_cost").unwrap_or_default(),
        _ if qty > Decimal::ZERO => value / qty,
        _ => r.get("last_cost"),
    })
}

#[derive(Default, Clone, Copy)]
pub struct Rollup {
    pub material: Decimal,
    pub labour: Decimal,
    pub overhead: Decimal,
    pub outside: Decimal,
}

impl Rollup {
    pub fn total(&self) -> Decimal {
        self.material + self.labour + self.overhead + self.outside
    }
}

/// The cost of one unit from a bill of material, going down through anything it makes itself.
/// A bill that ends up containing itself counts what's on the books at that point, so it can't go round for ever.
pub async fn rollup(c: &mut PgConnection, bom: Uuid, path: &mut HashSet<Uuid>) -> Result<Rollup> {
    let output: Decimal = sqlx::query_scalar("select output_qty from boms where id = $1").bind(bom).fetch_one(&mut *c).await?;
    path.insert(bom);
    let parts = sqlx::query("select l.item_id, l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) as qty, (select b.id from boms b where b.item_id = l.item_id and b.active order by b.code limit 1) as own_bom from bom_lines l where l.bom_id = $1 order by l.line_no").bind(bom).fetch_all(&mut *c).await?;
    let mut out = Rollup::default();
    for p in &parts {
        let per_unit = p.get::<Decimal, _>("qty") / output;
        let cost = match p.get::<Option<Uuid>, _>("own_bom").filter(|b| !path.contains(b)) {
            Some(sub) => Box::pin(rollup(c, sub, path)).await?.total(),
            None => held_cost(c, p.get("item_id")).await?,
        };
        out.material += per_unit * cost;
    }
    path.remove(&bom);
    let steps = sqlx::query("select r.setup_hours, r.run_hours_per_unit, coalesce(r.unit_cost, 0) as unit_cost, w.labor_rate, w.overhead_rate from routing_steps r join work_centers w on w.id = r.work_center_id where r.bom_id = $1").bind(bom).fetch_all(&mut *c).await?;
    for s in &steps {
        // Setting up once is shared across a normal batch.
        let hours = s.get::<Decimal, _>("setup_hours") / output + s.get::<Decimal, _>("run_hours_per_unit");
        out.labour += hours * s.get::<Decimal, _>("labor_rate");
        out.overhead += hours * s.get::<Decimal, _>("overhead_rate");
        out.outside += s.get::<Decimal, _>("unit_cost");
    }
    Ok(out)
}

pub async fn bom_costs(c: &mut PgConnection) -> Result<Value> {
    let boms = sqlx::query("select b.id, b.code, b.item_id, i.sku, i.name from boms b join items i on i.id = b.item_id where b.active order by b.code").fetch_all(&mut *c).await?;
    let mut rows = vec![];
    for b in &boms {
        let r = rollup(c, b.get("id"), &mut HashSet::new()).await?;
        let held = held_cost(c, b.get("item_id")).await?;
        let money = |d: Decimal| round_dp(d, 4);
        rows.push(json!({"bom": b.get::<String, _>("code"), "sku": b.get::<String, _>("sku"), "name": b.get::<String, _>("name"), "material": money(r.material), "labour": money(r.labour), "overhead": money(r.overhead), "outside": money(r.outside), "unit_cost": money(r.total()), "held": money(held), "difference": money(r.total() - held)}));
    }
    Ok(json!({"columns": [col("bom", "Bill", "text"), col("sku", "SKU", "text"), col("name", "Item", "text"), col("material", "Materials", "money"), col("labour", "Labour", "money"), col("overhead", "Overhead", "money"), col("outside", "Outside work", "money"), col("unit_cost", "Cost to make one", "money"), col("held", "On the books at", "money"), col("difference", "Difference", "money")], "rows": rows}))
}

fn col(key: &str, label: &str, kind: &str) -> Value {
    json!({"key": key, "label": label, "kind": kind})
}

/// Everything an item goes into, however deep, and how many of it each one takes.
pub async fn where_used(c: &mut PgConnection, item: Uuid) -> Result<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "with recursive up as (
           select b.id as bom, b.code, b.item_id as parent, b.active, 1 as level, l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) / b.output_qty as each, array[b.id] as seen
           from bom_lines l join boms b on b.id = l.bom_id where l.item_id = $1
           union all
           select b.id, b.code, b.item_id, b.active, up.level + 1, up.each * l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) / b.output_qty, up.seen || b.id
           from up join bom_lines l on l.item_id = up.parent join boms b on b.id = l.bom_id where not b.id = any(up.seen))
         select to_jsonb(x) from (select up.level, up.code as bom, i.sku, i.name, round(up.each, 6) as each, up.active from up join items i on i.id = up.parent order by up.level, up.code) x",
    )
    .bind(item)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("level", "Level", "qty"), col("bom", "Bill", "text"), col("sku", "SKU", "text"), col("name", "Goes into", "text"), col("each", "Needed for one", "decimal"), col("active", "In use", "text")], "rows": rows}))
}

pub struct MonthPlan {
    pub item: Uuid,
    pub bom: Option<Uuid>,
    pub sku: String,
    pub name: String,
    pub month: NaiveDate,
    pub opening: Decimal,
    pub forecast: Decimal,
    pub orders: Decimal,
    /// Needed to make what is planned, or already on order, further up: parts for things, not things for customers.
    pub dependent: Decimal,
    pub supply: Decimal,
    pub planned: Decimal,
    pub closing: Decimal,
    /// How far down the bills of material: 0 is something forecast for sale.
    pub level: usize,
    /// The shortest time a vendor takes to deliver it, where one is on file.
    pub lead_days: Option<i32>,
}

pub fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

/// Month by month for anything with a forecast, and for everything that goes into it, level by level. Orders use up
/// the forecast rather than adding to it, whichever is the greater is the demand, and what stock and what's on its
/// way can't cover has to be made or bought. What has to be made needs its parts in the same month, so the need
/// passes down each bill of material until it reaches what is bought. Overdue orders and supply count from the first month.
pub async fn plan(c: &mut PgConnection, from: NaiveDate, months: u32) -> Result<Vec<MonthPlan>> {
    let start = first_of_month(from);
    let end = start.checked_add_months(Months::new(months)).unwrap_or(start);
    let forecast_items: Vec<Uuid> = sqlx::query_scalar("select distinct f.item_id from demand_forecasts f join items i on i.id = f.item_id where i.active and f.month >= $1 and f.month < $2").bind(start).bind(end).fetch_all(&mut *c).await?;
    // Each made item's bill: the one in use, first by code, as everywhere else.
    let edges = sqlx::query(
        "select b.item_id as parent, b.id as bom, l.item_id as part, sum(l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) / b.output_qty)::numeric as each
         from boms b join bom_lines l on l.bom_id = b.id
         where b.id = (select x.id from boms x where x.item_id = b.item_id and x.active order by x.code limit 1) group by b.item_id, b.id, l.item_id",
    )
    .fetch_all(&mut *c)
    .await?;
    let mut parts_of: HashMap<Uuid, Vec<(Uuid, Decimal)>> = HashMap::new();
    let mut bom_of: HashMap<Uuid, Uuid> = HashMap::new();
    for e in &edges {
        parts_of.entry(e.get("parent")).or_default().push((e.get("part"), e.get("each")));
        bom_of.insert(e.get("parent"), e.get("bom"));
    }
    // An item is planned after everything it goes into, so its level is the deepest place it is found. A bill that
    // ends up inside itself stops at eight levels, not for ever.
    let mut level: HashMap<Uuid, usize> = forecast_items.iter().map(|i| (*i, 0)).collect();
    let mut frontier: Vec<Uuid> = forecast_items.clone();
    for depth in 1..=8 {
        let mut next = vec![];
        for parent in &frontier {
            for (part, _) in parts_of.get(parent).into_iter().flatten() {
                if level.get(part).is_none_or(|l| *l < depth) {
                    level.insert(*part, depth);
                    next.push(*part);
                }
            }
        }
        frontier = next;
    }
    // Parts that production orders already raised are waiting for, by the month the order is for.
    let committed = sqlx::query(
        "select bl.item_id, greatest(date_trunc('month', coalesce(p.start_date, p.due_date, p.date))::date, $1::date) as m,
                sum(bl.qty * coalesce(ks_unit_factor(bl.item_id, bl.uom), 1) * (p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) / bm.output_qty)::numeric as q
         from production_orders p join boms bm on bm.id = p.bom_id join bom_lines bl on bl.bom_id = bm.id where p.status = 'draft' group by 1, 2",
    )
    .bind(start)
    .fetch_all(&mut *c)
    .await?;
    let mut dependent: HashMap<(Uuid, NaiveDate), Decimal> = HashMap::new();
    for r in &committed {
        *dependent.entry((r.get("item_id"), r.get("m"))).or_default() += r.get::<Decimal, _>("q");
    }
    let mut order: Vec<(usize, Uuid)> = level.iter().map(|(i, l)| (*l, *i)).collect();
    order.sort();
    let mut out = vec![];
    for (lvl, item) in order {
        let it = sqlx::query(
            "select i.sku, i.name, i.type, coalesce((select sum(b.qty) from stock_balances b where b.item_id = i.id), 0)::numeric as on_hand,
                    (select min(v.lead_days) from vendor_items v where v.item_id = i.id and v.lead_days is not null) as lead
             from items i where i.id = $1 and i.active",
        )
        .bind(item)
        .fetch_optional(&mut *c)
        .await?;
        let Some(it) = it.filter(|i| i.get::<String, _>("type") == "stock" || forecast_items.contains(&item)) else { continue };
        let per_month = |rows: Vec<sqlx::postgres::PgRow>| -> HashMap<NaiveDate, Decimal> { rows.iter().map(|r| (r.get::<NaiveDate, _>("m"), r.get::<Decimal, _>("q"))).collect() };
        let forecast = per_month(sqlx::query("select month as m, qty as q from demand_forecasts where item_id = $1").bind(item).fetch_all(&mut *c).await?);
        let orders = per_month(sqlx::query("select greatest(date_trunc('month', coalesce(l.due_date, o.due_date, o.date))::date, $2::date) as m, sum((l.qty - l.shipped_qty) * l.uom_factor)::numeric as q from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and not l.drop_ship and l.qty > l.shipped_qty group by 1").bind(item).bind(start).fetch_all(&mut *c).await?);
        let supply = per_month(sqlx::query(
            "select m, sum(q)::numeric as q from (
               select greatest(date_trunc('month', coalesce(l.due_date, o.due_date, o.date))::date, $2::date) as m, (l.qty - l.received_qty) * l.uom_factor as q from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and l.qty > l.received_qty and l.so_line_id is null
               union all select greatest(date_trunc('month', coalesce(p.due_date, p.date))::date, $2::date), (p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) from production_orders p join boms b on b.id = p.bom_id where b.item_id = $1 and p.status = 'draft') x group by m",
        )
        .bind(item)
        .bind(start)
        .fetch_all(&mut *c)
        .await?);
        // Something only ever a part, with nothing asking for it in these months, has nothing to show.
        let wanted = forecast_items.contains(&item) || (0..months).filter_map(|n| start.checked_add_months(Months::new(n))).any(|m| !dependent.get(&(item, m)).copied().unwrap_or_default().is_zero());
        if !wanted {
            continue;
        }
        let bom = bom_of.get(&item).copied();
        let mut balance: Decimal = it.get("on_hand");
        let mut month = start;
        while month < end {
            let (f, o, s) = (forecast.get(&month).copied().unwrap_or_default(), orders.get(&month).copied().unwrap_or_default(), supply.get(&month).copied().unwrap_or_default());
            let dep = dependent.get(&(item, month)).copied().unwrap_or_default();
            let demand = f.max(o) + dep;
            let planned = (demand - balance - s).max(Decimal::ZERO);
            let closing = balance + s + planned - demand;
            // What is planned here will need its own parts, in the same month.
            if !planned.is_zero() && lvl < 8 {
                for (part, each) in parts_of.get(&item).into_iter().flatten() {
                    *dependent.entry((*part, month)).or_default() += planned * *each;
                }
            }
            out.push(MonthPlan { item, bom, sku: it.get("sku"), name: it.get("name"), month, opening: balance, forecast: f, orders: o, dependent: dep, supply: s, planned, closing, level: lvl, lead_days: it.get("lead") });
            balance = closing;
            month = month.checked_add_months(Months::new(1)).unwrap_or(end);
        }
    }
    // Forecast items first, then each level of parts, each by SKU.
    out.sort_by(|a, b| (a.level, &a.sku, a.month).cmp(&(b.level, &b.sku, b.month)));
    Ok(out)
}

pub async fn master_schedule(c: &mut PgConnection, from: NaiveDate, months: u32) -> Result<Value> {
    let rows: Vec<Value> = plan(c, from, months)
        .await?
        .iter()
        .map(|p| {
            let buy = !p.planned.is_zero() && p.bom.is_none();
            // Something bought has to be ordered its lead time before the month it is needed in.
            let order_by = p.lead_days.filter(|_| buy).map(|d| p.month - chrono::Duration::days(i64::from(d)));
            json!({"level": p.level, "sku": p.sku, "name": p.name, "month": p.month, "opening": p.opening, "forecast": p.forecast, "orders": p.orders, "dependent": p.dependent, "supply": p.supply, "planned": p.planned, "closing": p.closing,
                "how": if p.planned.is_zero() { "" } else if p.bom.is_some() { "Make" } else { "Buy" }, "order_by": order_by})
        })
        .collect();
    Ok(json!({"columns": [col("level", "Level", "qty"), col("sku", "SKU", "text"), col("name", "Item", "text"), col("month", "Month", "date"), col("opening", "Opening", "qty"), col("forecast", "Forecast", "qty"), col("orders", "Orders", "qty"), col("dependent", "For what is made", "qty"), col("supply", "Coming in", "qty"), col("planned", "Still needed", "qty"), col("how", "How", "text"), col("order_by", "Order by", "date"), col("closing", "Closing", "qty")], "rows": rows}))
}

/// Turns what the schedule says still has to be made into draft production orders. Running it again adds nothing,
/// since those drafts now count as coming in.
pub async fn plan_production(c: &mut PgConnection, ctx: &Ctx, from: NaiveDate, months: u32, warehouse: Uuid) -> Result<String> {
    let r = crate::crud::res("production_orders")?;
    let mut made = 0;
    let mut buy = 0;
    for p in plan(c, from, months).await?.iter().filter(|p| !p.planned.is_zero()) {
        let Some(bom) = p.bom else {
            buy += 1;
            continue;
        };
        let Value::Object(body) = json!({"bom_id": bom, "qty": p.planned.to_string(), "warehouse_id": warehouse, "date": p.month}) else { continue };
        crate::crud::create_record(c, ctx, r, body).await?;
        made += 1;
    }
    Ok(format!("Created {made} draft production orders. {buy} months need buying instead: see the master schedule."))
}

/// Takes finished goods apart. Their value on the books moves to the parts, shared by what each part is worth,
/// so nothing is gained or lost in the ledger. Parts come back at what's in the bill.
pub async fn release_disassembly(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let d = sqlx::query("select x.number, x.status, x.date, x.qty, x.warehouse_id, x.bom_id, b.item_id, b.output_qty, i.type from disassemblies x join boms b on b.id = x.bom_id join items i on i.id = b.item_id where x.id = $1 for update of x").bind(id).fetch_one(&mut *c).await?;
    if d.get::<String, _>("status") != "draft" {
        return rule("Only a draft can be released.");
    }
    if d.get::<String, _>("type") != "stock" {
        return rule("Only a stock item can be taken apart.");
    }
    let (number, date, qty, wh, item): (String, NaiveDate, Decimal, Uuid, Uuid) = (d.get("number"), d.get("date"), d.get("qty"), d.get("warehouse_id"), d.get("item_id"));
    let parts = sqlx::query("select l.item_id, l.qty * coalesce(ks_unit_factor(l.item_id, l.uom), 1) * $2 / $3 as qty, i.type from bom_lines l join items i on i.id = l.item_id where l.bom_id = $1 and i.type = 'stock' order by l.line_no, l.id").bind(d.get::<Uuid, _>("bom_id")).bind(qty).bind(d.get::<Decimal, _>("output_qty")).fetch_all(&mut *c).await?;
    if parts.is_empty() {
        return rule("This bill has no stock parts to get back.");
    }
    let value = stock::issue(c, ctx, item, wh, date, qty, "disassemblies", Some(id), &stock::Loc::default()).await?.value;
    let mut lines = vec![Line::new(orders::item_gl(c, item, "inventory_account_id", "inventory").await?, -value).desc(number.clone())];
    let mut worth = vec![];
    for p in &parts {
        worth.push(held_cost(c, p.get("item_id")).await? * p.get::<Decimal, _>("qty"));
    }
    let total: Decimal = worth.iter().sum();
    let count = Decimal::from(parts.len() as u64);
    let mut left = value;
    for (i, p) in parts.iter().enumerate() {
        let part: Uuid = p.get("item_id");
        let share = if i + 1 == parts.len() {
            left
        } else if total.is_zero() {
            round_dp(value / count, ctx.base_dp)
        } else {
            round_dp(value * worth[i] / total, ctx.base_dp)
        };
        left -= share;
        let got = stock::receive(c, ctx, part, wh, date, p.get("qty"), share, "disassemblies", Some(id), &stock::Loc::default()).await?;
        lines.push(Line::new(orders::item_gl(c, part, "inventory_account_id", "inventory").await?, got.stock_value).desc(number.clone()));
        lines.push(Line::new(gl::default_account(c, "ppv").await?, got.variance).desc(format!("Standard cost variance {number}")));
    }
    let j = gl::post(c, ctx, Journal { date, description: format!("Taken apart {number}"), source: "disassemblies", source_id: Some(id), lines }).await?;
    sqlx::query("update disassemblies set status = 'released', value = $2, journal_id = $3, version = version + 1 where id = $1").bind(id).bind(value).bind(j).execute(&mut *c).await?;
    Ok(())
}

/// How many hours a work center has on each day of the week. Its shifts if it has any, or else its usual day on the company's working days.
pub struct Capacity {
    days_off: HashSet<NaiveDate>,
    by_weekday: [Decimal; 8],
}

impl Capacity {
    pub async fn load(c: &mut PgConnection, center: Uuid, per_day: Decimal, from: NaiveDate) -> Result<Self> {
        let days_off: HashSet<NaiveDate> = sqlx::query_scalar("select date from non_working_days where date >= $1").bind(from).fetch_all(&mut *c).await?.into_iter().collect();
        let shifts = sqlx::query("select weekday, sum(hours)::numeric as h from work_center_shifts where work_center_id = $1 group by weekday").bind(center).fetch_all(&mut *c).await?;
        let mut by_weekday = [Decimal::ZERO; 8];
        if shifts.is_empty() {
            let working: Vec<i32> = sqlx::query_scalar("select working_days from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
            for d in working {
                by_weekday[d as usize] = per_day;
            }
        } else {
            for s in &shifts {
                by_weekday[s.get::<i32, _>("weekday") as usize] = s.get("h");
            }
        }
        Ok(Capacity { days_off, by_weekday })
    }
    pub fn on(&self, day: NaiveDate) -> Decimal {
        if self.days_off.contains(&day) { Decimal::ZERO } else { self.by_weekday[day.weekday().number_from_monday() as usize] }
    }
}
