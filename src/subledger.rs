//! Receivables and payables. The two sides mirror each other, so one implementation serves both.
//! Invariant: each control account's balance always equals open documents less unapplied payments.
use crate::calc::{carrying_base, grni_portion, round_dp};
use sqlx::AssertSqlSafe;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use crate::gl::{self, Journal, Line};
use crate::meta;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{FromRow, PgConnection, Row};
use uuid::Uuid;

#[derive(FromRow)]
struct Inv {
    side: String,
    doc_type: String,
    number: String,
    party_id: Uuid,
    date: NaiveDate,
    due_date: Option<NaiveDate>,
    currency: String,
    rate: Option<Decimal>,
    branch_id: Option<Uuid>,
    terms_id: Option<Uuid>,
    salesperson_id: Option<Uuid>,
    source_order_id: Option<Uuid>,
    status: String,
    total: Decimal,
    open_balance: Decimal,
    open_base: Decimal,
    journal_id: Option<Uuid>,
}

const INV: &str = "select side, doc_type, number, party_id, date, due_date, currency, rate, branch_id, terms_id, salesperson_id, source_order_id, status, total, open_balance, open_base, journal_id from invoices where id = $1 for update";

fn control_role(side: &str) -> &'static str {
    if side == "ar" { "ar" } else { "ap" }
}

async fn item_account(c: &mut PgConnection, item: Option<Uuid>, col: &str) -> Result<Option<Uuid>> {
    let Some(item) = item else { return Ok(None) };
    Ok(sqlx::query_scalar::<_, Option<Uuid>>(AssertSqlSafe(format!("select {col} from items where id = $1"))).bind(item).fetch_one(&mut *c).await?)
}

