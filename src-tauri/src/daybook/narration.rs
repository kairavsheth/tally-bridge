//! Bank narration understanding + narration templates (pure).
//!
//! * [`parse`] reads a statement's particulars the way an accountant does:
//!   the **channel** (UPI / NEFT / ACH / POS / ATM …), the **counterparty**
//!   (payee / payer, cleaned of references and channel furniture) and the
//!   **handles** that identify it outright (UPI VPA, IFSC bank code). These
//!   are the strongest features of the bank classifier (see
//!   `daybook::classify`). No per-bank templates: segments are split on the
//!   usual delimiters and furniture is recognised by shape.
//! * **Templates**: a narration the user accepted / typed is generalised by
//!   reverse-substituting the entry's own field values into `@field`
//!   segments ("Rent May 2026 – Mehta Properties" → `Rent @month –
//!   @counterparty`), so a learned narration can be rendered for the next
//!   similar entry. The segment shape is the Day Book's `NarrationSegment`
//!   (`MentionInput` / `bulk_apply_narration_template`).

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::learn::clean;
use crate::models::NarrationSegment;

/// What a narration says, by shape.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parsed {
    /// upi | neft | imps | rtgs | ach | cheque | atm | pos | si | interest |
    /// charges | reversal | transfer | cash | other
    pub channel: &'static str,
    /// Cleaned payee / payer name (title-cased), when one can be told apart.
    pub counterparty: Option<String>,
    /// UPI VPA (lowercase), e.g. `swiggy8@ybl`.
    pub vpa: Option<String>,
    /// IFSC bank code (first 4 letters of an IFSC), e.g. `HDFC`.
    pub ifsc_bank: Option<String>,
    /// The particulars' keywords that are neither channel furniture nor the
    /// counterparty (remarks such as "rent", "salary", "emi").
    pub rest: Vec<String>,
    /// A reversal / refund marker is present.
    pub reversal: bool,
}

/// Channel keywords: (token, channel). Matched against whole lowercase
/// tokens; the first channel found (in particulars order) wins, except that a
/// specific channel overrides the generic `transfer`.
const CHANNELS: &[(&str, &str)] = &[
    ("upi", "upi"),
    ("neft", "neft"),
    ("imps", "imps"),
    ("mmt", "imps"),
    ("rtgs", "rtgs"),
    ("ach", "ach"),
    ("nach", "ach"),
    ("ecs", "ach"),
    ("chq", "cheque"),
    ("cheque", "cheque"),
    ("clg", "cheque"),
    ("clearing", "cheque"),
    ("atm", "atm"),
    ("atw", "atm"),
    ("nwd", "atm"),
    ("wdl", "atm"),
    ("pos", "pos"),
    ("si", "si"),
    ("int", "interest"),
    ("interest", "interest"),
    ("chrg", "charges"),
    ("chrgs", "charges"),
    ("chgs", "charges"),
    ("charges", "charges"),
    ("charge", "charges"),
    ("fee", "charges"),
    ("fees", "charges"),
    ("amc", "charges"),
    ("tfr", "transfer"),
    ("trf", "transfer"),
    ("transfer", "transfer"),
    ("cash", "cash"),
    ("cdm", "cash"),
];

const REVERSAL: &[&str] = &["rev", "reversal", "reversed", "refund", "rtn", "returned", "chargeback"];

/// Words that are channel furniture, never a counterparty on their own.
const FURNITURE: &[&str] = &[
    "by", "to", "from", "cr", "dr", "credit", "debit", "payment", "paid", "p2a", "p2m", "p2p",
    "inward", "outward", "inb", "mob", "net", "netbanking", "ib", "mb", "bil", "billpay", "onl",
    "online", "txn", "trxn", "transaction", "ref", "rrn", "utr", "no", "self", "via", "a", "c", "ac",
    "d", "s", "the", "of", "for", "and", "on", "at", "in", "mps", "imp", "nft",
];

