//! The posting engine. Every financial effect in every module goes through `post`.
use crate::calc::round_dp;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub account: Uuid,
    /// Positive debits, negative credits.
    pub amount: Decimal,
    pub description: Option<String>,
    pub branch: Option<Uuid>,
    pub project: Option<Uuid>,
    pub party: Option<Uuid>,
    pub txn_currency: Option<String>,
    pub txn_amount: Option<Decimal>,
    pub cost_center: Option<Uuid>,
    pub cost_code: Option<Uuid>,
}

impl Line {
    pub fn new(account: Uuid, amount: Decimal) -> Self {
        Line { account, amount, ..Default::default() }
    }
    pub fn desc(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn party(mut self, p: Uuid) -> Self {
        self.party = Some(p);
        self
    }
    pub fn cost_code(mut self, c: Option<Uuid>) -> Self {
        self.cost_code = c;
        self
    }
    pub fn project(mut self, p: Option<Uuid>) -> Self {
        self.project = p;
        self
    }
    pub fn cost_center(mut self, x: Option<Uuid>) -> Self {
        self.cost_center = x;
        self
    }
    pub fn branch(mut self, b: Option<Uuid>) -> Self {
        self.branch = b;
        self
    }
    pub fn txn(mut self, currency: &str, amount: Decimal) -> Self {
        self.txn_currency = Some(currency.to_string());
        self.txn_amount = Some(amount);
        self
    }
}

/// Allocates the next number in a sequence. The row lock lasts until commit, so numbers have no gaps.
pub async fn next_number(c: &mut PgConnection, key: &str, prefix: &str) -> Result<String> {
    let row = sqlx::query(
        "insert into numbering (key, prefix, next_val) values ($1, $2, 2)
         on conflict (tenant_id, key) do update set next_val = numbering.next_val + 1
         returning prefix, next_val - 1 as n, padding",
    )
    .bind(key)
    .bind(prefix)
    .fetch_one(&mut *c)
    .await?;
    let (p, n, w): (String, i64, i32) = (row.get("prefix"), row.get("n"), row.get("padding"));
    Ok(format!("{p}{n:0width$}", width = w.max(1) as usize))
}

pub async fn default_account(c: &mut PgConnection, role: &str) -> Result<Uuid> {
    let id: Option<Uuid> = sqlx::query_scalar("select account_id from account_defaults where role = $1")
        .bind(role)
        .fetch_optional(&mut *c)
        .await?;
    match id {
        Some(i) => Ok(i),
        None => rule(format!("No default account is set for '{role}'. Set one under General ledger, Default accounts.")),
    }
}

/// Receivables, payables, stock and goods received are each kept by their own ledger, which is the only thing that may
/// post to them. An account someone chose on a document is refused here if it is one of those, so the control account
/// can't drift from the documents behind it.
pub async fn refuse_control(c: &mut PgConnection, account: Uuid) -> Result<()> {
    let row = sqlx::query("select code || ' ' || name as label, control from accounts where id = $1").bind(account).fetch_optional(&mut *c).await?;
    let Some(row) = row else { return rule("Choose one of this company's accounts.") };
    if row.get::<Option<String>, _>("control").is_some() {
        return rule(format!("{} is a control account. It only takes postings from its own subledger.", row.get::<String, _>("label")));
    }
    Ok(())
}

/// What a bank account's ledger lines come to in the account's own currency. In the company's currency that is just
/// debits less credits. In another currency only lines that carry a foreign amount moved any money: a revaluation
/// changes what the balance is worth, not the balance.
pub fn bank_line_amount(bank_currency: &str, base_currency: &str) -> &'static str {
    if bank_currency == base_currency { "(l.debit - l.credit)" } else { "coalesce(l.txn_amount, 0)" }
}

/// The rate from document currency to base currency: 1 for base, the one given, or the latest on file.
pub async fn resolve_rate(c: &mut PgConnection, ctx: &Ctx, currency: &str, date: NaiveDate, given: Option<Decimal>) -> Result<Decimal> {
    if currency == ctx.base_currency {
        return Ok(Decimal::ONE);
    }
    if let Some(r) = given {
        if r <= Decimal::ZERO {
            return rule("Exchange rate must be greater than zero.");
        }
        return Ok(r);
    }
    let r: Option<Decimal> = sqlx::query_scalar(
        "select rate from exchange_rates where currency = $1 and rate_date <= $2 order by rate_date desc limit 1",
    )
    .bind(currency)
    .bind(date)
    .fetch_optional(&mut *c)
    .await?;
    match r {
        Some(r) => Ok(r),
        None => rule(format!("No exchange rate for {currency} on or before {date}. Add one under Exchange rates.")),
    }
}

