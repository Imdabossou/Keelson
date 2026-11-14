//! Finds the rows of a vendor's statement in its text. Statements are tables, and what a figure means depends on the
//! column it sits under, so the text is read with its spacing kept: the headings say what each column is, and each
//! figure on a row belongs to the heading it sits nearest. Where the text has lost its columns the rows are read more
//! loosely. Either way the result is a starting point for a person to check, and it says whether it adds up.
use crate::reader::dates_in;
use chrono::NaiveDate;
use regex::Regex;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::LazyLock;

/// What a vendor's statement lists, as far as it could be read.
#[derive(Debug, Default, PartialEq)]
pub struct Statement {
    pub date: Option<NaiveDate>,
    pub balance: Option<Decimal>,
    /// Each invoice or credit listed: its number, its date and the amount, credits as minus.
    pub lines: Vec<(String, Option<NaiveDate>, Decimal)>,
    /// Payments listed. They aren't things owed, so they are counted and left out.
    pub payments: usize,
    /// What those payments come to, as minus.
    pub paid: Decimal,
    /// Rows in a credit column with a number but no word saying whether they are credit notes or payments, as minus.
    /// Whoever knows the vendor's documents settles them: on their own they could be either.
    pub unsure: Vec<(String, Option<NaiveDate>, Decimal)>,
    /// A balance carried in from before the statement starts, which it does not itemise.
    pub brought_forward: Option<Decimal>,
    /// The balance column runs on from row to row: the statement lists everything in a period, not only what is open.
    pub running: bool,
}

impl Statement {
    /// Whether what was read comes to the balance the statement shows. Unknown without a balance.
    pub fn adds_up(&self) -> Option<bool> {
        self.balance.map(|b| self.read_total() == b)
    }

    pub fn read_total(&self) -> Decimal {
        self.brought_forward.unwrap_or_default() + self.lines.iter().chain(&self.unsure).map(|l| l.2).sum::<Decimal>() + self.paid
    }
}

