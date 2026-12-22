//! Reporting across several companies and postings between them. Each company is read in its own
//! tenant-scoped transaction, after checking the caller's rights in that company, so row level security still holds.
use crate::AppState;
use crate::calc::round_dp;
use crate::ctx::{self, Ctx};
use crate::db;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use axum::Json;
use axum::extract::{Query, State};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use uuid::Uuid;

fn n(v: Decimal) -> Value {
    Value::Number(serde_json::Number::from_str(&v.to_string()).unwrap_or_else(|_| 0.into()))
}

fn date_of(q: &HashMap<String, String>, k: &str, d: NaiveDate) -> Result<NaiveDate> {
    match q.get(k).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| AppError::BadRequest(format!("{k} must be a date, YYYY-MM-DD."))),
        None => Ok(d),
    }
}

/// A single sign-on session is vouched for by one company alone, so it can never reach across to others.
fn need_group(ctx: &Ctx) -> Result<()> {
    if ctx.sso_locked {
        return Err(AppError::Forbidden("Group features need a full sign-in, not single sign-on.".into()));
    }
    Ok(())
}

/// Another company's accounts, for choosing where an intercompany amount lands.
pub async fn accounts(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    need_group(&ctx)?;
    let id = q.get("company").and_then(|s| Uuid::parse_str(s).ok()).ok_or_else(|| AppError::BadRequest("Choose a company.".into()))?;
    let other = ctx::load(&st, ctx.user_id, ctx.user_name.clone(), id).await.map_err(|_| AppError::Forbidden("You do not have access to that company.".into()))?;
    other.need("gl.read")?;
    let mut tx = other.begin(&st).await?;
    let rows: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('id', id, 'label', code || ' ' || name) from accounts where active and control is null order by code").fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"rows": rows})))
}

/// The companies this person could include in a group report.
pub async fn companies(ctx: Ctx, State(st): State<AppState>) -> Result<Json<Value>> {
    need_group(&ctx)?;
    let mut tx = db::user_tx(&st.pool, Some(ctx.user_id)).await?;
    let ids: Vec<(Uuid, String)> = sqlx::query_as("select t.id, t.name from memberships m join tenants t on t.id = m.tenant_id where m.user_id = $1 and m.active order by t.name").bind(ctx.user_id).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let mut rows = vec![];
    for (id, name) in ids {
        if let Ok(other) = ctx::load(&st, ctx.user_id, ctx.user_name.clone(), id).await
            && other.can("gl.read")
        {
            rows.push(json!({"id": id, "name": name, "base_currency": other.base_currency, "can_post": other.can("gl.post")}));
        }
    }
    Ok(Json(json!({"rows": rows})))
}

/// Base currency of `from` in terms of the presenting company's currency, from the presenting company's rates.
async fn rate_to(c: &mut sqlx::PgConnection, from: &str, parent_ccy: &str, date: NaiveDate) -> Result<Decimal> {
    if from == parent_ccy {
        return Ok(Decimal::ONE);
    }
    let r: Option<Decimal> = sqlx::query_scalar("select rate from exchange_rates where currency = $1 and rate_date <= $2 order by rate_date desc limit 1").bind(from).bind(date).fetch_optional(&mut *c).await?;
    match r {
        Some(r) => Ok(r),
        None => rule(format!("Add an exchange rate for {from} on or before {date} in the presenting company.")),
    }
}