/// An amount kept in the company's own currency, such as an item's price or an hourly rate, in a document's currency.
/// Four places, as unit prices have.
pub fn from_base(amount: Decimal, rate: Decimal) -> Decimal {
    if rate == Decimal::ONE { amount } else { crate::calc::round_dp(amount / rate, 4) }
}

pub struct Journal<'a> {
    pub date: NaiveDate,
    pub description: String,
    pub source: &'a str,
    pub source_id: Option<Uuid>,
    pub lines: Vec<Line>,
}

/// A company can keep each branch's books level. A journal across branches gets a line per branch on the balancing account,
/// so each one nets to nothing while the journal as a whole is unchanged. Anything with one branch or none has nothing to do.
async fn balance_branches(c: &mut PgConnection, lines: &mut Vec<Line>) -> Result<()> {
    let mut by: std::collections::BTreeMap<Option<Uuid>, Decimal> = Default::default();
    for l in lines.iter() {
        *by.entry(l.branch).or_default() += l.amount;
    }
    if by.keys().filter(|b| b.is_some()).count() < 2 {
        return Ok(());
    }
    let on: bool = sqlx::query_scalar("select balance_branches from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    if !on {
        return Ok(());
    }
    let account = crate::treasury::account_for(c, "branch_balancing", "1950", "Between branches", "asset", "Other assets").await?;
    for (branch, net) in by {
        if !net.is_zero() {
            lines.push(Line::new(account, -net).desc("Between branches").branch(branch));
        }
    }
    Ok(())
}

/// Rounds, drops empty lines and posts. Returns None when there is nothing to post.
pub async fn post(c: &mut PgConnection, ctx: &Ctx, j: Journal<'_>) -> Result<Option<Uuid>> {
    let mut lines: Vec<Line> = j
        .lines
        .into_iter()
        .map(|mut l| {
            l.amount = round_dp(l.amount, ctx.base_dp);
            l
        })
        .filter(|l| !l.amount.is_zero())
        .collect();
    if lines.is_empty() {
        return Ok(None);
    }
    let diff: Decimal = lines.iter().map(|l| l.amount).sum();
    if !diff.is_zero() {
        // Line-by-line currency conversion can leave pennies. Anything larger is a real bug and is refused.
        if !crate::calc::is_rounding(diff, lines.len(), ctx.base_dp) {
            return rule(format!("Posting is out of balance by {diff}."));
        }
        let acct = default_account(c, "rounding").await?;
        lines.push(Line::new(acct, -diff).desc("Rounding"));
    }
    balance_branches(c, &mut lines).await?;
    let number = next_number(c, "journal", "JE-").await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into journals (number, date, description, source, source_id, posted_by)
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(&number)
    .bind(j.date)
    .bind(&j.description)
    .bind(j.source)
    .bind(j.source_id)
    .bind(&ctx.user_name)
    .fetch_one(&mut *c)
    .await?;
    insert_lines(c, id, &lines).await?;
    sqlx::query("update journals set status = 'posted' where id = $1").bind(id).execute(&mut *c).await?;
    Ok(Some(id))
}