/// Read the particulars (see the module docs).
pub fn parse(particulars: &str) -> Parsed {
    let mut out = Parsed { channel: "other", ..Default::default() };
    let lower = particulars.to_lowercase();
    // Tokens in order, for the channel.
    let tokens: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).collect();
    for t in &tokens {
        if REVERSAL.contains(t) {
            out.reversal = true;
        }
        if let Some((_, ch)) = CHANNELS.iter().find(|(k, _)| k == t) {
            if out.channel == "other" || (out.channel == "transfer" && *ch != "transfer") {
                out.channel = ch;
            }
        }
    }
    if out.reversal && out.channel == "other" {
        out.channel = "reversal";
    }

    // Segments: split on the usual delimiters, keep spaces inside.
    let segments: Vec<&str> = particulars
        .split(['/', '-', ':', ',', '|', '~', '*', '(', ')'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for seg in &segments {
        for w in seg.split_whitespace() {
            if out.vpa.is_none() && is_vpa(w) {
                out.vpa = Some(w.to_lowercase());
            }
            if out.ifsc_bank.is_none() && is_ifsc(w) {
                out.ifsc_bank = Some(w[..4].to_uppercase());
            }
        }
    }
    // A VPA's '@' survives the split only inside one segment; also catch
    // `name@bank` split by '-' never happens ('-' is not legal in a VPA host).
    if out.vpa.is_none() {
        if let Some(w) = particulars.split(|c: char| c.is_whitespace() || c == '/').find(|w| is_vpa(w)) {
            out.vpa = Some(w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase());
        }
    }

    // Counterparty = the first segment that still has a real word once
    // furniture, references, handles and masked numbers are removed.
    let mut used: Vec<String> = Vec::new();
    for seg in &segments {
        let words: Vec<&str> = seg
            .split_whitespace()
            .filter(|w| {
                let l = w.to_lowercase();
                let alnum: String = l.chars().filter(|c| c.is_alphanumeric()).collect();
                !alnum.is_empty()
                    && !FURNITURE.contains(&alnum.as_str())
                    && !CHANNELS.iter().any(|(k, _)| *k == alnum)
                    && !REVERSAL.contains(&alnum.as_str())
                    && !is_vpa(w)
                    && !is_ifsc(w)
                    && !is_masked(&alnum)
                    && !is_reference(&alnum)
            })
            .collect();
        let letters: usize = words.iter().map(|w| w.chars().filter(|c| c.is_alphabetic()).count()).sum();
        if letters >= 3 && out.counterparty.is_none() {
            let name = title_case(&words.join(" "));
            used.extend(clean::keywords(&name));
            out.counterparty = Some(name);
        }
    }
    // Remarks: every other keyword.
    out.rest = clean::keywords(particulars)
        .into_iter()
        .filter(|k| {
            !used.contains(k)
                && !FURNITURE.contains(&k.as_str())
                && !CHANNELS.iter().any(|(c, _)| c == k)
                && !REVERSAL.contains(&k.as_str())
                && !is_masked(k)
                && !out.vpa.as_deref().is_some_and(|v| v.contains(k.as_str()))
                && !(k.len() == 11 && is_ifsc(k))
        })
        .collect();
    out
}

fn is_vpa(w: &str) -> bool {
    let w = w.trim_matches(|c: char| !c.is_alphanumeric());
    match w.split_once('@') {
        Some((user, host)) => {
            !user.is_empty()
                && host.len() >= 2
                && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
                && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
        }
        None => false,
    }
}

/// IFSC: 4 letters, a `0`, 6 alphanumerics.
fn is_ifsc(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 11
        && b[..4].iter().all(|c| c.is_ascii_alphabetic())
        && b[4] == b'0'
        && b[5..].iter().all(|c| c.is_ascii_alphanumeric())
}

/// A masked card / account number: digits and X/* only, with some digits.
fn is_masked(t: &str) -> bool {
    t.len() >= 6
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || c == 'x' || c == 'X' || c == '*')
}

/// A reference-like token (amounts, UTRs, order numbers): digit-heavy.
fn is_reference(t: &str) -> bool {
    let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
    digits == t.len() || (t.len() >= 6 && digits * 3 >= t.len())
}

fn title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// --- Templates --------------------------------------------------------------

/// The value fields an entry offers a template: statement / expense columns
/// (lowercased header → value, as `bulk_apply_narration_template` resolves
/// them) plus the derived ones. Keys are lowercase.
pub type Fields = BTreeMap<String, String>;

/// Derived fields that templates prefer when generalising (in priority
/// order). Raw columns are tried after these.
pub const DERIVED_FIELDS: &[&str] = &["counterparty", "payee", "comment", "category", "tags", "month", "fy", "channel"];

/// The identity of a narration template (stable across runs).
pub fn template_id(t: &[NarrationSegment]) -> String {
    if t.is_empty() {
        return STATEMENT_TEMPLATE.into();
    }
    // Literal text compares case-insensitively ("Rent" ≡ "rent").
    let json = serde_json::to_string(t).unwrap_or_default().to_lowercase();
    let digest = Sha256::digest(json.as_bytes());
    format!("t:{}", digest.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>())
}

