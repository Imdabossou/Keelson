//! A printed page laid out by hand. The page is a stack of bands: one at the top and one at the foot of every page,
//! one before and after each group of rows, one for each row, and one at the end. Each band holds words, fields and
//! lines at places of the designer's choosing. This module only arranges and draws: the rows come from a report
//! that has already been run under the rights of whoever asked, so a layout can show nothing its report couldn't.
use crate::documents::{fmt_date, fmt_money};
use crate::error::{Result, rule};
use crate::pdf::{Jpeg, Pdf, width, wrap};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

fn nine() -> f32 {
    9.0
}

fn margin() -> f32 {
    36.0
}

#[derive(Deserialize, Clone, Debug)]
pub struct Item {
    /// `text`, `field`, `line` or `logo`.
    pub kind: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub text: String,
    /// For a field: a column of the report as `c0`, `c1`…, or `@title`, `@company`, `@date`, `@page`, `@count`.
    #[serde(default)]
    pub key: String,
    #[serde(default = "nine")]
    pub size: f32,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub align: String,
    /// Words that need more lines than the box has are given them: the band gets taller for that row, and
    /// whatever sits below the box moves down with it. Not at the top or foot of the page, which stay one size.
    #[serde(default)]
    pub grow: bool,
}

#[derive(Deserialize, Clone, Default, Debug)]
pub struct Band {
    #[serde(default)]
    pub height: f32,
    #[serde(default)]
    pub items: Vec<Item>,
}

#[derive(Deserialize, Clone, Default, Debug)]
pub struct Bands {
    #[serde(default)]
    pub page_header: Band,
    /// Once, before the first row: who a document is for, or an opening note.
    #[serde(default)]
    pub report_header: Band,
    #[serde(default)]
    pub group_header: Band,
    #[serde(default)]
    pub detail: Band,
    #[serde(default)]
    pub group_footer: Band,
    #[serde(default)]
    pub report_footer: Band,
    #[serde(default)]
    pub page_footer: Band,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Layout {
    #[serde(default)]
    pub landscape: bool,
    #[serde(default = "margin")]
    pub margin: f32,
    #[serde(default)]
    pub bands: Bands,
}

const SPECIAL: [&str; 5] = ["@title", "@company", "@date", "@page", "@count"];

impl Layout {
    pub fn page(&self) -> (f32, f32) {
        if self.landscape { (842.0, 595.0) } else { (595.0, 842.0) }
    }