async fn insert_lines(c: &mut PgConnection, id: Uuid, lines: &[Line]) -> Result<()> {
    for (i, l) in lines.iter().enumerate() {
        let (d, cr) = if l.amount > Decimal::ZERO { (l.amount, Decimal::ZERO) } else { (Decimal::ZERO, -l.amount) };
        sqlx::query(
            "insert into journal_lines (journal_id, line_no, account_id, description, debit, credit, branch_id, project_id, party_id, txn_currency, txn_amount, cost_center_id, cost_code_id)
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(id)
        .bind(i as i32 + 1)
        .bind(l.account)
        .bind(&l.description)
        .bind(d)
        .bind(cr)
        .bind(l.branch)
        .bind(l.project)
        .bind(l.party)
        .bind(&l.txn_currency)
        .bind(l.txn_amount)
        .bind(l.cost_center)
        .bind(l.cost_code)
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// Posts the mirror image of a posted journal and marks the original reversed.
pub async fn reverse(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<Uuid> {
    let row = sqlx::query("select number, status, description, source, source_id from journals where id = $1 for update")
        .bind(id)
        .fetch_one(&mut *c)
        .await?;
    if row.get::<String, _>("status") != "posted" {
        return rule("Only a posted journal can be reversed.");
    }
    let number: String = row.get("number");
    let new_number = next_number(c, "journal", "JE-").await?;
    let new_id: Uuid = sqlx::query_scalar(
        "insert into journals (number, date, description, source, source_id, reversal_of, posted_by)
         values ($1,$2,$3,$4,$5,$6,$7) returning id",
    )
    .bind(&new_number)
    .bind(date)
    .bind(format!("Reversal of {number}"))
    .bind(row.get::<String, _>("source"))
    .bind(row.get::<Option<Uuid>, _>("source_id"))
    .bind(id)
    .bind(&ctx.user_name)
    .fetch_one(&mut *c)
    .await?;
    sqlx::query(
        "insert into journal_lines (journal_id, line_no, account_id, description, debit, credit, branch_id, project_id, party_id, txn_currency, txn_amount, cost_center_id, cost_code_id)
         select $1, line_no, account_id, description, credit, debit, branch_id, project_id, party_id, txn_currency, -txn_amount, cost_center_id, cost_code_id
         from journal_lines where journal_id = $2",
    )
    .bind(new_id)
    .bind(id)
    .execute(&mut *c)
    .await?;
    sqlx::query("update journals set status = 'posted' where id = $1").bind(new_id).execute(&mut *c).await?;
    sqlx::query("update journals set status = 'reversed' where id = $1").bind(id).execute(&mut *c).await?;
    Ok(new_id)
}

/// Posts a manual journal entered on screen.
pub async fn post_manual(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let row = sqlx::query("select status from journals where id = $1 for update").bind(id).fetch_one(&mut *c).await?;
    if row.get::<String, _>("status") != "draft" {
        return rule("Only a draft journal can be posted.");
    }
    let control: Option<String> = sqlx::query_scalar(
        "select a.code || ' ' || a.name from journal_lines l join accounts a on a.id = l.account_id
         where l.journal_id = $1 and a.control is not null limit 1",
    )
    .bind(id)
    .fetch_optional(&mut *c)
    .await?;
    if let Some(a) = control {
        return rule(format!("{a} is a control account. It only takes postings from its own subledger."));
    }
    let inactive: Option<String> = sqlx::query_scalar(
        "select a.code from journal_lines l join accounts a on a.id = l.account_id where l.journal_id = $1 and not a.active limit 1",
    )
    .bind(id)
    .fetch_optional(&mut *c)
    .await?;
    if let Some(a) = inactive {
        return rule(format!("Account {a} is inactive."));
    }
    // Keying a journal across branches gets the same balancing lines as anything else.
    let existing = sqlx::query("select branch_id, debit - credit as amount from journal_lines where journal_id = $1").bind(id).fetch_all(&mut *c).await?;
    let mut lines: Vec<Line> = existing.iter().map(|l| Line::new(Uuid::nil(), l.get("amount")).branch(l.get("branch_id"))).collect();
    let keyed = lines.len();
    balance_branches(c, &mut lines).await?;
    for (i, l) in lines.iter().enumerate().skip(keyed) {
        let (d, cr) = if l.amount > Decimal::ZERO { (l.amount, Decimal::ZERO) } else { (Decimal::ZERO, -l.amount) };
        sqlx::query("insert into journal_lines (journal_id, line_no, account_id, description, debit, credit, branch_id) values ($1,$2,$3,$4,$5,$6,$7)").bind(id).bind(i as i32 + 1).bind(l.account).bind(&l.description).bind(d).bind(cr).bind(l.branch).execute(&mut *c).await?;
    }
    sqlx::query("update journals set status = 'posted', posted_by = $2 where id = $1")
        .bind(id)
        .bind(&ctx.user_name)
        .execute(&mut *c)
        .await?;
    Ok(())
}

pub async fn audit(
    c: &mut PgConnection,
    ctx: &Ctx,
    entity: &str,
    id: Option<Uuid>,
    action: &str,
    before: Option<&serde_json::Value>,
    after: Option<&serde_json::Value>,
) -> Result<()> {
    sqlx::query("insert into audit_log (user_id, user_name, entity, entity_id, action, before, after) values ($1,$2,$3,$4,$5,$6,$7)")
        .bind(ctx.user_id)
        .bind(&ctx.user_name)
        .bind(entity)
        .bind(id)
        .bind(action)
        .bind(before.map(sqlx::types::Json))
        .bind(after.map(sqlx::types::Json))
        .execute(&mut *c)
        .await?;
    Ok(())
}
