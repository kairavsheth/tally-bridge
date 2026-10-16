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
/// push's own buy / corporate action creates).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Lot {
    batch: String,
    acquired: Option<NaiveDate>,
    godown: String,
    qty: i64,
    /// Remaining acquisition cost basis of the lot in paise (Tally's
    /// `OPENINGVALUE`, or a buy's cost-of-acquisition incl. deductible charges);
    /// depleted alongside `qty` so each draw carries its cost share.
    value: i64,
    /// True for a Tally opening lot, false for one this push creates (a buy,
    /// bonus, or corporate-action receipt). A demerger/split consumes only the
    /// opening lots — matching the renderer, which builds each corporate action
    /// from the raw Tally snapshot — so this push's own buys before it survive.
    from_tally: bool,
}

/// Whole-unit largest-remainder split of `total` across `weights`, summing to
/// `total` exactly (mirrors the renderer's copy in `vouchers::trade`).
fn largest_remainder(total: i64, weights: &[i64]) -> Vec<i64> {
    let sum: i64 = weights.iter().sum();
    if sum <= 0 || total <= 0 {
        return vec![0; weights.len()];
    }
    let mut base: Vec<i64> = weights.iter().map(|w| total * w / sum).collect();
    let mut assigned: i64 = base.iter().sum();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse((total * weights[i]) % sum));
    let mut oi = 0;
    while assigned < total && !order.is_empty() {
        base[order[oi % order.len()]] += 1;
        assigned += 1;
        oi += 1;
    }
    base
}

/// `round(cost × bps / 10000)`, half-up (mirrors the renderer's `apply_bps`).
fn apply_bps(cost: i64, bps: i64) -> i64 {
    (cost * bps + 5000) / 10_000
}

