//! Match expense-report rows against already-imported statement entries.
//!
//! An expense row and a statement entry describe the same real transaction
//! when they share the **account** (the expense's home account resolved to a
//! Tally ledger == the entry's locked bank side) and the **amount**, and the
//! dates are within [`DATE_WINDOW_DAYS`] (card posting lag: a tracker records
//! the swipe, the bank the posting a day or three later) — the nearest date
//! wins. When the report's direction is known (an explicit Cr/Dr, a
//! debit/credit split) it must agree too, so a refund never claims the
//! purchase. Particulars are a weak secondary signal (an expense tracker's
//! payee rarely matches a bank narration verbatim), so they only break ties
//! and are reported when they happen to agree — never required.
//!
//! **Add-on cards**: an add-on holder's expense is billed on the parent
//! card's statement (imported in the primary holder's company). A row bound
//! to an add-on card ledger therefore matches entries of the parent card's
//! ledger, and the entry's card-holder column must agree ([`HolderCheck`]):
//! the add-on card number printed beside the holder, else the holder's name.
//! An entry naming someone else is never claimed; one without a holder column
//! still matches (reported as unverified).
//!
//! Matching is greedy and one-to-one: each statement entry is claimed by at
//! most one expense row, so two same-day same-amount expenses don't both bind
//! to a single bank line. Pure given its inputs; the command layer supplies
//! the candidate entries from the DB.

use std::collections::HashMap;

use chrono::NaiveDate;

/// How many days apart an expense row and a statement entry may be dated.
pub const DATE_WINDOW_DAYS: i64 = 3;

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
    /// A deposit (bank on the debit side) rather than a withdrawal.
    pub deposit: bool,
    pub narration: String,
    /// Who used the card (card statements), and the add-on card number
    /// printed beside the holder.
    pub card_holder: Option<String>,
    pub card_holder_card: Option<String>,
}

/// Who an add-on row's entry must have been made by.
#[derive(Debug, Clone, Default)]
pub struct HolderCheck {
    /// Names the add-on holder goes by (their company, the add-on ledger).
    pub names: Vec<String>,
    /// The add-on card number, when the add-on ledger records one.
    pub card: Option<String>,
}

impl HolderCheck {
    /// `Some(true)` = the entry's holder is this add-on holder, `Some(false)`
    /// = someone else, `None` = the entry doesn't say.
    pub fn verdict(&self, holder: Option<&str>, card: Option<&str>) -> Option<bool> {
        if let (Some(mine), Some(theirs)) = (self.card.as_deref(), card) {
            let m = crate::ingest::entity::match_account(Some(theirs), Some(mine));
            if m.status != "unknown" {
                return Some(m.status == "matched");
            }
        }
        let holder = holder.map(str::trim).filter(|h| !h.is_empty())?;
        Some(self.names.iter().any(|n| person_matches(holder, n)))
    }
}

