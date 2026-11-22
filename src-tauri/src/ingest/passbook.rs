//! Passbook entry (Bank › Passbook entry): rows typed by hand from a physical
//! passbook, turned into the same `ParsedStatement` a statement file parses
//! to, so the preview / confirm path downstream is the statement import's own
//! (duplicates, transfers, balance checks, overrides, save).
//!
//! Pure: validation, the canonical statement, and its idempotency hash.

use chrono::NaiveDate;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::models::{ParsedStatement, ParsedTransaction, PassbookRow, StatementBalances};

/// The passbook's column headers — kept as the statement's `raw_headers` so
/// the Daybook's source column and `@mention` fields read like any statement.
pub const HEADERS: [&str; 6] = ["Date", "Particulars", "Chq / Ref", "Withdrawal", "Deposit", "Balance"];

/// `statements.file_hash` prefix of a typed passbook (a file import's hash is
/// bare hex). Lets the save skip the file-account learner.
pub const HASH_PREFIX: &str = "passbook:";

/// Validate the typed rows and build the statement they describe.
///
/// Sign convention is the app's (statement) one: a deposit is `+`, a
/// withdrawal `−`, and a balance is positive in credit (money in the
/// account) and negative when overdrawn — for a regular and an OD account
/// alike, since nothing here was printed negated.
pub fn build(opening: Option<i64>, rows: &[PassbookRow]) -> Result<ParsedStatement> {
    if rows.is_empty() {
        return Err(Error::InvalidInput("enter at least one passbook row".into()));
    }
    let mut transactions = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        let n = i + 1;
        let particulars = r.particulars.trim().to_string();
        if particulars.is_empty() {
            return Err(Error::InvalidInput(format!("row {n}: particulars are required")));
        }
        let amount = match (r.withdrawal.filter(|v| *v != 0), r.deposit.filter(|v| *v != 0)) {
            (Some(w), None) if w > 0 => -w,
            (None, Some(d)) if d > 0 => d,
            (Some(_), Some(_)) => {
                return Err(Error::InvalidInput(format!(
                    "row {n}: enter either a withdrawal or a deposit, not both"
                )))
            }
            (None, None) => {
                return Err(Error::InvalidInput(format!("row {n}: enter a withdrawal or a deposit")))
            }
            _ => return Err(Error::InvalidInput(format!("row {n}: amounts must be positive"))),
        };
        let reference = r.reference.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let raw = vec![
            r.date.format("%d/%m/%Y").to_string(),
            particulars.clone(),
            reference.clone().unwrap_or_default(),
            if amount < 0 { decimal(-amount) } else { String::new() },
            if amount > 0 { decimal(amount) } else { String::new() },
            r.balance.map(signed_balance).unwrap_or_default(),
        ];
        transactions.push(ParsedTransaction {
            txn_date: r.date,
            particulars,
            amount,
            reference,
            running_balance: r.balance,
            raw,
            card_holder: None,
            card_holder_card: None,
        });
    }
    let period_from = rows.iter().map(|r| r.date).min();
    let period_to = rows.iter().map(|r| r.date).max();
    Ok(ParsedStatement {
        entity: None,
        period_from,
        period_to,
        delimiter: "passbook".into(),
        headers: HEADERS.iter().map(|h| h.to_string()).collect(),
        transactions,
        balances: StatementBalances {
            opening,
            // The passbook's last printed balance is its closing; a row
            // without one leaves the closing to the running chain.
            closing: rows.last().and_then(|r| r.balance),
            total_debits: None,
            total_credits: None,
            debit_count: None,
            credit_count: None,
        },
        skipped_leading: 0,
        skipped_trailing: 0,
        warnings: Vec::new(),
    })
}