/// A stock-item name reduced for spacing/case-insensitive comparison.
fn norm_item(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The lots a demerger creates from a parent stock's `lots` — the projected
/// analogue of the demerger voucher's inventory (`vouchers::trade::
/// build_demerger`), so a sell after a same-push demerger draws from the new
/// batches the demerger will create, not the parent's now-consumed old ones.
/// Each parent lot keeps its full quantity at a reduced cost (the retained
/// portion) and hands the apportioned quantity + cost to the demerged company;
/// both go into a `"{orig} Demerged {parent} {YYYYMMDD}"` batch dated the
/// demerge date. **Batch naming must stay in lockstep with the renderer.**
struct DemergeResult {
    /// Retained parent lots (parent stock item).
    retained: Vec<Lot>,
    /// Demerged-company lots (the demerged stock item).
    demerged: Vec<Lot>,
}

fn demerge_lots(
    lots: &[Lot],
    parent_item: &str,
    demerged_qty: i64,
    bps: i64,
    date: NaiveDate,
) -> DemergeResult {
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let dem_qtys = largest_remainder(demerged_qty, &weights);
    let new_batch = |orig: &str| format!("{orig} Demerged {parent_item} {}", date.format("%Y%m%d"));
    let mut retained = Vec::new();
    let mut demerged = Vec::new();
    for (i, l) in lots.iter().enumerate() {
        let dq = dem_qtys[i];
        let demerged_cost = if dq > 0 { apply_bps(l.value, bps) } else { 0 };
        retained.push(Lot {
            batch: new_batch(&l.batch),
            acquired: Some(date),
            godown: l.godown.clone(),
            qty: l.qty,
            value: l.value - demerged_cost,
            from_tally: false,
        });
        if dq > 0 {
            demerged.push(Lot {
                batch: new_batch(&l.batch),
                acquired: Some(date),
                godown: l.godown.clone(),
                qty: dq,
                value: demerged_cost,
                from_tally: false,
            });
        }
    }
    DemergeResult { retained, demerged }
}

/// The lots a split creates from a stock's `lots`: the **new total quantity is
/// `round(total × to/from)` over the whole holding**, then distributed across
/// the lots (largest-remainder), never rounded per lot — so 50 shares at 10:1
/// give 5, not 4. A lot whose share rounds to zero is absorbed into the largest
/// lot (its value carried). New lots go into a `"{orig} Split {YYYYMMDD}"` batch
/// dated the split date. The projected analogue of `vouchers::trade::
/// build_split`; **the total-based math and batch naming must stay in lockstep
/// with the renderer.** `None` when the whole holding rounds to zero.
fn split_lots(lots: &[Lot], from: i64, to: i64, date: NaiveDate) -> Option<Vec<Lot>> {
    rescale_lots(lots, from, to, date, "Split")
}

/// The lots a **merger** creates from the merging company's `lots`: the same
/// total-based rescale as a split (`round(total × to/from)`, largest-remainder,
/// zero shares absorbed into the largest lot), each lot keeping its cost, into
/// `"{orig} Merged {old item} {YYYYMMDD}"` batches of the merged-into stock.
/// The projected analogue of `vouchers::trade::build_merger` — **batch naming
/// must stay in lockstep with the renderer.**
fn merge_lots(lots: &[Lot], old_item: &str, from: i64, to: i64, date: NaiveDate) -> Option<Vec<Lot>> {
    rescale_lots(lots, from, to, date, &format!("Merged {old_item}"))
}

/// Shared by split and merger: rescale a holding's lots by old : new on the
/// total, naming each new batch `"{orig} {label} {YYYYMMDD}"`.
fn rescale_lots(lots: &[Lot], from: i64, to: i64, date: NaiveDate, label: &str) -> Option<Vec<Lot>> {
    let total_old: i64 = lots.iter().map(|l| l.qty).sum();
    let total_new = (total_old * to + from / 2) / from;
    if total_new <= 0 {
        return None;
    }
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let new_qtys = largest_remainder(total_new, &weights);
    let absorb = new_qtys.iter().enumerate().max_by_key(|(_, q)| **q).map(|(i, _)| i)?;
    let carried: i64 =
        lots.iter().zip(&new_qtys).filter(|(_, q)| **q == 0).map(|(l, _)| l.value).sum();

    let mut out = Vec::new();
    for (i, l) in lots.iter().enumerate() {
        let nq = new_qtys[i];
        if nq == 0 {
            continue; // absorbed into the largest lot
        }
        out.push(Lot {
            batch: format!("{} {label} {}", l.batch, date.format("%Y%m%d")),
            acquired: Some(date),
            godown: l.godown.clone(),
            qty: nq,
            value: l.value + if i == absorb { carried } else { 0 },
            from_tally: false,
        });
    }
    Some(out)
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

/// Sum a stock item's Tally quantity in one godown (only positive lots).
fn tally_qty_in(tally: &[StockBatchBalance], item: &str, godown: &str) -> i64 {
    let want = norm_item(item);
    tally
        .iter()
        .filter(|b| b.qty > 0 && norm_item(&b.stock_item) == want && b.godown.as_deref() == Some(godown))
        .map(|b| b.qty)
        .sum()
}

/// Project current holdings per (stock item, godown): Tally closing qty + net
/// buys − net sells, with corporate actions folded in the same way the push
/// does (each acts on its group's godown = demat). Bonus and **rights issue**
/// receipts add quantity; a **demerger** adds the demerged company's shares (the
/// parent unchanged); a **split** re-scales the quantity by its ratio, rounded
/// on the **total** holding (so 50 shares at 10:1 give 5, not 4). So the Stock
/// Summary matches the batches the vouchers will create.
pub fn project_holdings(tally: &[StockBatchBalance], groups: &[TradeGroupRow]) -> Vec<HoldingRow> {
    // Every group carries a godown; show those godowns' holdings.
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
        // A demerger creates the demerged company's shares in this godown; the
        // parent's own quantity is unchanged (retained in full).
        if is_all(g, crate::trades::is_demerger_line) {
            let demerged_item = &g.trades[0].stock_item;
            let demerged_qty: i64 = g.trades.iter().map(|t| t.quantity).sum();
            slot(&mut rows, demerged_item, godown).net_buy += demerged_qty;
            continue;
        }
        // A merger replaces the merging company's holding in this godown with
        // the merged-into company's shares (old : new, total-based).
        if is_all(g, crate::trades::is_merger_line) {
            let (Some(from), Some(to), Some(old_item)) =
                (g.split_ratio_from, g.split_ratio_to, g.parent_stock_item.as_deref())
            else {
                continue;
            };
            if from <= 0 || to <= 0 {
                continue;
            }
            let old = tally_qty_in(tally, old_item, godown);
            slot(&mut rows, old_item, godown).net_sell += old;
            slot(&mut rows, &g.trades[0].stock_item, godown).net_buy += (old * to + from / 2) / from;
            continue;
        }
        // A split re-scales this godown's holding by old : new (total-based).
        if is_all(g, crate::trades::is_split_line) {
            let (Some(from), Some(to)) = (g.split_ratio_from, g.split_ratio_to) else { continue };
            if from <= 0 || to <= 0 {
                continue;
            }
            let item = &g.trades[0].stock_item;
            let old = tally_qty_in(tally, item, godown);
            let new = (old * to + from / 2) / from;
            let row = slot(&mut rows, item, godown);
            if new >= old {
                row.net_buy += new - old;
            } else {
                row.net_sell += old - new;
            }
            continue;
        }

        for t in &g.trades {
            let row = slot(&mut rows, &t.stock_item, godown);
            match t.action.as_str() {
                "buy" => row.net_buy += t.quantity,
                "sell" => row.net_sell += t.quantity,
                // Bonus, rights-issue and IPO receipts add quantity like a buy.
                "corporateAction"
                    if crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref())
                        || crate::trades::is_priced_receipt_line(
                            &t.action,
                            t.corporate_action.as_deref(),
                        ) =>
                {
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
                from_tally: true,
            });
    }

    // A flat, chronologically-ordered work list. Within a date, receipts
    // (buys/bonus, phase 0) come first, then corporate actions (phase 1) that
    // transform the opening pool, then sells (phase 2) that draw from the
    // result — so a same-day buy or demerger feeds a same-day sale.
    enum Unit<'a> {
        Receipt {
            date: NaiveDate,
            group_id: i64,
            line_id: i64,
            godown: &'a str,
            stock_item: &'a str,
            qty: i64,
            value: i64,
            suffix: &'static str,
        },
        Sell {
            date: NaiveDate,
            group_id: i64,
            line_id: i64,
            godown: &'a str,
            stock_item: &'a str,
            qty: i64,
        },
        Demerge {
            date: NaiveDate,
            group_id: i64,
            godown: &'a str,
            parent_item: &'a str,
            demerged_item: &'a str,
            demerged_qty: i64,
            bps: i64,
        },
        Split {
            date: NaiveDate,
            group_id: i64,
            godown: &'a str,
            item: &'a str,
            from: i64,
            to: i64,
        },
        Merge {
            date: NaiveDate,
            group_id: i64,
            godown: &'a str,
            old_item: &'a str,
            new_item: &'a str,
            from: i64,
            to: i64,
        },
    }
    impl Unit<'_> {
        fn sort_key(&self) -> (NaiveDate, u8, i64, i64) {
            match self {
                Unit::Receipt { date, group_id, line_id, .. } => (*date, 0, *group_id, *line_id),
                Unit::Demerge { date, group_id, .. }
                | Unit::Split { date, group_id, .. }
                | Unit::Merge { date, group_id, .. } => (*date, 1, *group_id, 0),
                Unit::Sell { date, group_id, line_id, .. } => (*date, 2, *group_id, *line_id),
            }
        }
    }

    let mut units: Vec<Unit> = Vec::new();
    for g in groups {
        // A demerger / split transforms the opening pool for its godown (demat)
        // and emits no per-line lot. Skip if the godown or its inputs are unset
        // (the group blocks at render).
        if is_all(g, crate::trades::is_demerger_line) {
            if let (Some(godown), Some(parent), Some(bps)) = (
                g.godown.as_deref(),
                g.parent_stock_item.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                g.demerger_cost_bps,
            ) {
                let demerged_qty: i64 = g.trades.iter().map(|t| t.quantity).sum();
                units.push(Unit::Demerge {
                    date: g.trade_date,
                    group_id: g.id,
                    godown,
                    parent_item: parent,
                    demerged_item: &g.trades[0].stock_item,
                    demerged_qty,
                    bps,
                });
            }
            continue;
        }
        if is_all(g, crate::trades::is_merger_line) {
            if let (Some(godown), Some(from), Some(to), Some(old_item)) = (
                g.godown.as_deref(),
                g.split_ratio_from,
                g.split_ratio_to,
                g.parent_stock_item.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                if from > 0 && to > 0 {
                    units.push(Unit::Merge {
                        date: g.trade_date,
                        group_id: g.id,
                        godown,
                        old_item,
                        new_item: &g.trades[0].stock_item,
                        from,
                        to,
                    });
                }
            }
            continue;
        }
        if is_all(g, crate::trades::is_split_line) {
            if let (Some(godown), Some(from), Some(to)) =
                (g.godown.as_deref(), g.split_ratio_from, g.split_ratio_to)
            {
                if from > 0 && to > 0 {
                    units.push(Unit::Split {
                        date: g.trade_date,
                        group_id: g.id,
                        godown,
                        item: &g.trades[0].stock_item,
                        from,
                        to,
                    });
                }
            }
            continue;
        }

        let Some(godown) = g.godown.as_deref() else { continue };
        // A buy lot's cost basis includes the deductible charges folded into it,
        // so a same-day-buy-fed sell computes its gain against the true cost.
        // A malformed custom split just omits the add-on here (render blocks it).
        let split = crate::trades::charge_split::ChargeSplit::compute(g).ok();
        for t in &g.trades {
            match t.action.as_str() {
                "sell" => units.push(Unit::Sell {
                    date: g.trade_date,
                    group_id: g.id,
                    line_id: t.id,
                    godown,
                    stock_item: &t.stock_item,
                    qty: t.quantity,
                }),
                "buy" => units.push(Unit::Receipt {
                    date: g.trade_date,
                    group_id: g.id,
                    line_id: t.id,
                    godown,
                    stock_item: &t.stock_item,
                    qty: t.quantity,
                    value: t.amount
                        + split.as_ref().map(|s| s.line_deductible_total(g, t.id)).unwrap_or(0),
                    suffix: "Pur",
                }),
                // A bonus receipt creates a "{date} Bonus" batch a later sell can
                // draw from; other corporate actions never reach the renderer.
                "corporateAction"
                    if crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref()) =>
                {
                    units.push(Unit::Receipt {
                        date: g.trade_date,
                        group_id: g.id,
                        line_id: t.id,
                        godown,
                        stock_item: &t.stock_item,
                        qty: t.quantity,
                        value: 0, // bonus receipts are zero-cost
                        suffix: "Bonus",
                    });
                }
                // A rights-issue / IPO receipt creates a "{date} Right Issue" /
                // "{date} IPO" batch at the subscription / allotment rate a
                // later sell can draw from.
                "corporateAction"
                    if crate::trades::is_priced_receipt_line(
                        &t.action,
                        t.corporate_action.as_deref(),
                    ) =>
                {
                    let rate = g.right_issue_rate.unwrap_or(0);
                    let ipo = crate::trades::is_ipo_line(&t.action, t.corporate_action.as_deref());
                    units.push(Unit::Receipt {
                        date: g.trade_date,
                        group_id: g.id,
                        line_id: t.id,
                        godown,
                        stock_item: &t.stock_item,
                        qty: t.quantity,
                        value: (t.quantity * rate + 50) / 100, // qty × rate → paise
                        suffix: if ipo { "IPO" } else { "Right Issue" },
                    });
                }
                _ => {}
            }
        }
    }
    units.sort_by_key(|u| u.sort_key());

    let mut plan = FifoPlan::default();
    for u in units {
        match u {
            Unit::Receipt { date, godown, stock_item, qty, value, suffix, .. } => {
                // A buy/bonus receipt creates a new dated batch available to
                // later sells ("{date} Pur" for a buy, "{date} Bonus" for a bonus).
                pool.entry((stock_item.to_string(), godown.to_string())).or_default().push(Lot {
                    batch: format!("{} {}", date.format("%Y%m%d"), suffix),
                    acquired: Some(date),
                    godown: godown.to_string(),
                    qty,
                    value,
                    from_tally: false,
                });
            }
            Unit::Demerge { date, godown, parent_item, demerged_item, demerged_qty, bps, .. } => {
                let parent_lots = take_opening_lots(&mut pool, parent_item, godown);
                if parent_lots.is_empty() {
                    continue;
                }
                let res = demerge_lots(&parent_lots, parent_item, demerged_qty, bps, date);
                for l in res.retained {
                    pool.entry((parent_item.to_string(), l.godown.clone())).or_default().push(l);
                }
                for l in res.demerged {
                    pool.entry((demerged_item.to_string(), l.godown.clone())).or_default().push(l);
                }
            }
            Unit::Split { date, godown, item, from, to, .. } => {
                let lots = take_opening_lots(&mut pool, item, godown);
                if lots.is_empty() {
                    continue;
                }
                // A lot that rounds to zero blocks the group in the renderer; the
                // pool is left without those lots (a later sell is then short).
                if let Some(new_lots) = split_lots(&lots, from, to, date) {
                    for l in new_lots {
                        pool.entry((item.to_string(), l.godown.clone())).or_default().push(l);
                    }
                }
            }
            Unit::Merge { date, godown, old_item, new_item, from, to, .. } => {
                let lots = take_opening_lots(&mut pool, old_item, godown);
                if lots.is_empty() {
                    continue;
                }
                if let Some(new_lots) = merge_lots(&lots, old_item, from, to, date) {
                    for l in new_lots {
                        pool.entry((new_item.to_string(), l.godown.clone())).or_default().push(l);
                    }
                }
            }
            Unit::Sell { group_id, line_id, godown, stock_item, qty, .. } => {
                let lots = pool.entry((stock_item.to_string(), godown.to_string())).or_default();
                // Oldest acquisition first, then by batch name. After a demerger
                // the new batches all carry the demerge date as mfdon (so
                // `acquired` no longer orders them), but their names keep the
                // original acquisition-date prefix — so the batch-name tiebreak
                // restores original-procurement FIFO order.
                lots.sort_by(|a, b| {
                    fifo_key(a.acquired).cmp(&fifo_key(b.acquired)).then_with(|| a.batch.cmp(&b.batch))
                });
                let mut need = qty;
                let mut draws = Vec::new();
                for lot in lots.iter_mut() {
                    if need == 0 {
                        break;
                    }
                    if lot.qty <= 0 {
                        continue;
                    }
                    let take = lot.qty.min(need);
                    // Apportion the lot's remaining cost basis by quantity; the
                    // last draw of a lot takes whatever cost is left so a lot's
                    // cost is consumed exactly (no rounding drift).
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
                    plan.short_groups.insert(group_id);
                }
                plan.draws.insert((group_id, line_id), draws);
            }
        }
    }

    plan
}

