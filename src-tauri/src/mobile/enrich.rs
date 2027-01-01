//! Plan the metadata a mobile txn writes onto its linked entry (pure).
//!
//! The DB layer (phase 4b) loads `ledger_entries.metadata`, asks for a plan and
//! applies it with [`EnrichmentPlan::apply_to`]. Rules (PROTOCOL.md section 5):
//!
//! - Nothing is written once the entry is pushed.
//! - Only `reviewState = confirmed`, not-deleted input is written, as
//!   `metadata.expense {category, tags, comment, source: "mobile"}` plus
//!   `metadata.mobile {givenName, onBehalfOf, counterparty, reference,
//!   receiptType, settlementReason, deviceId, uuid, rev}` (+ `people` when the
//!   phone sent it, section 3.3, People). A newer rev rewrites them; the plan touches
//!   metadata only (never narration, ledgers, status or review state).
//! - An expense report's own `metadata.expense` is never overwritten: the txn
//!   is linked and only `metadata.mobile` is written.
//! - An entry whose mobile enrichment belongs to a *different* txn (the second
//!   SMS of an own-transfer) is left alone.
//! - A txn that is no longer confirmed (or is `notExpense` / deleted), or whose
//!   link is released, removes only what mobile wrote and owns.

use serde_json::{json, Map, Value};

use crate::sync::protocol::ReviewState;

/// What the planner needs of a stored mobile txn (names resolved by the caller).
#[derive(Debug, Clone)]
pub struct EnrichTxn {
    pub uuid: String,
    pub device_id: String,
    pub rev: i64,
    pub review_state: ReviewState,
    pub deleted: bool,
    /// Category name (resolved from the id by the caller).
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub notes: Option<String>,
    pub given_name: Option<String>,
    /// Company GUID.
    pub on_behalf_of: Option<String>,
    pub counterparty: Option<String>,
    pub reference: Option<String>,
    /// `income` / `settlement` for money received (wire `input.receiptType`).
    pub receipt_type: Option<String>,
    /// With a settlement: `refund`, `split`, ... (free text).
    pub settlement_reason: Option<String>,
    /// Who it was with or for (checked; unknown companies already cleared by
    /// the caller).
    pub people: Option<crate::sync::protocol::People>,
    /// The family place it was for (checked; the newest name for its id).
    pub place: Option<crate::sync::protocol::Place>,
    /// The two sides' shares (checked; empty when the payment isn't shared or
    /// names a company this PC doesn't know).
    pub parts: Vec<crate::sync::protocol::Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoOpReason {
    /// The entry has a Tally voucher.
    Pushed,
    /// The metadata already holds exactly this.
    Unchanged,
    /// The entry's mobile enrichment belongs to another txn.
    OwnedByOtherMobileTxn,
    /// Release / un-confirm with nothing of ours to remove.
    NothingToRemove,
}

/// Why `metadata.expense` was left alone while `metadata.mobile` was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpenseSkipped {
    OwnedByExpenseReport,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetadataEdit {
    /// Keys to merge into `metadata.expense` (created if absent).
    pub set_expense: Option<Map<String, Value>>,
    /// Replaces `metadata.mobile`.
    pub set_mobile: Option<Value>,
    pub remove_expense: bool,
    pub remove_mobile: bool,
    pub expense_skipped: Option<ExpenseSkipped>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnrichmentPlan {
    NoOp { reason: NoOpReason },
    Apply(MetadataEdit),
}

impl EnrichmentPlan {
    /// Apply to an entry's metadata (object; anything else is replaced by one).
    pub fn apply_to(&self, meta: &mut Value) {
        let EnrichmentPlan::Apply(e) = self else { return };
        if !meta.is_object() {
            *meta = json!({});
        }
        let obj = meta.as_object_mut().expect("object");
        if e.remove_expense {
            obj.remove("expense");
        }
        if e.remove_mobile {
            obj.remove("mobile");
        }
        if let Some(set) = &e.set_expense {
            let slot = obj.entry("expense").or_insert_with(|| json!({}));
            if !slot.is_object() {
                *slot = json!({});
            }
            let target = slot.as_object_mut().expect("object");
            for (k, v) in set {
                target.insert(k.clone(), v.clone());
            }
        }
        if let Some(m) = &e.set_mobile {
            obj.insert("mobile".into(), m.clone());
        }
    }
}

fn s(v: &Option<String>) -> Value {
    match v.as_deref().map(str::trim) {
        Some(t) if !t.is_empty() => json!(t),
        _ => Value::Null,
    }
}

fn mobile_uuid(meta: &Value) -> Option<&str> {
    meta.get("mobile")?.get("uuid")?.as_str()
}

fn expense_is_mobile(meta: &Value) -> bool {
    meta.get("expense").and_then(|e| e.get("source")).and_then(Value::as_str) == Some("mobile")
}

fn finish(meta: &Value, edit: MetadataEdit, unchanged: NoOpReason) -> EnrichmentPlan {
    let plan = EnrichmentPlan::Apply(edit);
    let mut after = meta.clone();
    plan.apply_to(&mut after);
    if &after == meta {
        EnrichmentPlan::NoOp { reason: unchanged }
    } else {
        plan
    }
}

/// Remove only what mobile wrote for `uuid`.
fn removal(meta: &Value, uuid: &str) -> EnrichmentPlan {
    let owner = mobile_uuid(meta);
    if owner.is_some_and(|o| o != uuid) {
        return EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn };
    }
    let remove_mobile = owner == Some(uuid);
    let remove_expense = expense_is_mobile(meta);
    if !remove_mobile && !remove_expense {
        return EnrichmentPlan::NoOp { reason: NoOpReason::NothingToRemove };
    }
    EnrichmentPlan::Apply(MetadataEdit {
        set_expense: None,
        set_mobile: None,
        remove_expense,
        remove_mobile,
        expense_skipped: None,
    })
}

/// What to write (or remove) for this rev of the txn on its linked entry.
pub fn plan_enrichment(existing_metadata: &Value, txn: &EnrichTxn, entry_pushed: bool) -> EnrichmentPlan {
    if entry_pushed {
        return EnrichmentPlan::NoOp { reason: NoOpReason::Pushed };
    }
    if txn.review_state != ReviewState::Confirmed || txn.deleted {
        return removal(existing_metadata, &txn.uuid);
    }
    if mobile_uuid(existing_metadata).is_some_and(|o| o != txn.uuid) {
        return EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn };
    }
    let report_owns = existing_metadata.get("expense").is_some() && !expense_is_mobile(existing_metadata);

