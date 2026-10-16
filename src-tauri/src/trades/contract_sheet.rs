//! Parser for contract notes saved as workbooks — one sheet per trade date
//! (Zerodha's "CONTRACT NOTE CUM TAX INVOICE" .xlsx layout). Each sheet is
//! one trade group: a metadata block (contract no / trade date / client /
//! UCC), a trades table, and a charges summary block whose figures apply to
//! the whole contract.

use crate::error::Result;
use crate::models::{TradeCharge, TradeLine};
use crate::trades::{charges, value, ParsedTradeFile, ParsedTradeGroup, Sheet};

/// A sheet is a contract note if its top rows carry the banner.
pub fn looks_like_contract_note(sheet: &Sheet) -> bool {
    sheet
        .rows
        .iter()
        .take(8)
        .any(|r| r.iter().any(|c| c.to_uppercase().contains("CONTRACT NOTE")))
}

pub fn parse(sheets: &[Sheet]) -> Result<ParsedTradeFile> {
    let mut out = ParsedTradeFile::default();
    for sheet in sheets {
        if !looks_like_contract_note(sheet) {
            out.warnings.push(format!("sheet {}: not a contract note — skipped", sheet.name));
            continue;
        }
        parse_sheet(sheet, &mut out);
    }
    if out.groups.is_empty() && out.warnings.is_empty() {
        out.warnings.push("no contract-note sheets with trades found".into());
    }
    Ok(out)
}

/// The value cell for a `Label:` row — the first non-empty cell after the
/// label column.
fn labelled_value(row: &[String], label_idx: usize) -> Option<String> {
    row.iter().skip(label_idx + 1).find(|c| !c.is_empty()).cloned()
}

