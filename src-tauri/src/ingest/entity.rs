//! Confirm the statement's account number against the chosen ledger.
//!
//! Either side may be masked (only the last few digits visible), so we
//! compare the longest common suffix of their digit-only forms. Four or more
//! matching trailing digits is treated as a confident match.

use crate::models::EntityMatch;

const MIN_MATCH_DIGITS: usize = 4;

pub fn match_account(extracted: Option<&str>, ledger_account: Option<&str>) -> EntityMatch {
    let ext = extracted.map(digits).filter(|d| !d.is_empty());
    let led = ledger_account.map(digits).filter(|d| !d.is_empty());

    let (status, message) = match (&ext, &led) {
        (Some(a), Some(b)) => {
            let common = common_suffix(a, b);
            let available = a.len().min(b.len());
            if common >= MIN_MATCH_DIGITS {
                ("matched", format!("account matches on last {common} digits"))
            } else if available >= MIN_MATCH_DIGITS {
                (
                    "mismatch",
                    "statement account number does not match the selected ledger — double-check before saving".to_string(),
                )
            } else {
                (
                    "unknown",
                    "too few visible digits to confirm the account — double-check before saving".to_string(),
                )
            }
        }
        (None, _) => (
            "unknown",
            "no account number found in the statement — double-check the ledger before saving".to_string(),
        ),
        (_, None) => (
            "unknown",
            "the selected ledger has no bank account number on record — double-check before saving".to_string(),
        ),
    };

    EntityMatch {
        extracted: extracted.map(str::to_string),
        ledger_account: ledger_account.map(str::to_string),
        status: status.to_string(),
        message,
    }
}

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// Length of the longest common suffix of two digit strings.
fn common_suffix(a: &str, b: &str) -> usize {
    a.bytes().rev().zip(b.bytes().rev()).take_while(|(x, y)| x == y).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_card_matches_full_account() {
        let m = match_account(Some("4375 46XX XXXX 8164"), Some("4375460000008164"));
        assert_eq!(m.status, "matched");
    }

    #[test]
    fn masked_account_matches_on_last_four() {
        let m = match_account(Some("xxxxxxxx3582"), Some("50100000003582"));
        assert_eq!(m.status, "matched");
    }

    #[test]
    fn different_accounts_are_a_mismatch() {
        let m = match_account(Some("xxxx1234"), Some("50100000003582"));
        assert_eq!(m.status, "mismatch");
    }

    #[test]
    fn missing_data_is_unknown() {
        assert_eq!(match_account(None, Some("123456789")).status, "unknown");
        assert_eq!(match_account(Some("3582"), None).status, "unknown");
        // Fewer than four visible digits cannot be confirmed.
        assert_eq!(match_account(Some("70"), Some("50100000003582")).status, "unknown");
    }
}
