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
//! **Only contract notes are imported** — in any of the formats above, plus
//! CSV and Markdown. Transaction *reports* (and with them corporate actions,
//! IPO allotments and off-market transfers) are **parked**: a file that isn't
//! a contract note is rejected, and a contract-note line that isn't a plain
//! buy/sell is a reconciliation issue. Off-market trades and gifts are
//! entered by hand instead (`db::offmarket`).
//!
//! Every parse is checked by `reconcile` (figures + completeness); a file
//! with issues is handed to the Claude Code fallback (`ai_fix`) for a
//! corrected extraction, which is then re-reconciled.
//!
//! Pure parsing lives here — DB lookups (duplicates) are wired in
//! `commands::trades`.

pub mod charge_split;
pub mod charges;
pub mod classify;
pub mod contract_md;
mod contract_sheet;
pub mod convert;
pub mod holding_period;
pub mod holding_match;
pub mod holding_report;
pub mod holdings;
mod markdown;
pub mod matching;
pub mod pdf_text;
pub mod reconcile;
pub mod ai_fix;
pub mod sheet;
pub mod tool_check;
mod value;
mod zerodha_xml;

use std::path::Path;

use crate::error::{Error, Result};
use crate::models::{TradeCharge, TradeLine};
use chrono::NaiveDate;

pub use sheet::Sheet;

/// One parsed contract note (a trade group) before it is saved.
#[derive(Debug, Clone)]
pub struct ParsedTradeGroup {
    pub investor: String,
    pub demat: Option<String>,
    pub trade_date: NaiveDate,
    pub contract_no: Option<String>,
    pub trades: Vec<TradeLine>,
    pub charges: Vec<TradeCharge>,
    /// Net receivable/(payable) as printed, signed paise.
    pub net_obligation: Option<i64>,
    /// Pay-in/pay-out obligation (net trade value before levies, sells −
    /// buys) as printed, signed paise — kept for reconciliation only.
    pub obligation: Option<i64>,
}

/// A parsed file: the broker it names (slug, "" when it doesn't) and its
/// trade groups.
#[derive(Debug, Clone, Default)]
pub struct ParsedTradeFile {
    pub broker: String,
    pub groups: Vec<ParsedTradeGroup>,
    pub warnings: Vec<String>,
}

/// File extensions accepted as contract notes.
pub const CONTRACT_NOTE_EXTENSIONS: &[&str] = &["pdf", "xml", "xlsx", "xls", "csv", "md"];

/// Parse one non-PDF contract note by shape: `.xml` must be a
/// `<contract_note>` export; `.md` is a contract note already converted to
/// Markdown; workbooks/CSVs must carry a contract-note banner. Anything else
/// (notably a transaction *report*) is rejected — reports omit charges, and
/// the corporate actions they carry are parked.
pub fn parse_file(path: &Path, bytes: &[u8]) -> Result<ParsedTradeFile> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "xml" => zerodha_xml::parse(&String::from_utf8_lossy(bytes)),
        "md" => {
            let text = String::from_utf8_lossy(bytes);
            if !contract_md::looks_like_contract_note(&text) {
                return Err(Error::InvalidInput("not a contract note (no \"contract note\" heading)".into()));
            }
            contract_md::parse(&text)
        }
        "xlsx" | "xls" | "csv" => {
            let sheets = sheet::read_sheets(path, bytes)?;
            if sheets.is_empty() {
                return Err(Error::InvalidInput("no readable sheets found".into()));
            }
            if !sheets.iter().any(contract_sheet::looks_like_contract_note) {
                return Err(Error::InvalidInput(
                    "not a contract note (no \"CONTRACT NOTE\" banner) — transaction reports \
                     are not imported"
                        .into(),
                ));
            }
            contract_sheet::parse(&sheets)
        }
        other => Err(Error::InvalidInput(format!(
            "unsupported file type '.{other}' — contract notes are imported from {}",
            CONTRACT_NOTE_EXTENSIONS.join(", ")
        ))),
    }
}

/// The workbook/CSV grid as plain tab-separated text, one block per sheet —
/// a readable rendering of a spreadsheet for the Claude Code fallback (which
/// can't open `.xlsx` itself).
pub fn sheets_as_text(path: &Path, bytes: &[u8]) -> Option<String> {
    let sheets = sheet::read_sheets(path, bytes).ok()?;
    let mut out = String::new();
    for s in &sheets {
        out.push_str(&format!("=== sheet: {} ===\n", s.name));
        for row in &s.rows {
            out.push_str(&row.join("\t"));
            out.push('\n');
        }
        out.push('\n');
    }
    Some(out)
}

/// Intermediate artifacts of the PDF pipeline, kept so the Claude Code
/// fallback can see what the deterministic parse saw.
#[derive(Debug, Default, Clone)]
pub struct PdfArtifacts {
    /// The converter's Markdown (None when conversion failed).
    pub markdown: Option<String>,
    /// The PDF's own text layer (None when it has none).
    pub text_layer: Option<String>,
}