/// "Keep the statement narration" (blank narration — push falls back to the
/// original particulars). Always a narration candidate.
pub const STATEMENT_TEMPLATE: &str = "stmt";

/// Human form of a template: literal text with `@field` placeholders (shown
/// in Classify Bank's "similar past decisions").
pub fn template_text(t: &[NarrationSegment]) -> String {
    if t.is_empty() {
        return "(statement narration)".into();
    }
    t.iter()
        .map(|s| match (&s.text, &s.field) {
            (Some(x), _) => x.clone(),
            (None, Some(f)) => format!("@{f}"),
            _ => String::new(),
        })
        .collect()
}

/// Render a template for an entry. `None` when a field it needs is missing
/// (the template doesn't fit this entry).
pub fn render(t: &[NarrationSegment], fields: &Fields) -> Option<String> {
    render_checked(t, fields, false).ok()
}

/// Render a template for an entry, naming the fields that are empty for it
/// (as the template spells them, without duplicates). With `blank_missing`
/// an empty field renders as nothing (runs of spaces it leaves collapse)
/// instead of failing.
pub fn render_checked(t: &[NarrationSegment], fields: &Fields, blank_missing: bool) -> Result<String, Vec<String>> {
    let mut out = String::new();
    let mut missing: Vec<String> = Vec::new();
    for s in t {
        match (&s.text, &s.field) {
            (Some(x), _) => out.push_str(x),
            (None, Some(f)) => match fields.get(&f.trim().to_lowercase()).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                Some(v) => out.push_str(v),
                None => {
                    if !missing.iter().any(|m| m.eq_ignore_ascii_case(f.trim())) {
                        missing.push(f.trim().to_string());
                    }
                }
            },
            _ => {}
        }
    }
    if !missing.is_empty() && !blank_missing {
        return Err(missing);
    }
    let text = if missing.is_empty() { out.trim().to_string() } else { out.split_whitespace().collect::<Vec<_>>().join(" ") };
    Ok(text)
}

/// Generalise a narration into a template by replacing the entry's own field
/// values with `@field` segments (case-insensitive, longest value first,
/// derived fields before raw columns, values of ≥ 3 characters only). A blank
/// narration is the statement template (`[]`).
pub fn derive(narration: &str, fields: &Fields) -> Vec<NarrationSegment> {
    let narration = narration.trim();
    if narration.is_empty() {
        return Vec::new();
    }
    // Candidate (field, value) pairs: derived first, then raw columns; within
    // a group the longer value first. Skip values that are pure numbers of
    // fewer than 4 digits (would match everywhere) and the original
    // particulars themselves (a template of "@narration" generalises nothing
    // but echoes the statement — keep it, it's legitimate, but after others).
    let mut cands: Vec<(usize, &str, &str)> = Vec::new();
    for (k, v) in fields {
        let v = v.trim();
        if v.chars().count() < 3 {
            continue;
        }
        if v.chars().all(|c| c.is_ascii_digit()) && v.len() < 4 {
            continue;
        }
        let rank = DERIVED_FIELDS.iter().position(|d| d == k).unwrap_or(DERIVED_FIELDS.len() + 1);
        cands.push((rank, k.as_str(), v));
    }
    cands.sort_by(|a, b| a.0.cmp(&b.0).then(b.2.len().cmp(&a.2.len())).then(a.1.cmp(b.1)));

    // Work on a list of pieces: Ok(text) still searchable, Err(field) placed.
    let mut pieces: Vec<std::result::Result<String, String>> = vec![Ok(narration.to_string())];
    for (_, field, value) in cands {
        let needle = value.to_lowercase();
        let mut next = Vec::with_capacity(pieces.len());
        for p in pieces {
            match p {
                Ok(text) => {
                    let mut rest = text.as_str();
                    loop {
                        let lower = rest.to_lowercase();
                        // Byte offsets of a lowercase copy match the original
                        // only for ASCII; fall back to no substitution
                        // otherwise.
                        if lower.len() != rest.len() {
                            next.push(Ok(rest.to_string()));
                            break;
                        }
                        match find_word(&lower, &needle) {
                            Some(i) => {
                                if i > 0 {
                                    next.push(Ok(rest[..i].to_string()));
                                }
                                next.push(Err(field.to_string()));
                                rest = &rest[i + needle.len()..];
                            }
                            None => {
                                if !rest.is_empty() {
                                    next.push(Ok(rest.to_string()));
                                }
                                break;
                            }
                        }
                    }
                }
                Err(f) => next.push(Err(f)),
            }
        }
        pieces = next;
    }
    pieces
        .into_iter()
        .map(|p| match p {
            Ok(t) => NarrationSegment { text: Some(t), field: None },
            Err(f) => NarrationSegment { text: None, field: Some(f) },
        })
        .collect()
}

