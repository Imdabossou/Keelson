//! Everyday money jobs: moving it between bank accounts, charging for late payment, matching what has come in to what
//! is owed, and moving something posted to the wrong account.
use crate::calc::round_dp;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl::{self, Journal, Line};
use crate::subledger::{self, Source};
use crate::{actions, crud};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::{Connection, PgConnection, Row};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Finds or makes an account a job needs, for companies set up before it existed.
pub async fn account_for(c: &mut PgConnection, role: &str, code: &str, name: &str, kind: &str, section: &str) -> Result<Uuid> {
    if let Some(id) = sqlx::query_scalar::<_, Uuid>("select account_id from account_defaults where role = $1").bind(role).fetch_optional(&mut *c).await? {
        return Ok(id);
    }
    let id: Uuid = sqlx::query_scalar("insert into accounts (code, name, type, section) values ($1,$2,$3,$4) on conflict (tenant_id, code) do update set name = accounts.name returning id")
        .bind(code)
        .bind(name)
        .bind(kind)
        .bind(section)
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("insert into account_defaults (role, account_id) values ($1,$2)").bind(role).bind(id).execute(&mut *c).await?;
    Ok(id)
}

pub async fn release_transfer(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let t = sqlx::query("select number, status, date, amount, to_amount, rate, reference, from_bank_account_id, to_bank_account_id from bank_transfers where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if t.get::<String, _>("status") != "draft" {
        return rule("Only a draft transfer can be released.");
    }
    let from = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(t.get::<Uuid, _>("from_bank_account_id")).fetch_one(&mut *c).await?;
    let to = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(t.get::<Uuid, _>("to_bank_account_id")).fetch_one(&mut *c).await?;
    let (from_gl, to_gl): (Uuid, Uuid) = (from.get("account_id"), to.get("account_id"));
    if from_gl == to_gl {
        return rule("Those two bank accounts share a ledger account, so a transfer would show nothing. Give each its own.");
    }
    let (from_cur, to_cur): (String, String) = (from.get("currency"), to.get("currency"));
    let amount: Decimal = t.get("amount");
    let arrives = match t.get::<Option<Decimal>, _>("to_amount") {
        Some(x) => x,
        None if from_cur == to_cur => amount,
        None => return rule(format!("These accounts are in different currencies. Enter how much {to_cur} arrives.")),
    };
    if from_cur == to_cur && arrives != amount {
        return rule("Both accounts are in the same currency, so the same amount has to arrive.");
    }
    if amount <= Decimal::ZERO || arrives <= Decimal::ZERO {
        return rule("The amount moved must be above zero.");
    }
    let date: NaiveDate = t.get("date");
    // Money arriving in the company's own currency is worth exactly what arrived, whatever the day's rate says.
    // Valued at a rate instead, that account's ledger balance would differ from the bank's for good, as only
    // accounts in other currencies are ever revalued.
    let (rate, base) = if to_cur == ctx.base_currency && from_cur != ctx.base_currency {
        (arrives / amount, arrives)
    } else {
        let rate = gl::resolve_rate(c, ctx, &from_cur, date, t.get("rate")).await?;
        (rate, round_dp(amount * rate, ctx.base_dp))
    };
    let number: String = t.get("number");
    let journal = gl::post(c, ctx, Journal {
        date,
        description: format!("Transfer {number}"),
        source: "bank_transfers",
        source_id: Some(id),
        lines: vec![Line::new(to_gl, base).desc(number.clone()).txn(&to_cur, arrives), Line::new(from_gl, -base).desc(number.clone()).txn(&from_cur, -amount)],
    })
    .await?;
    sqlx::query("update bank_transfers set status = 'released', to_amount = $2, rate = $3, journal_id = $4, version = version + 1 where id = $1").bind(id).bind(arrives).bind(rate).bind(journal).execute(&mut *c).await?;
    Ok(())
}

