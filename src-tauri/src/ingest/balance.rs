//! Verify a statement's internal arithmetic and its continuity with what we
//! already expect for the account.
//!
//! Reconciliation is over the rows being **kept** (skipped rows are excluded
//! entirely). If the statement omits an opening balance it is derived from
//! the first kept row's running balance minus that row's amount. Opening
//! continuity against `expected_opening` (Tally book balance + pending) is
//! always checked. The declared totals / closing and the running-balance
//! chain are only enforced when nothing is skipped — once rows are excluded
//! the statement's printed totals no longer describe what we import, so those
//! differences are expected rather than errors.

use crate::models::{BalanceCheck, ParsedTransaction};

/// Credit-card statements round their printed totals (Total Dues, debits,
/// credits) to whole rupees, so a declared figure can differ from the exact
/// paise sum of the transactions by under a rupee. Tolerate that sub-rupee gap
/// in the *declared-vs-computed* checks; the opening continuity against Tally
/// stays exact (Tally holds true paise, never a rounded figure).
const ROUNDING_TOLERANCE_PAISE: i64 = 99;

/// Whether `a` and `b` differ by no more than a credit-card rounding (<₹1).
fn within_rounding(a: i64, b: i64) -> bool {
    (a - b).abs() <= ROUNDING_TOLERANCE_PAISE
}

/// `rows` are all parsed transactions in order; `skip[i]` marks excluded
/// rows. The check is over the kept rows, but it needs every row to compute
/// the continuity opening when initial rows are skipped.
pub fn check(
    balances: &crate::models::StatementBalances,
    rows: &[ParsedTransaction],
    skip: &[bool],
    expected_opening: Option<i64>,
) -> BalanceCheck {
    let skipped = |i: usize| skip.get(i).copied().unwrap_or(false);
    let kept: Vec<&ParsedTransaction> =
        rows.iter().enumerate().filter(|(i, _)| !skipped(*i)).map(|(_, t)| t).collect();
    let has_skips = kept.len() != rows.len();

    let sum_credits: i64 = kept.iter().filter(|t| t.amount > 0).map(|t| t.amount).sum();
    let sum_debits: i64 = kept.iter().filter(|t| t.amount < 0).map(|t| -t.amount).sum();
    let net: i64 = sum_credits - sum_debits;

    // Continuity opening = the balance just before the first kept row.
    let continuity_opening = compute_continuity_opening(balances, rows, skip);
    let computed_closing = continuity_opening.map(|c| c + net);

    let mut problems: Vec<String> = Vec::new();
    let mut rounding_notes: Vec<String> = Vec::new();
    let mut verified_any = false;

    // Continuity with what we expected (always enforced).
    if let (Some(exp), Some(c)) = (expected_opening, continuity_opening) {
        verified_any = true;
        if exp != c {
            problems.push(format!(
                "opening {} ≠ expected {} (a gap or overlap with already-imported data)",
                rupees(c),
                rupees(exp)
            ));
        }
    }

    // Declared totals / closing / running chain only describe the statement as
    // printed, so they are enforced only when nothing was skipped.
    let running = running_consistent(continuity_opening, &kept);
    if !has_skips {
        if let (Some(comp), Some(decl)) = (computed_closing, balances.closing) {
            verified_any = true;
            if comp != decl {
                if within_rounding(comp, decl) {
                    rounding_notes.push(format!(
                        "closing rounded by {}",
                        rupees((decl - comp).abs())
                    ));
                } else {
                    problems.push(format!(
                        "closing {} ≠ opening {} + net {}",
                        rupees(decl),
                        rupees(continuity_opening.unwrap()),
                        rupees(net)
                    ));
                }
            }
        }
        if let Some(decl) = balances.total_debits {
            verified_any = true;
            if decl != sum_debits {
                if within_rounding(decl, sum_debits) {
                    rounding_notes
                        .push(format!("debits rounded by {}", rupees((decl - sum_debits).abs())));
                } else {
                    problems
                        .push(format!("declared debits {} ≠ {}", rupees(decl), rupees(sum_debits)));
                }
            }
        }
        if let Some(decl) = balances.total_credits {
            verified_any = true;
            if decl != sum_credits {
                if within_rounding(decl, sum_credits) {
                    rounding_notes
                        .push(format!("credits rounded by {}", rupees((decl - sum_credits).abs())));
                } else {
                    problems.push(format!(
                        "declared credits {} ≠ {}",
                        rupees(decl),
                        rupees(sum_credits)
                    ));
                }
            }
        }
        if running.is_some() {
            verified_any = true;
        }
        // A broken running chain no longer gates the whole import — each
        // offending row requires its own comment instead (see flagged_rows).
    }

    let (severity, message) = if !problems.is_empty() {
        ("severe", problems.join("; "))
    } else if verified_any {
        let msg = if rounding_notes.is_empty() {
            "balances reconcile".to_string()
        } else {
            format!("balances reconcile ({})", rounding_notes.join("; "))
        };
        ("ok", msg)
    } else {
        ("warning", "no summary balances to verify against".to_string())
    };

    BalanceCheck {
        severity: severity.to_string(),
        message,
        expected_opening,
        statement_opening: continuity_opening,
        computed_closing,
        statement_closing: balances.closing,
        running_consistent: running.unwrap_or(true),
    }
}

