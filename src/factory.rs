//! Manufacturing extras: costing before making, configured products and what machines report.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// Cost for the whole quantity, then overhead on it, then the markup on both. Each rounded as it would be shown.
pub struct Priced {
    pub per_unit: Decimal,
    pub cost: Decimal,
    pub overhead: Decimal,
    pub price: Decimal,
}

pub fn price(lines: &[(Decimal, Decimal)], qty: Decimal, overhead_percent: Decimal, markup_percent: Decimal) -> Priced {
    let per_unit: Decimal = lines.iter().map(|(q, c)| q * c).sum();
    let cost = (per_unit * qty).round_dp(2);
    let overhead = (cost * overhead_percent / Decimal::ONE_HUNDRED).round_dp(2);
    let price = ((cost + overhead) * (Decimal::ONE + markup_percent / Decimal::ONE_HUNDRED)).round_dp(2);
    Priced { per_unit, cost, overhead, price }
}

async fn priced(c: &mut PgConnection, id: Uuid) -> Result<(sqlx::postgres::PgRow, Priced)> {
    let e = sqlx::query("select number, item_id, party_id, qty, overhead_percent, markup_percent, status, sales_order_id, bom_id from mfg_estimates where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    let rows = sqlx::query("select qty, unit_cost from mfg_estimate_lines where estimate_id = $1").bind(id).fetch_all(&mut *c).await?;
    if rows.is_empty() {
        return rule("Add at least one line first.");
    }
    let lines: Vec<(Decimal, Decimal)> = rows.iter().map(|l| (l.get("qty"), l.get("unit_cost"))).collect();
    let p = price(&lines, e.get("qty"), e.get("overhead_percent"), e.get("markup_percent"));
    Ok((e, p))
}

/// Puts the estimate's price on a quote for the customer. The estimate is then what was quoted, so it stops changing.
pub async fn estimate_to_quote(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let (e, p) = priced(c, id).await?;
    if e.get::<String, _>("status") != "draft" {
        return rule("Only a draft estimate can be quoted.");
    }
    let Some(party) = e.get::<Option<Uuid>, _>("party_id") else { return rule("Choose a customer first.") };
    let qty: Decimal = e.get("qty");
    // The estimate is worked out in the company's own money, and the quote goes out in the customer's. Its price was
    // worked out for this job, so the customer's usual discount and any offer don't come off it as well.
    let rate = crate::operations::party_rate(c, ctx, party).await?;
    let mut body = Map::new();
    body.insert("party_id".into(), json!(party));
    body.insert("date".into(), json!(chrono::Local::now().date_naive()));
    body.insert("reference".into(), json!(e.get::<String, _>("number")));
    body.insert("lines".into(), json!([{"item_id": e.get::<Uuid, _>("item_id"), "qty": qty, "unit_price": crate::gl::from_base((p.price / qty).round_dp(4), rate), "discount_percent": "0"}]));
    let so = crud::create_record(c, ctx, crud::res("sales_quotes")?, body).await?;
    sqlx::query("update mfg_estimates set status = 'quoted', sales_order_id = $2, version = version + 1 where id = $1").bind(id).bind(so).execute(&mut *c).await?;
    Ok(so)
}

/// Turns the estimate's materials and labour into a bill of material and routing, per one unit, ready to be made.
pub async fn estimate_to_bom(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<Uuid> {
    let (e, _) = priced(c, id).await?;
    if e.get::<Option<Uuid>, _>("bom_id").is_some() {
        return rule("This estimate already has a bill of material.");
    }
    let materials = sqlx::query("select item_id, qty from mfg_estimate_lines where estimate_id = $1 and kind = 'material' order by line_no").bind(id).fetch_all(&mut *c).await?;
    if materials.is_empty() {
        return rule("There are no materials on this estimate.");
    }
    let mut body = Map::new();
    body.insert("code".into(), json!(format!("BOM-{}", e.get::<String, _>("number"))));
    body.insert("item_id".into(), json!(e.get::<Uuid, _>("item_id")));
    body.insert("output_qty".into(), json!(1));
    body.insert("lines".into(), Value::Array(materials.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "qty": l.get::<Decimal, _>("qty")})).collect()));
    let bom = crud::create_record(c, ctx, crud::res("boms")?, body).await?;
    let labour = sqlx::query("select work_center_id, description, qty from mfg_estimate_lines where estimate_id = $1 and kind = 'labour' order by line_no").bind(id).fetch_all(&mut *c).await?;
    for (i, l) in labour.iter().enumerate() {
        sqlx::query("insert into routing_steps (bom_id, seq, work_center_id, description, run_hours_per_unit) values ($1,$2,$3,$4,$5)")
            .bind(bom)
            .bind((i as i32 + 1) * 10)
            .bind(l.get::<Uuid, _>("work_center_id"))
            .bind(l.get::<Option<String>, _>("description"))
            .bind(l.get::<Decimal, _>("qty"))
            .execute(&mut *c)
            .await?;
    }
    sqlx::query("update mfg_estimates set bom_id = $2, version = version + 1 where id = $1").bind(id).bind(bom).execute(&mut *c).await?;
    Ok(bom)
}

