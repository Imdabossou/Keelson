//! Pure financial calculations, kept free of I/O so they can be tested exhaustively.
use rust_decimal::prelude::*;

pub fn round_dp(d: Decimal, dp: u32) -> Decimal {
    d.round_dp_with_strategy(dp, RoundingStrategy::MidpointAwayFromZero)
}

/// Value leaving stock when issuing at moving average cost. Taking the last unit takes all
/// remaining value, so rounding can never strand value in an empty location.
pub fn issue_value(balance_qty: Decimal, balance_value: Decimal, qty: Decimal, dp: u32) -> Decimal {
    if qty >= balance_qty {
        balance_value
    } else {
        round_dp(balance_value * qty / balance_qty, dp)
    }
}

/// Base currency carried by part of an open amount. Settling the whole remainder takes all of
/// the remaining base value, so nothing is left behind by rounding.
pub fn carrying_base(open: Decimal, open_base: Decimal, amount: Decimal, dp: u32) -> Decimal {
    if amount >= open {
        open_base
    } else {
        round_dp(open_base * amount / open, dp)
    }
}

/// Portion of a received value matched by billing `qty` more units.
pub fn grni_portion(received_qty: Decimal, value: Decimal, billed_qty: Decimal, billed_value: Decimal, qty: Decimal, dp: u32) -> Decimal {
    if billed_qty + qty >= received_qty {
        value - billed_value
    } else {
        round_dp(value * qty / received_qty, dp)
    }
}

/// An employee's UK PAYE tax code, read from its usual written form.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TaxCode {
    /// Tax-free allowance for the year. `cumulative` is false for week 1 / month 1 codes.
    Allowance { annual: Decimal, cumulative: bool },
    /// Added to taxable pay, for K codes.
    Addition { annual: Decimal, cumulative: bool },
    /// All pay at one rate, as BR, D0 and D1 do.
    Flat(Decimal),
    NoTax,
}

/// Scottish taxpayers have an S at the start of their code, and their own bands.
pub fn is_scottish_code(raw: &str) -> bool {
    raw.trim().to_uppercase().starts_with('S')
}

pub fn parse_tax_code(raw: &str) -> Result<TaxCode, String> {
    let code = raw.trim().to_uppercase().replace(' ', "");
    let (code, cumulative) = match code.strip_suffix("W1").or(code.strip_suffix("M1")).or(code.strip_suffix('X')) {
        Some(c) => (c.to_string(), false),
        None => (code.clone(), true),
    };
    // C marks Welsh taxpayers, whose bands currently match England's.
    let scottish = code.starts_with('S');
    let code = code.strip_prefix(['C', 'S']).unwrap_or(&code);
    let flat = |r: i64| Ok(TaxCode::Flat(Decimal::new(r, 0)));
    match (code, scottish) {
        ("BR", false) | ("BR", true) => return flat(20),
        ("D0", false) => return flat(40),
        ("D1", false) => return flat(45),
        ("D0", true) => return flat(21),
        ("D1", true) => return flat(42),
        ("D2", true) => return flat(45),
        ("D3", true) => return flat(48),
        ("NT", _) => return Ok(TaxCode::NoTax),
        ("0T", _) => return Ok(TaxCode::Allowance { annual: Decimal::ZERO, cumulative }),
        _ => {}
    }
    let bad = || format!("'{raw}' is not a tax code this can read.");
    // No code has more than a handful of figures. Beyond that it is a slip, and would run off the end of a number.
    if code.len() > 8 {
        return Err(bad());
    }
    if let Some(n) = code.strip_prefix('K') {
        let n: u32 = n.parse().map_err(|_| bad())?;
        return Ok(TaxCode::Addition { annual: Decimal::from(n * 10 + 9), cumulative });
    }
    let digits: String = code.chars().take_while(char::is_ascii_digit).collect();
    let letter = &code[digits.len()..];
    if digits.is_empty() || !matches!(letter, "L" | "M" | "N" | "T") {
        return Err(bad());
    }
    let n: u32 = digits.parse().map_err(|_| bad())?;
    // Codes stand for the allowance with the last digit dropped; PAYE counts the highest it could be.
    Ok(TaxCode::Allowance { annual: Decimal::from(n * 10 + 9), cumulative })
}

