//! Expense-report import.
//!
//! An expense report is exported by an expense-tracker app and, unlike a bank
//! statement, carries the *classification* a statement can't: which home
//! account paid, a category, tags and a free-text comment. We isolate its
//! transaction table with the same signal-based machinery as statements
//! ([`crate::csv_import::extract_table`]), map its columns onto our targets
//! ([`columns`]), then match each row against already-imported statement
//! entries ([`matching`]) so the match can enrich the existing day-book entry.
//!
//! This module is the pure parse/shape layer; DB lookups and matching against
//! stored entries are wired together in `commands::expense`.

pub mod columns;
pub mod matching;
pub mod routing;

use chrono::NaiveDate;

use crate::csv_import::{amount, table};
use columns::ExpenseColumns;

/// One expense row, shaped to our targets (pre-match, pre-account-resolution).
#[derive(Debug, Clone)]
pub struct ParsedExpenseRow {
    pub txn_date: Option<NaiveDate>,
    /// The home-account text exactly as the tracker wrote it.
    pub account: String,
    /// Signed paise (negative = expense/outflow), best effort.
    pub amount: Option<i64>,
    pub particulars: Option<String>,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub comment: Option<String>,
    /// Leftover columns as (header, value) pairs — nothing is dropped.
    pub metadata: Vec<(String, String)>,
    pub raw: Vec<String>,
}

fn cell(row: &[String], idx: Option<usize>) -> Option<String> {
    idx.and_then(|i| row.get(i))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolve a row's signed amount from whichever amount shape the map uses.
fn row_amount(row: &[String], cols: &ExpenseColumns) -> Option<i64> {
    if let (Some(di), Some(ci)) = (cols.debit, cols.credit) {
        let dr = cell(row, Some(di)).and_then(|s| amount::parse(&s)).map(|(p, _)| p.abs());
        let cr = cell(row, Some(ci)).and_then(|s| amount::parse(&s)).map(|(p, _)| p.abs());
        return match (dr, cr) {
            (Some(d), _) if d != 0 => Some(-d),
            (_, Some(c)) if c != 0 => Some(c),
            _ => None,
        };
    }
    let raw = cell(row, cols.amount)?;
    let (value, marker) = amount::parse(&raw)?;
    // In-cell marker wins; then a separate Dr/Cr indicator column (with the
    // inferred meaning for blanks); then the outflow-by-convention default.
    if let Some(m) = marker {
        return Some(if m == amount::CrDr::Cr { value.abs() } else { -value.abs() });
    }
    if let Some(t) = cols.drcr {
        let raw_ind = row.get(t).map(String::as_str).unwrap_or("");
        let ind = crate::csv_import::columns::indicator_value(raw_ind)
            .or(if raw_ind.trim().is_empty() { cols.drcr_blank } else { None });
        if let Some(m) = ind {
            return Some(if m == amount::CrDr::Cr { value.abs() } else { -value.abs() });
        }
    }
    // No explicit sign/marker/indicator: an expense export's amount is an
    // outflow by convention. (Sign is display-only; matching uses abs.)
    Some(if value > 0 { -value } else { value })
}

/// Shape every body row to our targets under the given column map.
pub fn build_rows(headers: &[String], body: &[Vec<String>], cols: &ExpenseColumns) -> Vec<ParsedExpenseRow> {
    let meta_idx = cols.metadata(headers.len());
    body.iter()
        .map(|row| {
            let metadata = meta_idx
                .iter()
                .filter_map(|&i| cell(row, Some(i)).map(|v| (headers[i].clone(), v)))
                .collect();
            ParsedExpenseRow {
                txn_date: cell(row, cols.date).and_then(|s| table::parse_date(&s)),
                account: cell(row, cols.account).unwrap_or_default(),
                amount: row_amount(row, cols),
                particulars: cell(row, cols.particulars),
                category: cell(row, cols.category),
                tags: cell(row, cols.tags),
                comment: cell(row, cols.comment),
                metadata,
                raw: row.clone(),
            }
        })
        .collect()
}

/// Suggest the Tally ledger a home-account name most likely refers to. The
/// account number's **last four digits** are the strongest, least ambiguous
/// signal (expense trackers usually tag the account with its tail), so try
/// that first; then an exact name; then an *unambiguous* name containment.
/// We deliberately do not guess on a shared word ("HDFC") — a wrong
/// auto-suggestion is worse than none now that accounts can be linked or
/// skipped by hand.
pub fn suggest_ledger<'a>(
    account: &str,
    ledgers: &'a [crate::models::TallyLedger],
) -> Option<&'a crate::models::TallyLedger> {
    use crate::csv_import::columns::normalize;
    use crate::ingest::contra::last4;

    let acc = normalize(account);
    if acc.is_empty() {
        return None;
    }

    // 1. Last-4 digit match against the ledger's bank account number.
    if let Some(tail) = last4(account) {
        if let Some(l) = ledgers
            .iter()
            .find(|l| l.bank_account_no.as_deref().and_then(last4).as_deref() == Some(tail.as_str()))
        {
            return Some(l);
        }
    }

    // 2. Exact (normalized) name match.
    if let Some(l) = ledgers.iter().find(|l| normalize(&l.name) == acc) {
        return Some(l);
    }

    // 3. Name containment, but only when exactly one ledger qualifies — an
    //    ambiguous match (several "HDFC …") is left for the user to pick.
    let contained: Vec<&crate::models::TallyLedger> = ledgers
        .iter()
        .filter(|l| {
            let n = normalize(&l.name);
            n.contains(&acc) || acc.contains(n.as_str())
        })
        .collect();
    if contained.len() == 1 {
        return Some(contained[0]);
    }

    None
}

