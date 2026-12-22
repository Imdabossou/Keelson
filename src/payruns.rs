//! Paying suppliers in a batch: choose what is due, take any early settlement discount, and produce the bank's file.
use crate::AppState;
use crate::actions;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{Result, rule};
use crate::gl;
use crate::rti::esc;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use uuid::Uuid;

/// Fills a new draft with everything due by a date, paid from a bank in the same currency. Vendors on hold are left out.
pub async fn propose(c: &mut PgConnection, ctx: &crate::ctx::Ctx, bank: Uuid, date: NaiveDate, through: NaiveDate) -> Result<String> {
    let currency: String = sqlx::query_scalar("select currency from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let bills = sqlx::query(
        "select i.id, i.party_id, i.open_balance, i.discount_date,
                i.discount_amount - coalesce((select sum(a.amount) from invoice_adjustments a where a.invoice_id = i.id and a.kind = 'discount'), 0) as discount_left from invoices i join business_accounts b on b.id = i.party_id
         where i.side = 'ap' and i.doc_type = 'invoice' and i.status = 'released' and i.open_balance > 0 and i.currency = $1 and not b.on_hold
           and (i.due_date <= $2 or (i.discount_date is not null and i.discount_date >= $3 and i.discount_date <= $2))
           and not exists (select 1 from payment_run_lines l join payment_runs r on r.id = l.run_id where l.invoice_id = i.id and r.status = 'draft')
         order by b.code, i.due_date",
    )
    .bind(&currency)
    .bind(through)
    .bind(date)
    .fetch_all(&mut *c)
    .await?;
    if bills.is_empty() {
        return Ok("Nothing is due to pay by that date.".to_string());
    }
    let number = gl::next_number(c, "payment_run", "RUN-").await?;
    let run: Uuid = sqlx::query_scalar("insert into payment_runs (number, bank_account_id, date) values ($1,$2,$3) returning id").bind(&number).bind(bank).bind(date).fetch_one(&mut *c).await?;
    let (mut total, mut paying) = (Decimal::ZERO, 0);
    for (i, b) in bills.iter().enumerate() {
        let open: Decimal = b.get("open_balance");
        let in_time = b.get::<Option<NaiveDate>, _>("discount_date").is_some_and(|d| date <= d);
        let discount = if in_time { b.get::<Decimal, _>("discount_left").clamp(Decimal::ZERO, open) } else { Decimal::ZERO };
        // A subcontractor is paid what is left after the deduction, which is made when the run is released.
        let amount = open - discount - crate::subledger::cis_left(c, ctx, b.get("id")).await?;
        if amount <= Decimal::ZERO {
            continue;
        }
        sqlx::query("insert into payment_run_lines (run_id, line_no, invoice_id, party_id, amount, discount) values ($1,$2,$3,$4,$5,$6)").bind(run).bind(i as i32 + 1).bind(b.get::<Uuid, _>("id")).bind(b.get::<Uuid, _>("party_id")).bind(amount).bind(discount).execute(&mut *c).await?;
        total += amount;
        paying += 1;
    }
    sqlx::query("update payment_runs set total = $2 where id = $1").bind(run).bind(total).execute(&mut *c).await?;
    Ok(format!("{number} proposes paying {} across {} bills.", total.normalize(), paying))
}

pub async fn recalc(c: &mut PgConnection, run: Uuid) -> Result<()> {
    sqlx::query("update payment_runs r set total = (select coalesce(sum(amount),0) from payment_run_lines where run_id = r.id) where id = $1").bind(run).execute(&mut *c).await?;
    Ok(())
}

