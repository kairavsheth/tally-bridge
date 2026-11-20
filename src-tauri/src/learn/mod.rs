//! Human-in-the-loop assignment learner — a reusable, domain-agnostic kNN
//! classifier that learns from the user's review decisions.
//!
//! Pipeline (all pure; persistence lives in `db::learn`):
//!
//! 1. **Clean** (`clean`): strip noise (reference numbers, amounts, dates,
//!    punctuation, legal suffixes, filler words) and extract the distinctive
//!    keywords of every raw string.
//! 2. **Featurise** (`features`): a domain adapter turns one *assignment slot*
//!    (e.g. "the expense ledger for this STT charge") into a namespaced,
//!    weighted, L2-normalised context vector.
//! 3. **Decide** (`knn`): kNN vote over remembered decisions + idf name match
//!    against the available masters → auto-assign when decisive, otherwise
//!    ranked suggestions (abstains on overlapping partial matches).
//! 4. **Learn** (`Outcome`): every review action becomes a signed reward on the
//!    (context, master) pair — accepting an auto-assignment or clicking a
//!    suggestion reinforces it, overriding one penalises the rejected master
//!    and reinforces the chosen one more strongly.
//!
//! A *domain* names the adapter (`trade` today; `daybook` — bank narrations
//! with expense-report category/tags as extra context — later) and a *field*
//! names the kind of slot within it, so one store serves every screen without
//! cross-talk. Masters are always remembered by **Tally GUID** (rename-proof).

pub mod clean;
pub mod features;
pub mod knn;

pub use features::{FeatureBag, SparseVec};
pub use knn::{classify, nearest, Candidate, Config, Example, Facet, Query, Scored};

/// Domains served by the learner.
pub const DOMAIN_TRADE: &str = "trade";

/// A review action, and the reward it teaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The user accepted the classifier's auto-assignment.
    Accepted,
    /// The user clicked one of the suggestion chips.
    Suggestion,
    /// The user replaced an auto-assignment with another master.
    Corrected,
    /// The user assigned a master where the classifier had none.
    Manual,
    /// The master the user rejected (paired with a `Corrected`).
    Rejected,
}

impl Outcome {
    pub fn reward(self) -> f32 {
        match self {
            Outcome::Accepted | Outcome::Suggestion | Outcome::Manual => 1.0,
            Outcome::Corrected => 1.5,
            Outcome::Rejected => -1.0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Accepted => "accepted",
            Outcome::Suggestion => "suggestion",
            Outcome::Corrected => "corrected",
            Outcome::Manual => "manual",
            Outcome::Rejected => "rejected",
        }
    }
}

/// Accumulated reward per (context, master) is clamped to this range, so a
/// long streak can't make an example impossible to unlearn.
pub const WEIGHT_MIN: f32 = -3.0;
pub const WEIGHT_MAX: f32 = 5.0;

/// The rewards one decision on a slot teaches: `(master, outcome)` pairs.
/// `auto` is what the classifier had assigned (if anything), `chosen` what the
/// user settled on (`None` = cleared), `via_chip` whether a chip was clicked.
pub fn rewards_for<'a>(
    auto: Option<&'a Candidate>,
    chosen: Option<&'a Candidate>,
    via_chip: bool,
) -> Vec<(&'a Candidate, Outcome)> {
    match (auto, chosen) {
        (Some(a), Some(c)) if a.id == c.id => vec![(c, Outcome::Accepted)],
        (Some(a), Some(c)) => vec![
            (c, if via_chip { Outcome::Suggestion } else { Outcome::Corrected }),
            (a, Outcome::Rejected),
        ],
        (Some(a), None) => vec![(a, Outcome::Rejected)],
        (None, Some(c)) => vec![(c, if via_chip { Outcome::Suggestion } else { Outcome::Manual })],
        (None, None) => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: &str) -> Candidate {
        Candidate { id: id.into(), name: id.into() }
    }

    #[test]
    fn rewards_follow_the_review_action() {
        let (a, b) = (c("a"), c("b"));
        assert_eq!(rewards_for(Some(&a), Some(&a), false), vec![(&a, Outcome::Accepted)]);
        assert_eq!(
            rewards_for(Some(&a), Some(&b), false),
            vec![(&b, Outcome::Corrected), (&a, Outcome::Rejected)]
        );
        assert_eq!(
            rewards_for(Some(&a), Some(&b), true),
            vec![(&b, Outcome::Suggestion), (&a, Outcome::Rejected)]
        );
        assert_eq!(rewards_for(Some(&a), None, false), vec![(&a, Outcome::Rejected)]);
        assert_eq!(rewards_for(None, Some(&b), true), vec![(&b, Outcome::Suggestion)]);
        assert_eq!(rewards_for(None, Some(&b), false), vec![(&b, Outcome::Manual)]);
        assert!(rewards_for(None, None, false).is_empty());
    }
}
