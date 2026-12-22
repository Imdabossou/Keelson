//! Planned maintenance, service templates and the technicians' board.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use axum::Json;
use axum::extract::{Query, State};
use chrono::{Duration, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

async fn order_from_template(c: &mut PgConnection, ctx: &Ctx, template: Uuid, party: Uuid, equipment: Option<Uuid>, warehouse: Option<Uuid>, date: NaiveDate) -> Result<Uuid> {
    let t = sqlx::query("select name, description, required_skill_id from service_templates where id = $1").bind(template).fetch_one(&mut *c).await?;
    let parts = sqlx::query("select item_id, qty from service_template_lines where template_id = $1 order by line_no, id").bind(template).fetch_all(&mut *c).await?;
    let lines: Vec<Value> = parts.iter().map(|l| json!({"item_id": l.get::<Uuid, _>("item_id"), "qty": l.get::<Decimal, _>("qty").to_string()})).collect();
    let description = t.get::<Option<String>, _>("description").unwrap_or_else(|| t.get("name"));
    // Under warranty on the day, if the equipment's cover runs that far.
    let warranty = match equipment {
        Some(e) => sqlx::query_scalar::<_, bool>("select coalesce(warranty_until >= $2, false) from equipment where id = $1").bind(e).bind(date).fetch_one(&mut *c).await?,
        None => false,
    };
    let Value::Object(body) = json!({"party_id": party, "equipment_id": equipment, "warehouse_id": warehouse, "date": date, "description": description, "required_skill_id": t.get::<Option<Uuid>, _>("required_skill_id"), "under_warranty": warranty, "lines": lines}) else {
        return rule("That service order could not be read.");
    };
    crud::create_record(c, ctx, crud::res("service_orders")?, body).await
}

pub async fn create_from_template(c: &mut PgConnection, ctx: &Ctx, template: Uuid, p: &Value) -> Result<Uuid> {
    let uuid = |k: &str| p.get(k).and_then(Value::as_str).and_then(|s| s.parse::<Uuid>().ok());
    let Some(party) = uuid("party_id") else { return rule("Choose the customer.") };
    let date = p.get("date").and_then(Value::as_str).and_then(|s| s.parse().ok()).unwrap_or_else(|| chrono::Local::now().date_naive());
    order_from_template(c, ctx, template, party, uuid("equipment_id"), uuid("warehouse_id"), date).await
}

/// Raises a service order for each plan that has come due. A plan far behind raises one, then moves past the date,
/// so a long gap doesn't leave a stack of visits for the same machine. A plan under a contract only runs while that contract does.
pub async fn run_due(c: &mut PgConnection, ctx: &Ctx, through: NaiveDate) -> Result<String> {
    let plans = sqlx::query(
        "select p.id, p.template_id, p.equipment_id, p.warehouse_id, p.every_months, p.next_due, p.anchor_day, e.customer_id, e.code
         from maintenance_plans p join equipment e on e.id = p.equipment_id left join contracts k on k.id = p.contract_id
         where p.active and p.next_due <= $1 and (p.contract_id is null or k.status = 'active') order by p.next_due, e.code for update of p",
    )
    .bind(through)
    .fetch_all(&mut *c)
    .await?;
    let (mut made, mut skipped) = (0, vec![]);
    for p in &plans {
        let Some(party) = p.get::<Option<Uuid>, _>("customer_id") else {
            skipped.push(p.get::<String, _>("code"));
            continue;
        };
        let due: NaiveDate = p.get("next_due");
        order_from_template(c, ctx, p.get("template_id"), party, p.get("equipment_id"), p.get("warehouse_id"), due).await?;
        let step = p.get::<i32, _>("every_months") as u32;
        let anchor = crate::data_io::anchor_day(due, p.get("anchor_day"));
        let mut next = due;
        while next <= through {
            next = crate::data_io::months_on(next, step, anchor).unwrap_or(through + Duration::days(1));
        }
        sqlx::query("update maintenance_plans set next_due = $2, anchor_day = $3, version = version + 1 where id = $1").bind(p.get::<Uuid, _>("id")).bind(next).bind(anchor as i32).execute(&mut *c).await?;
        made += 1;
    }
    Ok(if skipped.is_empty() { format!("Raised {made} service orders.") } else { format!("Raised {made} service orders. Skipped {}, with no customer on the equipment.", skipped.join(", ")) })
}

/// Who and what is booked in a week, and what still has nobody.
pub async fn board(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    ctx.need("service.read")?;
    let from: NaiveDate = q.get("from").and_then(|s| s.parse().ok()).unwrap_or_else(|| chrono::Local::now().date_naive());
    let to = from + Duration::days(7);
    let mut tx = ctx.begin(&st).await?;
    let appointments: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', a.id, 'version', a.version, 'employee_id', a.employee_id, 'starts_at', a.starts_at, 'ends_at', a.ends_at, 'status', a.status, 'number', o.number, 'order_id', a.order_id, 'customer', b.name, 'registration', v.registration)
         from service_appointments a join service_orders o on o.id = a.order_id join business_accounts b on b.id = o.party_id left join vehicles v on v.id = a.vehicle_id
         where a.status <> 'cancelled' and a.starts_at >= $1::date and a.starts_at < $2::date order by a.starts_at",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *tx)
    .await?;
    let technicians: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', e.id, 'name', e.name) from employees e where e.active and (e.is_technician or exists (select 1 from service_appointments a where a.employee_id = e.id and a.status <> 'cancelled' and a.starts_at >= $1::date and a.starts_at < $2::date)) order by e.name",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *tx)
    .await?;
    let waiting: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('id', o.id, 'number', o.number, 'customer', b.name, 'priority', o.priority, 'skill', s.name)
         from service_orders o join business_accounts b on b.id = o.party_id left join skills s on s.id = o.required_skill_id
         where o.status in ('draft','open') and not exists (select 1 from service_appointments a where a.order_id = o.id and a.status <> 'cancelled')
         order by array_position(array['urgent','high','normal','low'], o.priority), o.date, o.number limit 200",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"from": from, "technicians": technicians, "appointments": appointments, "waiting": waiting})))
}
