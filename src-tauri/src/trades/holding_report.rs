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

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A parsed report: the header row, the data rows (cells as printed), and the
/// column roles.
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
    ["symbol", "scrip", "instrument", "ticker", "trading symbol", "nse code", "bse code", "scrip code"]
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
    if !qtyish || n.contains("value") || n.contains("price") || n.contains("rate") || n.contains("cost") || n.contains("amount") {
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

/// Find the header row and column roles in one grid.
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
        let mut rows = Vec::new();
        for r in &grid[hi + 1..] {
            let cell = |i: usize| r.get(i).map(|s| s.trim()).unwrap_or("");
            let has_id = id_cols.iter().any(|&i| !cell(i).is_empty());
            let first = norm(r.iter().find(|c| !c.trim().is_empty()).map(String::as_str).unwrap_or(""));
            if first.starts_with("total") || first.starts_with("grand total") {
                continue;
            }
            if has_id && qty_columns.iter().any(|&i| parse_qty(cell(i)).is_some()) {
                let mut cells = r.clone();
                cells.resize(row.len().max(r.len()), String::new());
                rows.push(cells);
            }
        }
        if rows.is_empty() {
            continue;
        }
        let headers = row.iter().map(|h| h.trim().to_string()).collect();
        return Some(ParsedHoldingReport { headers, rows, isin_col, symbol_col, name_col, qty_columns, qty_col });
    }
    None
}

/// Parse a holdings report file. The first sheet with a recognisable table wins.
pub fn parse(path: &Path, bytes: &[u8]) -> Result<ParsedHoldingReport> {
    let sheets = crate::trades::sheet::read_sheets(path, bytes)?;
    sheets.iter().find_map(|s| parse_grid(&s.rows)).ok_or_else(|| {
        Error::InvalidInput(
            "no holdings table found — the report needs a header row with a quantity column and an ISIN, \
             symbol or security-name column"
                .into(),
        )
    })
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
