//! Trade import: broker **contract notes** (the only source with a complete
//! charge breakdown).
//!
//! Parses trades (with their charges) out of the files brokers hand out:
//! - the Zerodha `<contract_note>` XML export (`zerodha_xml`),
//! - contract notes saved as workbooks, one sheet per trade date
//!   (`contract_sheet`),
//! - contract notes converted from PDF to Markdown by an external tool
//!   (docling) — the broker/format-agnostic `contract_md` parser, which keys
//!   off the two universal contract-note table archetypes rather than
//!   per-broker templates.
//!
//! The central concept is the **trade group**: trades whose charges are
//! aggregated and therefore cannot be stored apart — one contract note is one
//! group (net charges over all its trades). Each group later becomes one Tally
//! voucher.
//!
//! **Tabular transaction *reports*** (`report`) are accepted only for
//! **corporate actions** — they omit the charge breakdown regular trades need,
//! so a report carrying any normal buy/sell is rejected. Bonus-share receipts
//! render (zero-cost stock receipt); other corporate actions import as blocked
//! groups pending their voucher review; dividends are skipped.
//!
//! Pure parsing lives here — DB lookups (idempotency conflicts, ledger
//! matching) are wired in `commands::trades`.

pub mod charge_split;
pub mod charges;
pub mod contract_md;
mod contract_sheet;
pub mod convert;
pub mod holdings;
mod markdown;
pub mod matching;
pub mod pdf_text;
mod report;
mod sheet;
mod value;
mod zerodha_xml;

use std::path::Path;

use crate::error::{Error, Result};
use crate::models::{TradeCharge, TradeLine};
use chrono::NaiveDate;

pub use sheet::Sheet;

/// A parsed trade group before DB context (matching, conflicts) is applied.
#[derive(Debug, Clone)]
pub struct ParsedTradeGroup {
    pub investor: String,
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    /// contractNote | report
    pub source_kind: String,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
    /// Net receivable/(payable) as printed, signed paise.
    pub net_obligation: Option<i64>,
}

/// A parsed file: the broker it names (slug, "" when it doesn't) and its
/// trade groups.
#[derive(Debug, Clone, Default)]
pub struct ParsedTradeFile {
    pub broker: String,
    pub groups: Vec<ParsedTradeGroup>,
    pub skipped_dividends: usize,
    pub warnings: Vec<String>,
}

/// Parse one file by shape: `.xml` must be a `<contract_note>` export; `.md`
/// is a PDF converted to Markdown; workbooks/CSVs must carry a contract-note
/// banner. A workbook/CSV that is a plain transaction *report* is rejected —
/// reports omit charges, so they can't be imported (see the module docs).
pub fn parse_file(path: &Path, bytes: &[u8]) -> Result<ParsedTradeFile> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "xml" {
        let text = String::from_utf8_lossy(bytes);
        return zerodha_xml::parse(&text);
    }
    if ext == "md" {
        let text = String::from_utf8_lossy(bytes);
        if !contract_md::looks_like_contract_note(&text) {
            return Err(Error::InvalidInput(format!(
                "{}: not a contract note",
                path.display()
            )));
        }
        return contract_md::parse(&text);
    }
    let sheets = sheet::read_sheets(path, bytes)?;
    if sheets.is_empty() {
        return Err(Error::InvalidInput(format!(
            "{}: no readable sheets found",
            path.display()
        )));
    }
    if sheets.iter().any(contract_sheet::looks_like_contract_note) {
        contract_sheet::parse(&sheets)
    } else {
        // A tabular transaction report: accepted only for **corporate actions**
        // (bonus renders; other CAs import as blocked groups). A report that
        // carries any normal buy/sell is rejected — reports omit the charge
        // breakdown regular trades need, so those come from contract notes.
        report::parse(&sheets)
    }
}

/// Parse a contract-note PDF: convert it to Markdown with the user's
/// configured converter (`command` run with `args_template`, see
/// `convert::pdf_to_markdown`), then parse that — enriching the metadata with
/// the PDF's own text layer (docling preserves the tables; the text layer
/// keeps `Label : value` lines docling may scramble). Async because the
/// converter is an external process; runs before any DB lock is taken.
pub async fn parse_pdf(
    command: &str,
    args_template: &str,
    pdf_bytes: &[u8],
    tag: &str,
) -> Result<ParsedTradeFile> {
    let md = convert::pdf_to_markdown(command, args_template, pdf_bytes, tag).await?;
    if !contract_md::looks_like_contract_note(&md) {
        return Err(Error::InvalidInput(
            "the converted PDF is not a contract note (no \"contract note\" heading)".into(),
        ));
    }
    // Merge metadata: markdown first (authoritative for table-borne fields),
    // then fill any gaps from the PDF text layer.
    let mut meta = contract_md::extract_meta(&md);
    if let Ok(text) = pdf_text::extract_text(pdf_bytes) {
        meta.fill_from(pdf_text::meta_from_text_layer(&text));
    }
    contract_md::parse_with_meta(&md, meta)
}