static ANY_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d{4}-\d{2}-\d{2}\b|\b\d{1,2}[/.\-]\d{1,2}[/.\-](?:\d{4}|\d{2})\b|\b\d{1,2}-(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*-(?:\d{4}|\d{2})\b|\b\d{1,2}(?:st|nd|rd|th)?\s*(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?,?\s+\d{4}\b|\b(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s+\d{1,2}(?:st|nd|rd|th)?,?\s+\d{4}\b").unwrap()
});
/// A figure with pence, however its minus is shown: in front, behind, in brackets, or as CR.
static MONEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(\()?(-)?\s?(?:£|€|\$|GBP|EUR|USD)?\s?(-)?(\d{1,3}(?:,\d{3})+\.\d{2}|\d+\.\d{2})(-|\s?CR\b)?(\))?").unwrap());
static KEYED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(?:invoice|inv|credit\s+note|credit\s+memo|crn)\b\.?\s{0,2}(?:no\b\.?|number\b|num\b)?\s{0,2}[:#]?\s{0,2}([A-Z0-9][A-Z0-9\-/]*)").unwrap());
static HALF_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b\d{1,2}(?:st|nd|rd|th)?\s*(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?$").unwrap());
static LABELLED_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(statement date|to date|as at|as of|dated|date)\b\s*[:.]?\s*").unwrap());

#[derive(Clone, Copy, PartialEq, Debug)]
enum Role {
    Date,
    Due,
    Ref,
    /// Our own number as the vendor quotes it back: a purchase order, not their invoice number.
    Theirs,
    Text,
    Amount,
    Debit,
    Credit,
    Paid,
    Open,
    Balance,
}

impl Role {
    fn money(self) -> bool {
        matches!(self, Role::Amount | Role::Debit | Role::Credit | Role::Paid | Role::Open | Role::Balance)
    }
}

#[derive(Debug, Clone)]
struct Col {
    role: Role,
    start: usize,
    end: usize,
    label: String,
}

#[derive(Debug, Clone)]
struct Cell {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Debug, Clone, Copy)]
struct Money {
    start: usize,
    end: usize,
    value: Decimal,
}

/// The pieces of a line and where each starts and ends, counted in characters. Pieces are parted by `gap` spaces or more.
fn pieces(line: &str, gap: usize) -> Vec<Cell> {
    let mut out: Vec<Cell> = vec![];
    let mut spaces = gap;
    for (i, ch) in line.chars().enumerate() {
        if ch.is_whitespace() {
            spaces += 1;
            continue;
        }
        match out.last_mut() {
            Some(c) if spaces < gap => {
                c.text.push_str(&" ".repeat(spaces));
                c.text.push(ch);
                c.end = i + 1;
            }
            _ => out.push(Cell { start: i, end: i + 1, text: ch.to_string() }),
        }
        spaces = 0;
    }
    out
}

/// The line with its dates blanked out, each character for a space, so a dotted date isn't read as money and nothing moves.
fn without_dates(line: &str) -> String {
    ANY_DATE.replace_all(line, |c: &regex::Captures| " ".repeat(c[0].chars().count())).into_owned()
}

fn money_in(line: &str) -> Vec<Money> {
    let bare = without_dates(line);
    MONEY
        .captures_iter(&bare)
        .filter_map(|c| {
            let whole = c.get(0)?;
            let figure = c.get(4)?;
            // Not the tail of a longer number or word.
            if bare[..figure.start()].chars().next_back().is_some_and(|p| p.is_ascii_alphanumeric() || p == '.' || p == ',') {
                return None;
            }
            let mut value = Decimal::from_str(&figure.as_str().replace(',', "")).ok()?;
            if c.get(2).is_some() || c.get(3).is_some() || c.get(5).is_some() || (c.get(1).is_some() && c.get(6).is_some()) {
                value = -value;
            }
            let at = |b: usize| bare[..b].chars().count();
            Some(Money { start: at(figure.start()), end: at(whole.end()), value })
        })
        .collect()
}

fn word(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '#').to_lowercase()
}

const VOCAB: &[&str] = &[
    "date",
    "due",
    "amount",
    "amt",
    "debit",
    "credit",
    "balance",
    "outstanding",
    "reference",
    "ref",
    "invoice",
    "details",
    "description",
    "activity",
    "type",
    "paid",
    "payments",
    "open",
    "remaining",
    "original",
    "no",
    "number",
    "value",
    "total",
    "doc",
    "document",
    "transaction",
    "your",
    "po",
    "particulars",
    "received",
    "gbp",
    "order",
    "payment",
    "made",
    "charges",
    "credits",
    "transaction",
    "invoiced",
];

/// The columns a heading line names, or nothing if the line isn't the headings of a statement's table.
fn headings(line: &str) -> Option<Vec<Col>> {
    if !money_in(line).is_empty() || !dates_in(line).is_empty() {
        return None;
    }
    let words = pieces(line, 1);
    let known = words.iter().filter(|w| VOCAB.contains(&word(&w.text).as_str())).count();
    if words.len() > 16 || known < 3 || known * 2 < words.len() || !words.iter().any(|w| word(&w.text) == "date") {
        return None;
    }
    // Words a space apart are one heading when the second only makes sense after the first: "Due Date", "Doc No".
    const WHOLE: &[&str] =
        &["date", "reference", "ref", "payments", "paid", "credit", "debit", "details", "description", "activity", "type", "outstanding", "balance", "amount", "no", "number", "particulars", "received"];
    const TAIL: &[&str] = &["date", "no", "number", "num", "ref", "reference", "amount", "amt", "po", "value"];
    let mut cols: Vec<Col> = vec![];
    for w in words {
        let this = word(&w.text);
        if let Some(prev) = cols.last_mut() {
            let before = prev.label.split(' ').next_back().unwrap_or_default().to_string();
            let joins = w.start - prev.end == 1
                && (matches!(this.as_str(), "gbp" | "eur" | "usd")
                    || (TAIL.contains(&this.as_str()) && !WHOLE.contains(&before.as_str()))
                    || (this == "due" && matches!(before.as_str(), "amount" | "amt" | "balance" | "total"))
                    || (this == "amount" && before == "open"));
            if joins {
                prev.label = format!("{} {this}", prev.label);
                prev.end = w.end;
                continue;
            }
        }
        cols.push(Col { role: Role::Text, start: w.start, end: w.end, label: this });
    }
    for c in &mut cols {
        c.role = role_of(&c.label);
    }
    Some(cols)
}

fn role_of(label: &str) -> Role {
    let has = |ws: &[&str]| label.split(' ').any(|w| ws.contains(&w));
    if has(&["date"]) {
        return if has(&["due"]) { Role::Due } else { Role::Date };
    }
    if has(&["debit", "charges"]) {
        Role::Debit
    } else if has(&["paid", "payments", "payment", "received", "allocated"]) {
        Role::Paid
    } else if has(&["outstanding", "open", "remaining", "unpaid", "owing"]) || (has(&["due"]) && has(&["amount", "amt", "balance", "total"])) {
        Role::Open
    } else if has(&["balance"]) {
        Role::Balance
    } else if has(&["amount", "amt", "value", "total", "gross", "invoiced"]) {
        Role::Amount
    } else if has(&["credit", "credits"]) {
        Role::Credit
    } else if has(&["your", "customer", "po", "order"]) {
        Role::Theirs
    } else if has(&["no", "number", "num", "ref", "reference", "invoice", "doc", "document", "transaction", "#"]) {
        Role::Ref
    } else {
        Role::Text
    }
}

/// A second line of headings, where long ones wrapped: each word joins the heading it sits under.
fn wrapped_headings(cols: &mut [Col], line: &str) -> bool {
    if !money_in(line).is_empty() || !dates_in(line).is_empty() {
        return false;
    }
    let words = pieces(line, 1);
    if words.is_empty() || words.len() > cols.len() {
        return false;
    }
    // A photo can lose where the second line sat, so a word that can't belong where it landed goes to the heading waiting for it.
    let waiting = |w: &str| match w {
        "amount" | "amt" => cols.iter().position(|c| matches!(c.label.as_str(), "invoice" | "original" | "open" | "remaining" | "net" | "gross" | "doc")),
        "gbp" | "eur" | "usd" => cols.iter().position(|c| c.label == "balance"),
        _ => None,
    };
    let under: Vec<Option<usize>> = words.iter().map(|w| waiting(&word(&w.text)).or_else(|| cols.iter().position(|c| w.start < c.end + 1 && c.start < w.end + 1))).collect();
    if under.iter().any(|u| u.is_none()) {
        return false;
    }
    for (w, i) in words.iter().zip(under.into_iter().flatten()) {
        cols[i].label = format!("{} {}", cols[i].label, word(&w.text));
        cols[i].start = cols[i].start.min(w.start);
        cols[i].end = cols[i].end.max(w.end);
        cols[i].role = role_of(&cols[i].label);
    }
    true
}

fn distance(m: &Money, c: &Col) -> usize {
    let mid = |a: usize, b: usize| (a + b) / 2;
    m.end.abs_diff(c.end).min(m.start.abs_diff(c.start)).min(mid(m.start, m.end).abs_diff(mid(c.start, c.end)))
}

/// One row of the table as read, before deciding what it is.
#[derive(Debug, Default)]
struct Read {
    date: Option<NaiveDate>,
    text: String,
    reference: Option<String>,
    amount: Option<Decimal>,
    debit: Option<Decimal>,
    credit: Option<Decimal>,
    paid: Option<Decimal>,
    open: Option<Decimal>,
    balance: Option<Decimal>,
    forward: bool,
}

fn has_any(line: &str, words: &[&str]) -> bool {
    words.iter().any(|w| line.contains(w))
}

fn has_word(low: &str, words: &[&str]) -> bool {
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| words.contains(&w))
}

