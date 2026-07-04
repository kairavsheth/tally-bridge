//! Parser for tabular broker transaction reports (NJ's "Stocks Transaction
//! Report" and similar): one row per trade, with the investor, demat (BOID)
//! and per-row charge columns on each row. Header-synonym driven, not
//! broker-templated, so other brokers' tabular exports (e.g. Groww) map too.
//!
//! Each row is its own trade group — its charges are independent of every
//! other row. Dividend records (interim/final) are never imported: they are
//! cash events, not holdings changes.
//!
//! **PARKED**: reports turned out not to list every charge, so they can't
//! produce voucher-grade data — `parse_file` no longer routes to this parser
//! (import contract notes instead). The code and its tests are kept intact;
//! revive it by restoring the report branch in `trades::parse_file`. Hence the
//! crate-level dead-code allow below (the parser is only reached from tests).
#![allow(dead_code)]

use crate::error::Result;
use crate::models::{TradeCharge, TradeLine};
use crate::trades::{charges, value, ParsedTradeFile, ParsedTradeGroup, Sheet};

/// Column roles recognized in a report header.
#[derive(Debug, Default)]
struct Columns {
    investor: Option<usize>,
    demat: Option<usize>,
    ucc: Option<usize>,
    nature: Option<usize>,
    txn_type: Option<usize>,
    order_no: Option<usize>,
    date: Option<usize>,
    exchange: Option<usize>,
    isin: Option<usize>,
    symbol: Option<usize>,
    name: Option<usize>,
    qty: Option<usize>,
    price: Option<usize>,
    amount: Option<usize>,
    /// (column, printed header) for each charge column.
    charges: Vec<(usize, String)>,
}

fn map_header(row: &[String]) -> Columns {
    let mut c = Columns::default();
    for (i, cell) in row.iter().enumerate() {
        let h = cell.trim().to_lowercase();
        let h = h.trim_end_matches("(₹)").trim();
        match () {
            _ if h == "investor" || h == "investor name" || h == "client name" => c.investor = Some(i),
            _ if h == "boid" || h.contains("demat") || h == "client id" => c.demat = Some(i),
            _ if h.contains("ucc") => c.ucc = Some(i),
            _ if h.contains("trxn nature") || h.contains("transaction nature") => c.nature = Some(i),
            _ if h.contains("trxn type") || h.contains("transaction type") || h == "type" || h == "buy/sell" => {
                c.txn_type = Some(i)
            }
            _ if h.contains("order no") => c.order_no = Some(i),
            _ if h.contains("trade date") || h == "date" || h == "execution date" => c.date = Some(i),
            _ if h == "exchange" => c.exchange = Some(i),
            _ if h == "isin" => c.isin = Some(i),
            _ if h.contains("symbol") || h.contains("scrip code") => c.symbol = Some(i),
            _ if h == "scrip" || h.contains("scrip name") || h.contains("stock name") || h.contains("security name") => {
                c.name = Some(i)
            }
            _ if h == "qty" || h == "quantity" => c.qty = Some(i),
            _ if h.starts_with("price") || h == "rate" || h.contains("trade price") => c.price = Some(i),
            _ if h.starts_with("amount") || h == "value" || h.contains("net amount") => c.amount = Some(i),
            _ if is_charge_header(h) => c.charges.push((i, cell.trim().to_string())),
            _ => {}
        }
    }
    c
}

fn is_charge_header(h: &str) -> bool {
    [
        "brokerage", "stt", "stamp", "igst", "cgst", "sgst", "utgst", "gst",
        "other charges", "dp charges", "transaction charges", "sebi", "exchange charges",
    ]
    .iter()
    .any(|k| h.contains(k))
}

/// A header row must at least name the date, a share identity, a quantity
/// and a price or amount.
fn is_header(c: &Columns) -> bool {
    c.date.is_some()
        && (c.isin.is_some() || c.symbol.is_some() || c.name.is_some())
        && c.qty.is_some()
        && (c.price.is_some() || c.amount.is_some())
}

pub fn parse(sheets: &[Sheet]) -> Result<ParsedTradeFile> {
    let mut out = ParsedTradeFile::default();
    for sheet in sheets {
        parse_sheet(sheet, &mut out);
    }
    if out.groups.is_empty() && out.skipped_dividends == 0 && out.warnings.is_empty() {
        out.warnings.push(
            "no trade rows recognized — expected a report with date/scrip/qty/price columns".into(),
        );
    }
    Ok(out)
}

