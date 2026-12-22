//! Reads a bill from a photo, scan or PDF and suggests what to fill in. Text PDFs are read directly; photos and scans go
//! through Tesseract on the server, so nothing leaves it. Reading is a starting point only: every value is shown as read,
//! for a person to check against the document before anything is saved, and nothing is ever saved by the reader itself.
use crate::AppState;
use crate::crud;
use crate::ctx::Ctx;
use crate::error::{AppError, Result, rule};
use crate::statement_read::{Statement, parse_statement};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use chrono::NaiveDate;
use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::Row;
use std::str::FromStr;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

const MAX_FILE: usize = 5 * 1024 * 1024;
/// Reading a page is heavy, so only a couple run at once, whoever asks.
static READERS: LazyLock<tokio::sync::Semaphore> = LazyLock::new(|| tokio::sync::Semaphore::new(2));

/// What was found on the document. Anything not found stays empty rather than guessed.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub number: Option<String>,
    pub date: Option<NaiveDate>,
    pub due_date: Option<NaiveDate>,
    pub terms_days: Option<i64>,
    pub net: Option<Decimal>,
    pub tax: Option<Decimal>,
    pub total: Option<Decimal>,
    pub rate: Option<Decimal>,
    pub currency: Option<String>,
    pub tax_numbers: Vec<String>,
    pub emails: Vec<String>,
}

static AMOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:£|€|\$|GBP|EUR|USD)?\s?(-?\d{1,3}(?:,\d{3})+\.\d{2}|-?\d+\.\d{2})\b").unwrap());
static RATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2}(?:\.\d{1,2})?)\s?%").unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:invoice|inv|bill|receipt|document|credit note)\s*(?:no\.?|number|num|#|ref(?:erence)?|id)?\s*[:#.\-]?\s*([A-Z0-9][A-Z0-9\-/]{1,30})").unwrap()
});
static NUMERIC_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d{1,2})[/.\-](\d{1,2})[/.\-](\d{4}|\d{2})\b").unwrap());
static ISO_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})\b").unwrap());
static WORD_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?\s*(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?,?\s+(\d{4})\b|\b(\d{1,2})-(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*-(\d{4}|\d{2})\b").unwrap());
static WORD_DATE_US: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})\b").unwrap());
static TERMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:net|within|terms:?)\s*(\d{1,3})\s*days\b|\b(\d{1,3})\s*days\b").unwrap());
static VAT_NO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(GB\s?\d{3}\s?\d{4}\s?\d{2}(?:\s?\d{3})?|[A-Z]{2}\s?[0-9A-Z]{8,12})\b").unwrap());
static EMAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b[A-Z0-9._%+\-]+@([A-Z0-9.\-]+\.[A-Z]{2,})\b").unwrap());

fn month(m: &str) -> Option<u32> {
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|x| m.to_ascii_lowercase().starts_with(x)).map(|i| i as u32 + 1)
}

/// Dates on a line, in the order they appear. Numbers are read the UK way round: day, then month.
pub(crate) fn dates_in(line: &str) -> Vec<NaiveDate> {
    let mut out: Vec<(usize, NaiveDate)> = vec![];
    for c in ISO_DATE.captures_iter(line) {
        if let Some(d) = NaiveDate::from_ymd_opt(c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0)) {
            out.push((c.get(0).map_or(0, |m| m.start()), d));
        }
    }
    for c in NUMERIC_DATE.captures_iter(line) {
        let y: i32 = c[3].parse().unwrap_or(0);
        let y = if y < 100 { 2000 + y } else { y };
        if let Some(d) = NaiveDate::from_ymd_opt(y, c[2].parse().unwrap_or(0), c[1].parse().unwrap_or(0)) {
            out.push((c.get(0).map_or(0, |m| m.start()), d));
        }
    }
    for c in WORD_DATE.captures_iter(line) {
        // Either "3 Nov 2026" or "03-Nov-26".
        let (day, mon, year) = if c.get(1).is_some() { (&c[1], &c[2], &c[3]) } else { (&c[4], &c[5], &c[6]) };
        let y: i32 = year.parse().unwrap_or(0);
        if let (Some(m), Ok(day)) = (month(mon), day.parse())
            && let Some(d) = NaiveDate::from_ymd_opt(if y < 100 { 2000 + y } else { y }, m, day)
        {
            out.push((c.get(0).map_or(0, |m| m.start()), d));
        }
    }
    for c in WORD_DATE_US.captures_iter(line) {
        if let (Some(m), Ok(day), Ok(y)) = (month(&c[1]), c[2].parse(), c[3].parse())
            && let Some(d) = NaiveDate::from_ymd_opt(y, m, day)
        {
            out.push((c.get(0).map_or(0, |m| m.start()), d));
        }
    }
    out.sort_by_key(|(at, _)| *at);
    out.into_iter().map(|(_, d)| d).filter(|d| (2000..2100).contains(&chrono::Datelike::year(d))).collect()
}

