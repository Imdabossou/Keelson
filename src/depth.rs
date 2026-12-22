//! Ledger allocations, item variants, replenishment and campaign email.
use crate::AppState;
use crate::auth::{new_token, sha256_hex};
use crate::calc::round_dp;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// Moves what built up on one account over a period out to others, by fixed shares. The last share takes the rounding, so nothing is left behind.
pub async fn run_allocation(c: &mut PgConnection, ctx: &Ctx, rule_id: Uuid, from: NaiveDate, to: NaiveDate) -> Result<Option<Uuid>> {
    let r = sqlx::query("select code, source_account_id, active from allocation_rules where id = $1 for update").bind(rule_id).fetch_one(&mut *c).await?;
    if !r.get::<bool, _>("active") {
        return rule("This allocation is switched off.");
    }
    if from > to {
        return rule("The period starts after it ends.");
    }
    let code: String = r.get("code");
    let source: Uuid = r.get("source_account_id");
    let lines = sqlx::query("select target_account_id, cost_center_id, project_id, percent from allocation_lines where rule_id = $1 order by line_no").bind(rule_id).fetch_all(&mut *c).await?;
    let total: Decimal = lines.iter().map(|l| l.get::<Decimal, _>("percent")).sum();
    if total != Decimal::ONE_HUNDRED {
        return rule(format!("The shares add up to {}%. They must add up to 100%.", total.normalize()));
    }
    if lines.iter().any(|l| l.get::<Uuid, _>("target_account_id") == source) {
        return rule("An allocation cannot send money back to the account it comes from.");
    }
    gl::refuse_control(c, source).await?;
    for l in &lines {
        gl::refuse_control(c, l.get("target_account_id")).await?;
    }
    let done: bool = sqlx::query_scalar("select exists(select 1 from allocation_runs where rule_id = $1 and daterange(from_date, to_date, '[]') && daterange($2, $3, '[]'))").bind(rule_id).bind(from).bind(to).fetch_one(&mut *c).await?;
    if done {
        return rule("This allocation has already run for part of that period.");
    }
    // Allocation journals of its own do not count, so overlapping rules cannot chase each other.
    let amount: Decimal = sqlx::query_scalar(
        "select coalesce(sum(l.debit - l.credit), 0)::numeric from journal_lines l join journals j on j.id = l.journal_id
         where l.account_id = $1 and j.status <> 'draft' and j.date between $2 and $3 and j.source <> 'allocation_runs'",
    )
    .bind(source)
    .bind(from)
    .bind(to)
    .fetch_one(&mut *c)
    .await?;
    if amount.is_zero() {
        return rule("Nothing was posted to that account in that period.");
    }
    let mut left = amount;
    let mut out = vec![];
    let count = lines.len();
    for (i, l) in lines.iter().enumerate() {
        let share = if i + 1 == count { left } else { round_dp(amount * l.get::<Decimal, _>("percent") / Decimal::ONE_HUNDRED, ctx.base_dp) };
        left -= share;
        out.push(Line::new(l.get("target_account_id"), share).desc(format!("Allocation {code}")).cost_center(l.get("cost_center_id")).project(l.get("project_id")));
    }
    out.push(Line::new(source, -amount).desc(format!("Allocation {code}")));
    let run: Uuid = sqlx::query_scalar("insert into allocation_runs (rule_id, from_date, to_date, amount) values ($1,$2,$3,$4) returning id").bind(rule_id).bind(from).bind(to).bind(amount).fetch_one(&mut *c).await?;
    let j = gl::post(c, ctx, Journal { date: to, description: format!("Allocation {code}, {from} to {to}"), source: "allocation_runs", source_id: Some(run), lines: out }).await?;
    sqlx::query("update allocation_runs set journal_id = $2 where id = $1").bind(run).bind(j).execute(&mut *c).await?;
    Ok(j)
}

