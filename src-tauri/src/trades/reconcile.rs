//! Format-independent reconciliation of a parsed contract note.
//!
//! Every parser (XML / workbook / CSV / Markdown / PDF→Markdown) and the
//! Claude Code fallback (`ai_fix`) produce the same `ParsedTradeFile`; this
//! module checks it thoroughly before anything can be imported:
//!
//! - **Completeness**: broker, investor, contract number, trade date, at
//!   least one trade; every line a plain buy/sell (corporate actions, IPO and
//!   off-market are parked) with a symbol, positive quantity/rate/amount and a
//!   well-formed ISIN.
//! - **Line arithmetic**: `quantity × rate ≈ amount` (within the rounding a
//!   printed 2-dp WAP allows).
//! - **Trades vs obligation**: Σsells − Σbuys = the printed pay-in/pay-out
//!   obligation (±₹1 — two independently rounded figures).
//! - **Charges vs net**: obligation − Σcharges = the printed net
//!   receivable/(payable) (±5 paise — the same table's own arithmetic, so a
//!   mis-signed or misread charge shows); without a printed obligation the
//!   trades stand in for it (±₹1).
//!
//! Parser warnings (a skipped sheet, an unreadable date, …) are issues too: a
//! skipped section means trades may be missing.

use chrono::{Local, NaiveDate};

use super::{ParsedTradeFile, ParsedTradeGroup};

/// One reconciliation problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub message: String,
    /// An arithmetic mismatch (vs a missing/invalid field).
    pub figures: bool,
}

impl Issue {
    fn field(message: String) -> Self {
        Self { message, figures: false }
    }
    fn figures(message: String) -> Self {
        Self { message, figures: true }
    }
}

/// Trades vs the printed obligation: two independently rounded figures.
const OBLIGATION_TOLERANCE: i64 = 100;
/// Obligation − charges vs net: the same table's own arithmetic.
const NET_TOLERANCE: i64 = 5;

/// All issues in a parsed file (empty = reconciled).
pub fn check(file: &ParsedTradeFile) -> Vec<Issue> {
    check_as_of(file, Local::now().date_naive())
}

fn check_as_of(file: &ParsedTradeFile, today: NaiveDate) -> Vec<Issue> {
    let mut out: Vec<Issue> = file.warnings.iter().map(|w| Issue::field(w.clone())).collect();
    if file.broker.trim().is_empty() {
        out.push(Issue::field("the broker is not identified".into()));
    }
    if file.groups.is_empty() {
        out.push(Issue::field("no contract notes with trades found".into()));
    }
    for (i, g) in file.groups.iter().enumerate() {
        let label = group_label(g, i, file.groups.len());
        check_group(g, &label, today, &mut out);
        if let Some(no) = g.contract_no.as_deref().map(norm).filter(|n| !n.is_empty()) {
            if file.groups[..i].iter().any(|o| o.contract_no.as_deref().map(norm).as_deref() == Some(&no)) {
                out.push(Issue::field(format!("{label}: contract number repeats within the file")));
            }
        }
    }
    out
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<String>().to_lowercase()
}

fn group_label(g: &ParsedTradeGroup, i: usize, n: usize) -> String {
    match g.contract_no.as_deref().filter(|c| !c.trim().is_empty()) {
        Some(no) => format!("contract {no}"),
        None if n > 1 => format!("contract #{} ({})", i + 1, g.trade_date),
        None => format!("contract of {}", g.trade_date),
    }
}

fn rupees(paise: i64) -> String {
    format!("₹{:.2}", paise as f64 / 100.0)
}

