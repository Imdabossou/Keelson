//! When goods could be promised for, and the board that shows what each work center is doing day by day.
//! Both only read: nothing is booked or reserved by asking.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::Result;
use axum::Json;
use axum::extract::{Query, State};
use chrono::{Duration, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

fn col(key: &str, label: &str, kind: &str) -> Value {
    json!({"key": key, "label": label, "kind": kind})
}

/// On hand, less what open sales orders and open production orders already need.
async fn free_now(c: &mut PgConnection, item: Uuid) -> Result<Decimal> {
    Ok(sqlx::query_scalar(
        "select coalesce((select sum(b.qty) from stock_balances b where b.item_id = $1), 0)
              - coalesce((select sum((l.qty - l.shipped_qty) * l.uom_factor) from sales_order_lines l join sales_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and not l.drop_ship), 0)
              - coalesce((select sum((l.qty - l.shipped_qty) * l.uom_factor * k.qty) from sales_order_lines l join sales_orders o on o.id = l.order_id join kit_components k on k.kit_id = l.item_id where k.component_id = $1 and o.status = 'open' and not l.drop_ship), 0)
              - coalesce((select sum(bl.qty * coalesce(ks_unit_factor(bl.item_id, bl.uom), 1) * (p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) / bm.output_qty) from production_orders p join boms bm on bm.id = p.bom_id join bom_lines bl on bl.bom_id = bm.id where bl.item_id = $1 and p.status = 'draft'), 0)",
    )
    .bind(item)
    .fetch_one(&mut *c)
    .await?)
}

/// What is already on its way, soonest first: open purchase order lines and open production orders.
async fn coming(c: &mut PgConnection, item: Uuid) -> Result<Vec<(NaiveDate, Decimal, String)>> {
    let rows = sqlx::query(
        "select * from (
           select coalesce(l.due_date, o.due_date, o.date) as day, (l.qty - l.received_qty) * l.uom_factor as qty, 'purchase order ' || o.number as what
           from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = $1 and o.status = 'open' and l.so_line_id is null and l.qty > l.received_qty
           union all
           select coalesce(p.end_date, p.due_date, p.date), (p.qty - coalesce(p.good_qty, 0) - p.scrap_qty), 'production order ' || p.number
           from production_orders p join boms bm on bm.id = p.bom_id where bm.item_id = $1 and p.status = 'draft') x order by day, what",
    )
    .bind(item)
    .fetch_all(&mut *c)
    .await?;
    Ok(rows.iter().map(|r| (r.get("day"), r.get("qty"), r.get("what"))).collect())
}

/// When a quantity made on a bill of material would come off its last step, if work began on a date and took the
/// earliest free hours at each work center. Books nothing. None when the bill has no routing: it takes no time here.
async fn trial_finish(c: &mut PgConnection, bom: Uuid, qty: Decimal, start: NaiveDate) -> Result<Option<NaiveDate>> {
    let steps = sqlx::query("select work_center_id, setup_hours + run_hours_per_unit * $2 as hours from routing_steps where bom_id = $1 order by seq, id").bind(bom).bind(qty).fetch_all(&mut *c).await?;
    if steps.is_empty() {
        return Ok(None);
    }
    // Hours this trial has taken itself, so two steps at one center do not share the same free hour.
    let mut taken: HashMap<(Uuid, NaiveDate), Decimal> = HashMap::new();
    let mut next = start;
    for s in &steps {
        let hours: Decimal = s.get("hours");
        let group = sqlx::query("select x.id, x.hours_per_day from work_centers x join work_centers me on me.id = $1 where x.id = $1 or (me.group_code is not null and x.group_code = me.group_code) order by x.id = $1 desc, x.code").bind(s.get::<Uuid, _>("work_center_id")).fetch_all(&mut *c).await?;
        let mut best: Option<Placed> = None;
        for g in &group {
            let center: Uuid = g.get("id");
            let rows = sqlx::query("select date, sum(hours) as h from work_center_load where work_center_id = $1 and date >= $2 group by date").bind(center).bind(next).fetch_all(&mut *c).await?;
            let booked: HashMap<NaiveDate, Decimal> = rows.iter().map(|r| (r.get("date"), r.get("h"))).collect();
            let capacity = crate::planning::Capacity::load(c, center, g.get("hours_per_day"), next).await?;
            let placed = crate::calc::schedule_hours(next, hours, &|d| capacity.on(d), &|d| booked.get(&d).copied().unwrap_or_default() + taken.get(&(center, d)).copied().unwrap_or_default());
            if placed.iter().map(|p| p.1).sum::<Decimal>() < hours {
                continue;
            }
            let end = placed.last().map_or(next, |p| p.0);
            if best.as_ref().is_none_or(|b| end < b.0) {
                best = Some((end, center, placed));
            }
        }
        let Some((end, center, placed)) = best else { return crate::error::rule("A work center on this routing has no working hours to plan into. Check its shifts and the company's working days.") };
        for (day, h) in placed {
            *taken.entry((center, day)).or_default() += h;
        }
        next = end;
    }
    Ok(Some(next))
}

