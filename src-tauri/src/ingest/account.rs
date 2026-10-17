//! Which company · bank ledger a statement file belongs to — suggested from
//! what the file itself says, so the import starts from the file (pure; the
//! command layer supplies the cached ledgers and the remembered decisions).
//!
//! Signals, strongest first: the statement's account / card number against a
//! ledger's `<BANKDETAILS>` number (`ingest::entity`'s mask-aware match); its
//! last four digits in the ledger's name ("HDFC CC 4321"); and the learner's
//! memory of earlier imports (`learn`, domain [`DOMAIN`]) — the account
//! digits, the column headers and the file name, labelled with the ledger the
//! user kept. A correction on the preview is taught at confirm.

use std::collections::HashMap;

use crate::learn::{self, Config, Example, FeatureBag, SparseVec};

pub const DOMAIN: &str = "statementAccount";
pub const FIELD: &str = "bankLedger";

/// A ledger a statement can be imported into.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub guid: String,
    pub name: String,
    pub company: String,
    pub account_no: Option<String>,
}

/// A ranked suggestion: the candidate index, its score and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub index: usize,
    pub score: f32,
    pub reasons: Vec<String>,
}

const ACCOUNT_MATCH: f32 = 1.5;
const NAME_DIGITS: f32 = 0.75;
/// A preselection needs this much, and the runner-up at most `SURE_SHARE` of it.
const SURE_SCORE: f32 = 0.75;
const SURE_SHARE: f32 = 0.6;

/// The last four digits of the statement's account / card number (a masked
/// number still ends in its real digits: "999999XXXXXX4321").
pub fn tail4(entity: Option<&str>) -> Option<String> {
    let e = entity?.trim();
    let tail: String = e.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    (tail.len() >= 4).then(|| tail.chars().take(4).collect::<String>().chars().rev().collect())
}

/// The learner's context for a statement file.
pub fn features(entity: Option<&str>, headers: &[String], file_name: &str) -> SparseVec {
    let mut b = FeatureBag::new();
    if let Some(t) = tail4(entity) {
        b.exact("acct4", &t, 3.0);
    }
    // The column layout identifies the bank's export format.
    let named: Vec<String> = headers
        .iter()
        .map(|h| crate::csv_import::columns::normalize(h))
        .filter(|h| !h.is_empty() && !h.starts_with("column "))
        .collect();
    if !named.is_empty() {
        b.exact("hdr", &named.join("|"), 1.5);
        b.text("hdrw", &named.join(" "), 0.5);
    }
    // File-name words ("Billedstatements", "OpTransactionHistory"), not its
    // dates or numbers.
    let stem = file_name.rsplit_once('.').map(|(s, _)| s).unwrap_or(file_name);
    let words: Vec<String> = stem
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| w.len() >= 3 && !is_month(w))
        .map(str::to_lowercase)
        .collect();
    if !words.is_empty() {
        b.text("file", &words.join(" "), 1.0);
    }
    b.build()
}

fn is_month(w: &str) -> bool {
    const M: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let l = w.to_lowercase();
    M.iter().any(|m| l.starts_with(m)) && l.len() <= 9
}

/// Rank every candidate (best first, zero scores dropped) and say whether the
/// best is sure enough to preselect.
pub fn rank(entity: Option<&str>, query: &SparseVec, cands: &[Candidate], examples: &[Example]) -> (Vec<Ranked>, bool) {
    let mut out: Vec<Ranked> = cands.iter().enumerate().map(|(index, _)| Ranked { index, score: 0.0, reasons: Vec::new() }).collect();
    let tail = tail4(entity);
    for (i, c) in cands.iter().enumerate() {
        if c.account_no.is_some() && crate::ingest::entity::match_account(entity, c.account_no.as_deref()).status == "matched" {
            out[i].score += ACCOUNT_MATCH;
            out[i].reasons.push("account number matches".into());
        } else if let Some(t) = &tail {
            let name_digits = c.name.split(|ch: char| !ch.is_ascii_digit()).any(|run| run.ends_with(t.as_str()));
            if name_digits {
                out[i].score += NAME_DIGITS;
                out[i].reasons.push(format!("name has ••{t}"));
            }
        }
    }
    // Memory of earlier imports: kNN vote (weight × similarity²) per ledger.
    let by_guid: HashMap<&str, usize> = cands.iter().enumerate().map(|(i, c)| (c.guid.as_str(), i)).collect();
    let mut votes: HashMap<usize, (f32, usize)> = HashMap::new();
    for (sim, ei) in learn::nearest(query, examples, &Config::default()) {
        let e = &examples[ei];
        if let Some(&i) = by_guid.get(e.label_id.as_str()) {
            let v = votes.entry(i).or_default();
            v.0 += e.weight * sim * sim;
            v.1 += 1;
        }
    }
    for (i, (v, n)) in votes {
        out[i].score += v;
        if v > 0.0 {
            out[i].reasons.push(format!("{n} similar earlier import{}", if n == 1 { "" } else { "s" }));
        }
    }
    out.retain(|r| r.score > 0.0);
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
    let sure = match out.as_slice() {
        [] => false,
        [top] => top.score >= SURE_SCORE,
        [top, second, ..] => top.score >= SURE_SCORE && second.score <= top.score * SURE_SHARE,
    };
    (out, sure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(guid: &str, name: &str, company: &str, acct: Option<&str>) -> Candidate {
        Candidate { guid: guid.into(), name: name.into(), company: company.into(), account_no: acct.map(String::from) }
    }

    #[test]
    fn account_number_then_name_digits_then_memory() {
        let cands = vec![
            cand("hdfc", "HDFC Bank", "A", Some("50100012345678")),
            cand("cc", "HDFC CC 4321", "A", None),
            cand("cc-b", "ICICI Card 1111", "B", None),
        ];
        let headers = vec!["Date".to_string(), "Description".into(), "AMT".into()];
        let q = features(Some("999999XXXXXX4321"), &headers, "Billedstatements_4321.xls");
        let (r, sure) = rank(Some("999999XXXXXX4321"), &q, &cands, &[]);
        assert_eq!((r[0].index, sure), (1, true), "{r:?}");

        let q = features(Some("XXXX5678"), &headers, "x.csv");
        let (r, sure) = rank(Some("XXXX5678"), &q, &cands, &[]);
        assert_eq!((r[0].index, sure), (0, true), "account number match: {r:?}");

        // Nothing in the file names a ledger: memory decides once taught.
        let q = features(None, &headers, "OpTransactionHistory.csv");
        assert!(rank(None, &q, &cands, &[]).0.is_empty());
        let ex = Example { features: q.clone(), label_id: "cc-b".into(), label_name: "ICICI Card 1111".into(), weight: 1.0 };
        let (r, sure) = rank(None, &q, &cands, &[ex]);
        assert_eq!((r[0].index, sure), (2, true), "{r:?}");
    }

    #[test]
    fn two_equal_matches_are_not_preselected() {
        let cands = vec![cand("a", "Card 4321", "A", None), cand("b", "Old card 4321", "B", None)];
        let q = features(Some("4321"), &[], "s.csv");
        let (r, sure) = rank(Some("4321"), &q, &cands, &[]);
        assert_eq!(r.len(), 2);
        assert!(!sure);
    }
}
