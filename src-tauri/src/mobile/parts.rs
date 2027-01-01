//! `input.parts` (PROTOCOL.md section 3.3, Parts): one payment borne by two
//! sides ("₹600 of this was Dad's groceries, the rest was my snacks").
//!
//! Like `people` and `place`, the field arrives as raw JSON so a bad value
//! never refuses a page: [`clean_parts`] normalises it, or drops it and says
//! why. A reason never holds a category or an amount, so it is safe for logs,
//! error texts and statistics.

use serde_json::Value;

use crate::sync::protocol::{Direction, Facts, Input, Part, PARTS_COUNT, PART_CATEGORY_MAX_CHARS};

/// Why a `parts` value was dropped. Fixed words, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartsDropped {
    WrongShape,
    WrongCount,
    BadAmount,
    BadSum,
    BadCategory,
    NotAPayment,
}

impl PartsDropped {
    pub fn as_str(self) -> &'static str {
        match self {
            PartsDropped::WrongShape => "not a list of parts",
            PartsDropped::WrongCount => "not exactly two parts",
            PartsDropped::BadAmount => "an amount that isn't above zero",
            PartsDropped::BadSum => "amounts that don't add up to the payment",
            PartsDropped::BadCategory => "a blank, multi-line or over-long category",
            PartsDropped::NotAPayment => "not a payment in rupees",
        }
    }
}

/// Check and normalise `input.parts` in place (category and company trimmed).
/// A value that breaks the rules is removed and the reason returned; the rest
/// of the row is kept.
pub fn clean_parts(input: &mut Input, facts: &Facts) -> Option<PartsDropped> {
    let raw = match input.parts.take() {
        None | Some(Value::Null) => return None,
        Some(v) => v,
    };
    match check(raw, facts) {
        Ok(p) => {
            input.parts = Some(serde_json::to_value(p).expect("parts serialise"));
            None
        }
        Err(why) => Some(why),
    }
}

fn check(raw: Value, facts: &Facts) -> Result<Vec<Part>, PartsDropped> {
    let mut parts: Vec<Part> = serde_json::from_value(raw).map_err(|_| PartsDropped::WrongShape)?;
    if parts.len() != PARTS_COUNT {
        return Err(PartsDropped::WrongCount);
    }
    if facts.direction != Direction::Dr || facts.currency_or_default() != "INR" {
        return Err(PartsDropped::NotAPayment);
    }
    if parts.iter().any(|p| p.amount_paise <= 0) {
        return Err(PartsDropped::BadAmount);
    }
    let sum = parts.iter().try_fold(0i64, |n, p| n.checked_add(p.amount_paise));
    if sum != Some(facts.amount_paise) {
        return Err(PartsDropped::BadSum);
    }
    for p in &mut parts {
        if let Some(c) = &mut p.category {
            let t = c.trim();
            if t.is_empty() || t.contains(['\n', '\r']) || t.chars().count() > PART_CATEGORY_MAX_CHARS {
                return Err(PartsDropped::BadCategory);
            }
            *c = t.to_string();
        }
        p.on_behalf_of = p.on_behalf_of.take().map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::tests::{facts, input};
    use serde_json::json;

    fn cleaned(v: Value, f: &Facts) -> (Option<PartsDropped>, Input) {
        let mut i = Input { parts: Some(v), ..input() };
        let why = clean_parts(&mut i, f);
        (why, i)
    }

    fn rupees(amount: i64) -> Facts {
        Facts { amount_paise: amount, direction: Direction::Dr, currency: None, ..facts() }
    }

    #[test]
    fn a_good_value_is_normalised() {
        let v = json!([
            {"amountPaise": 60000, "category": " Groceries ", "onBehalfOf": "co-b"},
            {"amountPaise": 40000}
        ]);
        let (why, i) = cleaned(v, &rupees(100_000));
        assert_eq!(why, None);
        assert_eq!(
            i.parts(),
            vec![
                Part { amount_paise: 60_000, category: Some("Groceries".into()), on_behalf_of: Some("co-b".into()) },
                Part { amount_paise: 40_000, category: None, on_behalf_of: None },
            ]
        );
        let (why, i) = cleaned(Value::Null, &rupees(100_000));
        assert!(why.is_none() && i.parts.is_none() && i.parts().is_empty());
    }

    #[test]
    fn a_bad_value_is_dropped_and_the_row_kept() {
        let two = |a: i64, b: i64| json!([{"amountPaise": a}, {"amountPaise": b}]);
        let ok = rupees(100_000);
        let long = "Zebulon".repeat(10);
        let cases = [
            (json!("Zebulon"), PartsDropped::WrongShape),
            (json!([{"amountPaise": "600"}, {"amountPaise": 400}]), PartsDropped::WrongShape),
            (json!([{"amountPaise": 100_000}]), PartsDropped::WrongCount),
            (two(100_000, 0), PartsDropped::BadAmount),
            (two(110_000, -10_000), PartsDropped::BadAmount),
            (two(60_000, 30_000), PartsDropped::BadSum),
            (two(i64::MAX, i64::MAX), PartsDropped::BadSum),
            (json!([{"amountPaise": 60_000, "category": long}, {"amountPaise": 40_000}]), PartsDropped::BadCategory),
            (json!([{"amountPaise": 60_000, "category": " "}, {"amountPaise": 40_000}]), PartsDropped::BadCategory),
        ];
        for (v, want) in cases {
            let (why, i) = cleaned(v, &ok);
            assert_eq!(why, Some(want));
            assert_eq!(i, input(), "everything else is kept");
            assert!(!want.as_str().to_lowercase().contains("zebulon"));
        }
        let received = Facts { direction: Direction::Cr, ..ok.clone() };
        assert_eq!(cleaned(two(60_000, 40_000), &received).0, Some(PartsDropped::NotAPayment));
        let foreign = Facts { currency: Some("USD".into()), ..ok };
        assert_eq!(cleaned(two(60_000, 40_000), &foreign).0, Some(PartsDropped::NotAPayment));
    }
}
