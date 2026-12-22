//! The lines of a vendor's bill: what was bought, how many and at what price.
//!
//! Layouts differ too much to trust a reading on sight, so the lines are only used when they prove themselves: they
//! have to come to the amount before tax the bill itself prints. Otherwise the caller falls back to one line.

use regex::Regex;
use rust_decimal::{Decimal, RoundingStrategy};
use std::str::FromStr;
use std::sync::LazyLock;

#[derive(Debug, PartialEq)]
pub struct BillLine {
    pub description: String,
    pub qty: Decimal,
    pub unit_price: Decimal,
    /// The tax rate printed on the row itself, where there is one.
    pub rate: Option<Decimal>,
}

static FIGURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\(?-?(?:£|€|\$)?-?(\d{1,3}(?:,\d{3})+(?:\.\d+)?|\d+(?:\.\d+)?)\)?$").unwrap());
static PERCENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,2}(?:\.\d{1,2})?)%$").unwrap());

struct Row {
    words: Vec<String>,
    /// The figures the row ends with, left to right, and whether each is written as money (two decimal places).
    figures: Vec<(Decimal, bool)>,
    rate: Option<Decimal>,
}

fn figure(w: &str) -> Option<(Decimal, bool)> {
    let c = FIGURE.captures(w)?;
    // Past this it is a barcode or a reference, not a figure, and two of them multiplied would not fit in a number.
    let v = Decimal::from_str(&c[1].replace(',', "")).ok().filter(|v| *v < crate::reader::TOO_BIG)?;
    let minus = w.contains('-') || (w.starts_with('(') && w.ends_with(')'));
    Some((if minus { -v } else { v }, c[1].rsplit_once('.').is_some_and(|(_, d)| d.len() == 2)))
}

fn row(line: &str) -> Option<Row> {
    let mut words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    let mut figures = vec![];
    let mut rate = None;
    while let Some(w) = words.last() {
        if let Some(c) = PERCENT.captures(w) {
            rate = rate.or(Decimal::from_str(&c[1]).ok());
        } else if let Some(f) = figure(w) {
            figures.insert(0, f);
        } else if !(figures.is_empty() && matches!(w.to_lowercase().as_str(), "gbp" | "t1" | "t0" | "s" | "z" | "e")) {
            break;
        }
        words.pop();
    }
    // A row is something described in words that ends in a sum of money.
    if !figures.last().is_some_and(|f| f.1) || !words.iter().any(|w| w.chars().filter(|c| c.is_alphabetic()).count() >= 2) {
        return None;
    }
    Some(Row { words, figures, rate })
}

