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
    pub supply: Decimal,
    pub planned: Decimal,
    pub closing: Decimal,
}

pub fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

/// Month by month for anything with a forecast: orders use up the forecast rather than adding to it, whichever is the greater
/// is the demand, and what stock and what's on its way can't cover has to be made or bought. Overdue orders and supply count from the first month.
pub async fn plan(c: &mut PgConnection, from: NaiveDate, months: u32) -> Result<Vec<MonthPlan>> {
    let start = first_of_month(from);
    let end = start.checked_add_months(Months::new(months)).unwrap_or(start);
    let items = sqlx::query(
        "select i.id, i.sku, i.name, coalesce((select sum(b.qty) from stock_balances b where b.item_id = i.id), 0)::numeric as on_hand,
                (select b.id from boms b where b.item_id = i.id and b.active order by b.code limit 1) as bom
         from items i where i.active and exists (select 1 from demand_forecasts f where f.item_id = i.id and f.month >= $1 and f.month < $2) order by i.sku",
    )
    .bind(start)
    .bind(end)
    .fetch_all(&mut *c)
    .await?;
    let mut out = vec![];
    for it in &items {
        let item: Uuid = it.get("id");
        let per_month = |rows: Vec<sqlx::postgres::PgRow>| -> HashMap<NaiveDate, Decimal> { rows.iter().map(|r| (r.get::<NaiveDate, _>("m"), r.get::<Decimal, _>("q"))).collect() };
        let forecast = per_month(sqlx::query("select month as m, qty as q from demand_forecasts where item_id = $1").bind(item).fetch_all(&mut *c).await?);
        let orders = per_month(sqlx::query("select greatest(date_trunc('month', coalesce(l.due_date, o.due_date, o.date))::date, $2::date) as m, sum((l.qty - l.shipped_qty) * l.uom_factor)::numeric as q from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and not l.drop_ship and l.qty > l.shipped_qty group by 1").bind(item).bind(start).fetch_all(&mut *c).await?);
        let supply = per_month(sqlx::query(
            "select m, sum(q)::numeric as q from (
               select greatest(date_trunc('month', coalesce(l.due_date, o.due_date, o.date))::date, $2::date) as m, (l.qty - l.received_qty) * l.uom_factor as q from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and l.qty > l.received_qty and l.so_line_id is null
               union all select greatest(date_trunc('month', p.date)::date, $2::date), p.qty from production_orders p join boms b on b.id = p.bom_id where b.item_id = $1 and p.status = 'draft') x group by m",
        )
        .bind(item)
        .bind(start)
        .fetch_all(&mut *c)
        .await?);
        let mut balance: Decimal = it.get("on_hand");
        let mut month = start;
        while month < end {
            let (f, o, s) = (forecast.get(&month).copied().unwrap_or_default(), orders.get(&month).copied().unwrap_or_default(), supply.get(&month).copied().unwrap_or_default());
            let demand = f.max(o);
            let planned = (demand - balance - s).max(Decimal::ZERO);
            let closing = balance + s + planned - demand;
            out.push(MonthPlan { item, bom: it.get("bom"), sku: it.get("sku"), name: it.get("name"), month, opening: balance, forecast: f, orders: o, supply: s, planned, closing });
            balance = closing;
            month = month.checked_add_months(Months::new(1)).unwrap_or(end);
        }
    }
    Ok(out)
}

pub async fn master_schedule(c: &mut PgConnection, from: NaiveDate, months: u32) -> Result<Value> {
    let rows: Vec<Value> = plan(c, from, months)
        .await?
        .iter()
        .map(|p| json!({"sku": p.sku, "name": p.name, "month": p.month, "opening": p.opening, "forecast": p.forecast, "orders": p.orders, "supply": p.supply, "planned": p.planned, "closing": p.closing, "how": if p.planned.is_zero() { "" } else if p.bom.is_some() { "Make" } else { "Buy" }}))
        .collect();
    Ok(json!({"columns": [col("sku", "SKU", "text"), col("name", "Item", "text"), col("month", "Month", "date"), col("opening", "Opening", "qty"), col("forecast", "Forecast", "qty"), col("orders", "Orders", "qty"), col("supply", "Coming in", "qty"), col("planned", "Still needed", "qty"), col("how", "How", "text"), col("closing", "Closing", "qty")], "rows": rows}))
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