/// Every combination of the options, each its own item with its own stock. "Red, Blue; S, M" makes four.
pub async fn make_variants(c: &mut PgConnection, ctx: &Ctx, id: Uuid, options: &str) -> Result<String> {
    let groups: Vec<Vec<String>> = options.split(';').map(|g| g.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect::<Vec<_>>()).filter(|g: &Vec<String>| !g.is_empty()).collect();
    if groups.is_empty() {
        return rule("List the options, like Red, Blue; S, M, L.");
    }
    let mut combos: Vec<Vec<String>> = vec![vec![]];
    for g in &groups {
        combos = combos.iter().flat_map(|c| g.iter().map(move |v| c.iter().cloned().chain([v.clone()]).collect())).collect();
    }
    if combos.len() > 200 {
        return rule(format!("That makes {} variants, and the limit is 200 at once.", combos.len()));
    }
    let row = sqlx::query("select sku, name, type, tracking, cost_method, uom, sale_price, last_cost, reorder_point, tax_code_id, tax_category, revenue_account_id, expense_account_id, cogs_account_id, inventory_account_id, preferred_vendor_id, variant_of from items where id = $1").bind(id).fetch_one(&mut *c).await?;
    if row.get::<Option<Uuid>, _>("variant_of").is_some() {
        return rule("This is already a variant. Make variants from the item it came from.");
    }
    let (sku, name, kind): (String, String, String) = (row.get("sku"), row.get("name"), row.get("type"));
    if kind == "kit" {
        return rule("Kits cannot have variants.");
    }
    let res = crud::res("items")?;
    let mut made = 0;
    for combo in &combos {
        let code = format!("{sku}-{}", combo.iter().map(|v| v.to_uppercase().replace(' ', "-")).collect::<Vec<_>>().join("-"));
        let exists: bool = sqlx::query_scalar("select exists(select 1 from items where sku = $1)").bind(&code).fetch_one(&mut *c).await?;
        if exists {
            continue;
        }
        let label = combo.join(", ");
        let mut body = Map::new();
        for (k, v) in [("sku", json!(code)), ("name", json!(format!("{name} ({label})"))), ("type", json!(kind)), ("tracking", json!(row.get::<String, _>("tracking"))), ("cost_method", json!(row.get::<String, _>("cost_method"))), ("uom", json!(row.get::<String, _>("uom"))), ("sale_price", json!(row.get::<Decimal, _>("sale_price").to_string())), ("last_cost", json!(row.get::<Decimal, _>("last_cost").to_string())), ("reorder_point", json!(row.get::<Decimal, _>("reorder_point").to_string())), ("attributes", json!(label)), ("variant_of", json!(id))] {
            body.insert(k.to_string(), v);
        }
        for k in ["tax_code_id", "revenue_account_id", "expense_account_id", "cogs_account_id", "inventory_account_id", "preferred_vendor_id"] {
            if let Some(v) = row.get::<Option<Uuid>, _>(k) {
                body.insert(k.to_string(), json!(v));
            }
        }
        if let Some(v) = row.get::<Option<String>, _>("tax_category") {
            body.insert("tax_category".to_string(), json!(v));
        }
        crud::create_record(c, ctx, res, body).await?;
        made += 1;
    }
    Ok(format!("Made {made} variant{}.", if made == 1 { "" } else { "s" }))
}

/// A requisition for everything below its reorder point, for someone to check and approve.
pub async fn replenish(c: &mut PgConnection, ctx: &Ctx) -> Result<String> {
    let short = sqlx::query(
        "select i.id, i.preferred_vendor_id, i.reorder_point
              - coalesce((select sum(qty) from stock_balances b where b.item_id = i.id), 0)
              + coalesce((select sum(r.open_qty) from stock_reservations r where r.item_id = i.id), 0)
              - coalesce((select sum((l.qty - l.received_qty) * l.uom_factor) from purchase_order_lines l join purchase_orders o on o.id = l.order_id where l.item_id = i.id and o.status = 'open' and l.so_line_id is null), 0)
              - coalesce((select sum(p.qty - coalesce(p.good_qty, 0) - p.scrap_qty) from production_orders p join boms bm on bm.id = p.bom_id where bm.item_id = i.id and p.status = 'draft'), 0)
              - coalesce((select sum(l.qty) from requisition_lines l join requisitions r on r.id = l.requisition_id where l.item_id = i.id and r.status in ('draft','approved')), 0) as shortfall
         from items i where i.active and i.type = 'stock' and i.reorder_point > 0 order by i.sku",
    )
    .fetch_all(&mut *c)
    .await?;
    let lines: Vec<Value> = short.iter().filter(|r| r.get::<Decimal, _>("shortfall") > Decimal::ZERO).map(|r| json!({"item_id": r.get::<Uuid, _>("id"), "qty": r.get::<Decimal, _>("shortfall").to_string()})).collect();
    if lines.is_empty() {
        return Ok("Everything is above its reorder point.".to_string());
    }
    let count = lines.len();
    let mut body = Map::new();
    body.insert("notes".to_string(), json!("Raised from reorder points."));
    body.insert("lines".to_string(), Value::Array(lines));
    let id = crud::create_record(c, ctx, crud::res("requisitions")?, body).await?;
    let number: String = sqlx::query_scalar("select number from requisitions where id = $1").bind(id).fetch_one(&mut *c).await?;
    Ok(format!("{number} asks for {count} item{}.", if count == 1 { "" } else { "s" }))
}

