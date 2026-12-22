//! Bank statements: the common file formats, a push API for feeds, a pull adapter for open banking, and rules.
use crate::AppState;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::gl;
use axum::Json;
use axum::extract::{Path, State};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub struct BankLine {
    pub date: NaiveDate,
    pub amount: Decimal,
    pub description: String,
    pub external_id: Option<String>,
}

/// Works out the format from what is in the file.
pub fn parse(text: &str) -> std::result::Result<Vec<BankLine>, String> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with("OFXHEADER") || t.contains("<OFX>") || t.contains("<STMTTRN>") {
        parse_ofx(t)
    } else if t.contains("<BkToCstmrStmt") || t.contains(":camt.05") {
        parse_camt(t)
    } else if t.contains(":61:") && t.contains(":20:") {
        parse_mt940(t)
    } else {
        parse_csv(t)
    }
}

fn dated(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..8)?, "%Y%m%d").ok()
}

fn ofx_tag(block: &str, tag: &str) -> Option<String> {
    let start = block.find(&format!("<{tag}>"))? + tag.len() + 2;
    let rest = &block[start..];
    let end = rest.find(['<', '\r', '\n']).unwrap_or(rest.len());
    let v = rest[..end].trim();
    if v.is_empty() { None } else { Some(v.replace("&amp;", "&")) }
}

/// OFX, in both its older SGML form with no closing tags and its XML form.
pub fn parse_ofx(text: &str) -> std::result::Result<Vec<BankLine>, String> {
    let mut out = vec![];
    for (i, block) in text.split("<STMTTRN>").skip(1).enumerate() {
        let block = block.split("</STMTTRN>").next().unwrap_or(block);
        let row = i + 1;
        let date = ofx_tag(block, "DTPOSTED").and_then(|d| dated(&d)).ok_or(format!("Transaction {row}: no readable date."))?;
        let amount = ofx_tag(block, "TRNAMT").and_then(|a| Decimal::from_str(a.trim()).ok()).ok_or(format!("Transaction {row}: no readable amount."))?;
        let description = [ofx_tag(block, "NAME"), ofx_tag(block, "MEMO")].into_iter().flatten().collect::<Vec<_>>().join(" ");
        out.push(BankLine { date, amount, description, external_id: ofx_tag(block, "FITID") });
    }
    if out.is_empty() {
        return Err("This OFX file has no transactions in it.".into());
    }
    Ok(out)
}