/// Position of `needle` in `hay` at word boundaries (so "may" doesn't match
/// inside "maybe").
fn find_word(hay: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(off) = hay[from..].find(needle) {
        let i = from + off;
        let before = hay[..i].chars().next_back();
        let after = hay[i + needle.len()..].chars().next();
        let boundary = |c: Option<char>| c.map_or(true, |c| !c.is_alphanumeric());
        if boundary(before) && boundary(after) {
            return Some(i);
        }
        from = i + needle.len().max(1);
        if from >= hay.len() {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upi_formats() {
        let p = parse("UPI/412345678901/SWIGGY/swiggy8@ybl/HDFC Bank/Payment");
        assert_eq!(p.channel, "upi");
        assert_eq!(p.counterparty.as_deref(), Some("Swiggy"));
        assert_eq!(p.vpa.as_deref(), Some("swiggy8@ybl"));

        let p = parse("UPI-MEHTA PROPERTIES-MEHTAPROP@OKICICI-ICIC0001234-412345678901-RENT MAY");
        assert_eq!(p.channel, "upi");
        assert_eq!(p.counterparty.as_deref(), Some("Mehta Properties"));
        assert_eq!(p.vpa.as_deref(), Some("mehtaprop@okicici"));
        assert_eq!(p.ifsc_bank.as_deref(), Some("ICIC"));
        assert!(p.rest.contains(&"rent".to_string()), "{:?}", p.rest);

        let p = parse("UPI/DR/412345678901/ZOMATO/YESB/zomato@ybl/Payment");
        assert_eq!(p.counterparty.as_deref(), Some("Zomato"));
    }

    #[test]
    fn neft_ach_pos_atm() {
        let p = parse("NEFT CR-SBIN0001234-ACME TRADING CO-SALARY OCT");
        assert_eq!(p.channel, "neft");
        assert_eq!(p.counterparty.as_deref(), Some("Acme Trading Co"));
        assert_eq!(p.ifsc_bank.as_deref(), Some("SBIN"));

        let p = parse("ACH D- BAJAJ FINANCE LTD-12345678");
        assert_eq!(p.channel, "ach");
        assert_eq!(p.counterparty.as_deref(), Some("Bajaj Finance Ltd"));

        let p = parse("POS 4321XXXXXXXX1234 AMAZON PAY INDIA");
        assert_eq!(p.channel, "pos");
        assert_eq!(p.counterparty.as_deref(), Some("Amazon Pay India"));

        let p = parse("ATW-512345XXXXXX1234-S1ANMU12-MUMBAI");
        assert_eq!(p.channel, "atm");

        let p = parse("INT.PD:01-04-2026 TO 30-06-2026");
        assert_eq!(p.channel, "interest");

        let p = parse("REV-UPI/412345678901/SWIGGY");
        assert!(p.reversal);
        assert_eq!(p.channel, "upi");
    }

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn templates_generalise_and_render() {
        let f = fields(&[("counterparty", "Mehta Properties"), ("month", "May 2026"), ("amount", "12500.00")]);
        let t = derive("Rent May 2026 - Mehta Properties", &f);
        assert_eq!(template_text(&t), "Rent @month - @counterparty");

        let g = fields(&[("counterparty", "Shah Estates"), ("month", "June 2026")]);
        assert_eq!(render(&t, &g).as_deref(), Some("Rent June 2026 - Shah Estates"));
        // A field the entry lacks: the template doesn't fit.
        assert_eq!(render(&t, &fields(&[("month", "June 2026")])), None);
        // Same template → same id; blank → the statement template.
        assert_eq!(template_id(&t), template_id(&derive("rent may 2026 - mehta properties", &f)));
        assert_eq!(template_id(&derive("  ", &f)), STATEMENT_TEMPLATE);
    }

    #[test]
    fn templates_respect_word_boundaries() {
        let f = fields(&[("month", "May")]);
        // Too short to substitute (< 3 chars is skipped; "May" is 3 → only as a word).
        let t = derive("Maybe later, May", &f);
        assert_eq!(template_text(&t), "Maybe later, @month");
        let fixed = derive("Electricity bill", &fields(&[("counterparty", "Bses")]));
        assert_eq!(template_text(&fixed), "Electricity bill");
    }
}
