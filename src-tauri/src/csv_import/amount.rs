//! Amount cell parsing: "1,23,456.78", "₹ 500", "(500.00)", "500.00 Cr"
//! -> signed integer paise, plus any explicit Cr/Dr marker found in the
//! cell itself. No floats anywhere.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrDr {
    Cr,
    Dr,
}

pub fn parse(raw: &str) -> Option<(i64, Option<CrDr>)> {
    let lower = raw.trim().to_lowercase();
    let mut s = lower.trim_end_matches('.').trim();

    let mut marker = None;
    if let Some(rest) = s.strip_suffix("cr") {
        marker = Some(CrDr::Cr);
        s = rest.trim();
    } else if let Some(rest) = s.strip_suffix("dr") {
        marker = Some(CrDr::Dr);
        s = rest.trim();
    }

    for prefix in ["₹", "rs.", "rs", "inr"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }

    let mut negative = false;
    if let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        negative = true;
        s = inner.trim();
    }

    let cleaned: String = s.chars().filter(|c| !c.is_whitespace() && *c != ',').collect();
    let mut t = cleaned.as_str();
    if let Some(rest) = t.strip_prefix('-') {
        negative = true;
        t = rest;
    } else if let Some(rest) = t.strip_prefix('+') {
        t = rest;
    }
    if t.is_empty() {
        return None;
    }

    let (int_part, frac_part) = match t.split_once('.') {
        Some((i, f)) => (i, f),
        None => (t, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }

    let rupees: i64 = if int_part.is_empty() { 0 } else { int_part.parse().ok()? };
    let paise: i64 = match frac_part.len() {
        0 => 0,
        1 => frac_part.parse::<i64>().ok()? * 10,
        _ => frac_part[..2].parse().ok()?,
    };
    let mut value = rupees.checked_mul(100)?.checked_add(paise)?;
    if negative {
        value = -value;
    }
    Some((value, marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_indian_grouping() {
        assert_eq!(parse("500"), Some((50_000, None)));
        assert_eq!(parse("1,23,456.78"), Some((12_345_678, None)));
        assert_eq!(parse("1,500.5"), Some((150_050, None)));
    }

    #[test]
    fn signs_and_markers() {
        assert_eq!(parse("(500.00)"), Some((-50_000, None)));
        assert_eq!(parse("-1200"), Some((-120_000, None)));
        assert_eq!(parse("500.00 Cr"), Some((50_000, Some(CrDr::Cr))));
        assert_eq!(parse("118 DR."), Some((11_800, Some(CrDr::Dr))));
        assert_eq!(parse("₹ 99.99"), Some((9_999, None)));
    }

    #[test]
    fn rejects_non_amounts() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("UPI/AMAZON"), None);
        assert_eq!(parse("01-01-2026"), None);
        assert_eq!(parse("cr"), None);
    }
}
