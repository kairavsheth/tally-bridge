//! Pure FIFO **replay** of one company's trade groups over a Tally batch
//! snapshot — the single source of truth for the trade push's batch
//! allocations, corporate-action lots, batch names and projected holdings.
//!
//! The command layer picks a **replay start** `D` (the earliest pending
//! group's date), fetches Tally's batch snapshot as of `D` (the opening of
//! `D` = every voucher before it, ours and the user's), and replays **every**
//! active group dated on/after `D` — already-pushed ones too — in strict
//! chronological order. So a missing earlier trade imported late re-orders
//! the FIFO consumption of everything after it: the pushed vouchers whose
//! allocation changed are re-booked (ALTERed via their stable REMOTEID) by
//! `commands::trade_vouchers`. Nothing here is persisted; the plan is
//! recomputed on every load.
//!
//! Within a date the order is: **corporate actions** (they act on the holding
//! at the close before their ex-date — the entitlement rule of the corporate
//! actions module — so a trade on the ex-date is never re-scaled), then
//! **receipts** (buys, bonus / rights / IPO allotments, gifts received), then
//! **sells** and gifts given (so a
//! same-day buy feeds a same-day sale); ties by group id, then line id.
//!
//! - **Receipts** create a dated batch `"{YYYYMMDD} Pur"` / `"… Bonus"` /
//!   `"… Right Issue"` / `"… IPO"`. When one (stock item, godown, date, kind)
//!   receives lots at **different costs** — different rates, or different
//!   contract notes whose charges differ — each gets its own batch with an
//!   alphabetic date suffix (`"20261017a Pur"`, `"20261017b Pur"`) so Tally
//!   never averages their cost. One lot at one cost keeps the plain name.
//!   A **gift received** keeps each donor lot apart, at the donor's cost, in
//!   `"{donor batch} {YYYYMMDD} Gift"` (the donor's acquisition date first).
//! - **Sells** deplete lots FIFO by acquisition date (the `YYYYMMDD` prefix
//!   of the batch name — which a split / demerger / merger batch keeps from
//!   the original lot — else `MFDON`), then batch name. A sell that outruns
//!   the pool marks its group **short** (blocked, never rendered wrong).
//! - **Demerger / split / merger** consume every lot of the stock held in the
//!   group's godown *at that point of the replay* (snapshot lots and lots our
//!   own earlier groups created alike) and create the new lots; the consumed
//!   lots are handed to the renderer (`ca_lots`), so the voucher and the
//!   replay can never disagree.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

use crate::models::{StockBatchBalance, TradeGroupRow};
use crate::trades::holding_period::{self, InstrumentClass};

/// One draw from a single batch to satisfy (part of) a sell line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchDraw {
    pub batch: String,
    pub mfdon: Option<NaiveDate>,
    pub godown: String,
    pub qty: i64,
    /// Acquisition cost of the drawn quantity in paise (the lot's cost basis,
    /// apportioned by quantity) — the cost side of the capital-gains
    /// calculation. Zero for a zero-cost (bonus/gift) lot.
    pub cost: i64,
}

/// A holding key: (normalised stock item, godown).
pub type HoldingKey = (String, String);

/// One quantity movement the replay applied, for holdings-at-a-date.
#[derive(Debug, Clone)]
struct QtyEvent {
    date: NaiveDate,
    group_id: i64,
    key: HoldingKey,
    delta: i64,
}

/// The result of a replay: per-line batch draws and receipt batch names, the
/// lots each corporate action acted on, the groups that ran short, and the
/// quantity timeline behind [`FifoPlan::holdings_at`].
#[derive(Debug, Default)]
pub struct FifoPlan {
    /// (group_id, line_id) -> the batches this sell line draws from.
    draws: HashMap<(i64, i64), Vec<BatchDraw>>,
    /// Groups with at least one sell that exceeds available batch stock.
    short_groups: HashSet<i64>,
    /// (group_id, line_id) -> the batch a receipt line creates.
    receipt_batches: HashMap<(i64, i64), String>,
    /// group_id -> the lots a demerger / split / merger consumes.
    ca_lots: HashMap<i64, Vec<StockBatchBalance>>,
    /// Snapshot quantity per key (raw, negatives included).
    baseline: HashMap<HoldingKey, i64>,
    events: Vec<QtyEvent>,
    /// group_id -> the holdings it moves.
    touched: HashMap<i64, HashSet<HoldingKey>>,
    /// Normalised stock item -> display name (first seen).
    names: HashMap<String, String>,
    /// Normalised stock item -> instrument class override.
    classes: HashMap<String, InstrumentClass>,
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

    /// The batch name a receipt line creates (with its same-day cost suffix).
    pub fn receipt_batch(&self, group_id: i64, line_id: i64) -> Option<&str> {
        self.receipt_batches.get(&(group_id, line_id)).map(String::as_str)
    }

