//! Parser for tabular broker transaction reports (NJ's "Stocks Transaction
//! Report" and similar): one row per event, with the investor, demat (BOID)
//! and per-row columns on each row. Header-synonym driven, not broker-templated.
//!
//! Reports omit the per-trade charge breakdown regular trades need, so this
//! path is **corporate-action only**:
//! - **Dividend** rows are skipped (cash events, not holdings changes).
//! - **Bonus** rows become groups the app renders as a zero-cost stock receipt
//!   (see `vouchers::trade`), one voucher per investor + scrip + date.
//! - Other **corporate actions** (DE-MERGE / SPLIT / RIGHT ISSUE / …) import as
//!   groups that are **blocked** from rendering (their voucher review is
//!   pending), so nothing is silently dropped.
//! - Any **normal buy/sell** (or other non-corporate-action trade) makes the
//!   whole file **rejected** — import the broker's contract notes for those.
//!
//! Corporate-action rows for the same investor + scrip + date + kind are
//! aggregated into one group (their quantities sum); bonus is booked at zero
//! cost, so its rate/amount are dropped.

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::error::{Error, Result};
use crate::models::TradeLine;
use crate::trades::{value, ParsedTradeFile, ParsedTradeGroup, Sheet};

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
            _ => {}
        }
    }
    c
}

/// A header row must at least name the date, a share identity, a quantity
/// and a price or amount.
fn is_header(c: &Columns) -> bool {
    c.date.is_some()
        && (c.isin.is_some() || c.symbol.is_some() || c.name.is_some())
        && c.qty.is_some()
        && (c.price.is_some() || c.amount.is_some())
}

/// One corporate-action row before it is aggregated into a group.
struct CaRow {
    investor: String,
    demat: Option<String>,
    isin: Option<String>,
    symbol: String,
    security_name: Option<String>,
    exchange: Option<String>,
    order_no: Option<String>,
    date: NaiveDate,
    /// Corporate-action kind as printed (BONUS / DE-MERGE / …).
    kind: String,
    is_bonus: bool,
    qty: i64,
    /// Notional value (paise) and rate (1e-4 rupees) as printed — kept for the
    /// review display of non-bonus actions; dropped (zeroed) for bonus.
    amount: i64,
    rate: i64,
}

/// Scan state shared across a file's sheets.
#[derive(Default)]
struct Acc {
    broker: String,
    rows: Vec<CaRow>,
    skipped_dividends: usize,
    /// Set on the first normal/non-corporate-action trade — rejects the file.
    rejected: Option<String>,
    warnings: Vec<String>,
}

pub fn parse(sheets: &[Sheet]) -> Result<ParsedTradeFile> {
    let mut acc = Acc::default();
    for sheet in sheets {
        parse_sheet(sheet, &mut acc);
    }
    if let Some(reason) = acc.rejected {
        return Err(Error::InvalidInput(reason));
    }

    let mut out = ParsedTradeFile {
        broker: acc.broker,
        groups: Vec::new(),
        skipped_dividends: acc.skipped_dividends,
        warnings: acc.warnings,
    };
    aggregate(acc.rows, &mut out.groups);

    if out.groups.is_empty() && out.skipped_dividends == 0 && out.warnings.is_empty() {
        out.warnings.push(
            "no corporate-action rows recognized — expected a report with date/scrip/qty columns"
                .into(),
        );
    }
    Ok(out)
}