/// The statement's file hash: SHA-256 of the account + the canonical row list
/// (dates, trimmed particulars, references, signed amounts, balances), so the
/// same passbook entry can't be saved twice while an edited one can.
pub fn file_hash(bank_ledger_guid: &str, statement: &ParsedStatement) -> String {
    let mut h = Sha256::new();
    h.update(bank_ledger_guid.as_bytes());
    h.update([0]);
    h.update(statement.balances.opening.map(|o| o.to_string()).unwrap_or_default().as_bytes());
    for t in &statement.transactions {
        h.update(
            format!(
                "\n{}\t{}\t{}\t{}\t{}",
                t.txn_date,
                t.particulars,
                t.reference.as_deref().unwrap_or(""),
                t.amount,
                t.running_balance.map(|b| b.to_string()).unwrap_or_default()
            )
            .as_bytes(),
        );
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("{HASH_PREFIX}{hex}")
}

/// The saved statement's name: the user's label ("Passbook pp. 12–14"), else
/// "Passbook 01/04/2026 – 30/06/2026".
pub fn file_name(label: Option<&str>, from: Option<NaiveDate>, to: Option<NaiveDate>) -> String {
    if let Some(l) = label.map(str::trim).filter(|l| !l.is_empty()) {
        return l.to_string();
    }
    match (from, to) {
        (Some(f), Some(t)) if f != t => format!("Passbook {} – {}", f.format("%d/%m/%Y"), t.format("%d/%m/%Y")),
        (Some(f), _) => format!("Passbook {}", f.format("%d/%m/%Y")),
        _ => "Passbook".into(),
    }
}

fn decimal(paise: i64) -> String {
    format!("{}.{:02}", paise / 100, paise % 100)
}

fn signed_balance(paise: i64) -> String {
    if paise < 0 {
        format!("{} Dr", decimal(-paise))
    } else {
        format!("{} Cr", decimal(paise))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn row(date: &str, p: &str, w: Option<i64>, dep: Option<i64>, bal: Option<i64>) -> PassbookRow {
        PassbookRow { date: d(date), particulars: p.into(), reference: None, withdrawal: w, deposit: dep, balance: bal }
    }

    #[test]
    fn builds_a_signed_statement_with_raw_columns() {
        let rows = vec![
            row("2026-04-02", " By cash ", None, Some(50_000), Some(150_000)),
            PassbookRow { reference: Some(" 004512 ".into()), ..row("2026-04-05", "To chq", Some(20_050), None, Some(129_950)) },
        ];
        let s = build(Some(100_000), &rows).unwrap();
        assert_eq!(s.transactions[0].amount, 50_000);
        assert_eq!(s.transactions[0].particulars, "By cash");
        assert_eq!(s.transactions[1].amount, -20_050);
        assert_eq!(s.transactions[1].reference.as_deref(), Some("004512"));
        assert_eq!(s.transactions[1].raw, vec!["05/04/2026", "To chq", "004512", "200.50", "", "1299.50 Cr"]);
        assert_eq!(s.balances.opening, Some(100_000));
        assert_eq!(s.balances.closing, Some(129_950));
        assert_eq!((s.period_from, s.period_to), (Some(d("2026-04-02")), Some(d("2026-04-05"))));
        assert_eq!(s.headers.len(), 6);
        // The existing reconciliation agrees with the typed chain.
        let check = crate::ingest::balance::check(&s.balances, &s.transactions, &[false, false], Some(100_000));
        assert_ne!(check.severity, "severe", "{}", check.message);
    }

    #[test]
    fn rejects_rows_without_exactly_one_amount_or_particulars() {
        assert!(build(None, &[]).is_err());
        assert!(build(None, &[row("2026-04-02", "x", Some(1), Some(1), None)]).is_err());
        assert!(build(None, &[row("2026-04-02", "x", None, None, None)]).is_err());
        assert!(build(None, &[row("2026-04-02", "x", Some(-5), None, None)]).is_err());
        assert!(build(None, &[row("2026-04-02", "  ", Some(5), None, None)]).is_err());
        // A zero on the other side counts as blank.
        assert!(build(None, &[row("2026-04-02", "x", Some(5), Some(0), None)]).is_ok());
    }

    #[test]
    fn overdrawn_balances_read_as_dr() {
        let s = build(Some(-10_000), &[row("2026-04-02", "Interest", Some(1_000), None, Some(-11_000))]).unwrap();
        assert_eq!(s.transactions[0].raw[5], "110.00 Dr");
        assert_eq!(s.balances.closing, Some(-11_000));
    }

    #[test]
    fn hash_is_stable_and_changes_with_the_rows() {
        let a = build(Some(0), &[row("2026-04-02", "By cash", None, Some(100), Some(100))]).unwrap();
        let b = build(Some(0), &[row("2026-04-02", "By cash", None, Some(101), Some(101))]).unwrap();
        assert_eq!(file_hash("L1", &a), file_hash("L1", &a));
        assert!(file_hash("L1", &a).starts_with(HASH_PREFIX));
        assert_ne!(file_hash("L1", &a), file_hash("L1", &b));
        assert_ne!(file_hash("L1", &a), file_hash("L2", &a));
    }

    #[test]
    fn names_by_label_else_period() {
        assert_eq!(file_name(Some(" pp. 12–14 "), None, None), "pp. 12–14");
        assert_eq!(
            file_name(None, Some(d("2026-04-01")), Some(d("2026-06-30"))),
            "Passbook 01/04/2026 – 30/06/2026"
        );
        assert_eq!(file_name(Some(""), Some(d("2026-04-01")), Some(d("2026-04-01"))), "Passbook 01/04/2026");
    }
}