    /// The lots a demerger / split / merger group acts on (empty when the
    /// stock wasn't held in its godown at that point, or its inputs are unset).
    pub fn ca_lots(&self, group_id: i64) -> &[StockBatchBalance] {
        self.ca_lots.get(&group_id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The holdings a group moves, as (display stock item, godown).
    pub fn touched(&self, group_id: i64) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self
            .touched
            .get(&group_id)
            .into_iter()
            .flatten()
            .map(|(item, godown)| (self.display(item).to_string(), godown.clone()))
            .collect();
        v.sort();
        v
    }

    /// Display name of a normalised stock item.
    pub fn display<'a>(&'a self, norm: &'a str) -> &'a str {
        self.names.get(norm).map(String::as_str).unwrap_or(norm)
    }

    /// Every key the snapshot or the replay knows, as (display item, godown).
    pub fn keys(&self) -> Vec<(String, String)> {
        let mut set: HashSet<&HoldingKey> = self.baseline.keys().collect();
        set.extend(self.events.iter().map(|e| &e.key));
        let mut v: Vec<(String, String)> =
            set.into_iter().map(|(i, g)| (self.display(i).to_string(), g.clone())).collect();
        v.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        v
    }

    /// Projected quantity of (stock item, godown) at the close of `as_of`
    /// (`None` = after every replayed group), counting only the groups
    /// `include` accepts (snapshot quantity always counts).
    pub fn qty_at(
        &self,
        item: &str,
        godown: &str,
        as_of: Option<NaiveDate>,
        include: impl Fn(i64) -> bool,
    ) -> i64 {
        let key = (norm_item(item), godown.to_string());
        let base = self.baseline.get(&key).copied().unwrap_or(0);
        base + self
            .events
            .iter()
            .filter(|e| e.key == key && as_of.map_or(true, |d| e.date <= d) && include(e.group_id))
            .map(|e| e.delta)
            .sum::<i64>()
    }

    /// Snapshot (replay-start) quantity of (stock item, godown).
    pub fn baseline_qty(&self, item: &str, godown: &str) -> i64 {
        self.baseline.get(&(norm_item(item), godown.to_string())).copied().unwrap_or(0)
    }

    /// Set the per-stock-item instrument class overrides (by stock item name).
    pub fn set_instrument_classes(&mut self, classes: HashMap<String, InstrumentClass>) {
        self.classes = classes.into_iter().map(|(k, v)| (norm_item(&k), v)).collect();
    }

    /// The instrument class of a stock item: the user's override, else the
    /// default from its ISIN / name.
    pub fn instrument_class(
        &self,
        stock_item: &str,
        isin: Option<&str>,
        symbol: &str,
        security_name: Option<&str>,
    ) -> InstrumentClass {
        self.classes
            .get(&norm_item(stock_item))
            .copied()
            .unwrap_or_else(|| holding_period::default_class(isin, symbol, security_name))
    }

    /// Whether the class has a user override.
    pub fn has_class_override(&self, stock_item: &str) -> bool {
        self.classes.contains_key(&norm_item(stock_item))
    }
}

/// Acquisition date of a batch: the `YYYYMMDD` prefix of its name (our buy /
/// split / demerger / merger batches carry the *original* acquisition date
/// there, so a re-created lot keeps its holding period and FIFO place), else
/// its `MFDON`.
pub fn acquisition_date(batch: &str, mfdon: Option<NaiveDate>) -> Option<NaiveDate> {
    batch.get(..8).and_then(|s| NaiveDate::parse_from_str(s, "%Y%m%d").ok()).or(mfdon)
}

/// The alphabetic suffix for the `i`-th (0-based) same-day lot: a … z, aa, ab …
pub fn batch_suffix(mut i: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'a' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}

/// One available lot in the running pool.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Lot {
    batch: String,
    /// `MFDON` (a re-created corporate-action lot carries the action's date).
    mfdon: Option<NaiveDate>,
    godown: String,
    qty: i64,
    /// Remaining cost basis in paise; depleted alongside `qty`.
    value: i64,
}