/// The vendor's number for a row: said outright ("Invoice # 1042"), or under the number column, or the first thing that looks like one.
fn reference(cells: &[Cell], cols: &[Col], placed: bool) -> Option<String> {
    let clean = |w: &str| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string();
    let digit = |w: &str| w.chars().any(|c| c.is_ascii_digit());
    // Cells are set well apart, so "Invoice" in one column doesn't take the next column's figure for its number.
    let text = MONEY.replace_all(&without_dates(&cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("     ")), |c: &regex::Captures| " ".repeat(c[0].len())).into_owned();
    if let Some(found) = KEYED.captures_iter(&text).map(|c| clean(&c[1])).find(|w| digit(w)) {
        return Some(found);
    }
    let under = |col: &Col| cells.iter().find(|c| c.start < col.end && col.start < c.end || c.start.abs_diff(col.start) <= 2);
    if placed {
        let mut named: Vec<&Col> = cols.iter().filter(|c| c.role == Role::Ref).collect();
        // "Reference" on its own is often the customer's reference, so a column that says number or invoice goes first.
        named.sort_by_key(|c| c.label == "reference");
        for col in named {
            if let Some(found) = under(col).and_then(|c| without_dates(&c.text).split_whitespace().map(clean).find(|w| digit(w))) {
                return Some(found);
            }
        }
    }
    let theirs: Vec<&Cell> = if placed { cols.iter().filter(|c| c.role == Role::Theirs).filter_map(under).collect() } else { vec![] };
    for c in cells.iter().filter(|c| !theirs.iter().any(|t| t.start == c.start)) {
        let bare = MONEY.replace_all(&without_dates(&c.text), " ").into_owned();
        if let Some(found) = bare.split_whitespace().map(clean).find(|w| w.len() >= 3 && digit(w)) {
            return Some(found);
        }
    }
    None
}

