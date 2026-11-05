//! Moving in. Balances from the old system come across on one date, through the same documents as everything else,
//! each against an opening balances account. That account comes to nothing once everything has been loaded, which is
//! how you know the old books and the new agree.
use crate::AppState;
use crate::actions;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

async fn holding_account(c: &mut PgConnection) -> Result<Uuid> {
    if let Some(id) = sqlx::query_scalar::<_, Uuid>("select account_id from account_defaults where role = 'opening_balances'").fetch_optional(&mut *c).await? {
        return Ok(id);
    }
    let id: Uuid = sqlx::query_scalar("insert into accounts (code, name, type, section) values ('3900', 'Opening balances', 'equity', 'Equity') on conflict (tenant_id, code) do update set name = accounts.name returning id").fetch_one(&mut *c).await?;
    sqlx::query("insert into account_defaults (role, account_id) values ('opening_balances', $1)").bind(id).execute(&mut *c).await?;
    Ok(id)
}

fn table(text: &str) -> Result<(Vec<String>, Vec<csv::StringRecord>)> {
    let mut rd = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(text.as_bytes());
    let head: Vec<String> = rd.headers().map_err(|e| AppError::Rule(format!("Could not read the heading row: {e}")))?.iter().map(|h| h.to_lowercase().replace(' ', "_")).collect();
    let rows = rd.records().collect::<std::result::Result<Vec<_>, _>>().map_err(|e| AppError::Rule(format!("Could not read that file: {e}")))?;
    if rows.is_empty() {
        return rule("There are no rows under the heading.");
    }
    Ok((head, rows))
}

struct Row_<'a> {
    no: usize,
    head: &'a [String],
    rec: &'a csv::StringRecord,
}

impl Row_<'_> {
    fn opt(&self, col: &str) -> Option<&str> {
        self.head.iter().position(|h| h == col).and_then(|i| self.rec.get(i)).filter(|v| !v.is_empty())
    }
    fn need(&self, col: &str) -> Result<&str> {
        self.opt(col).ok_or_else(|| AppError::Rule(format!("Row {}: {col} is missing.", self.no)))
    }
    fn number(&self, col: &str) -> Result<Option<Decimal>> {
        match self.opt(col) {
            None => Ok(None),
            Some(v) => v.replace(',', "").parse().map(Some).map_err(|_| AppError::Rule(format!("Row {}: {col} is not a number: {v}.", self.no))),
        }
    }
    fn date(&self, col: &str) -> Result<Option<NaiveDate>> {
        match self.opt(col) {
            None => Ok(None),
            Some(v) => NaiveDate::parse_from_str(v, "%Y-%m-%d").map(Some).map_err(|_| AppError::Rule(format!("Row {}: {col} should look like 2026-03-31: {v}.", self.no))),
        }
    }
}

fn rows_of<'a>(head: &'a [String], recs: &'a [csv::StringRecord]) -> impl Iterator<Item = Row_<'a>> {
    // The heading is row 1 in the file.
    recs.iter().enumerate().map(move |(i, rec)| Row_ { no: i + 2, head, rec })
}

/// Account balances, other than the ones that come from open invoices and stock. Each row is a debit or a credit.
async fn ledger(c: &mut PgConnection, ctx: &Ctx, date: NaiveDate, text: &str) -> Result<(i32, Option<Uuid>)> {
    let live: bool = sqlx::query_scalar("select exists(select 1 from opening_batches b join journals j on j.id = b.journal_id where b.kind = 'ledger' and j.status = 'posted')").fetch_one(&mut *c).await?;
    if live {
        return rule("Ledger balances are already loaded. Reverse that journal first if they were wrong.");
    }
    let holding = holding_account(c).await?;
    let (head, recs) = table(text)?;
    let mut lines = vec![];
    let mut net = Decimal::ZERO;
    for row in rows_of(&head, &recs) {
        let code = row.need("account")?;
        let a = sqlx::query("select id, control from accounts where code = $1").bind(code).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("Row {}: no account {code}.", row.no)))?;
        if let Some(control) = a.get::<Option<String>, _>("control") {
            let from = if control == "inventory" { "the stock file" } else if control == "ar" { "the customers file" } else if control == "ap" { "the vendors file" } else { "goods received" };
            return rule(format!("Row {}: account {code} is built up from {from}, so leave it out of this one.", row.no));
        }
        let amount = row.number("debit")?.unwrap_or_default() - row.number("credit")?.unwrap_or_default();
        if amount.is_zero() {
            continue;
        }
        net += amount;
        lines.push(Line::new(a.get("id"), amount).desc("Opening balance".to_string()));
    }
    if lines.is_empty() {
        return rule("Every row is nil.");
    }
    let count = lines.len() as i32;
    if !net.is_zero() {
        lines.push(Line::new(holding, -net).desc("Opening balance".to_string()));
    }
    let j = gl::post(c, ctx, Journal { date, description: "Opening balances".into(), source: "opening", source_id: None, lines }).await?;
    Ok((count, j))
}