impl Lot {
    fn fifo_key(&self) -> (NaiveDate, &str) {
        (acquisition_date(&self.batch, self.mfdon).unwrap_or(NaiveDate::MAX), &self.batch)
    }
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
pub fn norm_item(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The lots a demerger creates from the parent's `lots`: each keeps its full
/// quantity at a reduced cost (retained) and hands the apportioned quantity +
/// cost to the demerged company, both in a `"{orig} Demerged {parent}
/// {YYYYMMDD}"` batch. **Batch naming must stay in lockstep with
/// `vouchers::trade::build_demerger`.**
fn demerge_lots(lots: &[Lot], parent_item: &str, demerged_qty: i64, bps: i64, date: NaiveDate) -> (Vec<Lot>, Vec<Lot>) {
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let dem_qtys = largest_remainder(demerged_qty, &weights);
    let new_batch = |orig: &str| format!("{orig} Demerged {parent_item} {}", date.format("%Y%m%d"));
    let mut retained = Vec::new();
    let mut demerged = Vec::new();
    for (l, &dq) in lots.iter().zip(&dem_qtys) {
        let demerged_cost = if dq > 0 { apply_bps(l.value, bps) } else { 0 };
        retained.push(Lot {
            batch: new_batch(&l.batch),
            mfdon: Some(date),
            godown: l.godown.clone(),
            qty: l.qty,
            value: l.value - demerged_cost,
        });
        if dq > 0 {
            demerged.push(Lot {
                batch: new_batch(&l.batch),
                mfdon: Some(date),
                godown: l.godown.clone(),
                qty: dq,
                value: demerged_cost,
            });
        }
    }
    (retained, demerged)
}

/// Shared by split and merger: rescale a holding's lots by old : new on the
/// **total** (`round(total × to / from)`, largest-remainder across lots, a lot
/// rounding to zero absorbed into the largest), naming each new batch
/// `"{orig} {label} {YYYYMMDD}"`. `None` when the whole holding rounds to
/// zero. **Must stay in lockstep with `vouchers::trade::build_split` /
/// `build_merger`.**
fn rescale_lots(lots: &[Lot], from: i64, to: i64, date: NaiveDate, label: &str) -> Option<Vec<Lot>> {
    let total_old: i64 = lots.iter().map(|l| l.qty).sum();
    let total_new = (total_old * to + from / 2) / from;
    if total_new <= 0 {
        return None;
    }
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let new_qtys = largest_remainder(total_new, &weights);
    let absorb = new_qtys.iter().enumerate().max_by_key(|(_, q)| **q).map(|(i, _)| i)?;
    let carried: i64 = lots.iter().zip(&new_qtys).filter(|(_, q)| **q == 0).map(|(l, _)| l.value).sum();
    let mut out = Vec::new();
    for (i, (l, &nq)) in lots.iter().zip(&new_qtys).enumerate() {
        if nq == 0 {
            continue;
        }
        out.push(Lot {
            batch: format!("{} {label} {}", l.batch, date.format("%Y%m%d")),
            mfdon: Some(date),
            godown: l.godown.clone(),
            qty: nq,
            value: l.value + if i == absorb { carried } else { 0 },
        });
    }
    Some(out)
}

/// Whether every trade line of a group satisfies `pred` (and the group is
/// non-empty) — used to detect a whole-group corporate action.
fn is_all(g: &TradeGroupRow, pred: fn(&str, Option<&str>) -> bool) -> bool {
    !g.trades.is_empty() && g.trades.iter().all(|t| pred(&t.action, t.corporate_action.as_deref()))
}

fn non_blank(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// One unit of replay work.
enum Unit<'a> {
    Receipt {
        date: NaiveDate,
        group_id: i64,
        line_id: i64,
        godown: &'a str,
        stock_item: &'a str,
        qty: i64,
        value: i64,
        /// Cost identity: two receipts with the same (group, rate) share a batch.
        rate: i64,
        kind: &'static str,
        /// A fixed batch name (a gifted lot keeps its donor's batch name),
        /// exempt from the same-day cost suffix.
        batch: Option<String>,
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
    /// A split (`old == new`) or a merger (`old` → `new`).
    Rescale {
        date: NaiveDate,
        group_id: i64,
        godown: &'a str,
        old_item: &'a str,
        new_item: &'a str,
        from: i64,
        to: i64,
        merger: bool,
    },
}

impl Unit<'_> {
    fn sort_key(&self) -> (NaiveDate, u8, i64, i64) {
        match self {
            Unit::Demerge { date, group_id, .. } | Unit::Rescale { date, group_id, .. } => (*date, 0, *group_id, 0),
            Unit::Receipt { date, group_id, line_id, .. } => (*date, 1, *group_id, *line_id),
            Unit::Sell { date, group_id, line_id, .. } => (*date, 2, *group_id, *line_id),
        }
    }
}

/// Turn the groups into chronologically sorted replay units.
fn units_of(groups: &[TradeGroupRow]) -> Vec<Unit<'_>> {
    let mut units = Vec::new();
    for g in groups {
        let Some(godown) = non_blank(g.godown.as_deref()) else { continue };
        if is_all(g, crate::trades::is_demerger_line) {
            if let (Some(parent), Some(bps)) = (non_blank(g.parent_stock_item.as_deref()), g.demerger_cost_bps) {
                units.push(Unit::Demerge {
                    date: g.trade_date,
                    group_id: g.id,
                    godown,
                    parent_item: parent,
                    demerged_item: &g.trades[0].stock_item,
                    demerged_qty: g.trades.iter().map(|t| t.quantity).sum(),
                    bps,
                });
            }
            continue;
        }
        let merger = is_all(g, crate::trades::is_merger_line);
        if merger || is_all(g, crate::trades::is_split_line) {
            let old = if merger { non_blank(g.parent_stock_item.as_deref()) } else { Some(g.trades[0].stock_item.as_str()) };
            if let (Some(old_item), Some(from), Some(to)) = (old, g.split_ratio_from, g.split_ratio_to) {
                if from > 0 && to > 0 {
                    units.push(Unit::Rescale {
                        date: g.trade_date,
                        group_id: g.id,
                        godown,
                        old_item,
                        new_item: &g.trades[0].stock_item,
                        from,
                        to,
                        merger,
                    });
                }
            }
            continue;
        }

        // A buy lot's cost basis includes the deductible charges folded into
        // it, so a later sale computes its gain against the true cost. A
        // malformed custom split just omits the add-on here (render blocks it).
        let split = crate::trades::charge_split::ChargeSplit::compute(g).ok();
        for t in &g.trades {
            let ca = t.corporate_action.as_deref();
            let receipt_in = |qty: i64, value: i64, rate: i64, kind: &'static str, batch: Option<String>| Unit::Receipt {
                date: g.trade_date,
                group_id: g.id,
                line_id: t.id,
                godown,
                stock_item: &t.stock_item,
                qty,
                value,
                rate,
                kind,
                batch,
            };
            let receipt = |qty: i64, value: i64, rate: i64, kind: &'static str| receipt_in(qty, value, rate, kind, None);
            match t.action.as_str() {
                "sell" => units.push(Unit::Sell {
                    date: g.trade_date,
                    group_id: g.id,
                    line_id: t.id,
                    godown,
                    stock_item: &t.stock_item,
                    qty: t.quantity,
                }),
                "buy" => units.push(receipt(
                    t.quantity,
                    t.amount + split.as_ref().map(|s| s.line_deductible_total(g, t.id)).unwrap_or(0),
                    t.rate,
                    "Pur",
                )),
                "corporateAction" if crate::trades::is_bonus_line(&t.action, ca) => {
                    units.push(receipt(t.quantity, 0, 0, "Bonus"))
                }
                "corporateAction" if crate::trades::is_priced_receipt_line(&t.action, ca) => {
                    let rate = g.right_issue_rate.unwrap_or(0);
                    let kind = if crate::trades::is_ipo_line(&t.action, ca) { "IPO" } else { "Right Issue" };
                    units.push(receipt(t.quantity, (t.quantity * rate + 50) / 100, rate, kind));
                }
                // A gifted lot arrives at the donor's cost, in a batch named
                // after the donor's (its acquisition date leads the name).
                "corporateAction" if crate::trades::is_gift_in_line(&t.action, ca) => units.push(receipt_in(
                    t.quantity,
                    t.amount,
                    t.rate,
                    "Gift",
                    Some(crate::trades::gift_batch_name(t.trade_ref.as_deref(), g.trade_date)),
                )),
                _ => {}
            }
        }
    }
    units.sort_by_key(Unit::sort_key);
    units
}

