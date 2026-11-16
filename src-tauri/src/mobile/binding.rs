//! Rank a company's ledgers for a phone's account (pure).
//!
//! The same signals statement import uses (`ingest::account`): the SMS tail
//! against the ledger's `<BANKDETAILS>` number (`ingest::entity`, at least four
//! matching digits) and the tail as a number in the ledger's name ("HDFC CC
//! 4321"). Eligible ledgers are bank / bank-OD / add-on-card ledgers. Exactly
//! one hit (by either signal) is an auto binding; several, or none, wait for a
//! person. The institution and kind are deliberately not signals: a wrong
//! auto binding is worse than asking once.

use crate::ingest::contra::digit_runs;
use crate::ingest::entity::match_account;
use crate::models::{LinkGroupKind, TallyLedger};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitBy {
    AccountNumber,
    Name,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerHit {
    pub guid: String,
    pub by: HitBy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRank {
    /// Account-number hits first, then name-only, each in input order.
    pub hits: Vec<LedgerHit>,
    /// Set when there is exactly one hit.
    pub auto: Option<String>,
}

fn eligible(l: &TallyLedger) -> bool {
    l.is_bank || l.is_od || l.link_group == Some(LinkGroupKind::AddonCard)
}

fn name_has_tail(name: &str, tail: &str) -> bool {
    digit_runs(name).iter().any(|r| r == tail || (tail.len() >= 4 && r.len() > tail.len() && r.ends_with(tail)))
}

pub fn rank_ledgers(tail: &str, ledgers: &[TallyLedger]) -> BindingRank {
    let tail: String = tail.chars().filter(char::is_ascii_digit).collect();
    let mut hits = Vec::new();
    if tail.is_empty() {
        return BindingRank { hits, auto: None };
    }
    for l in ledgers.iter().filter(|l| eligible(l)) {
        let by_no = tail.len() >= 4
            && l.bank_account_no.is_some()
            && match_account(Some(&tail), l.bank_account_no.as_deref()).status == "matched";
        let by_name = name_has_tail(&l.name, &tail);
        let by = match (by_no, by_name) {
            (true, true) => HitBy::Both,
            (true, false) => HitBy::AccountNumber,
            (false, true) => HitBy::Name,
            _ => continue,
        };
        hits.push(LedgerHit { guid: l.guid.clone(), by });
    }
    hits.sort_by_key(|h| h.by == HitBy::Name); // stable: number hits first
    let auto = (hits.len() == 1).then(|| hits[0].guid.clone());
    BindingRank { hits, auto }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(guid: &str, name: &str, acct: Option<&str>, bank: bool, link: Option<LinkGroupKind>) -> TallyLedger {
        serde_json::from_value(serde_json::json!({
            "guid": guid, "name": name, "parent": null, "isBank": bank, "bankAccountNo": acct,
            "openingBalance": null, "closingBalance": null,
            "linkGroup": link.map(|k| k.as_str()),
        }))
        .unwrap()
    }

    #[test]
    fn account_number_hit_is_auto() {
        let ls = [
            l("a", "HDFC Savings", Some("5010012344321"), true, None),
            l("b", "ICICI Savings", Some("0000000009999"), true, None),
        ];
        let r = rank_ledgers("4321", &ls);
        assert_eq!(r.auto.as_deref(), Some("a"));
        assert_eq!(r.hits, vec![LedgerHit { guid: "a".into(), by: HitBy::AccountNumber }]);
    }

    #[test]
    fn masked_ledger_number_matches() {
        let ls = [l("a", "Card", Some("4567XXXXXX4321"), true, None)];
        assert_eq!(rank_ledgers("4321", &ls).auto.as_deref(), Some("a"));
    }

    #[test]
    fn name_hit_is_auto_when_alone() {
        let ls = [l("a", "HDFC CC 4321", None, true, None), l("b", "HDFC CC 8765", None, true, None)];
        let r = rank_ledgers("4321", &ls);
        assert_eq!(r.auto.as_deref(), Some("a"));
        assert_eq!(r.hits[0].by, HitBy::Name);
    }

    #[test]
    fn two_hits_means_no_auto_number_hits_first() {
        let ls = [
            l("n", "HDFC CC 4321", None, true, None),
            l("a", "Savings", Some("111114321"), true, None),
        ];
        let r = rank_ledgers("4321", &ls);
        assert_eq!(r.auto, None);
        assert_eq!(r.hits.iter().map(|h| h.guid.as_str()).collect::<Vec<_>>(), ["a", "n"]);
        // Both signals on one ledger count once.
        let ls = [l("x", "HDFC 4321", Some("99994321"), true, None)];
        let r = rank_ledgers("4321", &ls);
        assert_eq!((r.auto.as_deref(), r.hits[0].by), (Some("x"), HitBy::Both));
    }

    #[test]
    fn short_tail_uses_name_only() {
        let ls = [l("a", "Card 321", Some("00004321"), true, None)];
        let r = rank_ledgers("321", &ls);
        assert_eq!(r.hits, vec![LedgerHit { guid: "a".into(), by: HitBy::Name }]);
        // 3 digits never match a bank account number on their own.
        let ls = [l("a", "Card", Some("00004321"), true, None)];
        assert_eq!(rank_ledgers("321", &ls).auto, None);
    }

    #[test]
    fn only_bank_od_and_addon_ledgers_are_eligible() {
        let ls = [
            l("e", "Expenses 4321", None, false, None),
            l("loan", "Loan 4321", None, false, Some(LinkGroupKind::FamilyLoan)),
            l("addon", "Add-on 4321", None, false, Some(LinkGroupKind::AddonCard)),
        ];
        let r = rank_ledgers("4321", &ls);
        assert_eq!(r.auto.as_deref(), Some("addon"));
    }

    #[test]
    fn name_digit_run_must_equal_tail_or_end_with_it() {
        let ls = [l("a", "Card 14321 x", None, true, None), l("b", "Card 43210", None, true, None)];
        let r = rank_ledgers("4321", &ls);
        assert_eq!(r.auto.as_deref(), Some("a"));
    }

    #[test]
    fn empty_tail_ranks_nothing() {
        assert_eq!(rank_ledgers("", &[l("a", "x", None, true, None)]).hits, vec![]);
    }
}