fn round2(v: Decimal) -> Decimal {
    v.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

/// A quantity and a price among the row's figures that multiply to another of them: the surest reading of a row.
/// A price of 100 or more with no decimal point is also tried as pence, because a faint point is easily lost in a scan.
fn worked(r: &Row) -> Option<(usize, Decimal, usize)> {
    let f = &r.figures;
    for a in (2..f.len()).rev() {
        for u in (1..a).rev() {
            for q in (0..u).rev() {
                if !f[a].1 || f[q].0.is_zero() {
                    continue;
                }
                if round2(f[q].0 * f[u].0) == f[a].0 {
                    return Some((q, f[u].0, a));
                }
                let pence = f[u].0 / Decimal::ONE_HUNDRED;
                if f[u].0.fract().is_zero() && f[u].0.abs() >= Decimal::ONE_HUNDRED && round2(f[q].0 * pence) == f[a].0 {
                    return Some((q, pence, a));
                }
            }
        }
    }
    None
}

const HEAD: &[&str] = &["description", "item", "details", "product", "qty", "quantity", "price", "rate", "unit", "amount", "total", "net", "value"];
const STOP: &[&str] = &["subtotal", "sub total", "sub-total", "net total", "total net", "net amount", "total before", "total excl", "total ex ", "amount due", "balance due", "total due", "vat @", "vat at", "total vat"];

/// The bill's lines, if rows can be found that come to `net`, the amount before tax the bill prints.
pub fn bill_lines(text: &str, net: Decimal) -> Option<Vec<BillLine>> {
    let lines: Vec<&str> = text.lines().collect();
    let low: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let is_stop = |l: &str| STOP.iter().any(|s| l.contains(s)) || l.trim_start().starts_with("total") || l.trim_start().starts_with("vat ");
    let head = low.iter().position(|l| HEAD.iter().filter(|h| l.split(|c: char| !c.is_alphabetic()).any(|w| w == **h)).count() >= 3 && row(l).is_none());
    let from = head.map_or(0, |h| h + 1);
    let mut rows = vec![];
    for i in from..lines.len() {
        if is_stop(&low[i]) {
            if rows.is_empty() && head.is_none() {
                continue;
            }
            break;
        }
        if !crate::reader::dates_in(lines[i]).is_empty() {
            continue;
        }
        if let Some(r) = row(lines[i]) {
            rows.push(r);
        }
    }
    if rows.is_empty() || rows.len() > 200 {
        return None;
    }
    // Which figure is the row's amount before tax: the one a quantity and price multiply to, else the same place
    // counted from the right on every row. A bill may print tax and a total with tax after it.
    for k in 0..3 {
        let read: Vec<(Option<(usize, Decimal)>, usize)> = rows
            .iter()
            .map(|r| match worked(r) {
                Some((q, u, a)) => (Some((q, u)), a),
                None => {
                    let money: Vec<usize> = (0..r.figures.len()).filter(|i| r.figures[*i].1).collect();
                    (None, money[money.len().saturating_sub(k + 1)])
                }
            })
            .collect();
        if rows.iter().zip(&read).map(|(r, (_, a))| r.figures[*a].0).sum::<Decimal>() != net {
            continue;
        }
        return Some(
            rows.iter()
                .zip(&read)
                .map(|(r, (qu, a))| {
                    let (qty, unit_price, used_from) = match qu {
                        Some((q, u)) => (r.figures[*q].0, *u, *q),
                        None => (Decimal::ONE, r.figures[*a].0, *a),
                    };
                    // Figures to the left of the ones used stay with the words: "box of 200".
                    let mut description = r.words.join(" ");
                    for f in &r.figures[..used_from] {
                        description.push(' ');
                        description.push_str(&f.0.normalize().to_string());
                    }
                    BillLine { description: description.chars().take(200).collect(), qty, unit_price, rate: r.rate }
                })
                .collect(),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn l(desc: &str, q: &str, u: &str) -> BillLine {
        BillLine { description: desc.to_string(), qty: d(q), unit_price: d(u), rate: None }
    }

    #[test]
    fn each_line_is_copied_when_they_come_to_the_amount_before_tax() {
        let text = "Northwind Timber Ltd\nUnit 4, Mill Lane\nInvoice No: NT-20417\nInvoice Date: 03/11/2026\n\nOak boards 25mm   12   41.50   498.00\nDelivery                         25.00\n\nSubtotal          523.00\nVAT @ 20%         104.60\nTotal due      £627.60\n";
        assert_eq!(bill_lines(text, d("523.00")), Some(vec![l("Oak boards 25mm", "12", "41.50"), l("Delivery", "1", "25.00")]));
        // One figure out and the lines no longer prove themselves, so none are offered.
        assert_eq!(bill_lines(text, d("524.00")), None);
    }

    #[test]
    fn headings_tax_columns_codes_and_figures_in_the_words() {
        let text = "Code   Description           Qty   Unit price   VAT   Net      Gross\nSC200  Screws, box of 200     2      9.25      20%   18.50    22.20\nHN-4   Hinges brass           10     4.80      20%   48.00    57.60\n       Books                  1      30.00     0%    30.00    30.00\nDiscount                                             -6.50\nNet total 90.00\nVAT 13.30\nTotal 103.30\n";
        let got = bill_lines(text, d("90.00")).unwrap();
        assert_eq!(got.iter().map(|x| (x.description.as_str(), x.qty, x.unit_price, x.rate)).collect::<Vec<_>>(), vec![
            ("SC200 Screws, box of 200", d("2"), d("9.25"), Some(d("20"))),
            ("HN-4 Hinges brass", d("10"), d("4.80"), Some(d("20"))),
            ("Books", d("1"), d("30.00"), Some(d("0"))),
            ("Discount", d("1"), d("-6.50"), None),
        ]);
    }

    #[test]
    fn a_net_and_gross_pair_with_no_quantity_takes_the_same_place_on_every_row() {
        let text = "Description  Net  VAT  Total\nSite survey 200.00 40.00 240.00\nReport writing 150.00 30.00 180.00\nSubtotal 350.00\nVAT 70.00\nTotal 420.00\n";
        assert_eq!(bill_lines(text, d("350.00")), Some(vec![l("Site survey", "1", "200.00"), l("Report writing", "1", "150.00")]));
        assert_eq!(bill_lines("Thank you for your custom\n", d("10.00")), None);
        // A scan that lost the point in a price still gives the quantity and price, because they multiply to the amount.
        assert_eq!(bill_lines("Oak boards 25mm 12 4150 498.00\nSubtotal 498.00\n", d("498.00")), Some(vec![l("Oak boards 25mm", "12", "41.50")]));
    }
}