    fn all(&self) -> [(&'static str, &Band); 7] {
        let b = &self.bands;
        [("The top of each page", &b.page_header), ("The start", &b.report_header), ("The group heading", &b.group_header), ("The row", &b.detail), ("The group total", &b.group_footer), ("The end of the report", &b.report_footer), ("The foot of each page", &b.page_footer)]
    }

    /// The same layout with each field naming its column by where it comes in the report, as the rows do.
    /// A layout is kept with the report's own names for its columns, so adding or removing one never points
    /// a field at the wrong column.
    pub fn placed(&self, column_keys: &[&str], extras: &[&str]) -> Result<Layout> {
        let mut l = self.clone();
        let b = &mut l.bands;
        for band in [&mut b.page_header, &mut b.report_header, &mut b.group_header, &mut b.detail, &mut b.group_footer, &mut b.report_footer, &mut b.page_footer] {
            for i in band.items.iter_mut().filter(|i| i.kind == "field" && !i.key.starts_with('@')) {
                let n = column_keys.iter().position(|k| *k == i.key).ok_or_else(|| crate::error::AppError::Rule("The page shows a column that is no longer in the report. Take it off the page, or put the column back.".into()))?;
                i.key = format!("c{n}");
            }
        }
        l.check(column_keys.len(), extras)?;
        Ok(l)
    }

    /// Checked before a layout is saved or drawn, so a page can always be made from it.
    /// `extras` are the other things this page may show by name, such as a document's number or its customer.
    pub fn check(&self, columns: usize, extras: &[&str]) -> Result<()> {
        let (pw, ph) = self.page();
        if !self.margin.is_finite() || !(0.0..=120.0).contains(&self.margin) {
            return rule("The page margin is between 0 and 120 points.");
        }
        let (inner_w, inner_h) = (pw - 2.0 * self.margin, ph - 2.0 * self.margin);
        let mut fixed = 0.0;
        for (name, band) in self.all() {
            if !band.height.is_finite() || band.height < 0.0 || band.height > inner_h {
                return rule(format!("{name} is taller than the page."));
            }
            if band.items.len() > 200 {
                return rule(format!("{name} holds more than 200 things."));
            }
            for i in &band.items {
                if ![i.x, i.y, i.w, i.h, i.size].iter().all(|n| n.is_finite()) || i.x < 0.0 || i.y < 0.0 || i.w < 0.0 || i.h < 0.0 || i.x + i.w > inner_w + 0.5 || i.y + i.h > band.height + 0.5 {
                    return rule(format!("{name} has something placed outside it."));
                }
                match i.kind.as_str() {
                    "line" | "logo" => {}
                    "text" | "field" => {
                        if !(5.0..=48.0).contains(&i.size) {
                            return rule("Text is between 5 and 48 points.");
                        }
                        if i.text.chars().count() > 500 {
                            return rule("A piece of text on the page is at most 500 characters.");
                        }
                        let known = SPECIAL.contains(&i.key.as_str()) || i.key.strip_prefix('@').is_some_and(|k| extras.contains(&k)) || i.key.strip_prefix('c').and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n < columns);
                        if i.kind == "field" && !known {
                            return rule("The page shows a column that is no longer in the report. Take it off the page, or put the column back.");
                        }
                    }
                    _ => return rule("A page holds text, fields, lines and the logo."),
                }
                if !matches!(i.align.as_str(), "" | "left" | "right" | "center") {
                    return rule("Text sits to the left, the right or the centre.");
                }
            }
        }
        for band in [&self.bands.page_header, &self.bands.page_footer] {
            fixed += band.height;
        }
        let tallest = [&self.bands.report_header, &self.bands.group_header, &self.bands.detail, &self.bands.group_footer, &self.bands.report_footer].iter().map(|b| b.height).fold(0.0, f32::max);
        if fixed + tallest > inner_h {
            return rule("The top and foot of the page leave no room for the rows between them.");
        }
        if self.bands.detail.height < 1.0 && self.bands.group_footer.height < 1.0 && self.bands.report_footer.height < 1.0 {
            return rule("Give the row, a total or the end of the report some height, or the page has nothing to show.");
        }
        Ok(())
    }
}

/// One mark on a page, placed from its top left corner.
#[derive(Debug, Clone, PartialEq)]
pub enum Draw {
    Text { x: f32, y: f32, s: String, size: f32, bold: bool },
    Line { x1: f32, y1: f32, x2: f32, y2: f32 },
    Logo { x: f32, y: f32, w: f32, h: f32 },
}

/// What the page is made from: the report's columns as (key, label, kind), its rows, and the words around them.
pub struct Source<'a> {
    pub columns: &'a [(String, String, String)],
    pub rows: &'a [Value],
    /// The column whose change starts a new group, if the report is grouped.
    pub group: Option<&'a str>,
    pub title: &'a str,
    pub company: &'a str,
    pub date: &'a str,
    /// Other things the page may show by name, as (name, what it says): a document's number, its customer, its totals.
    pub extras: &'a [(String, String)],
    /// Words that must be on every page whatever the design, such as that a document is only a draft. Left blank
    /// for none. A design that places `@doc.notice` itself decides where they go.
    pub notice: &'a str,
}