/// When a step would finish, at which center, and the hours it takes each day.
type Placed = (NaiveDate, Uuid, Vec<(NaiveDate, Decimal)>);

struct Line {
    step: String,
    qty: Option<Decimal>,
    date: Option<NaiveDate>,
}

/// The first date a quantity of an item could be had: from free stock, then from what is already on order, then by
/// making or buying the rest. None when no date can be worked out, with a line saying why.
fn earliest<'a>(c: &'a mut PgConnection, item: Uuid, qty: Decimal, from: NaiveDate, depth: usize, out: &'a mut Vec<Line>) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<NaiveDate>>> + Send + 'a>> {
    Box::pin(async move {
        let i = sqlx::query("select sku, type from items where id = $1").bind(item).fetch_one(&mut *c).await?;
        let sku: String = i.get("sku");
        if i.get::<String, _>("type") != "stock" {
            out.push(Line { step: format!("{sku}: not kept in stock, so there is nothing to wait for"), qty: Some(qty), date: Some(from) });
            return Ok(Some(from));
        }
        let mut have = free_now(c, item).await?;
        if have >= qty {
            out.push(Line { step: format!("{sku}: in stock and not spoken for"), qty: Some(have), date: Some(from) });
            return Ok(Some(from));
        }
        out.push(Line { step: if have < Decimal::ZERO { format!("{sku}: already short for open orders") } else { format!("{sku}: in stock and not spoken for") }, qty: Some(have), date: Some(from) });
        for (day, q, what) in coming(c, item).await? {
            have += q;
            out.push(Line { step: format!("{sku}: on {what}"), qty: Some(q), date: Some(day) });
            if have >= qty {
                return Ok(Some(day.max(from)));
            }
        }
        let short = qty - have;
        let bom = sqlx::query("select id, output_qty from boms where item_id = $1 and active order by code limit 1").bind(item).fetch_optional(&mut *c).await?;
        let Some(bom) = bom else {
            let lead: Option<i32> = sqlx::query_scalar("select min(lead_days) from vendor_items where item_id = $1 and lead_days is not null and (valid_to is null or valid_to >= $2)").bind(item).bind(from).fetch_one(&mut *c).await?;
            return Ok(match lead {
                Some(days) => {
                    let day = from + Duration::days(i64::from(days));
                    out.push(Line { step: format!("{sku}: buy the rest, {days} days from the vendor"), qty: Some(short), date: Some(day) });
                    Some(day)
                }
                None => {
                    out.push(Line { step: format!("{sku}: the rest has to be bought, and no vendor lead time is on file for it"), qty: Some(short), date: None });
                    None
                }
            });
        };
        if depth >= 8 {
            out.push(Line { step: format!("{sku}: its bills of material go too deep to follow"), qty: Some(short), date: None });
            return Ok(None);
        }
        let (bom_id, output): (Uuid, Decimal) = (bom.get("id"), bom.get("output_qty"));
        let parts = sqlx::query("select bl.item_id, sum(bl.qty * coalesce(ks_unit_factor(bl.item_id, bl.uom), 1)) as qty from bom_lines bl where bl.bom_id = $1 group by bl.item_id order by min(bl.line_no)").bind(bom_id).fetch_all(&mut *c).await?;
        let mut ready = Some(from);
        for p in &parts {
            let need = p.get::<Decimal, _>("qty") * short / output;
            let got = earliest(c, p.get("item_id"), need, from, depth + 1, out).await?;
            ready = match (ready, got) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
        }
        let Some(ready) = ready else {
            out.push(Line { step: format!("{sku}: can be made, but not until its parts have a date"), qty: Some(short), date: None });
            return Ok(None);
        };
        let done = trial_finish(c, bom_id, short, ready).await?.unwrap_or(ready);
        out.push(Line { step: format!("{sku}: make the rest, starting once the parts are in"), qty: Some(short), date: Some(done) });
        Ok(Some(done))
    })
}