/// The balance just before the first kept row. Uses that row's running
/// balance when present; otherwise the statement opening (declared, else
/// derived from the very first row) offset by the leading skipped rows'
/// amounts. Needs every row + skip flag, not just the kept rows.
pub fn compute_continuity_opening(
    balances: &crate::models::StatementBalances,
    rows: &[ParsedTransaction],
    skip: &[bool],
) -> Option<i64> {
    let skipped = |i: usize| skip.get(i).copied().unwrap_or(false);
    let statement_opening = balances
        .opening
        .or_else(|| rows.first().and_then(|f| f.running_balance.map(|rb| rb - f.amount)));
    let first_kept = (0..rows.len()).find(|&i| !skipped(i))?;
    match rows[first_kept].running_balance {
        Some(rb) => Some(rb - rows[first_kept].amount),
        None => statement_opening.map(|o| o + rows[..first_kept].iter().map(|t| t.amount).sum::<i64>()),
    }
}

/// Per-row flag: a kept row whose printed running balance doesn't tally
/// against the previous kept row's balance (re-chained over kept rows).
/// Skipped rows are never flagged.
pub fn flagged_rows(
    balances: &crate::models::StatementBalances,
    rows: &[ParsedTransaction],
    skip: &[bool],
) -> Vec<bool> {
    let skipped = |i: usize| skip.get(i).copied().unwrap_or(false);
    let mut flags = vec![false; rows.len()];
    let mut prev = compute_continuity_opening(balances, rows, skip);
    for (i, r) in rows.iter().enumerate() {
        if skipped(i) {
            continue;
        }
        if let (Some(rb), Some(p)) = (r.running_balance, prev) {
            if rb != p + r.amount {
                flags[i] = true;
            }
        }
        prev = match r.running_balance {
            Some(rb) => Some(rb),
            None => prev.map(|p| p + r.amount),
        };
    }
    flags
}

/// `Some(true/false)` when every kept row has a running balance and the chain
/// can be checked; `None` when running balances are absent.
fn running_consistent(opening: Option<i64>, kept: &[&ParsedTransaction]) -> Option<bool> {
    if kept.is_empty() || kept.iter().any(|t| t.running_balance.is_none()) {
        return None;
    }
    let mut prev = opening;
    for t in kept {
        let actual = t.running_balance.unwrap();
        if let Some(p) = prev {
            if p + t.amount != actual {
                return Some(false);
            }
        }
        prev = Some(actual);
    }
    Some(true)
}

