//! Recover client/contract metadata from a contract-note PDF's **text
//! layer** (via `pdf-extract`, pure Rust). This complements the docling
//! Markdown conversion: docling preserves the tables (trades + charges) but
//! can scramble loose label/value lines, whereas the raw text layer keeps
//! `Label : value` pairs on one line — so the two sources together resolve
//! metadata that either alone would miss. The trades and charges themselves
//! always come from the Markdown tables, never from here.

use crate::error::{Error, Result};
use crate::trades::contract_md::MdMeta;
use crate::trades::value;

/// Extract the plain text layer of a PDF. Errors if the PDF has no text
/// (e.g. a scanned image — out of scope, no OCR) or is encrypted.
pub fn extract_text(pdf_bytes: &[u8]) -> Result<String> {
    let text = pdf_extract::extract_text_from_mem(pdf_bytes)
        .map_err(|e| Error::InvalidInput(format!("could not read PDF text: {e}")))?;
    if text.trim().is_empty() {
        return Err(Error::InvalidInput(
            "the PDF has no extractable text (a scanned image is not supported)".into(),
        ));
    }
    Ok(text)
}

/// Metadata resolvable from the text layer. Every field is best-effort and
/// only set when a `Label : value` (or glued `valueLabel :`) line yields a
/// shape-valid value — never guessed.
pub fn meta_from_text_layer(text: &str) -> MdMeta {
    let lower = text.to_lowercase();
    let broker = if lower.contains("groww") {
        crate::trades::broker_slug("groww")
    } else if lower.contains("nj india") {
        crate::trades::broker_slug("nj india")
    } else if lower.contains("zerodha") {
        crate::trades::broker_slug("zerodha")
    } else {
        String::new()
    };

    let mut meta = MdMeta { broker, ..Default::default() };
    for line in text.lines() {
        // Only colon-bearing lines carry a label; split on the first ':'.
        let Some((before, after)) = line.split_once(':') else { continue };
        let before_l = before.to_lowercase();
        let after = after.trim();

        for (label, field) in LABELS {
            if !before_l.trim_end().ends_with(label) {
                continue;
            }
            // Value is after the colon, or — when glued in front of the label
            // ("328252CONTRACT NOTE NO :") — the text preceding the label.
            let glued = before[..before.len() - trailing_label_len(before, label)].trim();
            let value = if !after.is_empty() { after } else { glued };
            apply(&mut meta, *field, value);
        }
    }
    meta
}

#[derive(Clone, Copy)]
enum Field {
    Investor,
    Demat,
    ContractNo,
    TradeDate,
}

/// Label suffixes (lowercased) the `before-colon` text must end with, longest
/// first so "name of the client" is preferred over "name".
const LABELS: &[(&str, Field)] = &[
    ("name of the client", Field::Investor),
    ("ucc & client code", Field::Demat),
    ("unique client code", Field::Demat),
    ("client code", Field::Demat),
    ("contract note no", Field::ContractNo),
    ("trade date", Field::TradeDate),
];

/// Byte length of the label as it appears at the end of `before` (labels are
/// ASCII here, so the char length equals the byte length).
fn trailing_label_len(before: &str, label: &str) -> usize {
    let trimmed_end = before.trim_end();
    let removed = before.len() - trimmed_end.len();
    label.len() + removed
}

fn apply(meta: &mut MdMeta, field: Field, value: &str) {
    let v = value.trim();
    if v.is_empty() {
        return;
    }
    match field {
        Field::Investor if meta.investor.is_none() && is_name(v) => {
            meta.investor = Some(v.to_string());
        }
        Field::Demat if meta.demat.is_none() && is_client_code(v) => {
            meta.demat = Some(v.to_string());
        }
        Field::ContractNo if meta.contract_no.is_none() && is_contract_no(v) => {
            meta.contract_no = Some(v.to_string());
        }
        Field::TradeDate if meta.trade_date.is_none() => {
            meta.trade_date = value::parse_date(v);
        }
        _ => {}
    }
}

fn is_name(v: &str) -> bool {
    v.len() <= 60
        && v.split_whitespace().count() >= 2
        && v.chars().any(|c| c.is_alphabetic())
        && v.chars().all(|c| c.is_alphabetic() || " .-&/".contains(c))
}

fn is_client_code(v: &str) -> bool {
    (5..=12).contains(&v.len()) && v.chars().all(|c| c.is_ascii_digit())
}

fn is_contract_no(v: &str) -> bool {
    (4..=30).contains(&v.len())
        && !v.contains(char::is_whitespace)
        && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '-')
        && v.chars().filter(char::is_ascii_digit).count() >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nj_style_label_value_and_glued_forms() {
        // NJ's raw text layer: value after the colon, and glued in front.
        let text = "\
NJ INDIA INVEST PRIVATE LIMITED
328252CONTRACT NOTE NO :
Name of the Client : NAVIN HASMUKHLAL DESAI
UCC & Client Code :
Trade Date : 25/08/2025
PAN of Client : AA1234B";
        let meta = meta_from_text_layer(text);
        assert_eq!(meta.broker, "nj");
        assert_eq!(meta.investor.as_deref(), Some("NAVIN HASMUKHLAL DESAI"));
        assert_eq!(meta.contract_no.as_deref(), Some("328252"));
        assert_eq!(meta.trade_date.map(|d| d.to_string()).as_deref(), Some("2025-08-25"));
        // UCC has no value on its line → left None (recovered by neither source).
        assert_eq!(meta.demat, None);
    }

    #[test]
    fn ignores_non_label_and_bad_shapes() {
        let text = "Some Heading : Value\nMobile No. : 99999\nTrade Date : not-a-date";
        let meta = meta_from_text_layer(text);
        assert_eq!(meta.investor, None);
        assert_eq!(meta.contract_no, None);
        assert_eq!(meta.trade_date, None);
    }
}
