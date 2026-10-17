//! Which (company, godown) a holdings-report section belongs to (pure).
//!
//! Brokers differ: one combined report for every investor (NJ — one
//! `Investor Name : X` section each), one file per investor carrying a name and
//! client code (Groww), or a file with no identity at all (Zerodha's CSV). The
//! push resolves each [`ReportSection`](crate::trades::holding_report::ReportSection)
//! against the godowns the trade groups book into, using what the books
//! already know about each godown — the **investor names** and **demat /
//! client codes** printed on its contract notes (`trade_groups.investor` /
//! `demat`) — and, as the tie-breaker or the only signal, how well the
//! section's quantities **agree with the replayed holdings** of the godown on
//! the report date:
//!
//! 1. **Client code** — the section's code equals a godown's demat / client
//!    code (alphanumerics, case-insensitive; or one ends with the other when
//!    both are ≥ 6 digits — a DP id + client id vs the client id alone).
//! 2. else **investor name** — the same name words (honorifics and initials
//!    ignored), or one name's words all inside the other's (≥ 2 words).
//! 3. Among the identity matches (or every godown when the file names nobody)
//!    the best **holdings overlap** wins — the share of the section's rows
//!    whose stock and quantity the godown's projection agrees with.
//!
//! Identity alone decides when it singles out one godown; several godowns of
//! one investor (two brokers) go to the overlap, which must lead clearly.
//! With no identity the overlap must be high and clearly ahead; a section
//! naming someone no godown knows is never assigned by holdings alone (the
//! overlap only ranks the suggestions). Otherwise the
//! section stays **unassigned** and the screen asks the user, listing the
//! ranked candidates. A user assignment always wins (stored, not recomputed).

/// What the books know about one godown a section could belong to.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    /// Investor names on the godown's trade groups.
    pub investors: Vec<String>,
    /// Demat / client codes on the godown's trade groups.
    pub codes: Vec<String>,
    /// Share (0–1) of the section's rows the godown's projection agrees with.
    pub overlap: f64,
}

/// Why a section was matched where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchBy {
    ClientCode,
    Investor,
    Holdings,
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::ClientCode => "clientCode",
            MatchBy::Investor => "investor",
            MatchBy::Holdings => "holdings",
        }
    }
}

/// The verdict for one section.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// The chosen candidate index, if decided.
    pub chosen: Option<usize>,
    pub by: Option<MatchBy>,
    /// Candidate indices worth offering, best first.
    pub ranked: Vec<usize>,
}

const HONORIFICS: [&str; 9] = ["mr", "mrs", "ms", "miss", "shri", "smt", "sri", "dr", "kum"];

/// A person's name as a sorted set of words (≥ 2 letters, honorifics dropped).
fn name_words(s: &str) -> Vec<String> {
    let mut w: Vec<String> = s
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 2 && !HONORIFICS.contains(&w.as_str()))
        .collect();
    w.sort();
    w.dedup();
    w
}

