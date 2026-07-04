//! Delimiter detection, including multi-character delimiters.
//!
//! Candidates are not hard-coded: every maximal run of delimiter-capable
//! punctuation found in the file (e.g. `~|~`, `^|^`, `|||`) becomes a
//! candidate, along with its individual characters. Each candidate is then
//! scored by how much *meaningful* tabular structure it produces, and the
//! best one wins. Date/time separators (`-` `/` `.` `:`) are deliberately
//! not delimiter-capable.

use std::collections::{HashMap, HashSet};

const DELIM_CHARS: &[char] = &[',', ';', '|', '~', '^', '\t', '#', '!', '$', '%'];

/// Detect the most plausible delimiter for the given lines.
pub fn detect(lines: &[&str]) -> Option<String> {
    let mut candidates: HashSet<String> = HashSet::new();
    for line in lines {
        let mut run = String::new();
        for ch in line.chars() {
            if DELIM_CHARS.contains(&ch) {
                run.push(ch);
            } else if !run.is_empty() {
                for c in run.chars() {
                    candidates.insert(c.to_string());
                }
                candidates.insert(std::mem::take(&mut run));
            }
        }
        if !run.is_empty() {
            for c in run.chars() {
                candidates.insert(c.to_string());
            }
            candidates.insert(run);
        }
    }

    let mut best: Option<(u64, String)> = None;
    for cand in candidates {
        let s = score(lines, &cand);
        if s == 0 {
            continue;
        }
        let replace = match &best {
            None => true,
            // Ties go to the longer delimiter: splitting `a~|~b` by `~`
            // scores the same as `~|~`, but `~|~` is the real delimiter.
            // Final tie-break is lexicographic for determinism.
            Some((bs, bc)) => {
                (s, cand.len()) > (*bs, bc.len()) || (s == *bs && cand.len() == bc.len() && cand < *bc)
            }
        };
        if replace {
            best = Some((s, cand));
        }
    }
    best.map(|(_, c)| c)
}

/// Integer score: for the most common field count (>= 3 columns) this
/// delimiter produces, the total number of meaningful fields across those
/// lines. Garbage splits (empty fields, fields made of leftover delimiter
/// punctuation) contribute nothing, so wrong candidates score low.
fn score(lines: &[&str], delim: &str) -> u64 {
    let mut by_count: HashMap<usize, (u64, u64)> = HashMap::new(); // count -> (lines, meaningful)
    for line in lines {
        let fields = split_line(line, delim);
        if fields.len() < 3 {
            continue;
        }
        let meaningful = fields.iter().filter(|f| is_meaningful(f)).count() as u64;
        let e = by_count.entry(fields.len()).or_insert((0, 0));
        e.0 += 1;
        e.1 += meaningful;
    }
    by_count.values().map(|&(_, meaningful)| meaningful).max().unwrap_or(0)
}

fn is_meaningful(field: &str) -> bool {
    let t = field.trim();
    !t.is_empty() && !t.chars().all(|c| DELIM_CHARS.contains(&c))
}

/// Split one line on a (possibly multi-character) delimiter, honouring
/// standard double-quote quoting (`"a,b"` stays one field, `""` escapes).
pub fn split_line(line: &str, delim: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        if in_quotes {
            if let Some(r) = rest.strip_prefix("\"\"") {
                cur.push('"');
                i = line.len() - r.len();
            } else if rest.starts_with('"') {
                in_quotes = false;
                i += 1;
            } else {
                let ch = rest.chars().next().unwrap();
                cur.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if cur.is_empty() && rest.starts_with('"') {
            in_quotes = true;
            i += 1;
        } else if rest.starts_with(delim) {
            fields.push(std::mem::take(&mut cur));
            i += delim.len();
        } else {
            let ch = rest.chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
        }
    }
    fields.push(cur);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_single_char() {
        let lines = vec!["Date,Narration,Amount", "01/01/26,ATM,500.00", "02/01/26,SALARY,9000"];
        assert_eq!(detect(&lines).as_deref(), Some(","));
    }

    #[test]
    fn detects_multichar_over_constituents() {
        let lines = vec![
            "DATE~|~PARTICULARS~|~AMOUNT",
            "01-01-2026~|~UPI PAY~|~500",
            "02-01-2026~|~NEFT IN~|~1500",
        ];
        assert_eq!(detect(&lines).as_deref(), Some("~|~"));
    }

    #[test]
    fn detects_caret_pipe_caret() {
        let lines = vec!["A^|^B^|^C", "1^|^x^|^3", "4^|^y^|^6"];
        assert_eq!(detect(&lines).as_deref(), Some("^|^"));
    }

    #[test]
    fn split_honours_quotes() {
        assert_eq!(
            split_line(r#""ACME, LTD",500.00,"he said ""hi""""#, ","),
            vec!["ACME, LTD", "500.00", r#"he said "hi""#]
        );
    }

    #[test]
    fn split_multichar_with_empty_fields() {
        assert_eq!(split_line("a~|~~|~c", "~|~"), vec!["a", "", "c"]);
    }
}
