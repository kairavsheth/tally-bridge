//! Broker / depository **holdings report** parsing (pure) — the quantity-only
//! check the trade push gates on (`commands::trade_vouchers`).
//!
//! Broker-agnostic like the contract-note parsers: read the file into string
//! grids (`trades::sheet` — xlsx / xls / csv / tsv / txt), find the header row
//! (one naming a **quantity** column plus an **ISIN**, symbol or security-name
//! column), and keep every row below it that carries an identifier and a
//! whole-number quantity. Every quantity-like column is offered
//! ([`ParsedHoldingReport::qty_columns`]) and the most total-like one is
//! preselected ("Total" / "Current Balance" / "Net" over "Free" / "Available");
//! the user can switch it on the push screen, so a report whose total is split
//! across free / pledged / locked columns still works.
//!
//! **Sections.** One file may hold several investors' holdings (a combined
//! report — NJ's "Investor Wise Scrip Summary" prints an `Investor Name : X`
//! row before each investor's block and a `Sub Total` after it) or exactly one
//! (Groww prints `Name` / `Unique Client Code` above the table; Zerodha's CSV
//! carries no identity at all). The parser splits the rows into
//! [`ReportSection`]s, each with whatever identity the file gives — an
//! investor name and/or a client / demat code — which the push matches to a
//! (company, godown) (`trades::holding_match`). The report's **as-of date** is
//! read from the file ("As on Date: 17-10-2026", "… as on 16-10-2026"), else
//! from the file name.

use std::path::Path;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A parsed report: the header row, the data rows (cells as printed), the
/// column roles, the sections and the as-of date found in the file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedHoldingReport {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub isin_col: Option<usize>,
    pub symbol_col: Option<usize>,
    pub name_col: Option<usize>,
    /// Every column whose header reads like a quantity.
    pub qty_columns: Vec<usize>,
    /// The preselected quantity column.
    pub qty_col: usize,
    /// The rows split per investor / account (always at least one).
    #[serde(default)]
    pub sections: Vec<ReportSection>,
    /// The holdings date printed in the file (or its name), if any.
    #[serde(default)]
    pub as_of: Option<NaiveDate>,
}

/// A contiguous block of report rows belonging to one investor / account.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReportSection {
    /// The investor / account-holder name the file prints, if any.
    pub label: Option<String>,
    /// A client code / UCC / client id / DP or BO id the file prints, if any.
    pub client_code: Option<String>,
    /// Row range `[start, end)` into [`ParsedHoldingReport::rows`].
    pub start: usize,
    pub end: usize,
}

/// One report row reduced to what the match needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportHolding {
    pub index: usize,
    pub isin: Option<String>,
    pub symbol: Option<String>,
    pub name: Option<String>,
    pub qty: i64,
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect::<String>().to_lowercase()
}

fn is_isin_header(h: &str) -> bool {
    norm(h).split_whitespace().any(|w| w == "isin")
}

fn is_symbol_header(h: &str) -> bool {
    let n = norm(h);
    // "Scrip Name" / "Instrument Name" are names, not tickers.
    !n.contains("name")
        && !n.contains("holding")
        && !h.contains('%')
        && ["symbol", "scrip", "instrument", "ticker", "trading symbol", "nse code", "bse code", "scrip code"]
            .iter()
            .any(|k| n == *k || n.starts_with(&format!("{k} ")))
}

fn is_name_header(h: &str) -> bool {
    let n = norm(h);
    ["security", "company", "stock name", "scrip name", "name", "description", "isin name", "instrument name"]
        .iter()
        .any(|k| n.contains(k))
        && !is_isin_header(h)
}

/// Quantity-like header → its preference (higher = more total-like), or None.
fn qty_rank(h: &str) -> Option<u8> {
    let n = norm(h);
    let qtyish = ["qty", "quantity", "balance", "holding", "units", "shares", "bal"]
        .iter()
        .any(|k| n.split_whitespace().any(|w| w == *k || w.starts_with(k)));
    let money_or_share = ["value", "price", "rate", "cost", "amount", "percent", "weight"].iter().any(|k| n.contains(k))
        || h.contains('%');
    if !qtyish || money_or_share {
        return None;
    }
    Some(if n.contains("total") || n.contains("current") || n.contains("net") || n == "quantity" || n == "qty" || n == "qty " {
        3
    } else if n.contains("free") || n.contains("available") || n.contains("long term") {
        1
    } else if n.contains("pledge") || n.contains("lock") || n.contains("discrepan") || n.contains("blocked") || n.contains("pending") {
        0
    } else {
        2
    })
}