/// Whether every trade line of a group satisfies `pred` (and the group is
/// non-empty) — used to detect a whole-group corporate action.
fn is_all(g: &TradeGroupRow, pred: fn(&str, Option<&str>) -> bool) -> bool {
    !g.trades.is_empty()
        && g.trades.iter().all(|t| pred(&t.action, t.corporate_action.as_deref()))
}

/// Drain a stock's **opening** (Tally) lots from the pool for one godown (the
/// demat the corporate action is reported for), leaving this push's own created
/// lots in place. Returns the drained lots; a demerger/split consumes only
/// these, matching the renderer.
fn take_opening_lots(pool: &mut HashMap<(String, String), Vec<Lot>>, item: &str, godown: &str) -> Vec<Lot> {
    let want = norm_item(item);
    let keys: Vec<(String, String)> =
        pool.keys().filter(|(it, gd)| norm_item(it) == want && gd == godown).cloned().collect();
    let mut taken = Vec::new();
    for k in keys {
        if let Some(v) = pool.get_mut(&k) {
            let mut keep = Vec::with_capacity(v.len());
            for l in v.drain(..) {
                if l.from_tally && l.qty > 0 {
                    taken.push(l);
                } else {
                    keep.push(l);
                }
            }
            *v = keep;
        }
    }
    taken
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
        ca_line(id, item, qty, "BONUS")
    }

    fn ca_line(id: i64, item: &str, qty: i64, ca: &str) -> TradeLine {
        TradeLine {
            action: "corporateAction".into(),
            corporate_action: Some(ca.into()),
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
            stock_item_guid: None,
            stock_item: item.into(),
            dedupe_key: String::new(),
        }
    }

    fn group(id: i64, date: &str, godown: Option<&str>, trades: Vec<TradeLine>) -> TradeGroupRow {
        TradeGroupRow {
            import_id: 0,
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
            dividend_ledger_guid: None,
            dividend_ledger_name: None,
            godown_guid: None,
            parent_stock_item_guid: None,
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
    fn projects_corporate_action_quantities() {
        // The Stock Summary must fold in every corporate action, not just bonus:
        // a rights issue adds shares, a demerger creates the demerged company's
        // shares (parent unchanged), a split re-scales the quantity.
        let tally = vec![
            bal("ITC", "NJ", "b1", Some("2020-01-01"), 100),
            bal("XYZ", "NJ", "b2", Some("2021-01-01"), 20),
        ];
        let mut dem = group(1, "2025-01-13", Some("NJ"), vec![ca_line(1, "Demerged Co", 50, "DE-MERGE")]);
        dem.parent_stock_item = Some("ITC".into());
        dem.demerger_cost_bps = Some(1000);
        let mut spl = group(2, "2025-02-01", Some("NJ"), vec![ca_line(2, "XYZ", 20, "SPLIT")]);
        spl.split_ratio_from = Some(1);
        spl.split_ratio_to = Some(5);
        let rights = group(3, "2025-03-01", Some("NJ"), vec![ca_line(3, "RCOM", 30, "RIGHT ISSUE")]);

        let rows = project_holdings(&tally, &[dem, spl, rights]);
        let proj = |item: &str| rows.iter().find(|r| r.stock_item == item).map(|r| r.projected);
        assert_eq!(proj("ITC"), Some(100)); // parent retained in full
        assert_eq!(proj("Demerged Co"), Some(50)); // demerged company received
        assert_eq!(proj("XYZ"), Some(100)); // 20 × 5 (1:5 split)
        assert_eq!(proj("RCOM"), Some(30)); // rights issue receipt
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
    fn a_sell_after_a_demerger_draws_from_the_new_batches() {
        // ITC opening lot of 100; a demerger (moving 50 to "Demerged Co") on
        // 2025-01-13 consumes it and re-creates a retained ITC lot in a new
        // batch. A later sell of ITC must draw from that batch, not the
        // now-consumed "20200101 Pur".
        let tally = vec![bal("ITC", "NJ", "20200101 Pur", Some("2020-01-01"), 100)];
        let mut dem = group(1, "2025-01-13", Some("NJ"), vec![ca_line(1, "Demerged Co", 50, "DE-MERGE")]);
        dem.parent_stock_item = Some("ITC".into());
        dem.demerger_cost_bps = Some(1000);
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "ITC", "sell", 30)]);

        let plan = fifo_allocate(&tally, &[dem.clone(), sell]);
        assert!(!plan.is_short(2));
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws.len(), 1);
        assert_eq!(draws[0].batch, "20200101 Pur Demerged ITC 20250113");
        assert_eq!(draws[0].qty, 30);
        // It must NOT touch the pre-demerger batch (Tally has consumed it).
        assert!(draws.iter().all(|d| d.batch != "20200101 Pur"));

        // And a sell of the demerged company draws from its new lot.
        let sell2 = group(3, "2025-06-01", Some("NJ"), vec![line(3, "Demerged Co", "sell", 50)]);
        let plan2 = fifo_allocate(&tally, &[dem, sell2]);
        assert!(!plan2.is_short(3));
        let d2 = plan2.line_draws(3, 3);
        assert_eq!(d2.iter().map(|d| d.qty).sum::<i64>(), 50);
        assert_eq!(d2[0].batch, "20200101 Pur Demerged ITC 20250113");
    }

    #[test]
    fn a_sell_after_a_split_draws_from_the_scaled_batch() {
        // A 1:5 split of 20 units → 100 in a "…Split…" batch; a later 60-unit
        // sell draws from it (the un-split 20 would have been short).
        let tally = vec![bal("XYZ", "NJ", "20210101 Pur", Some("2021-01-01"), 20)];
        let mut spl = group(1, "2025-02-01", Some("NJ"), vec![ca_line(1, "XYZ", 20, "SPLIT")]);
        spl.split_ratio_from = Some(1);
        spl.split_ratio_to = Some(5);
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "XYZ", "sell", 60)]);

        let plan = fifo_allocate(&tally, &[spl, sell]);
        assert!(!plan.is_short(2));
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws[0].batch, "20210101 Pur Split 20250201");
        assert_eq!(draws.iter().map(|d| d.qty).sum::<i64>(), 60);
    }

    #[test]
    fn a_sell_after_a_rights_issue_draws_its_batch() {
        // A rights issue of 40 SBIN @ ₹150, then a sell of 30 in the same push —
        // the sale must draw from the "{date} Right Issue" batch it creates, at
        // the subscription cost basis.
        let mut ri = group(1, "2025-05-26", Some("NJ"), vec![ca_line(1, "SBIN", 40, "RIGHT ISSUE")]);
        ri.right_issue_rate = Some(1_500_000); // ₹150.0000 (1e-4 rupees)
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "SBIN", "sell", 30)]);

        let plan = fifo_allocate(&[], &[ri, sell]);
        assert!(!plan.is_short(2));
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws[0].batch, "20250526 Right Issue");
        assert_eq!(draws.iter().map(|d| d.qty).sum::<i64>(), 30);
        // Cost basis = 30 × ₹150 = ₹4500 = 450000 paise (the subscription rate).
        assert_eq!(draws.iter().map(|d| d.cost).sum::<i64>(), 450_000);
    }

    #[test]
    fn a_sell_after_an_ipo_allotment_draws_its_batch() {
        let mut ipo = group(1, "2025-05-26", Some("NJ"), vec![ca_line(1, "NEWCO", 50, "IPO")]);
        ipo.right_issue_rate = Some(720_000); // ₹72 allotment price
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "NEWCO", "sell", 50)]);
        let plan = fifo_allocate(&[], &[ipo, sell]);
        assert!(!plan.is_short(2));
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws[0].batch, "20250526 IPO");
        assert_eq!(draws.iter().map(|d| d.cost).sum::<i64>(), 360_000);
    }

    #[test]
    fn a_split_rounds_on_the_total_not_per_lot() {
        // Three lots 15 + 15 + 20 = 50 held via one demat; a 10:1 consolidation
        // yields 5 shares on the total — not 6, which per-lot rounding of each
        // 1.5 → 2 would give. So a sell of 5 is covered and 6 is short.
        let tally = vec![
            bal("ABC", "NJ", "20200101 Pur", Some("2020-01-01"), 15),
            bal("ABC", "NJ", "20200601 Pur", Some("2020-06-01"), 15),
            bal("ABC", "NJ", "20210101 Pur", Some("2021-01-01"), 20),
        ];
        let mut spl = group(1, "2025-02-01", Some("NJ"), vec![ca_line(1, "ABC", 50, "SPLIT")]);
        spl.split_ratio_from = Some(10);
        spl.split_ratio_to = Some(1);

        let sell5 = group(2, "2025-06-01", Some("NJ"), vec![line(2, "ABC", "sell", 5)]);
        let plan = fifo_allocate(&tally, &[spl.clone(), sell5]);
        assert!(!plan.is_short(2));
        assert_eq!(plan.line_draws(2, 2).iter().map(|d| d.qty).sum::<i64>(), 5);

        let sell6 = group(3, "2025-06-01", Some("NJ"), vec![line(3, "ABC", "sell", 6)]);
        assert!(fifo_allocate(&tally, &[spl, sell6]).is_short(3));

        // The Stock Summary agrees: 50 → 5.
        let mut spl2 = group(4, "2025-02-01", Some("NJ"), vec![ca_line(4, "ABC", 50, "SPLIT")]);
        spl2.split_ratio_from = Some(10);
        spl2.split_ratio_to = Some(1);
        let rows = project_holdings(&tally, &[spl2]);
        assert_eq!(rows.iter().find(|r| r.stock_item == "ABC").unwrap().projected, 5);
    }

    #[test]
    fn a_same_push_buy_survives_a_later_demerger() {
        // The demerger consumes only the opening (Tally) lot; a buy this push
        // makes before it (which the demerger voucher, built from raw Tally,
        // doesn't touch) stays available. 100 retained + 10 bought = 110.
        let tally = vec![bal("ITC", "NJ", "20200101 Pur", Some("2020-01-01"), 100)];
        let buy = group(1, "2024-12-01", Some("NJ"), vec![line(1, "ITC", "buy", 10)]);
        let mut dem = group(2, "2025-01-13", Some("NJ"), vec![ca_line(2, "Demerged Co", 50, "DE-MERGE")]);
        dem.parent_stock_item = Some("ITC".into());
        dem.demerger_cost_bps = Some(1000);
        let sell = group(3, "2025-06-01", Some("NJ"), vec![line(3, "ITC", "sell", 110)]);

        let plan = fifo_allocate(&tally, &[buy, dem, sell]);
        assert!(!plan.is_short(3));
        let batches: Vec<&str> = plan.line_draws(3, 3).iter().map(|d| d.batch.as_str()).collect();
        assert!(batches.contains(&"20241201 Pur"), "the buy lot survives: {batches:?}");
        assert!(batches.contains(&"20200101 Pur Demerged ITC 20250113"), "retained lot: {batches:?}");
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

    #[test]
    fn merger_replaces_the_pool_and_the_projection() {
        // 10 old → 3 new on 67 HDFC: the merged-into stock gets 20 (15 + 5) in
        // "{orig} Merged HDFC {date}" batches; a later sell draws from them in
        // original-acquisition order.
        let tally = vec![
            bal("HDFC", "NJ", "20190101 Pur", Some("2019-01-01"), 50),
            bal("HDFC", "NJ", "20210101 Pur", Some("2021-01-01"), 17),
        ];
        let mut m = group(1, "2023-07-13", Some("NJ"), vec![ca_line(1, "HDFCBANK", 20, "MERGER")]);
        m.parent_stock_item = Some("HDFC".into());
        m.split_ratio_from = Some(10);
        m.split_ratio_to = Some(3);
        let sell = group(2, "2023-08-01", Some("NJ"), vec![line(2, "HDFCBANK", "sell", 16)]);

        let plan = fifo_allocate(&tally, &[m.clone(), sell.clone()]);
        assert!(!plan.is_short(2));
        let d = plan.line_draws(2, 2);
        assert_eq!((d[0].batch.as_str(), d[0].qty), ("20190101 Pur Merged HDFC 20230713", 15));
        assert_eq!((d[1].batch.as_str(), d[1].qty), ("20210101 Pur Merged HDFC 20230713", 1));

        let rows = project_holdings(&tally, &[m]);
        let proj = |item: &str| rows.iter().find(|r| r.stock_item == item).map(|r| r.projected);
        assert_eq!(proj("HDFC"), Some(0));
        assert_eq!(proj("HDFCBANK"), Some(20));
    }
}
