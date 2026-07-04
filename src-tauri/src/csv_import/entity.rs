//! Entity extraction: pull the account / card / demat / folio / client
//! number out of the statement's leading metadata rows.

use std::sync::OnceLock;

use regex::Regex;

use super::table;

fn label_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:account|a/?c|card|demat|folio|client|customer|ucc|cif|crn)\b\s*(?:no|number|num|id)?\.?\b",
        )
        .unwrap()
    })
}

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9][A-Za-z0-9*\-]{3,}[A-Za-z0-9]").unwrap())
}

fn grouped_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Space/dash-grouped numbers, possibly masked: "4375 46XX XXXX 8164".
    RE.get_or_init(|| Regex::new(r"(?:[0-9Xx*]{2,6}[ \-]){2,}[0-9Xx*]{2,6}").unwrap())
}

/// Extract the entity identifier from the metadata rows above the
/// transaction table, e.g. "Account No : 50100123456789" or
/// "Card No: 4111XXXXXXXX1111".
pub fn extract(meta_rows: &[Vec<String>]) -> Option<String> {
    // Pass 1: a labelled identifier ("Account No", "Card No", "Client ID"...).
    for row in meta_rows {
        let line = row.join(" ");
        if let Some(m) = label_re().find(&line) {
            let tail = &line[m.end()..];
            for g in grouped_re().find_iter(tail) {
                if id_chars(g.as_str()) >= 8 && !table::date_like(g.as_str()) {
                    return Some(g.as_str().to_string());
                }
            }
            for tok in token_re().find_iter(tail) {
                if looks_like_id(tok.as_str()) {
                    return Some(tok.as_str().to_string());
                }
            }
        }
    }
    // Pass 2: any standalone long digit run (bare account numbers).
    static DIGITS: OnceLock<Regex> = OnceLock::new();
    let digits = DIGITS.get_or_init(|| Regex::new(r"\b\d{9,18}\b").unwrap());
    for row in meta_rows {
        let line = row.join(" ");
        if let Some(m) = digits.find(&line) {
            return Some(m.as_str().to_string());
        }
    }
    None
}

/// An identifier has plenty of digits/mask characters and is not a date.
fn looks_like_id(tok: &str) -> bool {
    id_chars(tok) >= 4 && !table::date_like(tok)
}

fn id_chars(tok: &str) -> usize {
    tok.chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'x' | 'X' | '*'))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<Vec<String>> {
        lines.iter().map(|l| vec![l.to_string()]).collect()
    }

    #[test]
    fn labelled_account_number() {
        let r = rows(&["HDFC BANK", "Account No : 50100123456789"]);
        assert_eq!(extract(&r).as_deref(), Some("50100123456789"));
    }

    #[test]
    fn masked_card_number() {
        let r = rows(&["Card Number: 4111-XXXX-XXXX-1111"]);
        assert_eq!(extract(&r).as_deref(), Some("4111-XXXX-XXXX-1111"));
    }

    #[test]
    fn space_grouped_masked_card_number() {
        let r = rows(&["Card No: 4375 46XX XXXX 8164"]);
        assert_eq!(extract(&r).as_deref(), Some("4375 46XX XXXX 8164"));
    }

    #[test]
    fn ignores_dates_near_labels() {
        let r = rows(&["Account statement as on 01-01-2026", "A/C No: 998877665544"]);
        assert_eq!(extract(&r).as_deref(), Some("998877665544"));
    }

    #[test]
    fn none_when_absent() {
        assert_eq!(extract(&rows(&["Just a title", "No ids here"])), None);
    }
}
