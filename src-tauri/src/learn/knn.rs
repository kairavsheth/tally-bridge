//! The decision step: k-nearest-neighbour voting over past human decisions,
//! blended with a keyword match against the candidate masters' names.
//!
//! * **History (kNN).** Every reviewed decision is an [`Example`]: the slot's
//!   context vector, the chosen master (by Tally GUID) and a signed reward
//!   weight (accepting/choosing reinforces, overriding an auto-assignment
//!   penalises the rejected master). The `k` most similar examples vote for
//!   their label with `weight × similarity²`, so near-identical contexts
//!   dominate and loosely similar ones barely count.
//! * **Name match (cold start).** idf-weighted cosine between the slot's
//!   keywords and each candidate's name keywords, restricted to the candidate
//!   vocabulary — words every ledger shares ("exps", "trading") carry little,
//!   distinctive ones ("stt", "nj") carry a lot, and extra words in a candidate
//!   ("… HUF") lower its score. `required` keywords gate it: an STCG slot only
//!   name-matches ledgers that actually say "stcg".
//!
//! **Abstain on doubt.** A master is auto-assigned only when it clearly
//! leads: an absolute score floor, a margin over the runner-up and a majority
//! share of the positive mass. Otherwise nothing is assigned and the top
//! candidates come back as suggestions — overlapping partial matches surface
//! as a choice instead of a silent mis-assignment.
//!
//! Labels are Tally GUIDs. Tally prefixes every master GUID with its company's
//! GUID, so a GUID only ever matches inside its own company (renames keep it);
//! an example from another company (or for a since-recreated master) can only
//! transfer by **name**, at a discount.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::clean;
use super::features::SparseVec;

/// A master the slot may be assigned to (ledger / stock item / godown /
/// company), keyed by its Tally GUID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub id: String,
    pub name: String,
}

/// What to classify.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// The slot's context (compared against past examples).
    pub features: SparseVec,
    /// Cleaned keywords to match against candidate names.
    pub keywords: Vec<String>,
    /// When non-empty, a candidate only name-matches if its name carries at
    /// least one of these phrases (every keyword of the phrase — so the hint
    /// "transaction charge" doesn't admit any ledger that merely says
    /// "charges").
    pub required: Vec<String>,
    /// Compact strings that identify a candidate outright when its compact
    /// name equals one (e.g. a traded symbol vs. the Tally stock item).
    pub exact: Vec<String>,
}

/// One remembered human decision.
#[derive(Debug, Clone)]
pub struct Example {
    pub features: SparseVec,
    pub label_id: String,
    pub label_name: String,
    /// Signed reward: positive reinforces the label, negative penalises it.
    pub weight: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Neighbours considered.
    pub k: usize,
    /// Neighbours less similar than this are ignored.
    pub min_similarity: f32,
    /// Weight of the name match relative to one fully-similar example.
    pub name_weight: f32,
    /// Bonus for an exact compact-name identity.
    pub exact_bonus: f32,
    /// Discount for an example that can only be matched by name.
    pub name_transfer: f32,
    pub auto_min_score: f32,
    pub auto_min_margin: f32,
    /// Leader's share of (leader + runner-up).
    pub auto_min_share: f32,
    /// Without any supporting history, the name match alone must be this
    /// strong to auto-assign (a lone partial match like "Shares Applied" for
    /// a "shares" slot stays a suggestion).
    pub auto_min_name: f32,
    pub max_suggestions: usize,
    /// Scores below this are not worth suggesting.
    pub min_suggestion: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            k: 15,
            min_similarity: 0.35,
            name_weight: 1.0,
            exact_bonus: 0.5,
            name_transfer: 0.6,
            auto_min_score: 0.6,
            auto_min_margin: 0.25,
            auto_min_share: 0.6,
            auto_min_name: 0.75,
            max_suggestions: 5,
            min_suggestion: 0.08,
        }
    }
}