fn check_group(g: &ParsedTradeGroup, label: &str, today: NaiveDate, out: &mut Vec<Issue>) {
    if g.investor.trim().is_empty() {
        out.push(Issue::field(format!("{label}: investor (client name) not found")));
    }
    if g.contract_no.as_deref().map(str::trim).unwrap_or("").is_empty() {
        out.push(Issue::field(format!("{label}: contract note number not found")));
    }
    if g.trade_date > today {
        out.push(Issue::field(format!("{label}: trade date {} is in the future", g.trade_date)));
    }
    if g.trades.is_empty() {
        out.push(Issue::field(format!("{label}: no trades")));
    }

    for (j, t) in g.trades.iter().enumerate() {
        let name = if t.symbol.trim().is_empty() { format!("line {}", j + 1) } else { t.symbol.clone() };
        if t.symbol.trim().is_empty() {
            out.push(Issue::field(format!("{label}: line {} has no security", j + 1)));
        }
        if t.action != "buy" && t.action != "sell" {
            out.push(Issue::field(format!(
                "{label}: {name} is not a plain buy/sell ({}) — corporate actions, IPO and \
                 off-market transfers are not imported",
                t.corporate_action.as_deref().unwrap_or(&t.action)
            )));
            continue;
        }
        if let Some(isin) = t.isin.as_deref() {
            if !is_isin(isin) {
                out.push(Issue::field(format!("{label}: {name} has a malformed ISIN '{isin}'")));
            }
        }
        if t.quantity <= 0 || t.rate <= 0 || t.amount <= 0 {
            out.push(Issue::figures(format!(
                "{label}: {name} has a zero/negative quantity, rate or amount"
            )));
            continue;
        }
        // rate is 1e-4 rupees, so qty × rate / 100 is paise. A WAP printed to
        // 2 dp is off by up to half a paisa per unit.
        let expected = (t.quantity as i128 * t.rate as i128 + 50) / 100;
        let tolerance = (t.quantity / 2 + 2) as i128;
        if (expected - t.amount as i128).abs() > tolerance {
            out.push(Issue::figures(format!(
                "{label}: {name} quantity {} × rate {:.4} = {} does not match its amount {}",
                t.quantity,
                t.rate as f64 / 10_000.0,
                rupees(expected as i64),
                rupees(t.amount)
            )));
        }
    }

    for c in &g.charges {
        if c.name.trim().is_empty() {
            out.push(Issue::field(format!("{label}: a charge has no label")));
        }
    }

    let traded: i64 = g
        .trades
        .iter()
        .map(|t| match t.action.as_str() {
            "sell" => t.amount,
            "buy" => -t.amount,
            _ => 0,
        })
        .sum();
    let charge_total: i64 = g.charges.iter().map(|c| c.amount).sum();

    if let Some(obl) = g.obligation {
        if (traded - obl).abs() > OBLIGATION_TOLERANCE {
            out.push(Issue::figures(format!(
                "{label}: trades (sells − buys = {}) do not reconcile with the printed pay-in/pay-out \
                 obligation ({})",
                rupees(traded),
                rupees(obl)
            )));
        }
    }
    match (g.obligation, g.net_obligation) {
        (_, None) => out.push(Issue::figures(format!(
            "{label}: the net amount receivable/(payable) was not found — the charges cannot be verified"
        ))),
        (Some(obl), Some(net)) => {
            if (obl - charge_total - net).abs() > NET_TOLERANCE {
                out.push(Issue::figures(format!(
                    "{label}: obligation ({}) minus charges ({}) is {}, which does not reconcile with \
                     the printed net amount ({})",
                    rupees(obl),
                    rupees(charge_total),
                    rupees(obl - charge_total),
                    rupees(net)
                )));
            }
        }
        (None, Some(net)) => {
            if (traded - charge_total - net).abs() > OBLIGATION_TOLERANCE {
                out.push(Issue::figures(format!(
                    "{label}: trades ({}) minus charges ({}) is {}, which does not reconcile with the \
                     printed net amount ({})",
                    rupees(traded),
                    rupees(charge_total),
                    rupees(traded - charge_total),
                    rupees(net)
                )));
            }
        }
    }
}