/// A band of pay, as yearly figures: what falls between from and to is charged at rate percent.
#[derive(Clone, Copy, Debug)]
pub struct Band {
    pub from: Decimal,
    pub to: Option<Decimal>,
    pub rate: Decimal,
}

fn band_charge(amount: Decimal, bands: &[Band], part: Decimal, whole: Decimal, round_threshold: bool) -> Decimal {
    let mut total = Decimal::ZERO;
    // Multiply first: a twelfth has no exact decimal, and 1,047.50 must not become 1,047.49.
    let scale = |x: Decimal| if round_threshold { round_dp(x * part / whole, 0) } else { x * part / whole };
    for b in bands {
        let lower = scale(b.from);
        if amount <= lower {
            continue;
        }
        let top = b.to.map(scale).map_or(amount, |t| amount.min(t));
        total += (top - lower) * b.rate / Decimal::ONE_HUNDRED;
    }
    total
}

/// Contribution on one period's pay, like National Insurance. Yearly limits become period limits to the nearest pound, as HMRC publishes them.
pub fn period_contribution(gross: Decimal, bands: &[Band], periods: i32, dp: u32) -> Decimal {
    round_dp(band_charge(gross, bands, Decimal::ONE, Decimal::from(periods), true), dp)
}

/// A student or postgraduate loan repayment. HMRC publishes limits cut to the penny, not rounded, and repayments in whole pounds.
pub fn loan_repayment(gross: Decimal, annual_threshold: Decimal, rate: Decimal, periods: i32) -> Decimal {
    let limit = (annual_threshold / Decimal::from(periods)).trunc_with_scale(2);
    if gross <= limit {
        return Decimal::ZERO;
    }
    ((gross - limit) * rate / Decimal::ONE_HUNDRED).floor()
}

/// One kind of statutory pay as a rate: a percentage of average earnings for the first weeks, then the lower of that or a flat rate.
#[derive(Clone, Copy, Debug)]
pub struct StatRate {
    pub weekly: Decimal,
    pub percent: Decimal,
    pub first_weeks: i32,
    pub max_weeks: i32,
    /// Sick pay is by qualifying days in the week; family pay is by calendar days.
    pub by_qualifying_days: bool,
}

#[allow(clippy::too_many_arguments)]
/// Statutory pay falling inside a pay period. Each day takes its share of its own week's rate, counted from the absence's first day.
pub fn statutory_in_period(r: StatRate, awe: Decimal, abs_start: chrono::NaiveDate, abs_end: chrono::NaiveDate, from: chrono::NaiveDate, to: chrono::NaiveDate, days_per_week: i32, dp: u32) -> Decimal {
    use chrono::Datelike;
    let pct = awe * r.percent / Decimal::ONE_HUNDRED;
    let last = abs_end.min(abs_start + chrono::Duration::days(i64::from(r.max_weeks) * 7 - 1));
    let mut day = abs_start.max(from);
    let mut total = Decimal::ZERO;
    while day <= last.min(to) {
        let week = ((day - abs_start).num_days() / 7) as i32;
        let weekly = if week < r.first_weeks { pct } else { pct.min(r.weekly) };
        if r.by_qualifying_days {
            if (day.weekday().num_days_from_monday() as i32) < days_per_week {
                total += weekly / Decimal::from(days_per_week);
            }
        } else {
            total += weekly / Decimal::from(7);
        }
        day = day.succ_opt().expect("valid date");
    }
    round_dp(total, dp)
}

/// Tax due this period on the cumulative method: tax on all pay so far this year, less tax already paid.
/// Taxable pay is rounded down to whole pounds, as PAYE tables do. The result can be negative, which is a refund.
pub fn cumulative_tax(gross_ytd: Decimal, paid_ytd: Decimal, annual_allowance: Decimal, bands: &[Band], period: i32, periods: i32, dp: u32) -> Decimal {
    let (part, whole) = (Decimal::from(period), Decimal::from(periods));
    let taxable = (gross_ytd - annual_allowance * part / whole).floor().max(Decimal::ZERO);
    round_dp(band_charge(taxable, bands, part, whole, false), dp) - paid_ytd
}

/// Tax on one period by itself, for week 1 / month 1 codes.
pub fn noncumulative_tax(gross: Decimal, annual_allowance: Decimal, bands: &[Band], periods: i32, dp: u32) -> Decimal {
    cumulative_tax(gross, Decimal::ZERO, annual_allowance, bands, 1, periods, dp)
}