/// Parse a contract-note PDF: convert it to Markdown with the user's
/// configured converter (`command` run with `args_template`, see
/// `convert::pdf_to_markdown`), then parse that — enriching the metadata with
/// the PDF's own text layer (docling preserves the tables; the text layer
/// keeps `Label : value` lines docling may scramble). Async because the
/// converter is an external process; runs before any DB lock is taken.
/// The artifacts come back even when the parse fails.
pub async fn parse_pdf(
    command: &str,
    args_template: &str,
    pdf_bytes: &[u8],
    tag: &str,
) -> (Result<ParsedTradeFile>, PdfArtifacts) {
    let mut art = PdfArtifacts {
        markdown: None,
        text_layer: pdf_text::extract_text(pdf_bytes).ok().filter(|t| !t.trim().is_empty()),
    };
    let md = match convert::pdf_to_markdown(command, args_template, pdf_bytes, tag).await {
        Ok(md) => md,
        Err(e) => return (Err(e), art),
    };
    art.markdown = Some(md.clone());
    if !contract_md::looks_like_contract_note(&md) {
        return (
            Err(Error::InvalidInput(
                "the converted PDF is not a contract note (no \"contract note\" heading)".into(),
            )),
            art,
        );
    }
    // Merge metadata: markdown first (authoritative for table-borne fields),
    // then fill any gaps from the PDF text layer.
    let mut meta = contract_md::extract_meta(&md);
    if let Some(text) = &art.text_layer {
        meta.fill_from(pdf_text::meta_from_text_layer(text));
    }
    (contract_md::parse_with_meta(&md, meta), art)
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

/// Whether a line is an **IPO allotment** (entered on Corporate Actions →
/// IPO allotments). It books like a rights issue — an inventory receipt at the
/// allotment rate against the paid-from ledger — into a "{date} IPO" batch.
pub fn is_ipo_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "corporateAction" && ca_norm(corporate_action) == "ipo"
}

/// Whether a line is a receipt at a price — a rights issue or an IPO
/// allotment (FIFO, the Stock Summary and entitlements treat both like a buy).
pub fn is_priced_receipt_line(action: &str, corporate_action: Option<&str>) -> bool {
    is_right_issue_line(action, corporate_action) || is_ipo_line(action, corporate_action)
}

/// Whether a line is a **gift received** (Corporate Actions → Off-market &
/// gifts): one line per donor lot, its `trade_ref` the donor's batch name
/// (`"{YYYYMMDD} Pur"`, `"… Bonus"`), `amount` the lot's cost. Received at the
/// donor's cost into a `"{donor batch} {YYYYMMDD} Gift"` batch
/// ([`gift_batch_name`]) — the donor's acquisition date leads the name, so
/// the holding period and FIFO place carry over.
pub fn is_gift_in_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "corporateAction" && ca_norm(corporate_action) == "gift"
}

/// Whether a line is a **gift given** — a `sell` line labelled GIFT (FIFO
/// draws the shares out at cost); it books against the gift ledger, with no
/// sale and no capital gain.
pub fn is_gift_out_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "sell" && ca_norm(corporate_action) == "gift"
}

/// The batch a gifted lot is received into: the donor's batch name, then the
/// gift date — `"20240904 Pur 20251021 Gift"` (the shape of the user's own
/// gift vouchers). **Must stay in lockstep with the FIFO replay and the
/// gift renderer.**
pub fn gift_batch_name(donor_batch: Option<&str>, date: NaiveDate) -> String {
    match donor_batch.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => format!("{b} {} Gift", date.format("%Y%m%d")),
        None => format!("{} Gift", date.format("%Y%m%d")),
    }
}

/// Whether a line is a merger / amalgamation (the holding is replaced by the
/// merged-into company's shares). Mirrors the renderer's `is_merger_kind`.
pub fn is_merger_line(action: &str, corporate_action: Option<&str>) -> bool {
    if action != "corporateAction" {
        return false;
    }
    let n = ca_norm(corporate_action);
    n.starts_with("merg") || n.starts_with("amalgam")
}

/// Whether a line is a share **buyback** — a `sell` line (FIFO draws the
/// shares out) labelled BUYBACK by the corporate-actions module. It renders as
/// dividend income + a capital loss, not as a sale.
pub fn is_buyback_line(action: &str, corporate_action: Option<&str>) -> bool {
    action == "sell" && ca_norm(corporate_action).starts_with("buyback")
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
    #[ignore = "private broker samples (TRADE_SAMPLE_DIR)"]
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
                // Transaction reports are parked and rejected — that's expected.
                Err(e) if e.to_string().contains("contract note") => {
                    println!("{}: parked/rejected ({e})", path.file_name().unwrap().to_string_lossy());
                    continue;
                }
                Err(e) => panic!("{}: {e}", path.display()),
            };
            let trades: usize = parsed.groups.iter().map(|g| g.trades.len()).sum();
            println!(
                "{}: broker={} groups={} trades={} warnings={:?} issues={:?}",
                path.file_name().unwrap().to_string_lossy(),
                parsed.broker,
                parsed.groups.len(),
                trades,
                parsed.warnings,
                reconcile::check(&parsed),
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
    #[ignore = "private PDF samples + a converter (TRADE_SAMPLE_DIR + TRADE_CONVERTER)"]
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
                .0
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