#[derive(Deserialize)]
pub struct Build {
    pub order_id: Uuid,
    pub qty: Decimal,
    pub choices: Vec<Uuid>,
}

/// One option for each feature, no more and no fewer: the price is the base plus each option's addition.
pub async fn build(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<Build>) -> Result<Json<Value>> {
    ctx.need_res(crud::res("sales_orders")?, "write")?;
    if b.qty <= Decimal::ZERO {
        return rule("Enter a quantity above zero.");
    }
    let mut tx = ctx.begin(&st).await?;
    let k = sqlx::query("select code, name, item_id, base_price, base_bom_id, active from configurators where id = $1").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if !k.get::<bool, _>("active") {
        return rule("This product is no longer offered.");
    }
    let status: Option<String> = sqlx::query_scalar("select status from sales_orders where id = $1 for update").bind(b.order_id).fetch_optional(&mut *tx).await?;
    if status.as_deref() != Some("draft") {
        return rule("Choose a draft order.");
    }
    let options = sqlx::query("select id, feature, choice, price_add, component_id, component_qty from configurator_options where configurator_id = $1 order by line_no").bind(id).fetch_all(&mut *tx).await?;
    let mut features: Vec<String> = options.iter().map(|o| o.get("feature")).collect();
    features.dedup();
    features.sort();
    features.dedup();
    let mut picked = vec![];
    for feature in &features {
        let chosen: Vec<_> = options.iter().filter(|o| o.get::<String, _>("feature") == *feature && b.choices.contains(&o.get::<Uuid, _>("id"))).collect();
        match chosen.as_slice() {
            [one] => picked.push(*one),
            [] => return rule(format!("Choose a {}.", feature.to_lowercase())),
            _ => return rule(format!("Choose only one {}.", feature.to_lowercase())),
        }
    }
    if b.choices.len() != picked.len() {
        return rule("One of those choices is not part of this product.");
    }
    let chosen_as = |feature: &str, choice: &str| picked.iter().any(|o| o.get::<String, _>("feature") == feature && o.get::<String, _>("choice") == choice);
    for r in sqlx::query("select if_feature, if_choice, rule, then_feature, then_choice from configurator_rules where configurator_id = $1").bind(id).fetch_all(&mut *tx).await? {
        let (a, b_, x, y): (String, String, String, String) = (r.get("if_feature"), r.get("if_choice"), r.get("then_feature"), r.get("then_choice"));
        if !chosen_as(&a, &b_) {
            continue;
        }
        let has = chosen_as(&x, &y);
        if r.get::<String, _>("rule") == "requires" && !has {
            return rule(format!("{a}: {b_} needs {x}: {y}."));
        }
        if r.get::<String, _>("rule") == "excludes" && has {
            return rule(format!("{a}: {b_} cannot go with {x}: {y}."));
        }
    }
    let base: Decimal = k.get("base_price");
    let unit = base + picked.iter().map(|o| o.get::<Decimal, _>("price_add")).sum::<Decimal>();
    if unit < Decimal::ZERO {
        return rule("Those choices come to less than nothing.");
    }
    // Configured prices are in the company's own currency.
    let of = sqlx::query("select currency, date from sales_orders where id = $1").bind(b.order_id).fetch_one(&mut *tx).await?;
    let rate = crate::gl::resolve_rate(&mut tx, &ctx, &of.get::<String, _>("currency"), of.get("date"), None).await?;
    let unit = crate::gl::from_base(unit, rate);
    let spec = picked.iter().map(|o| format!("{}: {}", o.get::<String, _>("feature"), o.get::<String, _>("choice"))).collect::<Vec<_>>().join(", ");
    let line_no: i32 = sqlx::query_scalar("select coalesce(max(line_no), 0) + 1 from sales_order_lines where order_id = $1").bind(b.order_id).fetch_one(&mut *tx).await?;
    let order: String = sqlx::query_scalar("select number from sales_orders where id = $1").bind(b.order_id).fetch_one(&mut *tx).await?;
    // What goes in this one: the usual parts and whatever the options bring.
    let parts: Vec<_> = picked.iter().filter(|o| o.get::<Option<Uuid>, _>("component_id").is_some()).collect();
    let base_bom: Option<Uuid> = k.get("base_bom_id");
    let mut bom = None;
    if base_bom.is_some() || !parts.is_empty() {
        let bid: Uuid = sqlx::query_scalar("insert into boms (code, item_id, output_qty, notes) values ($1,$2,1,$3) returning id")
            .bind(format!("CFG-{order}-{line_no}"))
            .bind(k.get::<Uuid, _>("item_id"))
            .bind(&spec)
            .fetch_one(&mut *tx)
            .await?;
        let mut n = 0;
        if let Some(from) = base_bom {
            let out: Decimal = sqlx::query_scalar("select output_qty from boms where id = $1").bind(from).fetch_one(&mut *tx).await?;
            for l in sqlx::query("select item_id, qty from bom_lines where bom_id = $1 order by line_no").bind(from).fetch_all(&mut *tx).await? {
                n += 1;
                sqlx::query("insert into bom_lines (bom_id, line_no, item_id, qty) values ($1,$2,$3,$4)").bind(bid).bind(n).bind(l.get::<Uuid, _>("item_id")).bind(l.get::<Decimal, _>("qty") / out).execute(&mut *tx).await?;
            }
        }
        for o in parts {
            n += 1;
            sqlx::query("insert into bom_lines (bom_id, line_no, item_id, qty) values ($1,$2,$3,$4)").bind(bid).bind(n).bind(o.get::<Uuid, _>("component_id")).bind(o.get::<Option<Decimal>, _>("component_qty").unwrap_or(Decimal::ONE)).execute(&mut *tx).await?;
        }
        bom = Some(bid);
    }
    let description = format!("{}, {spec}", k.get::<String, _>("name"));
    sqlx::query("insert into sales_order_lines (order_id, line_no, item_id, description, qty, unit_price, configured_bom_id) values ($1,$2,$3,$4,$5,$6,$7)")
        .bind(b.order_id)
        .bind(line_no)
        .bind(k.get::<Uuid, _>("item_id"))
        .bind(&description)
        .bind(b.qty)
        .bind(unit)
        .bind(bom)
        .execute(&mut *tx)
        .await?;
    let so = crud::res("sales_orders")?;
    crud::recalc(&mut tx, so, b.order_id).await?;
    let mut row = crud::read_row(&mut tx, so, b.order_id).await?;
    crate::gl::audit(&mut tx, &ctx, "sales_orders", Some(b.order_id), "configured line", None, Some(&json!({"configurator": k.get::<String, _>("code"), "spec": spec}))).await?;
    tx.commit().await?;
    crud::redact(&ctx, so, &mut row);
    Ok(Json(json!({"record": row, "unit_price": unit, "description": description, "bom_id": bom})))
}