fn xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = block.find(&format!("<{tag}"))?;
    let gt = block[open..].find('>')? + open + 1;
    let close = block[gt..].find(&format!("</{tag}>"))? + gt;
    let v = block[gt..close].trim();
    if v.is_empty() { None } else { Some(v.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")) }
}

/// ISO 20022 camt.053 end-of-day statements, which most European banks can produce.
pub fn parse_camt(text: &str) -> std::result::Result<Vec<BankLine>, String> {
    let mut out = vec![];
    for (i, block) in text.split("<Ntry>").skip(1).enumerate() {
        let block = block.split("</Ntry>").next().unwrap_or(block);
        let row = i + 1;
        let magnitude = xml_tag(block, "Amt").and_then(|a| Decimal::from_str(&a).ok()).ok_or(format!("Entry {row}: no readable amount."))?;
        let sign = match xml_tag(block, "CdtDbtInd").as_deref() {
            Some("CRDT") => Decimal::ONE,
            Some("DBIT") => Decimal::NEGATIVE_ONE,
            _ => return Err(format!("Entry {row}: not marked as credit or debit.")),
        };
        let booking = xml_tag(block, "BookgDt").ok_or(format!("Entry {row}: no booking date."))?;
        let d = xml_tag(&booking, "Dt").or_else(|| xml_tag(&booking, "DtTm")).ok_or(format!("Entry {row}: no booking date."))?;
        let date = NaiveDate::parse_from_str(d.get(..10).unwrap_or(&d), "%Y-%m-%d").map_err(|_| format!("Entry {row}: the date cannot be read."))?;
        let description = xml_tag(block, "Ustrd").or_else(|| xml_tag(block, "AddtlNtryInf")).unwrap_or_default();
        let external_id = xml_tag(block, "AcctSvcrRef").or_else(|| xml_tag(block, "NtryRef"));
        out.push(BankLine { date, amount: sign * magnitude, description, external_id });
    }
    if out.is_empty() {
        return Err("This camt file has no entries in it.".into());
    }
    Ok(out)
}

/// SWIFT MT940. A statement line is :61:, with :86: holding its description.
pub fn parse_mt940(text: &str) -> std::result::Result<Vec<BankLine>, String> {
    let mut out: Vec<BankLine> = vec![];
    let mut in_desc = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        if let Some(rest) = line.strip_prefix(":61:") {
            in_desc = false;
            let n = out.len() + 1;
            let date = NaiveDate::parse_from_str(rest.get(..6).ok_or(format!("Line {n}: too short."))?, "%y%m%d").map_err(|_| format!("Line {n}: the date cannot be read."))?;
            let mut r = &rest[6..];
            // An optional four-digit entry date follows the value date.
            if r.get(..4).is_some_and(|d| d.chars().all(|c| c.is_ascii_digit())) {
                r = &r[4..];
            }
            let (reversal, credit, skip) = if r.starts_with("RC") { (true, true, 2) } else if r.starts_with("RD") { (true, false, 2) } else if r.starts_with('C') { (false, true, 1) } else if r.starts_with('D') { (false, false, 1) } else { return Err(format!("Line {n}: not marked as credit or debit.")) };
            r = &r[skip..];
            // A funds code letter may sit before the amount.
            if r.starts_with(|c: char| c.is_ascii_alphabetic()) {
                r = &r[1..];
            }
            let end = r.find(|c: char| !c.is_ascii_digit() && c != ',').unwrap_or(r.len());
            let amount = Decimal::from_str(&r[..end].replace(',', ".")).map_err(|_| format!("Line {n}: the amount cannot be read."))?;
            let reference = r.split_once("//").map(|x| x.1.trim().to_string()).filter(|s| !s.is_empty());
            let positive = credit != reversal;
            out.push(BankLine { date, amount: if positive { amount } else { -amount }, description: String::new(), external_id: reference });
        } else if let Some(rest) = line.strip_prefix(":86:") {
            in_desc = true;
            if let Some(last) = out.last_mut() {
                last.description = rest.trim().to_string();
            }
        } else if line.starts_with(':') || line.starts_with('-') {
            in_desc = false;
        } else if in_desc && let Some(last) = out.last_mut() {
            last.description.push(' ');
            last.description.push_str(line.trim());
        }
    }
    if out.is_empty() {
        return Err("This MT940 file has no statement lines in it.".into());
    }
    Ok(out)
}

/// date, description, amount, with or without a heading row. Blank amounts and thousands separators are handled.
pub fn parse_csv(text: &str) -> std::result::Result<Vec<BankLine>, String> {
    let mut rd = csv::ReaderBuilder::new().has_headers(false).flexible(true).trim(csv::Trim::All).from_reader(text.as_bytes());
    let mut out = vec![];
    for (i, rec) in rd.records().enumerate() {
        let rec = rec.map_err(|e| format!("Row {}: {e}", i + 1))?;
        if rec.len() < 3 {
            return Err(format!("Row {}: expected date, description, amount.", i + 1));
        }
        let Ok(date) = NaiveDate::parse_from_str(&rec[0], "%Y-%m-%d").or_else(|_| NaiveDate::parse_from_str(&rec[0], "%d/%m/%Y")) else {
            if i == 0 {
                continue;
            }
            return Err(format!("Row {}: the date must be YYYY-MM-DD or DD/MM/YYYY.", i + 1));
        };
        let amount = Decimal::from_str(&rec[2].replace(',', "")).map_err(|_| format!("Row {}: the amount is not a number.", i + 1))?;
        out.push(BankLine { date, amount, description: rec[1].to_string(), external_id: None });
    }
    Ok(out)
}

/// Files without their own ids get one from what is in the line, counting repeats, so importing the same file twice adds nothing
/// while two genuinely identical payments on one day both stay.
pub fn fill_ids(lines: &mut [BankLine]) {
    let mut seen: HashMap<String, u32> = HashMap::new();
    for l in lines.iter_mut().filter(|l| l.external_id.is_none()) {
        let key = format!("{}|{}|{}", l.date, l.amount.normalize(), l.description);
        let n = seen.entry(key.clone()).or_insert(0);
        *n += 1;
        l.external_id = Some(hex::encode(Sha256::digest(format!("{key}|{n}").as_bytes())));
    }
}

/// Stores lines, skipping any already held. Returns how many were new.
pub async fn store(c: &mut PgConnection, bank: Uuid, mut lines: Vec<BankLine>) -> Result<(usize, usize)> {
    fill_ids(&mut lines);
    let total = lines.len();
    let mut new = 0;
    for l in &lines {
        let done = sqlx::query(
            "insert into bank_statement_lines (bank_account_id, date, description, amount, external_id) values ($1,$2,$3,$4,$5)
             on conflict (tenant_id, bank_account_id, external_id) where external_id is not null do nothing",
        )
        .bind(bank)
        .bind(l.date)
        .bind(&l.description)
        .bind(l.amount)
        .bind(&l.external_id)
        .execute(&mut *c)
        .await?;
        new += done.rows_affected() as usize;
    }
    Ok((new, total - new))
}