/// A hundred million million: no bill comes to this much, so a longer run of digits is something else.
pub(crate) const TOO_BIG: Decimal = Decimal::from_parts(276_447_232, 23_283, 0, false, 0);

/// A photo's decimal point is often read as a comma: 41,50 for 41.50. Thousands come in threes, so two figures after the
/// last comma can only be pence.
fn points(text: &str) -> String {
    static PENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(^|[\s£€$(\-])(\d{1,3}(?:,\d{3})+|\d+),(\d{2})\b([^,.\d]|$)").unwrap());
    PENCE.replace_all(text, "$1$2.$3$4").into_owned()
}

fn amounts_in(line: &str) -> Vec<Decimal> {
    AMOUNT.captures_iter(line).filter_map(|c| Decimal::from_str(&c[1].replace(',', "")).ok()).filter(|v| v.abs() < TOO_BIG).collect()
}

fn has_any(line: &str, words: &[&str]) -> bool {
    words.iter().any(|w| line.contains(w))
}

/// The amount a label is about: the last one on its line, or the first on the line below when the layout put it there.
fn amount_for(lines: &[String], i: usize) -> Option<Decimal> {
    amounts_in(&lines[i]).last().copied().or_else(|| lines.get(i + 1).and_then(|n| amounts_in(n).first().copied()))
}

fn date_for(lines: &[String], i: usize) -> Option<NaiveDate> {
    dates_in(&lines[i]).first().copied().or_else(|| lines.get(i + 1).and_then(|n| dates_in(n).first().copied()))
}

/// Letters and digits only, in capitals, so "CN-0031" and "cn 0031" are the same number.
fn bare(number: &str) -> String {
    number.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

/// Looks up the rows a statement could not name in the vendor's own documents: a credit note of theirs is a line,
/// a payment made to them is a payment, and anything else stays as a line for a person to decide.
async fn settle_unsure(c: &mut sqlx::PgConnection, s: &mut Statement, vendor: Option<Uuid>) -> Result<(usize, usize, usize)> {
    if s.unsure.is_empty() {
        return Ok((0, 0, 0));
    }
    let (mut credits, mut payments): (Vec<String>, Vec<String>) = (vec![], vec![]);
    if let Some(v) = vendor {
        let rows: Vec<(Option<String>, String)> = sqlx::query_as("select reference, number from invoices where side = 'ap' and doc_type = 'credit' and party_id = $1 and status <> 'void'").bind(v).fetch_all(&mut *c).await?;
        credits = rows.iter().flat_map(|(r, n)| [r.as_deref().map(bare), Some(bare(n))]).flatten().filter(|x| !x.is_empty()).collect();
        let rows: Vec<(Option<String>, String)> = sqlx::query_as("select reference, number from payments where side = 'ap' and party_id = $1 and status <> 'void'").bind(v).fetch_all(&mut *c).await?;
        payments = rows.iter().flat_map(|(r, n)| [r.as_deref().map(bare), Some(bare(n))]).flatten().filter(|x| !x.is_empty()).collect();
    }
    Ok(s.settle(|n| credits.contains(&bare(n)), |n| payments.contains(&bare(n))))
}

fn statement_answer(s: &Statement, settled: (usize, usize, usize), vendor: Option<(Uuid, String, Option<String>, &'static str)>, ocr: bool, text: &str) -> Value {
    let mut header = serde_json::Map::new();
    let mut found: Vec<Value> = vec![];
    let mut note = |field: &str, label: &str, shown: String| found.push(json!({"field": field, "label": label, "value": shown}));
    if settled.2 > 0 {
        note("unsure", "Credit column, nothing saying what", format!("{}. Kept as lines, as credits, because their numbers match none of this vendor's credit notes or payments on file. Delete any that are payments", settled.2));
    }
    if let Some((id, name, _, how)) = &vendor {
        header.insert("party_id".into(), json!(id));
        header.insert("party_id__label".into(), json!(name));
        note("party_id", "Vendor", format!("{name}, matched by {how}"));
    }
    if let Some(d) = s.date {
        header.insert("date".into(), json!(d));
        note("date", "Statement date", d.format("%-d %b %Y").to_string());
    }
    if let Some(b) = s.balance {
        header.insert("closing_balance".into(), json!(b.to_string()));
        note("closing_balance", "Balance the statement shows", b.to_string());
    }
    let total: Decimal = s.lines.iter().map(|l| l.2).sum();
    if !s.lines.is_empty() {
        note("lines", "Invoices and credits listed", format!("{}, adding up to {total}", s.lines.len()));
    }
    let blank = s.lines.iter().filter(|l| l.0.is_empty()).count();
    if blank > 0 {
        note("blank", "Rows with no invoice number", format!("{blank}. The number is left blank on those lines: fill it in from the document"));
    }
    if let Some(b) = s.brought_forward {
        note("brought_forward", "Balance brought forward", format!("{b}, not itemised on the statement, so not in the lines"));
    }
    if s.payments > 0 {
        note("payments", "Payments listed", format!("{}, coming to {}, left out: the lines are what was invoiced and credited", s.payments, s.paid.abs()));
    }
    if s.running {
        note("running", "Kind of statement", "Everything in a period, not only what is still open. Invoices it shows as paid will check as paid; the balance is the thing to compare.".to_string());
    }
    // The reader's own check: what it read should come to the balance the statement prints.
    match s.adds_up() {
        Some(true) => note("adds_up", "Adds up", format!("What was read comes to the statement's balance of {}", s.balance.unwrap_or_default())),
        Some(false) => note("adds_up", "Does not add up", format!("What was read comes to {}, and the statement's balance is {}. A row has probably been missed or misread: check each line.", s.read_total(), s.balance.unwrap_or_default())),
        None => {}
    }
    let missing: Vec<&str> = [("Vendor", vendor.is_none()), ("Statement date", s.date.is_none()), ("The invoices it lists", s.lines.is_empty())].iter().filter(|(_, m)| *m).map(|(l, _)| *l).collect();
    json!({
        "fields": header,
        "lines": s.lines.iter().map(|(r, d, a)| json!({"reference": r, "date": d, "amount": a.to_string()})).collect::<Vec<_>>(),
        "found": found,
        "missing": missing,
        "total": null,
        "tax": null,
        "adds_up": s.adds_up(),
        "ocr": ocr,
        "text": text.chars().take(20000).collect::<String>(),
    })
}

/// Finds what a bill usually says, from its text. Kept apart from reading the file so it can be checked on its own.
pub fn parse(text: &str) -> Found {
    let lines: Vec<String> = text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    let low: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let mut f = Found::default();

    // The number: the first label that looks like one, holding at least one digit, and not the date or a VAT number.
    for l in &lines {
        for c in NUMBER.captures_iter(l) {
            let v = c[1].trim_end_matches(['.', ':', '-', '/']).to_string();
            let label = c.get(0).map_or("", |m| m.as_str()).to_lowercase();
            if v.chars().any(|ch| ch.is_ascii_digit()) && dates_in(&v).is_empty() && !label.contains("date") && !label.contains("vat") && f.number.is_none() {
                f.number = Some(v);
            }
        }
    }

    let mut all_dates = vec![];
    // Totals, from the most telling label to the least, so "amount due" wins over a plain "total".
    let mut totals: Vec<(u8, Decimal)> = vec![];
    for (i, l) in low.iter().enumerate() {
        let tax_id_line = has_any(l, &["vat no", "vat reg", "vat number", "tax number", "registration", "reg no", "company no"]);
        // OCR sometimes drops the space between words, so labels are matched with spaces ignored too.
        let tight = l.replace(' ', "");
        if has_any(&tight, &["duedate", "paymentdue", "payby", "dueby", "dueon", "datedue"]) {
            f.due_date = f.due_date.or(date_for(&lines, i));
        } else if has_any(&tight, &["invoicedate", "dateofissue", "issuedate", "taxpoint", "issued", "date:", "dated", "receiptdate"]) || l.starts_with("date") {
            f.date = f.date.or(date_for(&lines, i));
        }
        all_dates.extend(dates_in(&lines[i]));
        if f.terms_days.is_none() && has_any(l, &["terms", "days"]) && !has_any(l, &["working days"]) && let Some(c) = TERMS.captures(&lines[i]) {
            f.terms_days = c.get(1).or(c.get(2)).and_then(|m| m.as_str().parse().ok()).filter(|d| (1..=180).contains(d));
        }
        if tax_id_line {
            continue;
        }
        let net_label = has_any(l, &["subtotal", "sub total", "sub-total", "net total", "total net", "net amount", "total excl", "total ex vat", "excluding vat", "amount before"]);
        let tax_label = !net_label && has_any(l, &["vat", "tax"]) && !has_any(l, &["incl", "including", "total inc"]);
        if net_label || (l.starts_with("net") && !l.starts_with("net 30")) {
            f.net = f.net.or(amount_for(&lines, i));
        } else if tax_label && !l.contains("total due") && !l.contains("amount due") {
            if let Some(a) = amount_for(&lines, i) {
                f.tax = f.tax.or(Some(a));
            }
            if let Some(c) = RATE.captures(&lines[i]) {
                f.rate = f.rate.or(Decimal::from_str(&c[1]).ok());
            }
        } else {
            let rank = if has_any(l, &["amount due", "balance due", "total due", "amount payable", "to pay", "grand total", "total payable", "please pay"]) {
                3
            } else if has_any(l, &["total inc", "total including", "invoice total", "total amount", "total gbp", "total £"]) {
                2
            } else if l.contains("total") {
                1
            } else {
                0
            };
            if rank > 0 && let Some(a) = amount_for(&lines, i) {
                totals.push((rank, a));
            }
        }
    }
    totals.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    f.total = totals.first().map(|t| t.1);
    if f.date.is_none() {
        f.date = all_dates.iter().min().copied();
    }
    if f.due_date.is_some_and(|due| f.date.is_some_and(|d| due < d)) {
        f.due_date = None;
    }

    // The three figures should add up. Whatever is missing is worked out from the other two, and nothing is made up.
    match (f.net, f.tax, f.total) {
        (Some(n), Some(t), None) => f.total = Some(n + t),
        (Some(n), None, Some(t)) if t >= n => f.tax = Some(t - n),
        (None, Some(x), Some(t)) if t >= x => f.net = Some(t - x),
        // A tax figure that doesn't fit was probably something else on a tax line, like a rate or a number.
        (Some(n), Some(x), Some(t)) if n + x != t && t >= n => f.tax = Some(t - n),
        _ => {}
    }
    if f.rate.is_none() && let (Some(n), Some(x)) = (f.net, f.tax) && n > Decimal::ZERO {
        f.rate = Some((x * Decimal::from(100) / n).round_dp(1));
    }

    let all = text.to_uppercase();
    f.currency = if all.contains('€') || all.contains(" EUR") {
        Some("EUR".into())
    } else if all.contains('$') || all.contains(" USD") {
        Some("USD".into())
    } else if all.contains('£') || all.contains("GBP") {
        Some("GBP".into())
    } else {
        None
    };
    for c in VAT_NO.captures_iter(text) {
        let v: String = c[1].chars().filter(|ch| ch.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
        if v.chars().filter(char::is_ascii_digit).count() >= 8 && !f.tax_numbers.contains(&v) {
            f.tax_numbers.push(v);
        }
    }
    for c in EMAIL.captures_iter(text) {
        let e = c[0].to_lowercase();
        if !f.emails.contains(&e) {
            f.emails.push(e);
        }
    }
    f
}

/// Most a reader may use. A small file can describe an enormous picture, and decoding it would take the server's memory
/// with it; with this, that reader alone fails.
const READER_MEMORY: libc::rlim_t = 2 * 1024 * 1024 * 1024;

async fn run(cmd: &str, args: &[&str], dir: &std::path::Path) -> Result<Vec<u8>> {
    let mut command = tokio::process::Command::new(cmd);
    command.args(args).current_dir(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    // SAFETY: between fork and exec only setrlimit runs, which is async-signal-safe, and nothing is allocated.
    unsafe {
        command.pre_exec(|| {
            let cap = libc::rlimit { rlim_cur: READER_MEMORY, rlim_max: READER_MEMORY };
            if libc::setrlimit(libc::RLIMIT_AS, &cap) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::Rule("Reading documents needs Tesseract and Poppler installed on this server.".into())
            } else {
                AppError::Internal(e.into())
            }
        })?;
    match tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(out.stdout),
        Ok(Err(e)) => Err(AppError::Internal(e.into())),
        Err(_) => rule("That document took too long to read. Try a smaller or clearer copy."),
    }
}

fn kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [b'%', b'P', b'D', b'F', ..] => Some("pdf"),
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => Some("tif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [b'B', b'M', ..] => Some("bmp"),
        _ => None,
    }
}

/// The document's text. A PDF with text in it is read as it is; a scan or a photo is read by OCR, up to its first two pages.
pub async fn text_of(bytes: &[u8], table: bool) -> Result<(String, bool)> {
    // A table is read with its spacing kept, so each figure stays under its heading, and further into the document.
    let ocr: &[&str] = if table { &["-l", "eng", "--psm", "6", "-c", "preserve_interword_spaces=1"] } else { &["-l", "eng", "--psm", "4"] };
    let (pages, scans) = ("10", "4");
    let Some(ext) = kind(bytes) else { return rule("That isn't a PDF or a picture the reader knows. Use a PDF, JPEG, PNG, TIFF or WebP.") };
    let _turn = READERS.acquire().await.map_err(|e| AppError::Internal(e.into()))?;
    let dir = std::env::temp_dir().join(format!("keelson-read-{}", Uuid::new_v4()));
    tokio::fs::create_dir(&dir).await.map_err(|e| AppError::Internal(e.into()))?;
    let out = async {
        let file = format!("in.{ext}");
        tokio::fs::write(dir.join(&file), bytes).await.map_err(|e| AppError::Internal(e.into()))?;
        if ext == "pdf" {
            let text = String::from_utf8_lossy(&run("pdftotext", &["-layout", "-l", pages, &file, "-"], &dir).await?).into_owned();
            if text.chars().filter(|c| c.is_alphanumeric()).count() >= 40 {
                return Ok((text, false));
            }
            // 300 dots an inch for a sheet of A4, whatever size the PDF says its page is.
            run("pdftoppm", &["-scale-to", "3508", "-l", scans, "-png", &file, "page"], &dir).await?;
            let mut pages = vec![];
            let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| AppError::Internal(e.into()))?;
            while let Some(e) = rd.next_entry().await.map_err(|e| AppError::Internal(e.into()))? {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("page") && n.ends_with(".png") {
                    pages.push(n);
                }
            }
            pages.sort();
            let mut text = String::new();
            for p in pages {
                text.push_str(&points(&String::from_utf8_lossy(&run("tesseract", &[&[p.as_str(), "stdout"], ocr].concat(), &dir).await?)));
                text.push('\n');
            }
            return Ok((text, true));
        }
        Ok((points(&String::from_utf8_lossy(&run("tesseract", &[&[file.as_str(), "stdout"], ocr].concat(), &dir).await?)), true))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    out
}

/// Who a document is from: their VAT number is the surest sign, then their email's domain, then their name in the text.
/// Gives the vendor's id, name, currency and how they were matched.
async fn who_from(tx: &mut sqlx::PgConnection, f: &Found, text: &str) -> Result<Option<(Uuid, String, Option<String>, &'static str)>> {
    let vendors = sqlx::query("select id, name, code, tax_number, email, currency from business_accounts where is_vendor and active").fetch_all(&mut *tx).await?;
    let squash = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
    let whole = text.to_lowercase();
    let public_mail = ["gmail.com", "outlook.com", "hotmail.com", "yahoo.com", "icloud.com", "live.com", "btinternet.com", "aol.com"];
    let mut vendor: Option<(Uuid, String, Option<String>, &'static str)> = None;
    for v in &vendors {
        if let Some(t) = v.get::<Option<String>, _>("tax_number").map(|t| squash(&t)).filter(|t| t.len() >= 6)
            && f.tax_numbers.iter().any(|n| n.ends_with(&t) || t.ends_with(n.as_str()))
        {
            vendor = Some((v.get("id"), v.get("name"), v.get("currency"), "their VAT number"));
            break;
        }
    }
    if vendor.is_none() {
        let domains: Vec<&str> = f.emails.iter().filter_map(|e| e.split('@').nth(1)).filter(|d| !public_mail.contains(d)).collect();
        vendor = vendors.iter().find(|v| v.get::<Option<String>, _>("email").and_then(|e| e.split('@').nth(1).map(str::to_lowercase)).is_some_and(|d| domains.contains(&d.as_str()))).map(|v| (v.get("id"), v.get("name"), v.get("currency"), "their email address"));
    }
    if vendor.is_none() {
        vendor = vendors
            .iter()
            .filter(|v| v.get::<String, _>("name").chars().count() >= 4 && whole.contains(&v.get::<String, _>("name").to_lowercase()))
            .max_by_key(|v| v.get::<String, _>("name").len())
            .map(|v| (v.get("id"), v.get("name"), v.get("currency"), "their name"));
    }
    Ok(vendor)
}

/// Reads a bill and answers with what to fill in. Nothing is saved: the person checks it, then saves the bill as usual.
pub async fn read_bill(ctx: Ctx, State(st): State<AppState>, Path(name): Path<String>, body: Bytes) -> Result<Json<Value>> {
    if name != "ap_bills" && name != "vendor_statements" {
        return Err(AppError::NotFound);
    }
    let r = crud::res(&name)?;
    ctx.need_res(r, "write")?;
    if body.is_empty() {
        return rule("That file is empty.");
    }
    if body.len() > MAX_FILE {
        return rule("Files can be up to 5 MB.");
    }
    st.limiter.hit(&format!("read:{}", ctx.user_id), 30, Duration::from_secs(600))?;
    let (text, ocr) = text_of(&body, name == "vendor_statements").await?;
    let f = parse(&text);
    let mut tx = ctx.begin(&st).await?;
    if name == "vendor_statements" {
        let vendor = who_from(&mut tx, &f, &text).await?;
        let mut s = parse_statement(&text);
        let settled = settle_unsure(&mut tx, &mut s, vendor.as_ref().map(|v| v.0)).await?;
        tx.commit().await?;
        return Ok(Json(statement_answer(&s, settled, vendor, ocr, &text)));
    }

    let vendor = who_from(&mut tx, &f, &text).await?;

    // The line: the amount before tax, on the account and tax code this vendor's last bill used, or the tax code whose rate fits.
    let last = match &vendor {
        Some((id, ..)) => sqlx::query(
            "select l.account_id, l.tax_code_id, a.code || ' ' || a.name as account, t.code || ' ' || t.name as tax from invoice_lines l join invoices i on i.id = l.invoice_id
             left join accounts a on a.id = l.account_id left join tax_codes t on t.id = l.tax_code_id
             where i.side = 'ap' and i.party_id = $1 and l.account_id is not null order by i.date desc, i.created_at desc limit 1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?,
        None => None,
    };
    let codes: Vec<(Uuid, String, Decimal)> = sqlx::query_as("select id, code || ' ' || name, rate from tax_codes where active order by code").fetch_all(&mut *tx).await?;
    let mut tax_code: Option<(Uuid, String)> = last.as_ref().and_then(|l| Some((l.get::<Option<Uuid>, _>("tax_code_id")?, l.get::<Option<String>, _>("tax")?)));
    let rate_fits = |code_rate: Decimal| f.rate.is_some_and(|r| (r - code_rate).abs() <= Decimal::new(5, 1));
    if f.rate.is_some() {
        let last_rate: Option<Decimal> = match &tax_code {
            Some((id, _)) => sqlx::query_scalar("select rate from tax_codes where id = $1").bind(id).fetch_optional(&mut *tx).await?,
            None => None,
        };
        if !last_rate.is_some_and(rate_fits) {
            tax_code = codes.iter().find(|c| rate_fits(c.2)).map(|c| (c.0, c.1.clone()));
        }
    }
    let currency = f.currency.clone().or_else(|| vendor.as_ref().and_then(|v| v.2.clone()));
    tx.commit().await?;

    let mut header = serde_json::Map::new();
    let mut found: Vec<Value> = vec![];
    let mut note = |field: &str, label: &str, shown: String| found.push(json!({"field": field, "label": label, "value": shown}));
    if let Some((id, name, _, how)) = &vendor {
        header.insert("party_id".into(), json!(id));
        header.insert("party_id__label".into(), json!(name));
        note("party_id", "Vendor", format!("{name}, matched by {how}"));
    }
    if let Some(n) = &f.number {
        header.insert("reference".into(), json!(n));
        note("reference", "Vendor reference", n.clone());
    }
    if let Some(d) = f.date {
        header.insert("date".into(), json!(d));
        note("date", "Date", d.format("%-d %b %Y").to_string());
    }
    let due = f.due_date.or_else(|| f.date.zip(f.terms_days).map(|(d, n)| d + chrono::Duration::days(n)));
    if let Some(d) = due {
        header.insert("due_date".into(), json!(d));
        note("due_date", "Due", if f.due_date.is_some() { d.format("%-d %b %Y").to_string() } else { format!("{}, {} days from the date", d.format("%-d %b %Y"), f.terms_days.unwrap_or(0)) });
    }
    if let Some(c) = &currency {
        header.insert("currency".into(), json!(c));
        header.insert("currency__label".into(), json!(c));
    }
    let net = f.net.or(f.total.filter(|_| f.tax.is_none()));
    let account = last.as_ref().and_then(|l| Some((l.get::<Option<Uuid>, _>("account_id")?, l.get::<Option<String>, _>("account")?)));
    // Each line of the bill, where they come to its amount before tax; otherwise that amount on one line.
    let copied = net.and_then(|n| crate::bill_lines::bill_lines(&text, n));
    let rows: Vec<(String, Decimal, Decimal, Option<Decimal>)> = match (&copied, net) {
        (Some(ls), _) => ls.iter().map(|l| (l.description.clone(), l.qty, l.unit_price, l.rate)).collect(),
        (None, Some(n)) => vec![(match &f.number { Some(no) => format!("As on their bill {no}"), None => "As on their bill".to_string() }, Decimal::ONE, n, None)],
        (None, None) => vec![],
    };
    let mut lines: Vec<Value> = vec![];
    for (description, qty, unit_price, rate) in &rows {
        let mut line = serde_json::Map::new();
        line.insert("description".into(), json!(description));
        line.insert("qty".into(), json!(qty.normalize().to_string()));
        line.insert("unit_price".into(), json!(unit_price.to_string()));
        if let Some((id, label)) = &account {
            line.insert("account_id".into(), json!(id));
            line.insert("account_id__label".into(), json!(label));
        }
        // A rate printed on the row itself picks that row's tax code; otherwise the document's.
        let own = rate.and_then(|r| codes.iter().find(|c| (c.2 - r).abs() <= Decimal::new(5, 1))).map(|c| (c.0, c.1.clone()));
        if let Some((id, label)) = own.as_ref().or(tax_code.as_ref()) {
            line.insert("tax_code_id".into(), json!(id));
            line.insert("tax_code_id__label".into(), json!(label));
        }
        lines.push(Value::Object(line));
    }
    if let Some(n) = net {
        match &copied {
            Some(ls) => note("lines", "Lines", format!("{} copied from the bill, coming to its {n} before tax", ls.len())),
            None => note("unit_price", "Before tax", format!("{n}, on one line: the bill's own lines could not be read so that they came to it")),
        }
        if let Some((_, label)) = &account {
            note("account_id", "Account", format!("{label}, as on their last bill"));
        }
        if let Some((_, label)) = &tax_code {
            note("tax_code_id", "Tax", label.clone());
        }
    }
    if let Some(t) = f.tax {
        note("tax", "Tax on the document", match f.rate { Some(r) => format!("{t} at {}%", r.normalize()), None => t.to_string() });
    }
    if let Some(t) = f.total {
        note("total", "Total on the document", t.to_string());
    }
    let missing: Vec<&str> = [("Vendor", vendor.is_none()), ("Their reference", f.number.is_none()), ("Date", f.date.is_none()), ("Amount", net.is_none())]
        .iter()
        .filter(|(_, m)| *m)
        .map(|(l, _)| *l)
        .collect();
    Ok(Json(json!({
        "fields": header,
        "lines": lines,
        "found": found,
        "missing": missing,
        "total": f.total,
        "tax": f.tax,
        "ocr": ocr,
        "text": text.chars().take(20000).collect::<String>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn a_typical_uk_bill() {
        let f = parse(
            "Northwind Timber Ltd\nunit 4, Mill Lane\nVAT Reg No: GB 123 4567 89\naccounts@northwind-timber.co.uk\n\nINVOICE\nInvoice No: NT-20417\nInvoice Date: 03/11/2026\nPayment due: 03/12/2026\n\nOak boards 25mm   12   41.50   498.00\nDelivery                         25.00\n\nSubtotal          523.00\nVAT @ 20%         104.60\nTotal due      £627.60\n",
        );
        assert_eq!(f.number.as_deref(), Some("NT-20417"));
        assert_eq!(f.date, NaiveDate::from_ymd_opt(2026, 11, 3), "day first, the UK way");
        assert_eq!(f.due_date, NaiveDate::from_ymd_opt(2026, 12, 3));
        assert_eq!(parse("Paymentdue: 04/12/2026").due_date, NaiveDate::from_ymd_opt(2026, 12, 4), "words run together by OCR");
        assert_eq!((f.net, f.tax, f.total), (Some(d("523.00")), Some(d("104.60")), Some(d("627.60"))));
        assert_eq!(f.rate, Some(d("20")));
        assert_eq!(f.currency.as_deref(), Some("GBP"));
        assert_eq!(f.tax_numbers, vec!["GB123456789".to_string()]);
        assert_eq!(f.emails, vec!["accounts@northwind-timber.co.uk".to_string()]);
    }

    #[test]
    fn a_receipt_with_words_for_dates_terms_and_a_missing_figure() {
        let f = parse("Receipt #A1-0098\n12 March 2026\nTerms: 30 days\nNet amount 1,250.00\nTotal including VAT 1,500.00\n");
        assert_eq!(f.number.as_deref(), Some("A1-0098"));
        assert_eq!(f.date, NaiveDate::from_ymd_opt(2026, 3, 12));
        assert_eq!(f.terms_days, Some(30));
        assert_eq!(f.net, Some(d("1250.00")), "thousands separators read");
        assert_eq!(f.tax, Some(d("250.00")), "worked out from the other two");
        assert_eq!(f.rate, Some(d("20.0")));
    }

    #[test]
    fn figures_below_their_labels_and_amount_due_wins() {
        let f = parse("Bill number\nB-77\nTotal\n90.00\nAmount due\n108.00\nVAT\n18.00\n");
        assert_eq!(f.total, Some(d("108.00")), "amount due beats a plain total");
        assert_eq!(f.tax, Some(d("18.00")));
        assert_eq!(f.net, Some(d("90.00")));
    }

    #[test]
    fn a_run_of_digits_too_long_to_be_money_is_left_alone() {
        assert_eq!(TOO_BIG, d("100000000000000"));
        let long = "9".repeat(27);
        let f = parse(&format!("Net total 10.00\nVAT {long}.00\nTotal 12.00\n"));
        assert_eq!((f.net, f.tax, f.total), (Some(d("10.00")), Some(d("2.00")), Some(d("12.00"))));
        let rows = crate::bill_lines::bill_lines(&format!("Oak boards {long} {long} 5.00\nSubtotal 5.00\n"), d("5.00")).unwrap();
        assert_eq!((rows.len(), rows[0].unit_price), (1, d("5.00")));
    }

    #[test]
    fn a_decimal_point_read_as_a_comma_is_put_right() {
        assert_eq!(points("Oak boards 25mm 12 41,50 498.00\nTotal 1,234,56"), "Oak boards 25mm 12 41.50 498.00\nTotal 1,234.56");
        for same in ["1,234.56", "12,000", "3 November, 2026", "10,20,30", "NT-1,2"] {
            assert_eq!(points(same), same);
        }
    }

    #[test]
    fn nothing_is_made_up() {
        let f = parse("Thank you for your custom\nSee you soon\n");
        assert_eq!(f, Found::default());
        assert_eq!(parse("Invoice date: 31/02/2026").date, None, "no 31st of February");
        assert_eq!(parse("VAT number GB123456789\nTotal 50.00").tax, None, "a VAT number isn't tax");
    }
}
