//! Who is entitled to a corporate action: the holding at the **close of the
//! day before the ex-date**, per godown (demat). Tally books trades on the
//! trade date, and a share bought on or after the ex-date doesn't carry the
//! entitlement, in both the T+2 and T+1 settlement regimes — so a Tally batch
//! snapshot taken *at* the ex-date (its opening balances = the previous
//! day's close) is exactly the entitled holding. Trades this app hasn't pushed
//! yet are folded in on top (buys/receipts add, sells subtract).

use std::collections::BTreeMap;

use chrono::NaiveDate;

use crate::models::{StockBatchBalance, TradeGroupRow};

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Positive Tally quantity of a stock item per godown in a snapshot.
pub fn tally_by_godown(tally: &[StockBatchBalance], stock_item: &str) -> BTreeMap<String, i64> {
    let want = norm(stock_item);
    let mut out = BTreeMap::new();
    for b in tally {
        if b.qty > 0 && norm(&b.stock_item) == want {
            if let Some(g) = b.godown.as_deref().filter(|g| !g.trim().is_empty()) {
                *out.entry(g.to_string()).or_insert(0) += b.qty;
            }
        }
    }
    out
}


/// The entitled holding per godown: Tally's balance at the ex-date (the
/// previous day's close) plus this company's **unpushed** trades dated before
/// the ex-date. `tally_at_ex` is the company snapshot taken at `ex_date`;
/// `pending` the company's pending groups. Godowns with nothing left are
/// dropped.
pub fn entitled(
    stock_item: &str,
    ex_date: NaiveDate,
    tally_at_ex: &[StockBatchBalance],
    pending: &[TradeGroupRow],
) -> BTreeMap<String, i64> {
    let mut by = tally_by_godown(tally_at_ex, stock_item);
    for g in pending {
        if g.deleted || g.tally_voucher_id.is_some() || g.trade_date >= ex_date {
            continue;
        }
        let Some(godown) = g.godown.as_deref().filter(|s| !s.trim().is_empty()) else { continue };
        for t in &g.trades {
            // By the stock item it books to (a line's ISIN may predate a split).
            if norm(&t.stock_item) != norm(stock_item) {
                continue;
            }
            let delta = match t.action.as_str() {
                "buy" => t.quantity,
                "sell" => -t.quantity,
                // Bonus / rights / IPO receipts and gifts received add shares;
                // reallocations are left to their own (later) vouchers.
                "corporateAction"
                    if crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref())
                        || crate::trades::is_priced_receipt_line(&t.action, t.corporate_action.as_deref())
                        || crate::trades::is_gift_in_line(&t.action, t.corporate_action.as_deref()) =>
                {
                    t.quantity
                }
                _ => 0,
            };
            *by.entry(godown.to_string()).or_insert(0) += delta;
        }
    }
    by.retain(|_, q| *q > 0);
    by
}

/// The note for a holding whose Tally quantity changed between the ex-date
/// and now — a split / demerger / merger re-books the lots as they stand when
/// pushed, so movements after the ex-date must be looked at first.
pub fn moved_after(at_ex: i64, now: i64) -> Option<String> {
    (at_ex != now).then(|| {
        format!(
            "Tally's holding changed after the ex-date ({at_ex} then, {now} now) — book this action \
             before later trades of the security"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TradeLine;

    fn bal(item: &str, godown: &str, qty: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some(godown.into()),
            batch: "b".into(),
            acquired: None,
            qty,
            rate: 0,
            value: 0,
        }
    }

    fn group(date: &str, godown: &str, action: &str, qty: i64, pushed: bool) -> TradeGroupRow {
        let json = serde_json::json!({
            "id": 1, "importId": 1, "broker": "nj", "investor": "X", "demat": null,
            "tradeDate": date, "contractNo": null, "sourceKind": "contractNote",
            "company": "C", "brokerLedgerGuid": null, "brokerLedgerName": null,
            "sharesLedgerGuid": null, "sharesLedgerName": null, "etfLedgerGuid": null,
            "etfLedgerName": null, "capitalLedgerGuid": null, "capitalLedgerName": null,
            "parentStockItem": null, "demergerCostBps": null, "splitRatioFrom": null,
            "splitRatioTo": null, "rightIssueRate": null, "suspenseLedgerGuid": null,
            "suspenseLedgerName": null, "stcgLedgerGuid": null, "stcgLedgerName": null,
            "ltcgLedgerGuid": null, "ltcgLedgerName": null, "godown": godown,
            "netObligation": null, "narration": null,
            "tallyVoucherId": if pushed { Some("V") } else { None },
            "deleted": false, "deletedComment": null, "fileName": "a.pdf",
            "importedAt": "2024-10-17T10:00:00", "trades": [], "charges": []
        });
        let mut g: TradeGroupRow = serde_json::from_value(json).unwrap();
        g.trades = vec![TradeLine {
            id: 1,
            isin: Some("INE002A01018".into()),
            symbol: "RELIANCE".into(),
            security_name: None,
            action: action.into(),
            corporate_action: None,
            quantity: qty,
            rate: 0,
            amount: 0,
            exchange: None,
            order_no: None,
            trade_ref: None,
            stock_item_guid: None,
            stock_item: "Reliance Inds".into(),
            dedupe_key: String::new(),
        }];
        g
    }

    #[test]
    fn entitlement_is_the_close_before_ex_plus_unpushed_earlier_trades() {
        let ex: NaiveDate = "2024-10-28".parse().unwrap();
        let tally = vec![bal("Reliance Inds", "Zerodha", 40), bal("Reliance  inds", "Zerodha", 10), bal("Reliance Inds", "NJ", 5)];
        let pending = vec![
            group("2024-10-25", "Zerodha", "buy", 20, false), // before ex: counts
            group("2024-10-28", "Zerodha", "buy", 99, false), // on ex-date: no entitlement
            group("2024-10-25", "NJ", "sell", 5, false),      // sold out before ex
            group("2024-10-20", "Zerodha", "buy", 7, true),   // already in Tally
        ];
        let e = entitled("Reliance Inds", ex, &tally, &pending);
        assert_eq!(e.get("Zerodha"), Some(&70));
        assert_eq!(e.get("NJ"), None);
    }

    #[test]
    fn movement_note_only_when_changed() {
        assert!(moved_after(10, 10).is_none());
        assert!(moved_after(10, 4).unwrap().contains("10 then, 4 now"));
    }
}