/// The rows of the table, each with its figures under the headings they belong to.
fn rows(lines: &[&str]) -> Vec<Read> {
    let mut out = vec![];
    let mut cols: Vec<Col> = vec![];
    // Whether the text kept its columns: headings set apart by more than a single space.
    let mut placed = false;
    let mut running: Option<Decimal> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if let Some(mut found) = headings(line) {
            if i < lines.len() && wrapped_headings(&mut found, lines[i]) {
                i += 1;
            }
            placed = pieces(line, 2).len() * 2 > found.len();
            cols = found;
            continue;
        }
        let money = money_in(line);
        if money.is_empty() {
            continue;
        }
        // A cell too long for its column wraps onto the lines below, each piece starting where the cell does.
        let mut cells = pieces(line, 2);
        while i < lines.len() && !lines[i].trim().is_empty() && money_in(lines[i]).is_empty() && headings(lines[i]).is_none() {
            // Where each piece goes: a year on its own finishes a date left as "10 Nov"; anything else continues the cell it starts under.
            let mut to: Vec<(usize, String)> = vec![];
            let mut years = cells.iter().enumerate().filter(|(_, c)| HALF_DATE.is_match(&c.text)).map(|(n, _)| n).collect::<Vec<_>>().into_iter();
            let is_year = |t: &str| t.len() == 4 && t.starts_with("20") && t.chars().all(|c| c.is_ascii_digit());
            let more = pieces(lines[i], 2);
            // A line that finishes a date is surely this row's, so its other pieces go to the nearest cell however a photo has shifted them.
            let reach = if years.len() > 0 && more.iter().any(|m| is_year(&m.text)) { usize::MAX } else { 3 };
            for m in more {
                let near = cells.iter().enumerate().min_by_key(|(_, c)| c.start.abs_diff(m.start)).filter(|(_, c)| c.start.abs_diff(m.start) <= reach).map(|(n, _)| n);
                match if is_year(&m.text) { years.next() } else { None }.or(near) {
                    Some(n) if m.text.chars().count() <= 40 => to.push((n, m.text)),
                    _ => {
                        to.clear();
                        break;
                    }
                }
            }
            if to.is_empty() {
                break;
            }
            for (n, more) in to {
                if !cells[n].text.ends_with('-') {
                    cells[n].text.push(' ');
                }
                cells[n].text.push_str(&more);
            }
            i += 1;
        }
        let text = cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("  ");
        let low = text.to_lowercase();
        let dates: Vec<NaiveDate> = cells.iter().flat_map(|c| dates_in(&c.text)).collect();
        let forward = has_any(&low, &["brought forward", "b/f", "b/fwd", "balance forward", "opening balance", "balance brought"]);
        if !forward && (dates.is_empty() || has_any(&low, &["balance due", "total", "carried forward", "c/f", "statement", "page ", "closing balance", "balance outstanding", "amount due"])) {
            continue;
        }
        let mut r = Read { date: dates.first().copied(), reference: reference(&cells, &cols, placed), text: low, forward, ..Default::default() };
        let kinds: Vec<&Col> = cols.iter().filter(|c| c.role.money()).collect();
        // Each figure under its nearest heading; if two land on one heading the spacing can't be trusted for this row.
        let mut put: Vec<(Role, Decimal)> = vec![];
        if !kinds.is_empty() && kinds.len() == money.len() {
            put = money.iter().zip(&kinds).map(|(m, k)| (k.role, m.value)).collect();
        } else if placed && !kinds.is_empty() {
            let nearest: Vec<usize> = money.iter().map(|m| (0..kinds.len()).min_by_key(|k| distance(m, kinds[*k])).unwrap_or(0)).collect();
            let mut once = nearest.clone();
            once.sort_unstable();
            once.dedup();
            if once.len() == nearest.len() {
                put = money.iter().zip(&nearest).map(|(m, k)| (kinds[*k].role, m.value)).collect();
            }
        }
        if put.is_empty() {
            // Columns unknown: the last figure is what the last column says, the one before it the amount.
            let last = kinds.last().map_or(Role::Amount, |k| k.role);
            let n = money.len();
            put.push((last, money[n - 1].value));
            if n >= 2 && last != Role::Amount {
                put.push((Role::Amount, money[n - 2].value));
            }
        }
        // One figure and a balance that runs on: which way the balance moved says which column the figure is in,
        // surer than its place on the line when a photo's spacing has drifted.
        let has = |r: Role| kinds.iter().any(|k| k.role == r);
        if let (2, Some(Role::Balance), Some(before), false) = (money.len(), kinds.last().map(|k| k.role), running, forward) {
            let (v, step) = (money[0].value, money[1].value - before);
            let up = [Role::Debit, Role::Amount].into_iter().find(|r| has(*r));
            let down = [Role::Credit, Role::Paid].into_iter().find(|r| has(*r));
            let first = if step == v {
                up
            } else if step == -v {
                down
            } else {
                None
            };
            if let (Some(first), false) = (first, v.is_zero()) {
                put = vec![(first, v), (Role::Balance, money[1].value)];
            }
        }
        for (role, v) in put {
            match role {
                Role::Amount => r.amount = Some(v),
                Role::Debit => r.debit = Some(v),
                Role::Credit => r.credit = Some(v),
                Role::Paid => r.paid = Some(v),
                Role::Open => r.open = Some(v),
                Role::Balance => r.balance = Some(v),
                _ => {}
            }
        }
        running = r.balance.or(running);
        out.push(r);
    }
    out
}