    let set_expense = (!report_owns).then(|| {
        let tags = txn.tags.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ");
        let mut m = Map::new();
        m.insert("category".into(), s(&txn.category));
        m.insert("tags".into(), if tags.is_empty() { Value::Null } else { json!(tags) });
        m.insert("comment".into(), s(&txn.notes));
        m.insert("source".into(), json!("mobile"));
        m
    });
    let mobile = json!({
        "givenName": s(&txn.given_name),
        "onBehalfOf": s(&txn.on_behalf_of),
        "counterparty": s(&txn.counterparty),
        "reference": s(&txn.reference),
        "receiptType": s(&txn.receipt_type),
        "settlementReason": s(&txn.settlement_reason),
        "deviceId": txn.device_id,
        "uuid": txn.uuid,
        "rev": txn.rev,
    });
    let mut mobile = mobile;
    if let Some(p) = &txn.people {
        mobile["people"] = serde_json::to_value(p).expect("people serialises");
    }
    if let Some(p) = &txn.place {
        mobile["place"] = serde_json::to_value(p).expect("place serialises");
    }
    if !txn.parts.is_empty() {
        mobile["parts"] = serde_json::to_value(&txn.parts).expect("parts serialise");
    }
    finish(
        existing_metadata,
        MetadataEdit {
            set_expense,
            set_mobile: Some(mobile),
            remove_expense: false,
            remove_mobile: false,
            expense_skipped: report_owns.then_some(ExpenseSkipped::OwnedByExpenseReport),
        },
        NoOpReason::Unchanged,
    )
}