/// The report: each thing the date rests on, then the date itself.
pub async fn capable_to_promise(c: &mut PgConnection, item: Uuid, qty: Decimal, from: NaiveDate) -> Result<Value> {
    if qty <= Decimal::ZERO {
        return crate::error::rule("Enter a quantity above zero.");
    }
    let mut lines = vec![];
    let date = earliest(c, item, qty, from, 0, &mut lines).await?;
    lines.push(Line { step: if date.is_some() { "Can be promised for".to_string() } else { "No date can be given until the lines without one are sorted out".to_string() }, qty: Some(qty), date });
    let rows: Vec<Value> = lines.iter().map(|l| json!({"step": l.step, "qty": l.qty, "date": l.date})).collect();
    Ok(json!({"columns": [col("step", "What it rests on", "text"), col("qty", "Quantity", "qty"), col("date", "From", "date")], "rows": rows}))
}

/// What each work center has booked on each day, its hours on those days, and the open orders with nothing booked yet.
pub async fn board(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("manufacturing.read")?;
    let from: NaiveDate = q.get("from").and_then(|s| s.parse().ok()).unwrap_or_else(|| chrono::Local::now().date_naive());
    let days: i64 = q.get("days").and_then(|s| s.parse().ok()).filter(|d| (1..=42).contains(d)).unwrap_or(14);
    let to = from + Duration::days(days - 1);
    let mut tx = ctx.begin(&st).await?;
    let rows = sqlx::query("select id, code, name, hours_per_day from work_centers order by code").fetch_all(&mut *tx).await?;
    let mut centers = vec![];
    for r in &rows {
        let id: Uuid = r.get("id");
        let capacity = crate::planning::Capacity::load(&mut tx, id, r.get("hours_per_day"), from).await?;
        let hours: Vec<Decimal> = (0..days).map(|i| capacity.on(from + Duration::days(i))).collect();
        centers.push(json!({"id": id, "code": r.get::<String, _>("code"), "name": r.get::<String, _>("name"), "hours": hours}));
    }
    let jobs: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('work_center_id', l.work_center_id, 'date', l.date, 'hours', sum(l.hours), 'order_id', m.id, 'number', m.number, 'sku', i.sku, 'step', o.description,
                  'due_date', m.due_date, 'late', coalesce(m.end_date > m.due_date, false), 'draft', m.status = 'draft')
         from work_center_load l join production_operations o on o.id = l.operation_id join production_orders m on m.id = o.order_id join boms b on b.id = m.bom_id join items i on i.id = b.item_id
         where l.date between $1 and $2 group by l.work_center_id, l.date, m.id, m.number, i.sku, o.id, o.description, o.line_no, m.due_date, m.end_date, m.status order by l.date, m.number, o.line_no",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *tx)
    .await?;
    let waiting: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('order_id', m.id, 'number', m.number, 'sku', i.sku, 'qty', m.qty, 'due_date', m.due_date)
         from production_orders m join boms b on b.id = m.bom_id join items i on i.id = b.item_id
         where m.status = 'draft' and exists (select 1 from routing_steps r where r.bom_id = m.bom_id)
           and not exists (select 1 from work_center_load l join production_operations o on o.id = l.operation_id where o.order_id = m.id)
         order by m.priority, m.due_date nulls last, m.number limit 200",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"from": from, "days": days, "centers": centers, "jobs": jobs, "waiting": waiting, "can_plan": ctx.can("manufacturing.post")})))
}