/// The batch name of every receipt line: `"{YYYYMMDD} {kind}"`, with an
/// alphabetic date suffix when one (item, godown, date, kind) receives lots at
/// more than one cost — a distinct (group, rate) is a distinct cost (a
/// different contract note carries different charges even at the same rate).
fn receipt_batch_names(units: &[Unit]) -> HashMap<(i64, i64), String> {
    // Units are sorted, so first-seen order = (date, group, line).
    // (date, item, godown, kind) -> the distinct (group, rate) costs, in order.
    type CostKey<'a> = (NaiveDate, String, &'a str, &'a str);
    let mut costs: HashMap<CostKey, Vec<(i64, i64)>> = HashMap::new();
    for u in units {
        if let Unit::Receipt { date, group_id, godown, stock_item, rate, kind, batch: None, .. } = u {
            let v = costs.entry((*date, norm_item(stock_item), *godown, *kind)).or_default();
            if !v.contains(&(*group_id, *rate)) {
                v.push((*group_id, *rate));
            }
        }
    }
    let mut out = HashMap::new();
    for u in units {
        if let Unit::Receipt { group_id, line_id, batch: Some(name), .. } = u {
            out.insert((*group_id, *line_id), name.clone());
            continue;
        }
        if let Unit::Receipt { date, group_id, line_id, godown, stock_item, rate, kind, .. } = u {
            let v = &costs[&(*date, norm_item(stock_item), *godown, *kind)];
            let ymd = date.format("%Y%m%d");
            let name = if v.len() > 1 {
                let i = v.iter().position(|c| *c == (*group_id, *rate)).unwrap_or(0);
                format!("{ymd}{} {kind}", batch_suffix(i))
            } else {
                format!("{ymd} {kind}")
            };
            out.insert((*group_id, *line_id), name);
        }
    }
    out
}

