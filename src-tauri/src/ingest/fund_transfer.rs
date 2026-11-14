//! Fund-transfer (cross-company transfer) detection.
//!
//! A fund transfer is the cross-company sibling of a contra: money moving
//! between two accounts we manage that belong to **different companies** —
//! e.g. Company A's current account paying into Company B's overdraft. On a
//! statement it carries the same signal as a contra (the narration mentions
//! the other account, by its last four digits or its full account number), but
//! because the counterpart lives in another company's books it is labeled a
//! *fund transfer* rather than a contra.
//!
//! This module is the pure text signal — which of our other-company accounts a
//! narration references. The matching mechanism is shared with contra; the
//! opposite-side date/amount match against stored entries is reused from the
//! store layer (it is company-agnostic).

use std::collections::HashSet;

/// An account we manage in *another* company, for fund-transfer matching.
#[derive(Debug, Clone)]
pub struct ExternalAccount {
    pub ledger_guid: String,
    pub ledger_name: String,
    pub company: String,
    /// Digits-only form of the account number, as known to us.
    pub account_digits: String,
}

/// The other-company accounts a narration appears to reference, in the order
/// they are given. Uses the same account-number signal as contra detection
/// ([`crate::ingest::contra::account_in_runs`]) — a clean masked tail or a
/// full account number embedded in the text. Each account is reported once.
pub fn referenced<'a>(particulars: &str, accounts: &'a [ExternalAccount]) -> Vec<&'a ExternalAccount> {
    let runs = crate::ingest::contra::digit_runs(particulars);
    let mut seen = HashSet::new();
    accounts
        .iter()
        .filter(|a| crate::ingest::contra::account_in_runs(&runs, &a.account_digits))
        .filter(|a| seen.insert(a.ledger_guid.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(guid: &str, name: &str, company: &str, digits: &str) -> ExternalAccount {
        ExternalAccount {
            ledger_guid: guid.into(),
            ledger_name: name.into(),
            company: company.into(),
            account_digits: digits.into(),
        }
    }

    // The account-number signal itself (masked tail, full number, a UTR that
    // only shares the last four) is `contra::account_in_runs`, tested there.
    #[test]
    fn reports_each_referenced_other_company_account_once_with_its_company() {
        let accounts = vec![
            acct("g-b-od", "B OD A/c", "Company B", "9876500000008164"),
            acct("g-c", "C Bank", "Company C", "50100000003582"),
        ];
        let hits = referenced("TFR TO A/C XXXX8164 AND AGAIN 8164", &accounts);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].ledger_guid.as_str(), hits[0].company.as_str()), ("g-b-od", "Company B"));
    }
}
