//! Stock ledger at moving average cost, per item and warehouse.
//! Invariant: the value of all balances always equals the balance of the inventory accounts.
use crate::calc::issue_value;
use crate::error::{Result, rule};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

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
async fn record(c: &mut PgConnection, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, after_q: Decimal, after_v: Decimal, source: &str, source_id: Option<Uuid>) -> Result<()> {
    sqlx::query("update stock_balances set qty = $3, value = $4 where item_id = $1 and warehouse_id = $2").bind(item).bind(wh).bind(after_q).bind(after_v).execute(&mut *c).await?;
    sqlx::query("insert into stock_moves (item_id, warehouse_id, date, qty, value, qty_after, value_after, source, source_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(item)
        .bind(wh)
        .bind(date)
        .bind(qty)
        .bind(value)
        .bind(after_q)
        .bind(after_v)
        .bind(source)
        .bind(source_id)
        .execute(&mut *c)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn receive(c: &mut PgConnection, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, value: Decimal, source: &str, source_id: Option<Uuid>) -> Result<()> {
    let (q, v) = lock_balance(c, item, wh).await?;
    record(c, item, wh, date, qty, value, q + qty, v + value, source, source_id).await
}

/// Takes stock out at moving average cost and returns the value removed. Refuses to go negative.
#[allow(clippy::too_many_arguments)]
pub async fn issue(c: &mut PgConnection, item: Uuid, wh: Uuid, date: NaiveDate, qty: Decimal, source: &str, source_id: Option<Uuid>, dp: u32) -> Result<Decimal> {
    let (q, v) = lock_balance(c, item, wh).await?;
    if qty > q {
        let name: String = sqlx::query_scalar("select sku || ' ' || name from items where id = $1").bind(item).fetch_one(&mut *c).await?;
        return rule(format!("Not enough stock of {name}: need {}, have {} at this warehouse.", qty.normalize(), q.normalize()));
    }
    let value = issue_value(q, v, qty, dp);
    record(c, item, wh, date, -qty, -value, q - qty, v - value, source, source_id).await?;
    Ok(value)
}