/// A statement file, in any supported format.
pub async fn import(c: &mut PgConnection, bank: Uuid, text: &str) -> Result<String> {
    sqlx::query("select 1 from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let lines = parse(text).map_err(AppError::Rule)?;
    let (new, skipped) = store(c, bank, lines).await?;
    Ok(if skipped > 0 { format!("Imported {new} statement lines. {skipped} were already here.") } else { format!("Imported {new} statement lines.") })
}

/// Lines nothing else explains can be booked by rule: text in the description picks the account.
pub async fn apply_rules(c: &mut PgConnection, ctx: &Ctx, bank: Uuid) -> Result<usize> {
    let rules = sqlx::query("select match_text, account_id, description, tax_code_id, project_id, cost_center_id from bank_rules where active order by length(match_text) desc").fetch_all(&mut *c).await?;
    if rules.is_empty() {
        return Ok(0);
    }
    let lines = sqlx::query("select id, date, amount, description from bank_statement_lines where bank_account_id = $1 and status = 'unmatched' order by date for update").bind(bank).fetch_all(&mut *c).await?;
    let gl_acct: Uuid = sqlx::query_scalar("select account_id from bank_accounts where id = $1").bind(bank).fetch_one(&mut *c).await?;
    let mut made = 0;
    for l in &lines {
        let text: Option<String> = l.get("description");
        let hay = text.clone().unwrap_or_default().to_lowercase();
        let Some(r) = rules.iter().find(|r| hay.contains(&r.get::<String, _>("match_text").to_lowercase())) else { continue };
        let amount: Decimal = l.get("amount");
        if amount.is_zero() {
            continue;
        }
        let number = gl::next_number(c, "cash_txn", "CASH-").await?;
        let desc = r.get::<Option<String>, _>("description").or(text).unwrap_or_else(|| "Bank rule".into());
        let id: Uuid = sqlx::query_scalar("insert into cash_txns (number, bank_account_id, date, direction, amount, account_id, description, tax_code_id, project_id, cost_center_id) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) returning id")
            .bind(number)
            .bind(bank)
            .bind(l.get::<NaiveDate, _>("date"))
            .bind(if amount > Decimal::ZERO { "in" } else { "out" })
            .bind(amount.abs())
            .bind(r.get::<Uuid, _>("account_id"))
            .bind(desc)
            .bind(r.get::<Option<Uuid>, _>("tax_code_id"))
            .bind(r.get::<Option<Uuid>, _>("project_id"))
            .bind(r.get::<Option<Uuid>, _>("cost_center_id"))
            .fetch_one(&mut *c)
            .await?;
        crate::actions::release_cash(c, ctx, id).await?;
        let line: Uuid = sqlx::query_scalar("select jl.id from cash_txns t join journal_lines jl on jl.journal_id = t.journal_id where t.id = $1 and jl.account_id = $2").bind(id).bind(gl_acct).fetch_one(&mut *c).await?;
        sqlx::query("update bank_statement_lines set status = 'matched', matched_line_id = $2, version = version + 1 where id = $1").bind(l.get::<Uuid, _>("id")).bind(line).execute(&mut *c).await?;
        made += 1;
    }
    Ok(made)
}

#[derive(Deserialize)]
pub struct FeedLine {
    pub id: Option<String>,
    pub date: NaiveDate,
    pub amount: Decimal,
    pub description: Option<String>,
}

#[derive(Deserialize)]
pub struct Feed {
    pub transactions: Vec<FeedLine>,
}

/// For any feed provider or script: push transactions in with an API token.
pub async fn push_feed(ctx: Ctx, State(st): State<AppState>, Path(bank): Path<Uuid>, Json(b): Json<Feed>) -> Result<Json<Value>> {
    ctx.need("cash.post")?;
    let mut tx = ctx.begin(&st).await?;
    sqlx::query("select 1 from bank_accounts where id = $1").bind(bank).fetch_one(&mut *tx).await?;
    let lines = b.transactions.into_iter().map(|t| BankLine { date: t.date, amount: t.amount, description: t.description.unwrap_or_default(), external_id: t.id }).collect();
    let (new, skipped) = store(&mut tx, bank, lines).await?;
    tx.commit().await?;
    Ok(Json(json!({"imported": new, "skipped": skipped})))
}

// ---------- open banking, through GoCardless Bank Account Data

fn gc_base(st: &AppState) -> &str {
    st.cfg.gocardless_api_base.as_deref().unwrap_or("https://bankaccountdata.gocardless.com/api/v2")
}

async fn gc_token(st: &AppState) -> Result<String> {
    let (Some(id), Some(key)) = (st.cfg.gocardless_secret_id.as_deref(), st.cfg.gocardless_secret_key.as_deref()) else {
        return rule("Bank feeds are not set up on this server. Statement files and the feed API still work.");
    };
    let res = crate::net::http().post(format!("{}/token/new/", gc_base(st))).json(&json!({"secret_id": id, "secret_key": key})).send().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    if !res.status().is_success() {
        return rule("The bank feed service refused this server's credentials.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    v["access"].as_str().map(str::to_string).ok_or_else(|| AppError::Rule("The bank feed service gave no token.".into()))
}

/// Starts linking a bank account. The person finishes at their own bank, through the link returned.
pub async fn connect_feed(ctx: &Ctx, st: &AppState, bank: Uuid, institution: &str) -> Result<String> {
    if institution.trim().is_empty() {
        return rule("Enter the bank's institution id.");
    }
    let Some(origin) = st.cfg.public_origin.clone() else { return rule("Bank feeds need PUBLIC_ORIGIN to be set on the server.") };
    let token = gc_token(st).await?;
    let res = crate::net::http()
        .post(format!("{}/requisitions/", gc_base(st)))
        .bearer_auth(&token)
        .json(&json!({"redirect": format!("{origin}/#/r/bank_accounts/{bank}"), "institution_id": institution.trim(), "reference": Uuid::new_v4().to_string()}))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    if !res.status().is_success() {
        return rule("The bank feed service did not accept that bank.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    let mut tx = ctx.begin(st).await?;
    sqlx::query("update bank_accounts set feed_requisition_id = $2, feed_account_id = null, version = version + 1 where id = $1").bind(bank).bind(v["id"].as_str()).execute(&mut *tx).await?;
    gl::audit(&mut tx, ctx, "bank_accounts", Some(bank), "connect feed", None, None).await?;
    tx.commit().await?;
    v["link"].as_str().map(str::to_string).ok_or_else(|| AppError::Rule("The bank feed service gave no link.".into()))
}

/// Fetches booked transactions. The network calls happen before any lock is taken.
pub async fn sync_feed(ctx: &Ctx, st: &AppState, bank: Uuid) -> Result<String> {
    let mut tx = ctx.begin(st).await?;
    let row = sqlx::query("select feed_requisition_id, feed_account_id from bank_accounts where id = $1").bind(bank).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let req: Option<String> = row.get("feed_requisition_id");
    let Some(req) = req else { return rule("Connect this account to its bank first.") };
    let token = gc_token(st).await?;
    let http = crate::net::http();
    let mut account: Option<String> = row.get("feed_account_id");
    if account.is_none() {
        let r: Value = http.get(format!("{}/requisitions/{req}/", gc_base(st))).bearer_auth(&token).send().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?.json().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
        account = r["accounts"][0].as_str().map(str::to_string);
    }
    let Some(account) = account else { return rule("This bank link is not finished yet. Complete it at your bank.") };
    let res = http.get(format!("{}/accounts/{account}/transactions/", gc_base(st))).bearer_auth(&token).send().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    if !res.status().is_success() {
        return rule("The bank did not return transactions. The link may need renewing.");
    }
    let v: Value = res.json().await.map_err(|e| anyhow::anyhow!("feed: {e}"))?;
    let mut lines = vec![];
    for t in v["transactions"]["booked"].as_array().into_iter().flatten() {
        let date = t["bookingDate"].as_str().and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok());
        let amount = t["transactionAmount"]["amount"].as_str().and_then(|s| Decimal::from_str(s).ok());
        let (Some(date), Some(amount)) = (date, amount) else { continue };
        let description = t["remittanceInformationUnstructured"].as_str().or(t["creditorName"].as_str()).or(t["debtorName"].as_str()).unwrap_or_default().to_string();
        lines.push(BankLine { date, amount, description, external_id: t["transactionId"].as_str().or(t["internalTransactionId"].as_str()).map(str::to_string) });
    }
    let mut tx = ctx.begin(st).await?;
    let (new, skipped) = store(&mut tx, bank, lines).await?;
    sqlx::query("update bank_accounts set feed_account_id = $2, feed_synced_at = now() where id = $1").bind(bank).bind(&account).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(format!("Fetched {new} new transactions. {skipped} were already here."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn dt(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn a_garbled_mt940_line_is_refused_and_does_not_crash() {
        for line in [":61:261103ab€D1,00", ":61:261103€€", ":61:26110€", ":61:261103"] {
            assert!(parse_mt940(line).is_err(), "{line}");
        }
    }

    #[test]
    fn reads_ofx_in_sgml_and_xml() {
        let sgml = "OFXHEADER:100\nDATA:OFXSGML\n\n<OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><BANKTRANLIST>\n<STMTTRN>\n<TRNTYPE>DEBIT\n<DTPOSTED>20261103120000[0:GMT]\n<TRNAMT>-42.50\n<FITID>A1\n<NAME>Acme &amp; Co\n<MEMO>Invoice 7\n<STMTTRN>\n<TRNTYPE>CREDIT\n<DTPOSTED>20261104\n<TRNAMT>100.00\n<FITID>A2\n<NAME>Client\n</BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";
        let r = parse(sgml).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], BankLine { date: dt(2026, 11, 3), amount: d("-42.50"), description: "Acme & Co Invoice 7".into(), external_id: Some("A1".into()) });
        assert_eq!(r[1].amount, d("100.00"));
        let xml = "<?xml version=\"1.0\"?><OFX><BANKTRANLIST><STMTTRN><DTPOSTED>20261101</DTPOSTED><TRNAMT>5.00</TRNAMT><FITID>X</FITID><NAME>Y</NAME></STMTTRN></BANKTRANLIST></OFX>";
        assert_eq!(parse(xml).unwrap()[0].external_id.as_deref(), Some("X"));
        assert!(parse_ofx("<OFX><STMTTRN><TRNAMT>1</STMTTRN>").is_err());
    }

    #[test]
    fn reads_camt_053() {
        let x = r#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt><Stmt>
          <Ntry><Amt Ccy="EUR">12.34</Amt><CdtDbtInd>DBIT</CdtDbtInd><BookgDt><Dt>2026-11-02</Dt></BookgDt><AcctSvcrRef>R1</AcctSvcrRef><NtryDtls><TxDtls><RmtInf><Ustrd>Card payment</Ustrd></RmtInf></TxDtls></NtryDtls></Ntry>
          <Ntry><Amt Ccy="EUR">500</Amt><CdtDbtInd>CRDT</CdtDbtInd><BookgDt><DtTm>2026-11-03T10:00:00</DtTm></BookgDt><AddtlNtryInf>Salary &amp; more</AddtlNtryInf></Ntry>
        </Stmt></BkToCstmrStmt></Document>"#;
        let r = parse(x).unwrap();
        assert_eq!(r[0], BankLine { date: dt(2026, 11, 2), amount: d("-12.34"), description: "Card payment".into(), external_id: Some("R1".into()) });
        assert_eq!(r[1].amount, d("500"));
        assert_eq!(r[1].description, "Salary & more");
        assert_eq!(r[1].date, dt(2026, 11, 3));
    }

    #[test]
    fn reads_mt940() {
        let t = ":20:STMT1\n:25:12345\n:28C:1/1\n:60F:C261101GBP1000,00\n:61:2611021102D42,50NTRFNONREF//REF1\n:86:Rent for\n November\n:61:261103C100,NTRFNONREF\n:86:Client\n:61:261104RD5,00NCHGX//REV\n:86:Reversed debit\n:62F:C261104GBP1062,50\n-";
        let r = parse(t).unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(r[0], BankLine { date: dt(2026, 11, 2), amount: d("-42.50"), description: "Rent for November".into(), external_id: Some("REF1".into()) });
        assert_eq!(r[1].amount, d("100"));
        assert_eq!(r[2].amount, d("5.00"), "a reversed debit is money coming back");
    }

    #[test]
    fn reads_csv_and_ids_survive_a_second_import() {
        let c = "date,description,amount\n03/11/2026,Coffee,\"-1,234.50\"\n2026-11-03,Coffee,-3\n2026-11-03,Coffee,-3\n";
        let mut r = parse(c).unwrap();
        assert_eq!(r[0].amount, d("-1234.50"));
        assert_eq!(r[0].date, dt(2026, 11, 3));
        fill_ids(&mut r);
        assert_ne!(r[1].external_id, r[2].external_id, "two identical payments are two payments");
        let mut again = parse(c).unwrap();
        fill_ids(&mut again);
        assert_eq!(r, again, "the same file gets the same ids");
        assert!(parse("2026-11-03,only two").is_err());
    }
}
