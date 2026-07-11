//! Pure stock-holdings projection and FIFO batch allocation for the trade
//! push. Both work over **one company's** data (the command scopes the Tally
//! holdings and trade groups to a company before calling in).
//!
//! Nothing here is persisted — the Tally batch holdings are fetched live and
//! the FIFO plan is recomputed on every load, because adding a missing earlier
//! trade re-orders the allocation.
//!
//! - `project_holdings` powers the **Stock Summary** tab: per
//!   (stock item, godown), Tally's closing qty plus this app's pending net
//!   buys minus net sells = the projected current holding, which the user
//!   eyeballs against the broker's holding report.
//! - `fifo_allocate` powers the **sell** vouchers: each sell line is split
//!   across the oldest batches first, drawing from Tally's opening lots and
//!   from batches this push's own buys create. A sell that can't be covered
//!   marks its group **short** (blocked, never rendered with a wrong batch).

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

use crate::models::{HoldingRow, StockBatchBalance, TradeGroupRow};

/// One draw from a single batch to satisfy (part of) a sell line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchDraw {
    pub batch: String,
    pub mfdon: Option<NaiveDate>,
    pub godown: String,
    pub qty: i64,
    /// Acquisition cost of the drawn quantity in paise (the batch's stored
    /// cost basis, apportioned by quantity) — the cost side of the capital-gains
    /// calculation. Zero for a zero-cost (bonus/gift) lot.
    pub cost: i64,
}

/// FIFO allocations for the sell lines of one company's pending groups, plus
/// the groups that could not be fully covered from known stock.
#[derive(Debug, Default)]
pub struct FifoPlan {
    /// (group_id, line_id) -> the batches this sell line draws from.
    draws: HashMap<(i64, i64), Vec<BatchDraw>>,
    /// Groups with at least one sell that exceeds available batch stock.
    short_groups: HashSet<i64>,
}

impl FifoPlan {
    /// The batch draws for one sell line (empty for a line with no allocation).
    pub fn line_draws(&self, group_id: i64, line_id: i64) -> &[BatchDraw] {
        self.draws.get(&(group_id, line_id)).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether this group has a sell that outruns known stock (blocks it).
    pub fn is_short(&self, group_id: i64) -> bool {
        self.short_groups.contains(&group_id)
    }
}

/// Sort key: oldest acquisition first; undated lots depleted **last**.
fn fifo_key(acquired: Option<NaiveDate>) -> NaiveDate {
    acquired.unwrap_or(NaiveDate::MAX)
}

/// One available lot in the running pool (a Tally opening batch or a batch this
/// push's own buy creates).
#[derive(Clone)]
struct Lot {
    batch: String,
    acquired: Option<NaiveDate>,
    godown: String,
    qty: i64,
    /// Remaining acquisition cost basis of the lot in paise (Tally's
    /// `OPENINGVALUE`, or a buy's cost-of-acquisition incl. deductible charges);
    /// depleted alongside `qty` so each draw carries its cost share.
    value: i64,
}

/// Get-or-create the accumulator row for one (stock item, godown).
fn slot<'a>(
    rows: &'a mut HashMap<(String, String), HoldingRow>,
    item: &str,
    godown: &str,
) -> &'a mut HoldingRow {
    rows.entry((item.to_string(), godown.to_string())).or_insert_with(|| HoldingRow {
        stock_item: item.to_string(),
        godown: godown.to_string(),
        tally_qty: 0,
        net_buy: 0,
        net_sell: 0,
        projected: 0,
    })
}

/// Project current holdings per (stock item, godown) for the godowns that the
/// pending `groups` touch: Tally closing qty + net buys − net sells.
pub fn project_holdings(tally: &[StockBatchBalance], groups: &[TradeGroupRow]) -> Vec<HoldingRow> {
    let godowns: HashSet<&str> = groups.iter().filter_map(|g| g.godown.as_deref()).collect();

    let mut rows: HashMap<(String, String), HoldingRow> = HashMap::new();
    for b in tally {
        let Some(godown) = b.godown.as_deref() else { continue };
        if godowns.contains(godown) {
            slot(&mut rows, &b.stock_item, godown).tally_qty += b.qty;
        }
    }
    for g in groups {
        let Some(godown) = g.godown.as_deref() else { continue };
        for t in &g.trades {
            let row = slot(&mut rows, &t.stock_item, godown);
            match t.action.as_str() {
                "buy" => row.net_buy += t.quantity,
                "sell" => row.net_sell += t.quantity,
                // A bonus receipt adds to the holding (counted like a buy); other
                // corporate actions never render, so they don't project.
                "corporateAction" if crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref()) => {
                    row.net_buy += t.quantity
                }
                _ => {}
            }
        }
    }

    let mut out: Vec<HoldingRow> = rows.into_values().collect();
    for r in &mut out {
        r.projected = r.tally_qty + r.net_buy - r.net_sell;
    }
    out.sort_by(|a, b| a.godown.cmp(&b.godown).then(a.stock_item.cmp(&b.stock_item)));
    out
}

