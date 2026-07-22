//! Parser for contract notes converted to Markdown (by docling or a similar
//! PDF→md tool). Broker/format-agnostic: it keys off the two table archetypes
//! every equity contract note uses, not per-broker templates.
//!
//! Docling preserves the *tables* faithfully (spanned header cells are
//! repeated across their span, which is exactly what we need to map columns)
//! but can *reorder* free-text lines, gluing values away from their labels.
//! So table-borne data (the trades, the charge breakdown, and — on brokers
//! that print them as tables — the client metadata) is trusted; metadata read
//! from loose text lines is accepted only under strict distance-1 adjacency
//! with a per-field shape check, and anything ambiguous is left `None` for the
//! user to fill on the import preview. A later stage merges in metadata
//! recovered from the PDF text layer (`parse_with_meta`).
//!
//! Two table archetypes:
//!   1. **Per-ISIN WAP summary** — one row per ISIN with a Buy region and a
//!      Sell region (quantity + WAP each). Preferred.
//!   2. **Order-level** — one row per order (`order no · B/S · qty · rate`);
//!      used only when no archetype-1 table exists, so a broker's per-order
//!      *annexure* of the same trades is never double-counted.
//!
//! The trade `amount` is always derived as `qty × WAP-before-brokerage`
//! (never the printed "after brokerage" total): brokerage is billed again as
//! its own charge line, so using the after-brokerage figure would double it
//! and unbalance the voucher. The printed pay-in/pay-out obligation gives a
//! free reconciliation check on that.

use chrono::NaiveDate;

use crate::error::{Error, Result};
use crate::models::{TradeCharge, TradeLine};
use crate::trades::markdown::{self, MdBlock};
use crate::trades::{charges, value, ParsedTradeFile, ParsedTradeGroup};

pub fn looks_like_contract_note(md: &str) -> bool {
    md.to_lowercase().contains("contract note")
}

/// Client/contract metadata recovered from a contract note. Any field may be
/// `None` when it could not be resolved unambiguously.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MdMeta {
    pub investor: Option<String>,
    pub demat: Option<String>,
    pub contract_no: Option<String>,
    pub trade_date: Option<NaiveDate>,
    /// Broker slug (via `trades::broker_slug`), "" when the document names none.
    pub broker: String,
}

impl MdMeta {
    /// Fill any field that is still `None`/empty from `other` (used to merge a
    /// second source, e.g. the PDF text layer, without overwriting a value
    /// this source already resolved).
    pub fn fill_from(&mut self, other: MdMeta) {
        if self.investor.is_none() {
            self.investor = other.investor;
        }
        if self.demat.is_none() {
            self.demat = other.demat;
        }
        if self.contract_no.is_none() {
            self.contract_no = other.contract_no;
        }
        if self.trade_date.is_none() {
            self.trade_date = other.trade_date;
        }
        if self.broker.is_empty() {
            self.broker = other.broker;
        }
    }
}

pub fn parse(md: &str) -> Result<ParsedTradeFile> {
    let meta = extract_meta(md);
    parse_with_meta(md, meta)
}

pub fn parse_with_meta(md: &str, meta: MdMeta) -> Result<ParsedTradeFile> {
    let blocks = markdown::parse_blocks(md);
    // docling sometimes fuses the trades table and the charges/obligation
    // table into a single pipe block (no blank line between them). Split any
    // such block at the charges-section boundary so the charge parser never
    // sees trade rows, nor the trade parser charge rows.
    let tables: Vec<Vec<Vec<String>>> = blocks
        .iter()
        .filter_map(|b| match b {
            MdBlock::Table(t) => Some(t),
            _ => None,
        })
        .flat_map(|t| split_at_charges(t))
        .collect();

    // Trades: the first per-ISIN summary table, else the order-level tables.
    let mut trades = Vec::new();
    if let Some(t) = tables.iter().find(|t| is_summary_table(t)) {
        trades = parse_summary_table(t);
    } else {
        for t in &tables {
            if is_order_table(t) {
                trades.extend(parse_order_table(t));
            }
        }
    }

    // Charges: the first obligation/charges table.
    let mut group_charges = Vec::new();
    let mut net_obligation = None;
    let mut obligation = None;
    if let Some(t) = tables.iter().find(|t| is_charges_table(t)) {
        parse_charges_table(t, &mut group_charges, &mut net_obligation, &mut obligation);
    }

    let mut warnings = Vec::new();
    if trades.is_empty() {
        return Err(Error::InvalidInput(
            "contract note markdown: no trades found (unrecognized table layout)".into(),
        ));
    }
    let trade_date = meta.trade_date.ok_or_else(|| {
        Error::InvalidInput("contract note markdown: no trade date found".into())
    })?;

    // Reconciliation: Σsells − Σbuys should equal the printed obligation.
    if let Some(obl) = obligation {
        let signed: i64 = trades
            .iter()
            .map(|t| if t.action == "sell" { t.amount } else { -t.amount })
            .sum();
        if (signed - obl).abs() > 100 {
            warnings.push(format!(
                "trades (₹{:.2}) do not reconcile with the printed pay-in/pay-out obligation \
                 (₹{:.2}) — check the parse",
                signed as f64 / 100.0,
                obl as f64 / 100.0,
            ));
        }
    }

    // Reconciliation: obligation minus every charge (cost debits it, a credit
    // adds it back) should equal the printed net receivable/(payable) — an
    // independent cross-check on the charges block, catching e.g. a charge
    // parsed with the wrong sign (a credit read as a cost, or vice versa).
    // Unlike the trades-vs-obligation check above, these three figures are all
    // computed within the *same* printed table by the *same* arithmetic, so a
    // much tighter tolerance is used — loose enough for a paisa or two of the
    // broker's own component rounding, tight enough to catch even a small
    // mis-signed charge (a rounding line is often under ₹1 itself).
    if let (Some(obl), Some(net)) = (obligation, net_obligation) {
        let charge_total: i64 = group_charges.iter().map(|c| c.amount).sum();
        let computed_net = obl - charge_total;
        if (computed_net - net).abs() > 5 {
            warnings.push(format!(
                "obligation (₹{:.2}) minus charges (₹{:.2}) is ₹{:.2}, which does not reconcile \
                 with the printed net amount (₹{:.2}) — check the charges parse",
                obl as f64 / 100.0,
                charge_total as f64 / 100.0,
                computed_net as f64 / 100.0,
                net as f64 / 100.0,
            ));
        }
    }

    let investor = meta.investor.clone().unwrap_or_default();
    if investor.trim().is_empty() {
        warnings.push("no investor name found — set it before saving".into());
    }

    Ok(ParsedTradeFile {
        broker: meta.broker.clone(),
        groups: vec![ParsedTradeGroup {
            investor,
            demat: meta.demat.clone(),
            trade_date,
            contract_no: meta.contract_no.clone(),
            source_kind: "contractNote".into(),
            trades,
            charges: group_charges,
            net_obligation,
        }],
        skipped_dividends: 0,
        warnings,
    })
}

// --- metadata --------------------------------------------------------------