/// The link to `uuid` is being released (entry not pushed): remove only the
/// mobile-written enrichment. Reviewed slots and everything else stay.
pub fn plan_release(existing_metadata: &Value, uuid: &str, entry_pushed: bool) -> EnrichmentPlan {
    if entry_pushed {
        return EnrichmentPlan::NoOp { reason: NoOpReason::Pushed };
    }
    removal(existing_metadata, uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txn() -> EnrichTxn {
        EnrichTxn {
            uuid: "u1".into(),
            device_id: "dev".into(),
            rev: 3,
            review_state: ReviewState::Confirmed,
            deleted: false,
            category: Some("Food".into()),
            tags: vec!["work".into(), " lunch ".into()],
            notes: Some("team lunch".into()),
            given_name: Some("Swiggy".into()),
            on_behalf_of: Some("co-guid".into()),
            counterparty: Some("SWIGGY".into()),
            reference: Some("412345678901".into()),
            receipt_type: None,
            settlement_reason: None,
            people: None,
            place: None,
            parts: Vec::new(),
        }
    }

    fn applied(meta: &Value, t: &EnrichTxn) -> Value {
        let mut m = meta.clone();
        plan_enrichment(meta, t, false).apply_to(&mut m);
        m
    }

    #[test]
    fn writes_expense_and_mobile_leaving_other_keys() {
        let meta = json!({"raw": ["a"], "statementNarration": "UPI/x", "cardHolder": "Asha"});
        let out = applied(&meta, &txn());
        assert_eq!(out["raw"], json!(["a"]));
        assert_eq!(out["statementNarration"], "UPI/x");
        assert_eq!(
            out["expense"],
            json!({"category": "Food", "tags": "work, lunch", "comment": "team lunch", "source": "mobile"})
        );
        assert_eq!(
            out["mobile"],
            json!({"givenName": "Swiggy", "onBehalfOf": "co-guid", "counterparty": "SWIGGY",
                   "reference": "412345678901", "receiptType": null, "settlementReason": null,
                   "deviceId": "dev", "uuid": "u1", "rev": 3})
        );
    }

    #[test]
    fn writes_receipt_type_and_settlement_reason() {
        let mut t = txn();
        t.receipt_type = Some("settlement".into());
        t.settlement_reason = Some("refund".into());
        let out = applied(&json!({}), &t);
        assert_eq!(out["mobile"]["receiptType"], "settlement");
        assert_eq!(out["mobile"]["settlementReason"], "refund");
        // The expense block is unchanged by it.
        assert_eq!(out["expense"]["category"], "Food");

        // A newer rev that switches to income rewrites it and drops the reason.
        let mut t2 = t.clone();
        t2.rev = 4;
        t2.receipt_type = Some("income".into());
        t2.settlement_reason = None;
        let second = applied(&out, &t2);
        assert_eq!(second["mobile"]["receiptType"], "income");
        assert_eq!(second["mobile"]["settlementReason"], Value::Null);

        // Changing only the receipt type is a change, not a no-op.
        let mut t3 = t2.clone();
        t3.receipt_type = Some("settlement".into());
        assert!(matches!(plan_enrichment(&second, &t3, false), EnrichmentPlan::Apply(_)));
    }

    #[test]
    fn blank_fields_become_null() {
        let mut t = txn();
        t.category = None;
        t.tags = vec![" ".into()];
        t.notes = Some("  ".into());
        let out = applied(&json!({}), &t);
        assert_eq!(out["expense"], json!({"category": null, "tags": null, "comment": null, "source": "mobile"}));
    }

    #[test]
    fn pushed_entry_is_never_written() {
        assert_eq!(
            plan_enrichment(&json!({}), &txn(), true),
            EnrichmentPlan::NoOp { reason: NoOpReason::Pushed }
        );
        assert_eq!(plan_release(&json!({"mobile": {"uuid": "u1"}}), "u1", true), EnrichmentPlan::NoOp { reason: NoOpReason::Pushed });
        let mut t = txn();
        t.review_state = ReviewState::NeedsDetails;
        assert_eq!(plan_enrichment(&json!({}), &t, true), EnrichmentPlan::NoOp { reason: NoOpReason::Pushed });
    }

    #[test]
    fn rerun_same_rev_is_noop_newer_rev_updates() {
        let first = applied(&json!({}), &txn());
        assert_eq!(plan_enrichment(&first, &txn(), false), EnrichmentPlan::NoOp { reason: NoOpReason::Unchanged });
        let mut t2 = txn();
        t2.rev = 4;
        t2.category = Some("Travel".into());
        let second = applied(&first, &t2);
        assert_eq!(second["expense"]["category"], "Travel");
        assert_eq!(second["mobile"]["rev"], 4);
    }

    #[test]
    fn update_preserves_unknown_expense_keys_it_does_not_own() {
        // Merge, not replace: a key another tool added under a mobile-owned expense stays.
        let meta = json!({"expense": {"source": "mobile", "extra": 1}, "mobile": {"uuid": "u1"}});
        let out = applied(&meta, &txn());
        assert_eq!(out["expense"]["extra"], 1);
        assert_eq!(out["expense"]["category"], "Food");
    }

    #[test]
    fn expense_report_owned_expense_is_not_overwritten() {
        let meta = json!({"expense": {"category": "Dining", "source": "expense-report", "fileHash": "h"}});
        let plan = plan_enrichment(&meta, &txn(), false);
        match &plan {
            EnrichmentPlan::Apply(e) => {
                assert!(e.set_expense.is_none());
                assert!(e.set_mobile.is_some());
                assert_eq!(e.expense_skipped, Some(ExpenseSkipped::OwnedByExpenseReport));
            }
            p => panic!("{p:?}"),
        }
        let mut m = meta.clone();
        plan.apply_to(&mut m);
        assert_eq!(m["expense"], meta["expense"]);
        assert_eq!(m["mobile"]["uuid"], "u1");
        // Re-run is a no-op.
        assert_eq!(plan_enrichment(&m, &txn(), false), EnrichmentPlan::NoOp { reason: NoOpReason::Unchanged });
    }

    #[test]
    fn report_owned_expense_survives_release_and_unconfirm() {
        let meta = json!({"expense": {"category": "Dining", "source": "expense-report"}, "mobile": {"uuid": "u1"}});
        let mut m = meta.clone();
        plan_release(&meta, "u1", false).apply_to(&mut m);
        assert_eq!(m, json!({"expense": {"category": "Dining", "source": "expense-report"}}));
        let mut t = txn();
        t.review_state = ReviewState::AutoFilled;
        let mut m = meta.clone();
        plan_enrichment(&meta, &t, false).apply_to(&mut m);
        assert_eq!(m, json!({"expense": {"category": "Dining", "source": "expense-report"}}));
    }

    #[test]
    fn second_txn_does_not_overwrite_first() {
        let first = applied(&json!({}), &txn());
        let mut t2 = txn();
        t2.uuid = "u2".into();
        t2.category = Some("Other".into());
        assert_eq!(
            plan_enrichment(&first, &t2, false),
            EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn }
        );
        // And its release / un-confirm does not strip the first's data.
        assert_eq!(plan_release(&first, "u2", false), EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn });
        t2.review_state = ReviewState::NeedsDetails;
        assert_eq!(plan_enrichment(&first, &t2, false), EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn });
    }

    #[test]
    fn unconfirmed_removes_only_mobile_written() {
        let meta = applied(&json!({"statementNarration": "n", "cardHolder": "A"}), &txn());
        for state in [ReviewState::NeedsDetails, ReviewState::AutoFilled, ReviewState::NotExpense] {
            let mut t = txn();
            t.review_state = state;
            let mut m = meta.clone();
            plan_enrichment(&meta, &t, false).apply_to(&mut m);
            assert_eq!(m, json!({"statementNarration": "n", "cardHolder": "A"}), "{state:?}");
        }
        let mut t = txn();
        t.deleted = true;
        let mut m = meta.clone();
        plan_enrichment(&meta, &t, false).apply_to(&mut m);
        assert!(m.get("expense").is_none() && m.get("mobile").is_none());
    }

    #[test]
    fn unconfirmed_with_nothing_written_is_noop() {
        let mut t = txn();
        t.review_state = ReviewState::NeedsDetails;
        assert_eq!(
            plan_enrichment(&json!({"raw": []}), &t, false),
            EnrichmentPlan::NoOp { reason: NoOpReason::NothingToRemove }
        );
        assert_eq!(plan_release(&json!({}), "u1", false), EnrichmentPlan::NoOp { reason: NoOpReason::NothingToRemove });
    }

    #[test]
    fn release_removes_expense_and_mobile() {
        let meta = applied(&json!({"raw": [1]}), &txn());
        let mut m = meta.clone();
        plan_release(&meta, "u1", false).apply_to(&mut m);
        assert_eq!(m, json!({"raw": [1]}));
    }

    #[test]
    fn non_object_metadata_is_replaced() {
        let mut m = Value::Null;
        plan_enrichment(&Value::Null, &txn(), false).apply_to(&mut m);
        assert_eq!(m["mobile"]["uuid"], "u1");
    }

    #[test]
    fn people_are_written_only_when_sent() {
        use crate::sync::protocol::{People, Person};
        let none = applied(&json!({}), &txn());
        assert!(none["mobile"].get("people").is_none(), "no key without people");
        let t = EnrichTxn {
            people: Some(People {
                with: vec![Person { name: "Asha".into(), company: None }],
                reason: Some("ride".into()),
            }),
            ..txn()
        };
        let m = applied(&json!({}), &t);
        assert_eq!(m["mobile"]["people"], json!({"with": [{"name": "Asha", "company": null}], "for": "ride"}));
        // Un-confirming removes it with the rest of the phone's input.
        let gone = applied(&m, &EnrichTxn { review_state: ReviewState::AutoFilled, ..t });
        assert!(gone.get("mobile").is_none());
    }
}
