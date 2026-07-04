//! Cell-value parsing shared by the trade parsers: Indian-format money to
//! integer paise, per-unit rates to 1e-4 rupees, whole-unit quantities, and
//! the date formats broker documents actually print.

use chrono::NaiveDate;

/// Parse a decimal money string ("1,23,456.78", "₹ 500", "(500.00)", "-803")
/// into signed paise. Returns `None` for non-numeric text ("NA", "").
pub fn parse_paise(s: &str) -> Option<i64> {
    parse_scaled(s, 100)
}

/// Parse a per-unit price into 1e-4 rupees (keeps 4-decimal WAP precision).
pub fn parse_rate(s: &str) -> Option<i64> {
    parse_scaled(s, 10_000)
}

/// Parse a quantity into whole units (fractional quantities round; brokers
/// print whole units for equity). Sign is preserved.
pub fn parse_qty(s: &str) -> Option<i64> {
    parse_scaled(s, 1)
}

/// Parse a money string that may carry a trailing Cr/Dr marker into signed
/// paise. `CR`/`C` = positive (receivable), `DR`/`D` = negative (payable);
/// the marker overrides any numeric sign. Without a marker this is exactly
/// [`parse_paise`]. Used by the obligation table of contract-note markdown
/// (NJ prints "35910.00 CR" / "10.00 DR").
pub fn parse_paise_drcr(s: &str) -> Option<i64> {
    let t = s.trim();
    let lower = t.to_lowercase();
    // Strip a trailing cr/dr/c/d token (space-separated), remembering the sign.
    let (num, sign): (&str, i64) = if let Some(stripped) = lower.strip_suffix(" cr") {
        (&t[..stripped.len()], 1)
    } else if let Some(stripped) = lower.strip_suffix(" dr") {
        (&t[..stripped.len()], -1)
    } else if let Some(stripped) = lower.strip_suffix(" c") {
        (&t[..stripped.len()], 1)
    } else if let Some(stripped) = lower.strip_suffix(" d") {
        (&t[..stripped.len()], -1)
    } else {
        return parse_paise(t);
    };
    parse_paise(num).map(|v| sign * v.abs())
}

fn parse_scaled(s: &str, scale: i64) -> Option<i64> {
    let mut t = s.trim().to_string();
    if t.is_empty() {
        return None;
    }
    // Parenthesized negatives: (500.00).
    let mut neg = false;
    if t.starts_with('(') && t.ends_with(')') {
        neg = true;
        t = t[1..t.len() - 1].to_string();
    }
    let cleaned: String = t.chars().filter(|c| !matches!(c, ',' | '₹' | '\u{a0}' | ' ')).collect();
    let cleaned = cleaned.trim_start_matches('+');
    if cleaned.is_empty() || cleaned == "-" {
        return None;
    }
    let v: f64 = cleaned.parse().ok()?;
    let v = if neg { -v } else { v };
    Some((v * scale as f64).round() as i64)
}

/// Parse the date formats these documents print: `dd-mm-yyyy`, `dd/mm/yyyy`,
/// and ISO `yyyy-mm-dd` (what the spreadsheet reader emits for date cells).
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let t = s.trim();
    for fmt in ["%d-%m-%Y", "%d/%m/%Y", "%Y-%m-%d", "%d-%b-%Y", "%d %b %Y"] {
        if let Ok(d) = NaiveDate::parse_from_str(t, fmt) {
            return Some(d);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_formats() {
        assert_eq!(parse_paise("1,23,456.78"), Some(12_345_678));
        assert_eq!(parse_paise("₹ 500"), Some(50_000));
        assert_eq!(parse_paise("(500.00)"), Some(-50_000));
        assert_eq!(parse_paise("-803"), Some(-80_300));
        assert_eq!(parse_paise("34028.86"), Some(3_402_886));
        assert_eq!(parse_paise("NA"), None);
        assert_eq!(parse_paise(""), None);
    }

    #[test]
    fn rates_keep_four_decimals() {
        assert_eq!(parse_rate("424.85"), Some(4_248_500));
        assert_eq!(parse_rate("72.9437"), Some(729_437));
    }

    #[test]
    fn quantities() {
        assert_eq!(parse_qty("4065.0"), Some(4065));
        assert_eq!(parse_qty("-20"), Some(-20));
        assert_eq!(parse_qty("50 "), Some(50));
    }

    #[test]
    fn drcr_markers() {
        assert_eq!(parse_paise_drcr("35910.00 CR"), Some(3_591_000));
        assert_eq!(parse_paise_drcr("10.00 DR"), Some(-1_000));
        assert_eq!(parse_paise_drcr("35910.00 D"), Some(-3_591_000));
        assert_eq!(parse_paise_drcr("0.24 dr"), Some(-24));
        // No marker → same as parse_paise (sign kept).
        assert_eq!(parse_paise_drcr("-803"), Some(-80_300));
        assert_eq!(parse_paise_drcr("-3776.04"), Some(-377_604));
        // A DR marker overrides a stray leading sign.
        assert_eq!(parse_paise_drcr("-10.00 CR"), Some(1_000));
        assert_eq!(parse_paise_drcr("NA"), None);
    }

    #[test]
    fn dates() {
        let d = NaiveDate::from_ymd_opt(2024, 10, 16).unwrap();
        assert_eq!(parse_date("16-10-2024"), Some(d));
        assert_eq!(parse_date("16/10/2024"), Some(d));
        assert_eq!(parse_date("2024-10-16"), Some(d));
        assert_eq!(parse_date("nope"), None);
    }
}