/// Whether two investor names denote the same person.
pub fn same_investor(a: &str, b: &str) -> bool {
    let (a, b) = (name_words(a), name_words(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let (small, big) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    small.len() >= 2 && small.iter().all(|w| big.contains(w))
}

fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()
}

/// Whether two demat / client codes denote the same account.
pub fn same_code(a: &str, b: &str) -> bool {
    let (a, b) = (alnum(a), alnum(b));
    if a.len() < 4 || b.len() < 4 {
        return false;
    }
    if a == b {
        return true;
    }
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    digits(short) && digits(long) && short.len() >= 6 && long.ends_with(short.as_str())
}

/// Decide a section's godown from its identity and the candidates.
pub fn choose(label: Option<&str>, code: Option<&str>, candidates: &[Candidate]) -> Verdict {
    let named = label.is_some_and(|l| !name_words(l).is_empty()) || code.is_some_and(|c| alnum(c).len() >= 4);
    let by_overlap = |ids: &mut Vec<usize>| {
        ids.sort_by(|&x, &y| candidates[y].overlap.total_cmp(&candidates[x].overlap).then(x.cmp(&y)));
    };
    let code_hits: Vec<usize> = match code {
        Some(c) => (0..candidates.len()).filter(|&i| candidates[i].codes.iter().any(|k| same_code(c, k))).collect(),
        None => Vec::new(),
    };
    let name_hits: Vec<usize> = match label {
        Some(l) => (0..candidates.len()).filter(|&i| candidates[i].investors.iter().any(|k| same_investor(l, k))).collect(),
        None => Vec::new(),
    };
    let (mut pool, by) = if !code_hits.is_empty() {
        (code_hits, MatchBy::ClientCode)
    } else if !name_hits.is_empty() {
        (name_hits, MatchBy::Investor)
    } else {
        ((0..candidates.len()).collect(), MatchBy::Holdings)
    };
    by_overlap(&mut pool);
    let best = pool.first().map(|&i| candidates[i].overlap).unwrap_or(0.0);
    let second = pool.get(1).map(|&i| candidates[i].overlap).unwrap_or(0.0);
    let chosen = match by {
        _ if pool.is_empty() => None,
        MatchBy::ClientCode | MatchBy::Investor if pool.len() == 1 => Some(pool[0]),
        // Same investor at several brokers: the holdings must tell them apart.
        MatchBy::ClientCode | MatchBy::Investor if best >= 0.3 && best - second >= 0.15 => Some(pool[0]),
        // Nobody named: only a strong, clear holdings match. A section that
        // names someone the books don't know is never pushed onto another
        // godown by its holdings alone — the overlap then only ranks.
        MatchBy::Holdings if named => None,
        MatchBy::Holdings if best >= 0.6 && best - second >= 0.25 => Some(pool[0]),
        _ => None,
    };
    let ranked: Vec<usize> = if by == MatchBy::Holdings {
        pool.into_iter().filter(|&i| candidates[i].overlap > 0.0).take(5).collect()
    } else {
        pool
    };
    Verdict { by: chosen.map(|_| by), chosen, ranked }
}

/// The share of `rows` (stock key, report qty) the projection agrees with:
/// `projected(key)` is the godown's replayed quantity of that stock (None when
/// the stock doesn't map in that company). Rows of zero quantity are ignored.
pub fn overlap<K>(rows: &[(Option<K>, i64)], projected: impl Fn(&K) -> i64) -> f64 {
    let counted: Vec<&(Option<K>, i64)> = rows.iter().filter(|(_, q)| *q != 0).collect();
    if counted.is_empty() {
        return 0.0;
    }
    let agree = counted.iter().filter(|(k, q)| k.as_ref().is_some_and(|k| projected(k) == *q)).count();
    agree as f64 / counted.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(investors: &[&str], codes: &[&str], overlap: f64) -> Candidate {
        Candidate {
            investors: investors.iter().map(|s| s.to_string()).collect(),
            codes: codes.iter().map(|s| s.to_string()).collect(),
            overlap,
        }
    }

    #[test]
    fn names_and_codes() {
        assert!(same_investor("Kishan Navin Desai", "KISHAN NAVIN DESAI"));
        assert!(same_investor("Mr. Kishan N Desai", "Kishan Navin Desai")); // initial dropped, words inside
        assert!(!same_investor("Rita Navin Desai", "Kishan Navin Desai"));
        assert!(!same_investor("Desai", "Kishan Navin Desai")); // one word isn't enough
        assert!(same_code("2169990088", "2169990088"));
        assert!(same_code("1208160002169990", "02169990")); // DP id + client id vs client id
        assert!(same_code("ab-1234", "AB1234"));
        assert!(!same_code("2169990088", "2169990089"));
    }

    #[test]
    fn combined_report_sections_go_by_investor_name() {
        let cands = [cand(&["KISHAN NAVIN DESAI"], &[], 0.9), cand(&["ANJALI NAVIN DESAI"], &[], 0.0)];
        let v = choose(Some("Kishan Navin Desai"), None, &cands);
        assert_eq!((v.chosen, v.by), (Some(0), Some(MatchBy::Investor)));
        // An investor the books don't know isn't forced onto anyone.
        let v = choose(Some("Rita Navin Desai"), None, &cands);
        assert_eq!(v.chosen, None);
    }

    #[test]
    fn a_client_code_beats_a_name() {
        let cands = [cand(&["Kishan Navin Desai"], &["NJ1234"], 0.2), cand(&["Kishan Navin Desai"], &["2169990088"], 0.0)];
        let v = choose(Some("Kishan Navin Desai"), Some("2169990088"), &cands);
        assert_eq!((v.chosen, v.by), (Some(1), Some(MatchBy::ClientCode)));
    }

    #[test]
    fn one_investor_at_two_brokers_is_told_apart_by_holdings() {
        let cands = [cand(&["Kishan Navin Desai"], &[], 0.1), cand(&["Kishan Navin Desai"], &[], 0.85)];
        assert_eq!(choose(Some("Kishan Navin Desai"), None, &cands).chosen, Some(1));
        // Too close to call: ask.
        let close = [cand(&["Kishan Navin Desai"], &[], 0.5), cand(&["Kishan Navin Desai"], &[], 0.45)];
        let v = choose(Some("Kishan Navin Desai"), None, &close);
        assert_eq!(v.chosen, None);
        assert_eq!(v.ranked, vec![0, 1]);
    }

    #[test]
    fn an_anonymous_file_needs_a_strong_clear_holdings_match() {
        let cands = [cand(&["A B"], &[], 0.9), cand(&["C D"], &[], 0.1), cand(&["E F"], &[], 0.0)];
        let v = choose(None, None, &cands);
        assert_eq!((v.chosen, v.by), (Some(0), Some(MatchBy::Holdings)));
        let weak = [cand(&["A B"], &[], 0.5), cand(&["C D"], &[], 0.1)];
        assert_eq!(choose(None, None, &weak).chosen, None);
    }

    #[test]
    fn overlap_counts_agreeing_rows() {
        let rows = vec![(Some("SBIN"), 10), (Some("TCS"), 5), (None, 3), (Some("ITC"), 0)];
        let proj = |k: &&str| match *k {
            "SBIN" => 10,
            "TCS" => 4,
            _ => 0,
        };
        assert!((overlap(&rows, proj) - 1.0 / 3.0).abs() < 1e-9);
    }
}