fn dec(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => n.to_string().parse().ok(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn shown(v: &Value, kind: &str) -> String {
    match (v, kind) {
        (Value::Null, _) => String::new(),
        (v, "money") => dec(v).map(|d| fmt_money(d, 2)).unwrap_or_default(),
        (v, "qty" | "ratio") => dec(v).map(|d| d.normalize().to_string()).unwrap_or_default(),
        (Value::String(s), "date") => chrono::NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").map(fmt_date).unwrap_or_else(|_| s.clone()),
        (Value::String(s), _) => s.clone(),
        (v, _) => v.to_string(),
    }
}

/// What a band is being drawn for: a row, and where it is a total, the sums and the count behind it.
struct Around<'r, 's> {
    row: Option<&'r Value>,
    sums: Option<(&'s BTreeMap<&'r str, Decimal>, usize)>,
    page: Option<(usize, usize)>,
}

/// The pages so far, and how far down the current one the rows have reached.
struct Flow<'r> {
    pages: Vec<Vec<Draw>>,
    /// The first row on each page, for anything at the top or foot that shows a column.
    firsts: Vec<Option<&'r Value>>,
    y: f32,
    top: f32,
    limit: f32,
    left: f32,
}

impl<'r> Flow<'r> {
    /// `with` is the height of whatever must come on the same page straight after: a heading is never left
    /// alone at the foot of a page with its first row over the leaf.
    fn put(&mut self, b: &Band, with: f32, src: &Source, a: &Around<'r, '_>) {
        if b.height <= 0.0 {
            return;
        }
        let set = set(b, src, a, Some(self.limit - self.top));
        if self.y + set.height + with > self.limit + 0.01 && self.y > self.top {
            self.pages.push(vec![]);
            self.firsts.push(a.row);
            self.y = self.top;
        }
        band(self.pages.last_mut().expect("always a page"), b, &set, self.left, self.y);
        self.y += set.height;
    }
}

fn value(i: &Item, src: &Source, a: &Around) -> String {
    match i.key.as_str() {
        "@title" => src.title.to_string(),
        "@company" => src.company.to_string(),
        "@date" => src.date.to_string(),
        "@page" => a.page.map(|(n, of)| format!("Page {n} of {of}")).unwrap_or_default(),
        "@count" => a.sums.map(|(_, n)| n.to_string()).unwrap_or_else(|| src.rows.len().to_string()),
        key if key.starts_with('@') => src.extras.iter().find(|e| e.0 == key[1..]).map(|e| e.1.clone()).unwrap_or_default(),
        key => {
            let Some((_, _, kind)) = src.columns.iter().find(|c| c.0 == key) else { return String::new() };
            // In a total, a figure is the sum of its rows; anything else is what the last row said.
            if let Some((sums, _)) = a.sums
                && matches!(kind.as_str(), "money" | "qty")
            {
                return shown(&Value::String(sums.get(key).copied().unwrap_or_default().to_string()), kind);
            }
            a.row.map(|r| shown(&r[key], kind)).unwrap_or_default()
        }
    }
}

/// Cuts a line to the room it has, ending in a mark that says there was more.
fn fit(s: &str, max: f32, size: f32, bold: bool) -> String {
    if width(s, size, bold) <= max {
        return s.to_string();
    }
    let mut out: String = s.to_string();
    while !out.is_empty() && width(&format!("{out}…"), size, bold) > max {
        out.pop();
    }
    format!("{}…", out.trim_end())
}

/// A band as it prints for one row: each thing's words set into lines, how far each has moved down to make
/// room for what grew above it, and how tall the band came out.
struct Set {
    lines: Vec<Vec<String>>,
    down: Vec<f32>,
    height: f32,
}

/// `most` is the tallest the band may become, or nothing where it may not grow at all.
fn set(b: &Band, src: &Source, a: &Around, most: Option<f32>) -> Set {
    let n = b.items.len();
    let step = |i: &Item| i.size * 1.25;
    let room = |i: &Item| ((i.h / step(i)).floor() as usize).max(1);
    let grows = |i: &Item| i.grow && most.is_some() && matches!(i.kind.as_str(), "text" | "field");
    let mut lines: Vec<Vec<String>> = b
        .items
        .iter()
        .map(|i| {
            if !matches!(i.kind.as_str(), "text" | "field") {
                return vec![];
            }
            let s = if i.kind == "field" { value(i, src, a) } else { i.text.clone() };
            if s.trim().is_empty() {
                return vec![];
            }
            // A box tall enough for several lines wraps into them; otherwise the words are cut to fit.
            let mut l = if room(i) > 1 || grows(i) { wrap(&s, i.w, i.size, i.bold) } else { vec![s] };
            if !grows(i) {
                l.truncate(room(i));
            }
            l
        })
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|x, y| b.items[*x].y.total_cmp(&b.items[*y].y));
    let mut cut = vec![false; n];
    loop {
        let extra: Vec<f32> = b.items.iter().zip(&lines).map(|(i, l)| l.len().saturating_sub(room(i)) as f32 * step(i)).collect();
        let mut down = vec![0.0f32; n];
        for (at, &j) in order.iter().enumerate() {
            // Whatever starts below the foot of a box that grew moves down by as much, and so on down the band.
            down[j] = order[..at].iter().filter(|&&i| extra[i] > 0.0 && b.items[i].y + b.items[i].h <= b.items[j].y + 0.5).map(|&i| down[i] + extra[i]).fold(0.0, f32::max);
        }
        let height = b.height + (0..n).map(|i| down[i] + extra[i]).fold(0.0, f32::max);
        // Taller than a whole page can't be printed: the longest piece loses lines until it can.
        let longest = (0..n).filter(|&i| extra[i] > 0.0).max_by_key(|&i| lines[i].len());
        match (most, longest) {
            (Some(m), Some(i)) if height > m + 0.01 => {
                lines[i].pop();
                cut[i] = true;
            }
            _ => {
                for i in (0..n).filter(|&i| cut[i]) {
                    if let Some(last) = lines[i].last_mut() {
                        last.push('…');
                    }
                }
                return Set { lines, down, height };
            }
        }
    }
}

