//! Drafting a report from a request in plain words. The model is only ever told the names of the data and columns
//! the person asking may use, and may only answer by choosing among them: it never sees a row, writes a query or
//! saves anything. What it chooses is turned into an ordinary report definition here, and the caller runs that as
//! the person, through the same checks as a report built by hand.
use crate::assistant::{chat, rank, tokens};
use crate::designer::Offered;
use crate::documents::fmt_date;
use crate::error::Result;
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// Whether a question reads as asking for a table of their own data, rather than where something is or how to do it.
pub fn wants_table(question: &str) -> bool {
    static HOW: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)^\s*(where|how (do|does|to|can|should|would)|can i|can we|what (is|are|does) (a|an|the)\b|why|when (do|does|should))").unwrap());
    static ASKS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(report|list|table|breakdown|summary|summarise|summarize|totals?|how (many|much)|show me|give me|top \d+|biggest|largest|highest|lowest|most|least|best[- ]selling|(by|per|for each|for every) [a-z]+)\b").unwrap()
    });
    !HOW.is_match(question) && ASKS.is_match(question)
}

/// What each set prepared for reporting is for, in the words people ask in. Shown to the model, and searched.
const ABOUT: &[(&str, &str)] = &[
    ("ledger", "Every posted journal line. For income, expenses, costs and balances by account, account type, branch or project. Add up net, which is debits less credits, for income, expenses and balances alike"),
    ("sales_invoices", "What was sold and invoiced to customers. For sales, revenue, turnover and tax on sales, by customer, item, salesperson or month"),
    ("purchase_bills", "What was bought and billed by vendors. For purchases and spend with each vendor or supplier, by item or month"),
    ("open_invoices", "Unpaid sales invoices. For what customers owe, money outstanding, debtors and how late it is"),
    ("sales_orders", "Lines of sales orders. For orders taken, what is still to ship and order backlog"),
    ("stock", "Stock held now. For quantity and value on hand by item or warehouse, inventory"),
    ("stock_moves", "Every movement of stock in and out of a warehouse: receipts, issues, transfers and adjustments"),
    ("time", "Timesheet entries. For hours worked and billable time by employee or project"),
    ("opportunities", "The sales pipeline. For opportunities by stage, value and expected close"),
    ("payroll", "What each employee was paid in each pay run. For gross pay, wages, salaries, deductions, net pay and payroll cost"),
];

fn about(set: &Offered) -> String {
    match ABOUT.iter().find(|a| a.0 == set.key) {
        Some(a) => a.1.to_string(),
        None if set.key.starts_with("lines:") => "The lines of each of these documents, one row a line".to_string(),
        None => format!("The {} screen, one row each", set.title.to_lowercase()),
    }
}