/// A cell's whole-number quantity ("1,200", "50.000", "-3"); None if it isn't one.
pub fn parse_qty(cell: &str) -> Option<i64> {
    let s: String = cell.trim().chars().filter(|c| *c != ',' && !c.is_whitespace()).collect();
    if s.is_empty() {
        return None;
    }
    let v: f64 = s.parse().ok()?;
    if !v.is_finite() || (v - v.round()).abs() > 1e-6 {
        return None;
    }
    Some(v.round() as i64)
}

fn looks_like_isin(s: &str) -> bool {
    let s = s.trim();
    s.len() == 12 && s.starts_with("IN") && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// What an identity label names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdKind {
    Name,
    Code,
}

/// Classify a metadata label ("Name", "Investor Name", "Unique Client Code",
/// "Client ID", "DP ID", "BO ID" …).
fn id_label(label: &str) -> Option<IdKind> {
    let n = norm(label).split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty() || n.len() > 40 {
        return None;
    }
    let code = ["client code", "client id", "ucc", "dp id", "bo id", "boid", "demat", "client no", "dp client", "trading code", "account id"];
    if code.iter().any(|k| n.contains(k)) {
        return Some(IdKind::Code);
    }
    let name = ["name", "investor", "account holder", "holder", "client"];
    if name.iter().any(|k| n == *k || n.ends_with(&format!(" {k}")) || n.starts_with(&format!("{k} "))) {
        // Not a column header such as "Stock Name" / "Scrip Name".
        if ["stock", "scrip", "security", "company", "instrument", "fund", "scheme"].iter().any(|w| n.contains(w)) {
            return None;
        }
        return Some(IdKind::Name);
    }
    None
}

/// A "Label : value" (one cell) or "Label | value" (two cells) identity in a
/// row, if the row carries one.
fn row_identity(row: &[String]) -> Option<(IdKind, String)> {
    let cells: Vec<&str> = row.iter().map(|c| c.trim()).filter(|c| !c.is_empty()).collect();
    let first = *cells.first()?;
    if let Some((label, value)) = first.split_once(':') {
        let value = value.trim();
        if let Some(kind) = id_label(label) {
            if !value.is_empty() {
                return Some((kind, value.to_string()));
            }
            if let Some(v) = cells.get(1) {
                return Some((kind, v.to_string()));
            }
        }
    }
    if cells.len() >= 2 {
        if let Some(kind) = id_label(first) {
            return Some((kind, cells[1].to_string()));
        }
    }
    None
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// The first date in `text`: `dd-mm-yyyy` / `dd/mm/yyyy` / `dd.mm.yyyy` /
/// `yyyy-mm-dd` / `dd-Mon-yyyy` / `dd Mon yyyy`.
pub fn find_date(text: &str) -> Option<NaiveDate> {
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ':' || c == '_' || c == '(' || c == ')')
        .filter(|t| !t.is_empty())
        .collect();
    let dmy = |d: &str, m: &str, y: &str| -> Option<NaiveDate> {
        let d: u32 = d.parse().ok()?;
        let y: i32 = y.parse().ok()?;
        let m: u32 = match m.parse() {
            Ok(m) => m,
            Err(_) => MONTHS.iter().position(|mm| m.to_lowercase().starts_with(mm))? as u32 + 1,
        };
        if !(1990..=2100).contains(&y) {
            return None;
        }
        NaiveDate::from_ymd_opt(y, m, d)
    };
    for (i, t) in tokens.iter().enumerate() {
        let t = t.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let parts: Vec<&str> = t.split(['-', '/', '.']).collect();
        if parts.len() == 3 {
            let got = if parts[0].len() == 4 { dmy(parts[2], parts[1], parts[0]) } else { dmy(parts[0], parts[1], parts[2]) };
            if got.is_some() {
                return got;
            }
        }
        if let (Some(m), Some(y)) = (tokens.get(i + 1), tokens.get(i + 2)) {
            if t.chars().all(|c| c.is_ascii_digit()) && m.chars().all(|c| c.is_ascii_alphabetic()) && m.len() >= 3 {
                if let Some(d) = dmy(t, m, y.trim_matches(|c: char| !c.is_ascii_digit())) {
                    return Some(d);
                }
            }
        }
    }
    None
}