/// Sends the campaign's message to everyone on it who has not had it and has not asked to stop. Asking to stop is about
/// the person, so it counts for every lead and contact with the same address.
/// Every message carries a way out and who sent it, and mail is sent after the transaction, so a slow server holds no locks.
pub async fn email_campaign(ctx: &Ctx, st: &AppState, id: Uuid) -> Result<Json<Value>> {
    if !crate::mailbox::enabled(st, ctx.tenant_id).await {
        return rule("Email is not set up on this server.");
    }
    let Some(origin) = st.cfg.public_origin.clone() else { return rule("Campaign email needs PUBLIC_ORIGIN, so that people can unsubscribe.") };
    let mut tx = ctx.begin(st).await?;
    let c = sqlx::query("select email_subject, email_body, (select name from tenants where id = $2) as company, (select doc_address from tenants where id = $2) as address from campaigns where id = $1").bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let subject = c.get::<Option<String>, _>("email_subject").filter(|s| !s.trim().is_empty());
    let body = c.get::<Option<String>, _>("email_body").filter(|s| !s.trim().is_empty());
    let (Some(subject), Some(body)) = (subject, body) else { return rule("Write the subject and message on the campaign first.") };
    let address: Option<String> = c.get("address");
    let Some(address) = address.filter(|a| !a.trim().is_empty()) else { return rule("Add your company address under Settings, Branding. Marketing email has to say who sent it.") };
    let company: String = c.get("company");
    let people = sqlx::query(
        "select m.id, m.lead_id, m.contact_id, coalesce(l.email, x.email) as email
         from campaign_members m left join leads l on l.id = m.lead_id left join contacts x on x.id = m.contact_id
         where m.campaign_id = $1 and m.emailed_at is null and coalesce(l.email, x.email) is not null and not coalesce(l.do_not_contact, false) and not coalesce(x.do_not_contact, false)
           and not exists (select 1 from leads d where d.do_not_contact and lower(d.email) = lower(coalesce(l.email, x.email)))
           and not exists (select 1 from contacts d where d.do_not_contact and lower(d.email) = lower(coalesce(l.email, x.email)))
         order by m.line_no",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let mut outgoing = vec![];
    for p in &people {
        let token = new_token();
        sqlx::query("insert into unsubscribe_tokens (token_hash, lead_id, contact_id) values ($1,$2,$3)").bind(sha256_hex(&token)).bind(p.get::<Option<Uuid>, _>("lead_id")).bind(p.get::<Option<Uuid>, _>("contact_id")).execute(&mut *tx).await?;
        // Marked first: a message sent twice is worse than one that needs resending.
        sqlx::query("update campaign_members set emailed_at = now() where id = $1").bind(p.get::<Uuid, _>("id")).execute(&mut *tx).await?;
        outgoing.push((p.get::<String, _>("email"), format!("{body}\n\n--\n{company}\n{address}\nTo stop these emails: {origin}/#/unsubscribe/{token}\n")));
    }
    gl::audit(&mut tx, ctx, "campaigns", Some(id), "email", None, Some(&json!({"count": outgoing.len()}))).await?;
    tx.commit().await?;
    let (mut sent, mut failed) = (0, 0);
    for (to, text) in outgoing {
        match crate::mailbox::send(st, ctx.tenant_id, "campaigns", &to, &subject, text, None).await {
            Ok(()) => sent += 1,
            Err(e) => {
                tracing::error!("campaign email failed: {e:#}");
                failed += 1;
            }
        }
    }
    let tail = if failed > 0 { format!(" {failed} could not be sent, and will not be retried.") } else { String::new() };
    Ok(Json(json!({"message": format!("Sent to {sent}.{tail}")})))
}

#[derive(Deserialize)]
pub struct Unsubscribe {
    pub token: String,
}

/// Works with no sign-in, and needs a click on the page, so a mail scanner opening the link changes nothing.
pub async fn unsubscribe(State(st): State<AppState>, headers: HeaderMap, Json(b): Json<Unsubscribe>) -> Result<Json<Value>> {
    crate::ctx::check_origin(&st, &axum::http::Method::POST, &headers)?;
    let hash = sha256_hex(&b.token);
    let mut tx = st.pool.begin().await?;
    sqlx::query("select set_config('app.lookup_hash', $1, true)").bind(&hash).execute(&mut *tx).await?;
    let row = sqlx::query("select tenant_id, lead_id, contact_id from unsubscribe_tokens where token_hash = $1").bind(&hash).fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return rule("This link is not valid.") };
    sqlx::query("select set_config('app.tenant_id', $1, true)").bind(row.get::<Uuid, _>("tenant_id").to_string()).execute(&mut *tx).await?;
    if let Some(l) = row.get::<Option<Uuid>, _>("lead_id") {
        sqlx::query("update leads set do_not_contact = true where id = $1").bind(l).execute(&mut *tx).await?;
    }
    if let Some(x) = row.get::<Option<Uuid>, _>("contact_id") {
        sqlx::query("update contacts set do_not_contact = true where id = $1").bind(x).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok": true})))
}