fn name_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphabetic())
        .filter(|t| t.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

/// A card's holder name vs a name the person goes by: enough of the holder's
/// words (initials ignored) appear in it — all of a one-word holder, else at
/// least two, so a sibling sharing the surname doesn't pass.
pub fn person_matches(holder: &str, name: &str) -> bool {
    let h = name_tokens(holder);
    let n = name_tokens(name);
    if h.is_empty() {
        return false;
    }
    let hits = h.iter().filter(|t| n.contains(t)).count();
    hits >= h.len().min(2)
}

/// The match-relevant projection of one expense row.
#[derive(Debug, Clone)]
pub struct RowInput {
    /// The home account resolved to a ledger GUID, or `None` if still unbound.
    pub ledger_guid: Option<String>,
    pub date: NaiveDate,
    /// Positive paise.
    pub amount_abs: i64,
    /// `Some(true)` = money in, `Some(false)` = money out; `None` when the
    /// report doesn't say (an unsigned amount column), so either side matches.
    pub deposit: Option<bool>,
    pub particulars: Option<String>,
    /// Set when the row is an add-on holder's (bound to an add-on card
    /// ledger, matched in the parent card's ledger).
    pub holder: Option<HolderCheck>,
}

/// What an expense row resolved to.
#[derive(Debug, Clone, Default)]
pub struct RowMatch {
    pub entry_id: Option<i64>,
    /// Fields that agreed (e.g. `["date", "account", "amount"]`).
    pub matched_on: Vec<String>,
    /// The matched entry's current narration, for display.
    pub narration: Option<String>,
    /// The matched entry's card holder (card statements), for display.
    pub card_holder: Option<String>,
}

pub(crate) fn particulars_agree(a: &str, b: &str) -> bool {
    let (a, b) = (normalize(a), normalize(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.contains(&b) || b.contains(&a)
}

fn holder_of(row: &RowInput, c: &Candidate) -> Option<bool> {
    row.holder.as_ref()?.verdict(c.card_holder.as_deref(), c.card_holder_card.as_deref())
}

/// Greedily assign each row to an unused candidate sharing account + amount
/// (+ direction when known) dated within the window: the nearest date first,
/// then one whose narration agrees with the particulars, then the earliest.
pub fn match_rows(rows: &[RowInput], candidates: &[Candidate]) -> Vec<RowMatch> {
    // Bucket candidate positions by (account, amount).
    let mut buckets: HashMap<(String, i64), Vec<usize>> = HashMap::new();
    for (pos, c) in candidates.iter().enumerate() {
        buckets.entry((c.ledger_guid.clone(), c.amount)).or_default().push(pos);
    }
    let mut used = vec![false; candidates.len()];

    rows.iter()
        .map(|row| {
            let Some(guid) = row.ledger_guid.as_deref() else {
                return RowMatch::default();
            };
            let Some(positions) = buckets.get(&(guid.to_string(), row.amount_abs)) else {
                return RowMatch::default();
            };
            let particulars = row.particulars.as_deref().unwrap_or("");
            let agrees = |p: usize| !particulars.is_empty() && particulars_agree(particulars, &candidates[p].narration);
            let chosen = positions
                .iter()
                .copied()
                .filter(|&p| !used[p])
                .filter(|&p| row.deposit.map_or(true, |d| d == candidates[p].deposit))
                .filter(|&p| holder_of(row, &candidates[p]) != Some(false))
                .map(|p| (p, (candidates[p].date - row.date).num_days().abs()))
                .filter(|&(_, gap)| gap <= DATE_WINDOW_DAYS)
                .min_by_key(|&(p, gap)| (gap, !agrees(p), p));
            let Some((chosen, gap)) = chosen else {
                return RowMatch::default();
            };
            used[chosen] = true;

            let date = if gap == 0 { "date".to_string() } else { format!("date ±{gap}d") };
            let mut matched_on = vec![date, "account".into(), "amount".into()];
            if agrees(chosen) {
                matched_on.push("particulars".into());
            }
            match holder_of(row, &candidates[chosen]) {
                Some(true) => matched_on.push("card holder".into()),
                None if row.holder.is_some() => matched_on.push("card holder unverified".into()),
                _ => {}
            }
            RowMatch {
                entry_id: Some(candidates[chosen].id),
                matched_on,
                narration: Some(candidates[chosen].narration.clone()),
                card_holder: candidates[chosen].card_holder.clone(),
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
        Candidate {
            id,
            ledger_guid: guid.into(),
            date: d(date),
            amount,
            deposit: false,
            narration: narration.into(),
            card_holder: None,
            card_holder_card: None,
        }
    }

    fn row(guid: Option<&str>, date: &str, amount: i64, particulars: Option<&str>) -> RowInput {
        RowInput {
            ledger_guid: guid.map(Into::into),
            date: d(date),
            amount_abs: amount,
            deposit: None,
            particulars: particulars.map(Into::into),
            holder: None,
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
    fn posting_lag_within_the_window_matches_the_nearest_date() {
        let cands = vec![
            cand(7, "g1", "2026-05-04", 50_000, "X"),
            cand(8, "g1", "2026-05-02", 50_000, "X"),
        ];
        let m = match_rows(&[row(Some("g1"), "2026-05-01", 50_000, None)], &cands);
        assert_eq!(m[0].entry_id, Some(8));
        assert_eq!(m[0].matched_on[0], "date ±1d");
        // Beyond the window: no match.
        assert_eq!(match_rows(&[row(Some("g1"), "2026-04-27", 50_000, None)], &cands)[0].entry_id, None);
    }

    #[test]
    fn known_direction_must_agree() {
        let mut refund = cand(9, "g1", "2026-05-01", 50_000, "REFUND");
        refund.deposit = true;
        let cands = vec![refund];
        let mut expense = row(Some("g1"), "2026-05-01", 50_000, None);
        expense.deposit = Some(false);
        assert_eq!(match_rows(&[expense.clone()], &cands)[0].entry_id, None);
        expense.deposit = None; // unsigned report: either side
        assert_eq!(match_rows(&[expense], &cands)[0].entry_id, Some(9));
    }

    #[test]
    fn wrong_amount_or_account_does_not_match() {
        let cands = vec![cand(7, "g1", "2026-05-01", 50_000, "X")];
        assert_eq!(match_rows(&[row(Some("g1"), "2026-05-01", 49_999, None)], &cands)[0].entry_id, None);
        assert_eq!(match_rows(&[row(Some("g2"), "2026-05-01", 50_000, None)], &cands)[0].entry_id, None);
    }

    #[test]
    fn an_add_on_row_claims_only_its_holders_entry() {
        // The parent card's statement: the primary holder and the add-on
        // holder spent the same amount the same day.
        let primary = Candidate { card_holder: Some("XYZ K DESAI".into()), ..cand(1, "parent", "2026-08-21", 15_000, "FUEL") };
        let addon = Candidate {
            card_holder: Some("ABC DESAI".into()),
            card_holder_card: Some("4567XXXXXX5678".into()),
            ..cand(2, "parent", "2026-08-21", 15_000, "FUEL")
        };
        let check = HolderCheck { names: vec!["Abc Desai".into()], card: None };
        let r = RowInput { holder: Some(check.clone()), ..row(Some("parent"), "2026-08-21", 15_000, None) };
        let m = match_rows(std::slice::from_ref(&r), &[primary.clone(), addon.clone()]);
        assert_eq!(m[0].entry_id, Some(2));
        assert!(m[0].matched_on.contains(&"card holder".to_string()));
        // Only the primary's entry there: not claimed.
        assert_eq!(match_rows(std::slice::from_ref(&r), std::slice::from_ref(&primary))[0].entry_id, None);
        // The add-on card number decides when the ledger records it.
        let by_card = HolderCheck { names: vec![], card: Some("5678".into()) };
        let r2 = RowInput { holder: Some(by_card), ..r.clone() };
        assert_eq!(match_rows(&[r2], &[primary, addon])[0].entry_id, Some(2));
        // No holder column: still matched, as unverified.
        let plain = cand(3, "parent", "2026-08-21", 15_000, "FUEL");
        let m = match_rows(&[r], &[plain]);
        assert_eq!(m[0].entry_id, Some(3));
        assert!(m[0].matched_on.contains(&"card holder unverified".to_string()));
    }

    #[test]
    fn person_names() {
        assert!(person_matches("ABC K DESAI", "Abc Desai (FY 26-27)"));
        assert!(!person_matches("XYZ DESAI", "Abc Desai"));
        assert!(person_matches("ABC", "Abc Desai"));
    }
}