pub async fn release_invoice(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    release_invoice_core(c, ctx, id).await?;
    let doc = sqlx::query("select side, doc_type, party_id from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
    // A balance brought across was already sent by the old system.
    let brought: bool = sqlx::query_scalar("select opening from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
    if doc.get::<String, _>("side") == "ar" && !brought {
        crate::edi::auto_send(c, "invoice", id, doc.get("party_id")).await?;
    }
    // A share held back until the work is signed off. It leaves the amount due and sits on its own account until released.
    let r = sqlx::query("select retainage_percent, total, currency, doc_type, date from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
    let percent: Decimal = r.get("retainage_percent");
    if percent > Decimal::ZERO && r.get::<String, _>("doc_type") == "invoice" {
        let dp: i32 = sqlx::query_scalar("select ks_dp($1)").bind(r.get::<String, _>("currency")).fetch_one(&mut *c).await?;
        let held = round_dp(r.get::<Decimal, _>("total") * percent / Decimal::ONE_HUNDRED, dp as u32);
        if held > Decimal::ZERO {
            adjust(c, ctx, id, "retention", held, r.get("date"), None, None).await?;
        }
    }
    Ok(())
}

/// Brings the held share back into what is owed, due when the work was signed off.
pub async fn release_retention(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate, due: Option<NaiveDate>) -> Result<()> {
    sqlx::query("select 1 from invoices where id = $1 for update").bind(id).execute(&mut *c).await?;
    let adjs = sqlx::query("select id, invoice_id, kind, amount, base, journal_id, payment_id from invoice_adjustments where invoice_id = $1 and kind = 'retention' and not reversed and amount > 0").bind(id).fetch_all(&mut *c).await?;
    if adjs.is_empty() {
        return rule("Nothing is being held on this document.");
    }
    for a in &adjs {
        reverse_adjustment(c, ctx, a, date).await?;
    }
    sqlx::query("update invoices set due_date = coalesce($2, $3, due_date) where id = $1").bind(id).bind(due).bind(date).execute(&mut *c).await?;
    Ok(())
}

async fn release_invoice_core(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let opening: bool = sqlx::query_scalar("select opening from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
    let on_cash_scheme: bool = sqlx::query_scalar("select vat_scheme = 'cash' from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    let h: Inv = sqlx::query_as(INV).bind(id).fetch_one(&mut *c).await?;
    if h.status != "draft" {
        return rule("Only a draft document can be released.");
    }
    let res_name = if h.side == "ar" { "ar_invoices" } else { "ap_bills" };
    crud::recalc(c, meta::find(res_name).expect("defined"), id).await?;
    let due = match h.due_date {
        Some(d) => d,
        None => {
            let days: Option<i32> = sqlx::query_scalar(
                "select coalesce((select net_days from payment_terms where id = $2), (select t.net_days from business_accounts b join payment_terms t on t.id = b.terms_id where b.id = $1))",
            )
            .bind(h.party_id)
            .bind(h.terms_id)
            .fetch_one(&mut *c)
            .await?;
            h.date + chrono::Duration::days(days.unwrap_or(0) as i64)
        }
    };
    // Cash accounting is not for an invoice whose payment is not due in full within six months (VAT Notice 731, 2.7).
    let on_cash_scheme = on_cash_scheme && h.date.checked_add_months(chrono::Months::new(6)).is_some_and(|limit| due <= limit);

    let ar = h.side == "ar";
    let credit = h.doc_type == "credit";
    let rate = gl::resolve_rate(c, ctx, &h.currency, h.date, h.rate).await?;
    // Line sign: invoices credit revenue (AR) or debit expense (AP); credit notes flip.
    let line_sign = if ar != credit { Decimal::NEGATIVE_ONE } else { Decimal::ONE };

    let rows = sqlx::query(
        "select l.id, l.item_id, l.description, l.qty, l.amount, l.tax_amount, l.tax_code_id, l.account_id, l.project_id, l.cost_center_id, l.cost_code_id, l.so_line_id, l.receipt_line_id, l.defer_months, l.defer_start,
                i.type as item_type, l.unit_price
         from invoice_lines l left join items i on i.id = l.item_id where l.invoice_id = $1 order by l.line_no",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    if rows.is_empty() {
        return rule("Add at least one line before releasing.");
    }
    let mut lines: Vec<Line> = vec![];
    let mut total_base = Decimal::ZERO;
    let mut total = Decimal::ZERO;
    let mut net_base_total = Decimal::ZERO;
    for l in &rows {
        let amount: Decimal = l.get("amount");
        let tax: Decimal = l.get("tax_amount");
        total += amount + tax;
        let base = round_dp(amount * rate, ctx.base_dp);
        let tax_base = round_dp(tax * rate, ctx.base_dp);
        total_base += base + tax_base;
        net_base_total += base;
        let item: Option<Uuid> = l.get("item_id");
        let item_type: Option<String> = l.get("item_type");
        let project: Option<Uuid> = l.get("project_id");
        let cost_code: Option<Uuid> = l.get("cost_code_id");
        let cost_center: Option<Uuid> = l.get("cost_center_id");
        let qty: Decimal = l.get("qty");
        let desc: Option<String> = l.get("description");
        let desc = desc.unwrap_or_else(|| h.number.clone());
        let explicit: Option<Uuid> = l.get("account_id");
        let so_line: Option<Uuid> = l.get("so_line_id");
        let rc_line: Option<Uuid> = l.get("receipt_line_id");
        if matches!(item_type.as_deref(), Some("stock" | "kit")) && explicit.is_none() {
            if ar && !credit && so_line.is_none() {
                return rule("Stock items are invoiced from a sales order, so that stock and cost of sales stay right. For a price-only charge, set an account on the line.");
            }
            if !ar && rc_line.is_none() {
                return rule("Stock items are billed from a purchase receipt, so that stock and cost stay right. For a price-only charge, set an account on the line.");
            }
        }
        if let Some(sl) = so_line {
            let allowed = sqlx::query(
                "select sl.qty, sl.shipped_qty, sl.drop_ship, i.type, coalesce((select sum(x.qty) from invoice_lines x join invoices v on v.id = x.invoice_id
                    where x.so_line_id = sl.id and v.status = 'released' and v.doc_type = 'invoice'), 0) as done
                 from sales_order_lines sl join items i on i.id = sl.item_id where sl.id = $1 for update of sl",
            )
            .bind(sl)
            .fetch_one(&mut *c)
            .await?;
            let limit: Decimal = if matches!(allowed.get::<String, _>("type").as_str(), "stock" | "kit") || allowed.get::<bool, _>("drop_ship") { allowed.get("shipped_qty") } else { allowed.get("qty") };
            if allowed.get::<Decimal, _>("done") + qty > limit {
                return rule(format!("{desc}: invoicing {qty} is more than has been shipped and not yet invoiced."));
            }
        }
        if let Some(rl) = rc_line {
            if credit {
                return rule("A credit note cannot be matched to a receipt line.");
            }
            let row = sqlx::query("select qty, value, billed_qty, billed_value from receipt_lines where id = $1 for update").bind(rl).fetch_one(&mut *c).await?;
            let (rq, rv, bq, bv): (Decimal, Option<Decimal>, Decimal, Decimal) = (row.get("qty"), row.get("value"), row.get("billed_qty"), row.get("billed_value"));
            if bq + qty > rq {
                return rule(format!("{desc}: billing {qty} is more than was received and not yet billed."));
            }
            let grni = grni_portion(rq, rv.unwrap_or_default(), bq, bv, qty, ctx.base_dp);
            sqlx::query("update receipt_lines set billed_qty = billed_qty + $2, billed_value = billed_value + $3 where id = $1").bind(rl).bind(qty).bind(grni).execute(&mut *c).await?;
            sqlx::query("update invoice_lines set grni_amount = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(grni).execute(&mut *c).await?;
            lines.push(Line::new(gl::default_account(c, "grni").await?, grni).desc(desc.clone()).project(project).cost_code(cost_code).branch(h.branch_id));
            let ppv = base - grni;
            if !ppv.is_zero() {
                lines.push(Line::new(gl::default_account(c, "ppv").await?, ppv).desc(format!("Price variance: {desc}")).project(project).cost_code(cost_code).branch(h.branch_id));
            }
        } else {
            let acct = match explicit {
                Some(a) => {
                    gl::refuse_control(c, a).await?;
                    a
                }
                None => {
                    let col = if ar { "revenue_account_id" } else { "expense_account_id" };
                    match item_account(c, item, col).await? {
                        Some(a) => a,
                        None => gl::default_account(c, if ar { "revenue" } else { "expense" }).await?,
                    }
                }
            };
            // A deferred line goes to the balance sheet first, and to its real account month by month.
            let defer: Option<i32> = l.get("defer_months");
            let posted_to = if let Some(months) = defer {
                if credit {
                    return rule("A credit note cannot be spread over months. Credit the invoice's deferred amount with a journal instead.");
                }
                let start = l.get::<Option<NaiveDate>, _>("defer_start").unwrap_or(h.date);
                crate::processes::create_deferral(c, &h.side, id, &desc, acct, project, h.branch_id, base, months, start).await?;
                gl::default_account(c, if ar { "deferred_revenue" } else { "prepaid_expense" }).await?
            } else {
                acct
            };
            lines.push(Line::new(posted_to, line_sign * base).desc(desc.clone()).project(if defer.is_some() { None } else { project }).cost_code(if defer.is_some() { None } else { cost_code }).cost_center(if defer.is_some() { None } else { cost_center }).branch(h.branch_id).txn(&h.currency, line_sign * amount));
        }
        if opening {
            continue;
        }
        let code: Option<Uuid> = l.get("tax_code_id");
        let doc_sign = if credit { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        // A line with no tax still counts as net sales or purchases on the return.
        let mut net_for_report = doc_sign * base;
        let doc_dp: i32 = sqlx::query_scalar("select ks_dp($1)").bind(&h.currency).fetch_one(&mut *c).await?;
        let parts = sqlx::query("select part_name, sales_account, purchase_account, tax, reverse_charge from ks_tax_parts($1, $2, $3)")
            .bind(code)
            .bind(amount)
            .bind(doc_dp)
            .fetch_all(&mut *c)
            .await?;
        // Each part converts on its own, and the last takes what is left, so the parts add up to the tax posted.
        let mut left = tax_base;
        let charged: Vec<bool> = parts.iter().map(|p| !p.get::<bool, _>("reverse_charge")).collect();
        let last_charged = charged.iter().rposition(|x| *x);
        for (i, part) in parts.iter().enumerate() {
            let reverse: bool = part.get("reverse_charge");
            let part_tax: Decimal = part.get("tax");
            let mut part_base = round_dp(part_tax * rate, ctx.base_dp);
            if !reverse {
                if Some(i) == last_charged {
                    part_base = left;
                }
                left -= part_base;
            }
            let mut real_account = None;
            let part_name: String = part.get("part_name");
            let own: Option<Uuid> = part.get(if ar { "sales_account" } else { "purchase_account" });
            if reverse {
                // The buyer accounts for both sides, and it nets to nothing. A seller just does not charge it.
                if !ar {
                    let input = match own {
                        Some(a) => a,
                        None => gl::default_account(c, "tax_input").await?,
                    };
                    let output: Option<Uuid> = part.get("sales_account");
                    let output = match output {
                        Some(a) => a,
                        None => gl::default_account(c, "tax_output").await?,
                    };
                    lines.push(Line::new(input, line_sign * part_base).desc(format!("Reverse charge: {desc}")));
                    lines.push(Line::new(output, -line_sign * part_base).desc(format!("Reverse charge: {desc}")));
                }
            } else {
                let acct = match own {
                    Some(a) => a,
                    None => gl::default_account(c, if ar { "tax_output" } else { "tax_input" }).await?,
                };
                // On cash accounting it waits on one side until the money moves.
                let posted = if on_cash_scheme { pending_vat_account(c, ar).await? } else { acct };
                real_account = Some(acct);
                lines.push(Line::new(posted, line_sign * part_base).desc(format!("{part_name}: {desc}")).project(project).cost_code(cost_code).branch(h.branch_id));
            }
            let (report_tax, is_rc) = if reverse && ar { (Decimal::ZERO, false) } else { (doc_sign * part_base, reverse) };
            // A reverse charge belongs to the return at once, on either scheme.
            sqlx::query("insert into invoice_tax_lines (invoice_id, side, date, tax_code_id, component, net_base, tax_base, reverse_charge, held, account_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
                .bind(id)
                .bind(&h.side)
                .bind(h.date)
                .bind(code)
                .bind(&part_name)
                .bind(net_for_report)
                .bind(report_tax)
                .bind(is_rc)
                .bind(on_cash_scheme && !reverse)
                .bind(real_account)
                .execute(&mut *c)
                .await?;
            net_for_report = Decimal::ZERO;
        }
        if parts.is_empty() {
            sqlx::query("insert into invoice_tax_lines (invoice_id, side, date, net_base, held) values ($1,$2,$3,$4,$5)").bind(id).bind(&h.side).bind(h.date).bind(net_for_report).bind(on_cash_scheme).execute(&mut *c).await?;
        }
    }
    if total <= Decimal::ZERO {
        return rule("The document total must be greater than zero.");
    }
    let control = gl::default_account(c, control_role(&h.side)).await?;
    lines.push(Line::new(control, -line_sign * total_base).desc(h.number.clone()).party(h.party_id).branch(h.branch_id).txn(&h.currency, -line_sign * total));

    let journal = gl::post(c, ctx, Journal { date: h.date, description: format!("{} {}", if ar { "Invoice" } else { "Bill" }, h.number), source: res_name, source_id: Some(id), lines }).await?;
    // Early settlement terms, from the document's terms or the party's usual ones.
    let terms = sqlx::query("select discount_days, discount_percent from payment_terms where id = coalesce($1, (select terms_id from business_accounts where id = $2))").bind(h.terms_id).bind(h.party_id).fetch_optional(&mut *c).await?;
    let (discount_date, discount_amount) = match terms.filter(|t| !credit && t.get::<Decimal, _>("discount_percent") > Decimal::ZERO) {
        Some(t) => {
            let dp: i32 = sqlx::query_scalar("select ks_dp($1)").bind(&h.currency).fetch_one(&mut *c).await?;
            (Some(h.date + chrono::Duration::days(t.get::<i32, _>("discount_days") as i64)), round_dp(total * t.get::<Decimal, _>("discount_percent") / Decimal::ONE_HUNDRED, dp as u32))
        }
        None => (None, Decimal::ZERO),
    };
    sqlx::query("update invoices set status = 'released', rate = $2, total_base = $3, open_balance = total, open_base = $3, journal_id = $4, due_date = $5, discount_date = $6, discount_amount = $7, version = version + 1 where id = $1")
        .bind(id)
        .bind(rate)
        .bind(total_base)
        .bind(journal)
        .bind(due)
        .bind(discount_date)
        .bind(discount_amount)
        .execute(&mut *c)
        .await?;
    if ar {
        // Whoever sold it: named on the document, else on its order, else the customer's usual person.
        let sp: Option<Uuid> = sqlx::query_scalar(
            "select coalesce($1, (select salesperson_id from sales_orders where id = $2), (select salesperson_id from business_accounts where id = $3))",
        )
        .bind(h.salesperson_id)
        .bind(h.source_order_id)
        .bind(h.party_id)
        .fetch_one(&mut *c)
        .await?;
        let net = if credit { -net_base_total } else { net_base_total };
        crate::processes::accrue_commission(c, ctx, id, sp, h.date, net, &h.number).await?;
        crate::orders::refresh_sales_status(c, id).await?;
    } else {
        crate::orders::refresh_purchase_status(c, id).await?;
    }
    Ok(())
}

pub async fn void_invoice(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let h: Inv = sqlx::query_as(INV).bind(id).fetch_one(&mut *c).await?;
    if h.status != "released" {
        return rule("Only a released document can be voided.");
    }
    if date < h.date {
        return rule(format!("It is dated {}, so it can't be voided before then.", h.date));
    }
    if h.open_balance != h.total {
        return rule("Payments, credits or write-offs are settled against this document. Use Undo settlements first.");
    }
    let spread: Decimal = sqlx::query_scalar("select coalesce(sum(recognized), 0)::numeric from deferrals where invoice_id = $1").bind(id).fetch_one(&mut *c).await?;
    if !spread.is_zero() {
        return rule("Some of this document's deferred amount has already been recognised, so it cannot be voided. Use a credit note and a journal.");
    }
    sqlx::query("update deferrals set status = 'cancelled', version = version + 1 where invoice_id = $1").bind(id).execute(&mut *c).await?;
    crate::processes::reverse_commission(c, ctx, id, date, &h.number).await?;
    if let Some(j) = h.journal_id {
        gl::reverse(c, ctx, j, date).await?;
    }
    clear_revaluation(c, ctx, &h.side, h.doc_type == "credit", h.party_id, h.open_base, id, true, date).await?;
    undo_cash_vat(c, ctx, id, &h.number, date).await?;
    sqlx::query(
        "insert into invoice_tax_lines (invoice_id, side, date, tax_code_id, component, net_base, tax_base, reverse_charge, held, account_id, source_line, kind)
         select invoice_id, side, $2, tax_code_id, component, -net_base, -tax_base, reverse_charge, held, account_id, source_line, kind from invoice_tax_lines where invoice_id = $1",
    )
    .bind(id)
    .bind(date)
    .execute(&mut *c)
    .await?;
    // Undo receipt matching with exactly the value this bill cleared.
    sqlx::query(
        "update receipt_lines r set billed_qty = r.billed_qty - l.qty, billed_value = r.billed_value - l.grni_amount
         from invoice_lines l where l.invoice_id = $1 and l.receipt_line_id = r.id",
    )
    .bind(id)
    .execute(&mut *c)
    .await?;
    free_sources(c, id).await?;
    sqlx::query("update project_milestones set invoice_id = null where invoice_id = $1").bind(id).execute(&mut *c).await?;
    sqlx::query("update production_operations set subcontract_bill_id = null where subcontract_bill_id = $1").bind(id).execute(&mut *c).await?;
    // Its order may have closed itself on this document. What it covered needs billing again, so reopen it.
    let order: Option<Uuid> = sqlx::query_scalar("select source_order_id from invoices where id = $1").bind(id).fetch_one(&mut *c).await?;
    let table = if h.side == "ar" { "sales_orders" } else { "purchase_orders" };
    sqlx::query(AssertSqlSafe(format!("update {table} set status = 'open', version = version + 1 where id = $1 and status = 'closed'"))).bind(order).execute(&mut *c).await?;
    sqlx::query("update invoices set status = 'void', open_balance = 0, open_base = 0, version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// What a document was raised from can be billed or credited afresh once the document is voided or deleted.
pub async fn free_sources(c: &mut PgConnection, id: Uuid) -> Result<()> {
    for sql in [
        "update time_entries set status = 'released', invoice_id = null where invoice_id = $1",
        "update service_orders set status = 'completed', invoice_id = null, version = version + 1 where invoice_id = $1 and status = 'invoiced'",
        "update customer_returns set status = 'released', credit_id = null, version = version + 1 where credit_id = $1 and status = 'credited'",
        "update vendor_returns set status = 'released', credit_id = null, version = version + 1 where credit_id = $1 and status = 'credited'",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *c).await?;
    }
    Ok(())
}

/// Takes back VAT that cash accounting has moved on for a document. Undone payments have already taken theirs back, so
/// this is only what was made due on leaving cash accounting, which the document's own journal knows nothing about.
async fn undo_cash_vat(c: &mut PgConnection, ctx: &Ctx, id: Uuid, number: &str, date: NaiveDate) -> Result<()> {
    let moved: Vec<(Uuid, Decimal)> = sqlx::query_as(
        "select l.account_id, sum(l.debit - l.credit)::numeric from journals j join journal_lines l on l.journal_id = j.id
         where j.source = 'cash_vat' and j.source_id = $1 and j.status <> 'draft' group by l.account_id having sum(l.debit - l.credit) <> 0 order by l.account_id",
    )
    .bind(id)
    .fetch_all(&mut *c)
    .await?;
    if moved.is_empty() {
        return Ok(());
    }
    let lines = moved.into_iter().map(|(account, net)| Line::new(account, -net).desc(format!("VAT taken back: {number}"))).collect();
    gl::post(c, ctx, Journal { date, description: format!("Cash accounting VAT taken back: {number}"), source: "cash_vat", source_id: Some(id), lines }).await?;
    Ok(())
}

#[derive(FromRow)]
struct Pay {
    side: String,
    number: String,
    party_id: Uuid,
    bank_account_id: Uuid,
    date: NaiveDate,
    rate: Option<Decimal>,
    amount: Decimal,
    unapplied: Decimal,
    unapplied_base: Decimal,
    status: String,
    journal_id: Option<Uuid>,
}
const PAY: &str = "select side, number, party_id, bank_account_id, date, rate, amount, unapplied, unapplied_base, status, journal_id from payments where id = $1 for update";

pub async fn release_payment(c: &mut PgConnection, ctx: &Ctx, id: Uuid) -> Result<()> {
    let p: Pay = sqlx::query_as(PAY).bind(id).fetch_one(&mut *c).await?;
    if p.status != "draft" {
        return rule("Only a draft payment can be released.");
    }
    if p.amount <= Decimal::ZERO {
        return rule("The payment amount must be greater than zero.");
    }
    let bank = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(p.bank_account_id).fetch_one(&mut *c).await?;
    let currency: String = bank.get("currency");
    let bank_acct: Uuid = bank.get("account_id");
    let rate = gl::resolve_rate(c, ctx, &currency, p.date, p.rate).await?;
    let base = round_dp(p.amount * rate, ctx.base_dp);
    let ar = p.side == "ar";
    let sign = if ar { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
    let control = gl::default_account(c, control_role(&p.side)).await?;
    let lines = vec![
        Line::new(bank_acct, sign * base).desc(p.number.clone()).party(p.party_id).txn(&currency, sign * p.amount),
        Line::new(control, -sign * base).desc(p.number.clone()).party(p.party_id).txn(&currency, -sign * p.amount),
    ];
    let source = if ar { "ar_payments" } else { "ap_payments" };
    let j = gl::post(c, ctx, Journal { date: p.date, description: format!("Payment {}", p.number), source, source_id: Some(id), lines }).await?;
    sqlx::query("update payments set status = 'released', rate = $2, currency = $3, unapplied = amount, unapplied_base = $4, journal_id = $5, version = version + 1 where id = $1")
        .bind(id)
        .bind(rate)
        .bind(&currency)
        .bind(base)
        .bind(j)
        .execute(&mut *c)
        .await?;
    let apps = sqlx::query("select invoice_id, amount, discount from payment_lines where payment_id = $1 order by line_no").bind(id).fetch_all(&mut *c).await?;
    for a in &apps {
        let (invoice, discount): (Uuid, Decimal) = (a.get("invoice_id"), a.get("discount"));
        apply(c, ctx, Source::Payment(id), invoice, a.get("amount"), p.date).await?;
        if discount > Decimal::ZERO {
            let row = sqlx::query("select discount_amount, discount_date from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
            if row.get::<Option<NaiveDate>, _>("discount_date").is_none_or(|d| p.date > d) {
                return rule("The early settlement date for this document has passed, or it has no such terms.");
            }
            // The offer is for the document, not for each payment: two part payments can't each take all of it.
            let taken: Decimal = sqlx::query_scalar("select coalesce(sum(amount), 0)::numeric from invoice_adjustments where invoice_id = $1 and kind = 'discount'").bind(invoice).fetch_one(&mut *c).await?;
            let offered: Decimal = row.get("discount_amount");
            if taken + discount > offered {
                return rule(if taken.is_zero() { format!("The discount offered is only {}.", offered.normalize()) } else { format!("The discount offered is {}, and {} of it has already been taken.", offered.normalize(), taken.normalize()) });
            }
            adjust(c, ctx, invoice, "discount", discount, p.date, None, Some(id)).await?;
        }
    }
    Ok(())
}

/// Hands the money for a credit note back, from a bank account, instead of setting it against another invoice.
/// Company currency only: a foreign one would have an exchange difference that nobody has yet decided how to treat.
pub async fn refund_credit(c: &mut PgConnection, ctx: &Ctx, id: Uuid, bank: Uuid, amount: Option<Decimal>, date: NaiveDate, rate: Option<Decimal>) -> Result<()> {
    let h: Inv = sqlx::query_as(INV).bind(id).fetch_one(&mut *c).await?;
    if h.doc_type != "credit" || h.status != "released" {
        return rule("Only a released credit note can be refunded.");
    }
    let amount = amount.unwrap_or(h.open_balance);
    if amount <= Decimal::ZERO {
        return rule("There is nothing left on this credit note to refund.");
    }
    if amount > h.open_balance {
        return rule(format!("Only {} of this credit note is still open.", h.open_balance.normalize()));
    }
    let b = sqlx::query("select account_id, currency from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    if b.get::<String, _>("currency") != h.currency {
        return rule("Choose a bank account in the same currency.");
    }
    // The credit note comes off the books at what it has been carried at; the bank moves at the day's rate. In
    // another currency the two differ, and the difference is an exchange gain or loss.
    let rate = gl::resolve_rate(c, ctx, &h.currency, date, rate).await?;
    let at_bank = round_dp(amount * rate, ctx.base_dp);
    let carried = carrying_base(h.open_balance, h.open_base, amount, ctx.base_dp);
    let sign = control_sign(&h.side, false);
    let control = gl::default_account(c, control_role(&h.side)).await?;
    let mut lines = vec![
        Line::new(control, sign * carried).desc(format!("Refund of {}", h.number)).party(h.party_id).txn(&h.currency, sign * amount),
        Line::new(b.get("account_id"), -sign * at_bank).desc(format!("Refund of {}", h.number)).party(h.party_id).txn(&h.currency, -sign * amount),
    ];
    if at_bank != carried {
        lines.push(Line::new(gl::default_account(c, "fx").await?, sign * (at_bank - carried)).desc(format!("Exchange difference on refund of {}", h.number)).party(h.party_id));
    }
    let journal = gl::post(c, ctx, Journal { date, description: format!("Refund of {}", h.number), source: "credit_refunds", source_id: Some(id), lines }).await?;
    sqlx::query("update invoices set open_balance = open_balance - $2, open_base = open_base - $3, version = version + 1 where id = $1").bind(id).bind(amount).bind(carried).execute(&mut *c).await?;
    sqlx::query("insert into credit_refunds (invoice_id, bank_account_id, date, amount, base_amount, journal_id) values ($1,$2,$3,$4,$5,$6)").bind(id).bind(bank).bind(date).bind(amount).bind(carried).bind(journal).execute(&mut *c).await?;
    sync_cash_vat(c, ctx, id, date).await?;
    Ok(())
}

/// Takes back the latest refund against a credit note: its journal is reversed and the credit is open again.
/// A refund given at a till is undone as a whole: the credit note and the return are voided too, so the goods
/// leave stock again and the sale can be refunded afresh.
pub async fn undo_refund(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let Some(r) = sqlx::query("select id, date, amount, coalesce(base_amount, amount) as base, journal_id from credit_refunds where invoice_id = $1 and undone_on is null order by date desc, created_at desc limit 1 for update")
        .bind(id)
        .fetch_optional(&mut *c)
        .await?
    else {
        return rule("No refund has been made against this credit note.");
    };
    let (refund, made, amount, base): (Uuid, NaiveDate, Decimal, Decimal) = (r.get("id"), r.get("date"), r.get("amount"), r.get("base"));
    if date < made {
        return rule(format!("The refund was made on {made}. It cannot be undone before then."));
    }
    let back = gl::reverse(c, ctx, r.get("journal_id"), date).await?;
    sqlx::query("update credit_refunds set undone_on = $2, undo_journal_id = $3 where id = $1").bind(refund).bind(date).bind(back).execute(&mut *c).await?;
    sqlx::query("update invoices set open_balance = open_balance + $2, open_base = open_base + $3, version = version + 1 where id = $1").bind(id).bind(amount).bind(base).execute(&mut *c).await?;
    sync_cash_vat(c, ctx, id, date).await?;
    let till: Option<Uuid> = sqlx::query_scalar("update pos_refunds set undone_at = now() where invoice_id = $1 and undone_at is null returning id").bind(id).fetch_optional(&mut *c).await?;
    if till.is_some() {
        ctx.need("inventory.post")?;
        let ret: Option<Uuid> = sqlx::query_scalar("select id from customer_returns where credit_id = $1").bind(id).fetch_optional(&mut *c).await?;
        Box::pin(void_invoice(c, ctx, id, date)).await?;
        if let Some(ret) = ret {
            crate::actions::void_customer_return(c, ctx, ret, date).await?;
        }
    }
    Ok(())
}

async fn pending_vat_account(c: &mut PgConnection, ar: bool) -> Result<Uuid> {
    if ar {
        crate::treasury::account_for(c, "vat_pending_output", "2105", "Output VAT not yet due", "liability", "Tax").await
    } else {
        crate::treasury::account_for(c, "vat_pending_input", "1305", "Input VAT not yet reclaimable", "asset", "Other current assets").await
    }
}

/// The rate HMRC sets for a subcontractor's status. These can change, so they live in one place.
fn cis_rate(status: &str) -> Decimal {
    match status {
        "standard" => Decimal::from(20),
        "higher" => Decimal::from(30),
        _ => Decimal::ZERO,
    }
}

/// What a bill should have held back in all, and what has been so far. None if it is not a CIS bill.
async fn cis_position(c: &mut PgConnection, ctx: &Ctx, bill: Uuid) -> Result<Option<(Decimal, Decimal, Decimal)>> {
    let r = sqlx::query(
        "select b.cis_status, i.total,
                coalesce((select sum(l.amount) from invoice_lines l where l.invoice_id = i.id and not l.is_materials), 0) as labour,
                coalesce((select sum(a.amount) from invoice_adjustments a where a.invoice_id = i.id and a.kind = 'cis'), 0) as held
         from invoices i join business_accounts b on b.id = i.party_id where i.id = $1 and i.side = 'ap' and i.doc_type = 'invoice'",
    )
    .bind(bill)
    .fetch_optional(&mut *c)
    .await?;
    let Some(r) = r else { return Ok(None) };
    let Some(status) = r.get::<Option<String>, _>("cis_status") else { return Ok(None) };
    let rate = cis_rate(&status);
    if rate.is_zero() {
        return Ok(None);
    }
    let labour: Decimal = r.get("labour");
    Ok(Some((round_dp(labour * rate / Decimal::ONE_HUNDRED, ctx.base_dp), r.get("held"), r.get("total"))))
}

/// How much of a bill still has to be held back rather than paid to the subcontractor.
pub async fn cis_left(c: &mut PgConnection, ctx: &Ctx, bill: Uuid) -> Result<Decimal> {
    Ok(cis_position(c, ctx, bill).await?.map_or(Decimal::ZERO, |(whole, held, _)| (whole - held).max(Decimal::ZERO)))
}

/// Holds back the deduction on a subcontractor's bill, owed to HMRC instead. Paying part of the bill holds back the
/// same share. Paying `paying` in cash means this much settled in all: paying / (1 - deduction share of the bill).
pub async fn deduct_cis(c: &mut PgConnection, ctx: &Ctx, bill: Uuid, paying: Option<Decimal>, date: NaiveDate) -> Result<Decimal> {
    let Some((whole, held, total)) = cis_position(c, ctx, bill).await? else {
        return rule("This bill has nothing to deduct: it is not from a subcontractor paid under deduction.");
    };
    let left = whole - held;
    if left <= Decimal::ZERO {
        return rule("The deduction on this bill has already been made.");
    }
    let amount = match paying {
        None => left,
        Some(cash) if cash <= Decimal::ZERO => return rule("Enter what is being paid."),
        Some(cash) => {
            let share = if total.is_zero() { Decimal::ONE } else { whole / total };
            if share >= Decimal::ONE {
                return rule("The deduction is as much as the bill, so there is nothing to pay in cash. Make the whole deduction instead.");
            }
            round_dp(cash * share / (Decimal::ONE - share), ctx.base_dp).min(left)
        }
    };
    let account = crate::treasury::account_for(c, "cis_payable", "2260", "CIS deductions owed to HMRC", "liability", "Tax").await?;
    Box::pin(adjust(c, ctx, bill, "cis", amount, date, Some(account), None)).await?;
    Ok(amount)
}

/// Tax a contractor held back from what they paid us. It settles that much of the invoice, as money would, and
/// sits as an asset until it is set against what the company owes HMRC or reclaimed.
pub async fn cis_suffered(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, amount: Decimal, date: NaiveDate) -> Result<()> {
    let side: String = sqlx::query_scalar("select side from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
    if side != "ar" {
        return rule("This is for an invoice to a customer who held tax back.");
    }
    let account = crate::treasury::account_for(c, "cis_suffered", "1320", "CIS tax held back by customers", "asset", "Other current assets").await?;
    Box::pin(adjust(c, ctx, invoice, "cis_suffered", amount, date, Some(account), None)).await
}

/// Money can't reach a subcontractor ahead of the deduction that belongs with it.
async fn check_cis_kept_up(c: &mut PgConnection, ctx: &Ctx, bill: Uuid, after: Decimal) -> Result<()> {
    let Some((whole, held, total)) = cis_position(c, ctx, bill).await? else { return Ok(()) };
    if total.is_zero() {
        return Ok(());
    }
    let owing = round_dp(whole * after / total, ctx.base_dp);
    if held + Decimal::new(1, ctx.base_dp) < owing {
        return rule(format!("Make the CIS deduction on this bill first. {} should have been held back by now, and {} has.", owing.normalize(), held.normalize()));
    }
    Ok(())
}

/// Brings a document's VAT in line with what has really been paid. Worked out from the totals each time, so paying,
/// undoing and paying again can't drift: only the difference is booked, on the date it happened. VAT on an amount
/// written off or discounted never becomes due, so it leaves the holding account for wherever the adjustment went.
pub async fn sync_cash_vat(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, date: NaiveDate) -> Result<()> {
    settle_cash_vat(c, ctx, invoice, date, false).await
}

/// With `whole`, everything not lost is treated as paid: on leaving the scheme, VAT still waiting falls due at once.
async fn settle_cash_vat(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, date: NaiveDate, whole: bool) -> Result<()> {
    let closed: bool = sqlx::query_scalar("select cash_vat_closed from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
    if closed {
        return Ok(());
    }
    let held = sqlx::query("select id, tax_code_id, component, net_base, tax_base, account_id from invoice_tax_lines where invoice_id = $1 and held and source_line is null and kind = 'normal' and tax_base + net_base <> 0 order by date, id").bind(invoice).fetch_all(&mut *c).await?;
    if held.is_empty() {
        return Ok(());
    }
    let h = sqlx::query(
        "select i.side, i.number, i.party_id, i.total, i.status,
                coalesce((select sum(a.amount) from applications a where a.invoice_id = i.id or a.credit_id = i.id), 0) + coalesce((select sum(r.amount) from credit_refunds r where r.invoice_id = i.id and r.undone_on is null), 0)
                  + coalesce((select sum(a.amount) from invoice_adjustments a where a.invoice_id = i.id and a.kind in ('cis','cis_suffered')), 0) as paid,
                coalesce((select sum(a.amount) from invoice_adjustments a where a.invoice_id = i.id and a.kind not in ('retention','cis','cis_suffered')), 0) as lost
         from invoices i where i.id = $1",
    )
    .bind(invoice)
    .fetch_one(&mut *c)
    .await?;
    if h.get::<String, _>("status") != "released" {
        return Ok(());
    }
    let side: String = h.get("side");
    let ar = side == "ar";
    let total: Decimal = h.get("total");
    if total.is_zero() {
        return Ok(());
    }
    let (paid, lost): (Decimal, Decimal) = (h.get("paid"), h.get("lost"));
    let paid = if whole { total - lost } else { paid };
    let number: String = h.get("number");
    let pending = pending_vat_account(c, ar).await?;
    // Sales VAT is a credit when it falls due; purchase VAT is a debit.
    let sign = if ar { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let clear_to: Option<Uuid> = sqlx::query_scalar(
        "select l.account_id from invoice_adjustments a join journal_lines l on l.journal_id = a.journal_id join accounts x on x.id = l.account_id
         where a.invoice_id = $1 and a.kind not in ('retention','cis','cis_suffered') and x.control is null order by a.date desc limit 1",
    )
    .bind(invoice)
    .fetch_optional(&mut *c)
    .await?;
    let mut lines = vec![];
    for p in &held {
        let line: Uuid = p.get("id");
        let (net, tax): (Decimal, Decimal) = (p.get("net_base"), p.get("tax_base"));
        let done = sqlx::query("select coalesce(sum(net_base) filter (where kind = 'recognised'), 0)::numeric as n, coalesce(sum(tax_base) filter (where kind = 'recognised'), 0)::numeric as t, coalesce(sum(tax_base) filter (where kind = 'cleared'), 0)::numeric as c from invoice_tax_lines where source_line = $1").bind(line).fetch_one(&mut *c).await?;
        let share = |part: Decimal, of: Decimal| round_dp(part * of / total, ctx.base_dp);
        let (d_net, d_tax) = (share(net, paid) - done.get::<Decimal, _>("n"), share(tax, paid) - done.get::<Decimal, _>("t"));
        let d_lost = share(tax, lost) - done.get::<Decimal, _>("c");
        if !d_net.is_zero() || !d_tax.is_zero() {
            sqlx::query("insert into invoice_tax_lines (invoice_id, side, date, tax_code_id, component, net_base, tax_base, source_line, kind) values ($1,$2,$3,$4,$5,$6,$7,$8,'recognised')")
                .bind(invoice)
                .bind(&side)
                .bind(date)
                .bind(p.get::<Option<Uuid>, _>("tax_code_id"))
                .bind(p.get::<Option<String>, _>("component"))
                .bind(d_net)
                .bind(d_tax)
                .bind(line)
                .execute(&mut *c)
                .await?;
            if !d_tax.is_zero()
                && let Some(account) = p.get::<Option<Uuid>, _>("account_id")
            {
                lines.push(Line::new(account, sign * d_tax).desc(format!("VAT now due: {number}")));
                lines.push(Line::new(pending, -sign * d_tax).desc(format!("VAT now due: {number}")));
            }
        }
        if !d_lost.is_zero()
            && let Some(account) = clear_to
        {
            sqlx::query("insert into invoice_tax_lines (invoice_id, side, date, tax_code_id, component, tax_base, source_line, kind, held) values ($1,$2,$3,$4,$5,$6,$7,'cleared',true)")
                .bind(invoice)
                .bind(&side)
                .bind(date)
                .bind(p.get::<Option<Uuid>, _>("tax_code_id"))
                .bind(p.get::<Option<String>, _>("component"))
                .bind(d_lost)
                .bind(line)
                .execute(&mut *c)
                .await?;
            lines.push(Line::new(account, sign * d_lost).desc(format!("VAT not due: {number}")));
            lines.push(Line::new(pending, -sign * d_lost).desc(format!("VAT not due: {number}")));
        }
    }
    if !lines.is_empty() {
        gl::post(c, ctx, Journal { date, description: format!("Cash accounting VAT: {number}"), source: "cash_vat", source_id: Some(invoice), lines }).await?;
    }
    Ok(())
}

/// Leaves VAT cash accounting (VAT Notice 731, 6.4): VAT still waiting on unpaid documents is accounted for on the
/// date given, the company moves to invoice accounting, and those documents' later payments leave their VAT alone.
pub async fn leave_cash_accounting(c: &mut PgConnection, ctx: &Ctx, date: NaiveDate) -> Result<String> {
    let scheme: String = sqlx::query_scalar("select vat_scheme from tenants where id = app_tenant()").fetch_one(&mut *c).await?;
    if scheme != "cash" {
        return rule("The company is not on cash accounting.");
    }
    let docs: Vec<Uuid> = sqlx::query_scalar(
        "select distinct l.invoice_id from invoice_tax_lines l join invoices i on i.id = l.invoice_id
         where l.held and l.source_line is null and l.kind = 'normal' and i.status = 'released' and not i.cash_vat_closed",
    )
    .fetch_all(&mut *c)
    .await?;
    for d in &docs {
        settle_cash_vat(c, ctx, *d, date, true).await?;
        sqlx::query("update invoices set cash_vat_closed = true where id = $1").bind(d).execute(&mut *c).await?;
    }
    sqlx::query("update tenants set vat_scheme = 'invoice' where id = app_tenant()").execute(&mut *c).await?;
    gl::audit(c, ctx, "tenants", Some(ctx.tenant_id), "left vat cash accounting", None, Some(&serde_json::json!({"date": date, "documents": docs.len()}))).await?;
    Ok(format!("Left cash accounting. VAT still waiting on {} documents is due on {date}.", docs.len()))
}

pub async fn void_payment(c: &mut PgConnection, ctx: &Ctx, id: Uuid, date: NaiveDate) -> Result<()> {
    let p: Pay = sqlx::query_as(PAY).bind(id).fetch_one(&mut *c).await?;
    if p.status != "released" {
        return rule("Only a released payment can be voided.");
    }
    if p.unapplied != p.amount {
        return rule("This payment is applied to documents. Use Undo applications first, which reopens them.");
    }
    if let Some(j) = p.journal_id {
        gl::reverse(c, ctx, j, date).await?;
    }
    clear_revaluation(c, ctx, &p.side, true, p.party_id, p.unapplied_base, id, false, date).await?;
    sqlx::query("update payments set status = 'void', unapplied = 0, unapplied_base = 0, version = version + 1 where id = $1").bind(id).execute(&mut *c).await?;
    Ok(())
}

/// In debit terms, how a change in a document's base carrying value moves its control account.
pub fn control_sign(side: &str, reduces_balance: bool) -> Decimal {
    if (side == "ar") != reduces_balance { Decimal::ONE } else { Decimal::NEGATIVE_ONE }
}

/// When a revalued document is voided, reversing its journal only undoes the original value. This clears the rest.
#[allow(clippy::too_many_arguments)]
async fn clear_revaluation(c: &mut PgConnection, ctx: &Ctx, side: &str, reduces: bool, party: Uuid, carried: Decimal, id: Uuid, is_invoice: bool, date: NaiveDate) -> Result<()> {
    let col = if is_invoice { "invoice_id" } else { "payment_id" };
    let adj: Decimal = sqlx::query_scalar(AssertSqlSafe(format!("select coalesce(sum(adjustment), 0)::numeric from fx_revaluation_lines where {col} = $1"))).bind(id).fetch_one(&mut *c).await?;
    if adj.is_zero() {
        return Ok(());
    }
    let _ = carried;
    let control = gl::default_account(c, control_role(side)).await?;
    let fx = gl::default_account(c, "fx").await?;
    let amt = -control_sign(side, reduces) * adj;
    gl::post(c, ctx, Journal { date, description: "Clear revaluation of voided document".into(), source: "fx_revaluations", source_id: Some(id), lines: vec![Line::new(control, amt).party(party), Line::new(fx, -amt)] }).await?;
    Ok(())
}

/// Settles part of a document with no money moving: a discount taken or a debt given up. It reaches the ledger like a payment does.
#[allow(clippy::too_many_arguments)]
pub async fn adjust(c: &mut PgConnection, ctx: &Ctx, invoice: Uuid, kind: &str, amount: Decimal, date: NaiveDate, account: Option<Uuid>, payment: Option<Uuid>) -> Result<()> {
    if amount <= Decimal::ZERO {
        return rule("The amount must be greater than zero.");
    }
    let inv: Inv = sqlx::query_as(INV).bind(invoice).fetch_one(&mut *c).await?;
    if inv.status != "released" || inv.doc_type != "invoice" {
        return rule(format!("{} is not an open, released invoice.", inv.number));
    }
    if amount > inv.open_balance {
        return rule(format!("{} has only {} left open.", inv.number, inv.open_balance.normalize()));
    }
    let base = carrying_base(inv.open_balance, inv.open_base, amount, ctx.base_dp);
    let control = gl::default_account(c, control_role(&inv.side)).await?;
    let other = match account {
        Some(a) => {
            gl::refuse_control(c, a).await?;
            a
        }
        None => {
            let role = match (kind, inv.side.as_str()) {
                ("discount", "ar") => "discount_allowed",
                ("discount", _) => "discount_received",
                ("retention", "ar") => "retention_receivable",
                ("retention", _) => "retention_payable",
                (_, "ar") => "bad_debts",
                _ => "discount_received",
            };
            gl::default_account(c, role).await?
        }
    };
    // Receivables fall with a credit to the control account; payables fall with a debit.
    let control_amt = if inv.side == "ar" { -base } else { base };
    let label = match kind {
        "discount" => "Settlement discount",
        "retention" => "Retention held",
        "cis" => "CIS deduction",
        "cis_suffered" => "CIS deducted by the customer",
        _ => "Written off",
    };
    let j = gl::post(c, ctx, Journal { date, description: format!("{label}: {}", inv.number), source: "invoice_adjustments", source_id: Some(invoice), lines: vec![Line::new(control, control_amt).party(inv.party_id).desc(inv.number.clone()), Line::new(other, -control_amt).desc(format!("{label}: {}", inv.number))] }).await?;
    sqlx::query("insert into invoice_adjustments (invoice_id, kind, date, amount, base, journal_id, payment_id) values ($1,$2,$3,$4,$5,$6,$7)").bind(invoice).bind(kind).bind(date).bind(amount).bind(base).bind(j).bind(payment).execute(&mut *c).await?;
    sqlx::query("update invoices set open_balance = open_balance - $2, open_base = open_base - $3, version = version + 1 where id = $1").bind(invoice).bind(amount).bind(base).execute(&mut *c).await?;
    sync_cash_vat(c, ctx, invoice, date).await?;
    Ok(())
}

/// Takes back a wrong or bounced settlement. The original stays on record with its opposite beside it, so reports for past dates do not move.
pub async fn undo_settlements(c: &mut PgConnection, ctx: &Ctx, on_payment: bool, id: Uuid, date: NaiveDate, only: Option<Uuid>) -> Result<String> {
    // Lock whichever we were given first, so two people undoing the same thing take turns.
    let filter = if on_payment {
        sqlx::query("select 1 from payments where id = $1 for update").bind(id).execute(&mut *c).await?;
        "payment_id = $1"
    } else {
        sqlx::query("select 1 from invoices where id = $1 for update").bind(id).execute(&mut *c).await?;
        "(invoice_id = $1 or credit_id = $1)"
    };
    let apps = sqlx::query(AssertSqlSafe(format!("select id, side, payment_id, credit_id, invoice_id, amount, base_source, base_target, fx_diff, journal_id from applications where {filter} and not reversed and reverses_id is null and ($2::uuid is null or invoice_id = $2 or payment_id = $2 or credit_id = $2) order by created_at desc"))).bind(id).bind(only).fetch_all(&mut *c).await?;
    for a in &apps {
        let (invoice, amount, bs, bt): (Uuid, Decimal, Decimal, Decimal) = (a.get("invoice_id"), a.get("amount"), a.get("base_source"), a.get("base_target"));
        let (payment, credit): (Option<Uuid>, Option<Uuid>) = (a.get("payment_id"), a.get("credit_id"));
        let mut journal = None;
        if let Some(j) = a.get::<Option<Uuid>, _>("journal_id") {
            journal = Some(gl::reverse(c, ctx, j, date).await?);
        }
        sqlx::query("insert into applications (side, payment_id, credit_id, invoice_id, date, amount, base_source, base_target, fx_diff, journal_id, reverses_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(a.get::<String, _>("side"))
            .bind(payment)
            .bind(credit)
            .bind(invoice)
            .bind(date)
            .bind(-amount)
            .bind(-bs)
            .bind(-bt)
            .bind(-a.get::<Decimal, _>("fx_diff"))
            .bind(journal)
            .bind(a.get::<Uuid, _>("id"))
            .execute(&mut *c)
            .await?;
        sqlx::query("update applications set reversed = true where id = $1").bind(a.get::<Uuid, _>("id")).execute(&mut *c).await?;
        sqlx::query("update invoices set open_balance = open_balance + $2, open_base = open_base + $3, version = version + 1 where id = $1").bind(invoice).bind(amount).bind(bt).execute(&mut *c).await?;
        if let Some(p) = payment {
            sqlx::query("update payments set unapplied = unapplied + $2, unapplied_base = unapplied_base + $3, version = version + 1 where id = $1").bind(p).bind(amount).bind(bs).execute(&mut *c).await?;
        }
        if let Some(cr) = credit {
            sqlx::query("update invoices set open_balance = open_balance + $2, open_base = open_base + $3, version = version + 1 where id = $1").bind(cr).bind(amount).bind(bs).execute(&mut *c).await?;
        }
    }
    // Discounts and write-offs on a document go with it; a payment takes back only the discounts it claimed.
    let filter = if on_payment { "payment_id = $1" } else { "invoice_id = $1" };
    let adjs = sqlx::query(AssertSqlSafe(format!("select id, invoice_id, kind, amount, base, journal_id, payment_id from invoice_adjustments where {filter} and not reversed and amount > 0 and kind <> 'retention' and ($2::uuid is null or invoice_id = $2 or payment_id = $2)"))).bind(id).bind(only).fetch_all(&mut *c).await?;
    for a in &adjs {
        reverse_adjustment(c, ctx, a, date).await?;
    }
    if apps.is_empty() && adjs.is_empty() {
        return rule("There is nothing to undo here.");
    }
    // Whatever these settlements had brought onto a VAT return comes back off it, on the date of the undoing.
    let touched: Vec<Uuid> = if on_payment {
        sqlx::query_scalar("select distinct invoice_id from applications where payment_id = $1").bind(id).fetch_all(&mut *c).await?
    } else {
        let mut ids: Vec<Uuid> = sqlx::query_scalar("select distinct invoice_id from applications where credit_id = $1 union select distinct credit_id from applications where invoice_id = $1 and credit_id is not null").bind(id).fetch_all(&mut *c).await?;
        ids.push(id);
        ids
    };
    for invoice in touched {
        sync_cash_vat(c, ctx, invoice, date).await?;
    }
    Ok(format!("Undid {} settlement{}.", apps.len() + adjs.len(), if apps.len() + adjs.len() == 1 { "" } else { "s" }))
}

async fn reverse_adjustment(c: &mut PgConnection, ctx: &Ctx, a: &sqlx::postgres::PgRow, date: NaiveDate) -> Result<()> {
    let (invoice, amount, base): (Uuid, Decimal, Decimal) = (a.get("invoice_id"), a.get("amount"), a.get("base"));
    let mut journal = None;
    if let Some(j) = a.get::<Option<Uuid>, _>("journal_id") {
        journal = Some(gl::reverse(c, ctx, j, date).await?);
    }
    sqlx::query("insert into invoice_adjustments (invoice_id, kind, date, amount, base, journal_id, payment_id, reversed) values ($1,$2,$3,$4,$5,$6,$7,true)")
        .bind(invoice)
        .bind(a.get::<String, _>("kind"))
        .bind(date)
        .bind(-amount)
        .bind(-base)
        .bind(journal)
        .bind(a.get::<Option<Uuid>, _>("payment_id"))
        .execute(&mut *c)
        .await?;
    sqlx::query("update invoice_adjustments set reversed = true where id = $1").bind(a.get::<Uuid, _>("id")).execute(&mut *c).await?;
    sqlx::query("update invoices set open_balance = open_balance + $2, open_base = open_base + $3, version = version + 1 where id = $1").bind(invoice).bind(amount).bind(base).execute(&mut *c).await?;
    Ok(())
}

pub enum Source {
    Payment(Uuid),
    Credit(Uuid),
}

/// Settles part of an invoice from a payment or credit note, and books any realised exchange difference.
pub async fn apply(c: &mut PgConnection, ctx: &Ctx, src: Source, invoice: Uuid, amount: Decimal, date: NaiveDate) -> Result<()> {
    if amount <= Decimal::ZERO {
        return rule("The amount to apply must be greater than zero.");
    }
    // Always lock in the same order, so two simultaneous applications cannot deadlock.
    let (src_id, inv_first) = match &src {
        Source::Payment(p) => (*p, false),
        Source::Credit(cr) => (*cr, *cr > invoice),
    };
    let (side, party, src_open, src_base, currency, number);
    let locked_first: Option<Inv> = if inv_first { Some(sqlx::query_as(INV).bind(invoice).fetch_one(&mut *c).await?) } else { None };
    match &src {
        Source::Payment(pid) => {
            let p: Pay = sqlx::query_as(PAY).bind(pid).fetch_one(&mut *c).await?;
            if p.status != "released" {
                return rule("Only a released payment can be applied.");
            }
            let cur: Option<String> = sqlx::query_scalar("select currency from payments where id = $1").bind(pid).fetch_one(&mut *c).await?;
            (side, party, src_open, src_base, currency, number) = (p.side, p.party_id, p.unapplied, p.unapplied_base, cur.unwrap_or_default(), p.number);
        }
        Source::Credit(cid) => {
            let cr: Inv = sqlx::query_as(INV).bind(cid).fetch_one(&mut *c).await?;
            if cr.status != "released" || cr.doc_type != "credit" {
                return rule("Only a released credit note can be applied.");
            }
            (side, party, src_open, src_base, currency, number) = (cr.side, cr.party_id, cr.open_balance, cr.open_base, cr.currency, cr.number);
        }
    }
    let inv: Inv = match locked_first {
        Some(i) => i,
        None => sqlx::query_as(INV).bind(invoice).fetch_one(&mut *c).await?,
    };
    if inv.status != "released" || inv.doc_type != "invoice" {
        return rule(format!("{} is not an open, released invoice.", inv.number));
    }
    if inv.side != side || inv.party_id != party {
        return rule(format!("{} belongs to a different customer or vendor.", inv.number));
    }
    if inv.currency != currency {
        return rule(format!("{} is in {}, but this is in {currency}.", inv.number, inv.currency));
    }
    if amount > inv.open_balance {
        return rule(format!("{} has only {} left open.", inv.number, inv.open_balance.normalize()));
    }
    if amount > src_open {
        return rule(format!("{number} has only {} left to apply.", src_open.normalize()));
    }
    let base_source = carrying_base(src_open, src_base, amount, ctx.base_dp);
    let base_target = carrying_base(inv.open_balance, inv.open_base, amount, ctx.base_dp);
    let fx = base_source - base_target;
    let mut journal = None;
    if !fx.is_zero() {
        let control = gl::default_account(c, control_role(&side)).await?;
        let fx_acct = gl::default_account(c, "fx").await?;
        // AR: settling for more base than carried is a gain. AP: paying more base than carried is a loss.
        let control_amt = if side == "ar" { fx } else { -fx };
        journal = gl::post(
            c,
            ctx,
            Journal {
                date,
                description: format!("Exchange difference: {number} to {}", inv.number),
                source: "applications",
                source_id: Some(invoice),
                lines: vec![Line::new(control, control_amt).party(party), Line::new(fx_acct, -control_amt).desc("Realised exchange difference")],
            },
        )
        .await?;
    }
    let (payment_id, credit_id) = match src {
        Source::Payment(p) => (Some(p), None),
        Source::Credit(cr) => (None, Some(cr)),
    };
    sqlx::query("insert into applications (side, payment_id, credit_id, invoice_id, date, amount, base_source, base_target, fx_diff, journal_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(&side)
        .bind(payment_id)
        .bind(credit_id)
        .bind(invoice)
        .bind(date)
        .bind(amount)
        .bind(base_source)
        .bind(base_target)
        .bind(fx)
        .bind(journal)
        .execute(&mut *c)
        .await?;
    sqlx::query("update invoices set open_balance = open_balance - $2, open_base = open_base - $3, version = version + 1 where id = $1").bind(invoice).bind(amount).bind(base_target).execute(&mut *c).await?;
    if payment_id.is_some() {
        sqlx::query("update payments set unapplied = unapplied - $2, unapplied_base = unapplied_base - $3, version = version + 1 where id = $1").bind(src_id).bind(amount).bind(base_source).execute(&mut *c).await?;
    } else {
        sqlx::query("update invoices set open_balance = open_balance - $2, open_base = open_base - $3, version = version + 1 where id = $1").bind(src_id).bind(amount).bind(base_source).execute(&mut *c).await?;
    }
    if matches!(src, Source::Payment(_)) {
        let settled: Decimal = sqlx::query_scalar("select total - open_balance from invoices where id = $1").bind(invoice).fetch_one(&mut *c).await?;
        check_cis_kept_up(c, ctx, invoice, settled).await?;
    }
    sync_cash_vat(c, ctx, invoice, date).await?;
    if let Source::Credit(credit) = src {
        sync_cash_vat(c, ctx, credit, date).await?;
    }
    Ok(())
}