fn parse_sheet(sheet: &Sheet, acc: &mut Acc) {
    // Broker, if the report banner names one.
    if acc.broker.is_empty() {
        for row in sheet.rows.iter().take(6) {
            for cell in row {
                let l = cell.to_lowercase();
                for known in ["zerodha", "groww", "nj india"] {
                    if l.contains(known) {
                        acc.broker = crate::trades::broker_slug(known);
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
        // Non-data rows (section headers, totals, notes) lack a date/quantity
        // and are silently skipped.
        let Some(date) = value::parse_date(&get(row, cols.date)) else { continue };
        let Some(qty) = value::parse_qty(&get(row, cols.qty)) else { continue };
        let price = value::parse_rate(&get(row, cols.price));
        let amt = value::parse_paise(&get(row, cols.amount));

        let nature = get(row, cols.nature);
        let txn_type = get(row, cols.txn_type);
        let type_l = format!("{} {}", nature, txn_type).to_lowercase();

        // Dividends are cash events — never a holdings change.
        if type_l.contains("dividend") {
            acc.skipped_dividends += 1;
            continue;
        }

        let symbol = opt(row, cols.symbol)
            .or_else(|| opt(row, cols.name))
            .or_else(|| opt(row, cols.isin))
            .unwrap_or_default();
        if symbol.is_empty() {
            continue;
        }

        // Only corporate actions are importable from a report; anything else
        // (a normal buy/sell, an off-market/auction transfer) rejects the file.
        if !nature.to_lowercase().contains("corporate action") {
            if acc.rejected.is_none() {
                let label = if txn_type.is_empty() { nature.clone() } else { txn_type.clone() };
                acc.rejected = Some(format!(
                    "this report contains non-corporate-action trades (e.g. {} — {} on {}); the \
                     report import handles corporate actions only. Import the broker's contract \
                     notes for regular buys/sells.",
                    if label.is_empty() { "a normal trade" } else { label.as_str() },
                    symbol,
                    date,
                ));
            }
            continue;
        }

        let kind = if txn_type.is_empty() { nature.clone() } else { txn_type.clone() };
        let is_bonus = crate::trades::is_bonus_line("corporateAction", Some(&kind));

        // Bonus is a free receipt (zero cost); other actions keep their printed
        // notional for the review display only.
        let (amount, rate) = if is_bonus {
            (0, 0)
        } else {
            let amount = amt.map(i64::abs).or_else(|| price.map(|p| (qty.abs() * p + 50) / 100)).unwrap_or(0);
            let rate = price.or_else(|| (qty != 0).then(|| amount * 100 / qty.abs())).unwrap_or(0);
            (amount, rate)
        };

        acc.rows.push(CaRow {
            investor: get(row, cols.investor),
            demat: opt(row, cols.demat).or_else(|| opt(row, cols.ucc)),
            isin: opt(row, cols.isin),
            security_name: opt(row, cols.name),
            exchange: opt(row, cols.exchange),
            order_no: opt(row, cols.order_no),
            symbol,
            date,
            kind,
            is_bonus,
            qty: qty.abs(),
            amount,
            rate,
        });
    }

    if cols.investor.is_none() && !acc.rows.is_empty() {
        acc.warnings
            .push(format!("sheet {}: no investor column — set the investor on review", sheet.name));
    }
}

/// Aggregate corporate-action rows into groups: one per investor + scrip + date
/// + kind (quantities summed). A bonus group is one voucher-to-be.
fn aggregate(rows: Vec<CaRow>, groups: &mut Vec<ParsedTradeGroup>) {
    // Preserve first-seen order for stable output.
    let mut index: HashMap<(String, String, String, NaiveDate, String), usize> = HashMap::new();
    for r in rows {
        let share = r.isin.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&r.symbol);
        let key = (
            r.investor.to_lowercase(),
            r.demat.clone().unwrap_or_default().to_lowercase(),
            share.to_lowercase(),
            r.date,
            r.kind.to_lowercase(),
        );
        match index.get(&key) {
            Some(&gi) => {
                let line = &mut groups[gi].trades[0];
                line.quantity += r.qty;
                line.amount += r.amount;
                // Keep the average notional rate for a merged non-bonus group.
                if !r.is_bonus && line.quantity != 0 {
                    line.rate = line.amount * 100 / line.quantity;
                }
            }
            None => {
                let line = TradeLine {
                    id: 0,
                    isin: r.isin,
                    symbol: r.symbol.clone(),
                    security_name: r.security_name,
                    action: "corporateAction".into(),
                    corporate_action: Some(r.kind.clone()),
                    quantity: r.qty,
                    rate: r.rate,
                    amount: r.amount,
                    exchange: r.exchange,
                    order_no: r.order_no,
                    trade_ref: None,
                    stock_item: r.symbol,
                    dedupe_key: String::new(),
                };
                index.insert(key, groups.len());
                groups.push(ParsedTradeGroup {
                    investor: r.investor,
                    demat: r.demat,
                    trade_date: r.date,
                    contract_no: None,
                    source_kind: "report".into(),
                    trades: vec![line],
                    charges: Vec::new(),
                    net_obligation: None,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(cells: &[&str]) -> Vec<String> {
        cells.iter().map(|s| s.to_string()).collect()
    }

    fn header() -> Vec<String> {
        r(&[
            "Sr. No.", "BOID", "Investor", "Traded UCC", "Trxn Nature", "Trxn Type",
            "Order No", "Order Time", "Trade Date", "Exchange", "ISIN",
            "Scrip code / Symbol", "Scrip", "Qty", "Price (₹)", "Amount (₹)",
            "Brokerage", "STT", "Stamp Duty", "IGST", "CGST", "SGST", "UTGST",
            "Other Charges", "Remarks",
        ])
    }

    /// A corporate-action row (dividend/bonus/de-merge/…) with all-zero charges.
    fn ca(investor: &str, boid: &str, ttype: &str, date: &str, isin: &str, sym: &str, qty: &str, price: &str, amount: &str) -> Vec<String> {
        r(&[
            "1", boid, investor, "1309001", "Corporate Action", ttype, "NA", "NA", date,
            "NSE CASH", isin, sym, sym, qty, price, amount, "0.00", "0.00", "0.00", "0.00",
            "0.00", "0.00", "0.00", "0.00", "NA",
        ])
    }

    fn sheet(rows: Vec<Vec<String>>) -> Sheet {
        let mut all = vec![
            r(&["Transaction Report  : 01-04-2024 To 31-03-2025"]),
            r(&[]),
            r(&["Buy Trades , Corporate Actions (Buy), Off market - IN"]),
            r(&[]),
            header(),
        ];
        all.extend(rows);
        Sheet { name: "Sheet0".into(), rows: all }
    }

    #[test]
    fn bonus_rows_aggregate_and_dividends_skip() {
        // Two Reliance bonus rows for one investor on one date (5 + 1) → one
        // group of 6; a dividend is skipped; a de-merge imports as its own group.
        let f = parse(&[sheet(vec![
            ca("KISHAN NAVIN DESAI", "1309001", "BONUS", "28-10-2024", "INE002A01018", "RELIANCE", "5.0", "1162.2", "5810.99"),
            ca("KISHAN NAVIN DESAI", "1309001", "BONUS", "28-10-2024", "INE002A01018", "RELIANCE", "1.0", "1170.74", "1170.74"),
            ca("KISHAN NAVIN DESAI", "1309001", "Interim Dividend", "12-02-2025", "INE154A01025", "ITC", "97.0", "6.5", "630.5"),
            ca("KISHAN NAVIN DESAI", "1309001", "DE-MERGE", "06-01-2025", "INE379A01028", "ITCHOTELS", "4.0", "597.53", "2390.13"),
        ])])
        .unwrap();
        // A report doesn't name its broker in the banner (only in footer notes);
        // the broker is set on the import preview. Here it's left blank.
        assert_eq!(f.skipped_dividends, 1);
        assert_eq!(f.groups.len(), 2);

        let bonus = f.groups.iter().find(|g| g.trades[0].corporate_action.as_deref() == Some("BONUS")).unwrap();
        assert_eq!(bonus.trades.len(), 1);
        let t = &bonus.trades[0];
        assert_eq!(t.action, "corporateAction");
        assert_eq!(t.quantity, 6); // 5 + 1
        assert_eq!(t.amount, 0); // zero cost
        assert_eq!(t.rate, 0);
        assert_eq!(t.isin.as_deref(), Some("INE002A01018"));
        assert!(crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref()));

        let demerge = f.groups.iter().find(|g| g.trades[0].corporate_action.as_deref() == Some("DE-MERGE")).unwrap();
        assert_eq!(demerge.trades[0].quantity, 4);
        assert!(demerge.trades[0].amount > 0); // notional kept for display
    }

    #[test]
    fn a_normal_trade_rejects_the_whole_file() {
        let mut rows = vec![ca("A", "b", "BONUS", "28-10-2024", "INE002A01018", "RELIANCE", "5", "1000", "5000")];
        rows.push(r(&[
            "2", "b", "A", "1309001", "Normal", "Normal Buy", "1200000039630471", "01:37 PM",
            "24-09-2024", "NSE CASH", "INF769K01JP9", "GOLDETF", "MIRAE ETF", "4065", "73.74",
            "299742.25", "20.00", "0.00", "45.00", "5.45", "0.00", "0.00", "0.00", "0.00", "NSE",
        ]));
        let err = parse(&[sheet(rows)]).unwrap_err().to_string();
        assert!(err.contains("non-corporate-action"), "{err}");
        assert!(err.contains("GOLDETF"), "{err}");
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