fn band(out: &mut Vec<Draw>, b: &Band, set: &Set, left: f32, top: f32) {
    for (n, i) in b.items.iter().enumerate() {
        let (x, y) = (left + i.x, top + i.y + set.down[n]);
        match i.kind.as_str() {
            "line" => out.push(if i.w >= i.h { Draw::Line { x1: x, y1: y, x2: x + i.w, y2: y } } else { Draw::Line { x1: x, y1: y, x2: x, y2: y + i.h } }),
            "logo" => out.push(Draw::Logo { x, y, w: i.w, h: i.h }),
            _ => {
                let step = i.size * 1.25;
                for (n, line) in set.lines[n].iter().enumerate() {
                    let line = if line.ends_with('…') { format!("{}…", fit(line.trim_end_matches('…'), i.w - width("…", i.size, i.bold), i.size, i.bold).trim_end_matches('…')) } else { fit(line, i.w, i.size, i.bold) };
                    let wide = width(&line, i.size, i.bold);
                    let at = match i.align.as_str() {
                        "right" => x + i.w - wide,
                        "center" => x + (i.w - wide) / 2.0,
                        _ => x,
                    };
                    out.push(Draw::Text { x: at, y: y + i.size + n as f32 * step, s: line, size: i.size, bold: i.bold });
                }
            }
        }
    }
}

/// Arranges the rows onto pages. Nothing here touches the database or the file: it only says what goes where.
pub fn lay_out(l: &Layout, src: &Source) -> Vec<Vec<Draw>> {
    let (_, ph) = l.page();
    let b = &l.bands;
    let top = l.margin + b.page_header.height;
    let limit = ph - l.margin - b.page_footer.height;
    let figures: Vec<&str> = src.columns.iter().filter(|c| matches!(c.2.as_str(), "money" | "qty")).map(|c| c.0.as_str()).collect();
    let mut f = Flow { pages: vec![vec![]], firsts: vec![src.rows.first()], y: top, top, limit, left: l.margin };
    f.put(&b.report_header, 0.0, src, &Around { row: src.rows.first(), sums: None, page: None });
    let mut grand: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut part: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut in_group = 0usize;
    let group_of = |r: &Value| src.group.map(|g| r[g].to_string());
    let mut current: Option<String> = None;
    let mut last: Option<&Value> = None;
    for row in src.rows {
        let g = group_of(row);
        if src.group.is_some() && (last.is_none() || current != g) {
            if let Some(prev) = last {
                f.put(&b.group_footer, 0.0, src, &Around { row: Some(prev), sums: Some((&part, in_group)), page: None });
                part.clear();
                in_group = 0;
            }
            f.put(&b.group_header, b.detail.height, src, &Around { row: Some(row), sums: None, page: None });
            current = g;
        }
        f.put(&b.detail, 0.0, src, &Around { row: Some(row), sums: None, page: None });
        for k in &figures {
            let v = dec(&row[*k]).unwrap_or_default();
            *grand.entry(k).or_default() += v;
            *part.entry(k).or_default() += v;
        }
        in_group += 1;
        last = Some(row);
    }
    if let (Some(prev), true) = (last, src.group.is_some()) {
        f.put(&b.group_footer, 0.0, src, &Around { row: Some(prev), sums: Some((&part, in_group)), page: None });
    }
    f.put(&b.report_footer, 0.0, src, &Around { row: None, sums: Some((&grand, src.rows.len())), page: None });
    let (mut pages, firsts) = (f.pages, f.firsts);
    // The top and foot go on last, once it is known how many pages there are.
    let total = pages.len();
    for (n, page) in pages.iter_mut().enumerate() {
        let a = Around { row: firsts[n], sums: None, page: Some((n + 1, total)) };
        band(page, &b.page_header, &set(&b.page_header, src, &a, None), l.margin, l.margin);
        // What must be said is said on every page, unless the design has given it a place of its own.
        let placed = l.all().iter().any(|(_, band)| band.items.iter().any(|i| i.key == "@doc.notice"));
        if !src.notice.is_empty() && !placed {
            // The margin holds as many lines as it has room for, and the smallest size that can still be read holds most.
            let (wide, room) = (l.page().0 - 2.0 * l.margin, (l.margin - 6.0).max(12.0));
            let lines_at = |size: f32| crate::pdf::wrap(src.notice, wide, size, true);
            let size = [8.0, 7.0, 6.0].into_iter().find(|s| lines_at(*s).len() as f32 * (s + 1.0) <= room).unwrap_or(6.0);
            let mut lines = lines_at(size);
            let most = ((room / (size + 1.0)) as usize).max(1);
            if lines.len() > most {
                let rest = lines.split_off(most - 1).join(" ");
                lines.push(fit(&rest, wide, size, true));
            }
            let first = room - (lines.len() - 1) as f32 * (size + 1.0);
            for (n, s) in lines.into_iter().enumerate() {
                page.push(Draw::Text { x: l.margin, y: first + n as f32 * (size + 1.0), s, size, bold: true });
            }
        }
        band(page, &b.page_footer, &set(&b.page_footer, src, &a, None), l.margin, ph - l.margin - b.page_footer.height);
    }
    pages
}

