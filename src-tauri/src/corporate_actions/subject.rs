//! Reading an API corporate-action record: the kind (the API only types
//! bonus / split / rights / buyback / dividend / other, so demergers and
//! mergers hide in "other" and are told apart by the subject text) and the
//! **suggested** inputs (ratio, price) from the subject and the record's
//! ratio fields. Suggestions only — the user confirms every input.

use super::CaActionInputs;

/// The app's kind for an API record, or `None` for one that is skipped
/// entirely (dividends — they don't change the holding).
pub fn kind_of(action_type: &str, subject: &str) -> Option<&'static str> {
    let t = action_type.trim().to_ascii_lowercase();
    let s = subject.to_ascii_lowercase();
    let has = |w: &str| s.contains(w);
    match t.as_str() {
        "dividend" => None,
        "bonus" => Some("bonus"),
        "split" => Some("split"),
        "rights" => Some("rights"),
        "buyback" => Some("buyback"),
        _ => Some(if has("demerg") || has("de-merg") || has("de merg") {
            "demerger"
        } else if has("amalgamat") || has("merger") {
            "merger"
        } else if has("split") || has("sub-division") || has("subdivision") || has("consolidat") {
            "split"
        } else if has("bonus") {
            "bonus"
        } else if has("right") {
            "rights"
        } else if has("buy back") || has("buyback") || has("buy-back") {
            "buyback"
        } else {
            "other"
        }),
    }
}

/// An "other" action that never changes a holding (meetings, interest,
/// distributions …): stored but auto-ignored, reversibly.
pub fn is_informational(subject: &str) -> bool {
    let s = subject.to_ascii_lowercase();
    ["general meeting", "agm", "egm", "interest", "dividend", "distribution", "postal ballot", "book closure"]
        .iter()
        .any(|w| s.contains(w))
}

