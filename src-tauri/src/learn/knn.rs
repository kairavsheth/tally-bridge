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
    /// Strong single inputs whose own past mappings vote on their own (see
    /// [`Facet`]) — e.g. "category Food went to *Food Exps* 4 of 4 times".
    pub facets: Vec<Facet>,
}

/// A **facet**: one input (or a few related ones) of the context, given its
/// own say. The full-context kNN only hears an input through the whole
/// vector's cosine, so a decisive input (the expense category, the payee's
/// merchant key, "on behalf of" company) is diluted whenever the rest of the
/// context differs (another account, amount band, channel …). A facet looks
/// at the past decisions **through that input alone**:
///
/// * The query's and each example's features with a key starting with one of
///   `keys` form two sub-vectors (re-normalised); their cosine is the facet
///   similarity. Examples below `min_similarity` are ignored.
/// * `scope` keys must agree **exactly** (same set of `scope`-prefixed
///   features) — e.g. the direction, so a refund's category doesn't vote with
///   the spends of that category. Neither side having them also agrees.
/// * Each matching example adds `reward × similarity²` to its label (an
///   other-company label only by name, at `name_transfer`). The facet's score
///   for a label is its **smoothed share** of the facet's positive mass:
///   `weight × vote / (positive mass + facet_prior)`, clamped to ±`weight`.
///   One consistent past decision gives ½·weight, three ¾·weight, a category
///   split 50/50 between two ledgers gives each about ½ of that — consistency
///   and evidence both count, and no facet can outvote its weight.
#[derive(Debug, Clone, PartialEq)]
pub struct Facet {
    /// Shown in the reason ("category", "payee", …).
    pub label: String,
    /// The input's own text (e.g. the category name), for the reason.
    pub value: String,
    pub keys: Vec<String>,
    pub scope: Vec<String>,
    pub weight: f32,
}

impl Facet {
    pub fn new(label: &str, value: &str, keys: &[&str], weight: f32) -> Self {
        Facet {
            label: label.into(),
            value: value.trim().into(),
            keys: keys.iter().map(|k| k.to_string()).collect(),
            scope: Vec::new(),
            weight,
        }
    }

    pub fn scoped(mut self, scope: &[&str]) -> Self {
        self.scope = scope.iter().map(|k| k.to_string()).collect();
        self
    }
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
    /// A facet only hears examples at least this similar on its own input.
    pub facet_min_similarity: f32,
    /// Smoothing mass of a facet's share (see [`Facet`]): with 1.0, one
    /// past decision is worth half the facet's weight.
    pub facet_prior: f32,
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
            facet_min_similarity: 0.7,
            facet_prior: 1.0,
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
    /// Sum of the facets' shares for it (see [`Facet`]); may be negative.
    #[serde(default)]
    pub facet: f32,
    /// The strongest supporting facet, for the reason ("category “Food” → 3
    /// of 3 past decisions").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facet_basis: Option<String>,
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
    let facets = facet_votes(query, candidates, examples, cfg);