/// What customers owe or vendors are owed, one document each, keeping its own reference and due date so aging stays true.
async fn open_items(c: &mut PgConnection, ctx: &Ctx, date: NaiveDate, text: &str, ar: bool) -> Result<i32> {
    let holding = holding_account(c).await?;
    let (head, recs) = table(text)?;
    let res = crud::res(if ar { "ar_invoices" } else { "ap_bills" })?;
    let mut count = 0;
    for row in rows_of(&head, &recs) {
        let code = row.need(if ar { "customer" } else { "vendor" })?;
        let party: Uuid = sqlx::query_scalar(if ar { "select id from business_accounts where code = $1 and is_customer" } else { "select id from business_accounts where code = $1 and is_vendor" })
            .bind(code)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| AppError::Rule(format!("Row {}: no {} {code}.", row.no, if ar { "customer" } else { "vendor" })))?;
        let reference = row.need("reference")?.to_string();
        let already: bool = sqlx::query_scalar("select exists(select 1 from invoices where opening and party_id = $1 and reference = $2 and side = $3 and status <> 'void')").bind(party).bind(&reference).bind(if ar { "ar" } else { "ap" }).fetch_one(&mut *c).await?;
        if already {
            return rule(format!("Row {}: {reference} for {code} has already been loaded.", row.no));
        }
        let amount = row.number("amount")?.ok_or_else(|| AppError::Rule(format!("Row {}: amount is missing.", row.no)))?;
        if amount.is_zero() {
            continue;
        }
        let mut m = Map::new();
        m.insert("party_id".into(), json!(party));
        m.insert("date".into(), json!(date));
        m.insert("reference".into(), json!(reference));
        m.insert("doc_type".into(), json!(if amount < Decimal::ZERO { "credit" } else { "invoice" }));
        if let Some(cur) = row.opt("currency") {
            m.insert("currency".into(), json!(cur));
        }
        if let Some(rate) = row.number("rate")? {
            m.insert("rate".into(), json!(rate));
        }
        m.insert("lines".into(), json!([{"description": format!("Opening balance: {reference}"), "qty": 1, "unit_price": amount.abs(), "account_id": holding, "discount_percent": 0}]));
        let id = crud::create_record(c, ctx, res, m).await.map_err(|e| match e {
            AppError::Rule(why) => AppError::Rule(format!("Row {}: {why}", row.no)),
            o => o,
        })?;
        sqlx::query("update invoices set opening = true where id = $1").bind(id).execute(&mut *c).await?;
        sqlx::query("update invoice_lines set tax_code_id = null, tax_amount = 0 where invoice_id = $1").bind(id).execute(&mut *c).await?;
        crud::recalc(c, res, id).await?;
        Box::pin(actions::dispatch(c, ctx, res, id, "release", &Value::Null)).await.map_err(|e| match e {
            AppError::Rule(why) => AppError::Rule(format!("Row {}: {why}", row.no)),
            o => o,
        })?;
        // The due date it really had, even in the past, so the first aging report is right.
        if let Some(due) = row.date("due_date")? {
            sqlx::query("update invoices set due_date = $2 where id = $1").bind(id).bind(due).execute(&mut *c).await?;
        }
        count += 1;
    }
    Ok(count)
}

/// What is on the shelves, at what it cost. One receipt for each warehouse.
async fn stock(c: &mut PgConnection, ctx: &Ctx, date: NaiveDate, text: &str) -> Result<i32> {
    let holding = holding_account(c).await?;
    let (head, recs) = table(text)?;
    let mut by_house: BTreeMap<Uuid, Vec<Value>> = BTreeMap::new();
    let mut count = 0;
    for row in rows_of(&head, &recs) {
        let sku = row.need("sku")?;
        let item: Uuid = sqlx::query_scalar("select id from items where sku = $1 and type in ('stock')").bind(sku).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("Row {}: no stock item {sku}.", row.no)))?;
        let house = row.need("warehouse")?;
        let wh: Uuid = sqlx::query_scalar("select id from warehouses where code = $1").bind(house).fetch_optional(&mut *c).await?.ok_or_else(|| AppError::Rule(format!("Row {}: no warehouse {house}.", row.no)))?;
        let qty = row.number("qty")?.ok_or_else(|| AppError::Rule(format!("Row {}: qty is missing.", row.no)))?;
        if qty <= Decimal::ZERO {
            return rule(format!("Row {}: qty must be above zero.", row.no));
        }
        let cost = row.number("unit_cost")?.ok_or_else(|| AppError::Rule(format!("Row {}: unit_cost is missing.", row.no)))?;
        let mut line = json!({"item_id": item, "qty": qty, "unit_cost": cost});
        if let Some(lots) = row.opt("lots") {
            line["lots"] = json!(lots);
        }
        if let Some(bin) = row.opt("bin") {
            line["bin"] = json!(bin);
        }
        by_house.entry(wh).or_default().push(line);
        count += 1;
    }
    let res = crud::res("stock_docs")?;
    for (wh, lines) in by_house {
        let mut m = Map::new();
        m.insert("type".into(), json!("receipt"));
        m.insert("date".into(), json!(date));
        m.insert("warehouse_id".into(), json!(wh));
        m.insert("offset_account_id".into(), json!(holding));
        m.insert("lines".into(), Value::Array(lines));
        let id = crud::create_record(c, ctx, res, m).await?;
        Box::pin(actions::dispatch(c, ctx, res, id, "release", &Value::Null)).await?;
    }
    Ok(count)
}