/// The statement's own date: said as such, never taken from a row.
fn statement_date(lines: &[&str]) -> Option<NaiveDate> {
    let mut best: Option<(usize, NaiveDate)> = None;
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        for m in LABELLED_DATE.captures_iter(&line) {
            let whole = m.get(0).unwrap();
            let label = m[1].to_lowercase();
            let before = word(line[..whole.start()].split_whitespace().next_back().unwrap_or_default());
            let rank = match label.as_str() {
                "statement date" => 0,
                "to date" => 1,
                "as at" | "as of" => 2,
                _ if matches!(before.as_str(), "due" | "from" | "invoice" | "doc" | "document" | "order" | "delivery" | "tax" | "start" | "payment" | "to") => {
                    continue;
                }
                _ => 3,
            };
            let rest = &line[whole.end()..];
            // The date right after the label, or on the line below when the label ends its line.
            let found = match ANY_DATE.find(rest) {
                Some(d) if d.start() <= 1 => dates_in(d.as_str()).first().copied(),
                None if rest.trim().is_empty() && rank == 0 => lines.get(i + 1).and_then(|n| dates_in(n).first().copied()),
                _ => None,
            };
            if let Some(d) = found
                && best.is_none_or(|(r, _)| rank < r)
            {
                best = Some((rank, d));
            }
        }
    }
    best.map(|(_, d)| d)
}

/// The balance the statement says is owed: beside its label, or under it where the label heads a column.
fn stated_balance(lines: &[&str]) -> Option<Decimal> {
    const LABELS: &[&str] = &["balance due", "total due", "amount due", "total outstanding", "closing balance", "balance outstanding", "account balance", "total balance", "balance owing", "outstanding balance"];
    let mut out = None;
    for (i, line) in lines.iter().enumerate() {
        let low = line.to_lowercase();
        let Some((label, at)) = LABELS.iter().filter_map(|l| low.find(l).map(|at| (*l, at))).next() else {
            continue;
        };
        if headings(line).is_some() {
            continue;
        }
        let start = low[..at].chars().count();
        let end = start + label.chars().count();
        let found = money_in(line).into_iter().rfind(|m| m.start >= start).or_else(|| {
            let below = lines[i + 1..].iter().find(|l| !l.trim().is_empty())?;
            money_in(below).into_iter().min_by_key(|m| m.end.abs_diff(end).min(m.start.abs_diff(start)))
        });
        out = found.map(|m| m.value).or(out);
    }
    out
}

pub fn parse_statement(text: &str) -> Statement {
    let text = text.replace('\u{c}', "\n");
    let lines: Vec<&str> = text.lines().collect();
    let read = rows(&lines);
    let mut s = Statement { date: statement_date(&lines), balance: stated_balance(&lines), ..Default::default() };

    // A balance column either runs on from row to row or says what is left of each invoice. The figures tell which:
    // a running balance moves by the row's own amount.
    let (mut moves, mut steps) = (0, 0);
    let mut prev: Option<Decimal> = None;
    for r in &read {
        if let (Some(b), Some(p)) = (r.balance, prev) {
            steps += 1;
            let step = (b - p).abs();
            if !step.is_zero() && [r.amount, r.debit, r.credit, r.paid].iter().flatten().any(|v| v.abs() == step) {
                moves += 1;
            }
        }
        prev = r.balance.or(prev);
    }
    s.running = steps > 0 && moves * 2 > steps;

    let mut prev: Option<Decimal> = None;
    for r in &read {
        let before = prev;
        prev = r.balance.or(prev);
        if r.forward {
            if s.brought_forward.is_none() && s.lines.is_empty() {
                s.brought_forward = r.balance.or(r.open).or(r.amount).or(r.debit);
            }
            continue;
        }
        let open = r.open.or(if s.running { None } else { r.balance });
        let in_columns = r.debit.is_some() || r.credit.is_some();
        let (mut v, only_paid) = if let Some(o) = open {
            (o, false)
        } else if in_columns {
            (r.debit.unwrap_or_default() - r.credit.unwrap_or_default().abs(), false)
        } else if let Some(a) = r.amount {
            (a - r.paid.unwrap_or_default(), false)
        } else if let Some(p) = r.paid {
            (-p.abs(), true)
        } else {
            continue;
        };
        // A running balance settles the sign of a figure printed without one.
        let step = match (s.running, r.balance, before) {
            (true, Some(b), Some(p)) if (b - p).abs() == v.abs() => Some(b - p),
            _ => None,
        };
        let credit_word = has_word(&r.text, &["credit", "cn", "crn", "cr", "sc", "cm"]);
        let said = (only_paid && !credit_word)
            || has_any(&r.text, &["payment", "receipt", "remittance", "bacs", "paid", "thank you", "cheque"])
            || has_word(&r.text, &["py", "pmt", "pay", "rcpt", "sr", "sa", "chq"]);
        // A figure in the credit column with nothing saying what it is: most often a payment, but a credit note
        // listed by its number alone looks the same.
        let column_only = r.credit.is_some() && r.debit.is_none() && !credit_word;
        let payment = said || column_only;
        if let Some(step) = step {
            v = step;
        } else if (credit_word || payment) && v > Decimal::ZERO && !in_columns {
            v = -v;
        }
        if let (false, true, Some(number)) = (said, column_only, r.reference.as_ref().filter(|n| !n.is_empty())) {
            s.unsure.push((number.clone(), r.date, v));
            continue;
        }
        if payment {
            s.payments += 1;
            s.paid += v;
            continue;
        }
        if v.is_zero() {
            continue;
        }
        // A row with a date and a figure but no number is still something the vendor says is owed: it is kept with
        // the number left blank for a person to fill in, not dropped.
        s.lines.push((r.reference.clone().unwrap_or_default(), r.date, v));
    }
    s
}