/// The as-of date from the rows above the table: a row mentioning "as on" /
/// "as of" / "as at" / "date" first, then any row.
fn date_in(rows: &[Vec<String>]) -> Option<NaiveDate> {
    let texts: Vec<String> = rows.iter().map(|r| r.join(" ")).collect();
    let flagged = texts.iter().filter(|t| {
        let n = t.to_lowercase();
        n.contains("as on") || n.contains("as of") || n.contains("as at") || n.contains("date")
    });
    flagged.chain(texts.iter()).find_map(|t| find_date(t))
}

/// Find the header row, column roles and sections in one grid.
fn parse_grid(grid: &[Vec<String>]) -> Option<ParsedHoldingReport> {
    for (hi, row) in grid.iter().enumerate().take(60) {
        let qty_columns: Vec<usize> = (0..row.len()).filter(|&i| qty_rank(&row[i]).is_some()).collect();
        if qty_columns.is_empty() {
            continue;
        }
        let isin_col = (0..row.len()).find(|&i| is_isin_header(&row[i]));
        let symbol_col = (0..row.len()).find(|&i| !qty_columns.contains(&i) && is_symbol_header(&row[i]));
        let name_col = (0..row.len())
            .find(|&i| !qty_columns.contains(&i) && Some(i) != symbol_col && is_name_header(&row[i]));
        if isin_col.is_none() && symbol_col.is_none() && name_col.is_none() {
            continue;
        }
        let qty_col = *qty_columns.iter().max_by_key(|&&i| (qty_rank(&row[i]).unwrap_or(0), std::cmp::Reverse(i)))?;
        let id_cols: Vec<usize> = [isin_col, symbol_col, name_col].into_iter().flatten().collect();

        // Identity printed above the table applies to the first section.
        let mut head = ReportSection { label: None, client_code: None, start: 0, end: 0 };
        for r in &grid[..hi] {
            match row_identity(r) {
                Some((IdKind::Name, v)) if head.label.is_none() => head.label = Some(v),
                Some((IdKind::Code, v)) if head.client_code.is_none() => head.client_code = Some(v),
                _ => {}
            }
        }

        let mut rows = Vec::new();
        let mut sections = vec![head];
        for r in &grid[hi + 1..] {
            let cell = |i: usize| r.get(i).map(|s| s.trim()).unwrap_or("");
            let has_id = id_cols.iter().any(|&i| !cell(i).is_empty());
            let first = norm(r.iter().find(|c| !c.trim().is_empty()).map(String::as_str).unwrap_or(""));
            if first.starts_with("total") || first.starts_with("grand total") || first.starts_with("sub total") {
                continue;
            }
            // An in-table "Investor Name : X" row opens a new section.
            if !has_id || r.iter().filter(|c| !c.trim().is_empty()).count() <= 2 {
                if let Some((kind, value)) = row_identity(r) {
                    let cur = sections.last_mut().unwrap();
                    let open_new = cur.end > cur.start
                        || match kind {
                            IdKind::Name => cur.label.is_some(),
                            IdKind::Code => cur.client_code.is_some(),
                        };
                    if open_new {
                        sections.push(ReportSection { label: None, client_code: None, start: rows.len(), end: rows.len() });
                    }
                    let cur = sections.last_mut().unwrap();
                    match kind {
                        IdKind::Name => cur.label = Some(value),
                        IdKind::Code => cur.client_code = Some(value),
                    }
                    continue;
                }
            }
            if has_id && qty_columns.iter().any(|&i| parse_qty(cell(i)).is_some()) {
                let mut cells = r.clone();
                cells.resize(row.len().max(r.len()), String::new());
                rows.push(cells);
                sections.last_mut().unwrap().end = rows.len();
            }
        }
        if rows.is_empty() {
            continue;
        }
        sections.retain(|s| s.end > s.start);
        let headers = row.iter().map(|h| h.trim().to_string()).collect();
        return Some(ParsedHoldingReport {
            headers,
            rows,
            isin_col,
            symbol_col,
            name_col,
            qty_columns,
            qty_col,
            sections,
            as_of: date_in(&grid[..hi]),
        });
    }
    None
}