pub async fn void_transfer(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let t = sqlx::query("select status, journal_id from bank_transfers where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if t.get::<String, _>("status") != "released" {
        return rule("Only a released transfer can be voided.");
    }
    let journal: Uuid = t.get("journal_id");
    gl::reverse(c, ctx, journal, date).await?;
    sqlx::query("update bank_transfers set status = 'void', version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// One invoice's interest: the invoice, the amount, and the line that bills it.
type Charge = (Uuid, Decimal, Value);

/// Simple interest on what is overdue, for customers marked for it, up to a date: one invoice for each customer and
/// currency. It is outside the scope of VAT, so it stays off VAT returns.
pub async fn charge_interest(c: &mut PgConnection, ctx: &Ctx, on: NaiveDate, annual_percent: Decimal) -> Result<String> {
    if annual_percent <= Decimal::ZERO || annual_percent > Decimal::ONE_HUNDRED {
        return rule("Enter a yearly rate above 0 and up to 100.");
    }
    let account = account_for(c, "interest_income", "4950", "Interest charged", "income", "Other income").await?;
    let rows = sqlx::query(
        "select i.id, i.number, i.party_id, i.currency, i.open_balance, greatest(i.due_date, coalesce((select max(x.through) from invoice_interest x join invoices v on v.id = x.charge_invoice_id where x.invoice_id = i.id and v.status <> 'void'), i.due_date)) as since
         from invoices i join business_accounts b on b.id = i.party_id
         where i.side = 'ar' and i.doc_type = 'invoice' and i.status = 'released' and i.open_balance > 0 and i.due_date < $1 and b.charge_interest and not i.opening
         order by i.party_id, i.currency, i.due_date",
    )
    .bind(on)
    .fetch_all(&mut *c)
    .await?;
    let mut groups: BTreeMap<(Uuid, String), Vec<Charge>> = BTreeMap::new();
    for r in &rows {
        let since: NaiveDate = r.get("since");
        let days = (on - since).num_days();
        if days <= 0 {
            continue;
        }
        let open: Decimal = r.get("open_balance");
        let interest = round_dp(open * annual_percent / Decimal::ONE_HUNDRED * Decimal::from(days) / Decimal::from(365), 2);
        if interest <= Decimal::ZERO {
            continue;
        }
        let line = json!({"description": format!("Interest on {}, {days} days at {}% a year", r.get::<String, _>("number"), annual_percent.normalize()), "qty": 1, "unit_price": interest, "account_id": account, "discount_percent": 0});
        groups.entry((r.get("party_id"), r.get("currency"))).or_default().push((r.get("id"), interest, line));
    }
    let res = crud::res("ar_invoices")?;
    let mut made = 0;
    for ((party, currency), items) in groups {
        let mut body = Map::new();
        body.insert("party_id".into(), json!(party));
        body.insert("date".into(), json!(on));
        body.insert("currency".into(), json!(currency));
        body.insert("reference".into(), json!("Late payment interest"));
        body.insert("lines".into(), Value::Array(items.iter().map(|x| x.2.clone()).collect()));
        let id = crud::create_record(c, ctx, res, body).await?;
        sqlx::query("update invoices set opening = true where id = $1").bind(id).execute(&mut *c).await?;
        sqlx::query("update invoice_lines set tax_code_id = null, tax_amount = 0 where invoice_id = $1").bind(id).execute(&mut *c).await?;
        crud::recalc(c, res, id).await?;
        Box::pin(actions::dispatch(c, ctx, res, id, "release", &Value::Null)).await?;
        for (invoice, interest, _) in &items {
            sqlx::query("insert into invoice_interest (invoice_id, through, amount, charge_invoice_id) values ($1,$2,$3,$4)").bind(invoice).bind(on).bind(interest).bind(id).execute(&mut *c).await?;
        }
        made += 1;
    }
    Ok(format!("Raised {made} interest invoices."))
}

/// Sets what has been paid or credited but not applied against each party's oldest documents, in the same currency.
pub async fn auto_apply(c: &mut PgConnection, ctx: &Ctx, side: &str, on: NaiveDate) -> Result<String> {
    let mut settled = Decimal::ZERO;
    let mut count = 0;
    let mut skipped: Vec<(String, String)> = vec![];
    let money = sqlx::query(
        "select 'payment' as kind, p.id, p.party_id, p.currency, p.unapplied as left_over from payments p where p.side = $1 and p.status = 'released' and p.unapplied > 0 and p.date <= $2
         union all
         select 'credit', i.id, i.party_id, i.currency, i.open_balance from invoices i where i.side = $1 and i.doc_type = 'credit' and i.status = 'released' and i.open_balance > 0 and i.date <= $2
         order by 3, 1 desc",
    )
    .bind(side)
    .bind(on)
    .fetch_all(&mut *c)
    .await?;
    for m in &money {
        let mut left: Decimal = m.get("left_over");
        let source: Uuid = m.get("id");
        let is_payment = m.get::<String, _>("kind") == "payment";
        let owed = sqlx::query("select id, number, open_balance from invoices where side = $1 and party_id = $2 and currency = $3 and doc_type = 'invoice' and status = 'released' and open_balance > 0 and date <= $4 order by coalesce(due_date, date), date, number")
            .bind(side)
            .bind(m.get::<Uuid, _>("party_id"))
            .bind(m.get::<String, _>("currency"))
            .bind(on)
            .fetch_all(&mut *c)
            .await?;
        for inv in &owed {
            if left <= Decimal::ZERO {
                break;
            }
            let take = left.min(inv.get::<Decimal, _>("open_balance"));
            let src = if is_payment { Source::Payment(source) } else { Source::Credit(source) };
            // One bill that isn't ready, such as a subcontractor's with its deduction still to make, doesn't hold up the rest.
            let mut sp = Connection::begin(&mut *c).await?;
            match subledger::apply(&mut sp, ctx, src, inv.get("id"), take, on).await {
                Ok(_) => sp.commit().await?,
                Err(AppError::Rule(why)) => {
                    sp.rollback().await?;
                    let number: String = inv.get("number");
                    if !skipped.iter().any(|(n, _)| *n == number) {
                        skipped.push((number, why));
                    }
                    continue;
                }
                Err(e) => return Err(e),
            }
            left -= take;
            settled += take;
            count += 1;
        }
    }
    let mut said = format!("Made {count} applications, settling {}.", settled.normalize());
    if let Some((number, why)) = skipped.first() {
        said.push_str(&format!(" Left out {}. {number}: {why}", skipped.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", ")));
    }
    Ok(said)
}

/// Moves an amount from one account to another with a journal that points back at the original.
pub async fn reclassify(c: &mut PgConnection, ctx: &Ctx, id: Uuid, from: Uuid, to: Uuid, amount: Decimal, date: NaiveDate) -> Result<Uuid> {
    if amount <= Decimal::ZERO {
        return rule("Enter an amount above zero.");
    }
    if from == to {
        return rule("Choose a different account to move it to.");
    }
    let j = sqlx::query("select number, status from journals where id = $1").bind(id).fetch_one(&mut *c).await?;
    if j.get::<String, _>("status") != "posted" {
        return rule("Only a posted journal can be reclassified.");
    }
    for account in [from, to] {
        let control: Option<String> = sqlx::query_scalar("select control from accounts where id = $1").bind(account).fetch_optional(&mut *c).await?.ok_or(AppError::NotFound)?;
        if control.is_some() {
            return rule("Receivables, payables and stock accounts are kept by their own ledgers, so entries there can't be moved.");
        }
    }
    // Whichever way the original went, and no more than is left of it.
    let on_journal: Decimal = sqlx::query_scalar("select coalesce(sum(debit - credit), 0)::numeric from journal_lines where journal_id = $1 and account_id = $2").bind(id).bind(from).fetch_one(&mut *c).await?;
    if on_journal.is_zero() {
        return rule("That journal has nothing on that account.");
    }
    let moved: Decimal = sqlx::query_scalar(
        "select coalesce(sum(l.credit - l.debit), 0)::numeric from journal_lines l join journals k on k.id = l.journal_id where k.source = 'reclassify' and k.source_id = $1 and l.account_id = $2",
    )
    .bind(id)
    .bind(from)
    .fetch_one(&mut *c)
    .await?;
    let sign = if on_journal > Decimal::ZERO { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
    let left = on_journal.abs() - sign * moved;
    if amount > left {
        return rule(format!("Only {} of that journal is left on that account.", left.normalize()));
    }
    let number: String = j.get("number");
    let desc = format!("Reclassified from {number}");
    let made = gl::post(c, ctx, Journal {
        date,
        description: desc.clone(),
        source: "reclassify",
        source_id: Some(id),
        lines: vec![Line::new(to, sign * amount).desc(desc.clone()), Line::new(from, -sign * amount).desc(desc)],
    })
    .await?;
    made.ok_or_else(|| AppError::Rule("Nothing to move.".into()))
}
