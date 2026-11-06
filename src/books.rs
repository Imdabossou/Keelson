//! Accounting beyond the one set of books: adjustment ledgers, moving and splitting assets, and other depreciation books.
use crate::calc::{DepMethod, monthly_depreciation, round_dp};
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

fn month_end(d: NaiveDate) -> NaiveDate {
    let (y, m) = if d.month() == 12 { (d.year() + 1, 1) } else { (d.year(), d.month() + 1) };
    NaiveDate::from_ymd_opt(y, m, 1).and_then(|x| x.pred_opt()).unwrap_or(d)
}

fn col(key: &str, label: &str, kind: &str) -> Value {
    json!({"key": key, "label": label, "kind": kind})
}

pub async fn post_adjustment(c: &mut PgConnection, id: Uuid) -> Result<()> {
    let status: String = sqlx::query_scalar("select status from ledger_adjustments where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if status != "draft" {
        return rule("Only a draft can be posted.");
    }
    let t = sqlx::query("select coalesce(sum(debit),0)::numeric as d, coalesce(sum(credit),0)::numeric as c, count(*) as n from ledger_adjustment_lines where adjustment_id = $1").bind(id).fetch_one(&mut *c).await?;
    let (dr, cr): (Decimal, Decimal) = (t.get("d"), t.get("c"));
    if t.get::<i64, _>("n") == 0 || dr.is_zero() {
        return rule("Add the lines first.");
    }
    if dr != cr {
        return rule(format!("Debits of {} and credits of {} don't match.", dr.normalize(), cr.normalize()));
    }
    sqlx::query("update ledger_adjustments set status = 'posted', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// Posted adjustments are never edited. Reversing adds a mirror image on the date given.
pub async fn reverse_adjustment(c: &mut PgConnection, id: Uuid, date: NaiveDate) -> Result<Uuid> {
    let a = sqlx::query("select status, ledger_id, number, description from ledger_adjustments where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if a.get::<String, _>("status") != "posted" {
        return rule("Only a posted adjustment can be reversed.");
    }
    let number = gl::next_number(c, "ledger_adjustment", "ADJ-").await?;
    let new: Uuid = sqlx::query_scalar("insert into ledger_adjustments (number, ledger_id, date, description, status, reverses_id) values ($1,$2,$3,$4,'posted',$5) returning id")
        .bind(number)
        .bind(a.get::<Uuid, _>("ledger_id"))
        .bind(date)
        .bind(format!("Reverses {}", a.get::<String, _>("number")))
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("insert into ledger_adjustment_lines (adjustment_id, line_no, account_id, description, debit, credit) select $2, line_no, account_id, description, credit, debit from ledger_adjustment_lines where adjustment_id = $1").bind(id).bind(new).execute(&mut *c).await?;
    sqlx::query("update ledger_adjustments set status = 'reversed', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(new)
}

/// The company's real figures, what this ledger adds, and the two together.
pub async fn ledger_trial_balance(c: &mut PgConnection, ledger: Uuid, on: NaiveDate) -> Result<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "with real as (select l.account_id, sum(l.debit - l.credit) as v from journal_lines l join journals j on j.id = l.journal_id where j.status <> 'draft' and j.date <= $2 group by l.account_id),
              adj as (select l.account_id, sum(l.debit - l.credit) as v from ledger_adjustment_lines l join ledger_adjustments a on a.id = l.adjustment_id where a.ledger_id = $1 and a.status <> 'draft' and a.date <= $2 group by l.account_id)
         select to_jsonb(x) from (
           select t.code, t.name, t.type, coalesce(r.v, 0) as books, coalesce(a.v, 0) as adjustments, coalesce(r.v, 0) + coalesce(a.v, 0) as adjusted
           from accounts t left join real r on r.account_id = t.id left join adj a on a.account_id = t.id
           where coalesce(r.v, 0) <> 0 or coalesce(a.v, 0) <> 0 order by t.code) x",
    )
    .bind(ledger)
    .bind(on)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("code", "Code", "text"), col("name", "Account", "text"), col("type", "Type", "text"), col("books", "Books", "money"), col("adjustments", "Adjustments", "money"), col("adjusted", "Adjusted", "money")], "rows": rows}))
}

