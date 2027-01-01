//! Mobile sync domain logic (pure, no DB). The DB layer is `db::mobile`; the
//! wire types are `sync::protocol`.
//!
//! `plan_txn_push` implements PROTOCOL.md section 5 (idempotency and
//! conflicts) for one pushed transaction.

// Consumed by db::mobile (and later the daemon).
#![allow(dead_code)]

pub mod binding;
pub mod dedupe;
pub mod enrich;
pub mod matching;
pub mod pairing;
pub mod parts;
pub mod people;
pub mod place;

use chrono::NaiveDate;

use crate::sync::protocol::{AckReason, Facts, Input, Txn};

/// What the desktop already holds for a uuid.
#[derive(Debug, Clone)]
pub struct StoredTxnHead {
    pub device_id: String,
    pub rev: i64,
    pub facts: Facts,
    pub input: Input,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushDecision {
    /// Store the row. `facts_changed`/`input_changed` compare with the stored
    /// head (both true for a new uuid, `is_new`). `matcher_facts_changed` is
    /// true when a fact the matcher reads changed on an existing row: the
    /// link (if the entry is not pushed) must be released and matching re-run.
    Accepted {
        is_new: bool,
        facts_changed: bool,
        matcher_facts_changed: bool,
        input_changed: bool,
    },
    /// rev <= stored: acknowledge with the stored rev, change nothing.
    Stale { have_rev: i64 },
    /// Matched entry already has a Tally voucher: nothing changes.
    Locked { have_rev: i64 },
    Rejected { reason: AckReason, message: String },
}

/// Facts the matcher reads: a change releases the link and re-matches.
pub fn matcher_facts_differ(a: &Facts, b: &Facts) -> bool {
    a.institution != b.institution
        || a.account_tail != b.account_tail
        || a.account_kind != b.account_kind
        || a.amount_paise != b.amount_paise
        || a.txn_date != b.txn_date
        || a.direction != b.direction
        || a.reference != b.reference
        // The phone folding a mail and an SMS into one row (mail -> sms, with
        // `facts.sms` added) re-runs matching rather than keeping a stale link.
        || a.source != b.source
        // A foreign payment: its currency, and the estimate it is looked for by.
        || a.currency_or_default() != b.currency_or_default()
        || a.fx != b.fx
}

/// Decide what to do with one pushed txn. Order: uuid ownership, staleness,
/// voucher lock, then field validation (a stale or locked push is never
/// "invalid": it is ignored whatever it contains).
pub fn plan_txn_push(
    existing: Option<&StoredTxnHead>,
    device_id: &str,
    incoming: &Txn,
    entry_pushed: bool,
) -> PushDecision {
    if let Some(head) = existing {
        if head.device_id != device_id {
            return PushDecision::Rejected {
                reason: AckReason::UuidConflict,
                message: "This uuid belongs to another device.".into(),
            };
        }
        if incoming.rev <= head.rev {
            return PushDecision::Stale { have_rev: head.rev };
        }
        if entry_pushed {
            return PushDecision::Locked { have_rev: head.rev };
        }
    }
    if let Err(message) = validate(incoming) {
        return PushDecision::Rejected { reason: AckReason::InvalidField, message };
    }
    match existing {
        None => PushDecision::Accepted {
            is_new: true,
            facts_changed: true,
            matcher_facts_changed: false,
            input_changed: true,
        },
        Some(head) => PushDecision::Accepted {
            is_new: false,
            facts_changed: head.facts != incoming.facts,
            matcher_facts_changed: matcher_facts_differ(&head.facts, &incoming.facts),
            input_changed: head.input != incoming.input,
        },
    }
}

/// Order in which a page's txns are processed: request order, except that rows
/// sharing a uuid are grouped at the uuid's first position, highest rev first,
/// so the lower ones come out `stale` (PROTOCOL.md section 5: "the lower is stale"). Returns indices into `txns`.
pub fn processing_order(txns: &[Txn]) -> Vec<usize> {
    let mut first: std::collections::HashMap<&str, usize> = Default::default();
    for (i, t) in txns.iter().enumerate() {
        first.entry(t.uuid.as_str()).or_insert(i);
    }
    let mut idx: Vec<usize> = (0..txns.len()).collect();
    idx.sort_by_key(|&i| (first[txns[i].uuid.as_str()], std::cmp::Reverse(txns[i].rev), i));
    idx
}

fn looks_like_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Field validation that needs no DB (category / company existence is checked
/// by the DB layer). Enum values and `tags` presence are enforced by serde.
pub fn validate(t: &Txn) -> Result<(), String> {
    if !looks_like_uuid(&t.uuid) {
        return Err("uuid is not a UUID".into());
    }
    if t.rev < 1 {
        return Err("rev must be >= 1".into());
    }
    let f = &t.facts;
    if f.amount_paise <= 0 {
        return Err("amountPaise must be > 0".into());
    }
    if f.txn_date.len() != 10 || NaiveDate::parse_from_str(&f.txn_date, "%Y-%m-%d").is_err() {
        return Err("txnDate must be YYYY-MM-DD".into());
    }
    if f.merchant_key.trim().is_empty() {
        return Err("merchantKey must not be empty".into());
    }
    if let Some(c) = &f.currency {
        if c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_uppercase()) {
            return Err("currency must be an ISO 4217 code".into());
        }
    }
    // `source: mail` without `facts.mail` is accepted on purpose: the phone may
    // be set not to sync mail details, and matching needs only the facts.
    if let Some(m) = &f.mail {
        if m.body.as_deref().is_some_and(|b| b.chars().count() > crate::sync::protocol::MAIL_BODY_MAX_CHARS) {
            return Err(format!("mail.body must be at most {} characters", crate::sync::protocol::MAIL_BODY_MAX_CHARS));
        }
    }
    let i = &t.input;
    if i.category_id.is_some() && i.proposed_category.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return Err("categoryId and proposedCategory are mutually exclusive".into());
    }
    if i.proposed_category.as_deref().is_some_and(|s| s.trim().is_empty() && !s.is_empty()) {
        return Err("proposedCategory must not be blank".into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sync::protocol::*;

    pub fn facts() -> Facts {
        Facts {
            source: TxnSource::Sms,
            institution: Some("HDFC Bank".into()),
            account_tail: Some("4321".into()),
            account_kind: AccountKind::CreditCard,
            amount_paise: 54900,
            direction: Direction::Dr,
            currency: Some("INR".into()),
            txn_date: "2026-11-10".into(),
            txn_at: 1794307260000,
            counterparty_raw: Some("BUNDL".into()),
            merchant_key: "BUNDL".into(),
            reference: None,
            ref_type: None,
            balance_paise: None,
            pattern_uid: None,
            direction_source: None,
            sms: None,
            mail: None,
            fx: None,
        }
    }

    pub fn input() -> Input {
        Input {
            review_state: ReviewState::Confirmed,
            given_name: Some("Swiggy".into()),
            category_id: None,
            proposed_category: None,
            on_behalf_of: None,
            notes: None,
            tags: vec![],
            kind: Some(Kind::Expense),
            receipt_type: None,
            settlement_reason: None,
            deleted: false,
            deleted_reason: None,
            people: None,
            place: None,
            parts: None,
        }
    }

    pub const UUID: &str = "3f2b6c1e-8a4d-4c57-9b1e-2d7a5e0c9f11";

    pub fn txn(rev: i64) -> Txn {
        Txn { uuid: UUID.into(), rev, facts: facts(), input: input() }
    }

    fn head(dev: &str, rev: i64) -> StoredTxnHead {
        StoredTxnHead { device_id: dev.into(), rev, facts: facts(), input: input() }
    }

    fn invalid(t: &Txn) -> bool {
        matches!(
            plan_txn_push(None, "d1", t, false),
            PushDecision::Rejected { reason: AckReason::InvalidField, .. }
        )
    }

    #[test]
    fn new_uuid_is_accepted() {
        assert_eq!(
            plan_txn_push(None, "d1", &txn(1), false),
            PushDecision::Accepted {
                is_new: true,
                facts_changed: true,
                matcher_facts_changed: false,
                input_changed: true
            }
        );
    }

    #[test]
    fn higher_rev_same_content_flags_nothing_changed() {
        let h = head("d1", 1);
        assert_eq!(
            plan_txn_push(Some(&h), "d1", &txn(2), false),
            PushDecision::Accepted {
                is_new: false,
                facts_changed: false,
                matcher_facts_changed: false,
                input_changed: false
            }
        );
    }

    #[test]
    fn input_only_change() {
        let h = head("d1", 1);
        let mut t = txn(2);
        t.input.given_name = Some("Dinner".into());
        let PushDecision::Accepted { facts_changed, matcher_facts_changed, input_changed, .. } =
            plan_txn_push(Some(&h), "d1", &t, false)
        else {
            panic!()
        };
        assert!(!facts_changed && !matcher_facts_changed && input_changed);
    }

    #[test]
    fn non_matcher_fact_change_keeps_link() {
        let h = head("d1", 1);
        let mut t = txn(2);
        t.facts.counterparty_raw = Some("Swiggy".into());
        t.facts.merchant_key = "SWIGGY".into();
        t.facts.direction_source = Some(DirectionSource::Keyword);
        let PushDecision::Accepted { facts_changed, matcher_facts_changed, .. } =
            plan_txn_push(Some(&h), "d1", &t, false)
        else {
            panic!()
        };
        assert!(facts_changed && !matcher_facts_changed);
    }

    #[test]
    fn each_matcher_fact_triggers_rematch() {
        let h = head("d1", 1);
        type Mutation = Box<dyn Fn(&mut Facts)>;
        let muts: Vec<Mutation> = vec![
            Box::new(|f| f.institution = Some("ICICI".into())),
            Box::new(|f| f.account_tail = Some("9999".into())),
            Box::new(|f| f.account_kind = AccountKind::Bank),
            Box::new(|f| f.amount_paise += 1),
            Box::new(|f| f.txn_date = "2026-11-11".into()),
            Box::new(|f| f.direction = Direction::Cr),
            Box::new(|f| f.reference = Some("123".into())),
            Box::new(|f| f.source = TxnSource::Mail),
        ];
        for m in muts {
            let mut t = txn(2);
            m(&mut t.facts);
            let PushDecision::Accepted { matcher_facts_changed, .. } =
                plan_txn_push(Some(&h), "d1", &t, false)
            else {
                panic!()
            };
            assert!(matcher_facts_changed);
        }
    }

    #[test]
    fn equal_or_lower_rev_is_stale_with_stored_rev() {
        let h = head("d1", 3);
        for rev in [1, 3] {
            assert_eq!(plan_txn_push(Some(&h), "d1", &txn(rev), false), PushDecision::Stale { have_rev: 3 });
        }
    }

    #[test]
    fn stale_wins_over_invalid_and_locked() {
        let h = head("d1", 3);
        let mut t = txn(2);
        t.facts.amount_paise = 0;
        assert_eq!(plan_txn_push(Some(&h), "d1", &t, true), PushDecision::Stale { have_rev: 3 });
    }

    #[test]
    fn other_device_is_uuid_conflict() {
        let h = head("d2", 1);
        assert!(matches!(
            plan_txn_push(Some(&h), "d1", &txn(5), false),
            PushDecision::Rejected { reason: AckReason::UuidConflict, .. }
        ));
    }

    #[test]
    fn pushed_entry_locks_newer_rev() {
        let h = head("d1", 1);
        assert_eq!(plan_txn_push(Some(&h), "d1", &txn(2), true), PushDecision::Locked { have_rev: 1 });
    }

    #[test]
    fn validation_branches() {
        let mut t = txn(1);
        t.facts.amount_paise = 0;
        assert!(invalid(&t));
        let mut t = txn(1);
        t.facts.txn_date = "2026-13-40".into();
        assert!(invalid(&t));
        let mut t = txn(1);
        t.facts.txn_date = "10/11/2026".into();
        assert!(invalid(&t));
        let mut t = txn(1);
        t.uuid = "nope".into();
        assert!(invalid(&t));
        let mut t = txn(1);
        t.rev = 0;
        assert!(invalid(&t));
        let mut t = txn(1);
        t.facts.merchant_key = " ".into();
        assert!(invalid(&t));
        let mut t = txn(1);
        t.facts.currency = Some("rs".into());
        assert!(invalid(&t));
        let mut t = txn(1);
        t.input.category_id = Some(3);
        t.input.proposed_category = Some("Rent".into());
        assert!(invalid(&t));
        let mut t = txn(1);
        t.input.proposed_category = Some("  ".into());
        assert!(invalid(&t));
    }

    #[test]
    fn valid_variants_pass() {
        let mut t = txn(1);
        t.input.category_id = Some(3);
        assert!(validate(&t).is_ok());
        let mut t = txn(1);
        t.input.proposed_category = Some("Rent".into());
        assert!(validate(&t).is_ok());
        let mut t = txn(1);
        t.input.deleted = true; // reason optional
        assert!(validate(&t).is_ok());
        let mut t = txn(1);
        t.facts.currency = None;
        assert!(validate(&t).is_ok());
    }

    #[test]
    fn duplicate_uuids_in_page_highest_rev_first_at_first_position() {
        let mut other = txn(1);
        other.uuid = "0e5c8d73-2a9b-4f16-8c4e-6b1d7f2a9c35".into();
        let page = vec![txn(3), other, txn(2)];
        assert_eq!(processing_order(&page), vec![0, 2, 1]);
    }

    fn mail() -> MailBody {
        MailBody {
            sender: "alerts@bank.example".into(),
            subject: "You have done a UPI txn".into(),
            received_at: 1794307265000,
            message_id: Some("<a1@bank.example>".into()),
            body: Some("Rs.549.00 has been debited".into()),
        }
    }

    #[test]
    fn mail_row_is_accepted() {
        let mut t = txn(1);
        t.facts.source = TxnSource::Mail;
        t.facts.mail = Some(mail());
        assert!(!invalid(&t));
        // Without a body (body sync off) too.
        t.facts.mail.as_mut().unwrap().body = None;
        assert!(!invalid(&t));
    }

    #[test]
    fn mail_body_over_the_cap_is_rejected() {
        let mut t = txn(1);
        t.facts.source = TxnSource::Mail;
        let mut m = mail();
        m.body = Some("é".repeat(MAIL_BODY_MAX_CHARS));
        t.facts.mail = Some(m.clone());
        assert!(!invalid(&t), "the cap counts characters, not bytes");
        m.body = Some("x".repeat(MAIL_BODY_MAX_CHARS + 1));
        t.facts.mail = Some(m);
        assert!(invalid(&t));
    }

    #[test]
    fn folding_a_mail_row_into_sms_rematches() {
        // The phone synced a mail first, then folded the SMS for the same payment into it.
        let mut h = head("d1", 1);
        h.facts.source = TxnSource::Mail;
        h.facts.mail = Some(mail());
        let mut t = txn(2);
        t.facts.mail = Some(mail());
        t.facts.sms = Some(SmsBody { sender: "AX-BANK".into(), body: "Spent".into(), received_at: 1 });
        let PushDecision::Accepted { facts_changed, matcher_facts_changed, .. } =
            plan_txn_push(Some(&h), "d1", &t, false)
        else {
            panic!()
        };
        assert!(facts_changed && matcher_facts_changed);
    }

    #[test]
    fn mail_facts_parse_from_the_wire_and_stay_optional() {
        let old = r#"{"source":"sms","institution":null,"accountTail":null,"accountKind":"bank","amountPaise":1,
            "direction":"dr","txnDate":"2026-11-10","txnAt":0,"counterpartyRaw":null,"merchantKey":"k",
            "reference":null,"refType":null,"balancePaise":null,"patternUid":null}"#;
        let f: Facts = serde_json::from_str(old).unwrap();
        assert!(f.mail.is_none());
        assert!(!serde_json::to_string(&f).unwrap().contains("mail"), "absent stays absent on the wire");
        let new = old.replace(r#""source":"sms""#, r#""source":"mail","mail":{"sender":"s","subject":"t","receivedAt":2}"#);
        let f: Facts = serde_json::from_str(&new).unwrap();
        assert_eq!(f.source, TxnSource::Mail);
        assert_eq!(f.mail.unwrap().message_id, None);
        let bad = old.replace(r#""source":"sms""#, r#""source":"fax""#);
        assert!(serde_json::from_str::<Facts>(&bad).is_err(), "unknown sources stay refused");
    }
}
