//! Cross-device duplicate detection (pure).
//!
//! Two phones can both read the same bank SMS (a shared family number, or an
//! own-transfer between two tracked accounts). Another **active** mobile txn
//! on a **different device** with the same match ledger, amount and direction,
//! and either the same reference or a `txnAt` within [`WINDOW_MS`], makes the
//! new one a duplicate of the earlier. The duplicate keeps its input but does
//! not compete for a statement entry.
//!
//! On the **same** device two rows are duplicates only when one is an SMS and
//! the other a bank alert mail for the same payment (the phone is meant to fold
//! them into one row; this is the desktop's fallback). Two SMS rows of one
//! device are two payments, and an original absorbs at most one row of the
//! other source from its own device.

use crate::sync::protocol::TxnSource;

use crate::ingest::contra::digit_runs;

/// Two minutes, in the protocol's epoch milliseconds.
pub const WINDOW_MS: i64 = 2 * 60 * 1000;

/// The slice of a stored mobile txn that duplicate detection reads.
#[derive(Debug, Clone)]
pub struct DedupeKey {
    pub uuid: String,
    pub device_id: String,
    /// Arrival order (`mobile_txns.seq` or any monotonic stamp): the earlier
    /// arrival is the original.
    pub seq: i64,
    pub match_ledger_guid: String,
    pub amount: i64,
    pub deposit: bool,
    pub reference: Option<String>,
    pub txn_at: i64,
    /// Soft-deleted / ignored (`notExpense`) rows do not count.
    pub active: bool,
    /// Already a duplicate of something else: never an original.
    pub duplicate_of: Option<String>,
    /// `facts.source`.
    pub source: TxnSource,
}

/// May `this` be a duplicate of `o` as far as devices and sources go?
fn may_pair(this: &DedupeKey, o: &DedupeKey, others: &[DedupeKey]) -> bool {
    if o.device_id != this.device_id {
        return true;
    }
    let alert = |s: TxnSource| matches!(s, TxnSource::Sms | TxnSource::Mail);
    alert(this.source)
        && alert(o.source)
        && this.source != o.source
        // `o` has not already absorbed a same-device row of this source.
        && !others.iter().any(|x| {
            x.uuid != this.uuid
                && x.duplicate_of.as_deref() == Some(o.uuid.as_str())
                && x.device_id == this.device_id
                && x.source == this.source
        })
}