/// The sets of data most likely meant, best first. A set's name and what it is for count for more than its columns,
/// so a long list of columns never hides the set that was plainly asked for.
pub fn candidates<'a>(sets: &'a [Offered], question: &str) -> Vec<&'a Offered> {
    struct Worded<'a> {
        set: &'a Offered,
        name: Vec<String>,
        columns: Vec<String>,
    }
    let worded: Vec<Worded> = sets
        .iter()
        .filter(|s| !s.columns.is_empty())
        .map(|set| Worded {
            set,
            name: tokens(&format!("{} {}", set.title, ABOUT.iter().find(|a| a.0 == set.key).map_or("", |a| a.1))),
            columns: tokens(&set.columns.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(" ")),
        })
        .collect();
    // Words for the kind of answer wanted, not the data: "a report of sales numbers" is about sales, and would
    // otherwise favour daily site reports and every set with a Number column.
    let q: Vec<String> = tokens(question).into_iter().filter(|w| !matches!(w.as_str(), "report" | "number" | "figur")).collect();
    let mut score: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
    for (s, w) in rank(&worded, |w| &w.name, &q) {
        *score.entry(w.set.key).or_default() += 3.0 * s;
    }
    for (s, w) in rank(&worded, |w| &w.columns, &q) {
        *score.entry(w.set.key).or_default() += s;
    }
    let mut scored: Vec<(f64, &Offered)> = worded
        .iter()
        .filter_map(|w| {
            let s = *score.get(w.set.key)?;
            // Asked for by its own name, a screen is what was meant.
            let named = !w.set.prepared && !w.set.key.starts_with("lines:") && tokens(w.set.title).iter().all(|t| q.contains(t));
            Some((if w.set.prepared { s * 1.5 } else if named { s * 2.0 } else { s }, w.set))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().take(8).map(|(_, s)| s).collect()
}

/// The chosen set, with the records its rows point at set beside it where the request asks for something only they
/// hold: the customer's email on a list of orders, say. Only sets this person was offered can be brought in, so the
/// model is still told nothing it couldn't be told on its own.
pub fn widen(set: &Offered, sets: &[Offered], question: &str) -> Offered {
    let q = tokens(question);
    let own: Vec<String> = tokens(&set.columns.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(" "));
    let mut found: Vec<(usize, &(String, &'static str), &Offered)> = set
        .points
        .iter()
        .filter_map(|p| {
            let target = sets.iter().find(|t| t.key == p.1 && t.key != set.key && !t.columns.is_empty())?;
            let theirs = tokens(&target.columns.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(" "));
            // Words of the request that this set can't answer and that one can.
            let gain = q.iter().filter(|w| theirs.contains(w) && !own.contains(w)).count();
            (gain > 0).then_some((gain, p, target))
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.truncate(2);
    let mut wide = Offered { key: set.key, title: set.title, prepared: set.prepared, columns: set.columns.clone(), points: set.points.clone(), joined: vec![] };
    for (n, (_, point, target)) in found.into_iter().enumerate() {
        let via = set.columns.iter().find(|c| c.0 == point.0).map_or(target.title, |c| c.1.as_str());
        for c in target.columns.iter().take(25) {
            wide.columns.push((format!("j{}.{}", n + 1, c.0), format!("{via}: {}", c.1), c.2));
        }
        wide.joined.push((point.0.clone(), target.key));
    }
    wide
}

/// Keeps only the sets beside the first that the draft uses, numbers them in the order kept, and says how each is matched.
fn settle_joins(def: &mut Value, set: &Offered) {
    if set.joined.is_empty() {
        return;
    }
    let mut keys: Vec<String> = vec![];
    for part in ["columns", "filters", "sorts"] {
        keys.extend(def[part].as_array().into_iter().flatten().filter_map(|x| x["key"].as_str().map(str::to_string)));
    }
    let kept: Vec<usize> = (1..=set.joined.len()).filter(|n| keys.iter().any(|k| k.starts_with(&format!("j{n}.")))).collect();
    let moved = |key: &str| -> String {
        for (new, old) in kept.iter().enumerate() {
            if let Some(rest) = key.strip_prefix(&format!("j{old}.")) {
                return format!("j{}.{rest}", new + 1);
            }
        }
        key.to_string()
    };
    for part in ["columns", "filters", "sorts"] {
        // Looked for, never made: asking for a part that isn't there must not leave an empty one behind.
        for x in def.get_mut(part).and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(k) = x["key"].as_str().map(moved) {
                x["key"] = json!(k);
            }
        }
    }
    for end in ["x", "y"] {
        if let Some(k) = def.get("chart").and_then(|c| c[end].as_str()).map(moved) {
            def["chart"][end] = json!(k);
        }
    }
    if !kept.is_empty() {
        // Rows with nothing to match are kept, so bringing in a customer never drops an order.
        def["joins"] = kept.iter().map(|n| json!({"dataset": set.joined[n - 1].1, "left": set.joined[n - 1].0, "right": "_id", "keep_unmatched": true})).collect();
    }
}

fn pick_prompt(cands: &[&Offered], question: &str) -> (String, String) {
    let mut system = String::from(
        "You decide which one set of a company's data a request should be answered from, in Keelson, a business system. \
         Reply with the key of the set that fits best, going by what each is for. For figures added up, such as sales, spend, pay or hours \
         by customer, vendor, item, employee or month, choose the set described as being for that, not a screen that merely mentions it. \
         For a plain list of records, such as customers, vendors, items or orders, choose the screen of that name. \
         Reply none if they are asking where something is, how to do something, for advice, to change or delete anything, \
         or for anything that is not a table of their own records or figures, or if no set below fits.\n\nSets (key: name. What it is for. Its columns):\n",
    );
    for c in cands {
        let cols: Vec<&str> = c.columns.iter().take(24).map(|x| x.1.as_str()).collect();
        system.push_str(&format!("{}: {}. {}. Columns: {}\n", c.key, c.title, about(c), cols.join(", ")));
    }
    (system, question.trim().to_string())
}

const PERIODS: &[(&str, &str)] = &[
    ("today", "today"), ("yesterday", "yesterday"), ("this_week", "this week"), ("last_week", "last week"), ("this_month", "this month"), ("last_month", "last month"),
    ("this_quarter", "this quarter"), ("last_quarter", "last quarter"), ("this_year", "this year"), ("last_year", "last year"), ("last_7_days", "the last 7 days"), ("last_30_days", "the last 30 days"), ("last_12_months", "the last 12 months"),
];

/// The first and last day of a named period, counted from today. Weeks start on Monday.
pub fn period(name: &str, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let ymd = |y: i32, m: u32, d: u32| NaiveDate::from_ymd_opt(y, m, d);
    let month_end = |y: i32, m: u32| if m == 12 { ymd(y + 1, 1, 1) } else { ymd(y, m + 1, 1) }.map(|d| d - Duration::days(1));
    let back = |y: i32, m: u32, by: u32| { let n = y * 12 + m as i32 - 1 - by as i32; (n.div_euclid(12), n.rem_euclid(12) as u32 + 1) };
    let (y, m) = (today.year(), today.month());
    let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
    let q1 = (m - 1) / 3 * 3 + 1;
    Some(match name {
        "today" => (today, today),
        "yesterday" => (today - Duration::days(1), today - Duration::days(1)),
        "this_week" => (monday, monday + Duration::days(6)),
        "last_week" => (monday - Duration::days(7), monday - Duration::days(1)),
        "this_month" => (ymd(y, m, 1)?, month_end(y, m)?),
        "last_month" => { let (py, pm) = back(y, m, 1); (ymd(py, pm, 1)?, month_end(py, pm)?) }
        "this_quarter" => (ymd(y, q1, 1)?, month_end(y, q1 + 2)?),
        "last_quarter" => { let (py, pm) = back(y, q1, 3); (ymd(py, pm, 1)?, month_end(py, pm + 2)?) }
        "this_year" => (ymd(y, 1, 1)?, ymd(y, 12, 31)?),
        "last_year" => (ymd(y - 1, 1, 1)?, ymd(y - 1, 12, 31)?),
        "last_7_days" => (today - Duration::days(6), today),
        "last_30_days" => (today - Duration::days(29), today),
        "last_12_months" => { let (py, pm) = back(y, m, 11); (ymd(py, pm, 1)?, month_end(y, m)?) }
        _ => return None,
    })
}

/// Whether a request speaks of a time at all. "Per month" and the like say how to lay figures out, not when.
fn mentions_time(question: &str) -> bool {
    static LAID_OUT: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\b(per|by|each|every|a) (day|week|month|quarter|year)\b|\b(daily|weekly|monthly|quarterly|yearly|annual)\b").unwrap());
    static TIME: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\b(today|yesterday|week|month|months|quarter|year|days|recent|recently|lately|so far)\b").unwrap());
    TIME.is_match(&LAID_OUT.replace_all(question, " "))
}

/// A period named in so many words in the request itself. Read here rather than left to the model, which sometimes
/// writes dates of its own instead.
pub fn named_period(question: &str) -> Option<&'static str> {
    let q = format!(" {} ", question.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "));
    let q = q.replace(" past ", " last ").replace(" previous ", " last ").replace(" the last ", " last ").replace(" current ", " this ").replace(" thirty ", " 30 ").replace(" seven ", " 7 ").replace(" twelve ", " 12 ").replace(" year to date ", " this year ").replace(" so far this ", " this ");
    // Longest first, so "last 12 months" isn't read as something shorter.
    let mut all: Vec<&(&str, &str)> = PERIODS.iter().collect();
    all.sort_by_key(|p| std::cmp::Reverse(p.1.len()));
    all.into_iter().find(|p| q.contains(&format!(" {} ", p.1.trim_start_matches("the ")))).map(|p| p.0)
}

const TESTS: &[(&str, &str)] = &[("eq", "is"), ("ne", "is not"), ("contains", "contains"), ("starts", "starts with"), ("gt", "is above"), ("ge", "is at least"), ("lt", "is below"), ("le", "is at most"), ("empty", "is empty"), ("not_empty", "is not empty")];
const SHOWS: &[&str] = &["each", "sum", "avg", "min", "max", "count"];

fn build_prompt(set: &Offered, question: &str, today: NaiveDate) -> (String, String) {
    let mut system = format!(
        "You set up a report in Keelson, a business system, from one set of data: {}. Today is {}. You only choose columns and settings; you never see the data.\n\
         Rules:\n\
         - columns: the two to six columns that answer the request, in reading order. For a figure added up per something (sales by customer, hours by employee), show that something as each and the figure as sum. Use count to count rows. Only money and number columns can be sum, avg, min or max.\n\
         - Anything they ask to see per month uses a month column if there is one.\n\
         - period: when they name a time such as this month or last year, choose it, and set date_column to the date it applies to. Otherwise period is none. Never put a time in filters.\n\
         - filters: only for a value they name, such as a customer's name or a status, written as they wrote it. If they name none, give no filters.\n\
         - sort_by: one of your columns if they ask for an order, or the summed figure with largest_first true when they ask for top, biggest or most. Otherwise none.\n\
         - title: a short name for the report, without the word report.\n\n\
         About this data: {}.\n\n\
         Columns (key: name, kind):\n",
        set.title,
        today.format("%A %-d %B %Y"),
        about(set)
    );
    for c in &set.columns {
        system.push_str(&format!("{}: {}, {}\n", c.0, c.1, match c.2 { "money" => "money", "qty" => "number", "date" => "date", _ => "text" }));
    }
    if !set.joined.is_empty() {
        system.push_str("\nA column whose key starts with j1. or j2. belongs to the record that row points to, such as the customer of an order. Use one when they ask for something only that record holds, such as an email or a phone number.\n");
    }
    (system, question.trim().to_string())
}

fn build_shape(set: &Offered) -> Value {
    let keys: Vec<&str> = set.columns.iter().map(|c| c.0.as_str()).collect();
    let with_none = |list: Vec<&str>| -> Vec<String> { std::iter::once("none".to_string()).chain(list.into_iter().map(str::to_string)).collect() };
    let dates: Vec<&str> = set.columns.iter().filter(|c| c.2 == "date" && !c.0.contains('.')).map(|c| c.0.as_str()).collect();
    json!({
        "type": "object",
        "properties": {
            "title": {"type": "string", "maxLength": 60},
            "columns": {"type": "array", "minItems": 1, "maxItems": 8, "items": {"type": "object", "properties": {"key": {"type": "string", "enum": keys}, "show": {"type": "string", "enum": SHOWS}}, "required": ["key", "show"]}},
            "period": {"type": "string", "enum": with_none(PERIODS.iter().map(|p| p.0).collect())},
            "date_column": {"type": "string", "enum": with_none(dates)},
            "filters": {"type": "array", "maxItems": 4, "items": {"type": "object", "properties": {"key": {"type": "string", "enum": keys}, "test": {"type": "string", "enum": TESTS.iter().map(|t| t.0).collect::<Vec<_>>()}, "value": {"type": "string", "maxLength": 80}}, "required": ["key", "test", "value"]}},
            "sort_by": {"type": "string", "enum": with_none(keys.clone())},
            "largest_first": {"type": "boolean"}
        },
        "required": ["title", "columns", "period", "date_column", "filters", "sort_by", "largest_first"]
    })
}

pub struct Draft {
    /// A report definition, as the designer keeps it.
    pub definition: Value,
    /// What was set up, in words worked out here rather than taken from the model.
    pub says: String,
}

/// Turns what the model chose into a report definition. Anything that isn't one of the set's own columns, or doesn't
/// make sense for its kind, is left out, so whatever comes back is something the designer could have made.
pub fn definition(set: &Offered, chose: &Value, question: &str, today: NaiveDate) -> Option<Draft> {
    let col = |key: &str| set.columns.iter().find(|c| c.0 == key);
    let figure = |kind: &str| matches!(kind, "money" | "qty");
    let mut columns: Vec<(&str, &str, Option<&str>)> = vec![];
    for c in chose["columns"].as_array()? {
        let Some(found) = c["key"].as_str().and_then(col) else { continue };
        let agg = match c["show"].as_str().unwrap_or("each") {
            "count" => Some("count"),
            a @ ("sum" | "avg" | "min" | "max") if figure(found.2) => SHOWS.iter().copied().find(|s| *s == a),
            _ => None,
        };
        if !columns.iter().any(|x| x.0 == found.0.as_str()) && columns.len() < 8 {
            columns.push((found.0.as_str(), found.1.as_str(), agg));
        }
    }
    if columns.is_empty() {
        return None;
    }
    let label = |key: &str| col(key).map_or("", |c| c.1.as_str());
    let mut filters = vec![];
    let mut said = vec![];
    // The time they named, as two dates worked out here. It is asked again each time the report runs, so it can be moved on.
    // A period is taken from the request's own words first; the model's choice only counts if the request speaks of a time.
    let when = named_period(question).or(chose["period"].as_str().filter(|_| mentions_time(question))).and_then(|p| period(p, today).map(|d| (p, d)));
    let date_col = chose["date_column"].as_str().and_then(col).filter(|c| c.2 == "date" && !c.0.contains('.')).or_else(|| set.columns.iter().find(|c| c.2 == "date" && !c.0.contains('.')));
    if let (Some((name, (from, to))), Some(dc)) = (when, date_col) {
        filters.push(json!({"key": dc.0, "op": "between", "value": format!("{from},{to}"), "ask": true}));
        let words = PERIODS.iter().find(|p| p.0 == name).map_or(name, |p| p.1);
        said.push(if from == to { format!("for {words} ({})", fmt_date(from)) } else { format!("for {words} ({} to {})", fmt_date(from), fmt_date(to)) });
    }
    let timed = !filters.is_empty();
    for f in chose["filters"].as_array().into_iter().flatten().take(4) {
        let (Some(c), Some(test)) = (f["key"].as_str().and_then(col), f["test"].as_str().and_then(|t| TESTS.iter().find(|x| x.0 == t))) else { continue };
        // The time they named is already there as its two dates: said again as a filter it could only disagree.
        if timed && (c.2 == "date" || c.0 == "month") {
            continue;
        }
        let value = f["value"].as_str().unwrap_or("").trim();
        let blank = matches!(test.0, "empty" | "not_empty");
        let fits = match c.2 {
            "date" => chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok() && !matches!(test.0, "contains" | "starts"),
            "money" | "qty" => value.parse::<rust_decimal::Decimal>().is_ok() && !matches!(test.0, "contains" | "starts"),
            _ => !value.is_empty() && !value.eq_ignore_ascii_case("none"),
        };
        if !blank && !fits {
            continue;
        }
        // A name is rarely typed exactly as it is kept, so "is" on words looks for them anywhere.
        let op = if test.0 == "eq" && c.2 == "text" { "contains" } else { test.0 };
        filters.push(json!({"key": c.0, "op": op, "value": if blank { "" } else { value }}));
        said.push(if blank { format!("where {} {}", c.1.to_lowercase(), test.1) } else { format!("where {} {} \u{201c}{value}\u{201d}", c.1.to_lowercase(), TESTS.iter().find(|x| x.0 == op).map_or(test.1, |x| x.1)) });
    }
    let mut def = json!({
        "dataset": set.key,
        "title": chose["title"].as_str().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty()).unwrap_or_else(|| set.title.to_string()),
        "columns": columns.iter().map(|c| match c.2 { Some(a) => json!({"key": c.0, "agg": a}), None => json!({"key": c.0}) }).collect::<Vec<_>>(),
        "filters": filters,
    });
    static TOP: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\b(?:top|best|biggest|largest|highest)\s+(\d{1,3})\b").unwrap());
    static ORDERED: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\b(smallest|lowest|least|fewest|ascending|oldest|earliest|alphabetical|in order|order(ed)? by|sort(ed)? by)\b").unwrap());
    // "Top ten" is a number of rows, read from the request itself, with the largest of the figure they asked about first.
    let top = TOP.captures(question).and_then(|c| c[1].parse::<i64>().ok()).filter(|n| (1..=500).contains(n));
    let figure_shown = columns.iter().find(|c| c.2.is_some()).map(|c| c.0);
    let sort = match (chose["sort_by"].as_str().filter(|s| columns.iter().any(|c| c.0 == *s)), chose["largest_first"].as_bool().unwrap_or(false)) {
        (Some(s), true) => Some((s, true)),
        // Smallest first is only kept when they asked for an order; otherwise it is just the model filling the box in.
        (Some(s), false) if top.is_none() && ORDERED.is_match(question) => Some((s, false)),
        _ => top.and(figure_shown).map(|s| (s, true)),
    };
    if let Some((s, down)) = sort {
        def["sorts"] = json!([{"key": s, "descending": down}]);
        said.push(format!("with the {} {} first", if down { "largest" } else { "smallest" }, label(s).to_lowercase()));
    }
    if let (Some(n), true) = (top, def.get("sorts").is_some()) {
        def["limit"] = json!(n);
        said.push(format!("keeping the first {n}"));
    }
    // One thing down the side and figures added up against it draws well as a chart.
    let each: Vec<_> = columns.iter().filter(|c| c.2.is_none()).collect();
    if let ([x], Some(y)) = (each.as_slice(), columns.iter().find(|c| c.2.is_some())) {
        def["chart"] = json!({"kind": if x.0 == "month" || col(x.0).is_some_and(|c| c.2 == "date") { "line" } else { "bar" }, "x": x.0, "y": y.0});
    }
    let shown: Vec<String> = columns
        .iter()
        .map(|c| match c.2 {
            Some("sum") => format!("total {}", c.1.to_lowercase()),
            Some("avg") => format!("average {}", c.1.to_lowercase()),
            Some("min") => format!("lowest {}", c.1.to_lowercase()),
            Some("max") => format!("highest {}", c.1.to_lowercase()),
            Some(_) => format!("count of {}", c.1.to_lowercase()),
            None => c.1.to_lowercase(),
        })
        .collect();
    let mut says = format!("I have drafted a report from {}, showing {}", set.title, shown.join(", "));
    for s in said {
        says.push_str(", ");
        says.push_str(&s);
    }
    says.push('.');
    settle_joins(&mut def, set);
    if let Some(n) = def["joins"].as_array().map(Vec::len) {
        says.push_str(if n == 1 { " It brings in one related set of records." } else { " It brings in related sets of records." });
    }
    Some(Draft { definition: def, says })
}

/// Asks the model twice, each time to choose from a short fixed list: first which data, then which of its columns
/// and settings. Gives nothing when the request isn't for a table or nothing fits.
pub async fn draft(base: &str, model: &str, sets: &[Offered], question: &str, today: NaiveDate) -> Result<Option<Draft>> {
    let cands = candidates(sets, question);
    if cands.is_empty() {
        return Ok(None);
    }
    let (system, user) = pick_prompt(&cands, question);
    let keys: Vec<&str> = std::iter::once("none").chain(cands.iter().map(|c| c.key)).collect();
    let picked = chat(base, model, &system, &user, json!({"type": "object", "properties": {"set": {"type": "string", "enum": keys}}, "required": ["set"]}), 40).await?;
    let Some(set) = picked["set"].as_str().and_then(|k| cands.iter().find(|c| c.key == k)) else { return Ok(None) };
    let wide = widen(set, sets, question);
    let (system, user) = build_prompt(&wide, question, today);
    let chose = chat(base, model, &system, &user, build_shape(&wide), 500).await?;
    Ok(definition(&wide, &chose, question, today))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn periods_are_counted_from_today() {
        // Thursday 12 November 2026.
        let t = day("2026-11-12");
        for (name, from, to) in [
            ("today", "2026-11-12", "2026-11-12"), ("yesterday", "2026-11-11", "2026-11-11"), ("this_week", "2026-11-09", "2026-11-15"), ("last_week", "2026-11-02", "2026-11-08"),
            ("this_month", "2026-11-01", "2026-11-30"), ("last_month", "2026-10-01", "2026-10-31"), ("this_quarter", "2026-10-01", "2026-12-31"), ("last_quarter", "2026-07-01", "2026-09-30"),
            ("this_year", "2026-01-01", "2026-12-31"), ("last_year", "2025-01-01", "2025-12-31"), ("last_7_days", "2026-11-06", "2026-11-12"), ("last_30_days", "2026-10-14", "2026-11-12"), ("last_12_months", "2025-12-01", "2026-11-30"),
        ] {
            assert_eq!(period(name, t), Some((day(from), day(to))), "{name}");
        }
        // Round the turn of a year, and a leap day.
        assert_eq!(period("last_month", day("2027-01-15")), Some((day("2026-12-01"), day("2026-12-31"))));
        assert_eq!(period("last_quarter", day("2027-02-01")), Some((day("2026-10-01"), day("2026-12-31"))));
        assert_eq!(period("this_month", day("2028-02-10")), Some((day("2028-02-01"), day("2028-02-29"))));
        assert_eq!(period("this_week", day("2026-11-15")), Some((day("2026-11-09"), day("2026-11-15"))), "Sunday ends the week");
        assert_eq!(period("next_decade", t), None);
        assert_eq!(PERIODS.iter().filter(|p| period(p.0, t).is_none()).count(), 0, "every period offered can be worked out");
    }

    #[test]
    fn a_period_said_in_the_request_is_read_from_it() {
        for (q, p) in [("Sales this month", Some("this_month")), ("orders from the last 30 days", Some("last_30_days")), ("spend over the past 12 months by vendor", Some("last_12_months")), ("what we sold TODAY", Some("today")),
            ("hours last week, by employee", Some("last_week")), ("sales so far this year", Some("this_year")), ("the previous quarter's sales", Some("last_quarter")), ("sales by customer", None), ("customers added in October", None), ("monthly sales", None)] {
            assert_eq!(named_period(q), p, "{q}");
        }
    }

    #[test]
    fn only_requests_for_a_table_are_drafted() {
        for yes in ["I want a report that shows sales numbers for this month", "show me sales by customer", "how many orders did we take last week", "list of customers on hold", "top 10 items by quantity sold", "total spend per supplier this year", "Give me a breakdown of expenses by account", "Which customers bought the most this year", "Pipeline value by stage"] {
            assert!(wants_table(yes), "{yes}");
        }
        for no in ["How do I pay a supplier?", "Where is the aged debtors report?", "Where do I see who owes us money?", "How do I do a stocktake?", "Can I list my items on the shop?", "What is a credit note", "hello", "Why is my total wrong", "I want to get prices from three suppliers and compare them", "I need to pay a vendor"] {
            assert!(!wants_table(no), "{no}");
        }
    }

    fn sales() -> Offered {
        Offered { key: "sales_invoices", title: "Sales invoice lines", prepared: true, columns: vec![("date".into(), "Date".into(), "date"), ("month".into(), "Month".into(), "text"), ("customer".into(), "Customer".into(), "text"), ("item".into(), "Item".into(), "text"), ("qty".into(), "Quantity".into(), "qty"), ("net_base".into(), "Net, base currency".into(), "money")], points: vec![], joined: vec![] }
    }

    #[test]
    fn what_the_model_chose_becomes_an_ordinary_report() {
        let chose = json!({"title": "Sales  this month", "columns": [{"key": "customer", "show": "each"}, {"key": "net_base", "show": "sum"}, {"key": "customer", "show": "sum"}, {"key": "password", "show": "each"}],
            "period": "this_month", "date_column": "date", "filters": [{"key": "date", "test": "ge", "value": "2026-10-01"}, {"key": "month", "test": "contains", "value": "November"}, {"key": "customer", "test": "eq", "value": "Alder"}, {"key": "qty", "test": "gt", "value": "lots"}, {"key": "secret", "test": "eq", "value": "x"}, {"key": "item", "test": "eq", "value": "none"}],
            "sort_by": "net_base", "largest_first": true});
        let d = definition(&sales(), &chose, "sales by customer in the current month", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["dataset"], "sales_invoices");
        assert_eq!(d.definition["title"], "Sales this month");
        assert_eq!(d.definition["columns"], json!([{"key": "customer"}, {"key": "net_base", "agg": "sum"}]), "each column once, and only real ones");
        assert_eq!(d.definition["filters"], json!([{"key": "date", "op": "between", "value": "2026-11-01,2026-11-30", "ask": true}, {"key": "customer", "op": "contains", "value": "Alder"}]), "a value that isn't a number, or a column that isn't there, is left out");
        assert_eq!(d.definition["sorts"], json!([{"key": "net_base", "descending": true}]));
        assert_eq!(d.definition["chart"], json!({"kind": "bar", "x": "customer", "y": "net_base"}));
        assert_eq!(d.says, "I have drafted a report from Sales invoice lines, showing customer, total net, base currency, for this month (1 Nov 2026 to 30 Nov 2026), where customer contains \u{201c}Alder\u{201d}, with the largest net, base currency first.");
        // It must be something the designer itself accepts.
        let def: crate::designer::Definition = serde_json::from_value(d.definition).unwrap();
        crate::designer::compile(&def).unwrap();
        // Words can't be added up; a sort on a column that isn't shown is dropped; no period without being asked.
        let d = definition(&sales(), &json!({"title": "", "columns": [{"key": "customer", "show": "sum"}, {"key": "month", "show": "each"}], "period": "none", "date_column": "none", "filters": [], "sort_by": "qty", "largest_first": false}), "x", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["columns"], json!([{"key": "customer"}, {"key": "month"}]));
        assert_eq!(d.definition["filters"], json!([]));
        assert!(d.definition.get("sorts").is_none() && d.definition.get("chart").is_none());
        assert_eq!(d.definition["title"], "Sales invoice lines");
        assert!(definition(&sales(), &json!({"columns": [{"key": "nope", "show": "each"}]}), "x", day("2026-11-12")).is_none());
        assert!(definition(&sales(), &json!("drop table"), "x", day("2026-11-12")).is_none());
        // Top five: five rows, largest first, whatever order the model gave.
        let d = definition(&sales(), &json!({"columns": [{"key": "customer", "show": "each"}, {"key": "net_base", "show": "sum"}], "period": "none", "filters": [], "sort_by": "customer", "largest_first": false}), "Top 5 customers by sales", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["sorts"], json!([{"key": "net_base", "descending": true}]));
        assert_eq!(d.definition["limit"], 5);
        assert!(d.says.ends_with("with the largest net, base currency first, keeping the first 5."), "{}", d.says);
        // An order nobody asked for is left off.
        let d = definition(&sales(), &json!({"columns": [{"key": "customer", "show": "each"}], "period": "none", "filters": [], "sort_by": "customer", "largest_first": false}), "list of customers we sold to", day("2026-11-12")).unwrap();
        assert!(d.definition.get("sorts").is_none() && d.definition.get("limit").is_none());
        // "Per month" lays figures out by month; it doesn't mean this month, whatever the model made of it.
        let d = definition(&sales(), &json!({"columns": [{"key": "month", "show": "each"}, {"key": "net_base", "show": "sum"}], "period": "this_month", "date_column": "date", "filters": []}), "A summary of turnover per month", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["filters"], json!([]));
        // A time said in the request is used even when the model wrote dates of its own instead.
        let d = definition(&sales(), &json!({"columns": [{"key": "item", "show": "each"}], "period": "none", "filters": [{"key": "date", "test": "ge", "value": "2026-11-12"}]}), "List of what we sold this week", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["filters"], json!([{"key": "date", "op": "between", "value": "2026-11-09,2026-11-15", "ask": true}]));
    }

    #[test]
    fn related_records_are_brought_in_only_when_asked_for_and_only_if_used() {
        let mut orders = Offered { key: "screen:sales_orders", title: "Sales orders", prepared: false, columns: vec![("number".into(), "Number".into(), "text"), ("party_id".into(), "Customer".into(), "text"), ("date".into(), "Date".into(), "date"), ("total".into(), "Total".into(), "money")], points: vec![("party_id".into(), "screen:customers"), ("branch_id".into(), "screen:branches")], joined: vec![] };
        let customers = Offered { key: "screen:customers", title: "Customers", prepared: false, columns: vec![("name".into(), "Name".into(), "text"), ("email".into(), "Email".into(), "text"), ("phone".into(), "Phone".into(), "text")], points: vec![], joined: vec![] };
        let branches = Offered { key: "screen:branches", title: "Branches", prepared: false, columns: vec![("code".into(), "Code".into(), "text")], points: vec![], joined: vec![] };
        let sets = vec![customers, branches];
        // Nothing in the request needs another set.
        assert!(widen(&orders, &sets, "list of sales orders with their totals").joined.is_empty());
        // An email is only on the customer.
        let wide = widen(&orders, &sets, "list of sales orders with the customer email");
        assert_eq!(wide.joined, vec![("party_id".to_string(), "screen:customers")]);
        assert!(wide.columns.iter().any(|c| c.0 == "j1.email" && c.1 == "Customer: Email"));
        assert!(build_shape(&wide)["properties"]["columns"]["items"]["properties"]["key"]["enum"].to_string().contains("j1.email"));
        assert!(!build_shape(&wide)["properties"]["date_column"]["enum"].to_string().contains("j1."));
        let chose = json!({"title": "Orders", "columns": [{"key": "number", "show": "each"}, {"key": "j1.email", "show": "each"}], "period": "none", "date_column": "none", "filters": [{"key": "j1.name", "test": "contains", "value": "Alder"}], "sort_by": "none", "largest_first": false});
        let d = definition(&wide, &chose, "list of sales orders with the customer email", day("2026-11-12")).unwrap();
        assert_eq!(d.definition["joins"], json!([{"dataset": "screen:customers", "left": "party_id", "right": "_id", "keep_unmatched": true}]));
        assert_eq!(d.definition["columns"], json!([{"key": "number"}, {"key": "j1.email"}]));
        assert!(d.says.ends_with("It brings in one related set of records."), "{}", d.says);
        let def: crate::designer::Definition = serde_json::from_value(d.definition).unwrap();
        crate::designer::compile(&def).unwrap();
        // Offered but not used, the other set is left out of the report altogether.
        let plain = definition(&wide, &json!({"columns": [{"key": "number", "show": "each"}], "period": "none", "filters": []}), "x", day("2026-11-12")).unwrap();
        assert!(plain.definition.get("joins").is_none());
        // A set the person isn't offered can't be brought in, whatever the order points at.
        orders.points = vec![("party_id".into(), "screen:secret")];
        assert!(widen(&orders, &sets, "orders with the customer email").joined.is_empty());
    }

    #[test]
    fn the_likeliest_data_comes_first_and_the_model_is_held_to_it() {
        let sets = vec![
            Offered { key: "screen:items", title: "Items", prepared: false, columns: vec![("sku".into(), "SKU".into(), "text"), ("name".into(), "Name".into(), "text")], points: vec![], joined: vec![] },
            sales(),
            Offered { key: "screen:sales_orders", title: "Sales orders", prepared: false, columns: vec![("number".into(), "Number".into(), "text"), ("date".into(), "Date".into(), "date"), ("total".into(), "Total".into(), "money")], points: vec![], joined: vec![] },
            Offered { key: "empty", title: "Sales nothing", prepared: true, columns: vec![], points: vec![], joined: vec![] },
        ];
        let c = candidates(&sets, "sales by customer this month");
        assert_eq!(c[0].key, "sales_invoices");
        assert!(c.iter().all(|s| s.key != "empty"));
        let shape = build_shape(&sales());
        assert_eq!(shape["properties"]["columns"]["items"]["properties"]["key"]["enum"], json!(["date", "month", "customer", "item", "qty", "net_base"]));
        assert_eq!(shape["properties"]["date_column"]["enum"], json!(["none", "date"]));
        let (system, _) = build_prompt(&sales(), "x", day("2026-11-12"));
        assert!(system.contains("Today is Thursday 12 November 2026"));
    }
}