    let mut scored: Vec<Scored> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| Scored {
            id: c.id.clone(),
            name: c.name.clone(),
            score: votes[i] + facets[i].0 + cfg.name_weight * names[i],
            history: votes[i],
            name_match: names[i],
            neighbours: counts[i],
            facet: facets[i].0,
            facet_basis: facets[i].1.clone(),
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
        && top.facet >= 0.0
        && (top.history > 0.0 || top.facet > 0.0 || top.name_match >= cfg.auto_min_name);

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
    if let Some(b) = top.facet_basis.as_ref().filter(|_| top.facet > 0.0) {
        parts.push(b.clone());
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

/// The features of `v` whose key starts with one of `keys`, re-normalised.
fn sub_vector<'a>(v: &'a SparseVec, keys: &[String]) -> Vec<(&'a str, f32)> {
    let picked: Vec<(&str, f32)> = v
        .0
        .iter()
        .filter(|(k, _)| keys.iter().any(|p| k.starts_with(p.as_str())))
        .map(|(k, w)| (k.as_str(), *w))
        .collect();
    let norm = picked.iter().map(|(_, w)| w * w).sum::<f32>().sqrt();
    if norm == 0.0 {
        return Vec::new();
    }
    picked.into_iter().map(|(k, w)| (k, w / norm)).collect()
}

/// Cosine of `q` (a re-normalised sub-vector) with `e`'s features under
/// `keys` — one merge pass, no allocation (runs per example per facet).
fn sub_cosine(q: &[(&str, f32)], e: &SparseVec, keys: &[String]) -> f32 {
    let (mut i, mut dot, mut norm) = (0, 0f32, 0f32);
    for (k, w) in e.0.iter().filter(|(k, _)| keys.iter().any(|p| k.starts_with(p.as_str()))) {
        norm += w * w;
        while i < q.len() && q[i].0 < k.as_str() {
            i += 1;
        }
        if i < q.len() && q[i].0 == k.as_str() {
            dot += q[i].1 * w;
        }
    }
    if norm == 0.0 {
        0.0
    } else {
        dot / norm.sqrt()
    }
}

/// The `scope` feature keys of a vector.
fn scope_keys<'a>(v: &'a SparseVec, scope: &'a [String]) -> impl Iterator<Item = &'a str> + 'a {
    v.0.iter().map(|(k, _)| k.as_str()).filter(move |k| scope.iter().any(|p| k.starts_with(p.as_str())))
}

/// Per candidate: the summed facet score and the strongest facet's reason.
fn facet_votes(query: &Query, candidates: &[Candidate], examples: &[Example], cfg: &Config) -> Vec<(f32, Option<String>)> {
    let mut out: Vec<(f32, Option<String>, f32)> = vec![(0.0, None, 0.0); candidates.len()];
    if query.facets.is_empty() || examples.is_empty() {
        return out.into_iter().map(|(s, b, _)| (s, b)).collect();
    }
    let by_id: HashMap<&str, usize> = candidates.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();
    let by_name: HashMap<String, usize> =
        candidates.iter().enumerate().map(|(i, c)| (clean::compact(&c.name), i)).collect();
    for facet in query.facets.iter().filter(|f| f.weight > 0.0 && !f.keys.is_empty()) {
        let q = sub_vector(&query.features, &facet.keys);
        if q.is_empty() {
            continue;
        }
        let q_scope: Vec<&str> = scope_keys(&query.features, &facet.scope).collect();
        let mut vote = vec![0.0f32; candidates.len()];
        let mut seen = vec![0usize; candidates.len()];
        for e in examples {
            if !facet.scope.is_empty() && !scope_keys(&e.features, &facet.scope).eq(q_scope.iter().copied()) {
                continue;
            }
            let sim = sub_cosine(&q, &e.features, &facet.keys);
            if sim < cfg.facet_min_similarity {
                continue;
            }
            let target = by_id
                .get(e.label_id.as_str())
                .map(|i| (*i, 1.0))
                .or_else(|| by_name.get(&clean::compact(&e.label_name)).map(|i| (*i, cfg.name_transfer)));
            if let Some((i, factor)) = target {
                vote[i] += e.weight * sim * sim * factor;
                seen[i] += 1;
            }
        }
        let mass: f32 = vote.iter().map(|v| v.max(0.0)).sum();
        let total_seen: usize = seen.iter().sum();
        for (i, v) in vote.iter().enumerate() {
            if *v == 0.0 {
                continue;
            }
            let share = (facet.weight * v / (mass + cfg.facet_prior)).clamp(-facet.weight, facet.weight);
            out[i].0 += share;
            if share > out[i].2 {
                out[i].2 = share;
                let what = if facet.value.is_empty() {
                    facet.label.clone()
                } else {
                    format!("{} “{}”", facet.label, facet.value)
                };
                out[i].1 = Some(format!("{what} → this in {} of {} past decisions", seen[i], total_seen));
            }
        }
    }
    out.into_iter().map(|(s, b, _)| (s, b)).collect()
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
            facets: vec![],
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

    /// A context sharing only its category with past decisions (another
    /// account, channel, amount band …): the full-context kNN barely hears
    /// it; the category facet does.
    fn facet_ctx(cat: &str, dir: &str, others: &[&str]) -> SparseVec {
        let mut b = FeatureBag::new();
        b.text("cat", cat, 1.0).cat("dir", dir, 0.5);
        for o in others {
            b.cat(o, "x", 1.0);
        }
        b.build()
    }

    fn cat_query(dir: &str) -> Query {
        Query {
            features: facet_ctx("Food", dir, &["q1", "q2", "q3", "q4"]),
            keywords: vec![],
            required: vec![],
            exact: vec![],
            facets: vec![Facet::new("category", "Food", &["cat~"], 1.2).scoped(&["dir="])],
        }
    }

    fn ex_for(label: &str, dir: &str, others: &[&str], weight: f32) -> Example {
        Example {
            features: facet_ctx("Food", dir, others),
            label_id: format!("g-{label}"),
            label_name: label.into(),
            weight,
        }
    }

    #[test]
    fn category_facet_carries_its_past_mapping_through_a_different_context() {
        let c = cands(&["Staff Welfare", "Rent", "Repairs"]);
        let ex: Vec<Example> =
            (0..3).map(|i| ex_for("Staff Welfare", "dr", &[["a", "b", "c"][i], "e1", "e2", "e3"], 1.0)).collect();
        // Without the facet: the contexts are too far apart to vote.
        let mut plain = cat_query("dr");
        plain.facets.clear();
        assert!(classify(&plain, &c, &ex, &Config::default()).assigned.is_none());
        // With it: 3 consistent decisions → 1.2 × 3 / 4 = 0.9.
        let d = classify(&cat_query("dr"), &c, &ex, &Config::default());
        let a = d.assigned.expect("assigned by the category facet");
        assert_eq!(a.name, "Staff Welfare");
        assert!((a.facet - 0.9).abs() < 1e-4, "{a:?}");
        assert!(d.reason.contains("category “Food” → this in 3 of 3"), "{}", d.reason);
    }

    #[test]
    fn facet_scope_keeps_refunds_apart_and_splits_abstain() {
        let c = cands(&["Staff Welfare", "Rent"]);
        // Spends (dr) never vote for a refund (cr).
        let ex: Vec<Example> = (0..3).map(|_| ex_for("Staff Welfare", "dr", &["e1"], 1.0)).collect();
        let d = classify(&cat_query("cr"), &c, &ex, &Config::default());
        assert!(d.suggestions.iter().all(|s| s.facet == 0.0));
        // A category split evenly between two ledgers: each 1.2 × 2 / 5, no assignment.
        let mut split = ex[..2].to_vec();
        split.extend((0..2).map(|_| ex_for("Rent", "dr", &["e1"], 1.0)));
        let d = classify(&cat_query("dr"), &c, &split, &Config::default());
        assert!(d.assigned.is_none(), "{d:?}");
        assert!((d.suggestions[0].facet - 0.48).abs() < 1e-4);
        assert_eq!(d.suggestions.len(), 2);
    }

    #[test]
    fn a_rejection_through_the_facet_blocks_auto_assignment() {
        let c = cands(&["Staff Welfare", "Rent"]);
        let mut ex = vec![ex_for("Staff Welfare", "dr", &["e1"], 1.0), ex_for("Staff Welfare", "dr", &["e2"], 1.0)];
        ex.push(ex_for("Staff Welfare", "dr", &["e3"], -3.0));
        let d = classify(&cat_query("dr"), &c, &ex, &Config::default());
        assert!(d.assigned.is_none());
        // Bounded: never beyond the facet's weight.
        assert!(d.suggestions.iter().all(|s| s.facet >= -1.2));
    }
}