fn same_reference(a: &Option<String>, b: &Option<String>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    let norm = |s: &str| -> String {
        let runs = digit_runs(s);
        if runs.is_empty() {
            s.trim().to_lowercase()
        } else {
            runs.concat().trim_start_matches('0').to_string()
        }
    };
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

/// The uuid `this` duplicates, if any: the earliest-arrived qualifying row.
pub fn find_duplicate_of(this: &DedupeKey, others: &[DedupeKey]) -> Option<String> {
    others
        .iter()
        .filter(|o| o.uuid != this.uuid && may_pair(this, o, others))
        .filter(|o| o.active && o.duplicate_of.is_none())
        .filter(|o| o.seq < this.seq)
        .filter(|o| {
            o.match_ledger_guid == this.match_ledger_guid && o.amount == this.amount && o.deposit == this.deposit
        })
        .filter(|o| same_reference(&o.reference, &this.reference) || (o.txn_at - this.txn_at).abs() <= WINDOW_MS)
        .min_by_key(|o| o.seq)
        .map(|o| o.uuid.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(uuid: &str, device: &str, seq: i64, at: i64) -> DedupeKey {
        DedupeKey {
            uuid: uuid.into(),
            device_id: device.into(),
            seq,
            match_ledger_guid: "L".into(),
            amount: 500,
            deposit: false,
            reference: None,
            txn_at: at,
            active: true,
            duplicate_of: None,
            source: TxnSource::Sms,
        }
    }

    fn mail_key(uuid: &str, device: &str, seq: i64, at: i64) -> DedupeKey {
        DedupeKey { source: TxnSource::Mail, ..key(uuid, device, seq, at) }
    }

    #[test]
    fn within_two_minutes_is_duplicate_three_is_not() {
        let first = key("a", "d1", 1, 1_000_000);
        let two = key("b", "d2", 2, 1_000_000 + 120_000);
        let three = key("c", "d2", 3, 1_000_000 + 180_000);
        assert_eq!(find_duplicate_of(&two, std::slice::from_ref(&first)).as_deref(), Some("a"));
        assert_eq!(find_duplicate_of(&three, std::slice::from_ref(&first)), None);
        // Earlier timestamp on the later arrival counts too.
        let before = key("d", "d2", 4, 1_000_000 - 120_000);
        assert_eq!(find_duplicate_of(&before, &[first]).as_deref(), Some("a"));
    }

    #[test]
    fn same_reference_overrides_time() {
        let mut first = key("a", "d1", 1, 0);
        let mut later = key("b", "d2", 2, 10 * 3_600_000);
        first.reference = Some("000412345678".into());
        later.reference = Some("412345678".into());
        assert_eq!(find_duplicate_of(&later, std::slice::from_ref(&first)).as_deref(), Some("a"));
        later.reference = Some("412345679".into());
        assert_eq!(find_duplicate_of(&later, &[first]), None);
    }

    #[test]
    fn same_device_is_never_a_duplicate() {
        let first = key("a", "d1", 1, 0);
        let again = key("b", "d1", 2, 1000);
        assert_eq!(find_duplicate_of(&again, &[first]), None);
    }

    #[test]
    fn ledger_amount_direction_must_agree() {
        let first = key("a", "d1", 1, 0);
        let mut x = key("b", "d2", 2, 0);
        x.amount = 501;
        assert_eq!(find_duplicate_of(&x, std::slice::from_ref(&first)), None);
        let mut x = key("b", "d2", 2, 0);
        x.deposit = true;
        assert_eq!(find_duplicate_of(&x, std::slice::from_ref(&first)), None);
        let mut x = key("b", "d2", 2, 0);
        x.match_ledger_guid = "M".into();
        assert_eq!(find_duplicate_of(&x, &[first]), None);
    }

    #[test]
    fn inactive_duplicate_and_later_rows_are_not_originals() {
        let this = key("z", "d2", 10, 0);
        let mut inactive = key("a", "d1", 1, 0);
        inactive.active = false;
        let mut dup = key("b", "d1", 2, 0);
        dup.duplicate_of = Some("q".into());
        let later = key("c", "d1", 11, 0);
        assert_eq!(find_duplicate_of(&this, &[inactive, dup, later]), None);
    }

    #[test]
    fn earliest_arrival_wins() {
        let a = key("a", "d1", 5, 0);
        let b = key("b", "d3", 3, 0);
        let this = key("z", "d2", 9, 0);
        assert_eq!(find_duplicate_of(&this, &[a, b]).as_deref(), Some("b"));
    }

    #[test]
    fn missing_references_do_not_match() {
        let mut a = key("a", "d1", 1, 0);
        let mut b = key("b", "d2", 2, 10 * 3_600_000);
        assert_eq!(find_duplicate_of(&b, &[a.clone()]), None);
        a.reference = Some("abc".into());
        b.reference = Some("ABC ".into());
        assert_eq!(find_duplicate_of(&b, &[a]).as_deref(), Some("a"));
    }

    #[test]
    fn same_device_sms_and_mail_for_one_payment_are_duplicates() {
        let sms = key("a", "d1", 1, 1_000_000);
        let mail = mail_key("b", "d1", 2, 1_000_000 + 60_000);
        assert_eq!(find_duplicate_of(&mail, std::slice::from_ref(&sms)).as_deref(), Some("a"));
        // Either arrival order.
        let mail_first = mail_key("a", "d1", 1, 1_000_000);
        let sms_later = key("b", "d1", 2, 1_000_000);
        assert_eq!(find_duplicate_of(&sms_later, &[mail_first]).as_deref(), Some("a"));
    }

    #[test]
    fn same_device_same_source_is_never_a_duplicate() {
        let a = mail_key("a", "d1", 1, 0);
        let b = mail_key("b", "d1", 2, 0);
        assert_eq!(find_duplicate_of(&b, &[a]), None);
    }

    #[test]
    fn manual_rows_never_pair_on_one_device() {
        let sms = key("a", "d1", 1, 0);
        let manual = DedupeKey { source: TxnSource::Manual, ..key("b", "d1", 2, 0) };
        assert_eq!(find_duplicate_of(&manual, &[sms]), None);
    }

    #[test]
    fn an_original_absorbs_one_row_per_source_from_its_device() {
        // Two equal payments a minute apart, each with an SMS and a mail.
        let s1 = key("s1", "d1", 1, 0);
        let mut m1 = mail_key("m1", "d1", 2, 10_000);
        m1.duplicate_of = Some("s1".into());
        let s2 = key("s2", "d1", 3, 60_000);
        let m2 = mail_key("m2", "d1", 4, 70_000);
        assert_eq!(find_duplicate_of(&m2, &[s1, m1, s2]).as_deref(), Some("s2"));
    }

    #[test]
    fn same_device_pairing_still_needs_reference_or_time() {
        let sms = key("a", "d1", 1, 0);
        let mail = mail_key("b", "d1", 2, 10 * 60_000);
        assert_eq!(find_duplicate_of(&mail, &[sms]), None);
    }
}
