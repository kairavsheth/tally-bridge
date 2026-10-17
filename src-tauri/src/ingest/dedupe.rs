//! Idempotency keys for transactions.
//!
//! A transaction's identity within an account is its reference number plus its
//! signed amount (so the direction too) when the statement carries a usable
//! reference — a charge, GST-on-charge or reversal line often repeats the
//! parent's UTR with a different amount or direction and is *not* a duplicate;
//! otherwise it is the tuple
//! (date, particulars, amount) plus an occurrence index `n` distinguishing
//! the n-th identical such tuple in the file. Keys are scoped by the bank
//! ledger GUID so the same identity in two different accounts never collides,
//! and so overlapping statements of the *same* account are caught.

use std::collections::HashMap;

use crate::models::ParsedTransaction;

/// Per-transaction idempotency info, index-aligned with the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub dedupe_key: String,
    pub occurrence_index: i64,
    /// The usable reference, if one was found (else `None`).
    pub reference: Option<String>,
}

/// Compute dedupe keys for a statement's transactions under one bank ledger.
pub fn compute(bank_guid: &str, txns: &[ParsedTransaction]) -> Vec<Key> {
    let mut tuple_counts: HashMap<String, i64> = HashMap::new();
    let mut keys = Vec::with_capacity(txns.len());

    for t in txns {
        match t.reference.as_deref().and_then(usable_reference) {
            Some(reference) => {
                keys.push(Key {
                    dedupe_key: format!("{bank_guid}|R|{reference}|{}", t.amount),
                    occurrence_index: 0,
                    reference: Some(reference),
                });
            }
            None => {
                let tuple = format!(
                    "{}|{}|{}",
                    t.txn_date,
                    normalize(&t.particulars),
                    t.amount
                );
                let n = tuple_counts.entry(tuple.clone()).or_insert(0);
                let occurrence_index = *n;
                *n += 1;
                keys.push(Key {
                    dedupe_key: format!("{bank_guid}|H|{tuple}|{occurrence_index}"),
                    occurrence_index,
                    reference: None,
                });
            }
        }
    }
    keys
}

/// A reference is usable for identity only if it is substantial and not a
/// placeholder (e.g. HDFC's all-zero "000000000000000").
pub fn usable_reference(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let substantial = cleaned.len() >= 6 && cleaned.chars().any(|c| c != '0');
    substantial.then_some(cleaned)
}

/// Reduce particulars to a whitespace-insensitive, lowercase identity key.
/// ALL whitespace is removed (not merely collapsed): the same transaction
/// must dedupe identically no matter how a given export spaced or wrapped the
/// narration — a fixed-width wrap can drop the space at the break ("POCKET
/// MONEY" -> "POCKETMONEY"), and different exports pad fields differently.
/// Genuinely distinct narrations that happen to collapse together are still
/// separated by `occurrence_index`.
pub fn normalize(particulars: &str) -> String {
    particulars
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn txn(date: &str, particulars: &str, amount: i64, reference: Option<&str>) -> ParsedTransaction {
        ParsedTransaction {
            txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            particulars: particulars.into(),
            amount,
            reference: reference.map(Into::into),
            running_balance: None,
            raw: vec![],
            card_holder: None,
            card_holder_card: None,
        }
    }

    #[test]
    fn usable_reference_filters_placeholders() {
        assert_eq!(usable_reference("0000008035127121").as_deref(), Some("0000008035127121"));
        assert_eq!(usable_reference("000000000000000"), None); // all zeros
        assert_eq!(usable_reference("12"), None); // too short
        assert_eq!(usable_reference(" UTR-ABC123 ").as_deref(), Some("UTRABC123"));
    }

    #[test]
    fn reference_based_key_is_stable_and_ignores_occurrence() {
        let txns = vec![txn("2026-05-01", "X", -100, Some("UTR12345678"))];
        let k = compute("g1", &txns);
        assert_eq!(k[0].dedupe_key, "g1|R|UTR12345678|-100");
        assert_eq!(k[0].occurrence_index, 0);
    }

    #[test]
    fn same_reference_with_other_amount_or_direction_is_distinct() {
        let txns = vec![
            txn("2026-05-01", "IMPS P2A ACME", -500_000, Some("UTR12345678")),
            txn("2026-05-01", "IMPS CHARGES", -500, Some("UTR12345678")),
            txn("2026-05-03", "IMPS REVERSAL", 500_000, Some("UTR12345678")),
        ];
        let k = compute("g1", &txns);
        assert_ne!(k[0].dedupe_key, k[1].dedupe_key);
        assert_ne!(k[0].dedupe_key, k[2].dedupe_key);
        // The same transaction in an overlapping export still collides.
        assert_eq!(compute("g1", &txns[..1])[0].dedupe_key, k[0].dedupe_key);
    }

    #[test]
    fn identical_tuples_get_distinct_occurrence_indices() {
        let txns = vec![
            txn("2026-05-02", "INT ON SWCR", 25200, None),
            txn("2026-05-02", "INT ON SWCR", 25200, None),
            txn("2026-05-02", "INT ON SWCR", 25200, None),
        ];
        let k = compute("g1", &txns);
        assert_eq!(k[0].occurrence_index, 0);
        assert_eq!(k[1].occurrence_index, 1);
        assert_eq!(k[2].occurrence_index, 2);
        assert_ne!(k[0].dedupe_key, k[1].dedupe_key);
        assert_ne!(k[1].dedupe_key, k[2].dedupe_key);
    }

    #[test]
    fn dedupe_key_ignores_all_whitespace_differences() {
        // A fixed-width wrap drops the space ("POCKET MONEY" -> "POCKETMONEY");
        // another export keeps it. Same transaction must get the same key.
        let wrapped = vec![txn("2026-05-05", "NET BANKING SI -POCKETMONEY", -600_000, None)];
        let spaced = vec![txn("2026-05-05", "NET  BANKING SI -POCKET MONEY", -600_000, None)];
        assert_eq!(compute("g", &wrapped)[0].dedupe_key, compute("g", &spaced)[0].dedupe_key);
    }

    #[test]
    fn different_accounts_do_not_collide() {
        let txns = vec![txn("2026-05-02", "X", 100, None)];
        assert_ne!(compute("g1", &txns)[0].dedupe_key, compute("g2", &txns)[0].dedupe_key);
    }
}
