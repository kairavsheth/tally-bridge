//! Name agreement between a Tally stock item and the API's company name — the
//! second correlation check after the ISIN itself. Tally names are often
//! abbreviated ("Reliance Inds", "HDFC Bank Ltd.") so the score is an overlap
//! of significant words with prefix matching, not equality.

/// Words that carry no identity.
const STOP: &[&str] = &[
    "ltd", "limited", "the", "and", "co", "company", "corp", "corporation", "inc", "india", "indian",
    "of", "pvt", "private", "plc", "eq", "equity", "shares", "share", "nse", "bse", "fv", "rs", "re",
];

/// Significant lowercase words of a name.
pub fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| !w.is_empty() && !STOP.contains(&w.as_str()))
        .collect()
}

/// Two words agree when equal, or the shorter abbreviates the longer: its
/// stem (a trailing plural/abbreviation "s" dropped, ≥3 letters) is a prefix
/// of it — "inds" / "industries", "fin" / "finance".
fn word_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let stem = short.trim_end_matches('s');
    stem.len() >= 3 && long.starts_with(stem)
}

/// Overlap score in 0..=1: the Tally name's significant words found in the
/// API name, over the longer name's word count (so "Tata Motors" vs "Tata
/// Steel" is 0.5, not a match). A symbol equal to the Tally name scores 1.
pub fn score(tally_name: &str, api_name: &str, api_symbol: &str) -> f32 {
    let compact = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    if !api_symbol.is_empty() && compact(tally_name) == compact(api_symbol) {
        return 1.0;
    }
    let a = words(tally_name);
    let b = words(api_name);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let matched = a.iter().filter(|w| b.iter().any(|v| word_match(w, v))).count();
    matched as f32 / a.len().max(b.len()) as f32
}

/// The threshold above which a name pair needs no confirmation.
pub const AGREE: f32 = 0.6;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbreviated_tally_names_agree() {
        assert!(score("Reliance Inds", "Reliance Industries Limited", "RELIANCE") >= AGREE);
        assert!(score("HDFC Bank Ltd.", "HDFC Bank Limited", "HDFCBANK") >= AGREE);
        assert!(score("ITC", "ITC Limited", "ITC") >= AGREE);
        assert!(score("Larsen & Toubro", "Larsen & Toubro Limited", "LT") >= AGREE);
        assert!(score("GOLDBEES", "Nippon India ETF Gold BeES", "GOLDBEES") >= AGREE);
    }

    #[test]
    fn different_companies_disagree() {
        assert!(score("Tata Motors", "Tata Steel Limited", "TATASTEEL") < AGREE);
        assert!(score("Bajaj Finance", "Bajaj Auto Limited", "BAJAJ-AUTO") < AGREE);
        assert!(score("Infosys", "Wipro Limited", "WIPRO") < AGREE);
    }
}