pub fn extract_meta(md: &str) -> MdMeta {
    let lower = md.to_lowercase();
    let broker = if lower.contains("groww") {
        crate::trades::broker_slug("groww")
    } else if lower.contains("nj india") {
        crate::trades::broker_slug("nj india")
    } else if lower.contains("zerodha") {
        crate::trades::broker_slug("zerodha")
    } else {
        String::new()
    };

    let blocks = markdown::parse_blocks(md);
    let mut meta = MdMeta { broker, ..Default::default() };
    meta_from_tables(&blocks, &mut meta);
    let text: Vec<String> = blocks
        .iter()
        .filter_map(|b| match b {
            MdBlock::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    meta_from_text(&text, &mut meta);
    meta
}

/// Read label/value pairs out of any metadata table (authoritative — the
/// value is in the same row, so there is no reordering risk).
fn meta_from_tables(blocks: &[MdBlock], meta: &mut MdMeta) {
    for b in blocks {
        let MdBlock::Table(rows) = b else { continue };
        for row in rows {
            for (i, cell) in row.iter().enumerate() {
                let key = cell.trim().trim_end_matches(':').trim().to_lowercase();
                let Some(val) = row.get(i + 1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                match key.as_str() {
                    "name" | "name of the client" if meta.investor.is_none() => {
                        meta.investor = Some(val.to_string());
                    }
                    "ucc & client code" | "unique client code" | "ucc" | "client code"
                    | "trading/backoffice code"
                        if meta.demat.is_none() =>
                    {
                        if val.chars().all(|c| c.is_ascii_digit()) {
                            meta.demat = Some(val.to_string());
                        }
                    }
                    _ if key.starts_with("contract note no") && meta.contract_no.is_none() => {
                        if looks_like_contract_no(val) {
                            meta.contract_no = Some(val.to_string());
                        }
                    }
                    "trade date" if meta.trade_date.is_none() => {
                        meta.trade_date = value::parse_date(val);
                    }
                    _ => {}
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Investor,
    Demat,
    ContractNo,
    TradeDate,
}

/// Which metadata field a loose text line labels (it must read like a label —
/// ending in ':').
fn text_label_field(line: &str) -> Option<Field> {
    let t = line.trim();
    if !t.ends_with(':') {
        return None;
    }
    let l = t.trim_end_matches(':').trim().to_lowercase();
    match l.as_str() {
        "name of the client" | "name" => Some(Field::Investor),
        "ucc & client code" | "unique client code" | "ucc" | "client code" => Some(Field::Demat),
        "trade date" => Some(Field::TradeDate),
        _ if l.starts_with("contract note no") => Some(Field::ContractNo),
        _ => None,
    }
}

/// Fill any field still `None` from loose text lines, accepting a value only
/// when it sits *immediately* beside its label (distance 1) and matches the
/// field's shape — so an orphaned value several lines away is left `None`
/// rather than mis-attributed.
fn meta_from_text(lines: &[String], meta: &mut MdMeta) {
    for (i, line) in lines.iter().enumerate() {
        let Some(field) = text_label_field(line) else { continue };
        if field_filled(meta, field) {
            continue;
        }
        // Forward neighbour wins ties; both must be non-label, shape-valid.
        let fwd = lines.get(i + 1);
        let back = i.checked_sub(1).and_then(|j| lines.get(j));
        let value = [fwd, back]
            .into_iter()
            .flatten()
            .find(|c| text_label_field(c).is_none() && field_shape_ok(field, c));
        if let Some(v) = value {
            set_field(meta, field, v.trim());
        }
    }
}

fn field_filled(meta: &MdMeta, f: Field) -> bool {
    match f {
        Field::Investor => meta.investor.is_some(),
        Field::Demat => meta.demat.is_some(),
        Field::ContractNo => meta.contract_no.is_some(),
        Field::TradeDate => meta.trade_date.is_some(),
    }
}

fn set_field(meta: &mut MdMeta, f: Field, v: &str) {
    match f {
        Field::Investor => meta.investor = Some(v.to_string()),
        Field::Demat => meta.demat = Some(v.to_string()),
        Field::ContractNo => meta.contract_no = Some(v.to_string()),
        Field::TradeDate => meta.trade_date = value::parse_date(v),
    }
}

fn field_shape_ok(f: Field, v: &str) -> bool {
    let t = v.trim();
    match f {
        // 2+ words, letters/space/./-/& only, at least one letter, no digit.
        Field::Investor => {
            !t.is_empty()
                && t.len() <= 60
                && t.split_whitespace().count() >= 2
                && t.chars().any(|c| c.is_alphabetic())
                && t.chars().all(|c| c.is_alphabetic() || " .-&/".contains(c))
        }
        // Standalone 5–12 digit client code.
        Field::Demat => {
            (5..=12).contains(&t.len()) && t.chars().all(|c| c.is_ascii_digit())
        }
        Field::ContractNo => looks_like_contract_no(t),
        Field::TradeDate => value::parse_date(t).is_some(),
    }
}

/// A standalone contract number: no spaces, alnum/`/`/`-`, ≥3 digits.
fn looks_like_contract_no(v: &str) -> bool {
    let t = v.trim();
    (4..=30).contains(&t.len())
        && !t.contains(char::is_whitespace)
        && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '-')
        && t.chars().filter(char::is_ascii_digit).count() >= 3
}

// --- merged-table splitting ------------------------------------------------

/// Split a block that fuses the trades table and the charges/obligation table
/// (docling drops the blank line between them) into its two halves at the
/// charges-section boundary. A block that is only one kind is returned as-is.
fn split_at_charges(rows: &[Vec<String>]) -> Vec<Vec<Vec<String>>> {
    match charges_start(rows) {
        Some(i) if i > 0 && i < rows.len() => vec![rows[..i].to_vec(), rows[i..].to_vec()],
        _ => vec![rows.to_vec()],
    }
}

/// Index of the first row that starts the charges/obligation section — its
/// first non-empty cell is the "Description" header, a "Settlement Number"
/// row, or a pay-in/pay-out-obligation / net-amount label. `None` for a
/// trades-only or already-separated table (nothing to split off).
fn charges_start(rows: &[Vec<String>]) -> Option<usize> {
    rows.iter().position(|r| {
        let first = r.iter().map(|c| c.trim()).find(|c| !c.is_empty()).unwrap_or("");
        let l = first.to_lowercase();
        l == "description"
            || l.starts_with("settlement number")
            || charges::is_obligation_label(first)
            || charges::is_net_label(first)
    })
}

// --- archetype 1: per-ISIN WAP summary -------------------------------------

fn norm_cell(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Remove all whitespace from a candidate ISIN cell. docling occasionally
/// splits an ISIN across a space ("INE040A0103 4"); an ISIN is a solid
/// 12-char token, so collapsing whitespace is always safe.
fn clean_isin(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn is_isin(s: &str) -> bool {
    let t = s.trim();
    t.len() == 12
        && t.as_bytes()[0].is_ascii_alphabetic()
        && t.as_bytes()[1].is_ascii_alphabetic()
        && t[2..11].bytes().all(|b| b.is_ascii_alphanumeric())
        && t.as_bytes()[11].is_ascii_digit()
        && t.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_summary_table(rows: &[Vec<String>]) -> bool {
    let has_buy_sell = rows.iter().any(|r| {
        r.iter().any(|c| norm_cell(c) == "buy") && r.iter().any(|c| norm_cell(c) == "sell")
    });
    let has_isin = rows.iter().any(|r| r.iter().any(|c| norm_cell(c) == "isin"));
    has_buy_sell && has_isin
}

fn parse_summary_table(rows: &[Vec<String>]) -> Vec<TradeLine> {
    let Some(group_row) = rows.iter().find(|r| {
        r.iter().any(|c| norm_cell(c) == "buy") && r.iter().any(|c| norm_cell(c) == "sell")
    }) else {
        return Vec::new();
    };
    let Some((sub_idx, sub_row)) =
        rows.iter().enumerate().find(|(_, r)| r.iter().any(|c| norm_cell(c) == "isin"))
    else {
        return Vec::new();
    };

    let side_cols = |side: &str| -> Vec<usize> {
        group_row
            .iter()
            .enumerate()
            .filter(|(_, c)| norm_cell(c) == side)
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    };
    let buy_cols = side_cols("buy");
    let sell_cols = side_cols("sell");

    let isin_col = sub_row.iter().position(|c| norm_cell(c) == "isin");
    let name_col = sub_row.iter().position(|c| norm_cell(c).contains("security name"));
    // Within a side's columns: quantity, and the WAP *before* brokerage.
    let qty_col = |cols: &[usize]| {
        cols.iter().copied().find(|&i| sub_row.get(i).is_some_and(|c| norm_cell(c).contains("quantity")))
    };
    let rate_col = |cols: &[usize]| {
        cols.iter().copied().find(|&i| {
            sub_row.get(i).is_some_and(|c| {
                let n = norm_cell(c);
                (n.contains("wap") || n.contains("rate") || n.contains("price"))
                    && !n.contains("after")
                    && !n.contains("closing")
                    && !n.contains("brokerage")
            })
        })
    };
    let (buy_qty, buy_rate) = (qty_col(&buy_cols), rate_col(&buy_cols));
    let (sell_qty, sell_rate) = (qty_col(&sell_cols), rate_col(&sell_cols));

    let mut out = Vec::new();
    for row in rows.iter().skip(sub_idx + 1) {
        let Some(isin_col) = isin_col else { break };
        // docling sometimes injects a stray space inside the ISIN cell
        // ("INE040A0103 4"); an ISIN never contains whitespace, so collapse it
        // out before validating (and store the cleaned form).
        let isin_cell = clean_isin(row.get(isin_col).map(String::as_str).unwrap_or(""));
        if !is_isin(&isin_cell) {
            continue;
        }
        let symbol = name_col
            .and_then(|i| row.get(i))
            .map(|s| strip_scrip_code(s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| isin_cell.clone());

        for (action, qc, rc) in
            [("buy", buy_qty, buy_rate), ("sell", sell_qty, sell_rate)]
        {
            let (Some(qc), Some(rc)) = (qc, rc) else { continue };
            let qty = row.get(qc).and_then(|c| value::parse_qty(c)).unwrap_or(0);
            let rate = row.get(rc).and_then(|c| value::parse_rate(c)).unwrap_or(0);
            if qty == 0 || rate == 0 {
                continue;
            }
            out.push(make_line(
                action,
                Some(isin_cell.clone()),
                &symbol,
                qty.abs(),
                rate,
            ));
        }
    }
    out
}

// --- archetype 2: order-level ----------------------------------------------
//
// An order table is parsed by **column meaning, not column position**. docling
// keeps every row rectangular (same cell count as the header) but occasionally
// drops a genuinely-blank cell, so a value can land ±1 column from where its
// header word sits — a fixed header→data index map silently misreads such
// rows (and different documents drift differently). Two things make this
// robust regardless of that drift:
//   1. The **gross-rate (Rs)** and **net-total** columns are located by their
//      header text, then read from the *nearest numeric cell* to that column
//      (so a ±k shift still finds them).
//   2. The header guarantees an exact identity: **Net Total (Before Levies) =
//      quantity × gross-rate**. So quantity is *derived* (`net_total / rate`),
//      never read from the quantity cell — which is exactly the cell docling
//      mangles. A candidate rate that doesn't divide the net total into a
//      whole quantity is rejected, which also picks the right rate among the
//      several near-equal rate columns (gross / net / closing).

/// A cell that names the combined Buy/Sell side column (`Buy (B) / Sell (S) …`)
/// — both words in one cell, unlike the per-ISIN summary table whose Buy and
/// Sell headers are separate cells.
fn is_side_header(cell: &str) -> bool {
    let n = norm_cell(cell);
    n.contains("buy") && n.contains("sell")
}

fn is_order_table(rows: &[Vec<String>]) -> bool {
    rows.iter().any(|r| r.iter().any(|c| is_side_header(c)))
}

fn parse_order_table(rows: &[Vec<String>]) -> Vec<TradeLine> {
    let Some((hdr_idx, hdr)) = rows.iter().enumerate().find(|(_, r)| {
        r.iter().any(|c| is_side_header(c))
    }) else {
        return Vec::new();
    };
    let desc_col = hdr.iter().position(|c| {
        let n = norm_cell(c);
        (n.contains("security") || n.contains("description")) && !n.contains("order")
    });
    // The gross rate *in rupees* (NJ prints a blank "(in foreign currency)"
    // rate column before it, so a column naming a foreign currency is skipped).
    let rate_col = hdr.iter().position(|c| {
        let n = norm_cell(c);
        !n.contains("foreign")
            && (n.contains("gross rate") || n.contains("trade price") || n.starts_with("price"))
    });
    // The before-levies total (= qty × gross rate). "net total"/"amount", never
    // the per-unit "net rate".
    let total_col = hdr.iter().position(|c| {
        let n = norm_cell(c);
        n.contains("net total") || (n.contains("amount") && !n.contains("rate"))
    });

    let mut out: Vec<TradeLine> = Vec::new();
    for row in rows.iter().skip(hdr_idx + 1) {
        // A per-security summary line ("… Symbol :544252 ISIN : INE377Y01014
        // Net") or a "Total" row carries the ISIN for the order rows above it
        // (NJ's order rows omit it). Backfill it, then skip the row — such a
        // row restates a trade already read from the order row above and must
        // not be counted again.
        if let Some(isin) = row.iter().flat_map(|c| c.split_whitespace()).find(|t| is_isin(t)) {
            let isin = isin.to_string();
            for line in out.iter_mut().rev() {
                if line.isin.is_some() {
                    break;
                }
                line.isin = Some(isin.clone());
            }
            continue;
        }

        let first = row.iter().find(|c| !c.trim().is_empty()).map(String::as_str).unwrap_or("");
        if first.to_lowercase().starts_with("total")
            || is_noise_row(row)
            || starts_with_skip(first)
        {
            continue;
        }

        // Indices of every numeric cell (a rate or a money value both parse).
        let nums: Vec<usize> =
            row.iter().enumerate().filter(|(_, c)| value::parse_rate(c).is_some()).map(|(i, _)| i).collect();
        if nums.len() < 2 {
            continue; // need at least a rate and a total
        }

        // Net total: the numeric nearest the net-total header column (rightmost
        // numeric when the header didn't name one), preferring the right on a
        // tie (the total is the right-most data column).
        let total_at = nearest(&nums, total_col.unwrap_or(usize::MAX), true);
        let Some(net_total) = value::parse_paise(&row[total_at]) else { continue };
        if net_total == 0 {
            continue;
        }

        // Rate: try candidate rate cells (every numeric except the total),
        // nearest the gross-rate header column first, and keep the first whose
        // value divides the net total into a whole quantity — that both derives
        // the quantity and disambiguates gross vs net/closing rate.
        let mut rate_candidates: Vec<usize> = nums.iter().copied().filter(|&i| i != total_at).collect();
        rate_candidates.sort_by_key(|&i| i.abs_diff(rate_col.unwrap_or(0)));
        let Some((rate, qty)) = rate_candidates.iter().find_map(|&i| {
            let rate = value::parse_rate(&row[i]).filter(|&r| r > 0)?;
            let qty = derive_qty(net_total.unsigned_abs(), rate)?;
            Some((rate, qty))
        }) else {
            continue;
        };

        // Side: an explicit B/S marker if present, else the sign of the net
        // total (NJ prints a buy negative — cash out — and a sell positive).
        let action = row
            .iter()
            .find_map(|c| cell_side(c))
            .unwrap_or(if net_total < 0 { "buy" } else { "sell" });
        let symbol = find_description(row, desc_col);
        out.push(make_line(action, None, &symbol, qty, rate));
    }
    out
}

/// The security description of an order row: the description-like cell nearest
/// the header's description column (drift-tolerant, like the numeric columns).
/// A description carries letters and isn't a number, a bare B/S marker, an
/// order-id / time (which carry a colon), or an ISIN/Symbol summary token.
fn find_description(row: &[String], desc_col: Option<usize>) -> String {
    let target = desc_col.unwrap_or(0);
    row.iter()
        .enumerate()
        .filter(|(_, c)| is_description_like(c))
        .min_by_key(|(i, _)| i.abs_diff(target))
        .map(|(_, c)| strip_scrip_code(c))
        .unwrap_or_default()
}

fn is_description_like(cell: &str) -> bool {
    let t = cell.trim();
    t.len() >= 4
        && t.chars().any(|c| c.is_alphabetic())
        && !t.contains(':')
        && value::parse_rate(t).is_none()
        && cell_side(t).is_none()
        && !t.to_lowercase().contains("isin")
}

/// The numeric-cell index (from the non-empty `nums`) closest to `target`;
/// ties break to the higher index when `prefer_right`, else the lower.
fn nearest(nums: &[usize], target: usize, prefer_right: bool) -> usize {
    nums.iter()
        .copied()
        .min_by_key(|&i| (i.abs_diff(target), if prefer_right { usize::MAX - i } else { i }))
        .expect("nums is non-empty")
}

/// Derive the whole-unit quantity from the before-levies total (paise) and the
/// gross rate (1e-4 rupees), returning `None` unless it divides cleanly (within
/// ₹1) into a positive integer — the guard that rejects a wrong rate candidate.
fn derive_qty(total_paise: u64, rate: i64) -> Option<i64> {
    if rate <= 0 || total_paise == 0 {
        return None;
    }
    let rate = rate as u64;
    // total_paise = qty * rate / 100  ⇒  qty = total_paise * 100 / rate.
    let scaled = total_paise as u128 * 100;
    let qty = ((scaled + rate as u128 / 2) / rate as u128) as u64;
    if qty == 0 {
        return None;
    }
    // Re-derive the total from the rounded quantity; accept only a near-exact fit.
    let back = (qty as u128 * rate as u128 / 100) as i128;
    ((back - total_paise as i128).abs() <= 100).then_some(qty as i64)
}

/// The trade side named by a cell that is a standalone `B`/`S` marker or a
/// combined side+qty cell (`B 330`, `S -50`), else `None`. A cell merely
/// *starting* with b/s ("Bajaj", "Symbol") is rejected because its remainder
/// isn't a bare side nor a quantity.
fn cell_side(cell: &str) -> Option<&'static str> {
    let t = cell.trim();
    let first = t.chars().next()?.to_ascii_uppercase();
    if first != 'B' && first != 'S' {
        return None;
    }
    let rest = t[1..].trim();
    if rest.is_empty() || parse_side_qty_cell(t).is_some() {
        return Some(if first == 'S' { "sell" } else { "buy" });
    }
    None
}

// --- charges ---------------------------------------------------------------

fn is_charges_table(rows: &[Vec<String>]) -> bool {
    rows.iter().any(|r| {
        let first = r.first().map(String::as_str).unwrap_or("");
        charges::is_obligation_label(first) || charges::is_net_label(first)
    })
}

fn parse_charges_table(
    rows: &[Vec<String>],
    out: &mut Vec<TradeCharge>,
    net_obligation: &mut Option<i64>,
    obligation: &mut Option<i64>,
) {
    for row in rows {
        let label = row.first().map(|s| s.trim().to_string()).unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let ll = label.to_lowercase();
        // A settlement-number row can have its cells scrambled ("Number |
        // 2024722 | Settlement |" instead of "Settlement Number | 2024722 |"),
        // so "settlement" is looked for across the whole row, not just the
        // label — otherwise the settlement number itself gets misread as a
        // bogus charge amount.
        if ll == "description" || row.iter().any(|c| c.to_lowercase().contains("settlement")) {
            continue;
        }
        // Value = the last cell that parses (the Total / Net Total column).
        let Some(val) = row.iter().skip(1).rev().find_map(|c| value::parse_paise_drcr(c)) else {
            continue;
        };
        if charges::is_net_label(&label) {
            *net_obligation = Some(val);
            continue;
        }
        if charges::is_obligation_label(&label) {
            *obligation = Some(val);
            continue;
        }
        if charges::is_total_label(&label) {
            continue;
        }
        if val != 0 {
            let kind = charges::charge_kind(&label).to_string();
            out.push(TradeCharge {
                deductible: crate::trades::charge_deductible_default(&kind),
                split_method: crate::trades::charge_split_default(&kind).into(),
                split_custom: None,
                id: 0,
                kind,
                name: label,
                // `val` is DR/CR-signed (DR negative, CR positive); a charge
                // is a *cost*, so DR (an amount taken from the client) is a
                // positive debit and CR (credited back — e.g. a rounding
                // reversal) is a negative one. Not always a debit.
                amount: -val,
                ledger_guid: None,
                ledger_name: None,
            });
        }
    }
}

// --- shared helpers --------------------------------------------------------

/// Extract a signed quantity from a cell that may combine the side marker with
/// the quantity ("B 330", "S -50") or hold the quantity alone ("330", "-300").
/// The first whitespace token that parses as a number wins (scanned from the
/// end, so the leading side letter is ignored).
fn parse_side_qty_cell(cell: &str) -> Option<i64> {
    cell.split_whitespace().rev().find_map(value::parse_qty)
}

fn make_line(action: &str, isin: Option<String>, symbol: &str, qty: i64, rate: i64) -> TradeLine {
    let symbol = symbol.trim().to_string();
    TradeLine {
        id: 0,
        isin,
        stock_item: symbol.clone(),
        symbol,
        security_name: None,
        action: action.into(),
        corporate_action: None,
        quantity: qty,
        rate,
        // paise = qty × rate(1e-4 ₹) / 100, rounded.
        amount: (qty * rate + 50) / 100,
        exchange: None,
        order_no: None,
        trade_ref: None,
        dedupe_key: String::new(),
    }
}

/// "ITC LTD./500875" → "ITC LTD." — drop a trailing "/<scrip-code>" (a
/// spaceless token). Names without such a suffix pass through.
fn strip_scrip_code(name: &str) -> String {
    let t = name.trim();
    match t.rsplit_once('/') {
        Some((base, code)) if !code.trim().is_empty() && !code.contains(char::is_whitespace) => {
            base.trim().to_string()
        }
        _ => t.to_string(),
    }
}

/// A docling span artifact: every non-empty cell is the same string.
fn is_noise_row(row: &[String]) -> bool {
    let mut seen: Option<&str> = None;
    let mut count = 0;
    for c in row {
        let t = c.trim();
        if t.is_empty() {
            continue;
        }
        count += 1;
        match seen {
            Some(s) if s != t => return false,
            _ => seen = Some(t),
        }
    }
    count >= 2
}

fn starts_with_skip(first: &str) -> bool {
    let l = first.trim().to_lowercase();
    ["total", "net total", "symbol", "settlement"].iter().any(|p| l.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(f: &ParsedTradeFile) -> Vec<&str> {
        f.groups[0].charges.iter().map(|c| c.kind.as_str()).collect()
    }

    // --- NJ-style (anonymized): scrambled text metadata + two-sided table
    //     with only the sell side + a CR/DR obligation block + an annexure. ---
    const NJ_MD: &str = r#"CONTRACT NOTE CUM TAX INVOICE

NJ INDIA INVEST PRIVATE LIMITED

328252

CONTRACT NOTE NO :

Name of the Client :

TEST INVESTOR NAME

UCC & Client Code :

54- B FAKE RESIDENCY 107 FAKE MARG SOMEWHERE 400022 MUMBAI

AB******9X

PAN of Client :

MAHARASHTRA(27) 400022

Trade Date :

25/08/2025

7654321

| Security Description | Security Description | BUY | BUY | BUY | BUY | BUY | SELL | SELL | SELL | SELL | SELL | Net Obligation for ISIN (Before Levies) (Rs)* | Net Obligation for ISIN (Before Levies) (Rs)* |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ISIN | Security Name/Symbol | Quantity Total BUY | WAP (across exchanges) buy | Broker age per Share | WAP after brokerage | Total BUY Value after brokerage | Quantity Total SELL | WAP (across exchanges) sell | Broker age per Share | WAP after brokerage | Total SELL Value after brokerage | Net Quantity | Net Obligation for ISIN |
| INE154A01025 | ITC LTD./500875 |  |  |  |  |  | 90 | 399.0000 | 0.2222 | 398.7778 | 35890.00 | -90 | 35890.00 |

Obligation Details

| Description | ICCLCM | Total |
|---|---|---|
| Settlement Number | 2526701 |  |
| Pay In/Pay Out Obligation | 35910.00 CR | 35910.00 CR |
| Taxable Value Of Supply (Demat Chgs) | 10.00 DR | 10.00 DR |
| Taxable Value Of Supply (Toc Nse Exchange) | 1.07 DR | 1.07 DR |
| Taxable Value Of Supply (Brokerage) | 20.00 DR | 20.00 DR |
| Taxable Value Of Supply (Ipftoc) | 0.04 DR | 0.04 DR |
| Taxable Value Of Supply (Rounding1) | 0.24 DR | 0.24 DR |
| Taxable Value Of Supply (Sebitoc) | 0.04 DR | 0.04 DR |
| IGST* RATE:18% AMOUNT (RS.) | 5.61 DR | 5.61 DR |
| Securities Transactions Tax (Rs.) | 36.00 DR | 36.00 DR |
| Net Amount Receivable/Payable By Client | 35837.00 CR | 35837.00 CR |
| Total Taxable Value Of Supply (3) | 31.39 DR | 31.39 DR |

Trade Annexure

| Order Number | Order Time | Security/Contract Description | Buy / Sell | Quantity | Price | Net Rate | Amount |
|---|---|---|---|---|---|---|---|
| ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 | ICCL-NSE-Equity-M 2526701 |
| 1100000029644038 | 15:12:49 | ITC LTD. | S | 90 | 399.0000 | 399.0000 | 35910.00 D |
"#;

    #[test]
    fn nj_two_sided_with_crdr_charges() {
        let f = parse(NJ_MD).unwrap();
        assert_eq!(f.broker, "nj");
        assert_eq!(f.groups.len(), 1);
        let g = &f.groups[0];
        assert_eq!(g.investor, "TEST INVESTOR NAME");
        assert_eq!(g.contract_no.as_deref(), Some("328252"));
        assert_eq!(g.trade_date.to_string(), "2025-08-25");
        // NJ's UCC value is orphaned from its label → left blank for the user.
        assert_eq!(g.demat, None);

        // One sell line; the annexure (archetype 2) is ignored, not doubled.
        assert_eq!(g.trades.len(), 1);
        let t = &g.trades[0];
        assert_eq!(t.action, "sell");
        assert_eq!(t.quantity, 90);
        assert_eq!(t.rate, 3_990_000);
        assert_eq!(t.amount, 3_591_000); // qty × WAP-before-brokerage
        assert_eq!(t.isin.as_deref(), Some("INE154A01025"));
        assert_eq!(t.symbol, "ITC LTD.");

        assert_eq!(
            kinds(&f),
            vec!["demat", "exchangeTxn", "brokerage", "ipft", "other", "sebi", "gstIgst", "stt"]
        );
        assert_eq!(g.net_obligation, Some(3_583_700));
        assert!(f.warnings.is_empty(), "should reconcile: {:?}", f.warnings);
    }

    #[test]
    fn a_charge_can_be_a_credit_not_a_debit() {
        // Same note, but the rounding adjustment prints as a CR instead of a
        // DR (brokers reverse rounding either way) — the bug this guards
        // against: a charge is not always a debit.
        let md = NJ_MD
            .replace(
                "Rounding1) | 0.24 DR | 0.24 DR",
                "Rounding1) | 0.24 CR | 0.24 CR",
            )
            .replace("35837.00 CR | 35837.00 CR", "35837.48 CR | 35837.48 CR");
        let f = parse(&md).unwrap();
        let g = &f.groups[0];
        let rounding = g.charges.iter().find(|c| c.name.contains("Rounding1")).unwrap();
        assert_eq!(rounding.amount, -24, "a CR charge must be a negative credit, not a positive cost");
        assert_eq!(g.net_obligation, Some(3_583_748));
        assert!(f.warnings.is_empty(), "should still reconcile: {:?}", f.warnings);
    }

    // --- Groww-style (anonymized): metadata tables + two-sided buy side +
    //     signed charges (Equity | F&O | Net Total) + Annexure A. ---
    const GROWW_MD: &str = r#"Contract Note

Groww Invest Tech Private Limited

| Unique Client Code | 2169990000 | Name | Test Client Name |
|---|---|---|---|
| Client GSTIN | NA | Mobile Number | 7700000000 |
| PAN | AB******9X | Trading/Backoffice Code | 2169990000 |

| Contract Note no. | CN/27/0042877097 | CN/27/0042877097 | CN/27/0042877097 |
|---|---|---|---|
| Trade Date | 08-06-2026 | 08-06-2026 | 08-06-2026 |
| Settlement no. | 2026105 | 2026105 |  |

EQUITY

| Security Description | Security Description | Buy | Buy | Buy | Buy | Buy | Sell | Sell | Sell | Sell | Sell | Net Obligation per ISIN (before levies) | Net Obligation per ISIN (before levies) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ISIN | Security Name/ Symbol | Quantity | WAP per Share (Rs) | Brokerage per Share (Rs) | WAP per Share after brokerage (Rs) | Total Value after brokerage (Rs) | Quantity | WAP per Share (Rs) | Brokerage per Share (Rs) | WAP per Share after brokerage (Rs) | Total Value after brokerage (Rs) | Net Quantity | Net Amount (Rs) |
| INE094A01015 | HINDUSTAN PETROLEUM CORP | 10 | 376.50 | 0.50 | 377.00 | -3770.00 | 0 | 0.00 | 0.00 | 0.00 | 0.00 | 10 | -3770.00 |

| Description | Equity | Future & Options | Net Total |
|---|---|---|---|
| Settlement Number | 2026105 |  |  |
| Pay In / Pay Out Obligation (before Brokerage) | -3765.00 |  | -3765.00 |
| Taxable Value of Supply (Brokerage) | -5.00 |  | -5.00 |
| Exchange Transaction Charges | -0.12 |  | -0.12 |
| CGST (9% on Brokerage) | 0.00 |  | 0.00 |
| SGST (9% on Brokerage) | 0.00 |  | 0.00 |
| IGST (18% on Brokerage) | -0.92 |  | -0.92 |
| UTT | 0.00 |  | 0.00 |
| Securities Transaction Tax | -4.00 |  | -4.00 |
| SEBI Turnover Fees | 0.00 |  | 0.00 |
| Stamp Duty | -1.00 |  | -1.00 |
| IPFT Charges | 0.00 |  | 0.00 |
| Net Amount Receivable / Payable By Client | -3776.04 |  | -3776.04 |

Annexure A

| Order no. | Order time | Security/Contract description | Exchange | Buy(B)/ Sell(S) | Quantity | Gross Rate/ Trade Price Per unit (Rs) | Net Rate per Unit (Rs) | Net Total (Before Levies) (Rs) |
|---|---|---|---|---|---|---|---|---|
| 1100000059101187 | 13:01:15 | Hindustan Petroleum Corp | NSE | B | 10 | 376.50 | 376.50 | -3765.00 |
| Total | Total | INE094A01015 |  |  | 10 |  |  | -3765.00 |
"#;

    #[test]
    fn groww_two_sided_with_signed_charges() {
        let f = parse(GROWW_MD).unwrap();
        assert_eq!(f.broker, "groww");
        let g = &f.groups[0];
        assert_eq!(g.investor, "Test Client Name");
        assert_eq!(g.demat.as_deref(), Some("2169990000"));
        assert_eq!(g.contract_no.as_deref(), Some("CN/27/0042877097"));
        assert_eq!(g.trade_date.to_string(), "2026-06-08");

        assert_eq!(g.trades.len(), 1);
        let t = &g.trades[0];
        assert_eq!(t.action, "buy");
        assert_eq!(t.quantity, 10);
        assert_eq!(t.rate, 3_765_000);
        assert_eq!(t.amount, 376_500);
        assert_eq!(t.symbol, "HINDUSTAN PETROLEUM CORP");

        assert_eq!(kinds(&f), vec!["brokerage", "exchangeTxn", "gstIgst", "stt", "stampDuty"]);
        assert_eq!(g.net_obligation, Some(-377_604));
        assert!(f.warnings.is_empty(), "should reconcile: {:?}", f.warnings);
    }

    #[test]
    fn order_level_only_fallback() {
        let md = r#"Contract Note

Name of the Client :

FALLBACK CLIENT NAME

Trade Date :

02/04/2025

| Order No. | Trade No. | Security/Contract Description | Buy / Sell | Quantity | Gross Rate/ trade price per Unit | Net Rate | Amount |
|---|---|---|---|---|---|---|---|
| ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 | ICCLCM M 2526603 |
| 100000003120277 | 3269967 | Aditya Birla Capital Ltd | S | -300 | 189.0000 | 189.0000 | 56700.00 |
| Total |  | INE674K01013 |  | -300 |  |  | 56700.00 |
"#;
        let f = parse(md).unwrap();
        assert_eq!(f.groups[0].trades.len(), 1);
        let t = &f.groups[0].trades[0];
        assert_eq!(t.action, "sell");
        assert_eq!(t.quantity, 300);
        assert_eq!(t.rate, 1_890_000);
        assert_eq!(t.amount, 5_670_000);
        assert_eq!(t.isin.as_deref(), Some("INE674K01013"));
        assert_eq!(t.symbol, "Aditya Birla Capital Ltd");
    }

    // --- docling column drift: in the order row, a blank cell is dropped so
    //     the side "B" and quantity "2787" land one column left of where the
    //     header names them (the quantity sits under the blank foreign-rate
    //     column, the header's Quantity column is empty). The quantity is
    //     derived from Net Total ÷ gross rate, so the drift is harmless. ---
    #[test]
    fn drifted_columns_quantity_derived_from_net_total() {
        let md = r#"Contract Note

NJ INDIA INVEST PRIVATE LIMITED

Name of the Client :

DRIFT TEST NAME

Trade Date :

23/09/2024

| Order No. | Order Time | Trade No. | Trade Time | Security/Contract Description | Buy (B) / Sell (S) Quantity | Gross Rate/ Trade Price Per unit (in foreign currency) | Gross Rate/ trade price per Unit (Rs) | Brokerage per Unit (Rs) | Net Rate per Unit (Rs) | Closing Rate Per Unit(Rs) ** | Net Total (Before Levies)(Rs.) |  |  |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ICCLCM M 2425721 |  |  |  |  |  |  |  |  |  |  |  |  |  |
| 12000000383718313:02:42 |  |  | 406782 351 13:02:42 | (GOLDETF NSE) Mirae Asset Mutual Fund | B | 2787 | 73.4500 |  | 73.4500 |  | -204705.15 |  |  |
| Symbol :543781 ISIN : INF769K01JP9 Net |  | 2787 |  |  | 73.4500 |  | -204705.15 |  |  |  |  |  |  |
| Total | 2787 @73.4500 = 204705.15 Total Sell : |  |  |  |  |  |  |  |  |  |  |  |  |
"#;
        let f = parse(md).unwrap();
        assert_eq!(f.groups[0].trades.len(), 1, "{:?}", f.groups[0].trades);
        let t = &f.groups[0].trades[0];
        assert_eq!(t.action, "buy"); // "B", and Net Total is negative
        assert_eq!(t.quantity, 2787); // derived: 204705.15 / 73.4500
        assert_eq!(t.rate, 734_500);
        assert_eq!(t.amount, 20_470_515);
        assert_eq!(t.isin.as_deref(), Some("INF769K01JP9"));
        assert_eq!(t.symbol, "(GOLDETF NSE) Mirae Asset Mutual Fund");
    }

    // --- docling column drift, second shape: the header has the description
    //     and side headers merged into one cell and no standalone "Quantity"
    //     header at all, and the gross-rate value drifts off its header column.
    //     Detection keys off the combined Buy/Sell header cell; the rate is
    //     found as the numeric that divides the Net Total into whole units. ---
    #[test]
    fn drifted_columns_merged_header_no_quantity_word() {
        let md = r#"Contract Note

NJ INDIA INVEST PRIVATE LIMITED

Name of the Client :

DRIFT TEST NAME

Trade Date :

24/09/2024

| No. Order | Time | Trade No. | Trade Time | Security/Contract Description Buy (B) Sell (S) | Order | Gross Rate/ Trade Price Per unit (in foreign currency) | Gross Rate/ trade price per Unit (Rs) | Brokerage per Unit (Rs) | Net Rate per Unit (Rs) | Closing Rate Per Unit(Rs) ** | Net Total (Before Levies)(Rs.) | Remark |  |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ICCLCM M 2425722 |  |  |  |  |  |  |  |  |  |  |  |  |  |
| 12000000396304 |  | 13:37:23 407036 394 | 13:37:23 | (GOLDETF NSE) Mirae Asset Mutual Fund | B |  | 73.7200 |  | 73.7200 |  | -299671.80 |  |  |
| Symbol :543781 ISIN : INF769K01JP9 Net |  | 4065 |  |  | 73.7200 |  | -299671.80 |  |  |  |  |  |  |
| Total | 4065 @73.7200 = 299671.80 Total Sell : |  |  |  |  |  |  |  |  |  |  |  |  |
"#;
        let f = parse(md).unwrap();
        assert_eq!(f.groups[0].trades.len(), 1, "{:?}", f.groups[0].trades);
        let t = &f.groups[0].trades[0];
        assert_eq!(t.action, "buy");
        assert_eq!(t.quantity, 4065); // derived: 299671.80 / 73.7200
        assert_eq!(t.rate, 737_200);
        assert_eq!(t.amount, 29_967_180);
        assert_eq!(t.isin.as_deref(), Some("INF769K01JP9"));
        assert_eq!(t.symbol, "(GOLDETF NSE) Mirae Asset Mutual Fund");
    }

    #[test]
    fn derive_qty_rejects_a_non_dividing_rate() {
        // 47100.00 / 15700 = 3 exactly.
        assert_eq!(derive_qty(4_710_000, 157_000_000), Some(3));
        // A closing rate that doesn't divide the total is rejected (so the
        // right rate column is chosen instead of it).
        assert_eq!(derive_qty(4_710_000, 158_010_000), None);
    }

    // --- NJ order-level, merged into ONE pipe block (docling drops the blank
    //     line so trades + charges fuse), combined "side qty" column, a blank
    //     foreign-currency rate column before the ₹ one, and ISINs printed only
    //     on the per-security "Symbol :… ISIN :… Net" summary rows. ---
    const NJ_ORDER_MERGED_MD: &str = r#"CONTRACT NOTE CUM TAX INVOICE

NJ INDIA INVEST PRIVATE LIMITED

646859

CONTRACT NOTE NO :

Name of the Client :

NAVIN TEST NAME

Trade Date :

25/03/2025

| Order No. | Order Time | Trade No. Trade Time | Security/Contract Description | Buy (B) / Sell (S) Quantity | Gross Rate/ Trade Price Per unit (in foreign currency) | Gross Rate/ trade price per Unit (Rs) | Brokerage per Unit (Rs) | Net Rate per Unit (Rs) | Closing Rate Per Unit(Rs) ** | Net Total (Before Levies)(Rs.) |
|---|---|---|---|---|---|---|---|---|---|---|
| ICCLCM M 2425846 |  |  |  |  |  |  |  |  |  |  |
| 12000000423740 | 14:53:4 | 4096711 14:54:49 | (LT- NSE) LARSEN TOUBRO LTD. | S -50 |  | 3488.0000 |  | 3488.000 |  | 174400.00 |
| Symbol :500510 ISIN : INE018A01030 Net | Symbol :500510 ISIN : INE018A01030 Net | Symbol :500510 ISIN : INE018A01030 Net | Symbol :500510 ISIN : INE018A01030 Net | -50 |  |  |  | 3488.000 |  | 174400.00 |
| Total | Total Sell : |  |  |  |  | 50 | @3488.0000 | = 174400.00 |  |  |
| 1742787000015218 | 286 12:08:0 | 1326560 12:08:06 | WAAREE RENEWABLE | S -1 |  | 935.2000 |  | 935.2000 |  | 935.20 |
| 1742787000015218 | 286 12:08:0 | 1326540 12:08:06 | WAAREE RENEWABLE | S -4 |  | 935.6000 |  | 935.6000 |  | 3742.40 |
| WAAREE RENEWABLE Symbol :534618 ISIN : INE299N01021 Net | WAAREE RENEWABLE Symbol :534618 ISIN : INE299N01021 Net | TECHNOLOGIES | -5 |  |  |  | 935.5200 |  | 4677.60 |
| Total | 5 @935.5200 = 4677.60 Total Sell : |  |  |  |  |  |  |  |  |  |
| Description | ICCLCM |  | Total |
| Settlement Number | 2024846 |  |  |
| Pay In/Pay Out Obligation | 179077.60 CR |  | 179077.60 CR |
| Taxable Value Of Supply (Demat Chgs) | 20.00 DR |  | 20.00 DR |
| Taxable Value Of Supply (Toc Nse Exchange) | 5.18 DR |  | 5.18 DR |
| Taxable Value Of Supply (Brokerage) | 40.00 DR |  | 40.00 DR |
| Taxable Value Of Supply (Ipftoc) | 0.17 DR |  | 0.17 DR |
| Taxable Value Of Supply (Rounding1) | 0.06 DR |  | 0.06 DR |
| Taxable Value Of Supply (Sebitoc) | 0.18 DR |  | 0.18 DR |
| Taxable Value Of Supply (Toc Bse Exchange) | 0.18 DR |  | 0.18 DR |
| IGST* RATE:18% AMOUNT (RS.) | 11.83 DR |  | 11.83 DR |
| Securities Transactions Tax (Rs.) | 179.00 DR |  | 179.00 DR |
| Net Amount Receivable/Payable By Client | 178821.00 CR |  | 178821.00 CR |
"#;

    #[test]
    fn nj_order_level_merged_block_multi_security_sell() {
        let f = parse(NJ_ORDER_MERGED_MD).unwrap();
        assert_eq!(f.broker, "nj");
        let g = &f.groups[0];
        assert_eq!(g.investor, "NAVIN TEST NAME");
        assert_eq!(g.contract_no.as_deref(), Some("646859"));
        assert_eq!(g.trade_date.to_string(), "2025-03-25");
        assert_eq!(g.demat, None); // orphaned in NJ — left for the user

        // Three order rows (the "Net" summary rows and Totals are not doubled).
        assert_eq!(g.trades.len(), 3, "{:?}", g.trades);
        let lt = &g.trades[0];
        assert_eq!(lt.action, "sell");
        assert_eq!(lt.quantity, 50);
        assert_eq!(lt.rate, 34_880_000);
        assert_eq!(lt.amount, 17_440_000);
        assert_eq!(lt.isin.as_deref(), Some("INE018A01030")); // backfilled
        // WAAREE: two partial orders, ISIN backfilled onto both.
        assert_eq!((g.trades[1].quantity, g.trades[1].amount), (1, 93_520));
        assert_eq!((g.trades[2].quantity, g.trades[2].amount), (4, 374_240));
        assert_eq!(g.trades[1].isin.as_deref(), Some("INE299N01021"));
        assert_eq!(g.trades[2].isin.as_deref(), Some("INE299N01021"));

        // Charge rows are not mistaken for trades, nor trade rows for charges.
        assert_eq!(
            kinds(&f),
            vec!["demat", "exchangeTxn", "brokerage", "ipft", "other", "sebi", "exchangeTxn", "gstIgst", "stt"]
        );
        assert_eq!(g.net_obligation, Some(17_882_100));
        assert!(f.warnings.is_empty(), "should reconcile: {:?}", f.warnings);
    }

    // --- NJ order-level buy: a duplicated "Order No." header column, a "B 330"
    //     combined cell, and the net total printed negative for a buy. ---
    const NJ_ORDER_BUY_MD: &str = r#"CONTRACT NOTE CUM TAX INVOICE

NJ INDIA INVEST PRIVATE LIMITED

Name of the Client :

NAVIN TEST NAME

Trade Date :

23/09/2024

| Order No. | Order No. | Order Time | Trade No. | Trade Time Security/Contract Description | Buy (B) / Sell (S) Quantity | Gross Rate/ Trade Price Per unit (in foreign currency) | Gross Rate/ trade price per Unit (Rs) | Brokerage per Unit (Rs) | Net Rate per Unit (Rs) | Closing Rate Per Unit(Rs) ** | Net Total (Before Levies)(Rs.) |
|---|---|---|---|---|---|---|---|---|---|---|---|
| ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 | ICCLCM M 2425721 |
| 10000000484340 15:16:49 8046781 (BAJAJHFL NSE) Bajaj | 10000000484340 15:16:49 8046781 (BAJAJHFL NSE) Bajaj | 10000000484340 15:16:49 8046781 (BAJAJHFL NSE) Bajaj | 10000000484340 15:16:49 8046781 (BAJAJHFL NSE) Bajaj | Housing Finance Limited | B 330 |  | 161.6000 |  | 161.6000 |  | -53328.00 |
| Bajaj Housing Finance Limited Symbol :544252 ISIN : INE377Y01014 Net | Bajaj Housing Finance Limited Symbol :544252 ISIN : INE377Y01014 Net | Bajaj Housing Finance Limited Symbol :544252 ISIN : INE377Y01014 Net | Bajaj Housing Finance Limited Symbol :544252 ISIN : INE377Y01014 Net | Bajaj Housing Finance Limited Symbol :544252 ISIN : INE377Y01014 Net | 330 |  |  |  | 161.6000 |  | -53328.00 |
| Total | 330 @161.6000 = 53328.00 Total Sell : |  |  |  |  |  |  |  |  |  |  |
|  | Description | ICCLCM |  | Total |
| Settlement Number | 2024721 |  |  |
| Pay In/Pay Out Obligation | 53328.00 DR |  | 53328.00 DR |
| Taxable Value Of Supply (Brokerage) | 20.00 DR |  | 20.00 DR |
| Stamp Duty (Rs.) | 8.00 DR |  | 8.00 DR |
| Securities Transactions Tax (Rs.) | 53.00 DR |  | 53.00 DR |
| Net Amount Receivable/Payable By Client | 53409.00 DR |  | 53409.00 DR |
"#;

    #[test]
    fn nj_order_level_merged_block_single_buy() {
        let f = parse(NJ_ORDER_BUY_MD).unwrap();
        let g = &f.groups[0];
        assert_eq!(g.trade_date.to_string(), "2024-09-23");
        assert_eq!(g.trades.len(), 1, "{:?}", g.trades);
        let t = &g.trades[0];
        assert_eq!(t.action, "buy");
        assert_eq!(t.quantity, 330);
        assert_eq!(t.rate, 1_616_000);
        assert_eq!(t.amount, 5_332_800);
        assert_eq!(t.isin.as_deref(), Some("INE377Y01014"));

        assert_eq!(kinds(&f), vec!["brokerage", "stampDuty", "stt"]);
        assert_eq!(g.net_obligation, Some(-5_340_900));
        assert!(f.warnings.is_empty(), "should reconcile: {:?}", f.warnings);
    }

    #[test]
    fn reconciliation_warns_on_mismatch() {
        // Obligation says 999.00 CR but the single sell is only 35910.
        let md = NJ_MD.replace("35910.00 CR | 35910.00 CR", "999.00 CR | 999.00 CR");
        let f = parse(&md).unwrap();
        assert!(f.warnings.iter().any(|w| w.contains("reconcile")), "{:?}", f.warnings);
    }

    #[test]
    fn charges_reconciliation_catches_a_mis_signed_charge() {
        // The regression this guards against: Rounding1 flipped to CR (a
        // credit) but the printed net left as it was for the all-DR case — a
        // stand-in for a charge parsed with the wrong sign (as `.abs()` used
        // to do to every charge, turning a credit into a cost). Obligation
        // minus charges no longer matches the document's own printed net, and
        // — unlike the coarser trades-vs-obligation check — this one is tight
        // enough to catch it even though a rounding line is under ₹1.
        let md = NJ_MD.replace("Rounding1) | 0.24 DR | 0.24 DR", "Rounding1) | 0.24 CR | 0.24 CR");
        let f = parse(&md).unwrap();
        assert!(
            f.warnings.iter().any(|w| w.contains("does not reconcile") && w.contains("net amount")),
            "{:?}",
            f.warnings
        );
    }

    #[test]
    fn scrambled_settlement_number_row_is_not_read_as_a_charge() {
        // docling occasionally scrambles the "Settlement Number" row's cells
        // ("Number | 2024722 | Settlement |" instead of "Settlement Number |
        // 2024722 |"). A label-only check misses it (the first cell is just
        // "Number"), so the settlement number itself was misread as a bogus
        // charge — caught by the charges-reconciliation check above.
        let md = NJ_MD.replace(
            "| Settlement Number | 2526701 |  |",
            "| Number | 2526701 | Settlement |",
        );
        let f = parse(&md).unwrap();
        assert!(
            f.groups[0].charges.iter().all(|c| c.name != "Number"),
            "{:?}",
            f.groups[0].charges
        );
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    }

    #[test]
    fn missing_date_is_an_error() {
        let md = "Contract Note\n\n| ISIN | Security Name/ Symbol | Buy | Sell |\n|---|---|---|---|\n";
        assert!(parse(md).is_err());
    }

    #[test]
    fn looks_like_contract_note_detection() {
        assert!(looks_like_contract_note("CONTRACT NOTE CUM TAX INVOICE"));
        assert!(!looks_like_contract_note("Transaction Report"));
    }

    // --- docling split an ISIN across a stray space in the per-ISIN summary
    //     table's ISIN cell ("INE040A0103 4"), so the whole row was rejected
    //     (no trades). Whitespace is collapsed out before validating. ---
    #[test]
    fn summary_table_isin_with_stray_space_is_recovered() {
        let md = r#"CONTRACT NOTE CUM TAX INVOICE

NJ INDIA INVEST PRIVATE LIMITED

Name of the Client :

SPACE ISIN NAME

Trade Date :

26/06/2025

| Security Description | Security Description | BUY | BUY | BUY | BUY | BUY | SELL | SELL | SELL | SELL | SELL | Net Obligation for ISIN (Before Levies) (Rs)* | Net Obligation for ISIN (Before Levies) (Rs)* |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| ISIN | Security Name/Symbol | Quantity Total BUY | WAP (across exchanges) buy | Broker age per Share | WAP after brokerage | Total BUY Value after brokerage | Quantity Total SELL | WAP (across exchanges) sell | Broker age per Share | WAP after brokerage | Total SELL Value after brokerage | Net Quantity | Net Obligation for ISIN |
| INE040A0103 4 | HDFC BANK LTD./500180 |  |  |  |  |  | 26 | 2000.0000 | 0.7692 | 1999.2308 | 51980.00 | -26 | 51980.00 |
"#;
        let f = parse(md).unwrap();
        let g = &f.groups[0];
        assert_eq!(g.trades.len(), 1, "{:?}", g.trades);
        let t = &g.trades[0];
        assert_eq!(t.action, "sell");
        assert_eq!(t.quantity, 26);
        assert_eq!(t.rate, 20_000_000);
        assert_eq!(t.isin.as_deref(), Some("INE040A01034")); // space collapsed
        assert_eq!(t.symbol, "HDFC BANK LTD.");
    }

    #[test]
    fn clean_isin_collapses_internal_whitespace() {
        assert_eq!(clean_isin("INE040A0103 4"), "INE040A01034");
        assert_eq!(clean_isin("  INE002A01018 "), "INE002A01018");
        assert!(is_isin(&clean_isin("INE040A0103 4")));
    }
}