/// The pages as a file.
pub fn to_pdf(l: &Layout, src: &Source, logo: Option<Jpeg>) -> Vec<u8> {
    to_pdf_many(l, std::slice::from_ref(src), logo)
}

/// Several documents on the same layout in one file, each starting on a new page and numbering its own pages:
/// a payslip for each person in a pay run.
pub fn to_pdf_many(l: &Layout, srcs: &[Source], logo: Option<Jpeg>) -> Vec<u8> {
    let (pw, ph) = l.page();
    let mut pdf = Pdf::sized(srcs.first().map_or("", |s| s.title), pw, ph);
    if let Some(j) = logo {
        pdf.set_logo(j);
    }
    let pages: Vec<Vec<Draw>> = srcs.iter().flat_map(|s| lay_out(l, s)).collect();
    for (n, page) in pages.iter().enumerate() {
        if n > 0 {
            pdf.new_page();
        }
        for d in page {
            match d {
                Draw::Text { x, y, s, size, bold } => pdf.text(*x, *y, s, *size, *bold),
                Draw::Line { x1, y1, x2, y2 } => pdf.line(*x1, *y1, *x2, *y2, 0.7),
                Draw::Logo { x, y, w, h } => {
                    pdf.logo(*x, *y, *w, *h);
                }
            }
        }
    }
    pdf.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_notice_is_said_in_full_in_the_margin() {
        let l: Layout = serde_json::from_value(serde_json::json!({"bands": {}})).unwrap();
        let notice = "In GBP, for VAT: 1,234.56 net at 20%, VAT 246.91; 100.00 net at 5%, VAT 5.00. Total VAT 251.91. Reverse charge: you, the customer, must account for the VAT of 100.00 EUR to the tax authority. It is not included in the total.";
        let pages = lay_out(&l, &Source { columns: &[], rows: &[], group: None, title: "", company: "", date: "", extras: &[], notice });
        let said: Vec<(String, f32)> = pages[0].iter().filter_map(|d| if let Draw::Text { s, y, .. } = d { Some((s.clone(), *y)) } else { None }).collect();
        assert_eq!(said.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>().join(" "), notice);
        assert!(said.iter().all(|(_, y)| *y > 0.0 && *y < l.margin), "{said:?}");
    }
    use serde_json::json;

    fn cols() -> Vec<(String, String, String)> {
        vec![("c0".into(), "Customer".into(), "text".into()), ("c1".into(), "Invoice".into(), "text".into()), ("c2".into(), "Net".into(), "money".into())]
    }

    fn layout(v: Value) -> Layout {
        serde_json::from_value(v).unwrap()
    }

    fn basic() -> Layout {
        layout(json!({"bands": {
            "page_header": {"height": 40, "items": [{"kind":"field","key":"@title","x":0,"y":0,"w":300,"h":16,"size":14,"bold":true}, {"kind":"line","x":0,"y":38,"w":523,"h":0}]},
            "group_header": {"height": 20, "items": [{"kind":"field","key":"c0","x":0,"y":2,"w":200,"h":14,"bold":true}]},
            "detail": {"height": 100, "items": [{"kind":"field","key":"c1","x":10,"y":2,"w":100,"h":12}, {"kind":"field","key":"c2","x":400,"y":2,"w":100,"h":12,"align":"right"}]},
            "group_footer": {"height": 20, "items": [{"kind":"text","text":"Group total","x":300,"y":2,"w":90,"h":12}, {"kind":"field","key":"c2","x":400,"y":2,"w":100,"h":12,"align":"right","bold":true}, {"kind":"field","key":"@count","x":0,"y":2,"w":40,"h":12}]},
            "report_footer": {"height": 20, "items": [{"kind":"field","key":"c2","x":400,"y":2,"w":100,"h":12,"align":"right","bold":true}]},
            "page_footer": {"height": 20, "items": [{"kind":"field","key":"@page","x":0,"y":4,"w":200,"h":12}]}
        }}))
    }

    #[test]
    fn money_owed_the_other_way_has_one_minus() {
        assert_eq!(shown(&json!("-1234.5"), "money"), "-1,234.50");
        assert_eq!(shown(&json!(-0.001), "money"), "0.00");
    }

    fn rows() -> Vec<Value> {
        let mut r = vec![];
        for i in 0..9 {
            r.push(json!({"c0": if i < 4 { "Alder" } else { "Brook" }, "c1": format!("INV-{i}"), "c2": format!("{}.50", 100 * (i + 1))}));
        }
        r
    }

    fn texts(page: &[Draw]) -> Vec<String> {
        page.iter().filter_map(|d| if let Draw::Text { s, .. } = d { Some(s.clone()) } else { None }).collect()
    }

    #[test]
    fn rows_flow_onto_pages_with_groups_totalled_and_pages_numbered() {
        let (l, c, r) = (basic(), cols(), rows());
        l.check(c.len(), &[]).unwrap();
        let src = Source { columns: &c, rows: &r, group: Some("c0"), title: "Sales", company: "Harbour", date: "1 Jan 2026", extras: &[], notice: "" };
        let pages = lay_out(&l, &src);
        // 770 points of page, less 40 at the top and 20 at the foot: 710 for rows of 100 with headings and totals of 20.
        assert_eq!(pages.len(), 2, "{pages:?}");
        let all: Vec<String> = pages.iter().flat_map(|p| texts(p)).collect();
        for i in 0..9 {
            assert_eq!(all.iter().filter(|t| **t == format!("INV-{i}")).count(), 1, "each row once");
        }
        // Groups: 100.50+200.50+300.50+400.50 and the other five; then everything.
        assert!(all.contains(&"1,002.00".to_string()), "{all:?}");
        assert!(all.contains(&"3,502.50".to_string()), "{all:?}");
        assert!(all.contains(&"4,504.50".to_string()), "{all:?}");
        assert!(all.contains(&"4".to_string()) && all.contains(&"5".to_string()), "how many rows in each group");
        assert_eq!(all.iter().filter(|t| *t == "Alder").count(), 1, "a group's heading comes once");
        assert_eq!(all.iter().filter(|t| *t == "Sales").count(), 2, "the top of the page is on every page");
        assert!(texts(&pages[0]).contains(&"Page 1 of 2".to_string()) && texts(&pages[1]).contains(&"Page 2 of 2".to_string()));
        // Nothing is drawn below the foot of the page or above the top.
        for p in &pages {
            for d in p {
                if let Draw::Text { y, .. } = d {
                    assert!(*y > 36.0 && *y < 842.0 - 36.0, "{d:?}");
                }
            }
        }
        // A figure set to the right ends where its box ends.
        let Some(Draw::Text { x, s, size, bold, .. }) = pages[0].iter().find(|d| matches!(d, Draw::Text { s, .. } if s == "100.50")) else { panic!() };
        assert!((x + width(s, *size, *bold) - (36.0 + 500.0)).abs() < 0.01);
        assert!(to_pdf(&l, &src, None).starts_with(b"%PDF"));
    }

    #[test]
    fn a_group_heading_is_never_left_at_the_foot_of_a_page_without_a_row() {
        let (mut l, c, r) = (basic(), cols(), rows());
        // 710 points for rows: the first group takes 20 + 4 x 160 + 20 = 680, leaving room for a heading but not a row.
        l.bands.detail.height = 160.0;
        let pages = lay_out(&l, &Source { columns: &c, rows: &r, group: Some("c0"), title: "Sales", company: "", date: "", extras: &[], notice: "" });
        assert!(!texts(&pages[0]).contains(&"Brook".to_string()), "{:?}", texts(&pages[0]));
        let second = texts(&pages[1]);
        assert!(second.contains(&"Brook".to_string()) && second.contains(&"INV-4".to_string()));
    }

    #[test]
    fn a_document_shows_its_own_details_once_and_what_must_be_said_on_every_page() {
        let c = vec![("c0".to_string(), "Description".to_string(), "text".to_string())];
        let r: Vec<Value> = (0..30).map(|i| json!({"c0": format!("Line {i}")})).collect();
        let l = layout(json!({"bands": {
            "page_header": {"height": 30, "items": [{"kind":"field","key":"@doc.title","x":0,"y":0,"w":200,"h":16,"size":14}]},
            "report_header": {"height": 60, "items": [{"kind":"field","key":"@doc.address","x":0,"y":0,"w":200,"h":50}]},
            "detail": {"height": 40, "items": [{"kind":"field","key":"c0","x":0,"y":0,"w":200,"h":12}]},
            "report_footer": {"height": 20, "items": [{"kind":"field","key":"@doc.total","x":300,"y":0,"w":100,"h":12,"align":"right"}]}}}));
        l.check(1, &["doc.title", "doc.address", "doc.total"]).unwrap();
        assert!(l.check(1, &["doc.title"]).is_err(), "a page can only show what the document has");
        let extras = vec![("doc.title".to_string(), "Invoice".to_string()), ("doc.address".to_string(), "1 Quay Street\nHarbour Town\nHT1 1AA".to_string()), ("doc.total".to_string(), "1,234.50".to_string())];
        let pages = lay_out(&l, &Source { columns: &c, rows: &r, group: None, title: "Invoice", company: "", date: "", extras: &extras, notice: "DRAFT: this document has not been issued." });
        assert!(pages.len() > 1);
        let all: Vec<String> = pages.iter().flat_map(|p| texts(p)).collect();
        assert_eq!(all.iter().filter(|t| *t == "Invoice").count(), pages.len(), "the top of the page is on each");
        for line in ["1 Quay Street", "Harbour Town", "HT1 1AA"] {
            assert_eq!(all.iter().filter(|t| *t == line).count(), 1, "an address is set out line by line, once: {line}");
        }
        assert!(texts(&pages[0]).contains(&"1 Quay Street".to_string()));
        assert_eq!(all.iter().filter(|t| *t == "1,234.50").count(), 1);
        assert!(texts(pages.last().unwrap()).contains(&"1,234.50".to_string()), "the total comes after the last line");
        assert_eq!(all.iter().filter(|t| t.starts_with("DRAFT")).count(), pages.len(), "and a draft says so on every page, whatever the design");
    }

    #[test]
    fn a_report_with_no_rows_still_makes_one_page() {
        let (l, c) = (basic(), cols());
        let pages = lay_out(&l, &Source { columns: &c, rows: &[], group: Some("c0"), title: "Sales", company: "", date: "", extras: &[], notice: "" });
        assert_eq!(pages.len(), 1);
        assert!(texts(&pages[0]).contains(&"0.00".to_string()), "the total of nothing");
    }

    #[test]
    fn long_words_are_cut_to_their_box_and_tall_boxes_wrap() {
        let c = cols();
        let r = vec![json!({"c0": "A very long customer name that will not fit in a narrow box at all", "c1": "x", "c2": "1"})];
        let l = layout(json!({"bands": {"detail": {"height": 60, "items": [{"kind":"field","key":"c0","x":0,"y":0,"w":80,"h":12}, {"kind":"field","key":"c0","x":100,"y":0,"w":80,"h":40}]}}}));
        l.check(3, &[]).unwrap();
        let pages = lay_out(&l, &Source { columns: &c, rows: &r, group: None, title: "", company: "", date: "", extras: &[], notice: "" });
        let t = texts(&pages[0]);
        assert!(t[0].ends_with('…') && width(&t[0], 9.0, false) <= 80.0);
        assert_eq!(t.len(), 1 + 3, "three lines fit in forty points: {t:?}");
        assert!(t.iter().all(|x| width(x, 9.0, false) <= 80.0));
    }

    #[test]
    fn a_box_that_grows_takes_the_lines_it_needs_and_moves_what_is_below_it() {
        let c = vec![("c0".to_string(), "Description".to_string(), "text".to_string()), ("c1".to_string(), "Amount".to_string(), "money".to_string())];
        let long = "A very long description of the work that was done which will not fit on one line of a narrow column";
        let r = vec![json!({"c0": "Short", "c1": "1"}), json!({"c0": long, "c1": "2"}), json!({"c0": "After", "c1": "3"})];
        let l = layout(json!({"bands": {
            "detail": {"height": 16, "items": [{"kind":"field","key":"c0","x":0,"y":2,"w":120,"h":12,"grow":true}, {"kind":"field","key":"c1","x":400,"y":2,"w":100,"h":12,"align":"right"}]},
            "report_footer": {"height": 60, "items": [{"kind":"field","key":"@doc.notes","x":0,"y":0,"w":120,"h":12,"grow":true}, {"kind":"text","text":"Beside","x":300,"y":0,"w":100,"h":12},
                {"kind":"line","x":0,"y":20,"w":500,"h":0}, {"kind":"text","text":"Below","x":0,"y":30,"w":100,"h":12}]},
            "page_footer": {"height": 20, "items": [{"kind":"text","text":long,"x":0,"y":0,"w":120,"h":12,"grow":true}]}}}));
        l.check(2, &["doc.notes"]).unwrap();
        let extras = vec![("doc.notes".to_string(), format!("First line\nSecond line\n{long}"))];
        let pages = lay_out(&l, &Source { columns: &c, rows: &r, group: None, title: "", company: "", date: "", extras: &extras, notice: "" });
        assert_eq!(pages.len(), 1);
        let at = |want: &str| pages[0].iter().find_map(|d| if let Draw::Text { s, y, .. } = d { (s == want).then_some(*y) } else { None }).unwrap_or_else(|| panic!("{want} is on the page: {:?}", texts(&pages[0])));
        let step = 9.0 * 1.25;
        let words: Vec<String> = texts(&pages[0]);
        // Nothing of the long description is lost, and no line is wider than its box.
        let said: Vec<&str> = words.iter().skip_while(|t| *t != "Short").skip(2).take_while(|t| *t != "2.00").map(|t| t.as_str()).collect();
        assert_eq!(said.join(" "), long, "{words:?}");
        assert!(said.len() > 2 && said.iter().all(|t| width(t, 9.0, false) <= 120.0));
        // The row is as much taller as the lines it gained, so the next row starts that much lower.
        assert!((at("After") - at("Short") - (32.0 + (said.len() - 1) as f32 * step)).abs() < 0.01);
        // A figure beside it stays level with its first line.
        assert!((at("2.00") - at(said[0])).abs() < 0.01);
        // In the footer the notes keep their own line breaks; what is beside them stays put and what is below moves.
        assert!((at("Second line") - at("First line") - step).abs() < 0.01);
        assert!((at("Beside") - at("First line")).abs() < 0.01);
        let lines_of_notes = 2 + said.len();
        assert!((at("Below") - at("First line") - (30.0 + (lines_of_notes - 1) as f32 * step)).abs() < 0.01);
        let Some(Draw::Line { y1, .. }) = pages[0].iter().find(|d| matches!(d, Draw::Line { .. })) else { panic!() };
        assert!((y1 - (at("First line") - 9.0) - (20.0 + (lines_of_notes - 1) as f32 * step)).abs() < 0.01, "a line under the notes moves with them");
        // The foot of the page never grows: it is cut to its one line.
        assert!(words.last().unwrap().ends_with('…'));
    }

    #[test]
    fn a_box_that_would_grow_past_a_whole_page_is_cut_with_a_mark() {
        let c = vec![("c0".to_string(), "Description".to_string(), "text".to_string())];
        let r = vec![json!({"c0": "word ".repeat(4000)})];
        let l = layout(json!({"bands": {"page_header": {"height": 30}, "detail": {"height": 16, "items": [{"kind":"field","key":"c0","x":0,"y":2,"w":200,"h":12,"grow":true}]}}}));
        let pages = lay_out(&l, &Source { columns: &c, rows: &r, group: None, title: "", company: "", date: "", extras: &[], notice: "" });
        assert_eq!(pages.len(), 1);
        let t = texts(&pages[0]);
        assert!(t.last().unwrap().ends_with('…'), "{:?}", t.last());
        for d in &pages[0] {
            if let Draw::Text { y, s, .. } = d {
                assert!(*y <= 842.0 - 36.0 + 0.01 && width(s, 9.0, false) <= 200.0 + 0.01, "{d:?}");
            }
        }
    }

    #[test]
    fn a_layout_that_cannot_make_a_page_is_refused() {
        for bad in [
            json!({"bands": {"detail": {"height": 20, "items": [{"kind":"field","key":"c7","x":0,"y":0,"w":50,"h":10}]}}}),
            json!({"bands": {"detail": {"height": 20, "items": [{"kind":"field","key":"password","x":0,"y":0,"w":50,"h":10}]}}}),
            json!({"bands": {"detail": {"height": 20, "items": [{"kind":"script","x":0,"y":0,"w":50,"h":10}]}}}),
            json!({"bands": {"detail": {"height": 20, "items": [{"kind":"text","text":"x","x":900,"y":0,"w":50,"h":10}]}}}),
            json!({"bands": {"detail": {"height": 20, "items": [{"kind":"text","text":"x","x":0,"y":0,"w":50,"h":10,"size":400}]}}}),
            json!({"bands": {"detail": {"height": 9000}}}),
            json!({"bands": {"page_header": {"height": 400}, "page_footer": {"height": 300}, "detail": {"height": 100}}}),
            json!({"bands": {"page_header": {"height": 40}}}),
            json!({"margin": 5000, "bands": {"detail": {"height": 20}}}),
        ] {
            assert!(layout(bad.clone()).check(3, &[]).is_err(), "{bad}");
        }
        assert!(serde_json::from_value::<Layout>(json!({"bands": {"detail": {"height": 20, "items": [{"kind":"text","x":"NaN","y":0,"w":1,"h":1}]}}})).is_err());
    }
}