pub async fn options(ctx: Ctx, State(st): State<AppState>, Path(id): Path<Uuid>) -> Result<Json<Value>> {
    ctx.need_res(crud::res("sales_orders")?, "write")?;
    let mut tx = ctx.begin(&st).await?;
    let k = sqlx::query("select name, base_price from configurators where id = $1 and active").bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let rows: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'feature', feature, 'choice', choice, 'price_add', price_add) from configurator_options where configurator_id = $1 order by line_no").bind(id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"name": k.get::<String, _>("name"), "base_price": k.get::<Decimal, _>("base_price"), "options": rows})))
}

#[derive(Deserialize)]
pub struct MachineEvent {
    pub machine: String,
    pub state: Option<String>,
    #[serde(default)]
    pub good_qty: Decimal,
    #[serde(default)]
    pub scrap_qty: Decimal,
    pub reason: Option<String>,
    pub at: Option<DateTime<Utc>>,
    /// The production order number it has started on. It carries on with that order after a fault, until idle.
    pub order: Option<String>,
    /// The sender's own reference for this message. One sent again with the same reference is booked once.
    #[serde(rename = "ref")]
    pub reference: Option<String>,
}

/// One message from a machine, or something watching it: its state changed, or it made some.
pub async fn machine_event(ctx: Ctx, State(st): State<AppState>, Json(b): Json<MachineEvent>) -> Result<Json<Value>> {
    ctx.need_res(crud::res("machines")?, "write")?;
    if b.state.as_deref().is_some_and(|s| !matches!(s, "running" | "idle" | "fault")) {
        return rule("A machine is running, idle or at fault.");
    }
    if b.state.is_none() && b.good_qty.is_zero() && b.scrap_qty.is_zero() {
        return rule("Send a state or a count.");
    }
    if b.good_qty < Decimal::ZERO || b.scrap_qty < Decimal::ZERO {
        return rule("Counts cannot be below zero.");
    }
    if b.at.is_some_and(|t| t > Utc::now() + chrono::Duration::minutes(5)) {
        return rule("That time is in the future.");
    }
    let mut tx = ctx.begin(&st).await?;
    let m = sqlx::query("select id, work_center_id, current_order_id, run_started_at, reports_output from machines where code = $1 and active for update").bind(&b.machine).fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule(format!("No machine called {}.", b.machine)))?;
    let machine: Uuid = m.get("id");
    let at = b.at.unwrap_or_else(Utc::now);
    let named: Option<Uuid> = match &b.order {
        Some(number) => Some(sqlx::query_scalar("select id from production_orders where number = $1").bind(number).fetch_optional(&mut *tx).await?.ok_or_else(|| AppError::Rule(format!("No production order {number}.")))?),
        None => None,
    };
    let current: Option<Uuid> = m.get("current_order_id");
    let reference = b.reference.as_deref().map(str::trim).filter(|r| !r.is_empty());
    if let Some(r) = reference {
        let seen: Option<Uuid> = sqlx::query_scalar("select id from machine_events where machine_id = $1 and ref = $2").bind(machine).bind(r).fetch_optional(&mut *tx).await?;
        if let Some(id) = seen {
            tx.commit().await?;
            return Ok(Json(json!({"id": id, "repeat": true})));
        }
    }
    let id: Uuid = sqlx::query_scalar("insert into machine_events (machine_id, at, state, good_qty, scrap_qty, reason, order_id, ref) values ($1,$2,$3,$4,$5,$6,$7,$8) returning id")
        .bind(machine)
        .bind(at)
        .bind(&b.state)
        .bind(b.good_qty)
        .bind(b.scrap_qty)
        .bind(&b.reason)
        .bind(named.or(current))
        .bind(reference)
        .fetch_one(&mut *tx)
        .await?;
    // A machine trusted with it puts what it made into stock, a lot at a time. One that reports more than is left,
    // or with no order, books nothing: the message is kept with why, for a person to sort out.
    if m.get::<bool, _>("reports_output") && b.good_qty > Decimal::ZERO {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        let booked = match named.or(current) {
            Some(order) => crate::actions::produce(&mut sp, &ctx, order, Some(b.good_qty), Some(b.scrap_qty), Some(at.with_timezone(&chrono::Local).date_naive()), false, Some(id)).await,
            None => rule("The machine made some, but it is not on a production order."),
        };
        match booked {
            Ok(()) => sp.commit().await?,
            Err(e) => {
                sp.rollback().await?;
                sqlx::query("update machine_events set problem = $2 where id = $1").bind(id).bind(e.to_string()).execute(&mut *tx).await?;
            }
        }
    }
    if let Some(state) = &b.state {
        let started: Option<DateTime<Utc>> = m.get("run_started_at");
        // The run that was going has ended, whatever comes next. A message that can't be booked is still kept, with why.
        if let (Some(order), Some(from)) = (current, started) {
            let mut sp = sqlx::Connection::begin(&mut *tx).await?;
            match book_run(&mut sp, machine, m.get("work_center_id"), order, from, at).await {
                Ok(()) => sp.commit().await?,
                Err(e) => {
                    sp.rollback().await?;
                    sqlx::query("update machine_events set problem = $2 where id = $1").bind(id).bind(e.to_string()).execute(&mut *tx).await?;
                }
            }
        }
        let next = named.or(current).filter(|_| state != "idle");
        sqlx::query("update machines set current_order_id = $2, run_started_at = $3 where id = $1").bind(machine).bind(next).bind(next.filter(|_| state == "running").map(|_| at)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"id": id})))
}