/// Integers out of `a:b` / `a : b` / `a for b` in the text, first match.
fn ratio_in(s: &str) -> Option<(i64, i64)> {
    let b = s.as_bytes();
    let num_at = |mut i: usize| -> Option<(i64, usize, usize)> {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        (i > start).then(|| (s[start..i].parse().ok(), start, i)).and_then(|(n, a, z)| n.map(|n| (n, a, z)))
    };
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_digit()) {
            let (a, _, end) = num_at(i)?;
            let rest = &s[end..];
            let trimmed = rest.trim_start();
            let skip = rest.len() - trimmed.len();
            let sep = if trimmed.starts_with(':') {
                Some(1)
            } else if trimmed.to_ascii_lowercase().starts_with("for ") {
                Some(4)
            } else {
                None
            };
            if let Some(n) = sep {
                let after = &trimmed[n..];
                let lead = after.len() - after.trim_start().len();
                let j = end + skip + n + lead;
                if let Some((bv, _, _)) = num_at(j) {
                    if a > 0 && bv > 0 {
                        return Some((a, bv));
                    }
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

/// Rupee amounts in the text ("Rs 140", "Rs.1,257/-", "₹ 4150.50", "@ 25").
fn rupee_amounts(s: &str) -> Vec<f64> {
    let lower = s.to_ascii_lowercase();
    let mut out = Vec::new();
    for marker in ["rs.", "rs", "₹", "inr", "@"] {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(marker) {
            let at = from + pos + marker.len();
            from = at;
            // "rs" must not be inside a word ("shares").
            if marker.starts_with("rs") && from > marker.len() {
                let before = lower.as_bytes()[at - marker.len() - 1];
                if before.is_ascii_alphabetic() {
                    continue;
                }
            }
            let tail = lower[at..].trim_start_matches([' ', '.', ':']);
            let num: String = tail.chars().take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.').collect();
            let num = num.replace(',', "");
            let num = num.trim_end_matches('.');
            if let Ok(v) = num.parse::<f64>() {
                if v > 0.0 {
                    out.push(v);
                }
            }
        }
    }
    out
}

/// "From Rs 10/- … To Rs 2/-" face values in a split subject: (from, to).
fn face_values(s: &str) -> Option<(f64, f64)> {
    let lower = s.to_ascii_lowercase();
    let f = lower.find("from")?;
    let t = lower[f..].find(" to ").map(|p| p + f)?;
    let a = rupee_amounts(&lower[f..t]).into_iter().next().or_else(|| first_number(&lower[f + 4..t]))?;
    let b = rupee_amounts(&lower[t..]).into_iter().next().or_else(|| first_number(&lower[t + 4..]))?;
    Some((a, b))
}

fn first_number(s: &str) -> Option<f64> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let num: String = s[start..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    num.trim_end_matches('.').parse().ok()
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.abs()
    } else {
        gcd(b, a % b)
    }
}

/// A ratio of two positive decimals as the smallest whole-number pair.
fn int_ratio(a: f64, b: f64) -> Option<(i64, i64)> {
    if !(a > 0.0 && b > 0.0) {
        return None;
    }
    // Up to 2 decimal places (face values like 2.5).
    let (x, y) = ((a * 100.0).round() as i64, (b * 100.0).round() as i64);
    let g = gcd(x, y).max(1);
    Some((x / g, y / g))
}

/// Rupees → 1e-4 rupees (the trade rate unit).
fn rate_units(v: f64) -> i64 {
    (v * 10_000.0).round() as i64
}

/// Suggested inputs for an action, from its subject and the API's ratio /
/// face-value fields. Bonus/rights/demerger/merger ratios read "a new for b
/// held" from the subject's `a:b`; a split's quantity ratio is the inverse of
/// its face values (₹10 → ₹2 = 1 old : 5 new).
pub fn suggest(
    kind: &str,
    subject: &str,
    ratio_from: Option<f64>,
    ratio_to: Option<f64>,
    face_value: Option<f64>,
) -> CaActionInputs {
    let mut out = CaActionInputs::default();
    let api_ratio = match (ratio_from, ratio_to) {
        (Some(a), Some(b)) => int_ratio(a, b),
        _ => None,
    };
    match kind {
        "bonus" | "rights" | "demerger" | "merger" => {
            if let Some((a, b)) = ratio_in(subject).or(api_ratio) {
                out.ratio_new = Some(a);
                out.ratio_old = Some(b);
            }
        }
        "split" => {
            // Face values from the subject, else the API ratio as from→to FV.
            if let Some((old_fv, new_fv)) = face_values(subject).or(match (ratio_from, ratio_to) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            }) {
                // Quantity scales by old FV / new FV.
                if let Some((n, o)) = int_ratio(old_fv, new_fv) {
                    out.ratio_new = Some(n);
                    out.ratio_old = Some(o);
                }
            }
        }
        _ => {}
    }
    match kind {
        "rights" => {
            let lower = subject.to_ascii_lowercase();
            let amounts = rupee_amounts(subject);
            // "@ Premium Rs 140" — the price is face value + premium.
            if lower.contains("premium") {
                if let (Some(p), Some(fv)) = (amounts.iter().copied().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v)))), face_value) {
                    out.rate = Some(rate_units(p + fv));
                }
            } else if let Some(p) = amounts.iter().copied().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v)))) {
                out.rate = Some(rate_units(p));
            }
        }
        "buyback" => {
            if let Some(p) = rupee_amounts(subject).into_iter().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v)))) {
                out.rate = Some(rate_units(p));
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_type_and_subject() {
        assert_eq!(kind_of("dividend", "Interim Dividend - Rs 5 Per Share"), None);
        assert_eq!(kind_of("bonus", "Bonus 1:1"), Some("bonus"));
        assert_eq!(kind_of("other", "Demerger"), Some("demerger"));
        assert_eq!(kind_of("other", "Scheme of Amalgamation"), Some("merger"));
        assert_eq!(kind_of("other", "Consolidation of shares"), Some("split"));
        assert_eq!(kind_of("other", "Annual General Meeting"), Some("other"));
        assert!(is_informational("Annual General Meeting"));
        assert!(!is_informational("Demerger"));
    }

    #[test]
    fn ratios_read_new_for_held() {
        let s = suggest("bonus", "Bonus 1:2", None, None, None);
        assert_eq!((s.ratio_new, s.ratio_old), (Some(1), Some(2)));
        let s = suggest("rights", "Rights 3 : 17 @ Premium Rs 1247/-", None, None, Some(10.0));
        assert_eq!((s.ratio_new, s.ratio_old, s.rate), (Some(3), Some(17), Some(12_570_000)));
        let s = suggest("rights", "Rights 1:10 @ Rs 120", None, None, Some(1.0));
        assert_eq!(s.rate, Some(1_200_000));
        // No ratio in the subject → the API's fields.
        let s = suggest("demerger", "Demerger", Some(1.0), Some(1.0), None);
        assert_eq!((s.ratio_new, s.ratio_old), (Some(1), Some(1)));
    }

    #[test]
    fn split_ratio_inverts_face_values() {
        let s = suggest(
            "split",
            "Face Value Split (Sub-Division) - From Rs 10/- Per Share To Rs 2/- Per Share",
            None,
            None,
            None,
        );
        assert_eq!((s.ratio_new, s.ratio_old), (Some(5), Some(1)));
        // Consolidation ₹1 → ₹10: 10 old become 1 new.
        let s = suggest("split", "Consolidation From Re 1/- To Rs 10/-", None, None, None);
        assert_eq!((s.ratio_new, s.ratio_old), (Some(1), Some(10)));
        // API ratio as FV from → to.
        let s = suggest("split", "Stock Split", Some(10.0), Some(1.0), None);
        assert_eq!((s.ratio_new, s.ratio_old), (Some(10), Some(1)));
    }

    #[test]
    fn buyback_price() {
        let s = suggest("buyback", "Buy Back of Shares @ Rs.4,150/-", None, None, None);
        assert_eq!(s.rate, Some(41_500_000));
        assert_eq!(suggest("buyback", "Buyback", None, None, None).rate, None);
    }
}