/// ISO 6166 shape: 2 letters, 9 alphanumerics, 1 check digit.
fn is_isin(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..11].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && b[11].is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TradeCharge, TradeLine};

    fn line(action: &str, qty: i64, rate: i64, amount: i64) -> TradeLine {
        TradeLine {
            isin: Some("INE021A01026".into()),
            amount,
            ..crate::test_support::trade_line(0, "ASIANPAINT", action, qty, rate)
        }
    }

    fn charge(amount: i64) -> TradeCharge {
        TradeCharge {
            id: 0,
            kind: "stt".into(),
            name: "STT".into(),
            amount,
            ledger_guid: None,
            ledger_name: None,
            deductible: false,
            split_method: "proportional".into(),
            split_custom: None,
        }
    }

    fn file(g: ParsedTradeGroup) -> ParsedTradeFile {
        ParsedTradeFile { broker: "zerodha".into(), groups: vec![g], warnings: vec![] }
    }

    fn good() -> ParsedTradeGroup {
        ParsedTradeGroup {
            investor: "TEST".into(),
            demat: Some("GX1".into()),
            trade_date: NaiveDate::from_ymd_opt(2024, 10, 16).unwrap(),
            contract_no: Some("CNT-1".into()),
            // sell 5 @ 3076.90 = 15384.50; buy 50 @ 323.75 = 16187.50
            trades: vec![line("sell", 5, 30_769_000, 1_538_450), line("buy", 50, 3_237_500, 1_618_750)],
            charges: vec![charge(3_200), charge(332)],
            obligation: Some(-80_300),
            net_obligation: Some(-83_832),
        }
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
    }

    #[test]
    fn a_consistent_note_reconciles() {
        assert_eq!(check_as_of(&file(good()), today()), vec![]);
    }

    #[test]
    fn net_mismatch_is_caught_even_for_a_sub_rupee_charge() {
        let mut g = good();
        g.charges[1].amount = -332; // mis-signed
        let issues = check_as_of(&file(g), today());
        assert!(issues.iter().any(|i| i.figures && i.message.contains("net amount")), "{issues:?}");

        // A 0.24 rounding credit read as a cost (as `.abs()` used to do): the
        // trades-vs-obligation check can't see it, the net check must.
        let mut g = good();
        g.charges.push(charge(-24));
        g.net_obligation = Some(-83_832 + 24);
        assert_eq!(check_as_of(&file(g.clone()), today()), vec![]);
        g.charges.last_mut().unwrap().amount = 24;
        let issues = check_as_of(&file(g), today());
        assert!(issues.iter().any(|i| i.figures && i.message.contains("net amount")), "{issues:?}");
    }

    #[test]
    fn obligation_and_line_mismatch_are_caught() {
        let mut g = good();
        g.trades[1].amount = 1_000_000;
        let issues = check_as_of(&file(g), today());
        assert!(issues.iter().any(|i| i.message.contains("pay-in/pay-out")), "{issues:?}");
        assert!(issues.iter().any(|i| i.message.contains("does not match its amount")), "{issues:?}");
    }

    #[test]
    fn missing_fields_and_corporate_actions_are_issues() {
        let mut g = good();
        g.investor = " ".into();
        g.contract_no = None;
        g.net_obligation = None;
        g.trades.push(TradeLine {
            action: "corporateAction".into(),
            corporate_action: Some("BONUS".into()),
            ..line("buy", 1, 0, 0)
        });
        let issues = check_as_of(&file(g), today());
        let text: Vec<&str> = issues.iter().map(|i| i.message.as_str()).collect();
        assert!(text.iter().any(|m| m.contains("investor")), "{text:?}");
        assert!(text.iter().any(|m| m.contains("contract note number")), "{text:?}");
        assert!(text.iter().any(|m| m.contains("not a plain buy/sell")), "{text:?}");
        assert!(text.iter().any(|m| m.contains("net amount")), "{text:?}");
    }

    #[test]
    fn net_without_obligation_falls_back_to_trades() {
        let mut g = good();
        g.obligation = None;
        assert_eq!(check_as_of(&file(g.clone()), today()), vec![]);
        g.net_obligation = Some(-90_000);
        assert!(!check_as_of(&file(g), today()).is_empty());
    }

    #[test]
    fn parser_warnings_and_future_dates_are_issues() {
        let mut f = file(good());
        f.warnings.push("sheet 2: no readable trade date — skipped".into());
        f.groups[0].trade_date = NaiveDate::from_ymd_opt(2030, 1, 1).unwrap();
        let issues = check_as_of(&f, today());
        assert_eq!(issues.len(), 2, "{issues:?}");
    }

    #[test]
    fn isin_shape() {
        assert!(is_isin("INE021A01026"));
        assert!(is_isin("INF204KB14I2"));
        assert!(!is_isin("INE021A0102"));
        assert!(!is_isin("ine021a01026"));
    }
}