/// Parse a holdings report file. The first sheet with a recognisable table
/// wins; the as-of date falls back to one in the file name.
pub fn parse(path: &Path, bytes: &[u8]) -> Result<ParsedHoldingReport> {
    let sheets = crate::trades::sheet::read_sheets(path, bytes)?;
    let mut report = sheets.iter().find_map(|s| parse_grid(&s.rows)).ok_or_else(|| {
        Error::InvalidInput(
            "no holdings table found — the report needs a header row with a quantity column and an ISIN, \
             symbol or security-name column"
                .into(),
        )
    })?;
    if report.as_of.is_none() {
        report.as_of = path.file_stem().and_then(|s| find_date(&s.to_string_lossy()));
    }
    Ok(report)
}

impl ParsedHoldingReport {
    /// The rows reduced to identifier + quantity in `qty_col` (rows whose
    /// quantity cell is blank count as 0).
    pub fn holdings(&self, qty_col: usize) -> Vec<ReportHolding> {
        let get = |r: &Vec<String>, c: Option<usize>| {
            c.and_then(|i| r.get(i)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        self.rows
            .iter()
            .enumerate()
            .map(|(index, r)| {
                // Some reports put the ISIN in the name column; recover it.
                let isin = get(r, self.isin_col)
                    .filter(|s| looks_like_isin(s))
                    .or_else(|| r.iter().map(|c| c.trim()).find(|c| looks_like_isin(c)).map(str::to_string));
                ReportHolding {
                    index,
                    isin,
                    symbol: get(r, self.symbol_col),
                    name: get(r, self.name_col),
                    qty: r.get(qty_col).and_then(|c| parse_qty(c)).unwrap_or(0),
                }
            })
            .collect()
    }

    /// The sections, or one covering every row for a report stored before
    /// sections existed.
    pub fn sections(&self) -> Vec<ReportSection> {
        if self.sections.is_empty() {
            vec![ReportSection { label: None, client_code: None, start: 0, end: self.rows.len() }]
        } else {
            self.sections.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter().map(|r| r.iter().map(|c| c.to_string()).collect()).collect()
    }

    #[test]
    fn zerodha_style_prefers_a_total_column_and_offers_the_others() {
        let g = grid(&[
            &["Client ID", "AB1234"],
            &[],
            &["Symbol", "ISIN", "Sector", "Quantity Available", "Quantity Pledged (Margin)", "Total Quantity", "Average Price"],
            &["SBIN", "INE062A01020", "Banks", "40", "10", "50", "612.5"],
            &["NIFTYBEES", "INF204KB14I2", "ETF", "1,200", "0", "1,200", "250"],
            &["Total", "", "", "1240", "10", "1250", ""],
        ]);
        let r = parse_grid(&g).unwrap();
        assert_eq!(r.headers[r.qty_col], "Total Quantity");
        assert_eq!(r.qty_columns, vec![3, 4, 5]);
        let h = r.holdings(r.qty_col);
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].isin.as_deref(), h[0].symbol.as_deref(), h[0].qty), (Some("INE062A01020"), Some("SBIN"), 50));
        assert_eq!(h[1].qty, 1200);
        // Switching to the free column.
        assert_eq!(r.holdings(3)[0].qty, 40);
        // The client id above the table identifies the one section.
        assert_eq!(r.sections.len(), 1);
        assert_eq!(r.sections[0].client_code.as_deref(), Some("AB1234"));
    }

    #[test]
    fn depository_style_current_balance_and_name() {
        let g = grid(&[
            &["ISIN", "Security Name", "Current Bal", "Free Bal", "Lock In Bal"],
            &["INE002A01018", "RELIANCE INDUSTRIES LTD", "25.000", "25.000", "0.000"],
        ]);
        let r = parse_grid(&g).unwrap();
        assert_eq!(r.headers[r.qty_col], "Current Bal");
        let h = r.holdings(r.qty_col);
        assert_eq!((h[0].name.as_deref(), h[0].qty), (Some("RELIANCE INDUSTRIES LTD"), 25));
    }