/// Normalize a free-text broker name to a stable slug used in idempotency
/// keys ("Zerodha Broking Limited" and "zerodha" must collide).
pub fn broker_slug(name: &str) -> String {
    let lower = name.to_lowercase();
    for known in ["zerodha", "groww", "nj "] {
        if lower.contains(known) {
            return known.trim().to_string();
        }
    }
    if lower.trim() == "nj" {
        return "nj".into();
    }
    norm_key_part(&lower)
}

/// Idempotency key for one trade: broker|demat|share|date|investor, all
/// whitespace-collapsed lowercase. The share identity prefers the ISIN.
pub fn dedupe_key(
    broker: &str,
    demat: Option<&str>,
    investor: &str,
    isin: Option<&str>,
    symbol: &str,
    date: NaiveDate,
) -> String {
    let share = isin.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(symbol);
    format!(
        "{}|{}|{}|{}|{}",
        norm_key_part(broker),
        norm_key_part(demat.unwrap_or("")),
        norm_key_part(share),
        date,
        norm_key_part(investor),
    )
}

fn norm_key_part(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Whether a trade line is a **bonus-share receipt** — the one corporate
/// action the app renders (as a zero-cost stock receipt with a self-cancelling
/// 1-paise balancing entry). Other corporate actions are imported but blocked
/// from rendering (pending review).
pub fn is_bonus_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "corporateAction"
        && corporate_action.map(|c| c.trim().eq_ignore_ascii_case("bonus")).unwrap_or(false)
}

/// Whether a line is a de-merge corporate action (label varies: "DE-MERGE",
/// "Demerger", …). Mirrors the renderer's `is_demerger_kind`.
pub fn is_demerger_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "corporateAction" && ca_norm(corporate_action).starts_with("demerg")
}

/// Whether a line is a stock split / consolidation. Mirrors the renderer's
/// `is_split_kind`.
pub fn is_split_line(action: &str, corporate_action: Option<&str>) -> bool {
    if action != "corporateAction" {
        return false;
    }
    let n = ca_norm(corporate_action);
    n.starts_with("split") || n.starts_with("consolidat") || n.starts_with("subdiv")
}

/// Whether a line is a rights issue. Mirrors the renderer's
/// `is_right_issue_kind`.
pub fn is_right_issue_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "corporateAction" && ca_norm(corporate_action).starts_with("right")
}

/// A corporate-action label reduced to lowercase alphanumerics for prefix tests.
fn ca_norm(ca: Option<&str>) -> String {
    ca.map(|k| k.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase())
        .unwrap_or_default()
}

/// Default deductibility of a charge kind: everything is deductible from
/// capital gains except STT (which is never allowed as a deduction).
pub fn charge_deductible_default(kind: &str) -> bool {
    kind != "stt"
}

/// Default split method for a charge across a group's scrips: brokerage splits
/// **evenly** per scrip, every other charge **proportionally** by trade value.
pub fn charge_split_default(kind: &str) -> &'static str {
    if kind == "brokerage" {
        "evenly"
    } else {
        "proportional"
    }
}