/// Fits an operation's hours into a work center's free capacity, working days only, starting from a date.
/// `booked` says what is already booked on a day. Returns the hours placed on each day.
pub fn schedule_hours(start: chrono::NaiveDate, hours: Decimal, capacity: &dyn Fn(chrono::NaiveDate) -> Decimal, booked: &dyn Fn(chrono::NaiveDate) -> Decimal) -> Vec<(chrono::NaiveDate, Decimal)> {
    let mut left = hours;
    let mut day = start;
    let mut out = vec![];
    let mut guard = 0;
    while left > Decimal::ZERO && guard < 5000 {
        guard += 1;
        let free = capacity(day) - booked(day);
        if free > Decimal::ZERO {
            let take = free.min(left);
            out.push((day, take));
            left -= take;
        }
        day = day.succ_opt().expect("valid date");
    }
    out
}

/// The next date in a repeating series. Monthly series keep their day where the month allows: 31 Jan, 28 Feb, 31 Mar.
pub fn next_occurrence(from: chrono::NaiveDate, frequency: &str, anchor_day: i32) -> chrono::NaiveDate {
    use chrono::Datelike;
    let months = match frequency {
        "weekly" => return from + chrono::Duration::days(7),
        "quarterly" => 3,
        "yearly" => 12,
        _ => 1,
    };
    let total = from.year() * 12 + from.month0() as i32 + months;
    let (y, m) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
    let mut day = anchor_day.clamp(1, 31) as u32;
    loop {
        if let Some(d) = chrono::NaiveDate::from_ymd_opt(y, m, day) {
            return d;
        }
        day -= 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    None,
    Lot,
    Serial,
}

impl Tracking {
    pub fn parse(s: &str) -> Self {
        match s {
            "lot" => Tracking::Lot,
            "serial" => Tracking::Serial,
            _ => Tracking::None,
        }
    }
}

/// Reads what someone typed on a stock line. Lots: `A` for the whole line, or `A:2, B:3`. Serials: `S1, S2, S3`.
pub fn parse_allocations(spec: &str, qty: Decimal, tracking: Tracking) -> std::result::Result<Vec<(String, Decimal)>, String> {
    let spec = spec.trim();
    match tracking {
        Tracking::None => {
            if spec.is_empty() { Ok(vec![(String::new(), qty)]) } else { Err("this item does not track lots or serial numbers.".into()) }
        }
        Tracking::Serial => {
            if qty.fract() != Decimal::ZERO {
                return Err("serial numbered items move in whole units.".into());
            }
            let serials: Vec<String> = spec.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            if Decimal::from(serials.len() as u64) != qty {
                return Err(format!("{} serial numbers given for a quantity of {}.", serials.len(), qty.normalize()));
            }
            let mut seen = std::collections::HashSet::new();
            for s in &serials {
                if !seen.insert(s) {
                    return Err(format!("serial number {s} is listed twice."));
                }
            }
            Ok(serials.into_iter().map(|s| (s, Decimal::ONE)).collect())
        }
        Tracking::Lot => {
            if spec.is_empty() {
                return Err("enter a lot number.".into());
            }
            if !spec.contains(':') && !spec.contains(',') {
                return Ok(vec![(spec.to_string(), qty)]);
            }
            let mut out: Vec<(String, Decimal)> = vec![];
            for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let (lot, q) = part.split_once(':').ok_or_else(|| format!("write several lots as LOT:quantity. Could not read '{part}'."))?;
                let q: Decimal = q.trim().parse().map_err(|_| format!("'{}' is not a quantity.", q.trim()))?;
                if q <= Decimal::ZERO {
                    return Err(format!("lot {} needs a quantity above zero.", lot.trim()));
                }
                out.push((lot.trim().to_string(), q));
            }
            let total: Decimal = out.iter().map(|x| x.1).sum();
            if total != qty {
                return Err(format!("the lots add up to {} but the line is for {}.", total.normalize(), qty.normalize()));
            }
            Ok(out)
        }
    }
}