/// Replay `groups` (every active group of one company dated on/after the
/// snapshot date, pushed and pending alike) over the Tally batch `snapshot`
/// taken as of the first of them.
pub fn fifo_allocate(snapshot: &[StockBatchBalance], groups: &[TradeGroupRow]) -> FifoPlan {
    let mut plan = FifoPlan::default();
    let mut pool: HashMap<HoldingKey, Vec<Lot>> = HashMap::new();

    for b in snapshot {
        let Some(godown) = b.godown.as_deref() else { continue };
        let key = (norm_item(&b.stock_item), godown.to_string());
        plan.names.entry(key.0.clone()).or_insert_with(|| b.stock_item.clone());
        *plan.baseline.entry(key.clone()).or_default() += b.qty;
        if b.qty > 0 {
            pool.entry(key).or_default().push(Lot {
                batch: b.batch.clone(),
                mfdon: b.acquired,
                godown: godown.to_string(),
                qty: b.qty,
                value: b.value.max(0),
            });
        }
    }

    let units = units_of(groups);
    plan.receipt_batches = receipt_batch_names(&units);

    fn key_of(plan: &mut FifoPlan, item: &str, godown: &str) -> HoldingKey {
        let k = (norm_item(item), godown.to_string());
        plan.names.entry(k.0.clone()).or_insert_with(|| item.to_string());
        k
    }
    fn record(plan: &mut FifoPlan, date: NaiveDate, group_id: i64, key: &HoldingKey, delta: i64) {
        plan.touched.entry(group_id).or_default().insert(key.clone());
        if delta != 0 {
            plan.events.push(QtyEvent { date, group_id, key: key.clone(), delta });
        }
    }
    /// Drain every lot of a key, in FIFO order.
    fn take_all(pool: &mut HashMap<HoldingKey, Vec<Lot>>, key: &HoldingKey) -> Vec<Lot> {
        let mut lots: Vec<Lot> = pool.remove(key).unwrap_or_default().into_iter().filter(|l| l.qty > 0).collect();
        lots.sort_by(|a, b| a.fifo_key().cmp(&b.fifo_key()));
        lots
    }
    fn as_balances(item: &str, lots: &[Lot]) -> Vec<StockBatchBalance> {
        lots.iter()
            .map(|l| StockBatchBalance {
                stock_item: item.to_string(),
                godown: Some(l.godown.clone()),
                batch: l.batch.clone(),
                acquired: l.mfdon,
                qty: l.qty,
                rate: 0,
                value: l.value,
            })
            .collect()
    }

    for u in units {
        match u {
            Unit::Receipt { date, group_id, line_id, godown, stock_item, qty, value, .. } => {
                let key = key_of(&mut plan, stock_item, godown);
                let batch = plan.receipt_batches[&(group_id, line_id)].clone();
                let lots = pool.entry(key.clone()).or_default();
                // Same batch (same group + rate): merge into its lot.
                match lots.iter_mut().find(|l| l.batch == batch && l.mfdon == Some(date)) {
                    Some(l) => {
                        l.qty += qty;
                        l.value += value;
                    }
                    None => lots.push(Lot { batch, mfdon: Some(date), godown: godown.to_string(), qty, value }),
                }
                record(&mut plan, date, group_id, &key, qty);
            }
            Unit::Sell { date, group_id, line_id, godown, stock_item, qty } => {
                let key = key_of(&mut plan, stock_item, godown);
                let lots = pool.entry(key.clone()).or_default();
                lots.sort_by(|a, b| a.fifo_key().cmp(&b.fifo_key()));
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
                    // The last draw of a lot takes whatever cost is left, so a
                    // lot's cost is consumed exactly (no rounding drift).
                    let cost = if take == lot.qty { lot.value } else { lot.value * take / lot.qty };
                    lot.qty -= take;
                    lot.value -= cost;
                    need -= take;
                    draws.push(BatchDraw {
                        batch: lot.batch.clone(),
                        mfdon: lot.mfdon,
                        godown: lot.godown.clone(),
                        qty: take,
                        cost,
                    });
                }
                lots.retain(|l| l.qty > 0);
                if need > 0 {
                    plan.short_groups.insert(group_id);
                }
                plan.draws.insert((group_id, line_id), draws);
                record(&mut plan, date, group_id, &key, -qty);
            }
            Unit::Demerge { date, group_id, godown, parent_item, demerged_item, demerged_qty, bps } => {
                let pkey = key_of(&mut plan, parent_item, godown);
                let dkey = key_of(&mut plan, demerged_item, godown);
                let lots = take_all(&mut pool, &pkey);
                record(&mut plan, date, group_id, &pkey, 0);
                record(&mut plan, date, group_id, &dkey, 0);
                if lots.is_empty() {
                    continue; // the renderer blocks: nothing held to demerge
                }
                plan.ca_lots.insert(group_id, as_balances(parent_item, &lots));
                let (retained, demerged) = demerge_lots(&lots, parent_item, demerged_qty, bps, date);
                let got: i64 = demerged.iter().map(|l| l.qty).sum();
                pool.entry(pkey).or_default().extend(retained);
                pool.entry(dkey.clone()).or_default().extend(demerged);
                record(&mut plan, date, group_id, &dkey, got);
            }
            Unit::Rescale { date, group_id, godown, old_item, new_item, from, to, merger } => {
                let okey = key_of(&mut plan, old_item, godown);
                let nkey = key_of(&mut plan, new_item, godown);
                let lots = take_all(&mut pool, &okey);
                record(&mut plan, date, group_id, &okey, 0);
                record(&mut plan, date, group_id, &nkey, 0);
                if lots.is_empty() {
                    continue;
                }
                plan.ca_lots.insert(group_id, as_balances(old_item, &lots));
                let label = if merger { format!("Merged {old_item}") } else { "Split".to_string() };
                let old_qty: i64 = lots.iter().map(|l| l.qty).sum();
                match rescale_lots(&lots, from, to, date, &label) {
                    Some(new_lots) => {
                        let new_qty: i64 = new_lots.iter().map(|l| l.qty).sum();
                        pool.entry(nkey.clone()).or_default().extend(new_lots);
                        record(&mut plan, date, group_id, &okey, -old_qty);
                        record(&mut plan, date, group_id, &nkey, new_qty);
                    }
                    // Rounds to zero shares: the renderer blocks the group;
                    // keep the old lots so later sells see them.
                    None => pool.entry(okey).or_default().extend(lots),
                }
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TradeCharge, TradeLine};

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn bal(item: &str, godown: &str, batch: &str, acquired: Option<&str>, qty: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some(godown.into()),
            batch: batch.into(),
            acquired: acquired.map(d),
            qty,
            rate: 0,
            value: 0,
        }
    }

    fn bonus_line(id: i64, item: &str, qty: i64) -> TradeLine {
        ca_line(id, item, qty, "BONUS")
    }

    fn ca_line(id: i64, item: &str, qty: i64, ca: &str) -> TradeLine {
        TradeLine { action: "corporateAction".into(), corporate_action: Some(ca.into()), ..line(id, item, "buy", qty) }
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

    fn priced(id: i64, item: &str, action: &str, qty: i64, rate: i64) -> TradeLine {
        TradeLine { rate, amount: (qty * rate + 50) / 100, ..line(id, item, action, qty) }
    }

    fn group(id: i64, date: &str, godown: Option<&str>, trades: Vec<TradeLine>) -> TradeGroupRow {
        TradeGroupRow {
            import_id: 0,
            id,
            broker: "nj".into(),
            investor: "X".into(),
            demat: None,
            trade_date: d(date),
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
            push_override_comment: None,
            deleted: false,
            deleted_comment: None,
            file_name: "f".into(),
            imported_at: chrono::Utc::now().naive_utc(),
            trades,
            charges: Vec::<TradeCharge>::new(),
        }
    }

    fn all(_: i64) -> bool {
        true
    }

    #[test]
    fn projects_holdings_from_the_snapshot_and_the_replay() {
        let tally = vec![
            bal("SBIN", "NJ", "b1", Some("2020-05-18"), 100),
            bal("INFY", "NJ", "b2", Some("2021-01-01"), 30),
        ];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "sell", 40), line(2, "INFY", "buy", 10)])];
        let plan = fifo_allocate(&tally, &groups);
        assert_eq!(plan.qty_at("INFY", "NJ", None, all), 40);
        assert_eq!(plan.qty_at("SBIN", "NJ", None, all), 60);
        // Before the trade date only the snapshot counts.
        assert_eq!(plan.qty_at("SBIN", "NJ", Some(d("2025-05-25")), all), 100);
        // Excluding the group leaves the snapshot.
        assert_eq!(plan.qty_at("SBIN", "NJ", None, |g| g != 1), 100);
        assert_eq!(plan.touched(1), vec![("INFY".into(), "NJ".into()), ("SBIN".into(), "NJ".into())]);
    }

    #[test]
    fn projects_corporate_action_quantities() {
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
        let mut rights = group(3, "2025-03-01", Some("NJ"), vec![ca_line(3, "RCOM", 30, "RIGHT ISSUE")]);
        rights.right_issue_rate = Some(100_000);

        let plan = fifo_allocate(&tally, &[dem, spl, rights]);
        assert_eq!(plan.qty_at("ITC", "NJ", None, all), 100); // parent retained in full
        assert_eq!(plan.qty_at("Demerged Co", "NJ", None, all), 50);
        assert_eq!(plan.qty_at("XYZ", "NJ", None, all), 100); // 20 × 5
        assert_eq!(plan.qty_at("RCOM", "NJ", None, all), 30);
        assert_eq!(plan.ca_lots(1).len(), 1);
    }

    #[test]
    fn fifo_depletes_oldest_first_across_lots() {
        let tally = vec![
            bal("SBIN", "NJ", "new", Some("2022-01-01"), 100),
            bal("SBIN", "NJ", "old", Some("2020-01-01"), 30),
        ];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(10, "SBIN", "sell", 50)])];
        let plan = fifo_allocate(&tally, &groups);
        assert!(!plan.is_short(1));
        let draws = plan.line_draws(1, 10);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("old", 30));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("new", 20));
    }

    #[test]
    fn same_day_buy_feeds_same_day_sell() {
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "buy", 100), line(2, "SBIN", "sell", 40)])];
        let plan = fifo_allocate(&[], &groups);
        let draws = plan.line_draws(1, 2);
        assert_eq!(draws.len(), 1);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("20250526 Pur", 40));
    }

    #[test]
    fn an_earlier_trade_imported_late_reorders_later_consumption() {
        // Snapshot holds 10 from 2020. A sell of 5 on 2025-06-01 was pushed
        // drawing that lot. A missing 2025-03-01 buy of 5 then a 2025-04-01
        // sell of 12 arrive: replayed in date order, the April sell takes the
        // whole 2020 lot + 2 of the March lot, so the June sell (re-booked)
        // only finds 3 of the March lot — short.
        let tally = vec![bal("SBIN", "NJ", "20200101 Pur", Some("2020-01-01"), 10)];
        let pushed_sell = group(1, "2025-06-01", Some("NJ"), vec![line(1, "SBIN", "sell", 5)]);
        let late_buy = group(2, "2025-03-01", Some("NJ"), vec![line(2, "SBIN", "buy", 5)]);
        let late_sell = group(3, "2025-04-01", Some("NJ"), vec![line(3, "SBIN", "sell", 12)]);
        let plan = fifo_allocate(&tally, &[pushed_sell, late_buy, late_sell]);
        let april: Vec<(&str, i64)> = plan.line_draws(3, 3).iter().map(|d| (d.batch.as_str(), d.qty)).collect();
        assert_eq!(april, vec![("20200101 Pur", 10), ("20250301 Pur", 2)]);
        assert_eq!(plan.line_draws(1, 1).iter().map(|d| (d.batch.as_str(), d.qty)).collect::<Vec<_>>(), vec![("20250301 Pur", 3)]);
        assert!(plan.is_short(1), "the June sale now outruns the stock");
    }

    #[test]
    fn same_day_lots_at_different_costs_get_suffixed_batches() {
        let groups = vec![
            group(1, "2026-10-17", Some("NJ"), vec![
                priced(1, "SBIN", "buy", 10, 8_000_000),
                priced(2, "SBIN", "buy", 5, 8_100_000),
                priced(3, "SBIN", "buy", 7, 8_000_000), // same group + rate as line 1
                priced(4, "INFY", "buy", 3, 15_000_000), // only one cost: no suffix
            ]),
            // Another contract note the same day at line 1's rate: its own cost.
            group(2, "2026-10-17", Some("NJ"), vec![priced(5, "SBIN", "buy", 2, 8_000_000)]),
            // A different godown is independent.
            group(3, "2026-10-17", Some("Zerodha"), vec![priced(6, "SBIN", "buy", 1, 8_200_000)]),
        ];
        let plan = fifo_allocate(&[], &groups);
        assert_eq!(plan.receipt_batch(1, 1), Some("20261017a Pur"));
        assert_eq!(plan.receipt_batch(1, 2), Some("20261017b Pur"));
        assert_eq!(plan.receipt_batch(1, 3), Some("20261017a Pur"));
        assert_eq!(plan.receipt_batch(1, 4), Some("20261017 Pur"));
        assert_eq!(plan.receipt_batch(2, 5), Some("20261017c Pur"));
        assert_eq!(plan.receipt_batch(3, 6), Some("20261017 Pur"));

        // A later sale draws the suffixed lots in order, each at its own cost.
        let mut groups = groups;
        groups.push(group(4, "2026-10-20", Some("NJ"), vec![line(7, "SBIN", "sell", 20)]));
        let plan = fifo_allocate(&[], &groups);
        let draws = plan.line_draws(4, 7);
        assert_eq!(draws.iter().map(|d| (d.batch.as_str(), d.qty)).collect::<Vec<_>>(), vec![
            ("20261017a Pur", 17),
            ("20261017b Pur", 3)
        ]);
        assert_eq!(draws[0].cost, 17 * 80_000);
        assert_eq!(draws[1].cost, 3 * 81_000);
    }

    #[test]
    fn batch_suffix_runs_past_z() {
        assert_eq!(batch_suffix(0), "a");
        assert_eq!(batch_suffix(25), "z");
        assert_eq!(batch_suffix(26), "aa");
        assert_eq!(batch_suffix(27), "ab");
    }

    #[test]
    fn bonus_receipt_adds_to_holdings_and_feeds_a_later_sell() {
        let tally = vec![bal("SBIN", "NJ", "old", Some("2020-01-01"), 30)];
        let groups = vec![
            group(1, "2024-10-28", Some("NJ"), vec![bonus_line(1, "SBIN", 20)]),
            group(2, "2025-05-26", Some("NJ"), vec![line(2, "SBIN", "sell", 50)]),
        ];
        let plan = fifo_allocate(&tally, &groups);
        assert_eq!(plan.qty_at("SBIN", "NJ", None, all), 0);
        let draws = plan.line_draws(2, 2);
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("old", 30));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("20241028 Bonus", 20));
    }

    #[test]
    fn fifo_orders_by_the_original_date_in_the_batch_name() {
        // Two demerged lots share the demerge-date mfdon; the older original
        // date in the name goes first.
        let tally = vec![
            bal("ITC", "NJ", "20200710 Demerged ITC 20250113", Some("2025-01-13"), 10),
            bal("ITC", "NJ", "20100812 Demerged ITC 20250113", Some("2025-01-13"), 5),
        ];
        let groups = vec![group(1, "2025-06-01", Some("NJ"), vec![line(1, "ITC", "sell", 12)])];
        let draws = fifo_allocate(&tally, &groups).line_draws(1, 1).to_vec();
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("20100812 Demerged ITC 20250113", 5));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("20200710 Demerged ITC 20250113", 7));
    }

    #[test]
    fn a_sell_after_a_demerger_draws_from_the_new_batches() {
        let tally = vec![bal("ITC", "NJ", "20200101 Pur", Some("2020-01-01"), 100)];
        let mut dem = group(1, "2025-01-13", Some("NJ"), vec![ca_line(1, "Demerged Co", 50, "DE-MERGE")]);
        dem.parent_stock_item = Some("ITC".into());
        dem.demerger_cost_bps = Some(1000);
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "ITC", "sell", 30)]);
        let sell2 = group(3, "2025-06-01", Some("NJ"), vec![line(3, "Demerged Co", "sell", 50)]);

        let plan = fifo_allocate(&tally, &[dem, sell, sell2]);
        assert_eq!(plan.line_draws(2, 2)[0].batch, "20200101 Pur Demerged ITC 20250113");
        assert!(!plan.is_short(3));
        assert_eq!(plan.line_draws(3, 3).iter().map(|d| d.qty).sum::<i64>(), 50);
    }

    #[test]
    fn a_corporate_action_acts_on_every_lot_held_then_including_our_own_buys() {
        // A buy before the record date is entitled: the demerger consumes it
        // too (the voucher is built from these very lots).
        let tally = vec![bal("ITC", "NJ", "20200101 Pur", Some("2020-01-01"), 100)];
        let buy = group(1, "2024-12-01", Some("NJ"), vec![line(1, "ITC", "buy", 10)]);
        let mut dem = group(2, "2025-01-13", Some("NJ"), vec![ca_line(2, "Demerged Co", 55, "DE-MERGE")]);
        dem.parent_stock_item = Some("ITC".into());
        dem.demerger_cost_bps = Some(1000);
        // A buy ON the ex-date is not entitled — it isn't consumed.
        let exday_buy = group(3, "2025-01-13", Some("NJ"), vec![line(3, "ITC", "buy", 4)]);
        let sell = group(4, "2025-06-01", Some("NJ"), vec![line(4, "ITC", "sell", 114)]);

        let plan = fifo_allocate(&tally, &[buy, dem, exday_buy, sell]);
        let consumed: Vec<&str> = plan.ca_lots(2).iter().map(|l| l.batch.as_str()).collect();
        assert_eq!(consumed, vec!["20200101 Pur", "20241201 Pur"]);
        assert!(!plan.is_short(4));
        let batches: Vec<&str> = plan.line_draws(4, 4).iter().map(|d| d.batch.as_str()).collect();
        assert_eq!(batches, vec![
            "20200101 Pur Demerged ITC 20250113",
            "20241201 Pur Demerged ITC 20250113",
            "20250113 Pur"
        ]);
    }

    #[test]
    fn a_split_rounds_on_the_total_not_per_lot() {
        let tally = vec![
            bal("ABC", "NJ", "20200101 Pur", Some("2020-01-01"), 15),
            bal("ABC", "NJ", "20200601 Pur", Some("2020-06-01"), 15),
            bal("ABC", "NJ", "20210101 Pur", Some("2021-01-01"), 20),
        ];
        let mut spl = group(1, "2025-02-01", Some("NJ"), vec![ca_line(1, "ABC", 50, "SPLIT")]);
        spl.split_ratio_from = Some(10);
        spl.split_ratio_to = Some(1);
        let sell5 = group(2, "2025-06-01", Some("NJ"), vec![line(2, "ABC", "sell", 5)]);
        assert!(!fifo_allocate(&tally, &[spl.clone(), sell5]).is_short(2));
        let sell6 = group(3, "2025-06-01", Some("NJ"), vec![line(3, "ABC", "sell", 6)]);
        assert!(fifo_allocate(&tally, &[spl.clone(), sell6]).is_short(3));
        assert_eq!(fifo_allocate(&tally, &[spl]).qty_at("ABC", "NJ", None, all), 5);
    }

    #[test]
    fn a_sell_after_a_rights_issue_draws_its_batch() {
        let mut ri = group(1, "2025-05-26", Some("NJ"), vec![ca_line(1, "SBIN", 40, "RIGHT ISSUE")]);
        ri.right_issue_rate = Some(1_500_000);
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "SBIN", "sell", 30)]);
        let plan = fifo_allocate(&[], &[ri, sell]);
        let draws = plan.line_draws(2, 2);
        assert_eq!(draws[0].batch, "20250526 Right Issue");
        assert_eq!(draws.iter().map(|d| d.cost).sum::<i64>(), 450_000);
    }

    #[test]
    fn a_sell_after_an_ipo_allotment_draws_its_batch() {
        let mut ipo = group(1, "2025-05-26", Some("NJ"), vec![ca_line(1, "NEWCO", 50, "IPO")]);
        ipo.right_issue_rate = Some(720_000);
        let sell = group(2, "2025-06-01", Some("NJ"), vec![line(2, "NEWCO", "sell", 50)]);
        let plan = fifo_allocate(&[], &[ipo, sell]);
        assert_eq!(plan.line_draws(2, 2)[0].batch, "20250526 IPO");
        assert_eq!(plan.line_draws(2, 2).iter().map(|d| d.cost).sum::<i64>(), 360_000);
    }

    #[test]
    fn shortfall_marks_the_group_short() {
        let tally = vec![bal("SBIN", "NJ", "b1", Some("2020-01-01"), 10)];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "sell", 50)])];
        let plan = fifo_allocate(&tally, &groups);
        assert!(plan.is_short(1));
        assert_eq!(plan.line_draws(1, 1).iter().map(|d| d.qty).sum::<i64>(), 10);
        // The projection still subtracts the whole sale.
        assert_eq!(plan.qty_at("SBIN", "NJ", None, all), -40);
    }

    #[test]
    fn undated_lots_deplete_last() {
        let tally = vec![bal("SBIN", "NJ", "undated", None, 100), bal("SBIN", "NJ", "dated", Some("2019-01-01"), 5)];
        let groups = vec![group(1, "2025-05-26", Some("NJ"), vec![line(1, "SBIN", "sell", 6)])];
        let draws = fifo_allocate(&tally, &groups).line_draws(1, 1).to_vec();
        assert_eq!((draws[0].batch.as_str(), draws[0].qty), ("dated", 5));
        assert_eq!((draws[1].batch.as_str(), draws[1].qty), ("undated", 1));
    }

    #[test]
    fn merger_replaces_the_pool_and_keeps_the_original_fifo_order() {
        // The merged-into stock's own 2021 lot is sold *after* the merged
        // lots whose original acquisition (2019) is older.
        let tally = vec![
            bal("HDFC", "NJ", "20190101 Pur", Some("2019-01-01"), 50),
            bal("HDFC", "NJ", "20210101 Pur", Some("2021-01-01"), 17),
            bal("HDFCBANK", "NJ", "20220101 Pur", Some("2022-01-01"), 4),
        ];
        let mut m = group(1, "2023-07-13", Some("NJ"), vec![ca_line(1, "HDFCBANK", 20, "MERGER")]);
        m.parent_stock_item = Some("HDFC".into());
        m.split_ratio_from = Some(10);
        m.split_ratio_to = Some(3);
        let sell = group(2, "2023-08-01", Some("NJ"), vec![line(2, "HDFCBANK", "sell", 16)]);
        let plan = fifo_allocate(&tally, &[m, sell]);
        let dr = plan.line_draws(2, 2);
        assert_eq!((dr[0].batch.as_str(), dr[0].qty), ("20190101 Pur Merged HDFC 20230713", 15));
        assert_eq!((dr[1].batch.as_str(), dr[1].qty), ("20210101 Pur Merged HDFC 20230713", 1));
        assert_eq!(plan.qty_at("HDFC", "NJ", None, all), 0);
        assert_eq!(plan.qty_at("HDFCBANK", "NJ", None, all), 8); // 4 + 20 − 16
    }

    #[test]
    fn acquisition_date_prefers_the_batch_name_prefix() {
        assert_eq!(acquisition_date("20261017a Pur", None), Some(d("2026-10-17")));
        assert_eq!(acquisition_date("Primary Batch", Some(d("2020-01-01"))), Some(d("2020-01-01")));
    }
}