/// Fill each line's `dedupe_key` for a group under the given broker slug.
pub fn assign_dedupe_keys(broker: &str, group: &mut ParsedTradeGroup) {
    for t in &mut group.trades {
        t.dedupe_key = dedupe_key(
            broker,
            group.demat.as_deref(),
            &group.investor,
            t.isin.as_deref(),
            &t.symbol,
            group.trade_date,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_slug_normalizes_known_names() {
        assert_eq!(broker_slug("Zerodha Broking Limited"), "zerodha");
        assert_eq!(broker_slug("NJ India Invest Pvt Ltd"), "nj");
        assert_eq!(broker_slug("nj"), "nj");
        assert_eq!(broker_slug("Groww Invest Tech"), "groww");
        assert_eq!(broker_slug("  Sharekhan  Ltd "), "sharekhan ltd");
    }

    /// Smoke-parse real broker files when TRADE_SAMPLE_DIR points at a
    /// directory of them (skipped otherwise — samples carry personal data
    /// and are not committed).
    #[test]
    fn parse_real_samples_when_available() {
        let Ok(dir) = std::env::var("TRADE_SAMPLE_DIR") else { return };
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            // PDFs need an external converter to reach markdown, but the text
            // layer (the metadata half of the pipeline) can be checked here.
            if ext == "pdf" {
                let bytes = std::fs::read(&path).unwrap();
                match pdf_text::extract_text(&bytes) {
                    Ok(text) => {
                        let meta = pdf_text::meta_from_text_layer(&text);
                        println!(
                            "{} [pdf text layer]: broker={} investor={:?} demat={:?} contract={:?} date={:?}",
                            path.file_name().unwrap().to_string_lossy(),
                            meta.broker, meta.investor, meta.demat, meta.contract_no, meta.trade_date,
                        );
                    }
                    Err(e) => println!("{}: no text layer ({e})", path.display()),
                }
                continue;
            }
            if !["xls", "xlsx", "xml", "csv", "md"].contains(&ext.as_str()) {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let parsed = match parse_file(&path, &bytes) {
                Ok(p) => p,
                // Transaction reports are parked and now rejected — that's expected.
                Err(e) if e.to_string().contains("contract note") => {
                    println!("{}: parked/rejected ({e})", path.file_name().unwrap().to_string_lossy());
                    continue;
                }
                Err(e) => panic!("{}: {e}", path.display()),
            };
            let trades: usize = parsed.groups.iter().map(|g| g.trades.len()).sum();
            println!(
                "{}: broker={} groups={} trades={} dividends_skipped={} warnings={:?}",
                path.file_name().unwrap().to_string_lossy(),
                parsed.broker,
                parsed.groups.len(),
                trades,
                parsed.skipped_dividends,
                parsed.warnings,
            );
            for g in parsed.groups.iter().take(3) {
                println!(
                    "  {} {} {:?} {} trades, {} charges, net {:?}",
                    g.trade_date, g.investor, g.contract_no, g.trades.len(),
                    g.charges.len(), g.net_obligation
                );
                for t in &g.trades {
                    println!(
                        "    {} {} {:?} qty {} rate {} amt {}",
                        t.action, t.symbol, t.corporate_action, t.quantity, t.rate, t.amount
                    );
                }
            }
        }
    }

    /// End-to-end PDF path (convert → markdown → parse + text-layer meta),
    /// exercised when TRADE_CONVERTER names "command [args...]" that emits
    /// contract-note markdown for the PDF it's given (skipped otherwise).
    #[test]
    fn parse_pdf_end_to_end_when_available() {
        let (Ok(dir), Ok(conv)) =
            (std::env::var("TRADE_SAMPLE_DIR"), std::env::var("TRADE_CONVERTER"))
        else {
            return;
        };
        let mut it = conv.trim().splitn(2, char::is_whitespace);
        let command = it.next().unwrap_or_default().to_string();
        let args = it.next().unwrap_or_default().to_string();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() != Some("pdf")
            {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let tag = path.file_stem().unwrap().to_string_lossy();
            let parsed = rt
                .block_on(parse_pdf(&command, &args, &bytes, &tag))
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let g = &parsed.groups[0];
            println!(
                "{} [pdf e2e]: broker={} investor={:?} contract={:?} {} trades, {} charges, net {:?}, warnings={:?}",
                path.file_name().unwrap().to_string_lossy(),
                parsed.broker, g.investor, g.contract_no, g.trades.len(), g.charges.len(),
                g.net_obligation, parsed.warnings,
            );
        }
    }

    #[test]
    fn dedupe_key_prefers_isin_and_normalizes() {
        let d = NaiveDate::from_ymd_opt(2024, 10, 16).unwrap();
        let a = dedupe_key("zerodha", Some("GX6889"), "NAVIN  DESAI", Some("INE040A01034"), "HDFCBANK", d);
        let b = dedupe_key("Zerodha", Some("gx6889"), "navin desai", Some("INE040A01034"), "HDFC", d);
        assert_eq!(a, b);
        assert_eq!(a, "zerodha|gx6889|ine040a01034|2024-10-16|navin desai");

        let c = dedupe_key("nj", None, "X", None, "ITC", d);
        assert_eq!(c, "nj||itc|2024-10-16|x");
    }
}