/// Income statement or balance sheet for several companies side by side, translated into the current company's
/// currency, with intercompany accounts eliminated. Balance sheets show the translation difference that closing rates cause.
pub async fn report(ctx: Ctx, State(st): State<AppState>, Query(q): Query<HashMap<String, String>>) -> Result<Json<Value>> {
    need_group(&ctx)?;
    ctx.need("gl.read")?;
    let kind = q.get("report").map(String::as_str).unwrap_or("balance_sheet");
    if !matches!(kind, "balance_sheet" | "income_statement") {
        return rule("Choose a balance sheet or an income statement.");
    }
    let today = chrono::Local::now().date_naive();
    let to = date_of(&q, "to", today)?;
    let from = date_of(&q, "from", NaiveDate::from_ymd_opt(2000, 1, 1).expect("valid"))?;
    let mut ids: Vec<Uuid> = q.get("companies").map(|s| s.split(',').filter_map(|x| Uuid::parse_str(x.trim()).ok()).collect()).unwrap_or_default();
    // A company named twice still only counts once.
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
    if ids.is_empty() {
        return rule("Choose at least one company.");
    }
    struct Acct {
        name: String,
        ty: String,
        by_company: BTreeMap<usize, Decimal>,
        intercompany: bool,
        /// Holds what was paid for a group company.
        investment: bool,
        /// The companies that mark this account as between group companies, for equity, which is theirs alone.
        marked: Vec<usize>,
    }
    let mut accts: BTreeMap<String, Acct> = BTreeMap::new();
    let mut names = vec![];
    let mut owned_by: Vec<Decimal> = vec![];
    let mut translation = Decimal::ZERO;
    let mut minority = Decimal::ZERO;
    for (i, id) in ids.iter().enumerate() {
        // Refuses anyone who is not a member with ledger rights in that company.
        let other = ctx::load(&st, ctx.user_id, ctx.user_name.clone(), *id).await.map_err(|_| AppError::Forbidden("You do not have access to one of those companies.".into()))?;
        other.need("gl.read")?;
        let mut parent_tx = ctx.begin(&st).await?;
        let rate = rate_to(&mut parent_tx, &other.base_currency, &ctx.base_currency, to).await?;
        parent_tx.commit().await?;
        let mut tx = other.begin(&st).await?;
        let name: String = sqlx::query_scalar("select name from tenants where id = $1").bind(id).fetch_one(&mut *tx).await?;
        let owned: Decimal = sqlx::query_scalar("select ownership_percent from tenants where id = $1").bind(id).fetch_one(&mut *tx).await?;
        names.push(json!({"id": id, "name": name, "currency": other.base_currency, "rate": n(rate)}));
        owned_by.push(owned);
        let rows = sqlx::query(
            "select a.code, a.name, a.type, a.intercompany, a.group_investment, coalesce(sum(l.debit - l.credit), 0)::numeric as bal,
                    coalesce(sum(l.debit - l.credit) filter (where j.date >= $2), 0)::numeric as period
             from accounts a join journal_lines l on l.account_id = a.id join journals j on j.id = l.journal_id
             where j.status <> 'draft' and j.date <= $1 group by a.code, a.name, a.type, a.intercompany, a.group_investment",
        )
        .bind(to)
        .bind(from)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        // What belongs to outside shareholders: their share of this company's net assets, or of its profit for the period.
        let outside = (Decimal::ONE_HUNDRED - owned) / Decimal::ONE_HUNDRED;
        let own_value = |r: &sqlx::postgres::PgRow, col: &str| round_dp(r.get::<Decimal, _>(col) * rate, ctx.base_dp);
        let share: Decimal = if kind == "balance_sheet" {
            rows.iter().filter(|r| matches!(r.get::<String, _>("type").as_str(), "asset" | "liability")).map(|r| own_value(r, "bal")).sum()
        } else {
            -rows.iter().filter(|r| matches!(r.get::<String, _>("type").as_str(), "income" | "expense")).map(|r| own_value(r, "period")).sum::<Decimal>()
        };
        minority += round_dp(share * outside, ctx.base_dp);
        let mut local_earnings = Decimal::ZERO;
        let mut translated_total = Decimal::ZERO;
        for r in &rows {
            let ty: String = r.get("type");
            let is_pnl = ty == "income" || ty == "expense";
            let bal: Decimal = r.get("bal");
            if kind == "balance_sheet" {
                if is_pnl {
                    local_earnings += bal;
                    continue;
                }
                let v = round_dp(bal * rate, ctx.base_dp);
                translated_total += v;
                let code: String = r.get("code");
                let e = accts.entry(code).or_insert_with(|| Acct { name: r.get("name"), ty: ty.clone(), by_company: BTreeMap::new(), intercompany: false, investment: false, marked: vec![] });
                e.intercompany |= r.get::<bool, _>("intercompany");
                e.investment |= r.get::<bool, _>("intercompany") && r.get::<bool, _>("group_investment");
                if r.get::<bool, _>("intercompany") {
                    e.marked.push(i);
                }
                *e.by_company.entry(i).or_default() += v;
            } else if is_pnl {
                let period: Decimal = r.get("period");
                if period.is_zero() {
                    continue;
                }
                let v = round_dp(period * rate, ctx.base_dp);
                let code: String = r.get("code");
                let e = accts.entry(code).or_insert_with(|| Acct { name: r.get("name"), ty: ty.clone(), by_company: BTreeMap::new(), intercompany: false, investment: false, marked: vec![] });
                e.intercompany |= r.get::<bool, _>("intercompany");
                *e.by_company.entry(i).or_default() += v;
            }
        }
        if kind == "balance_sheet" {
            let earnings = round_dp(local_earnings * rate, ctx.base_dp);
            let e = accts.entry("zzz-earnings".into()).or_insert_with(|| Acct { name: "Earnings to date".into(), ty: "equity".into(), by_company: BTreeMap::new(), intercompany: false, investment: false, marked: vec![] });
            *e.by_company.entry(i).or_default() += earnings;
            // Translating at one rate must still balance per company. Rounding is all that can differ.
            translation -= translated_total + earnings;
        }
    }
    let mut columns = vec![json!({"key":"code","label":"Code","kind":"text"}), json!({"key":"name","label":"Account","kind":"text"})];
    for (i, c) in names.iter().enumerate() {
        columns.push(json!({"key": format!("c{i}"), "label": c["name"], "kind": "money"}));
    }
    columns.push(json!({"key":"elim","label":"Eliminations","kind":"money"}));
    columns.push(json!({"key":"total","label":"Group","kind":"money"}));
    let mut out = vec![];
    let sections: &[(&str, &[&str], Decimal)] = if kind == "balance_sheet" {
        &[("Assets", &["asset"], Decimal::ONE), ("Liabilities", &["liability"], Decimal::NEGATIVE_ONE), ("Equity", &["equity"], Decimal::NEGATIVE_ONE)]
    } else {
        &[("Income", &["income"], Decimal::NEGATIVE_ONE), ("Expenses", &["expense"], Decimal::ONE)]
    };
    let mut grand: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut outstanding = Decimal::ZERO;
    // What was paid for group companies, against the share of their capital the group owns. Paying more than that
    // share is goodwill, an asset of the group; paying less is a gain, which sits in its equity. Worked out only
    // when an account says it holds such an investment: without one, a difference is just out of balance.
    let owned_capital = |a: &Acct, sign: Decimal| a.marked.iter().map(|i| round_dp(a.by_company.get(i).copied().unwrap_or_default() * sign * owned_by[*i] / Decimal::ONE_HUNDRED, ctx.base_dp)).sum::<Decimal>();
    let invested: Decimal = accts.values().filter(|a| a.investment && a.ty == "asset").map(|a| a.by_company.values().sum::<Decimal>()).sum();
    let goodwill = if kind == "balance_sheet" && accts.values().any(|a| a.investment && a.ty == "asset") {
        invested - accts.values().filter(|a| a.intercompany && a.ty == "equity").map(|a| owned_capital(a, Decimal::NEGATIVE_ONE)).sum::<Decimal>()
    } else {
        Decimal::ZERO
    };
    for (title, types, sign) in sections {
        out.push(json!({"name": title, "_style": "heading"}));
        let mut sec_total = Decimal::ZERO;
        for (code, a) in accts.iter().filter(|(_, a)| types.contains(&a.ty.as_str())) {
            let mut row = json!({"code": if code.starts_with("zzz") { "" } else { code }, "name": a.name});
            let mut sum = Decimal::ZERO;
            for (i, v) in &a.by_company {
                row[format!("c{i}")] = n(*v * *sign);
                sum += *v * *sign;
            }
            // Balances between group companies are not owed to anyone outside. Any left over is shown, not hidden.
            // Share capital a group company holds in another goes out against the investment, but only the share
            // the group owns, and only for the company that marked it: the rest belongs to outside shareholders, and
            // the same account in the parent is the group's own capital.
            let elim = if !a.intercompany {
                Decimal::ZERO
            } else if a.ty == "equity" {
                -owned_capital(a, *sign)
            } else {
                -sum
            };
            // What comes off the assets has to come off the other side too. Whatever does not is left over.
            outstanding += *sign * elim;
            row["elim"] = n(elim);
            row["total"] = n(sum + elim);
            sec_total += sum + elim;
            out.push(row);
        }
        if *title == "Assets" && goodwill > Decimal::ZERO {
            out.push(json!({"code": "", "name": "Goodwill on buying group companies", "elim": n(goodwill), "total": n(goodwill)}));
            sec_total += goodwill;
            outstanding += goodwill;
        }
        if *title == "Equity" && goodwill < Decimal::ZERO {
            out.push(json!({"code": "", "name": "Group companies bought for less than their capital", "elim": n(-goodwill), "total": n(-goodwill)}));
            sec_total -= goodwill;
            outstanding += goodwill;
        }
        out.push(json!({"name": format!("Total {}", title.to_lowercase()), "total": n(sec_total), "_style": "total"}));
        grand.insert(title, sec_total);
    }
    if kind == "balance_sheet" {
        out.push(json!({"name": "Translation rounding", "total": n(translation)}));
        out.push(json!({"name": "Intercompany out of balance", "total": n(outstanding)}));
        let le = grand.get("Liabilities").copied().unwrap_or_default() + grand.get("Equity").copied().unwrap_or_default();
        out.push(json!({"name": "Total liabilities and equity", "total": n(le + translation + outstanding), "_style": "total"}));
        if !minority.is_zero() {
            out.push(json!({"name": "Of the equity, held by outside shareholders", "total": n(minority)}));
            out.push(json!({"name": "Of the equity, held by the group's owners", "total": n(grand.get("Equity").copied().unwrap_or_default() - minority)}));
        }
    } else {
        let net = grand.get("Income").copied().unwrap_or_default() - grand.get("Expenses").copied().unwrap_or_default();
        out.push(json!({"name": "Net profit", "total": n(net), "_style": "total"}));
        if !minority.is_zero() {
            out.push(json!({"name": "Of the profit, for outside shareholders", "total": n(minority)}));
            out.push(json!({"name": "Of the profit, for the group's owners", "total": n(net - minority)}));
        }
    }
    Ok(Json(json!({"columns": columns, "rows": out, "companies": names})))
}

