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