fn parse_sheet(sheet: &Sheet, out: &mut ParsedTradeFile) {
    // Broker, if the report banner names one.
    if out.broker.is_empty() {
        for row in sheet.rows.iter().take(6) {
            for cell in row {
                let l = cell.to_lowercase();
                for known in ["zerodha", "groww", "nj india"] {
                    if l.contains(known) {
                        out.broker = crate::trades::broker_slug(known);
                    }
                }
            }
        }
    }

    let Some((header_idx, cols)) = sheet
        .rows
        .iter()
        .enumerate()
        .take(30)
        .map(|(i, r)| (i, map_header(r)))
        .find(|(_, c)| is_header(c))
    else {
        return;
    };

    let get = |row: &[String], i: Option<usize>| -> String {
        i.and_then(|i| row.get(i)).map(|s| s.trim().to_string()).unwrap_or_default()
    };
    let opt = |row: &[String], i: Option<usize>| -> Option<String> {
        Some(get(row, i)).filter(|s| !s.is_empty() && s != "NA")
    };

    for row in sheet.rows.iter().skip(header_idx + 1) {
        let Some(date) = value::parse_date(&get(row, cols.date)) else { continue };
        let (Some(qty), price, amt) = (
            value::parse_qty(&get(row, cols.qty)),
            value::parse_rate(&get(row, cols.price)),
            value::parse_paise(&get(row, cols.amount)),
        ) else {
            continue;
        };

        let nature = get(row, cols.nature);
        let txn_type = get(row, cols.txn_type);
        let type_l = format!("{} {}", nature, txn_type).to_lowercase();
        if type_l.contains("dividend") {
            out.skipped_dividends += 1;
            continue;
        }
        let action = if nature.to_lowercase().contains("normal") || nature.is_empty() {
            if txn_type.to_lowercase().contains("sell") || txn_type.eq_ignore_ascii_case("s") {
                "sell"
            } else if txn_type.to_lowercase().contains("buy") || txn_type.eq_ignore_ascii_case("b") {
                "buy"
            } else if qty < 0 {
                "sell"
            } else {
                "buy"
            }
        } else {
            "corporateAction"
        };

        let amount = amt.map(i64::abs).or_else(|| price.map(|p| (qty.abs() * p + 50) / 100));
        let rate = price.or_else(|| amount.map(|a| a * 100 / qty.abs().max(1)));
        let (Some(amount), Some(rate)) = (amount, rate) else { continue };

        let symbol = opt(row, cols.symbol)
            .or_else(|| opt(row, cols.name))
            .or_else(|| opt(row, cols.isin))
            .unwrap_or_default();
        if symbol.is_empty() {
            continue;
        }

        let mut row_charges = Vec::new();
        for (ci, label) in &cols.charges {
            if let Some(p) = value::parse_paise(&get(row, Some(*ci))) {
                if p != 0 {
                    row_charges.push(TradeCharge {
                        id: 0,
                        kind: charges::charge_kind(label).into(),
                        name: label.clone(),
                        // Keep the printed sign: usually a positive cost, but
                        // a rounding/rebate column can be negative — not
                        // always a debit.
                        amount: p,
                        ledger_guid: None,
                        ledger_name: None,
                    });
                }
            }
        }

        let line = TradeLine {
            id: 0,
            isin: opt(row, cols.isin),
            stock_item: symbol.clone(),
            symbol,
            security_name: opt(row, cols.name),
            action: action.into(),
            corporate_action: (action == "corporateAction").then(|| {
                if txn_type.is_empty() { nature.clone() } else { txn_type.clone() }
            }),
            quantity: qty.abs(),
            rate,
            amount,
            exchange: opt(row, cols.exchange),
            order_no: opt(row, cols.order_no),
            trade_ref: None,
            dedupe_key: String::new(),
        };

        // One row = one group: its charge columns are independent per row.
        out.groups.push(ParsedTradeGroup {
            investor: get(row, cols.investor),
            demat: opt(row, cols.demat).or_else(|| opt(row, cols.ucc)),
            trade_date: date,
            contract_no: None,
            source_kind: "report".into(),
            trades: vec![line],
            charges: row_charges,
            net_obligation: None,
        });
    }

    if cols.investor.is_none() && !out.groups.is_empty() {
        out.warnings
            .push(format!("sheet {}: no investor column — set the investor on review", sheet.name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(cells: &[&str]) -> Vec<String> {
        cells.iter().map(|s| s.to_string()).collect()
    }

    fn nj_sheet() -> Sheet {
        Sheet {
            name: "Sheet0".into(),
            rows: vec![
                r(&["Transaction Report  : 01-04-2024 To 31-03-2025"]),
                r(&[]),
                r(&["Buy Trades , Corporate Action Trades"]),
                r(&[]),
                r(&[
                    "Sr. No.", "BOID", "Investor", "Traded UCC", "Trxn Nature", "Trxn Type",
                    "Order No", "Order Time", "Trade Date", "Exchange", "ISIN",
                    "Scrip code / Symbol", "Scrip", "Qty", "Price (₹)", "Amount (₹)",
                    "Brokerage", "STT", "Stamp Duty", "IGST", "CGST", "SGST", "UTGST",
                    "Other Charges", "Remarks",
                ]),
                r(&[
                    "1", "1206420099993429", "TEST INVESTOR", "1309002", "Corporate Action",
                    "Interim Dividend", "NA", "NA", "21-02-2025", "NSE CASH", "INE199A01012",
                    "PGHL", "PROCTER & GAMBLE HEALTH", "50", "80", "4000", "0.00", "0.00",
                    "0.00", "0.00", "0.00", "0.00", "0.00", "0.00", "Rs. 80.00 PER SHARE",
                ]),
                r(&[
                    "2", "1206420099993530", "SECOND INVESTOR", "1309001", "Normal", "Normal Buy",
                    "1200000039630471", "01:37 PM", "24-09-2024", "NSE CASH", "INF769K01JP9",
                    "GOLDETF", "MIRAE ASSET MUTUAL FUND", "4065", "73.74", "299742.25", "20.00",
                    "0.00", "45.00", "5.45", "0.00", "0.00", "0.00", "0.00", "NSE MARKET TRADES",
                ]),
                r(&[
                    "3", "1206420099993530", "SECOND INVESTOR", "1309001", "Corporate Action",
                    "DE-MERGE", "NA", "NA", "06-01-2025", "NSE CASH", "INE379A01028",
                    "ITCHOTELS", "ITC HOTELS LIMITED", "5", "266.78", "1333.92", "0.00", "0.00",
                    "0.00", "0.00", "0.00", "0.00", "0.00", "0.00", "NA",
                ]),
            ],
        }
    }

    #[test]
    fn parses_rows_into_groups_and_skips_dividends() {
        let f = parse(&[nj_sheet()]).unwrap();
        assert_eq!(f.skipped_dividends, 1);
        assert_eq!(f.groups.len(), 2);

        let buy = &f.groups[0];
        assert_eq!(buy.investor, "SECOND INVESTOR");
        assert_eq!(buy.demat.as_deref(), Some("1206420099993530"));
        assert_eq!(buy.source_kind, "report");
        assert_eq!(buy.trade_date.to_string(), "2024-09-24");
        assert_eq!(buy.trades.len(), 1);
        let t = &buy.trades[0];
        assert_eq!(t.symbol, "GOLDETF");
        assert_eq!(t.isin.as_deref(), Some("INF769K01JP9"));
        assert_eq!(t.action, "buy");
        assert_eq!(t.quantity, 4065);
        assert_eq!(t.rate, 737_400);
        assert_eq!(t.amount, 29_974_225);
        // Nonzero charges only: brokerage, stamp duty, IGST.
        let kinds: Vec<&str> = buy.charges.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(kinds, vec!["brokerage", "stampDuty", "gstIgst"]);
        assert_eq!(buy.charges[0].amount, 2_000);

        let ca = &f.groups[1];
        assert_eq!(ca.trades[0].action, "corporateAction");
        assert_eq!(ca.trades[0].corporate_action.as_deref(), Some("DE-MERGE"));
        assert!(ca.charges.is_empty());
    }

    #[test]
    fn header_must_carry_the_core_columns() {
        let sheet = Sheet {
            name: "x".into(),
            rows: vec![r(&["Date", "Narration", "Amount"]), r(&["01-04-2024", "foo", "12"])],
        };
        let f = parse(&[sheet]).unwrap();
        assert!(f.groups.is_empty());
        assert!(!f.warnings.is_empty());
    }
}