#[derive(Deserialize)]
pub struct Intercompany {
    pub to_company: Uuid,
    pub date: NaiveDate,
    pub description: String,
    pub amount: Decimal,
    /// This company's account the amount leaves, such as a bank account.
    pub from_account: Uuid,
    /// The other company's account it lands on, such as an expense.
    pub to_account: Uuid,
    /// Other company's currency per unit of ours, when they differ.
    pub rate: Option<Decimal>,
}

/// One company pays for another. Both sides post in a single transaction, so neither can exist without the other.
pub async fn post_intercompany(ctx: Ctx, State(st): State<AppState>, Json(b): Json<Intercompany>) -> Result<Json<Value>> {
    need_group(&ctx)?;
    ctx.need("gl.post")?;
    if b.to_company == ctx.tenant_id {
        return rule("Choose a different company.");
    }
    if b.amount <= Decimal::ZERO {
        return rule("The amount must be greater than zero.");
    }
    let other = ctx::load(&st, ctx.user_id, ctx.user_name.clone(), b.to_company).await.map_err(|_| AppError::Forbidden("You do not have access to that company.".into()))?;
    other.need("gl.post")?;
    let rate = if other.base_currency == ctx.base_currency {
        Decimal::ONE
    } else {
        match b.rate {
            Some(r) if r > Decimal::ZERO => r,
            _ => return rule(format!("Enter how many {} one {} is worth.", other.base_currency, ctx.base_currency)),
        }
    };
    let mut tx = ctx.begin(&st).await?;
    gl::refuse_control(&mut tx, b.from_account).await?;
    let ic_here = gl::default_account(&mut tx, "intercompany").await?;
    let j1 = gl::post(&mut tx, &ctx, Journal {
        date: b.date,
        description: b.description.clone(),
        source: "intercompany",
        source_id: Some(b.to_company),
        lines: vec![Line::new(ic_here, b.amount).desc(b.description.clone()), Line::new(b.from_account, -b.amount).desc(b.description.clone())],
    })
    .await?
    .ok_or_else(|| AppError::Rule("Nothing to post.".into()))?;
    sqlx::query("insert into intercompany_links (counterparty_tenant_id, journal_id, date, amount, description, created_by) values ($1,$2,$3,$4,$5,$6)")
        .bind(b.to_company)
        .bind(j1)
        .bind(b.date)
        .bind(b.amount)
        .bind(&b.description)
        .bind(&ctx.user_name)
        .execute(&mut *tx)
        .await?;
    gl::audit(&mut tx, &ctx, "journals", Some(j1), "intercompany", None, Some(&json!({"to_company": b.to_company}))).await?;
    // The same transaction switches company, so row level security now only shows the other side.
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(b.to_company.to_string()).execute(&mut *tx).await?;
    gl::refuse_control(&mut tx, b.to_account).await?;
    let ic_there = gl::default_account(&mut tx, "intercompany").await?;
    let theirs = round_dp(b.amount * rate, other.base_dp);
    let j2 = gl::post(&mut tx, &other, Journal {
        date: b.date,
        description: b.description.clone(),
        source: "intercompany",
        source_id: Some(ctx.tenant_id),
        lines: vec![Line::new(b.to_account, theirs).desc(b.description.clone()), Line::new(ic_there, -theirs).desc(b.description.clone())],
    })
    .await?
    .ok_or_else(|| AppError::Rule("Nothing to post.".into()))?;
    sqlx::query("insert into intercompany_links (counterparty_tenant_id, journal_id, date, amount, description, created_by) values ($1,$2,$3,$4,$5,$6)")
        .bind(ctx.tenant_id)
        .bind(j2)
        .bind(b.date)
        .bind(theirs)
        .bind(&b.description)
        .bind(&ctx.user_name)
        .execute(&mut *tx)
        .await?;
    gl::audit(&mut tx, &other, "journals", Some(j2), "intercompany", None, Some(&json!({"from_company": ctx.tenant_id}))).await?;
    tx.commit().await?;
    Ok(Json(json!({"journal": j1})))
}
