//! Feature vectors — the "context" a decision is made in.
//!
//! A domain adapter (trade import today; Day Book + expense-report context
//! later) describes each assignment slot as a bag of namespaced features:
//! categorical facts (`act=sell`, `kind=stt`, `broker=nj`), exact identifiers
//! (`isin=INE…`, `demat=…`) and cleaned keywords from free text
//! (`label~exchange`). The bag becomes an L2-normalised sparse vector, so
//! cosine similarity between two contexts is a plain dot product.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::clean;

/// Sparse, L2-normalised feature vector, sorted by feature name (stable for
/// hashing and storage).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SparseVec(pub Vec<(String, f32)>);

impl SparseVec {
    /// Cosine similarity (both sides are already unit-length).
    pub fn cosine(&self, other: &SparseVec) -> f32 {
        let (a, b) = (&self.0, &other.0);
        let (mut i, mut j, mut dot) = (0, 0, 0f32);
        while i < a.len() && j < b.len() {
            match a[i].0.cmp(&b[j].0) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    dot += a[i].1 * b[j].1;
                    i += 1;
                    j += 1;
                }
            }
        }
        dot
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A stable identity for the context, used to fold repeated decisions on
    /// an identical context into one weighted example instead of many rows.
    pub fn key(&self) -> String {
        let mut s = String::new();
        for (f, w) in &self.0 {
            s.push_str(f);
            s.push('=');
            s.push_str(&format!("{w:.3}"));
            s.push(';');
        }
        s
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "[]".into())
    }

    pub fn from_json(s: &str) -> SparseVec {
        SparseVec(serde_json::from_str(s).unwrap_or_default())
    }
}

/// Builder for a slot's features.
#[derive(Debug, Default, Clone)]
pub struct FeatureBag {
    weights: BTreeMap<String, f32>,
}

impl FeatureBag {
    pub fn new() -> Self {
        Self::default()
    }

    /// A categorical fact, e.g. `cat("act", "sell", 0.5)`. Blank values are
    /// skipped.
    pub fn cat(&mut self, ns: &str, value: &str, weight: f32) -> &mut Self {
        let v = value.trim().to_lowercase();
        if !v.is_empty() {
            self.add(format!("{ns}={v}"), weight);
        }
        self
    }

    /// An exact identifier compared punctuation-insensitively (ISIN, demat id).
    pub fn exact(&mut self, ns: &str, value: &str, weight: f32) -> &mut Self {
        let v = clean::compact(value);
        if !v.is_empty() {
            self.add(format!("{ns}={v}"), weight);
        }
        self
    }

    /// Free text: cleaned to keywords, the weight shared across them so a long
    /// label doesn't drown a short one.
    pub fn text(&mut self, ns: &str, text: &str, weight: f32) -> &mut Self {
        let kws = clean::keywords(text);
        if kws.is_empty() {
            return self;
        }
        let each = weight / (kws.len() as f32).sqrt();
        for k in kws {
            self.add(format!("{ns}~{k}"), each);
        }
        self
    }

    fn add(&mut self, key: String, weight: f32) {
        *self.weights.entry(key).or_insert(0.0) += weight;
    }

    /// The normalised vector.
    pub fn build(&self) -> SparseVec {
        let norm = self.weights.values().map(|w| w * w).sum::<f32>().sqrt();
        if norm == 0.0 {
            return SparseVec::default();
        }
        SparseVec(self.weights.iter().map(|(k, w)| (k.clone(), w / norm)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_contexts_are_similar_and_disjoint_ones_are_not() {
        let mut a = FeatureBag::new();
        a.cat("kind", "stt", 1.0).text("label", "Securities Transaction Tax", 1.0);
        let mut b = FeatureBag::new();
        b.cat("kind", "STT", 1.0).text("label", "securities transaction tax 12.30", 1.0);
        let mut c = FeatureBag::new();
        c.cat("kind", "brokerage", 1.0).text("label", "Brokerage", 1.0);
        let (a, b, c) = (a.build(), b.build(), c.build());
        assert!((a.cosine(&b) - 1.0).abs() < 1e-5);
        assert_eq!(a.cosine(&c), 0.0);
        assert_eq!(a.key(), b.key());
    }

    #[test]
    fn json_roundtrip() {
        let mut a = FeatureBag::new();
        a.cat("broker", "nj", 1.0).exact("demat", "1208-1600 0012", 0.5);
        let v = a.build();
        assert_eq!(SparseVec::from_json(&v.to_json()), v);
    }
}