fn rupees(paise: i64) -> String {
    format!("{}.{:02}", paise / 100, (paise % 100).abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::StatementBalances;
    use chrono::NaiveDate;

    fn txn(amount: i64, running: Option<i64>) -> ParsedTransaction {
        ParsedTransaction {
            txn_date: NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            particulars: "x".into(),
            amount,
            reference: None,
            running_balance: running,
            raw: vec![],
            card_holder: None,
            card_holder_card: None,
        }
    }

    fn none(n: usize) -> Vec<bool> {
        vec![false; n]
    }

    #[test]
    fn reconciling_statement_is_ok() {
        let b = StatementBalances {
            opening: Some(3784),
            closing: Some(25184),
            total_debits: Some(75_150_000),
            total_credits: Some(75_171_400),
            ..Default::default()
        };
        // net = +21400; 3784 + 21400 = 25184
        let txns = vec![txn(-75_150_000, None), txn(75_171_400, None)];
        let c = check(&b, &txns, &none(2), None);
        assert_eq!(c.severity, "ok");
    }

    #[test]
    fn closing_mismatch_is_severe() {
        let b = StatementBalances { opening: Some(0), closing: Some(999), ..Default::default() };
        let txns = vec![txn(100, None)];
        let c = check(&b, &txns, &none(1), Some(0));
        assert_eq!(c.severity, "severe");
    }

    #[test]
    fn opening_discontinuity_is_severe() {
        let b = StatementBalances { opening: Some(5000), closing: Some(5100), ..Default::default() };
        let txns = vec![txn(100, None)];
        let c = check(&b, &txns, &none(1), Some(4000)); // expected 4000, statement says 5000
        assert_eq!(c.severity, "severe");
    }

    #[test]
    fn running_balance_inconsistency_flags_the_row_not_global_severe() {
        let b = StatementBalances { opening: Some(1000), ..Default::default() };
        let txns = vec![txn(100, Some(1100)), txn(100, Some(9999))];
        // No declared closing/totals, so a broken running chain alone is not
        // severe — it flags the offending row instead.
        let c = check(&b, &txns, &none(2), None);
        assert_ne!(c.severity, "severe");
        let flags = flagged_rows(&b, &txns, &none(2));
        assert_eq!(flags, vec![false, true]);
    }

    #[test]
    fn sub_rupee_closing_rounding_is_not_severe() {
        // Credit card rounds Total Dues to whole rupees: declared 26144.00 but
        // the exact sum is 26144.12. Opening is the negated OD opening.
        let b = StatementBalances {
            opening: Some(-839_741),
            closing: Some(-2_614_400),
            ..Default::default()
        };
        // net = -17_746_71 (paise); -839_741 + -1_774_671 = -2_614_412.
        let txns = vec![txn(860_101, None), txn(-2_634_772, None)];
        let c = check(&b, &txns, &none(2), Some(-839_741));
        assert_eq!(c.severity, "ok");
        assert!(c.message.contains("rounded"), "message was: {}", c.message);
    }

    #[test]
    fn closing_gap_over_a_rupee_is_still_severe() {
        let b = StatementBalances { opening: Some(0), closing: Some(150), ..Default::default() };
        let txns = vec![txn(300, None)]; // computed 300 vs declared 150 -> 1.50 gap
        let c = check(&b, &txns, &none(1), Some(0));
        assert_eq!(c.severity, "severe");
    }

    #[test]
    fn no_balances_is_a_soft_warning() {
        let c = check(&StatementBalances::default(), &[txn(100, None)], &none(1), None);
        assert_eq!(c.severity, "warning");
    }

    #[test]
    fn derives_opening_from_first_row_when_missing() {
        // No declared opening; first row is +1000 ending at 1500 -> opening 500.
        let b = StatementBalances { closing: Some(1600), ..Default::default() };
        let txns = vec![txn(1000, Some(1500)), txn(100, Some(1600))];
        let c = check(&b, &txns, &none(2), None);
        assert_eq!(c.statement_opening, Some(500));
        assert_eq!(c.computed_closing, Some(1600));
        assert_eq!(c.severity, "ok");
    }

    #[test]
    fn leading_skip_offsets_via_first_kept_running_balance() {
        // Row 0 skipped (+500 -> 1500), row 1 kept (+1000 -> 2500). The balance
        // before the kept row is 1500, which is what Tally should match.
        let b = StatementBalances { opening: Some(1000), ..Default::default() };
        let rows = vec![txn(500, Some(1500)), txn(1000, Some(2500))];
        let skip = vec![true, false];
        assert_eq!(check(&b, &rows, &skip, Some(1500)).severity, "ok");
        assert_eq!(check(&b, &rows, &skip, Some(1000)).severity, "severe");
    }

    #[test]
    fn leading_skip_offsets_opening_when_first_kept_lacks_running() {
        // The first KEPT row has no running balance, so the offset must come
        // from the leading skipped row's amount: opening 1000 + 500 = 1500.
        let b = StatementBalances { opening: Some(1000), ..Default::default() };
        let rows = vec![txn(500, Some(1500)), txn(1000, None)];
        let skip = vec![true, false];
        assert_eq!(check(&b, &rows, &skip, Some(1500)).severity, "ok");
        assert_eq!(check(&b, &rows, &skip, Some(1000)).severity, "severe");
    }

    #[test]
    fn skips_relax_declared_checks_but_keep_opening_continuity() {
        // Declared totals describe all rows; with a skip they no longer match
        // the kept sum, but that must NOT be severe. Opening continuity still is.
        let b = StatementBalances {
            opening: Some(1000),
            closing: Some(5000),
            total_debits: Some(0),
            total_credits: Some(4000),
            ..Default::default()
        };
        // Row 0 kept (+1000 -> 2000), row 1 skipped.
        let rows = vec![txn(1000, Some(2000)), txn(3000, Some(5000))];
        let skip = vec![false, true];
        assert_eq!(check(&b, &rows, &skip, Some(1000)).severity, "ok");
        assert_eq!(check(&b, &rows, &skip, Some(7777)).severity, "severe");
    }
}
