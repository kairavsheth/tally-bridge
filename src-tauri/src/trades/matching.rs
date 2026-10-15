//! Small shared helpers for matching trade data to Tally masters: the
//! financial-year name tokens, equity-vs-ETF routing by ISIN, and the name
//! keywords of each charge kind's expense ledger. Assigning masters is the
//! assignment learner's job (`crate::learn`, via `trades::classify`) — the old
//! import-time name heuristics were removed because overlapping partial
//! matches mis-assigned silently. Pure.

use chrono::{Datelike, NaiveDate};

/// Financial-year name tokens for a date (Indian FY, Apr–Mar):
/// 2024-09-24 → ["2425", "24-25", "2024-25", "2024-2025"].
pub fn fy_tokens(d: NaiveDate) -> Vec<String> {
    let start = if d.month() >= 4 { d.year() } else { d.year() - 1 };
    let (a, b) = (start % 100, (start + 1) % 100);
    vec![
        format!("{a:02}{b:02}"),
        format!("{a:02}-{b:02}"),
        format!("{start}-{b:02}"),
        format!("{start}-{}", start + 1),
    ]
}

/// Whether a trade is an ETF / mutual-fund unit (books under the "ETF" ledger)
/// rather than an equity share (the "Shares" ledger). The ISIN is decisive —
/// its 3rd character is `E` for equity and `F` for mutual-fund units (all
/// Indian ETFs are `INF…`) — falling back to the security name naming an ETF
/// only when no (or an unusual) ISIN is present.
pub fn is_etf(isin: Option<&str>, symbol: &str, security_name: Option<&str>) -> bool {
    if let Some(t) = isin.map(str::trim).filter(|s| s.len() == 12) {
        match t.as_bytes()[2].to_ascii_uppercase() {
            b'F' => return true,  // mutual-fund unit / ETF
            b'E' => return false, // equity share — decisive, ignore the name
            _ => {}               // debt etc.: fall through to the name
        }
    }
    let hay = format!("{} {}", symbol, security_name.unwrap_or("")).to_lowercase();
    hay.contains("etf") || hay.contains("bees")
}

/// Name keywords identifying the expense ledger of a normalized charge kind
/// (empty for `other` / unknown kinds). Shared by the heuristic suggestion and
/// the learner's name-match stage.
pub fn charge_keywords(kind: &str) -> &'static [&'static str] {
    match kind {
        "brokerage" => &["brokerage"],
        "stt" => &["stt", "securities transaction"],
        "stampDuty" => &["stamp"],
        "gstIgst" => &["igst"],
        "gstCgst" => &["cgst"],
        "gstSgst" => &["sgst"],
        "gstUtgst" => &["utgst"],
        "exchangeTxn" => &["toc", "exchange transaction", "transaction charge", "turnover charge"],
        "sebi" => &["sebi"],
        "ipft" => &["ipf"],
        "clearing" => &["clearing"],
        "demat" => &["demat", "dp charge"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fy_tokens_follow_the_indian_financial_year() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        assert_eq!(fy_tokens(d("2024-09-24"))[0], "2425");
        assert_eq!(fy_tokens(d("2024-02-14"))[0], "2324");
    }

    #[test]
    fn etf_detection_keys_on_isin_then_name() {
        // ISIN is decisive: INF… = mutual-fund unit / ETF, INE… = equity.
        assert!(is_etf(Some("INF769K01JP9"), "GOLDETF", Some("Mirae Asset Mutual Fund")));
        assert!(!is_etf(Some("INE377Y01014"), "BAJAJHFL", Some("Bajaj Housing Finance")));
        // An INE equity is a share even if its name coincidentally says "ETF".
        assert!(!is_etf(Some("INE000A01001"), "ETFISH LTD", None));
        // No ISIN → fall back to the name (ETF / BeES).
        assert!(is_etf(None, "GOLDBEES", None));
        assert!(is_etf(None, "NIFTYETF", None));
        assert!(!is_etf(None, "HDFCBANK", Some("HDFC Bank Ltd")));
    }
}