/// Moves an asset to another class. Its cost and depreciation move between the two classes' accounts; nothing is gained or lost.
pub async fn transfer_asset(c: &mut PgConnection, ctx: &Ctx, id: Uuid, to: Uuid, date: NaiveDate) -> Result<()> {
    let a = sqlx::query("select a.code, a.status, a.class_id, a.cost, a.accumulated, k.asset_account_id, k.accumulated_account_id from assets a join asset_classes k on k.id = a.class_id where a.id = $1 for update of a").bind(id).fetch_one(&mut *c).await?;
    if a.get::<String, _>("status") == "disposed" {
        return rule("This asset has been disposed of.");
    }
    if a.get::<Uuid, _>("class_id") == to {
        return rule("It's already in that class.");
    }
    let n = sqlx::query("select asset_account_id, accumulated_account_id from asset_classes where id = $1").bind(to).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule("Choose one of this company's classes.".into()))?;
    let (code, cost, acc): (String, Decimal, Decimal) = (a.get("code"), a.get("cost"), a.get("accumulated"));
    let desc = format!("Asset transfer {code}");
    let lines = vec![
        Line::new(n.get("asset_account_id"), cost).desc(desc.clone()),
        Line::new(a.get("asset_account_id"), -cost).desc(desc.clone()),
        Line::new(a.get("accumulated_account_id"), acc).desc(desc.clone()),
        Line::new(n.get("accumulated_account_id"), -acc).desc(desc.clone()),
    ];
    gl::post(c, ctx, Journal { date, description: desc, source: "assets", source_id: Some(id), lines }).await?;
    sqlx::query("select set_config('app.asset_move', 'on', true)").execute(&mut *c).await?;
    sqlx::query("update assets set class_id = $2, version = version + 1 where id = $1").bind(id).bind(to).execute(&mut *c).await?;
    sqlx::query("select set_config('app.asset_move', 'off', true)").execute(&mut *c).await?;
    Ok(())
}

/// Splits off part of an asset as a new one in the same class. Cost, depreciation and residual value are shared by the part's
/// percentage, pennies staying with the original, so the two always add back to what there was. The ledger doesn't change.
pub async fn split_asset(c: &mut PgConnection, ctx: &Ctx, id: Uuid, code: &str, name: &str, percent: Decimal) -> Result<Uuid> {
    if code.trim().is_empty() {
        return rule("Give the new asset a code.");
    }
    if percent <= Decimal::ZERO || percent >= Decimal::ONE_HUNDRED {
        return rule("Choose a share between 0 and 100 percent.");
    }
    let a = sqlx::query("select a.name, a.class_id, a.acquired_on, a.cost, a.salvage, a.accumulated, a.status, a.depreciated_through, (select max(d.period_end) from depreciation_entries d where d.asset_id = a.id) as last from assets a where a.id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if a.get::<String, _>("status") == "disposed" {
        return rule("This asset has been disposed of.");
    }
    let part = |v: Decimal| round_dp(v * percent / Decimal::ONE_HUNDRED, ctx.base_dp);
    let (cost, salvage, acc) = (part(a.get("cost")), part(a.get("salvage")), part(a.get("accumulated")));
    let through = a.get::<Option<NaiveDate>, _>("last").or(a.get("depreciated_through"));
    let label = if name.trim().is_empty() { a.get::<String, _>("name") } else { name.trim().to_string() };
    let new: Uuid = sqlx::query_scalar(
        "insert into assets (code, name, class_id, acquired_on, cost, salvage, accumulated, depreciated_through, status)
         values ($1,$2,$3,$4,$5,$6,$7,$8, case when $7 >= $5 - $6 and $5 > 0 then 'fully_depreciated' else 'active' end) returning id",
    )
    .bind(code.trim())
    .bind(label)
    .bind(a.get::<Uuid, _>("class_id"))
    .bind(a.get::<NaiveDate, _>("acquired_on"))
    .bind(cost)
    .bind(salvage)
    .bind(acc)
    .bind(through)
    .fetch_one(&mut *c)
    .await?;
    sqlx::query("select set_config('app.asset_move', 'on', true)").execute(&mut *c).await?;
    sqlx::query("update assets set cost = cost - $2, salvage = salvage - $3, accumulated = accumulated - $4, depreciated_through = coalesce(depreciated_through, $5), version = version + 1 where id = $1").bind(id).bind(cost).bind(salvage).bind(acc).bind(through).execute(&mut *c).await?;
    sqlx::query("select set_config('app.asset_move', 'off', true)").execute(&mut *c).await?;
    // The other books follow the same share.
    let books = sqlx::query("select book_id, sum(amount)::numeric as total, max(period_end) as last from asset_book_entries where asset_id = $1 group by book_id").bind(id).fetch_all(&mut *c).await?;
    for b in &books {
        let moved = part(b.get("total"));
        if moved.is_zero() {
            continue;
        }
        let (book, last): (Uuid, NaiveDate) = (b.get("book_id"), b.get("last"));
        sqlx::query("insert into asset_book_entries (book_id, asset_id, period_end, amount, kind) values ($1,$2,$3,$4,'split'),($1,$5,$3,$6,'split')").bind(book).bind(id).bind(last).bind(-moved).bind(new).bind(moved).execute(&mut *c).await?;
    }
    Ok(new)
}

