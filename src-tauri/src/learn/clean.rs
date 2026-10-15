//! Noise cleanup + keyword extraction — the first stage of the pipeline.
//!
//! Raw strings from documents (charge labels, security names, investor names,
//! later bank narrations / expense categories) carry noise that must not drive
//! a match: reference numbers, dates, amounts, punctuation, legal-entity
//! suffixes and filler words. `keywords` reduces a string to the distinct
//! tokens that can actually identify a ledger.

/// Words that never identify a ledger on their own.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "the", "of", "on", "in", "at", "to", "for", "by", "with", "from", "is",
    "ltd", "limited", "pvt", "private", "co", "company", "inc", "llp", "corp", "corporation",
    "rs", "inr", "no", "nos", "ac", "acct", "account", "amt", "amount", "total", "net", "per",
    "dr", "cr", "mr", "mrs", "ms", "shri", "smt",
];

/// Lowercase, split on anything non-alphanumeric, drop noise tokens and
/// stopwords, lightly stem, and de-duplicate (first occurrence order kept).
///
/// Noise tokens: pure numbers (amounts, dates, references), and long
/// digit-heavy alphanumerics (UTRs, order/contract numbers) — a short
/// alphanumeric code such as `nse` or `t2` survives.
pub fn keywords(text: &str) -> Vec<String> {
    tokenize(text, false)
}

/// Keywords of a **master's name** (ledger / company / stock item). Unlike
/// document text, a short number in a name is deliberate and distinctive — a
/// financial-year suffix ("… 2425") or an account tail ("HDFC Bank 1234") —
/// so numbers of up to 6 digits are kept.
pub fn name_keywords(name: &str) -> Vec<String> {
    tokenize(name, true)
}

fn tokenize(text: &str, keep_short_numbers: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        let tok = raw.to_lowercase();
        let short_number = keep_short_numbers
            && tok.len() <= 6
            && tok.chars().all(|c| c.is_ascii_digit());
        if (is_noise(&tok) && !short_number) || STOPWORDS.contains(&tok.as_str()) {
            continue;
        }
        let tok = stem(&tok);
        if !out.contains(&tok) {
            out.push(tok);
        }
    }
    out
}

/// Lowercased alphanumerics only — for exact identity comparisons that ignore
/// spacing/punctuation ("Gold ETF" == "GOLDETF").
pub fn compact(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

fn is_noise(tok: &str) -> bool {
    let digits = tok.chars().filter(|c| c.is_ascii_digit()).count();
    if digits == tok.len() {
        return true; // amounts, dates, reference numbers
    }
    // Reference-like codes: long, and at least a third digits.
    tok.len() >= 8 && digits * 3 >= tok.len()
}

/// Minimal plural folding so "charges"/"charge", "shares"/"share" meet.
fn stem(tok: &str) -> String {
    if tok.len() > 4 && tok.ends_with("ies") {
        return format!("{}y", &tok[..tok.len() - 3]);
    }
    if tok.len() > 4 && tok.ends_with('s') && !tok.ends_with("ss") {
        return tok[..tok.len() - 1].to_string();
    }
    tok.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_numbers_references_and_stopwords() {
        assert_eq!(
            keywords("Exchange Transaction Charges - NSE 1,234.56 on 12/10/2024"),
            vec!["exchange", "transaction", "charge", "nse"]
        );
        assert_eq!(keywords("UPI/412345678901/SWIGGY LTD"), vec!["upi", "swiggy"]);
        assert_eq!(keywords("Order 1100000012345678 T2"), vec!["order", "t2"]);
        assert_eq!(keywords("Shares shares SHARES"), vec!["share"]);
        assert!(keywords("  -- 123 / 456 ").is_empty());
    }

    #[test]
    fn master_names_keep_short_numbers() {
        assert_eq!(name_keywords("Navin Hasmukhlal Desai 2425"), vec!["navin", "hasmukhlal", "desai", "2425"]);
        assert_eq!(name_keywords("HDFC Bank 50100012345678"), vec!["hdfc", "bank"]);
    }

    #[test]
    fn compact_ignores_spacing_and_punctuation() {
        assert_eq!(compact("Gold ETF"), "goldetf");
        assert_eq!(compact("Desai - HUF"), "desaihuf");
    }
}