/// A candidate with its evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scored {
    pub id: String,
    pub name: String,
    pub score: f32,
    /// kNN vote (may be negative after corrections).
    pub history: f32,
    /// Name-match component, 0..=1 (+ exact bonus).
    pub name_match: f32,
    /// Neighbours that voted for it.
    pub neighbours: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    /// The auto-assigned master, when the classifier is sure.
    pub assigned: Option<Scored>,
    /// Ranked alternatives (includes the assigned one first when present).
    pub suggestions: Vec<Scored>,
    /// Leader's share of (leader + runner-up) score, 0..=1.
    pub confidence: f32,
    /// Human-readable explanation of the leader.
    pub reason: String,
}

pub fn classify(query: &Query, candidates: &[Candidate], examples: &[Example], cfg: &Config) -> Decision {
    if candidates.is_empty() {
        return Decision {
            assigned: None,
            suggestions: Vec::new(),
            confidence: 0.0,
            reason: "no candidates (refresh masters from Tally)".into(),
        };
    }

    let names = name_scores(query, candidates, cfg);
    let (votes, counts) = knn_votes(query, candidates, examples, cfg);

    let mut scored: Vec<Scored> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| Scored {
            id: c.id.clone(),
            name: c.name.clone(),
            score: votes[i] + cfg.name_weight * names[i],
            history: votes[i],
            name_match: names[i],
            neighbours: counts[i],
        })
        .collect();
    scored.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.name.cmp(&b.name)));

    let top = scored[0].clone();
    let second = scored.get(1).map(|s| s.score.max(0.0)).unwrap_or(0.0);
    let lead = top.score.max(0.0);
    let confidence = if lead > 0.0 { lead / (lead + second) } else { 0.0 };

    let sure = top.score >= cfg.auto_min_score
        && top.score - second >= cfg.auto_min_margin
        && confidence >= cfg.auto_min_share
        && top.history >= 0.0
        && (top.history > 0.0 || top.name_match >= cfg.auto_min_name);

    let reason = if top.score <= 0.0 {
        "no match in names or history".into()
    } else {
        explain(&top, sure, top.score - second)
    };
    let suggestions: Vec<Scored> = scored
        .into_iter()
        .filter(|s| s.score >= cfg.min_suggestion)
        .take(cfg.max_suggestions)
        .collect();

    Decision { assigned: sure.then_some(top), suggestions, confidence, reason }
}

fn explain(top: &Scored, sure: bool, margin: f32) -> String {
    let mut parts = Vec::new();
    if top.neighbours > 0 {
        parts.push(format!(
            "{} similar past decision{}",
            top.neighbours,
            if top.neighbours == 1 { "" } else { "s" }
        ));
    }
    if top.name_match > 0.0 {
        parts.push(format!("name match {:.0}%", (top.name_match.min(1.0)) * 100.0));
    }
    let basis = if parts.is_empty() { "weak evidence".to_string() } else { parts.join(" + ") };
    if sure {
        basis
    } else {
        format!("{basis} — not decisive (lead {margin:.2})")
    }
}

/// idf-weighted cosine of query keywords vs each candidate's name keywords.
fn name_scores(query: &Query, candidates: &[Candidate], cfg: &Config) -> Vec<f32> {
    let cand_kw: Vec<HashSet<String>> =
        candidates.iter().map(|c| clean::name_keywords(&c.name).into_iter().collect()).collect();
    let n = candidates.len() as f32;
    let mut df: HashMap<&str, f32> = HashMap::new();
    for set in &cand_kw {
        for t in set {
            *df.entry(t.as_str()).or_insert(0.0) += 1.0;
        }
    }
    let idf = |t: &str| df.get(t).map(|d| (1.0 + n / d).ln()).unwrap_or(0.0);

    // Query restricted to the candidate vocabulary.
    let q: HashSet<&str> =
        query.keywords.iter().map(String::as_str).filter(|t| df.contains_key(t)).collect();
    let q_norm = q.iter().map(|t| idf(t).powi(2)).sum::<f32>().sqrt();
    let exact: HashSet<&str> = query.exact.iter().map(String::as_str).filter(|s| !s.is_empty()).collect();
    let required: Vec<Vec<String>> = query
        .required
        .iter()
        .map(|p| clean::keywords(p))
        .filter(|k| !k.is_empty())
        .collect();

    candidates
        .iter()
        .zip(&cand_kw)
        .map(|(c, kws)| {
            let exact_hit = exact.contains(clean::compact(&c.name).as_str());
            if exact_hit {
                return 1.0 + cfg.exact_bonus;
            }
            if !required.is_empty() && !required.iter().any(|phrase| phrase.iter().all(|w| kws.contains(w))) {
                return 0.0;
            }
            if q_norm == 0.0 {
                return 0.0;
            }
            let c_norm = kws.iter().map(|t| idf(t).powi(2)).sum::<f32>().sqrt();
            if c_norm == 0.0 {
                return 0.0;
            }
            let dot: f32 = kws.iter().filter(|t| q.contains(t.as_str())).map(|t| idf(t).powi(2)).sum();
            dot / (q_norm * c_norm)
        })
        .collect()
}

