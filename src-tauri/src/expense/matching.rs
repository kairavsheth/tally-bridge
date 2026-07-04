//! Match expense-report rows against already-imported statement entries.
//!
//! An expense row and a statement entry describe the same real transaction
//! when they share the **account** (the expense's home account resolved to a
//! Tally ledger == the entry's locked bank side), the **date** and the
//! **amount**. Particulars are a weak secondary signal (an expense tracker's
//! payee rarely matches a bank narration verbatim), so they only break ties
//! and are reported when they happen to agree — never required.
//!
//! Matching is greedy and one-to-one: each statement entry is claimed by at
//! most one expense row, so two same-day same-amount expenses don't both bind
//! to a single bank line. Pure given its inputs; the command layer supplies
//! the candidate entries from the DB.

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::ingest::dedupe::normalize;

/// A statement-derived entry an expense row could match.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: i64,
    /// GUID of the locked bank side (the account this entry belongs to).
    pub ledger_guid: String,
    pub date: NaiveDate,
    /// Positive paise.
    pub amount: i64,
    pub narration: String,
}

/// The match-relevant projection of one expense row.
#[derive(Debug, Clone)]
pub struct RowInput {
    /// The home account resolved to a ledger GUID, or `None` if still unbound.
    pub ledger_guid: Option<String>,
    pub date: NaiveDate,
    /// Positive paise.
    pub amount_abs: i64,
    pub particulars: Option<String>,
}

/// What an expense row resolved to.
#[derive(Debug, Clone, Default)]
pub struct RowMatch {
    pub entry_id: Option<i64>,
    /// Fields that agreed (e.g. `["date", "account", "amount"]`).
    pub matched_on: Vec<String>,
    /// The matched entry's current narration, for display.
    pub narration: Option<String>,
}

fn particulars_agree(a: &str, b: &str) -> bool {
    let (a, b) = (normalize(a), normalize(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.contains(&b) || b.contains(&a)
}

/// Greedily assign each row to an unused candidate sharing account+date+amount.
pub fn match_rows(rows: &[RowInput], candidates: &[Candidate]) -> Vec<RowMatch> {
    // Bucket candidate positions by (account, date, amount).
    let mut buckets: HashMap<(String, NaiveDate, i64), Vec<usize>> = HashMap::new();
    for (pos, c) in candidates.iter().enumerate() {
        buckets
            .entry((c.ledger_guid.clone(), c.date, c.amount))
            .or_default()
            .push(pos);
    }
    let mut used = vec![false; candidates.len()];

    rows.iter()
        .map(|row| {
            let Some(guid) = row.ledger_guid.as_deref() else {
                return RowMatch::default();
            };
            let Some(positions) = buckets.get(&(guid.to_string(), row.date, row.amount_abs)) else {
                return RowMatch::default();
            };
            // Among unused candidates in this bucket, prefer one whose narration
            // agrees with the particulars; otherwise take the first free one.
            let free: Vec<usize> = positions.iter().copied().filter(|&p| !used[p]).collect();
            if free.is_empty() {
                return RowMatch::default();
            }
            let particulars = row.particulars.as_deref().unwrap_or("");
            let chosen = free
                .iter()
                .copied()
                .find(|&p| !particulars.is_empty() && particulars_agree(particulars, &candidates[p].narration))
                .unwrap_or(free[0]);
            used[chosen] = true;

            let mut matched_on = vec!["date".into(), "account".into(), "amount".into()];
            if !particulars.is_empty() && particulars_agree(particulars, &candidates[chosen].narration) {
                matched_on.push("particulars".into());
            }
            RowMatch {
                entry_id: Some(candidates[chosen].id),
                matched_on,
                narration: Some(candidates[chosen].narration.clone()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn cand(id: i64, guid: &str, date: &str, amount: i64, narration: &str) -> Candidate {
        Candidate { id, ledger_guid: guid.into(), date: d(date), amount, narration: narration.into() }
    }

    fn row(guid: Option<&str>, date: &str, amount: i64, particulars: Option<&str>) -> RowInput {
        RowInput {
            ledger_guid: guid.map(Into::into),
            date: d(date),
            amount_abs: amount,
            particulars: particulars.map(Into::into),
        }
    }

    #[test]
    fn matches_on_account_date_amount() {
        let cands = vec![cand(7, "g1", "2026-05-01", 50_000, "UPI SWIGGY ORDER")];
        let rows = vec![row(Some("g1"), "2026-05-01", 50_000, Some("Swiggy"))];
        let m = match_rows(&rows, &cands);
        assert_eq!(m[0].entry_id, Some(7));
        assert!(m[0].matched_on.contains(&"particulars".to_string()));
    }

    #[test]
    fn unbound_account_never_matches() {
        let cands = vec![cand(7, "g1", "2026-05-01", 50_000, "X")];
        let rows = vec![row(None, "2026-05-01", 50_000, None)];
        assert_eq!(match_rows(&rows, &cands)[0].entry_id, None);
    }

    #[test]
    fn greedy_one_to_one_assignment() {
        // Two identical expenses, one bank line -> only the first binds.
        let cands = vec![cand(7, "g1", "2026-05-01", 50_000, "X")];
        let rows = vec![
            row(Some("g1"), "2026-05-01", 50_000, None),
            row(Some("g1"), "2026-05-01", 50_000, None),
        ];
        let m = match_rows(&rows, &cands);
        assert_eq!(m[0].entry_id, Some(7));
        assert_eq!(m[1].entry_id, None);
    }

    #[test]
    fn wrong_amount_or_account_does_not_match() {
        let cands = vec![cand(7, "g1", "2026-05-01", 50_000, "X")];
        assert_eq!(match_rows(&[row(Some("g1"), "2026-05-01", 49_999, None)], &cands)[0].entry_id, None);
        assert_eq!(match_rows(&[row(Some("g2"), "2026-05-01", 50_000, None)], &cands)[0].entry_id, None);
    }
}