/// One payment per vendor, covering all that vendor's bills in the run.
pub async fn release(c: &mut PgConnection, ctx: &Ctx, run: Uuid) -> Result<()> {
    let r = sqlx::query("select number, status, bank_account_id, date from payment_runs where id = $1 for update").bind(run).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "draft" {
        return rule("Only a draft run can be released.");
    }
    recalc(c, run).await?;
    crate::operations::refuse_unconfirmed(c, run).await?;
    let lines = sqlx::query("select id, invoice_id, party_id, amount, discount from payment_run_lines where run_id = $1 order by line_no").bind(run).fetch_all(&mut *c).await?;
    if lines.is_empty() {
        return rule("This run has nothing in it.");
    }
    let mut by_vendor: BTreeMap<Uuid, Vec<&sqlx::postgres::PgRow>> = BTreeMap::new();
    for l in &lines {
        by_vendor.entry(l.get("party_id")).or_default().push(l);
    }
    let res = crud::res("ap_payments")?;
    let number: String = r.get("number");
    for l in &lines {
        let bill: Uuid = l.get("invoice_id");
        if crate::subledger::cis_left(c, ctx, bill).await? > Decimal::ZERO {
            crate::subledger::deduct_cis(c, ctx, bill, Some(l.get("amount")), r.get("date")).await?;
        }
    }
    for (vendor, group) in by_vendor {
        let total: Decimal = group.iter().map(|l| l.get::<Decimal, _>("amount")).sum();
        let pay_lines: Vec<Value> = group.iter().map(|l| json!({"invoice_id": l.get::<Uuid, _>("invoice_id"), "amount": l.get::<Decimal, _>("amount").to_string(), "discount": l.get::<Decimal, _>("discount").to_string()})).collect();
        let Value::Object(body) = json!({"party_id": vendor, "bank_account_id": r.get::<Uuid, _>("bank_account_id"), "date": r.get::<NaiveDate, _>("date"), "amount": total.to_string(), "reference": number, "lines": pay_lines}) else { unreachable!("built above") };
        let pid = crud::create_record(c, ctx, res, body).await?;
        Box::pin(actions::dispatch(c, ctx, res, pid, "release", &Value::Null)).await?;
        for l in group {
            sqlx::query("update payment_run_lines set payment_id = $2 where id = $1").bind(l.get::<Uuid, _>("id")).bind(pid).execute(&mut *c).await?;
        }
    }
    sqlx::query("update payment_runs set status = 'released', version = version + 1 where id = $1").bind(run).execute(&mut *c).await?;
    Ok(())
}

struct Payee {
    name: String,
    sort_code: Option<String>,
    account: Option<String>,
    iban: Option<String>,
    bic: Option<String>,
    amount: Decimal,
    reference: String,
}

async fn payees(c: &mut PgConnection, run: Uuid) -> Result<(sqlx::postgres::PgRow, Vec<Payee>)> {
    let r = sqlx::query("select r.number, r.status, r.date, r.total, b.name as bank_name, b.iban as bank_iban, b.currency, (select name from tenants where id = app_tenant()) as company from payment_runs r join bank_accounts b on b.id = r.bank_account_id where r.id = $1").bind(run).fetch_one(&mut *c).await?;
    if r.get::<String, _>("status") != "released" {
        return rule("Release the run before producing the bank file.");
    }
    // Details can change between release and the file, so this is checked again here.
    crate::operations::refuse_unconfirmed(c, run).await?;
    let rows = sqlx::query(
        "select b.name, b.sort_code, b.account_number, b.iban, b.bic, sum(l.amount) as amount, string_agg(coalesce(i.reference, i.number), ' ') as reference
         from payment_run_lines l join business_accounts b on b.id = l.party_id join invoices i on i.id = l.invoice_id
         where l.run_id = $1 group by b.name, b.sort_code, b.account_number, b.iban, b.bic order by b.name",
    )
    .bind(run)
    .fetch_all(&mut *c)
    .await?;
    let list = rows.iter().map(|x| Payee { name: x.get("name"), sort_code: x.get("sort_code"), account: x.get("account_number"), iban: x.get("iban"), bic: x.get("bic"), amount: x.get("amount"), reference: x.get("reference") }).collect();
    Ok((r, list))
}