/// Runs a book up to a date, month by month, by that book's own rules for each class. Nothing here reaches the ledger.
pub async fn run_book(c: &mut PgConnection, ctx: &Ctx, book: Uuid, through: NaiveDate) -> Result<String> {
    let assets = sqlx::query(
        "select a.id, a.acquired_on, a.cost, a.salvage, a.status, a.disposed_on, b.method, b.useful_life_months, b.annual_rate,
                coalesce((select sum(e.amount) from asset_book_entries e where e.book_id = $1 and e.asset_id = a.id), 0)::numeric as done,
                (select max(e.period_end) from asset_book_entries e where e.book_id = $1 and e.asset_id = a.id) as last
         from assets a join asset_book_classes b on b.class_id = a.class_id and b.book_id = $1 order by a.code for update of a",
    )
    .bind(book)
    .fetch_all(&mut *c)
    .await?;
    let mut total = Decimal::ZERO;
    for a in &assets {
        let (cost, salvage): (Decimal, Decimal) = (a.get("cost"), a.get("salvage"));
        let mut done: Decimal = a.get("done");
        let method = if a.get::<String, _>("method") == "reducing_balance" { DepMethod::ReducingBalance } else { DepMethod::StraightLine };
        let mut me = match a.get::<Option<NaiveDate>, _>("last") {
            Some(l) => month_end(month_end(l).succ_opt().unwrap_or(l)),
            None => month_end(a.get("acquired_on")),
        };
        let stop = a.get::<Option<NaiveDate>, _>("disposed_on").map_or(through, |d| d.min(through));
        while me <= stop {
            let charge = monthly_depreciation(method, cost, salvage, done, a.get("useful_life_months"), a.get("annual_rate"), ctx.base_dp);
            if charge.is_zero() {
                break;
            }
            sqlx::query("insert into asset_book_entries (book_id, asset_id, period_end, amount) values ($1,$2,$3,$4)").bind(book).bind(a.get::<Uuid, _>("id")).bind(me).bind(charge).execute(&mut *c).await?;
            done += charge;
            total += charge;
            me = month_end(me.succ_opt().unwrap_or(me));
        }
    }
    Ok(format!("Charged {} in this book. The ledger isn't touched.", total.normalize()))
}

/// Each asset in a book beside the same asset in the ledger.
pub async fn book_register(c: &mut PgConnection, book: Uuid, on: NaiveDate) -> Result<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (
           select a.code, a.name, a.cost,
                  coalesce((select sum(e.amount) from asset_book_entries e where e.book_id = $1 and e.asset_id = a.id and e.period_end <= $2), 0) as book_charged,
                  a.cost - coalesce((select sum(e.amount) from asset_book_entries e where e.book_id = $1 and e.asset_id = a.id and e.period_end <= $2), 0) as book_value,
                  a.cost - a.accumulated as ledger_value,
                  (a.cost - a.accumulated) - (a.cost - coalesce((select sum(e.amount) from asset_book_entries e where e.book_id = $1 and e.asset_id = a.id and e.period_end <= $2), 0)) as difference
           from assets a join asset_book_classes b on b.class_id = a.class_id and b.book_id = $1 where a.status <> 'disposed' or a.disposed_on > $2 order by a.code) x",
    )
    .bind(book)
    .bind(on)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("code", "Code", "text"), col("name", "Asset", "text"), col("cost", "Cost", "money"), col("book_charged", "Charged in this book", "money"), col("book_value", "Value in this book", "money"), col("ledger_value", "Value in the ledger", "money"), col("difference", "Difference", "money")], "rows": rows}))
}

/// What each branch is owed by the others through the balancing account. Every branch's books net to nothing.
pub async fn branch_balances(c: &mut PgConnection, on: NaiveDate) -> Result<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "select to_jsonb(x) from (
           select coalesce(b.code, '') as code, coalesce(b.name, 'No branch') as name,
                  sum(l.debit - l.credit) as net,
                  coalesce(sum(l.debit - l.credit) filter (where l.account_id = (select account_id from account_defaults where role = 'branch_balancing')), 0) as between_branches
           from journal_lines l join journals j on j.id = l.journal_id left join branches b on b.id = l.branch_id
           where j.status <> 'draft' and j.date <= $1 group by b.code, b.name order by 1) x",
    )
    .bind(on)
    .fetch_all(&mut *c)
    .await?;
    Ok(json!({"columns": [col("code", "Code", "text"), col("name", "Branch", "text"), col("between_branches", "Owed by other branches", "money"), col("net", "Should be nil", "money")], "rows": rows}))
}