    #[test]
    fn combined_report_splits_into_investor_sections() {
        // NJ's "Investor Wise Scrip Summary" shape (from a real download).
        let g = grid(&[
            &["Stocks Current Holdings Report – Investor Wise Scrip Summary", ""],
            &["As on Date: 17-10-2026", ""],
            &["", "Purchase Amount", "", "Current Value"],
            &["", "₹ 74,96,231", "", "₹ 1,45,00,785"],
            &["Sr. No.", "Scrip Name", "ISIN", "Quantity", "Avg. Purchase Price (₹)", "Cur. Value (₹)", "Scrip Holding(%)"],
            &["Investor Name : Rita Navin Desai", "", "", "", "", "", ""],
            &["1", "YES BANK LTD.", "INE528G01035", "525", "176.2", "9188", "100"],
            &["Sub Total:", "", "", "525", "", "9188", "100"],
            &["Weighted Avg. CAGR : -25.93% , Abs. Return : -90.07%", "", "", "", "", "", ""],
            &["Investor Name : Kishan Navin Desai", "", "", "", "", "", ""],
            &["1", "BAJAJ FINANCE LIMITED..", "INE296A01032", "55", "973.54", "54016", "2.26"],
            &["2", "ITC LIMITED", "INE154A01025", "97", "385.8", "25560", "1.07"],
            &["Sub Total:", "", "", "152", "", "79576", "100"],
        ]);
        let r = parse_grid(&g).unwrap();
        assert_eq!(r.as_of, NaiveDate::from_ymd_opt(2026, 10, 17));
        // "Scrip Holding(%)" is a percentage, not a quantity; "Scrip Name" a name.
        assert_eq!(r.qty_columns, vec![3]);
        assert_eq!((r.symbol_col, r.name_col), (None, Some(1)));
        assert_eq!(r.rows.len(), 3);
        let labels: Vec<_> = r.sections.iter().map(|s| (s.label.as_deref(), s.start, s.end)).collect();
        assert_eq!(labels, vec![(Some("Rita Navin Desai"), 0, 1), (Some("Kishan Navin Desai"), 1, 3)]);
    }

    #[test]
    fn single_investor_statement_reads_name_code_and_date_above_the_table() {
        // Groww's holdings statement shape.
        let g = grid(&[
            &["Name", "Kishan Navin Desai"],
            &["Unique Client Code", "2169990088"],
            &[],
            &["Holdings statement for stocks as on 16-10-2026"],
            &["Summary"],
            &["Invested Value", "85491.1"],
            &["Stock Name", "ISIN", "Quantity", "Average buy price", "Closing value"],
            &["HDFC BANK LTD", "INE040A01034", "6", "743.72", "4373.1"],
        ]);
        let r = parse_grid(&g).unwrap();
        assert_eq!(r.as_of, NaiveDate::from_ymd_opt(2026, 10, 16));
        assert_eq!(r.sections.len(), 1);
        assert_eq!(r.sections[0].label.as_deref(), Some("Kishan Navin Desai"));
        assert_eq!(r.sections[0].client_code.as_deref(), Some("2169990088"));
    }

    #[test]
    fn identity_less_csv_is_one_anonymous_section() {
        // Zerodha console's holdings.csv.
        let g = grid(&[
            &["Instrument", "Qty.", "Avg. cost", "LTP", "Invested", "Cur. val", "P&L"],
            &["BRITANNIA", "5", "3523.4", "4780", "17617", "23900", "6283"],
            &["TCS", "10", "3372.2", "2465", "33722", "24650", "-9072"],
        ]);
        let r = parse_grid(&g).unwrap();
        assert_eq!(r.qty_columns, vec![1]);
        assert_eq!(r.symbol_col, Some(0));
        assert_eq!(r.sections, vec![ReportSection { label: None, client_code: None, start: 0, end: 2 }]);
        assert_eq!(r.as_of, None);
    }

    #[test]
    fn dates_in_text_and_file_names() {
        assert_eq!(find_date("As on Date: 17-10-2026"), NaiveDate::from_ymd_opt(2026, 10, 17));
        assert_eq!(find_date("Stocks_Holdings_Statement_2169990088_16-10-2026"), NaiveDate::from_ymd_opt(2026, 10, 16));
        assert_eq!(find_date("holdings as of 2026-10-15"), NaiveDate::from_ymd_opt(2026, 10, 15));
        assert_eq!(find_date("as on 5 Oct 2026"), NaiveDate::from_ymd_opt(2026, 10, 5));
        assert_eq!(find_date("Stocks_CurHolding_Rpt_1792228228625"), None);
    }

    #[test]
    fn rejects_a_file_without_a_holdings_table() {
        let g = grid(&[&["Date", "Narration", "Amount"], &["2026-01-01", "x", "5"]]);
        assert!(parse_grid(&g).is_none());
    }

    #[test]
    fn quantity_cells() {
        assert_eq!(parse_qty("1,200"), Some(1200));
        assert_eq!(parse_qty("50.000"), Some(50));
        assert_eq!(parse_qty("12.5"), None);
        assert_eq!(parse_qty(""), None);
    }
}