fn download(name: String, kind: &str, body: String) -> Response {
    ([(header::CONTENT_TYPE, kind.to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], body).into_response()
}

/// Sort code, account, name, amount, reference, in the plain form most UK banking portals import.
pub async fn bacs_csv(ctx: Ctx, State(st): State<AppState>, Path(run): Path<Uuid>) -> Result<Response> {
    ctx.need("ap.read")?;
    let mut tx = ctx.begin(&st).await?;
    let (r, list) = payees(&mut tx, run).await?;
    tx.commit().await?;
    let missing: Vec<&str> = list.iter().filter(|p| p.sort_code.is_none() || p.account.is_none()).map(|p| p.name.as_str()).collect();
    if !missing.is_empty() {
        return rule(format!("Add a sort code and account number for: {}.", missing.join(", ")));
    }
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(["Sort code", "Account number", "Name", "Amount", "Reference"]).map_err(anyhow::Error::from)?;
    for p in &list {
        // Bank references are short and plain.
        let reference: String = p.reference.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-').take(18).collect();
        let name = crate::crud::csv_safe(&p.name);
        w.write_record([p.sort_code.as_deref().unwrap_or(""), p.account.as_deref().unwrap_or(""), &name, &format!("{:.2}", p.amount), &reference]).map_err(anyhow::Error::from)?;
    }
    let body = String::from_utf8(w.into_inner().map_err(|e| anyhow::anyhow!("csv: {e}"))?).map_err(|e| anyhow::anyhow!("csv: {e}"))?;
    Ok(download(format!("{}.csv", r.get::<String, _>("number")), "text/csv; charset=utf-8", body))
}

/// An ISO 20022 credit transfer (pain.001.001.03), which banks across Europe accept.
pub async fn sepa_xml(ctx: Ctx, State(st): State<AppState>, Path(run): Path<Uuid>) -> Result<Response> {
    ctx.need("ap.read")?;
    let mut tx = ctx.begin(&st).await?;
    let (r, list) = payees(&mut tx, run).await?;
    tx.commit().await?;
    let iban: Option<String> = r.get("bank_iban");
    let Some(iban) = iban.filter(|s| !s.trim().is_empty()) else { return rule("Add the account number (IBAN) to this bank account first.") };
    let missing: Vec<&str> = list.iter().filter(|p| p.iban.is_none()).map(|p| p.name.as_str()).collect();
    if !missing.is_empty() {
        return rule(format!("Add an IBAN for: {}.", missing.join(", ")));
    }
    let number: String = r.get("number");
    let date: NaiveDate = r.get("date");
    let currency: String = r.get("currency");
    let company: String = r.get("company");
    let total: Decimal = list.iter().map(|p| p.amount).sum();
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:pain.001.001.03\"><CstmrCdtTrfInitn>\n");
    writeln!(x, "<GrpHdr><MsgId>{0}</MsgId><CreDtTm>{1}</CreDtTm><NbOfTxs>{2}</NbOfTxs><CtrlSum>{3:.2}</CtrlSum><InitgPty><Nm>{4}</Nm></InitgPty></GrpHdr>", esc(&number), chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S"), list.len(), total, esc(&company)).ok();
    writeln!(x, "<PmtInf><PmtInfId>{0}</PmtInfId><PmtMtd>TRF</PmtMtd><NbOfTxs>{1}</NbOfTxs><CtrlSum>{2:.2}</CtrlSum><ReqdExctnDt>{date}</ReqdExctnDt><Dbtr><Nm>{3}</Nm></Dbtr><DbtrAcct><Id><IBAN>{4}</IBAN></Id></DbtrAcct><DbtrAgt><FinInstnId><Othr><Id>NOTPROVIDED</Id></Othr></FinInstnId></DbtrAgt>", esc(&number), list.len(), total, esc(&company), esc(&iban.replace(' ', ""))).ok();
    for (i, p) in list.iter().enumerate() {
        let agent = match &p.bic {
            Some(b) if !b.is_empty() => format!("<CdtrAgt><FinInstnId><BIC>{}</BIC></FinInstnId></CdtrAgt>", esc(b)),
            _ => String::new(),
        };
        let reference: String = p.reference.chars().take(140).collect();
        writeln!(x, "<CdtTrfTxInf><PmtId><EndToEndId>{}-{}</EndToEndId></PmtId><Amt><InstdAmt Ccy=\"{}\">{:.2}</InstdAmt></Amt>{agent}<Cdtr><Nm>{}</Nm></Cdtr><CdtrAcct><Id><IBAN>{}</IBAN></Id></CdtrAcct><RmtInf><Ustrd>{}</Ustrd></RmtInf></CdtTrfTxInf>", esc(&number), i + 1, esc(&currency), p.amount, esc(&p.name), esc(&p.iban.clone().unwrap_or_default().replace(' ', "")), esc(&reference)).ok();
    }
    x.push_str("</PmtInf></CstmrCdtTrfInitn></Document>\n");
    Ok(download(format!("{number}.xml"), "application/xml; charset=utf-8", x))
}
