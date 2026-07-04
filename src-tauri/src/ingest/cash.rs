//! Cash-transaction detection.
//!
//! A bank↔cash movement (an ATM withdrawal, a cash deposit at a branch/CDM,
//! etc.) is a contra between a bank ledger and a Cash-in-Hand ledger. Unlike a
//! bank-to-bank contra it has no opposite statement to merge with — cash leaves
//! no statement of its own — so it is detected from the narration alone and
//! confirmed by the user in the Day Book.
//!
//! This is a pure text signal: whether a narration looks like a cash
//! withdrawal/deposit. The candidate cash ledger and the confirmation live in
//! the command/store layers.

/// Narration tokens that mark a cash withdrawal or deposit. Matched against
/// whole alphanumeric tokens (case-insensitively), so the short abbreviations
/// (`wd`, `atm`) don't fire inside unrelated words.
const CASH_KEYWORDS: &[&str] = &[
    // withdrawals
    "atm", "nwd", "wd", "wdl", "wdr", "withdrawal", "withdraw", "withdrawn",
    // deposits
    "deposit", "deposited", "cdm", // cash-deposit machine
    // generic
    "cash",
];

/// True if the narration looks like a cash withdrawal or deposit.
pub fn is_cash_transaction(particulars: &str) -> bool {
    tokens(particulars).any(|t| CASH_KEYWORDS.contains(&t.as_str()))
}

/// Lower-cased maximal runs of alphanumeric characters.
fn tokens(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_withdrawal_variants() {
        assert!(is_cash_transaction("ATM WDL 12/05 HDFC ATM ANDHERI"));
        assert!(is_cash_transaction("NWD-1234-MUMBAI"));
        assert!(is_cash_transaction("CASH WITHDRAWAL"));
        assert!(is_cash_transaction("Self WD at branch"));
    }

    #[test]
    fn detects_deposit_variants() {
        assert!(is_cash_transaction("CASH DEPOSIT BY SELF"));
        assert!(is_cash_transaction("CDM DEP 9988"));
    }

    #[test]
    fn ignores_unrelated_narration() {
        assert!(!is_cash_transaction("NEFT TO ACME TRADERS"));
        assert!(!is_cash_transaction("UPI/worldwide/payment")); // "wd" only as a substring
        assert!(!is_cash_transaction("SALARY CREDIT"));
    }
}