fn parse_sheet(sheet: &Sheet, out: &mut ParsedTradeFile) {
    let rows = &sheet.rows;

    if out.broker.is_empty() {
        for row in rows.iter().take(6) {
            for cell in row {
                let slug = crate::trades::broker_slug(cell);
                if ["zerodha", "groww", "nj"].contains(&slug.as_str()) {
                    out.broker = slug;
                    break;
                }
            }
            if !out.broker.is_empty() {
                break;
            }
        }
    }

    let mut contract_no = None;
    let mut trade_date = None;
    let mut client = String::new();
    let mut ucc = None;
    let mut header_row = None;

    for (i, row) in rows.iter().enumerate() {
        for (j, cell) in row.iter().enumerate() {
            let c = cell.to_lowercase();
            if c.starts_with("contract note no") {
                contract_no = labelled_value(row, j);
            } else if c.starts_with("trade date") {
                trade_date = labelled_value(row, j).as_deref().and_then(value::parse_date);
            } else if c.starts_with("name of the client") {
                client = labelled_value(row, j).unwrap_or_default();
            } else if c.starts_with("ucc of client") || c == "ucc" {
                ucc = labelled_value(row, j);
            }
        }
        if is_trade_header(row) {
            header_row = Some(i);
            break; // metadata sits above the table
        }
    }

    let Some(header_row) = header_row else {
        out.warnings.push(format!("sheet {}: no trades table found — skipped", sheet.name));
        return;
    };
    let Some(trade_date) = trade_date else {
        out.warnings.push(format!("sheet {}: no readable trade date — skipped", sheet.name));
        return;
    };

    let header = &rows[header_row];
    let col = |pred: fn(&str) -> bool| header.iter().position(|h| pred(&h.to_lowercase()));
    let c_desc = col(|h| h.contains("security") || h.contains("contract description"));
    let c_side = col(|h| h.contains("buy(b)") || (h.contains("buy") && h.contains("sell")));
    let c_qty = col(|h| h.contains("quantity") || h == "qty");
    let c_exch = col(|h| h == "exchange" || h.starts_with("exchange"));
    let c_rate = col(|h| h.contains("gross rate") || h.contains("trade price"));
    let c_total = col(|h| h.contains("net total"));
    let c_order = col(|h| h.contains("order no"));
    let c_trade_no = col(|h| h.contains("trade no"));

    let (Some(c_desc), Some(c_side), Some(c_qty), Some(c_rate)) = (c_desc, c_side, c_qty, c_rate)
    else {
        out.warnings.push(format!(
            "sheet {}: trades table is missing expected columns — skipped",
            sheet.name
        ));
        return;
    };

    let get = |row: &[String], i: Option<usize>| -> String {
        i.and_then(|i| row.get(i)).cloned().unwrap_or_default()
    };

    let mut lines: Vec<TradeLine> = Vec::new();
    let mut group_charges: Vec<TradeCharge> = Vec::new();
    let mut net_obligation = None;
    let mut obligation = None;

    for row in rows.iter().skip(header_row + 1) {
        let label = row.first().cloned().unwrap_or_default();
        let lower = label.to_lowercase();

        // Charges summary block: `Label (₹) | … | value`. The last numeric
        // cell is the NET TOTAL across segments.
        if !label.is_empty() && row.get(1).map(|c| c.is_empty()).unwrap_or(true) {
            if let Some(paise) = row.iter().skip(1).rev().find_map(|c| value::parse_paise(c)) {
                if charges::is_net_label(&label) {
                    net_obligation = Some(paise);
                    continue;
                }
                if charges::is_obligation_label(&label) {
                    obligation = Some(paise);
                    continue;
                }
                if charges::is_total_label(&label) {
                    continue;
                }
                if lower.contains("charge")
                    || lower.contains("gst")
                    || lower.contains("tax")
                    || lower.contains("stamp")
                    || lower.contains("sebi")
                    || lower.contains("brokerage")
                    || lower.contains("supply")
                {
                    if paise != 0 {
                        let kind = charges::charge_kind(&label).to_string();
                        group_charges.push(TradeCharge {
                            deductible: crate::trades::charge_deductible_default(&kind),
                            split_method: crate::trades::charge_split_default(&kind).into(),
                            split_custom: None,
                            id: 0,
                            kind,
                            name: label.clone(),
                            // This sheet layout prints a cost as *negative*
                            // (subtracted from the proceeds) — the opposite of
                            // our own convention (positive = cost) — so negate
                            // rather than pass through or abs(): a genuine
                            // credit would print positive here and must stay
                            // negative internally, not be flipped to a cost.
                            amount: -paise,
                            ledger_guid: None,
                            ledger_name: None,
                        });
                    }
                    continue;
                }
            }
        }

        // Trade rows: need a side and a quantity. Section separators
        // ("Equity") and blank rows fall through.
        let side = get(row, Some(c_side)).trim().to_uppercase();
        let qty = value::parse_qty(&get(row, Some(c_qty)));
        let rate = value::parse_rate(&get(row, Some(c_rate)));
        let (Some(qty), Some(rate)) = (qty, rate) else { continue };
        if side != "B" && side != "S" {
            continue;
        }
        let desc = get(row, Some(c_desc));
        let (symbol, isin) = split_description(&desc);
        let amount = value::parse_paise(&get(row, c_total))
            .map(i64::abs)
            .unwrap_or_else(|| (qty.abs() * rate + 50) / 100);
        lines.push(TradeLine {
            id: 0,
            isin,
            stock_item_guid: None,
            stock_item: symbol.clone(),
            symbol,
            security_name: None,
            action: if side == "S" { "sell".into() } else { "buy".into() },
            corporate_action: None,
            quantity: qty.abs(),
            rate,
            amount,
            exchange: Some(get(row, c_exch)).filter(|e| !e.is_empty()),
            order_no: Some(get(row, c_order)).filter(|o| !o.is_empty()),
            trade_ref: Some(get(row, c_trade_no)).filter(|t| !t.is_empty()),
            dedupe_key: String::new(),
        });
    }

    if lines.is_empty() {
        out.warnings.push(format!("sheet {}: no trades — skipped", sheet.name));
        return;
    }
    out.groups.push(ParsedTradeGroup {
        investor: client,
        demat: ucc,
        trade_date,
        contract_no,
        trades: lines,
        charges: group_charges,
        net_obligation,
        obligation,
    });
}

fn is_trade_header(row: &[String]) -> bool {
    let joined = row.join(" ").to_lowercase();
    joined.contains("order no") && joined.contains("buy") && joined.contains("quantity")
}