/// Shares a cost across lines by weight. Rounding goes on the last line, so the shares always add up.
pub fn allocate(total: Decimal, weights: &[Decimal], dp: u32) -> Vec<Decimal> {
    let sum: Decimal = weights.iter().sum();
    if sum.is_zero() {
        return vec![Decimal::ZERO; weights.len()];
    }
    let mut left = total;
    let last = weights.iter().rposition(|w| !w.is_zero());
    weights
        .iter()
        .enumerate()
        .map(|(i, w)| {
            if w.is_zero() {
                return Decimal::ZERO;
            }
            let share = if Some(i) == last { left } else { round_dp(total * *w / sum, dp) };
            left -= share;
            share
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepMethod {
    StraightLine,
    ReducingBalance,
}

/// Depreciation for one month. Never takes the book value below salvage.
pub fn monthly_depreciation(
    method: DepMethod,
    cost: Decimal,
    salvage: Decimal,
    accumulated: Decimal,
    life_months: i32,
    annual_rate_pct: Decimal,
    dp: u32,
) -> Decimal {
    let depreciable = cost - salvage;
    let remaining = depreciable - accumulated;
    if remaining <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let charge = match method {
        DepMethod::StraightLine => round_dp(depreciable / Decimal::from(life_months.max(1)), dp),
        DepMethod::ReducingBalance => round_dp((cost - accumulated) * annual_rate_pct / Decimal::from(1200), dp),
    };
    charge.min(remaining)
}

/// A rounding difference small enough to book automatically on a multi-line document.
pub fn is_rounding(diff: Decimal, lines: usize, dp: u32) -> bool {
    diff.abs() <= Decimal::new(1, dp) * Decimal::from(lines.max(1) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros_free::d;

    mod rust_decimal_macros_free {
        use rust_decimal::Decimal;
        use std::str::FromStr;
        pub fn d(s: &str) -> Decimal {
            Decimal::from_str(s).unwrap()
        }
    }

    #[test]
    fn issues_drain_value_exactly() {
        // 3 units worth 10.00: thirds round, but the last issue takes what is left.
        let (mut q, mut v) = (d("3"), d("10.00"));
        let mut issued = d("0");
        for _ in 0..3 {
            let x = issue_value(q, v, d("1"), 2);
            q -= d("1");
            v -= x;
            issued += x;
        }
        assert_eq!(issued, d("10.00"));
        assert_eq!(v, d("0"));
    }

    #[test]
    fn carrying_base_settles_fully() {
        let first = carrying_base(d("100"), d("123.45"), d("33.33"), 2);
        assert_eq!(first, d("41.15"));
        let rest = carrying_base(d("66.67"), d("123.45") - first, d("66.67"), 2);
        assert_eq!(first + rest, d("123.45"));
    }

    #[test]
    fn grni_drains_on_last_bill() {
        let a = grni_portion(d("3"), d("100.00"), d("0"), d("0"), d("1"), 2);
        let b = grni_portion(d("3"), d("100.00"), d("1"), a, d("1"), 2);
        let c = grni_portion(d("3"), d("100.00"), d("2"), a + b, d("1"), 2);
        assert_eq!(a + b + c, d("100.00"));
    }

    #[test]
    fn straight_line_ends_exactly_at_salvage() {
        let (cost, salvage) = (d("1000"), d("100"));
        let mut acc = d("0");
        for _ in 0..7 {
            acc += monthly_depreciation(DepMethod::StraightLine, cost, salvage, acc, 7, d("0"), 2);
        }
        // 128.57 x 7 = 899.99, so one more month picks up the last penny and then it stops.
        assert_eq!(acc, d("899.99"));
        acc += monthly_depreciation(DepMethod::StraightLine, cost, salvage, acc, 7, d("0"), 2);
        assert_eq!(acc, d("900"));
        assert_eq!(monthly_depreciation(DepMethod::StraightLine, cost, salvage, acc, 7, d("0"), 2), d("0"));
    }

    #[test]
    fn reducing_balance_respects_salvage() {
        let (cost, salvage) = (d("1000"), d("900"));
        let mut acc = d("0");
        for _ in 0..600 {
            acc += monthly_depreciation(DepMethod::ReducingBalance, cost, salvage, acc, 60, d("25"), 2);
        }
        assert_eq!(acc, d("100"));
    }

    fn uk_tax() -> Vec<Band> {
        vec![
            Band { from: d("0"), to: Some(d("37700")), rate: d("20") },
            Band { from: d("37700"), to: Some(d("125140")), rate: d("40") },
            Band { from: d("125140"), to: None, rate: d("45") },
        ]
    }

    #[test]
    fn tax_codes_read_like_hmrc_writes_them() {
        assert_eq!(parse_tax_code("1257L").unwrap(), TaxCode::Allowance { annual: d("12579"), cumulative: true });
        assert_eq!(parse_tax_code("1257L M1").unwrap(), TaxCode::Allowance { annual: d("12579"), cumulative: false });
        assert_eq!(parse_tax_code("1257L W1").unwrap(), TaxCode::Allowance { annual: d("12579"), cumulative: false });
        assert_eq!(parse_tax_code("C1257L").unwrap(), TaxCode::Allowance { annual: d("12579"), cumulative: true });
        assert_eq!(parse_tax_code("BR").unwrap(), TaxCode::Flat(d("20")));
        assert_eq!(parse_tax_code("D1").unwrap(), TaxCode::Flat(d("45")));
        assert_eq!(parse_tax_code("NT").unwrap(), TaxCode::NoTax);
        assert_eq!(parse_tax_code("0T").unwrap(), TaxCode::Allowance { annual: d("0"), cumulative: true });
        assert_eq!(parse_tax_code("K100").unwrap(), TaxCode::Addition { annual: d("1009"), cumulative: true });
        assert_eq!(parse_tax_code("S1257L").unwrap(), TaxCode::Allowance { annual: d("12579"), cumulative: true });
        assert!(is_scottish_code("S1257L") && is_scottish_code(" sbr ") && !is_scottish_code("1257L") && !is_scottish_code("C1257L"));
        assert_eq!(parse_tax_code("SBR").unwrap(), TaxCode::Flat(d("20")));
        assert_eq!(parse_tax_code("SD0").unwrap(), TaxCode::Flat(d("21")));
        assert_eq!(parse_tax_code("SD1").unwrap(), TaxCode::Flat(d("42")));
        assert_eq!(parse_tax_code("SD3").unwrap(), TaxCode::Flat(d("48")));
        assert!(parse_tax_code("D3").is_err(), "only Scottish codes go that far");
        assert!(parse_tax_code("hello").is_err());
        assert!(parse_tax_code("").is_err());
    }

    #[test]
    fn paye_matches_a_worked_example() {
        // 3,000 a month on 1257L: free pay 1,048.25, taxable 1,951 whole pounds, 20% is 390.20.
        let m1 = cumulative_tax(d("3000"), d("0"), d("12579"), &uk_tax(), 1, 12, 2);
        assert_eq!(m1, d("390.20"));
        // Month 2 on the same pay: taxable 3,903 at 20% is 780.60 to date, so 390.40 this month.
        assert_eq!(cumulative_tax(d("6000"), m1, d("12579"), &uk_tax(), 2, 12, 2), d("390.40"));
        // Someone starting on a tax code with room to spare gets a refund when pay falls to nothing.
        assert!(cumulative_tax(d("6000"), d("1500"), d("12579"), &uk_tax(), 3, 12, 2) < d("0"));
        // Higher rate: 120,000 a year is 10,000 a month. 1,048.25 free, 8,951 taxable; 628.33 on the first 3,141.67, and 2,323.73 at 40% on the rest.
        assert_eq!(cumulative_tax(d("10000"), d("0"), d("12579"), &uk_tax(), 1, 12, 2), d("2952.07"));
    }

    #[test]
    fn national_insurance_uses_published_period_limits() {
        let ee = vec![Band { from: d("12570"), to: Some(d("50270")), rate: d("8") }, Band { from: d("50270"), to: None, rate: d("2") }];
        let er = vec![Band { from: d("5000"), to: None, rate: d("15") }];
        // Monthly limits are 1,048 and 4,189 and 417, per the GOV.UK 2026 to 2027 tables.
        assert_eq!(period_contribution(d("3000"), &ee, 12, 2), d("156.16"));
        assert_eq!(period_contribution(d("5000"), &ee, 12, 2), d("267.50"), "251.28 main rate, plus 2% of 811");
        assert_eq!(period_contribution(d("1000"), &ee, 12, 2), d("0"));
        assert_eq!(period_contribution(d("3000"), &er, 12, 2), d("387.45"));
        // Weekly: 242 and 967 and 96.
        assert_eq!(period_contribution(d("500"), &ee, 52, 2), d("20.64"));
        assert_eq!(period_contribution(d("500"), &er, 52, 2), d("60.60"));
    }

    #[test]
    fn scheduling_skips_weekends_and_booked_time() {
        let monday = chrono::NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let friday = chrono::NaiveDate::from_ymd_opt(2026, 11, 6).unwrap();
        let next_monday = chrono::NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
        let free = |_| d("0");
        let week = |x: chrono::NaiveDate| {
            use chrono::Datelike;
            if matches!(x.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) { d("0") } else { d("8") }
        };
        assert_eq!(schedule_hours(friday, d("12"), &week, &free), vec![(friday, d("8")), (next_monday, d("4"))]);
        let busy = move |x| if x == monday { d("6") } else { d("0") };
        assert_eq!(schedule_hours(monday, d("4"), &week, &busy), vec![(monday, d("2")), (monday.succ_opt().unwrap(), d("2"))]);
    }

    #[test]
    fn scottish_tax_matches_a_worked_example() {
        let bands = vec![
            Band { from: d("0"), to: Some(d("3967")), rate: d("19") },
            Band { from: d("3967"), to: Some(d("16956")), rate: d("20") },
            Band { from: d("16956"), to: Some(d("31092")), rate: d("21") },
            Band { from: d("31092"), to: Some(d("62430")), rate: d("42") },
            Band { from: d("62430"), to: Some(d("125140")), rate: d("45") },
            Band { from: d("125140"), to: None, rate: d("48") },
        ];
        // 3,000 on S1257L: taxable 1,951. Monthly band tops are 330.58 and 1,413.
        // 330.58 at 19% is 62.81; 1,082.42 at 20% is 216.48; the last 538 at 21% is 112.98.
        assert_eq!(cumulative_tax(d("3000"), d("0"), d("12579"), &bands, 1, 12, 2), d("392.27"));
    }

    #[test]
    fn loan_repayments_use_hmrc_limits_and_whole_pounds() {
        // Monthly limits per GOV.UK: plan 1 is 2,241.66, plan 2 is 2,448.75, postgraduate 1,750.
        assert_eq!(loan_repayment(d("3000"), d("26900"), d("9"), 12), d("68"), "758.34 at 9% is 68.25");
        assert_eq!(loan_repayment(d("3000"), d("29385"), d("9"), 12), d("49"), "551.25 at 9% is 49.61");
        assert_eq!(loan_repayment(d("3000"), d("21000"), d("6"), 12), d("75"));
        assert_eq!(loan_repayment(d("2000"), d("26900"), d("9"), 12), d("0"));
        // Weekly: plan 5 is 480.76.
        assert_eq!(loan_repayment(d("600"), d("25000"), d("9"), 52), d("10"), "119.24 at 9% is 10.73");
    }

    #[test]
    fn statutory_pay_follows_the_gov_uk_rules() {
        let dt = |y, m, day| chrono::NaiveDate::from_ymd_opt(y, m, day).unwrap();
        let ssp = StatRate { weekly: d("123.25"), percent: d("80"), first_weeks: 0, max_weeks: 28, by_qualifying_days: true };
        let smp = StatRate { weekly: d("194.32"), percent: d("90"), first_weeks: 6, max_weeks: 39, by_qualifying_days: false };
        // Sick Monday to Friday of one week, five qualifying days, well paid: the flat 123.25.
        let (mon, fri) = (dt(2026, 11, 2), dt(2026, 11, 6));
        assert_eq!(statutory_in_period(ssp, d("600"), mon, fri, dt(2026, 11, 1), dt(2026, 11, 30), 5, 2), d("123.25"));
        // Low earner: 80% of 100 a week is below the flat rate. Paid from the first day, with no waiting days.
        assert_eq!(statutory_in_period(ssp, d("100"), mon, mon, dt(2026, 11, 1), dt(2026, 11, 30), 5, 2), d("16"));
        // A weekend inside the absence is not a qualifying day.
        assert_eq!(statutory_in_period(ssp, d("600"), fri, dt(2026, 11, 9), dt(2026, 11, 1), dt(2026, 11, 30), 5, 2), d("49.30"));
        // Maternity: 90% of 500 is 450 a week for six weeks, then the lower flat rate.
        let start = dt(2026, 7, 6);
        assert_eq!(statutory_in_period(smp, d("500"), start, start + chrono::Duration::days(6), start, start + chrono::Duration::days(6), 5, 2), d("450"));
        let week7 = start + chrono::Duration::days(42);
        assert_eq!(statutory_in_period(smp, d("500"), start, dt(2027, 6, 1), week7, week7 + chrono::Duration::days(6), 5, 2), d("194.32"));
        // Stops after 39 weeks, whatever end date was entered.
        let after = start + chrono::Duration::days(39 * 7);
        assert_eq!(statutory_in_period(smp, d("500"), start, dt(2027, 12, 31), after, after + chrono::Duration::days(6), 5, 2), d("0"));
        // A period splits fairly: two parts add to the whole week.
        let a = statutory_in_period(smp, d("700"), start, start + chrono::Duration::days(6), start, start + chrono::Duration::days(2), 5, 2);
        let b = statutory_in_period(smp, d("700"), start, start + chrono::Duration::days(6), start + chrono::Duration::days(3), start + chrono::Duration::days(6), 5, 2);
        assert_eq!(a + b, d("630"));
    }

    #[test]
    fn repeating_dates_keep_their_day_where_they_can() {
        let dt = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(next_occurrence(dt(2027, 1, 31), "monthly", 31), dt(2027, 2, 28));
        assert_eq!(next_occurrence(dt(2027, 2, 28), "monthly", 31), dt(2027, 3, 31), "back to the 31st, not stuck on the 28th");
        assert_eq!(next_occurrence(dt(2028, 1, 31), "monthly", 31), dt(2028, 2, 29));
        assert_eq!(next_occurrence(dt(2026, 12, 15), "monthly", 15), dt(2027, 1, 15));
        assert_eq!(next_occurrence(dt(2026, 11, 30), "quarterly", 30), dt(2027, 2, 28));
        assert_eq!(next_occurrence(dt(2028, 2, 29), "yearly", 29), dt(2029, 2, 28));
        assert_eq!(next_occurrence(dt(2026, 12, 28), "weekly", 28), dt(2027, 1, 4));
    }

    #[test]
    fn allocations_parse_or_explain() {
        assert_eq!(parse_allocations("A", d("5"), Tracking::Lot).unwrap(), vec![("A".to_string(), d("5"))]);
        assert_eq!(parse_allocations("A:2, B:3", d("5"), Tracking::Lot).unwrap().len(), 2);
        assert!(parse_allocations("A:2, B:2", d("5"), Tracking::Lot).unwrap_err().contains("add up"));
        assert!(parse_allocations("A:x", d("5"), Tracking::Lot).is_err());
        assert!(parse_allocations("A:-1,B:6", d("5"), Tracking::Lot).is_err());
        assert_eq!(parse_allocations("S1,S2", d("2"), Tracking::Serial).unwrap().len(), 2);
        assert!(parse_allocations("S1", d("2"), Tracking::Serial).is_err());
        assert!(parse_allocations("S1,S1", d("2"), Tracking::Serial).unwrap_err().contains("twice"));
        assert!(parse_allocations("S1", d("1.5"), Tracking::Serial).unwrap_err().contains("whole"));
        assert!(parse_allocations("X", d("1"), Tracking::None).is_err());
    }

    #[test]
    fn allocation_shares_always_add_up() {
        let s = allocate(d("100"), &[d("1"), d("1"), d("1")], 2);
        assert_eq!(s, vec![d("33.33"), d("33.33"), d("33.34")]);
        assert_eq!(allocate(d("10"), &[d("0"), d("5"), d("0")], 2), vec![d("0"), d("10"), d("0")]);
        assert_eq!(allocate(d("10"), &[d("0")], 2), vec![d("0")]);
    }

    #[test]
    fn rounding_follows_the_currency() {
        assert_eq!(round_dp(d("1234.5"), 0), d("1235"));
        assert_eq!(round_dp(d("1.2345"), 3), d("1.235"));
        assert!(is_rounding(d("2"), 2, 0));
        assert!(!is_rounding(d("3"), 2, 0));
    }

    #[test]
    fn rounding_tolerance_scales_with_lines() {
        assert!(is_rounding(d("0.03"), 3, 2));
        assert!(!is_rounding(d("0.04"), 3, 2));
    }
}