/// Weighted votes from the `k` nearest past decisions.
/// The remembered decisions that vote for a query: `(similarity, index into
/// examples)`, nearest first — at most `k`, each at least `min_similarity`.
/// Also what the review screens show as "similar past decisions".
pub fn nearest(features: &SparseVec, examples: &[Example], cfg: &Config) -> Vec<(f32, usize)> {
    if features.is_empty() {
        return Vec::new();
    }
    let mut near: Vec<(f32, usize)> = examples
        .iter()
        .enumerate()
        .map(|(i, e)| (features.cosine(&e.features), i))
        .filter(|(s, _)| *s >= cfg.min_similarity)
        .collect();
    near.sort_by(|a, b| b.0.total_cmp(&a.0));
    near.truncate(cfg.k);
    near
}

fn knn_votes(
    query: &Query,
    candidates: &[Candidate],
    examples: &[Example],
    cfg: &Config,
) -> (Vec<f32>, Vec<usize>) {
    let mut votes = vec![0.0f32; candidates.len()];
    let mut counts = vec![0usize; candidates.len()];
    if query.features.is_empty() || examples.is_empty() {
        return (votes, counts);
    }
    let by_id: HashMap<&str, usize> =
        candidates.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();
    let by_name: HashMap<String, usize> =
        candidates.iter().enumerate().map(|(i, c)| (clean::compact(&c.name), i)).collect();

    for (sim, i) in nearest(&query.features, examples, cfg) {
        let e = &examples[i];
        let target = by_id
            .get(e.label_id.as_str())
            .map(|i| (*i, 1.0))
            .or_else(|| by_name.get(&clean::compact(&e.label_name)).map(|i| (*i, cfg.name_transfer)));
        if let Some((i, factor)) = target {
            votes[i] += e.weight * sim * sim * factor;
            counts[i] += 1;
        }
    }
    (votes, counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::features::FeatureBag;

    fn cands(names: &[&str]) -> Vec<Candidate> {
        names.iter().map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() }).collect()
    }

    fn query(kw: &str, required: &[&str], f: SparseVec) -> Query {
        Query {
            features: f,
            keywords: clean::keywords(kw),
            required: required.iter().map(|s| s.to_string()).collect(),
            exact: vec![],
        }
    }

    fn ctx(kind: &str, label: &str) -> SparseVec {
        let mut b = FeatureBag::new();
        b.cat("kind", kind, 1.0).text("label", label, 0.8);
        b.build()
    }

    #[test]
    fn distinctive_name_match_auto_assigns() {
        let c = cands(&["Exps - (Trading) Brokerage", "Exps - (Trading) STT", "Exps - (Trading) Stamp Duty"]);
        let d = classify(&query("stt securities transaction tax", &["stt"], ctx("stt", "STT")), &c, &[], &Config::default());
        assert_eq!(d.assigned.unwrap().name, "Exps - (Trading) STT");
    }

    #[test]
    fn overlapping_partial_matches_abstain_with_suggestions() {
        // Both NJ ledgers match the broker word; neither clearly leads.
        let c = cands(&["Broker - NJ India Invest", "Broker - NJ Wealth", "Broker - Zerodha"]);
        let d = classify(&query("nj broker", &["nj"], SparseVec::default()), &c, &[], &Config::default());
        assert!(d.assigned.is_none(), "{d:?}");
        let names: Vec<&str> = d.suggestions.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"Broker - NJ India Invest") && names.contains(&"Broker - NJ Wealth"));
    }

    #[test]
    fn one_past_decision_breaks_the_tie_and_a_correction_flips_it() {
        let c = cands(&["Broker - NJ India Invest", "Broker - NJ Wealth"]);
        let f = {
            let mut b = FeatureBag::new();
            b.cat("broker", "nj", 1.0).exact("demat", "12081600", 1.0);
            b.build()
        };
        let q = query("nj broker", &["nj"], f.clone());
        let mut ex = vec![Example {
            features: f.clone(),
            label_id: "g-Broker - NJ Wealth".into(),
            label_name: "Broker - NJ Wealth".into(),
            weight: 1.0,
        }];
        let d = classify(&q, &c, &ex, &Config::default());
        assert_eq!(d.assigned.as_ref().unwrap().name, "Broker - NJ Wealth");
        assert_eq!(d.assigned.unwrap().neighbours, 1);

        // The user overrides: penalty on Wealth, reward on India.
        ex[0].weight = -1.0;
        ex.push(Example {
            features: f,
            label_id: "g-Broker - NJ India Invest".into(),
            label_name: "Broker - NJ India Invest".into(),
            weight: 1.5,
        });
        let d = classify(&q, &c, &ex, &Config::default());
        assert_eq!(d.assigned.unwrap().name, "Broker - NJ India Invest");
    }

    #[test]
    fn guid_survives_rename_and_other_company_transfers_by_name() {
        let f = ctx("stt", "STT");
        let q = query("stt", &["stt"], f.clone());
        // Renamed in Tally: same GUID, new name with no "stt" in it.
        let renamed = vec![
            Candidate { id: "co1-0101".into(), name: "Securities levy".into() },
            Candidate { id: "co1-0102".into(), name: "Brokerage".into() },
        ];
        let ex = vec![Example {
            features: f.clone(),
            label_id: "co1-0101".into(),
            label_name: "Exps - STT".into(),
            weight: 1.0,
        }];
        assert_eq!(
            classify(&q, &renamed, &ex, &Config::default()).assigned.unwrap().id,
            "co1-0101"
        );
        // Another company: different GUIDs, same name → transferred by name.
        let other = vec![
            Candidate { id: "co2-0055".into(), name: "Exps - STT".into() },
            Candidate { id: "co2-0056".into(), name: "Brokerage".into() },
        ];
        let d = classify(&q, &other, &ex, &Config::default());
        assert_eq!(d.assigned.unwrap().id, "co2-0055");
    }

    #[test]
    fn extra_words_lose_to_the_tighter_name() {
        let c = cands(&["Cap - Navin Hasmukhlal Desai", "Cap - Navin Hasmukhlal Desai - HUF"]);
        let d = classify(
            &query("navin hasmukhlal desai cap capital", &["cap", "capital"], SparseVec::default()),
            &c,
            &[],
            &Config::default(),
        );
        assert_eq!(d.suggestions[0].name, "Cap - Navin Hasmukhlal Desai");
    }

    #[test]
    fn exact_compact_identity_wins() {
        let c = cands(&["Gold ETF", "Gold Bees", "ITC Ltd."]);
        let mut q = query("goldetf", &[], SparseVec::default());
        q.exact = vec!["goldetf".into()];
        assert_eq!(classify(&q, &c, &[], &Config::default()).assigned.unwrap().name, "Gold ETF");
    }

    #[test]
    fn no_candidates_or_no_evidence_assigns_nothing() {
        assert!(classify(&Query::default(), &[], &[], &Config::default()).assigned.is_none());
        let c = cands(&["Shares", "ETF"]);
        let d = classify(&query("zzz", &[], SparseVec::default()), &c, &[], &Config::default());
        assert!(d.assigned.is_none());
        assert!(d.suggestions.is_empty());
    }
}
