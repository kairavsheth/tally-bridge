//! Transaction-table region detection.
//!
//! Finds the largest contiguous block of rows that *look like* bank
//! transactions (date-like value + amount-like value, consistent column
//! count), bridging page breaks and repeated headers, and trimming the
//! metadata above and footers (totals, disclaimers) below.

use std::collections::HashMap;
use std::sync::OnceLock;

use chrono::NaiveDate;
use regex::Regex;

use super::columns;

#[derive(Debug)]
pub struct Region {
    /// First row of the transaction body (inclusive).
    pub start: usize,
    /// One past the last transaction row.
    pub end: usize,
    /// The dominant column count of the table.
    pub width: usize,
    /// Row index of the detected header row, if any.
    pub header: Option<usize>,
}

pub fn find_transaction_region(rows: &[Vec<String>]) -> Option<Region> {
    // Dominant column count among transaction-shaped rows.
    let mut freq: HashMap<usize, usize> = HashMap::new();
    for r in rows {
        if transaction_like(r) {
            *freq.entry(r.len()).or_default() += 1;
        }
    }
    let width = freq.into_iter().max_by_key(|&(w, n)| (n, w))?.0;

    // The table spans from the first to the last transaction-shaped row of
    // that width. This deliberately reaches across page breaks: in multipage
    // statements each page repeats the header block, column headers and
    // rulers, and a "Continue" marker sits between pages — none of which are
    // transaction-shaped, so they are dropped by the caller's body filter.
    // The trailing summary block is likewise excluded (it carries no date).
    let mut indices = (0..rows.len()).filter(|&i| rows[i].len() == width && transaction_like(&rows[i]));
    let start = indices.next()?;
    let end = indices.next_back().unwrap_or(start) + 1;

    // Header: nearest header-looking row just above the body.
    let header = (start.saturating_sub(6)..start)
        .rev()
        .find(|&i| rows[i].len() == width && header_like(&rows[i]))
        .or_else(|| (start.saturating_sub(6)..start).rev().find(|&i| header_like(&rows[i])));

    Some(Region { start, end, width, header })
}

/// A row that plausibly is a transaction: at least 3 columns, something
/// date-like and something amount-like.
pub fn transaction_like(row: &[String]) -> bool {
    row.len() >= 3
        && row.iter().any(|f| date_like(f))
        && row.iter().any(|f| amount_like(f) && !date_like(f))
}

const HEADER_WORDS: &[&str] = &[
    "date", "narration", "description", "particular", "detail", "remark", "debit", "credit",
    "withdrawal", "deposit", "amount", "balance", "chq", "cheque", "ref", "type", "mode", "utr",
];

/// A row that looks like a column-header row: several banking keywords,
/// no actual data values.
pub fn header_like(row: &[String]) -> bool {
    let hits = row
        .iter()
        .filter(|f| {
            let n = columns::normalize(f);
            !n.is_empty() && HEADER_WORDS.iter().any(|w| n.contains(w))
        })
        .count();
    hits >= 2 && !row.iter().any(|f| date_like(f))
}

fn date_regexes() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        vec![
            // 01-01-26, 01/01/2026, 1.1.2026 (+ optional time)
            // (card statements: "18/09/2026 / 18:30", "18/09/2026, 18:30")
            Regex::new(r"(?i)^\d{1,2}[-/.]\d{1,2}[-/.]\d{2,4}((\s+|\s*[/,|-]\s*)\d{1,2}:\d{2}(:\d{2})?(\s*[ap]m)?)?$")
                .unwrap(),
            // 2026-01-01 (+ optional time)
            Regex::new(r"^\d{4}[-/]\d{1,2}[-/]\d{1,2}(\s+\d{1,2}:\d{2}(:\d{2})?)?$").unwrap(),
            // 01-Jan-2026, 1 January 26
            Regex::new(r"(?i)^\d{1,2}[-/ ][a-z]{3,9}[-/ ]\d{2,4}$").unwrap(),
        ]
    })
}

pub fn date_like(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && date_regexes().iter().any(|re| re.is_match(s))
}

pub fn amount_like(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)^[-+]?\(?\s*(?:₹|rs\.?|inr)?\s*\d[\d,]*(?:\.\d+)?\s*\)?\s*(?:cr|dr)?\.?$")
            .unwrap()
    });
    let s = s.trim();
    !s.is_empty() && re.is_match(s)
}

const DATE_FORMATS: &[&str] = &[
    "%d-%m-%Y", "%d/%m/%Y", "%d.%m.%Y", "%Y-%m-%d", "%Y/%m/%d", "%d-%b-%Y", "%d/%b/%Y",
    "%d %b %Y", "%d %B %Y", "%d-%m-%y", "%d/%m/%y", "%d.%m.%y", "%d-%b-%y",
];

/// Parse a statement date. Day-first formats take priority (Indian banks).
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    for f in DATE_FORMATS {
        if let Ok(d) = NaiveDate::parse_from_str(s, f) {
            return window_two_digit_year(d);
        }
    }
    // Retry without a trailing time component.
    if let Some((head, _)) = s.split_once(char::is_whitespace) {
        for f in DATE_FORMATS {
            if let Ok(d) = NaiveDate::parse_from_str(head, f) {
                return window_two_digit_year(d);
            }
        }
    }
    None
}

/// chrono's `%Y` happily parses 2-digit years as year 26 AD; apply the
/// usual 00-68 -> 20xx, 69-99 -> 19xx window instead.
fn window_two_digit_year(d: NaiveDate) -> Option<NaiveDate> {
    use chrono::Datelike;
    if d.year() >= 100 {
        Some(d)
    } else if d.year() <= 68 {
        d.with_year(d.year() + 2000)
    } else {
        d.with_year(d.year() + 1900)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_likeness() {
        assert!(date_like("01-01-26"));
        assert!(date_like("2026-01-31"));
        assert!(date_like("01-Jan-2026"));
        assert!(date_like("01/01/2026 14:30:00"));
        assert!(date_like("18/09/2026 / 18:30"));
        assert_eq!(parse_date("18/09/2026 / 18:30"), NaiveDate::from_ymd_opt(2026, 9, 18));
        assert!(!date_like("1,234.56"));
        assert!(!date_like("NEFT-000123"));
    }

    #[test]
    fn amount_likeness() {
        assert!(amount_like("1,23,456.78"));
        assert!(amount_like("₹ 500"));
        assert!(amount_like("(500.00)"));
        assert!(amount_like("500.00 Cr"));
        assert!(amount_like("-1200"));
        assert!(!amount_like("01-01-2026"));
        assert!(!amount_like("UPI/AMAZON"));
        assert!(!amount_like(""));
    }

    #[test]
    fn parses_common_dates() {
        let d = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        assert_eq!(parse_date("02-01-2026"), Some(d));
        assert_eq!(parse_date("02/01/26"), Some(d));
        assert_eq!(parse_date("2026-01-02"), Some(d));
        assert_eq!(parse_date("02-Jan-2026"), Some(d));
        assert_eq!(parse_date("02/01/2026 09:15"), Some(d));
        assert_eq!(parse_date("total"), None);
    }
}
