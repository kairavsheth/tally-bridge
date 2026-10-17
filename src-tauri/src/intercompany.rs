//! Intercompany account linking — pure logic (no I/O): finding links that
//! Tally already records across **every** pair of companies, and checking that
//! the two sides of each link carry equal and opposite balances.
//!
//! A link couples company A's Family-Loan / Add-on-Card ledger for B with B's
//! ledger for A. Whatever A is owed by B, B owes A — so in Tally's sign
//! convention (negative = debit, positive = credit) the two closing balances
//! must **sum to zero**. DB/Tally context is wired in `commands/intercompany`.

use crate::models::{BalanceStatus, LinkGroupKind, TallyLedger};

/// A reciprocal LINKEDCOMPANY/LINKEDLEDGER pair found in Tally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundLink {
    pub company_a: String,
    pub ledger_a_guid: String,
    pub ledger_a_name: String,
    pub company_b: String,
    pub ledger_b_guid: String,
    pub ledger_b_name: String,
    pub kind: LinkGroupKind,
}

/// Every link already recorded in Tally across all company combinations:
/// each linkable ledger whose UDFs point at a ledger (by GUID) in another
/// company, of the same group kind, which points straight back. A one-sided
/// UDF is never guessed at. Each pair is reported once (in input order).
pub fn reciprocal_links(companies: &[(String, Vec<TallyLedger>)]) -> Vec<FoundLink> {
    let mut found = Vec::new();
    for (i, (company_a, ledgers_a)) in companies.iter().enumerate() {
        for (company_b, ledgers_b) in companies.iter().skip(i + 1) {
            for a in ledgers_a.iter().filter(|l| l.link_group.is_some()) {
                let (Some(lc), Some(ll)) = (&a.linked_company_guid, &a.linked_ledger_guid) else {
                    continue;
                };
                if lc.trim() != company_b {
                    continue;
                }
                let Some(b) = ledgers_b
                    .iter()
                    .find(|b| b.link_group == a.link_group && b.guid == ll.trim())
                else {
                    continue;
                };
                let reciprocal = b.linked_company_guid.as_deref().is_some_and(|c| c.trim() == company_a)
                    && b.linked_ledger_guid.as_deref().is_some_and(|l| l.trim() == a.guid);
                if reciprocal {
                    found.push(FoundLink {
                        company_a: company_a.clone(),
                        ledger_a_guid: a.guid.clone(),
                        ledger_a_name: a.name.clone(),
                        company_b: company_b.clone(),
                        ledger_b_guid: b.guid.clone(),
                        ledger_b_name: b.name.clone(),
                        kind: a.link_group.unwrap(),
                    });
                }
            }
        }
    }
    found
}

/// The comparison for one link. Amounts in paise, Tally's sign (positive =
/// credit); `pending_*` is the net of the app's active, unpushed entries on
/// that ledger in the same sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalanceComparison {
    /// `balance_a + balance_b` — zero when they tally.
    pub difference: Option<i64>,
    /// The difference once pending entries are pushed.
    pub projected_difference: Option<i64>,
    pub status: BalanceStatus,
}

pub fn compare_balances(
    balance_a: Option<i64>,
    balance_b: Option<i64>,
    pending_a: i64,
    pending_b: i64,
) -> BalanceComparison {
    let (Some(a), Some(b)) = (balance_a, balance_b) else {
        return BalanceComparison { difference: None, projected_difference: None, status: BalanceStatus::Unknown };
    };
    let difference = a + b;
    let projected = difference + pending_a + pending_b;
    let status = if difference == 0 {
        BalanceStatus::Matched
    } else if projected == 0 {
        BalanceStatus::PendingPush
    } else {
        BalanceStatus::Mismatch
    };
    BalanceComparison { difference: Some(difference), projected_difference: Some(projected), status }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(guid: &str, kind: Option<LinkGroupKind>, link: Option<(&str, &str)>) -> TallyLedger {
        TallyLedger {
            guid: guid.into(),
            name: format!("L {guid}"),
            link_group: kind,
            linked_company_guid: link.map(|l| l.0.into()),
            linked_ledger_guid: link.map(|l| l.1.into()),
            parent_card_ledger_guid: None,
            ..Default::default()
        }
    }

    #[test]
    fn finds_reciprocal_pairs_across_every_company_combination() {
        let fl = Some(LinkGroupKind::FamilyLoan);
        let companies = vec![
            ("A".to_string(), vec![ledger("a1", fl, Some(("B", "b1"))), ledger("a2", fl, Some(("C", "c1")))]),
            ("B".to_string(), vec![ledger("b1", fl, Some(("A", "a1")))]),
            ("C".to_string(), vec![ledger("c1", fl, Some((" A ", "a2")))]),
        ];
        let found = reciprocal_links(&companies);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].ledger_a_guid.as_str(), found[0].ledger_b_guid.as_str()), ("a1", "b1"));
        assert_eq!((found[1].company_b.as_str(), found[1].ledger_b_guid.as_str()), ("C", "c1"));
    }

    #[test]
    fn ignores_one_sided_or_cross_group_links() {
        let companies = vec![
            (
                "A".to_string(),
                vec![
                    ledger("a1", Some(LinkGroupKind::FamilyLoan), Some(("B", "b1"))),
                    ledger("a2", Some(LinkGroupKind::FamilyLoan), Some(("B", "b2"))),
                ],
            ),
            (
                "B".to_string(),
                vec![
                    // Points elsewhere.
                    ledger("b1", Some(LinkGroupKind::FamilyLoan), Some(("A", "zz"))),
                    // Reciprocal, but an add-on card.
                    ledger("b2", Some(LinkGroupKind::AddonCard), Some(("A", "a2"))),
                ],
            ),
        ];
        assert!(reciprocal_links(&companies).is_empty());
    }

    #[test]
    fn equal_and_opposite_balances_match() {
        // A lent 1,000 to B: A's ledger debit (-), B's ledger credit (+).
        let c = compare_balances(Some(-100_000), Some(100_000), 0, 0);
        assert_eq!(c.status, BalanceStatus::Matched);
        assert_eq!(c.difference, Some(0));
    }

    #[test]
    fn pending_entries_that_close_the_gap_are_not_a_mismatch() {
        // B hasn't pushed its credit of 1,000 yet.
        let c = compare_balances(Some(-100_000), Some(0), 0, 100_000);
        assert_eq!(c.status, BalanceStatus::PendingPush);
        assert_eq!(c.difference, Some(-100_000));
        assert_eq!(c.projected_difference, Some(0));
    }

    #[test]
    fn unexplained_gap_is_a_mismatch_and_missing_side_unknown() {
        assert_eq!(compare_balances(Some(-100_000), Some(90_000), 0, 0).status, BalanceStatus::Mismatch);
        // Tallies in Tally; the projected gap is reported but not alerted.
        let c = compare_balances(Some(-5), Some(5), 7, 0);
        assert_eq!((c.status, c.projected_difference), (BalanceStatus::Matched, Some(7)));
        assert_eq!(compare_balances(None, Some(5), 0, 0).status, BalanceStatus::Unknown);
    }
}
