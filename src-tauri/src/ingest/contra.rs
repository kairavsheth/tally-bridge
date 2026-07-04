//! Contra (inter-account transfer) detection.
//!
//! A transfer between two of our own accounts appears on both statements.
//! The signal: the particulars of one side mention the *other* account — by
//! its last four digits (masked statements) or by its full account number
//! (unmasked statements) — and there is a matching entry in that other account
//! with the same date and amount on the opposite side.
//!
//! This module provides the pure text signal — which known accounts a
//! narration references. The opposite-side date/amount match against stored
//! entries is done in the store layer.

use std::collections::HashSet;

/// Trailing digits that confirm a match. A *clean* trailing group (a run that
/// is wholly the account's tail, e.g. a masked `XXXX8164`) matches at this
/// length; this is also the floor below which an account is too short to
/// identify.
const MIN_MATCH_DIGITS: usize = 4;

/// A longer, *embedded* digit run (e.g. a full account number sitting inside a
/// transaction reference) must share at least this many trailing digits with a
/// known account to count — enough to tell a real account number from a UTR or
/// cheque number that merely happens to end with the same four digits.
const STRONG_MATCH_DIGITS: usize = 6;

/// An account we own, for contra matching.
#[derive(Debug, Clone)]
pub struct KnownAccount {
    pub ledger_guid: String,
    /// Digits-only form of the account number, as known to us (may itself be
    /// masked to just the tail if that is all Tally holds).
    pub account_digits: String,
}

/// Which known accounts (by GUID) a narration appears to reference. Matches a
/// clean trailing group (the masked last-4 case) or a substantial shared
/// suffix (the full-account-number-in-narration case); see [`account_in_runs`].
pub fn referenced_accounts(particulars: &str, accounts: &[KnownAccount]) -> Vec<String> {
    let runs = digit_runs(particulars);
    let mut seen = HashSet::new();
    accounts
        .iter()
        .filter(|a| account_in_runs(&runs, &a.account_digits))
        .filter(|a| seen.insert(a.ledger_guid.clone()))
        .map(|a| a.ledger_guid.clone())
        .collect()
}

/// Whether a known account number appears in any digit run of a narration.
///
/// A run matches when it shares at least [`MIN_MATCH_DIGITS`] trailing digits
/// with the account *and* either the run is wholly that suffix (a clean tail,
/// e.g. a masked `8164`) or the shared suffix is at least
/// [`STRONG_MATCH_DIGITS`] long (a full account number embedded in the text).
/// The longer-suffix requirement keeps a transaction reference that merely
/// ends in the same four digits from being mistaken for the account.
pub(crate) fn account_in_runs(runs: &[String], account_digits: &str) -> bool {
    if account_digits.len() < MIN_MATCH_DIGITS {
        return false;
    }
    runs.iter().any(|run| {
        let common = common_suffix(run, account_digits);
        common >= MIN_MATCH_DIGITS && (common == run.len() || common >= STRONG_MATCH_DIGITS)
    })
}

/// Digits-only form of an account number, if it has at least four digits.
pub fn account_digits(account: &str) -> Option<String> {
    let digits: String = account.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= MIN_MATCH_DIGITS).then_some(digits)
}

/// The last four digits of an account number (used by expense-report ledger
/// suggestion to match a "home account" to a bank ledger's account no).
pub fn last4(account: &str) -> Option<String> {
    let digits: String = account.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= MIN_MATCH_DIGITS).then(|| digits[digits.len() - 4..].to_string())
}

/// Every maximal run of digits in a string, in order. Shared with
/// [`crate::ingest::fund_transfer`], which applies the same account-number
/// signal to accounts in *other* companies.
pub(crate) fn digit_runs(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else if !run.is_empty() {
            out.push(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out
}

/// Length of the longest common suffix of two digit strings.
fn common_suffix(a: &str, b: &str) -> usize {
    a.bytes().rev().zip(b.bytes().rev()).take_while(|(x, y)| x == y).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(guid: &str, digits: &str) -> KnownAccount {
        KnownAccount { ledger_guid: guid.into(), account_digits: digits.into() }
    }

    #[test]
    fn detects_masked_account_tail_in_narration() {
        let accounts = vec![acct("g-icici", "4375460000008164"), acct("g-hdfc", "50100000003582")];
        let hits = referenced_accounts("NEFT TRANSFER TO A/C XXXX8164 RENT", &accounts);
        assert_eq!(hits, vec!["g-icici"]);
    }

    #[test]
    fn detects_full_account_number_in_narration() {
        // The whole account number is one long digit run — the old isolated
        // four-digit-token rule missed this; the suffix rule catches it.
        let accounts = vec![acct("g-icici", "4375460000008164"), acct("g-hdfc", "50100000003582")];
        let hits = referenced_accounts("IMPS TO 4375460000008164 FUNDING", &accounts);
        assert_eq!(hits, vec!["g-icici"]);
    }

    #[test]
    fn reference_sharing_only_last_four_does_not_match() {
        // A UTR ending in 8164 must not be taken for the account ...8164.
        let accounts = vec![acct("g", "4375460000008164")];
        assert!(referenced_accounts("UPI REF 999998164 PAYMENT", &accounts).is_empty());
    }

    #[test]
    fn last_four_inside_longer_group_does_not_match() {
        let accounts = vec![acct("g", "50100000008164")];
        // 481641 is a 6-digit run whose suffix is 7741, not 8164.
        assert!(referenced_accounts("UPI REF 481641 PAYMENT", &accounts).is_empty());
    }

    #[test]
    fn account_digits_extraction() {
        assert_eq!(account_digits("4375 46XX XXXX 8164").as_deref(), Some("4375468164"));
        assert_eq!(account_digits("xxxxxxxx3582").as_deref(), Some("3582"));
        assert_eq!(account_digits("12").as_deref(), None);
    }
}