/// "ASIANPAINT-EQ/INE021A01026" -> (symbol, isin).
fn split_description(desc: &str) -> (String, Option<String>) {
    let (sym_part, isin) = match desc.rsplit_once('/') {
        Some((s, i)) => (s, Some(i.trim().to_string()).filter(|x| !x.is_empty())),
        None => (desc, None),
    };
    let symbol = sym_part.split('-').next().unwrap_or(sym_part).trim().to_string();
    (symbol, isin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(cells: &[&str]) -> Vec<String> {
        cells.iter().map(|s| s.to_string()).collect()
    }

    fn sample_sheet() -> Sheet {
        Sheet {
            name: "16-10-2024".into(),
            rows: vec![
                r(&["CONTRACT NOTE CUM TAX INVOICE"]),
                r(&["Zerodha Broking Limited\n #153/154 4th Cross"]),
                r(&["CONTRACT NOTE NO:", "", "", "CNT-24/25-166320619"]),
                r(&["Trade Date:", "", "", "16-10-2024"]),
                r(&["Name of the Client:", "", "", "TEST CLIENT"]),
                r(&["UCC of Client:", "", "", "GX6889"]),
                r(&[
                    "Order No.", "Order Time.", "Trade No.", "Trade Time",
                    "Security/Contract Description", "Buy(B) / Sell(S)", "Quantity",
                    "Exchange", "Gross Rate / Trade Price Per Unit (Rs)",
                    "Brokerage per Unit (Rs)", "Net Rate per Unit (Rs)",
                    "Closing Rate per Unit", "Net Total (Before Levies) (Rs)", "Remarks",
                ]),
                r(&["Equity"]),
                r(&[
                    "1000000035405471", "14:04:58", "5932100", "14:04:58",
                    "ASIANPAINT-EQ/INE021A01026", "S", "5", "NSE", "3076.9", "0", "0", "",
                    "15384.5", "",
                ]),
                r(&[
                    "1729066427748890765", "14:09:08", "26068100", "14:09:08",
                    "JSWINFRA-B/INE880J01026", "B", "50", "BSE", "323.75", "0", "0", "",
                    "-16187.5", "",
                ]),
                r(&[]),
                r(&["", "", "", "", "", "", "", "NCL-Cash", "", "", "NET TOTAL"]),
                r(&["Pay in/Pay out obligation (₹)", "", "", "", "", "", "", "-803", "", "", "-803"]),
                r(&["Taxable value of Supply (Brokerage) (₹)", "", "", "", "", "", "", "-0.01", "", "", "-0.01"]),
                r(&["Exchange transaction charges (₹)", "", "", "", "", "", "", "-1.08", "", "", "-1.08"]),
                r(&["Clearing charges (₹)", "", "", "", "", "", "", "0", "", "", "0"]),
                r(&["CGST (@9% of Brok, SEBI, Trans & Clearing Charges) (₹)", "", "", "", "", "", "", "0", "", "", "0"]),
                r(&["IGST (@18% of Brok, SEBI, Trans & Clearing charges) (₹)", "", "", "", "", "", "", "-0.2", "", "", "-0.2"]),
                r(&["Securities transaction tax (₹)", "", "", "", "", "", "", "-32", "", "", "-32"]),
                r(&["SEBI turnover fees (₹)", "", "", "", "", "", "", "-0.03", "", "", "-0.03"]),
                r(&["Stamp duty (₹)", "", "", "", "", "", "", "-2", "", "", "-2"]),
                r(&["Net amount receivable/(payable) by client (₹)", "", "", "", "", "", "", "-838.32", "", "", "-838.32"]),
            ],
        }
    }

    #[test]
    fn parses_sheet_into_one_group() {
        let f = parse(&[sample_sheet()]).unwrap();
        assert_eq!(f.broker, "zerodha");
        assert_eq!(f.groups.len(), 1);
        let g = &f.groups[0];
        assert_eq!(g.contract_no.as_deref(), Some("CNT-24/25-166320619"));
        assert_eq!(g.investor, "TEST CLIENT");
        assert_eq!(g.demat.as_deref(), Some("GX6889"));
        assert_eq!(g.trade_date.to_string(), "2024-10-16");

        assert_eq!(g.trades.len(), 2);
        assert_eq!(g.trades[0].symbol, "ASIANPAINT");
        assert_eq!(g.trades[0].isin.as_deref(), Some("INE021A01026"));
        assert_eq!(g.trades[0].action, "sell");
        assert_eq!(g.trades[0].quantity, 5);
        assert_eq!(g.trades[0].amount, 1_538_450);
        assert_eq!(g.trades[1].action, "buy");
        assert_eq!(g.trades[1].amount, 1_618_750);

        let kinds: Vec<&str> = g.charges.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["brokerage", "exchangeTxn", "gstIgst", "stt", "sebi", "stampDuty"]
        );
        assert_eq!(g.charges.iter().map(|c| c.amount).sum::<i64>(), 1 + 108 + 20 + 3200 + 3 + 200);
        assert_eq!(g.net_obligation, Some(-83_832));
        assert_eq!(g.obligation, Some(-80_300));
    }

    #[test]
    fn detection() {
        assert!(looks_like_contract_note(&sample_sheet()));
        let plain = Sheet { name: "x".into(), rows: vec![r(&["Transaction Report"])] };
        assert!(!looks_like_contract_note(&plain));
    }
}
