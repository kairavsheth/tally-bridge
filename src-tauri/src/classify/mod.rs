//! Suggestion engine.
//!
//! Combines two sources, in priority order:
//!   1. Rules (`crate::rules`) — first enabled match wins. If the rule is
//!      `auto_apply`, the transaction is classified outright; otherwise it
//!      becomes a reviewable suggestion.
//!   2. History (`classification_history` table) — the ledger most often
//!      chosen for similar narrations, always a reviewable suggestion.
//!
//! Suggestions are never silently committed: only `auto_apply` rules skip
//! the user's review.

use crate::models::SuggestionSource;
use crate::rules::CompiledRule;

#[derive(Debug, Clone)]
pub struct Suggestion {
    pub ledger_name: String,
    pub voucher_type: Option<String>,
    pub source: SuggestionSource,
    /// True only for rule matches with `auto_apply` set.
    pub auto_apply: bool,
}

/// A historic narration -> ledger association loaded from the DB.
#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub narration_key: String,
    pub ledger_name: String,
    pub use_count: i64,
}

/// Produce a suggestion for one narration, if any source has one.
pub fn suggest(
    narration: &str,
    rules: &[CompiledRule],
    history: &[HistoryEntry],
) -> Option<Suggestion> {
    if let Some(m) = crate::rules::first_match(rules, narration) {
        return Some(Suggestion {
            ledger_name: m.rule.ledger_name.clone(),
            voucher_type: m.rule.voucher_type.clone(),
            source: SuggestionSource::Rule,
            auto_apply: m.rule.auto_apply,
        });
    }

    // TODO: real similarity (normalized narration key extraction — strip
    // UPI/NEFT reference numbers, dates, amounts — then weighted lookup).
    // Placeholder: exact key match on the raw narration.
    history
        .iter()
        .filter(|h| h.narration_key == narration)
        .max_by_key(|h| h.use_count)
        .map(|h| Suggestion {
            ledger_name: h.ledger_name.clone(),
            voucher_type: None,
            source: SuggestionSource::History,
            auto_apply: false,
        })
}

/// Reduce a raw narration to a stable key for history matching.
///
/// TODO: strip transaction-specific tokens (reference numbers, dates,
/// amounts) so recurring parties collapse to the same key.
pub fn narration_key(narration: &str) -> String {
    narration.trim().to_uppercase()
}