impl Statement {
    /// Settles the unsure rows: `is_credit` says whether a number is one of the vendor's credit notes, `is_payment`
    /// whether it is a payment made to them. A number that is neither is kept as a line, since a credit note nobody
    /// has seen is the thing a statement is checked for. Returns how many went each way: credits, payments, unknown.
    pub fn settle(&mut self, is_credit: impl Fn(&str) -> bool, is_payment: impl Fn(&str) -> bool) -> (usize, usize, usize) {
        let (mut credits, mut payments, mut unknown) = (0, 0, 0);
        for row in std::mem::take(&mut self.unsure) {
            if is_credit(&row.0) {
                credits += 1;
                self.lines.push(row);
            } else if is_payment(&row.0) {
                payments += 1;
                self.payments += 1;
                self.paid += row.2;
            } else {
                unknown += 1;
                self.lines.push(row);
            }
        }
        (credits, payments, unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(d: u32, m: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(2026, m, d)
    }

    #[test]
    fn a_number_alone_in_the_credit_column_waits_to_be_told_what_it_is() {
        let text = "Statement Date 30/11/2026\nDate        Reference   Debit      Credit     Balance\n03/11/2026  7001        250.00                250.00\n09/11/2026  7002        100.00                350.00\n12/11/2026  7003                    40.00     310.00\n15/11/2026  88123                  250.00      60.00\n20/11/2026                          10.00      50.00\nAccount balance 50.00\n";
        let mut s = parse_statement(text);
        assert_eq!(s.lines.len(), 2, "{s:?}");
        assert_eq!(s.unsure, vec![("7003".to_string(), day(12, 11), d("-40.00")), ("88123".to_string(), day(15, 11), d("-250.00"))]);
        // With no number at all there is nothing to look up: that one is a payment, as before.
        assert_eq!((s.payments, s.paid), (1, d("-10.00")));
        assert_eq!(s.adds_up(), Some(true), "unsure rows count towards the balance whichever they turn out to be");
        // Our books know 7003 as a credit note; nobody knows 88123, so it stays where a person will see it.
        assert_eq!(s.settle(|n| n == "7003", |_| false), (1, 0, 1));
        assert_eq!((s.lines.len(), s.payments, s.unsure.len()), (4, 1, 0));
        assert_eq!(s.adds_up(), Some(true));
        let mut again = parse_statement(text);
        assert_eq!(again.settle(|_| false, |n| n == "88123"), (0, 1, 1));
        assert_eq!((again.lines.len(), again.payments, again.paid), (3, 2, d("-260.00")));
    }
    fn sample(name: &str) -> Statement {
        parse_statement(&std::fs::read_to_string(format!("{}/tests/statements/{name}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap())
    }
    fn four_open() -> Vec<(String, Option<NaiveDate>, Decimal)> {
        vec![("INV-20417".to_string(), day(3, 11), d("627.60")), ("INV-20455".to_string(), day(10, 11), d("800.00")), ("CN-0031".to_string(), day(14, 11), d("-60.00")), ("INV-20502".to_string(), day(21, 11), d("84.30"))]
    }
    fn refs(s: &Statement) -> Vec<&str> {
        s.lines.iter().map(|l| l.0.as_str()).collect()
    }
    fn amounts(s: &Statement) -> Vec<Decimal> {
        s.lines.iter().map(|l| l.2).collect()
    }

    #[test]
    fn a_statement_with_a_running_balance_and_a_payment() {
        let s = parse_statement(
            "Northwind Timber Ltd\nSTATEMENT\nStatement date: 30/11/2026\nAccount: HARB01\n\nDate        Reference   Type      Amount     Balance\n03/11/2026  NT-20417   Invoice    627.60     627.60\n10/11/2026  NT-20455   Invoice  1,200.00   1,827.60\n14/11/2026  CN-0031    Credit      60.00   1,767.60\n20/11/2026  BACS       Payment    627.60   1,140.00\n\nCurrent 1,140.00   30 days 0.00   60 days 0.00\nBalance due   £1,140.00\n",
        );
        assert_eq!(s.date, day(30, 11));
        assert_eq!(s.balance, Some(d("1140.00")));
        assert_eq!(s.payments, 1, "a payment isn't something owed");
        // The amount, not the running balance beside it; and a credit counts against what is owed.
        assert_eq!(s.lines, vec![("NT-20417".to_string(), day(3, 11), d("627.60")), ("NT-20455".to_string(), day(10, 11), d("1200.00")), ("CN-0031".to_string(), day(14, 11), d("-60.00"))]);
        assert_eq!(s.adds_up(), Some(true));
    }

    #[test]
    fn a_statement_of_open_items_with_dates_in_words_and_dots() {
        let s = parse_statement(
            "Outstanding invoices as at 30 November 2026\nDate Invoice Details Outstanding\n3 Nov 2026 INV 4471 Hinges 96.00\n05.11.2026 4502 Screws, box of 200 18.50\nNo date here 4999 12.00\nTotal outstanding 114.50\n",
        );
        assert_eq!(s.lines, vec![("4471".to_string(), day(3, 11), d("96.00")), ("4502".to_string(), day(5, 11), d("18.50"))], "a dotted date isn't read as an amount, and a row with no date is left for a person");
        assert_eq!(s.balance, Some(d("114.50")));
        assert_eq!(s.date, day(30, 11), "said outright");
        assert_eq!(parse_statement("03/11/2026 4471 Hinges 96.00\n").date, None, "a row's date is never taken for the statement's");
        assert_eq!(parse_statement("nothing like a statement"), Statement::default());
        // A charge with no number is still owed: kept, with the number left for a person to fill in.
        let s = parse_statement("Date Invoice Details Outstanding\n03/11/2026 4471 Hinges 96.00\n04/11/2026 Carriage 12.00\nTotal outstanding 108.00\n");
        assert_eq!(s.lines, vec![("4471".to_string(), day(3, 11), d("96.00")), (String::new(), day(4, 11), d("12.00"))]);
        assert_eq!(s.adds_up(), Some(true));
    }

    // The files in tests/statements are statements laid out the way the common accounting packages print them, turned
    // to text the way the reader does it: `.txt` from the PDF, `.ocr.txt` from a clean picture of the page, and
    // `.photo.txt` from a small, tilted, blurred, noisy one.

    #[test]
    fn what_is_left_of_each_invoice_is_read_not_its_first_amount() {
        for name in ["cloud_outstanding", "cloud_outstanding.ocr", "cloud_outstanding.photo"] {
            let s = sample(name);
            assert_eq!(s.lines, four_open(), "{name}: dates and a number that wrapped onto a second line are put back together");
            assert_eq!((s.date, s.balance, s.payments, s.adds_up()), (day(30, 11), Some(d("1451.90")), 0, Some(true)), "{name}");
            assert!(!s.running, "{name}");
        }
    }

    #[test]
    fn everything_in_a_period_with_payments_on_their_own_rows() {
        for name in ["cloud_activity", "cloud_activity.ocr", "cloud_activity.photo"] {
            let s = sample(name);
            assert_eq!(refs(&s), ["INV-20417", "INV-20455", "CN-0031", "INV-20502"], "{name}");
            assert_eq!(amounts(&s), [d("627.60"), d("1200.00"), d("-60.00"), d("84.30")], "{name}: the invoice's amount, not the balance running beside it");
            assert_eq!((s.payments, s.paid, s.brought_forward), (2, d("-710.00"), Some(d("310.00"))), "{name}");
            assert_eq!((s.date, s.balance, s.adds_up()), (day(30, 11), Some(d("1451.90")), Some(true)), "{name}: the date it runs to, not the one it runs from");
            assert!(s.running, "{name}");
        }
    }

    #[test]
    fn debit_and_credit_columns_are_told_apart_by_where_the_figure_sits() {
        for name in ["desktop_debit_credit", "desktop_debit_credit.ocr", "desktop_debit_credit.photo"] {
            let s = sample(name);
            assert_eq!(
                s.lines,
                vec![("20417".to_string(), day(3, 11), d("627.60")), ("20455".to_string(), day(10, 11), d("1200.00")), ("CR31".to_string(), day(14, 11), d("-60.00")), ("20502".to_string(), day(21, 11), d("84.30"))],
                "{name}"
            );
            assert_eq!((s.payments, s.paid), (2, d("-710.00")), "{name}: a receipt with nothing in the number column is still a payment");
            assert_eq!((s.date, s.balance, s.adds_up()), (day(30, 11), Some(d("1141.90")), Some(true)), "{name}: the amount due is the figure under its heading, not the first in the row");
        }
    }

    #[test]
    fn a_number_inside_a_description_with_its_due_date_beside_it() {
        for name in ["small_open_item", "small_open_item.ocr", "small_open_item.photo"] {
            let s = sample(name);
            assert_eq!(
                s.lines,
                vec![("20417".to_string(), day(3, 11), d("627.60")), ("20455".to_string(), day(10, 11), d("800.00")), ("31".to_string(), day(14, 11), d("-60.00")), ("20502".to_string(), day(21, 11), d("84.30"))],
                "{name}"
            );
            assert_eq!((s.date, s.balance, s.adds_up()), (day(30, 11), Some(d("1451.90")), Some(true)), "{name}");
        }
        for name in ["small_balance_forward", "small_balance_forward.ocr", "small_balance_forward.photo"] {
            let s = sample(name);
            assert_eq!(refs(&s), ["20417", "20455", "31", "20502"], "{name}");
            assert_eq!(amounts(&s), [d("627.60"), d("1200.00"), d("-60.00"), d("84.30")], "{name}");
            assert_eq!((s.payments, s.paid, s.brought_forward, s.adds_up()), (2, d("-710.00"), Some(d("310.00")), Some(true)), "{name}");
        }
    }

    #[test]
    fn a_spreadsheet_with_the_number_first_pound_signs_and_a_credit_in_brackets() {
        for name in ["spreadsheet", "spreadsheet.ocr"] {
            let s = sample(name);
            assert_eq!(
                s.lines,
                vec![
                    ("NT/20417".to_string(), day(3, 11), d("627.60")),
                    ("NT/20455".to_string(), day(10, 11), d("800.00")),
                    ("CN/0031".to_string(), day(14, 11), d("-60.00")),
                    ("NT/20502".to_string(), day(21, 11), d("84.30"))
                ],
                "{name}: our order number beside it isn't taken for theirs"
            );
            assert_eq!((s.date, s.balance, s.adds_up()), (day(30, 11), Some(d("1451.90")), Some(true)), "{name}");
        }
    }

    #[test]
    fn a_poor_photo_of_a_ruled_table_is_caught_by_not_adding_up() {
        let s = sample("spreadsheet.photo");
        assert_eq!((s.balance, s.adds_up()), (Some(d("1451.90")), Some(false)), "the rows came out as nonsense, and the reader says so rather than offering them");
    }

    #[test]
    fn type_codes_trailing_minus_signs_and_dates_like_03_nov_26() {
        for name in ["big_system", "big_system.ocr", "big_system.photo"] {
            let s = sample(name);
            assert_eq!(
                s.lines,
                vec![
                    ("9000020417".to_string(), day(3, 11), d("627.60")),
                    ("9000020455".to_string(), day(10, 11), d("800.00")),
                    ("9100000031".to_string(), day(14, 11), d("-60.00")),
                    ("9000020502".to_string(), day(21, 11), d("84.30"))
                ],
                "{name}"
            );
            assert_eq!((s.payments, s.paid), (1, d("-25.00")), "{name}: a payment not yet set against anything");
            assert_eq!((s.date, s.balance, s.adds_up()), (day(30, 11), Some(d("1426.90")), Some(true)), "{name}");
        }
    }

    #[test]
    fn headings_that_repeat_on_a_second_page_in_a_different_place() {
        let s = sample("two_pages");
        assert_eq!(s.lines.len(), 46);
        assert_eq!(s.lines[0], ("61001".to_string(), day(2, 10), d("43.15")));
        assert_eq!(s.lines[45], ("61046".to_string(), day(19, 10), d("184.90")));
        assert_eq!((s.date, s.balance, s.adds_up()), (day(31, 10), Some(d("5245.15")), Some(true)));
    }

    #[test]
    fn headings_worded_other_ways() {
        let s = parse_statement(
            "Statement Date 30/11/2026\nDate        Invoice Number   Description     Invoice Amount   Payment Made   Remaining Balance\n03/11/2026  A100             Timber                  500.00         200.00              300.00\n09/11/2026  A101             Screws                   40.00           0.00               40.00\nBalance Due 340.00\n",
        );
        assert_eq!(s.lines, vec![("A100".to_string(), day(3, 11), d("300.00")), ("A101".to_string(), day(9, 11), d("40.00"))]);
        assert_eq!(s.adds_up(), Some(true));
        let s = parse_statement(
            "Date        Transaction      Charges    Credits    Balance\n31/10/2026  Balance forward                           100.00\n03/11/2026  Invoice 7001      250.00                350.00\n12/11/2026  Cheque 000123                100.00     250.00\nAccount balance 250.00\n",
        );
        assert_eq!(s.lines, vec![("7001".to_string(), day(3, 11), d("250.00"))]);
        assert_eq!((s.payments, s.paid, s.brought_forward, s.adds_up()), (1, d("-100.00"), Some(d("100.00")), Some(true)));
    }

    #[test]
    fn a_missed_row_shows_as_not_adding_up() {
        let s = parse_statement("Statement date: 30/11/2026\nDate        Invoice No     Outstanding\n03/11/2026  A100               10.00\nmid November  A101             20.00\nTotal outstanding 30.00\n");
        assert_eq!(s.lines.len(), 1);
        assert_eq!((s.adds_up(), s.read_total()), (Some(false), d("10.00")));
    }
}