/// Distinct, non-empty home-account names in first-seen order.
pub fn distinct_accounts(rows: &[ParsedExpenseRow]) -> Vec<String> {
    let mut seen = Vec::new();
    for r in rows {
        if !r.account.is_empty() && !seen.contains(&r.account) {
            seen.push(r.account.clone());
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csv_import::extract_table;

    const REPORT: &str = "\
My Expenses — exported 2026-05-10
Date,Account,Category,Amount,Note,Tags
2026-05-01,HDFC Savings,Food,250.00,Lunch with team,work
2026-05-02,Cash,Travel,1200.00,Auto fare,
2026-05-03,HDFC Savings,Salary,50000.00,Monthly salary CR,income
";

    fn parse(src: &str) -> (Vec<String>, Vec<ParsedExpenseRow>, ExpenseColumns) {
        let lines: Vec<&str> = src.lines().collect();
        let t = extract_table(&lines).unwrap();
        let cols = columns::auto_map(&t.headers, &t.body);
        let rows = build_rows(&t.headers, &t.body, &cols);
        (t.headers, rows, cols)
    }

    #[test]
    fn maps_targets_and_signs_expenses_negative() {
        let (_, rows, cols) = parse(REPORT);
        assert!(cols.is_complete());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].txn_date, NaiveDate::from_ymd_opt(2026, 5, 1));
        assert_eq!(rows[0].account, "HDFC Savings");
        assert_eq!(rows[0].amount, Some(-25_000)); // expense -> negative
        assert_eq!(rows[0].category.as_deref(), Some("Food"));
        assert_eq!(rows[0].comment.as_deref(), Some("Lunch with team"));
        assert_eq!(rows[0].tags.as_deref(), Some("work"));
    }

    #[test]
    fn finds_distinct_accounts() {
        let (_, rows, _) = parse(REPORT);
        assert_eq!(distinct_accounts(&rows), vec!["HDFC Savings", "Cash"]);
    }

    // Some trackers label the payee/particulars column "Place".
    const REPORT_PLACE: &str = "\
Date,Account,Place,Amount,Category
2026-05-01,HDFC Savings,Cafe Coffee Day,250.00,Food
";

    #[test]
    fn maps_place_to_particulars() {
        let (_, rows, cols) = parse(REPORT_PLACE);
        assert!(cols.particulars.is_some());
        assert_eq!(rows[0].particulars.as_deref(), Some("Cafe Coffee Day"));
    }

    // A single amount column plus a separate Dr/Cr indicator column ("Type").
    const REPORT_DRCR: &str = "\
Date,Account,Amount,Type,Note
2026-05-01,HDFC Savings,250.00,Dr,Lunch
2026-05-03,HDFC Savings,50000.00,Cr,Salary
";

    #[test]
    fn separate_drcr_column_drives_the_sign() {
        let (_, rows, cols) = parse(REPORT_DRCR);
        assert!(cols.drcr.is_some());
        assert_eq!(rows[0].amount, Some(-25_000)); // Dr -> expense
        assert_eq!(rows[1].amount, Some(5_000_000)); // Cr -> income
    }

    // Only "Cr" is ever spelled; a blank indicator therefore means Dr.
    const REPORT_DRCR_BLANK: &str = "\
Date,Account,Amount,Dr/Cr,Note
2026-05-01,HDFC Savings,250.00,,Lunch
2026-05-03,HDFC Savings,50000.00,Cr,Salary
";

    #[test]
    fn blank_indicator_meaning_is_inferred() {
        let (_, rows, cols) = parse(REPORT_DRCR_BLANK);
        assert!(cols.drcr.is_some());
        assert_eq!(rows[0].amount, Some(-25_000)); // blank -> Dr
        assert_eq!(rows[1].amount, Some(5_000_000)); // Cr
    }

    fn ledger(guid: &str, name: &str, acct: Option<&str>) -> crate::models::TallyLedger {
        crate::models::TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: Some("Bank Accounts".into()),
            is_bank: true,
            is_cash: false,
            is_od: false,
            roles: vec![],
            bank_account_no: acct.map(Into::into),
            opening_balance: None,
            closing_balance: None,
            link_group: None,
            linked_company_guid: None,
            linked_ledger_guid: None,
            parent_card_ledger_guid: None,
        }
    }

    #[test]
    fn suggest_prefers_last4_over_name() {
        let ledgers = vec![
            ledger("g1", "HDFC Current", Some("50100111111234")),
            ledger("g2", "HDFC Savings", Some("50100229999999")),
        ];
        // Same bank word in both names, but the tail picks the right one.
        let hit = suggest_ledger("HDFC ...1234", &ledgers).unwrap();
        assert_eq!(hit.guid, "g1");
    }

    #[test]
    fn suggest_does_not_guess_on_a_shared_word() {
        let ledgers = vec![
            ledger("g1", "HDFC Current", Some("1111")),
            ledger("g2", "HDFC Savings", Some("2222")),
        ];
        // No digits in the name and two "HDFC …" ledgers -> ambiguous -> none.
        assert!(suggest_ledger("HDFC Wallet", &ledgers).is_none());
    }

    #[test]
    fn suggest_exact_name_when_unique() {
        let ledgers = vec![ledger("g1", "Kotak 811", Some("9999")), ledger("g2", "Cash", None)];
        assert_eq!(suggest_ledger("Kotak 811", &ledgers).unwrap().guid, "g1");
    }
}