/// All or nothing: a file with a mistake in it loads no part of it, and says which row.
pub async fn load(ctx: Ctx, State(st): State<AppState>, Path(kind): Path<String>, Query(q): Query<HashMap<String, String>>, body: String) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let date = q.get("date").and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).ok_or_else(|| AppError::Rule("Choose the date the balances are at.".into()))?;
    let mut tx = ctx.begin(&st).await?;
    let (rows, journal) = match kind.as_str() {
        "ledger" => ledger(&mut tx, &ctx, date, &body).await?,
        "customers" => (open_items(&mut tx, &ctx, date, &body, true).await?, None),
        "vendors" => (open_items(&mut tx, &ctx, date, &body, false).await?, None),
        "stock" => (stock(&mut tx, &ctx, date, &body).await?, None),
        _ => return Err(AppError::NotFound),
    };
    sqlx::query("insert into opening_batches (kind, date, rows, journal_id) values ($1,$2,$3,$4)").bind(&kind).bind(date).bind(rows).bind(journal).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

/// What has come across so far, and what still does not agree.
pub async fn status(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.read")?;
    let mut tx = ctx.begin(&st).await?;
    let difference: Decimal = sqlx::query_scalar(
        "select coalesce(sum(l.debit - l.credit), 0)::numeric from journal_lines l join journals j on j.id = l.journal_id join account_defaults d on d.account_id = l.account_id and d.role = 'opening_balances' where j.status <> 'draft'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let batches: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('kind', kind, 'date', date, 'rows', rows, 'at', created_at) from opening_batches order by created_at").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"difference": difference, "batches": batches})))
}

/// The first things a new company has to do, ticked off as they are done.
pub async fn getting_started(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    if !ctx.can("admin.read") {
        return Ok(Json(json!({"show": false, "steps": []})));
    }
    let mut tx = ctx.begin(&st).await?;
    let t = sqlx::query("select setup_dismissed, doc_address is not null as has_address from tenants where id = $1").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
    let any = |sql: &'static str| sqlx::query_scalar::<_, bool>(sql);
    let steps = vec![
        json!({"key": "company", "label": "Add your address and VAT number for documents", "done": t.get::<bool, _>("has_address"), "href": "#/settings"}),
        json!({"key": "bank", "label": "Add a bank account", "done": any("select exists(select 1 from bank_accounts)").fetch_one(&mut *tx).await?, "href": "#/r/bank_accounts/new"}),
        json!({"key": "customers", "label": "Add your customers, or import them", "done": any("select exists(select 1 from business_accounts where is_customer)").fetch_one(&mut *tx).await?, "href": "#/r/customers"}),
        json!({"key": "vendors", "label": "Add your vendors, or import them", "done": any("select exists(select 1 from business_accounts where is_vendor)").fetch_one(&mut *tx).await?, "href": "#/r/vendors"}),
        json!({"key": "items", "label": "Add what you sell and buy", "done": any("select exists(select 1 from items)").fetch_one(&mut *tx).await?, "href": "#/r/items"}),
        json!({"key": "opening", "label": "Bring your balances across from your old system", "done": any("select exists(select 1 from opening_batches)").fetch_one(&mut *tx).await?, "href": "#/opening"}),
        json!({"key": "team", "label": "Invite the people you work with", "done": any("select (select count(*) from memberships) > 1").fetch_one(&mut *tx).await?, "href": "#/settings"}),
    ];
    tx.commit().await?;
    let all_done = steps.iter().all(|s| s["done"] == true);
    Ok(Json(json!({"show": !all_done && !t.get::<bool, _>("setup_dismissed"), "steps": steps})))
}

pub async fn dismiss_setup(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    ctx.need("admin.write")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("update tenants set setup_dismissed = true where id = $1").bind(ctx.tenant_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}