/// Compute FIFO batch draws for every sell line across the company's pending
/// `groups`. Buys add a `"{date} Pur"` batch to the pool (so a later sell can
/// draw from it); sells deplete oldest-first. Processing is chronological
/// (buys before sells on the same date) so a same-day buy feeds a same-day
/// sell.
pub fn fifo_allocate(tally: &[StockBatchBalance], groups: &[TradeGroupRow]) -> FifoPlan {
    // Seed one pool per (stock_item, godown) from Tally's opening batches.
    let mut pool: HashMap<(String, String), Vec<Lot>> = HashMap::new();
    for b in tally {
        let Some(godown) = b.godown.as_deref() else { continue };
        pool.entry((b.stock_item.clone(), godown.to_string()))
            .or_default()
            .push(Lot {
                batch: b.batch.clone(),
                acquired: b.acquired,
                godown: godown.to_string(),
                qty: b.qty.max(0),
                value: b.value.max(0),
            });
    }

    // A flat, chronologically-ordered work list. Buys (0) sort before sells (1)
    // on the same date so a same-day purchase is available to a same-day sale.
    struct Unit<'a> {
        date: NaiveDate,
        is_sell: bool,
        /// Batch-name suffix a receipt creates ("Pur" for a buy, "Bonus" for a
        /// bonus receipt); unused for a sell.
        suffix: &'static str,
        group_id: i64,
        godown: &'a str,
        stock_item: &'a str,
        line_id: i64,
        qty: i64,
        /// Cost basis a receipt (buy) creates for its new lot, in paise —
        /// the trade value plus its deductible charges (folded into cost);
        /// zero for a bonus receipt and unused for a sell.
        value: i64,
    }
    let mut units: Vec<Unit> = Vec::new();
    for g in groups {
        let Some(godown) = g.godown.as_deref() else { continue };
        // A buy lot's cost basis includes the deductible charges folded into it,
        // so a same-day-buy-fed sell computes its gain against the true cost.
        // A malformed custom split just omits the add-on here (render blocks it).
        let split = crate::trades::charge_split::ChargeSplit::compute(g).ok();
        for t in &g.trades {
            let (is_sell, suffix) = match t.action.as_str() {
                "sell" => (true, ""),
                "buy" => (false, "Pur"),
                // A bonus receipt creates a "{date} Bonus" batch a later sell can
                // draw from; other corporate actions never reach the renderer.
                "corporateAction"
                    if crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref()) =>
                {
                    (false, "Bonus")
                }
                _ => continue,
            };
            let value = if t.action == "buy" {
                t.amount + split.as_ref().map(|s| s.line_deductible_total(g, t.id)).unwrap_or(0)
            } else {
                0 // sells don't create a lot; bonus receipts are zero-cost
            };
            units.push(Unit {
                date: g.trade_date,
                is_sell,
                suffix,
                group_id: g.id,
                godown,
                stock_item: &t.stock_item,
                line_id: t.id,
                qty: t.quantity,
                value,
            });
        }
    }
    units.sort_by(|a, b| {
        a.date
            .cmp(&b.date)
            .then(a.is_sell.cmp(&b.is_sell))
            .then(a.group_id.cmp(&b.group_id))
            .then(a.line_id.cmp(&b.line_id))
    });

    let mut plan = FifoPlan::default();
    for u in units {
        let key = (u.stock_item.to_string(), u.godown.to_string());
        if !u.is_sell {
            // A buy/bonus receipt creates a new dated batch available to later
            // sells ("{date} Pur" for a buy, "{date} Bonus" for a bonus).
            pool.entry(key).or_default().push(Lot {
                batch: format!("{} {}", u.date.format("%Y%m%d"), u.suffix),
                acquired: Some(u.date),
                godown: u.godown.to_string(),
                qty: u.qty,
                value: u.value,
            });
            continue;
        }

        let lots = pool.entry(key).or_default();
        // Oldest acquisition first, then by batch name. After a demerger the new
        // batches all carry the demerge date as mfdon (so `acquired` no longer
        // orders them), but their names keep the original acquisition-date prefix
        // — so the batch-name tiebreak restores original-procurement FIFO order.
        lots.sort_by(|a, b| fifo_key(a.acquired).cmp(&fifo_key(b.acquired)).then_with(|| a.batch.cmp(&b.batch)));
        let mut need = u.qty;
        let mut draws = Vec::new();
        for lot in lots.iter_mut() {
            if need == 0 {
                break;
            }
            if lot.qty <= 0 {
                continue;
            }
            let take = lot.qty.min(need);
            // Apportion the lot's remaining cost basis by quantity; the last
            // draw of a lot takes whatever cost is left so a lot's cost is
            // consumed exactly (no rounding drift).
            let cost = if take == lot.qty { lot.value } else { lot.value * take / lot.qty };
            lot.qty -= take;
            lot.value -= cost;
            need -= take;
            draws.push(BatchDraw {
                batch: lot.batch.clone(),
                mfdon: lot.acquired,
                godown: lot.godown.clone(),
                qty: take,
                cost,
            });
        }
        if need > 0 {
            plan.short_groups.insert(u.group_id);
        }
        plan.draws.insert((u.group_id, u.line_id), draws);
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TradeCharge, TradeLine};

    fn bal(item: &str, godown: &str, batch: &str, acquired: Option<&str>, qty: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some(godown.into()),
            batch: batch.into(),
            acquired: acquired.map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap()),
            qty,
            rate: 0,
            value: 0,
        }
    }

    fn bonus_line(id: i64, item: &str, qty: i64) -> TradeLine {
        TradeLine {
            action: "corporateAction".into(),
            corporate_action: Some("BONUS".into()),
            ..line(id, item, "buy", qty)
        }
    }

    fn line(id: i64, item: &str, action: &str, qty: i64) -> TradeLine {
        TradeLine {
            id,
            isin: None,
            symbol: item.into(),
            security_name: None,
            action: action.into(),
            corporate_action: None,
            quantity: qty,
            rate: 1_000_000,
            amount: qty * 10_000, // rate=100.0000 -> amount paise
            exchange: None,
            order_no: None,
            trade_ref: None,
            stock_item: item.into(),
            dedupe_key: String::new(),
        }
    }

    fn group(id: i64, date: &str, godown: Option<&str>, trades: Vec<TradeLine>) -> TradeGroupRow {
        TradeGroupRow {
            id,
            broker: "nj".into(),
            investor: "X".into(),
            demat: None,
            trade_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            contract_no: None,
            source_kind: "contractNote".into(),
            company: Some("Co".into()),
            broker_ledger_guid: None,
            broker_ledger_name: None,
            shares_ledger_guid: None,
            shares_ledger_name: None,
            etf_ledger_guid: None,
            etf_ledger_name: None,
            capital_ledger_guid: None,
            capital_ledger_name: None,
            parent_stock_item: None,
            demerger_cost_bps: None,
            split_ratio_from: None,
            split_ratio_to: None,
            right_issue_rate: None,
            suspense_ledger_guid: None,
            suspense_ledger_name: None,
            stcg_ledger_guid: None,
            stcg_ledger_name: None,
            ltcg_ledger_guid: None,
            ltcg_ledger_name: None,
            godown: godown.map(Into::into),
            net_obligation: None,
            narration: None,
            tally_voucher_id: None,
            deleted: false,
            deleted_comment: None,
            file_name: "f".into(),
            imported_at: chrono::Utc::now().naive_utc(),
            trades,
            charges: Vec::<TradeCharge>::new(),
        }
    }

    #[test]
    fn projects_holdings_over_traded_godowns() {
        let tally = vec![
            bal("SBIN", "NJ", "b1", Some("2020-05-18"), 100),
            bal("INFY", "NJ", "b2", Some("2021-01-01"), 30),
            bal("TCS", "Other", "b3", None, 999), // godown not traded -> excluded
        ];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![
            line(1, "SBIN", "sell", 40),
            line(2, "INFY", "buy", 10),
        ])];
        let rows = project_holdings(&tally, &groups);
        // Only NJ godown rows; sorted by (godown, item): INFY, SBIN.
        assert_eq!(rows.len(), 2);
        let infy = rows.iter().find(|r| r.stock_item == "INFY").unwrap();
        assert_eq!((infy.tally_qty, infy.net_buy, infy.net_sell, infy.projected), (30, 10, 0, 40));
        let sbin = rows.iter().find(|r| r.stock_item == "SBIN").unwrap();
        assert_eq!((sbin.tally_qty, sbin.net_buy, sbin.net_sell, sbin.projected), (100, 0, 40, 60));
        assert!(rows.iter().all(|r| r.stock_item != "TCS"));
    }

    #[test]
    fn fifo_depletes_oldest_first_across_lots() {
        let tally = vec![
            bal("SBIN", "NJ", "old", Some("2020-01-01"), 30),
            bal("SBIN", "NJ", "new", Some("2022-01-01"), 100),
        ];
        // Sell 50: 30 from the old lot, 20 from the new lot.
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(10, "SBIN", "sell", 50)])];
        let plan = fifo_allocate(&tally, &groups);
        assert!(!plan.is_short(1));
        let draws = plan.line_draws(1, 10);
        assert_eq!(draws.len(), 2);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("old", 30));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("new", 20));
    }

    #[test]
    fn same_day_buy_feeds_same_day_sell() {
        // No opening stock; buy 100 then sell 40 on the same date.
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![
            line(1, "SBIN", "buy", 100),
            line(2, "SBIN", "sell", 40),
        ])];
        let plan = fifo_allocate(&[], &groups);
        assert!(!plan.is_short(1));
        let draws = plan.line_draws(1, 2);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].batch, "20250526 Pur");
        assert_eq!(draws[0].qty, 40);
    }

    #[test]
    fn bonus_receipt_adds_to_holdings_and_feeds_a_later_sell() {
        // A bonus of 20 is received, then 50 sold: 30 from opening + 20 bonus.
        let tally = vec![bal("SBIN", "NJ", "old", Some("2020-01-01"), 30)];
        let groups = vec![
            group(1, "2024-10-28", Some("NJ"), vec![bonus_line(1, "SBIN", 20)]),
            group(2, "2025-05-26", Some("NJ"), vec![line(2, "SBIN", "sell", 50)]),
        ];
        // Holdings count the bonus like a buy: 30 + 20 = 50.
        let rows = project_holdings(&tally, &groups);
        let sbin = rows.iter().find(|r| r.stock_item == "SBIN").unwrap();
        assert_eq!((sbin.net_buy, sbin.net_sell, sbin.projected), (20, 50, 0));
        // FIFO draws the bonus batch after the older opening lot.
        let plan = fifo_allocate(&tally, &groups);
        assert!(!plan.is_short(2));
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws.len(), 2);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("old", 30));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("20241028 Bonus", 20));
    }

    #[test]
    fn fifo_tiebreaks_same_mfdon_by_batch_name() {
        // Two demerged lots share the demerge-date mfdon; FIFO must consume the
        // one whose name carries the older original date first (batch-name order).
        let tally = vec![
            bal("ITC", "NJ", "20200710 Demerged ITC 20250113", Some("2025-01-13"), 10),
            bal("ITC", "NJ", "20100812 Demerged ITC 20250113", Some("2025-01-13"), 5),
        ];
        let groups = vec![group(1, "2025-06-01", Some("NJ"), vec![line(1, "ITC", "sell", 12)])];
        let draws = fifo_allocate(&tally, &groups).line_draws(1, 1).to_vec();
        assert_eq!(draws.len(), 2);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("20100812 Demerged ITC 20250113", 5));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("20200710 Demerged ITC 20250113", 7));
    }

    #[test]
    fn shortfall_marks_the_group_short() {
        let tally = vec![bal("SBIN", "NJ", "b1", Some("2020-01-01"), 10)];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "sell", 50)])];
        let plan = fifo_allocate(&tally, &groups);
        assert!(plan.is_short(1));
        // The covered part is still drawn (10 of 50).
        assert_eq!(plan.line_draws(1, 1).iter().map(|d| d.qty).sum::<i64>(), 10);
    }

    #[test]
    fn undated_lots_deplete_last() {
        let tally = vec![
            bal("SBIN", "NJ", "undated", None, 100),
            bal("SBIN", "NJ", "dated", Some("2019-01-01"), 5),
        ];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "sell", 6)])];
        let plan = fifo_allocate(&tally, &groups);
        let draws = plan.line_draws(1, 1);
        // Dated lot (5) first, then 1 from the undated lot.
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("dated", 5));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("undated", 1));
    }
}