/// Books a machine's run to its order, the same as someone clocking on and off: hours on the step, scrap with them.
async fn book_run(c: &mut PgConnection, machine: Uuid, center: Option<Uuid>, order: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<()> {
    let Some(center) = center else { return rule("This machine has no work centre to book to.") };
    // Scrap on the message that started this run is this run's, unless that message also ended another one, which has it already.
    let scrap: Decimal = sqlx::query_scalar(
        "select coalesce(sum(scrap_qty), 0) from machine_events where machine_id = $1 and at <= $3 and (at > $2 or (at = $2 and not coalesce(
           (select p.state = 'running' and p.order_id is not null from machine_events p where p.machine_id = $1 and p.at < $2 and p.state is not null order by p.at desc limit 1), false)))",
    )
    .bind(machine)
    .bind(from)
    .bind(to)
    .fetch_one(&mut *c)
    .await?;
    let hours = Decimal::from((to - from).num_seconds()) / Decimal::from(3600);
    let log: Uuid = sqlx::query_scalar("insert into shop_floor_logs (order_id, work_center_id, started_at, notes) values ($1,$2,$3,'From the machine') returning id").bind(order).bind(center).bind(from).fetch_one(&mut *c).await?;
    crate::actions::clock_out(c, log, Some(hours.round_dp(2)), Some(scrap)).await?;
    sqlx::query("update shop_floor_logs set ended_at = $2 where id = $1").bind(log).bind(to).execute(&mut *c).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn an_estimate_prices_as_worked_by_hand() {
        // 2 of material at 5, half an hour at 40: 30 a unit. 10 units is 300, overhead 10% is 30, markup 25% on 330 is 412.50.
        let p = price(&[(dec("2"), dec("5")), (dec("0.5"), dec("40"))], dec("10"), dec("10"), dec("25"));
        assert_eq!(p.per_unit, dec("30"));
        assert_eq!(p.cost, dec("300"));
        assert_eq!(p.overhead, dec("30"));
        assert_eq!(p.price, dec("412.50"));
    }
}
