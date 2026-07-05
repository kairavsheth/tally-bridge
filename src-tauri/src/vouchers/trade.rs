//! Trade-group → Tally Journal voucher XML (+ a structured preview).
//!
//! One trade group renders as one Journal voucher (mirrors the verified
//! template): the broker's margin ledger is the party side carrying the
//! pay-in/pay-out obligation, inventory moves under the group's Shares ledger
//! (buys debit / sells credit, one `INVENTORYALLOCATIONS.LIST` per line), and
//! every charge debits its own expense ledger. Each inventory line carries a
//! `BATCHALLOCATIONS.LIST`: a **buy** creates a new batch `"{YYYYMMDD} Pur"`
//! (trade date), a **sell** draws from existing batches **FIFO** (the plan is
//! computed live from Tally by `trades::holdings`, never persisted).
//!
//! Sign convention in Tally's XML: positive = credit, negative = debit
//! (`ISDEEMEDPOSITIVE` = Yes on debits). The voucher balances by construction:
//! broker = buys + charges − sells, using the same per-draw-rounded buy/sell
//! totals in the party line and the Shares lines.
//!
//! One intermediate (`Vec<Entry>`) is built once and serialized to both the
//! `<TALLYMESSAGE>` XML (for pushing) and a `TradeVoucherPreview` (for the UI),
//! so the two can never diverge. A stable `REMOTEID = TALLYBRIDGE-TRADE-{id}`
//! makes a re-push ALTER rather than duplicate. Corporate-action groups refuse
//! to render (pending review).

use chrono::NaiveDate;

use crate::error::{Error, Result};
use crate::models::{
    BatchAlloc, InventoryPreview, StockBatchBalance, TradeGroupRow, TradeVoucherPreview, VoucherLine,
};
use crate::tally::xml::escape;
use crate::trades::holdings::FifoPlan;

/// A batch line inside an inventory allocation.
struct Batch {
    name: String,
    mfdon: Option<NaiveDate>,
    godown: String,
    rate: i64,
    qty: i64,
    amount: i64,
}

/// One inventory allocation (a stock item movement under the Shares ledger).
struct Inv {
    stock_item: String,
    rate: i64,
    qty: i64,
    amount: i64,
    batches: Vec<Batch>,
}

/// One `<ALLLEDGERENTRIES.LIST>` line. `amount` is signed paise (negative =
/// debit / `ISDEEMEDPOSITIVE Yes`).
struct Entry {
    ledger: String,
    amount: i64,
    is_party: bool,
    inventory: Vec<Inv>,
}

/// Paise value of `qty` units at `rate` (1e-4 rupees), rounded, positive.
fn value_paise(qty: i64, rate: i64) -> i64 {
    (qty * rate + 50) / 100
}

/// The narration for a group (the user's, else a contract/date default).
fn narration_of(group: &TradeGroupRow) -> String {
    group
        .narration
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match &group.contract_no {
            Some(no) => format!("Contract No.{no} Booked"),
            None => format!("Trades of {} Booked", group.trade_date),
        })
}

/// Build the ordered ledger entries for a group given its FIFO plan, or return
/// the reason the group cannot be pushed (blocked).
fn build_entries(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Vec<Entry>> {
    if group.trades.iter().any(|t| t.action == "corporateAction") {
        return Err(Error::NotImplemented("corporate-action trade vouchers are pending review"));
    }
    if group.trades.is_empty() {
        return Err(Error::InvalidInput("trade group has no trades".into()));
    }
    let broker_ledger = non_blank(group.broker_ledger_name.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the broker ledger before pushing".into()))?;
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown before pushing".into()))?;
    for c in &group.charges {
        if non_blank(c.ledger_name.as_deref()).is_none() {
            return Err(Error::InvalidInput(format!(
                "assign an expense ledger for the {} charge before pushing",
                c.name
            )));
        }
    }
    for t in &group.trades {
        if t.stock_item.trim().is_empty() {
            return Err(Error::InvalidInput("assign a stock item for every trade before pushing".into()));
        }
    }
    if fifo.is_short(group.id) {
        return Err(Error::InvalidInput(
            "not enough batch stock in Tally to cover the sell(s) FIFO — import the missing \
             earlier purchases first"
                .into(),
        ));
    }

    let batch_name = format!("{} Pur", group.trade_date.format("%Y%m%d"));

    // Each trade line books its inventory under the Shares ledger (equity) or
    // the ETF ledger (mutual-fund units), routed by its ISIN — so one voucher
    // can carry both when a note mixes them. Buckets keep first-seen ledger
    // order for a stable output.
    let mut buckets: Vec<Bucket> = Vec::new();
    for t in &group.trades {
        let is_etf =
            crate::trades::matching::is_etf(t.isin.as_deref(), &t.symbol, t.security_name.as_deref());
        let ledger = if is_etf {
            non_blank(group.etf_ledger_name.as_deref())
                .ok_or_else(|| Error::InvalidInput("assign the ETF ledger before pushing".into()))?
        } else {
            non_blank(group.shares_ledger_name.as_deref())
                .ok_or_else(|| Error::InvalidInput("assign the Shares ledger before pushing".into()))?
        };
        let b = match buckets.iter_mut().find(|b| b.ledger == ledger) {
            Some(b) => b,
            None => {
                buckets.push(Bucket::new(ledger));
                buckets.last_mut().unwrap()
            }
        };
        match t.action.as_str() {
            "buy" => {
                let amt = value_paise(t.quantity, t.rate);
                b.buy_total += amt;
                b.buys.push(Inv {
                    stock_item: t.stock_item.clone(),
                    rate: t.rate,
                    qty: t.quantity,
                    amount: -amt, // inventory debited on a buy
                    batches: vec![Batch {
                        name: batch_name.clone(),
                        mfdon: Some(group.trade_date),
                        godown: godown.to_string(),
                        rate: t.rate,
                        qty: t.quantity,
                        amount: -amt,
                    }],
                });
            }
            "sell" => {
                let mut batches = Vec::new();
                let mut line_amt = 0i64;
                for d in fifo.line_draws(group.id, t.id) {
                    let amt = value_paise(d.qty, t.rate);
                    line_amt += amt;
                    batches.push(Batch {
                        name: d.batch.clone(),
                        mfdon: d.mfdon,
                        godown: d.godown.clone(),
                        rate: t.rate,
                        qty: d.qty,
                        amount: amt,
                    });
                }
                b.sell_total += line_amt;
                b.sells.push(Inv {
                    stock_item: t.stock_item.clone(),
                    rate: t.rate,
                    qty: t.quantity,
                    amount: line_amt, // inventory credited on a sell
                    batches,
                });
            }
            _ => {}
        }
    }

    let buy_total: i64 = buckets.iter().map(|b| b.buy_total).sum();
    let sell_total: i64 = buckets.iter().map(|b| b.sell_total).sum();
    let charge_total: i64 = group.charges.iter().map(|c| c.amount).sum();
    // Balances the voucher: positive = payable to the broker (credit). This is
    // ledger-agnostic, so splitting inventory across Shares/ETF keeps it zero.
    let broker_amount = buy_total + charge_total - sell_total;

    let mut entries = Vec::new();
    entries.push(Entry {
        ledger: broker_ledger.to_string(),
        amount: broker_amount,
        is_party: true,
        inventory: Vec::new(),
    });
    for b in buckets {
        if !b.buys.is_empty() {
            entries.push(Entry {
                ledger: b.ledger.clone(),
                amount: -b.buy_total,
                is_party: false,
                inventory: b.buys,
            });
        }
        if !b.sells.is_empty() {
            entries.push(Entry {
                ledger: b.ledger,
                amount: b.sell_total,
                is_party: false,
                inventory: b.sells,
            });
        }
    }
    for c in &group.charges {
        entries.push(Entry {
            ledger: c.ledger_name.clone().unwrap_or_default(),
            amount: -c.amount,
            is_party: false,
            inventory: Vec::new(),
        });
    }
    Ok(entries)
}

/// Inventory for one ledger (Shares or ETF), split by side.
struct Bucket {
    ledger: String,
    buys: Vec<Inv>,
    buy_total: i64,
    sells: Vec<Inv>,
    sell_total: i64,
}

impl Bucket {
    fn new(ledger: &str) -> Self {
        Bucket { ledger: ledger.to_string(), buys: Vec::new(), buy_total: 0, sells: Vec::new(), sell_total: 0 }
    }
}

fn non_blank(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Whether a group is a bonus-share receipt (every line a bonus). Such a group
/// renders as a zero-cost stock receipt balanced by a 1-paise capital movement,
/// not as the buy/sell party voucher.
fn is_bonus_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group
            .trades
            .iter()
            .all(|t| crate::trades::is_bonus_line(&t.action, t.corporate_action.as_deref()))
}

/// Render the `<TALLYMESSAGE>` block for one trade group. `fifo` covers the
/// sell allocations; `tally` (the live batch holdings) is the source a demerger
/// splits the parent's lots from.
pub fn render_trade_message(
    group: &TradeGroupRow,
    fifo: &FifoPlan,
    tally: &[StockBatchBalance],
) -> Result<String> {
    if is_bonus_group(group) {
        return render_bonus_message(group);
    }
    if is_demerger_group(group) {
        return render_demerger_message(group, tally);
    }
    if is_split_group(group) {
        return Ok(render_reallocation(group.id, &build_split(group, tally)?));
    }
    if is_right_issue_group(group) {
        return render_right_issue_message(group);
    }
    let entries = build_entries(group, fifo)?;
    let broker_ledger = group.broker_ledger_name.as_deref().unwrap_or_default();
    let narration = narration_of(group);
    let remote_id = format!("TALLYBRIDGE-TRADE-{}", group.id);

    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{}</DATE>\n", group.trade_date.format("%Y%m%d")));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&narration)));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    xml.push_str(&format!("  <PARTYLEDGERNAME>{}</PARTYLEDGERNAME>\n", escape(broker_ledger)));
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");
    for e in &entries {
        write_entry(&mut xml, e);
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    Ok(xml)
}

/// Build the structured preview for one group: its ledger lines when ready, or
/// `blocked` + the reason when it can't be pushed.
pub fn preview(
    group: &TradeGroupRow,
    fifo: &FifoPlan,
    tally: &[StockBatchBalance],
) -> TradeVoucherPreview {
    let base = TradeVoucherPreview {
        group_id: group.id,
        date: group.trade_date,
        investor: group.investor.clone(),
        contract_no: group.contract_no.clone(),
        narration: narration_of(group),
        blocked: false,
        block_reason: None,
        lines: Vec::new(),
    };
    if is_bonus_group(group) {
        return match build_bonus(group) {
            Ok(b) => TradeVoucherPreview { lines: bonus_lines(&b), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_demerger_group(group) {
        return match build_demerger(group, tally) {
            Ok(d) => TradeVoucherPreview { narration: d.narration.clone(), lines: demerger_lines(&d), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_split_group(group) {
        return match build_split(group, tally) {
            Ok(d) => TradeVoucherPreview { narration: d.narration.clone(), lines: demerger_lines(&d), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_right_issue_group(group) {
        return match build_right_issue(group) {
            Ok(entries) => TradeVoucherPreview { lines: entries.iter().map(entry_to_line).collect(), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    match build_entries(group, fifo) {
        Ok(entries) => TradeVoucherPreview {
            lines: entries.iter().map(entry_to_line).collect(),
            ..base
        },
        Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
    }
}

fn entry_to_line(e: &Entry) -> VoucherLine {
    // Show one inventory summary per line (the first item); multi-item lines
    // list each as its own preview line is unnecessary for the accountant view,
    // so collapse to the primary movement plus its batches.
    let inventory = e.inventory.first().map(|inv| InventoryPreview {
        stock_item: inv.stock_item.clone(),
        qty: inv.qty,
        rate: inv.rate,
        batches: inv
            .batches
            .iter()
            .map(|b| BatchAlloc {
                batch: b.name.clone(),
                mfdon: b.mfdon,
                godown: b.godown.clone(),
                qty: b.qty,
            })
            .collect(),
    });
    VoucherLine { ledger: e.ledger.clone(), amount: e.amount, is_party: e.is_party, inventory }
}

// --- Bonus (corporate-action) voucher ---------------------------------------

/// A bonus-share receipt ready to render: a zero-cost stock movement into a
/// "{date} Bonus" batch, balanced by a 1-paise self-cancelling entry on the
/// investor's capital ledger (Tally rejects a fully-zero voucher).
struct Bonus {
    date: NaiveDate,
    /// Shares or ETF ledger the receipt books under (routed by ISIN).
    inv_ledger: String,
    stock_item: String,
    qty: i64,
    godown: String,
    capital_ledger: String,
}

/// Validate a bonus group and gather its render inputs, or return the reason it
/// can't be pushed (surfaced as the group's block reason).
fn build_bonus(group: &TradeGroupRow) -> Result<Bonus> {
    let qty: i64 = group.trades.iter().map(|t| t.quantity).sum();
    if qty <= 0 {
        return Err(Error::InvalidInput("bonus group has no quantity".into()));
    }
    let t0 = &group.trades[0];
    let stock_item = non_blank(Some(t0.stock_item.as_str()))
        .ok_or_else(|| Error::InvalidInput("assign a stock item for the bonus shares before pushing".into()))?
        .to_string();
    let is_etf =
        crate::trades::matching::is_etf(t0.isin.as_deref(), &t0.symbol, t0.security_name.as_deref());
    let inv_ledger = if is_etf {
        non_blank(group.etf_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the ETF ledger before pushing".into()))?
    } else {
        non_blank(group.shares_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the Shares ledger before pushing".into()))?
    }
    .to_string();
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown before pushing".into()))?
        .to_string();
    let capital_ledger = non_blank(group.capital_ledger_name.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the capital ledger before pushing".into()))?
        .to_string();
    Ok(Bonus { date: group.trade_date, inv_ledger, stock_item, qty, godown, capital_ledger })
}

/// Render a bonus group as its zero-cost stock-receipt Journal voucher.
fn render_bonus_message(group: &TradeGroupRow) -> Result<String> {
    let b = build_bonus(group)?;
    let narration = narration_of(group);
    let remote_id = format!("TALLYBRIDGE-TRADE-{}", group.id);
    let ymd = b.date.format("%Y%m%d");

    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{ymd}</DATE>\n"));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&narration)));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");

    // Zero-value inventory receipt (no ledger AMOUNT, no inventory rate/amount).
    xml.push_str("<ALLLEDGERENTRIES.LIST>\n");
    xml.push_str(&format!(" <LEDGERNAME>{}</LEDGERNAME>\n", escape(&b.inv_ledger)));
    xml.push_str(" <ISDEEMEDPOSITIVE>Yes</ISDEEMEDPOSITIVE>\n");
    xml.push_str(" <LEDGERFROMITEM>No</LEDGERFROMITEM>\n");
    xml.push_str(" <ISPARTYLEDGER>No</ISPARTYLEDGER>\n");
    xml.push_str(" <ISLASTDEEMEDPOSITIVE>Yes</ISLASTDEEMEDPOSITIVE>\n");
    xml.push_str(" <INVENTORYALLOCATIONS.LIST>\n");
    xml.push_str(&format!("  <STOCKITEMNAME>{}</STOCKITEMNAME>\n", escape(&b.stock_item)));
    xml.push_str("  <ISDEEMEDPOSITIVE>Yes</ISDEEMEDPOSITIVE>\n");
    xml.push_str("  <ISLASTDEEMEDPOSITIVE>Yes</ISLASTDEEMEDPOSITIVE>\n");
    xml.push_str(&format!("  <ACTUALQTY> {} Nos</ACTUALQTY>\n", b.qty));
    xml.push_str(&format!("  <BILLEDQTY> {} Nos</BILLEDQTY>\n", b.qty));
    xml.push_str("  <BATCHALLOCATIONS.LIST>\n");
    xml.push_str(&format!("   <MFDON>{ymd}</MFDON>\n"));
    xml.push_str(&format!("   <GODOWNNAME>{}</GODOWNNAME>\n", escape(&b.godown)));
    xml.push_str(&format!("   <BATCHNAME>{ymd} Bonus</BATCHNAME>\n"));
    xml.push_str(&format!("   <ACTUALQTY> {} Nos</ACTUALQTY>\n", b.qty));
    xml.push_str(&format!("   <BILLEDQTY> {} Nos</BILLEDQTY>\n", b.qty));
    xml.push_str("  </BATCHALLOCATIONS.LIST>\n");
    xml.push_str(" </INVENTORYALLOCATIONS.LIST>\n");
    xml.push_str("</ALLLEDGERENTRIES.LIST>\n");

    // The 1-paise self-cancelling pair on the capital ledger (Dr then Cr) makes
    // the otherwise-zero voucher persist. `write_entry` picks the sign side.
    write_entry(&mut xml, &Entry { ledger: b.capital_ledger.clone(), amount: -1, is_party: false, inventory: Vec::new() });
    write_entry(&mut xml, &Entry { ledger: b.capital_ledger, amount: 1, is_party: false, inventory: Vec::new() });

    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    Ok(xml)
}

/// Preview lines mirroring `render_bonus_message` (inventory receipt + the two
/// capital lines).
fn bonus_lines(b: &Bonus) -> Vec<VoucherLine> {
    let inventory = Some(InventoryPreview {
        stock_item: b.stock_item.clone(),
        qty: b.qty,
        rate: 0,
        batches: vec![BatchAlloc {
            batch: format!("{} Bonus", b.date.format("%Y%m%d")),
            mfdon: Some(b.date),
            godown: b.godown.clone(),
            qty: b.qty,
        }],
    });
    vec![
        VoucherLine { ledger: b.inv_ledger.clone(), amount: 0, is_party: false, inventory },
        VoucherLine { ledger: b.capital_ledger.clone(), amount: -1, is_party: false, inventory: None },
        VoucherLine { ledger: b.capital_ledger.clone(), amount: 1, is_party: false, inventory: None },
    ]
}

// --- Demerger (corporate-action) voucher ------------------------------------

/// Whether a corporate-action kind is a de-merge (the printed label varies:
/// "DE-MERGE", "Demerger", "de merge" …).
fn is_demerger_kind(kind: Option<&str>) -> bool {
    kind.map(|k| {
        let norm: String = k.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        norm.starts_with("demerg")
    })
    .unwrap_or(false)
}

/// A group entirely of de-merge lines — renders as the demerger cost-split
/// voucher (consume the parent's lots, re-create retained + demerged lots).
fn is_demerger_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group
            .trades
            .iter()
            .all(|t| t.action == "corporateAction" && is_demerger_kind(t.corporate_action.as_deref()))
}

/// One inventory movement in a demerger voucher.
struct DemInv {
    ledger: String,
    is_debit: bool, // true = receipt (Dr), false = issue/consume (Cr)
    stock_item: String,
    qty: i64,
    cost: i64, // paise, ≥0; 0 = a zero-cost lot (rate/amount omitted)
    batch: String,
    mfdon: NaiveDate,
    godown: String,
}

struct Demerger {
    date: NaiveDate,
    narration: String,
    invs: Vec<DemInv>,
}

/// Whole-unit largest-remainder split of `total` across `weights`, summing to
/// `total` exactly (each share ≈ total × weight / Σweights).
fn largest_remainder(total: i64, weights: &[i64]) -> Vec<i64> {
    let sum: i64 = weights.iter().sum();
    if sum <= 0 || total <= 0 {
        return vec![0; weights.len()];
    }
    let mut base: Vec<i64> = weights.iter().map(|w| total * w / sum).collect();
    let mut assigned: i64 = base.iter().sum();
    // Distribute the leftover to the largest fractional remainders.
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

/// Round `cost × bps / 10000` (paise), half-up.
fn apply_bps(cost: i64, bps: i64) -> i64 {
    (cost * bps + 5000) / 10_000
}

/// Validate a demerger group against the live Tally lots and build its split.
fn build_demerger(group: &TradeGroupRow, tally: &[StockBatchBalance]) -> Result<Demerger> {
    let parent_item = non_blank(group.parent_stock_item.as_deref()).ok_or_else(|| {
        Error::InvalidInput("assign the parent stock item (the security being demerged) before pushing".into())
    })?;
    let bps = group.demerger_cost_bps.ok_or_else(|| {
        Error::InvalidInput("enter the demerger cost % (share of cost moving to the demerged company) before pushing".into())
    })?;
    if !(0..=10_000).contains(&bps) {
        return Err(Error::InvalidInput("the demerger cost % must be between 0 and 100".into()));
    }

    // The demerged company (its stock item / ISIN / total quantity) comes from
    // the report line(s); grouping guarantees one scrip per group.
    let head = &group.trades[0];
    let demerged_item = non_blank(Some(head.stock_item.as_str()))
        .ok_or_else(|| Error::InvalidInput("assign a stock item for the demerged shares before pushing".into()))?;
    let demerged_qty: i64 = group.trades.iter().map(|t| t.quantity).sum();
    if demerged_qty <= 0 {
        return Err(Error::InvalidInput("the demerger has no demerged quantity".into()));
    }

    // Both stocks book under the group's Shares/ETF ledger, routed by ISIN
    // (parent has no ISIN here, so it routes by name → Shares).
    let parent_ledger = inventory_ledger(group, None, parent_item, None)?;
    let demerged_ledger =
        inventory_ledger(group, head.isin.as_deref(), &head.symbol, head.security_name.as_deref())?;

    // The parent's current Tally lots (name match, ignoring case/spacing).
    let want = norm_item(parent_item);
    let lots: Vec<&StockBatchBalance> =
        tally.iter().filter(|b| norm_item(&b.stock_item) == want && b.qty > 0).collect();
    if lots.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no Tally lots found for the parent stock \"{parent_item}\" — check the stock-item name and that Tally is reachable"
        )));
    }
    let total_parent_cost: i64 = lots.iter().map(|l| l.value).sum();
    if total_parent_cost <= 0 {
        return Err(Error::InvalidInput(
            "the parent holding has no acquisition cost to apportion (all lots are zero-cost)".into(),
        ));
    }

    // Split the demerged quantity across lots proportionally by lot quantity.
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let dem_qtys = largest_remainder(demerged_qty, &weights);

    let date = group.trade_date;
    let new_batch = |orig: &str| format!("{orig} Demerged {parent_item} {}", date.format("%Y%m%d"));

    let mut invs = Vec::new();
    // Debits first (retained parent + demerged company), then the consumes.
    for (i, l) in lots.iter().enumerate() {
        let godown = l.godown.clone().unwrap_or_default();
        let dq = dem_qtys[i];
        let demerged_cost = if dq > 0 { apply_bps(l.value, bps) } else { 0 };
        let retained_cost = l.value - demerged_cost;
        // Retained parent lot: same quantity, reduced cost, new dated batch.
        invs.push(DemInv {
            ledger: parent_ledger.to_string(),
            is_debit: true,
            stock_item: parent_item.to_string(),
            qty: l.qty,
            cost: retained_cost,
            batch: new_batch(&l.batch),
            mfdon: date,
            godown: godown.clone(),
        });
        // Demerged company lot: apportioned quantity + cost (skip if it rounds
        // to zero shares).
        if dq > 0 {
            invs.push(DemInv {
                ledger: demerged_ledger.to_string(),
                is_debit: true,
                stock_item: demerged_item.to_string(),
                qty: dq,
                cost: demerged_cost,
                batch: new_batch(&l.batch),
                mfdon: date,
                godown: godown.clone(),
            });
        }
    }
    for l in &lots {
        // Consume the whole original lot at its full original cost.
        invs.push(DemInv {
            ledger: parent_ledger.to_string(),
            is_debit: false,
            stock_item: parent_item.to_string(),
            qty: l.qty,
            cost: l.value,
            batch: l.batch.clone(),
            mfdon: l.acquired.unwrap_or(date),
            godown: l.godown.clone().unwrap_or_default(),
        });
    }

    let retained_pct = format!("{:.2}", (10_000 - bps) as f64 / 100.0);
    let demerged_pct = format!("{:.2}", bps as f64 / 100.0);
    let narration = non_blank(group.narration.as_deref()).map(str::to_string).unwrap_or_else(|| {
        format!("Demerger of {parent_item} in the ratio {retained_pct}% : {demerged_pct}% of acquisition cost")
    });

    Ok(Demerger { date, narration, invs })
}

/// The Shares/ETF ledger a stock books under (mirrors the buy/sell routing).
fn inventory_ledger<'a>(
    group: &'a TradeGroupRow,
    isin: Option<&str>,
    symbol: &str,
    security_name: Option<&str>,
) -> Result<&'a str> {
    if crate::trades::matching::is_etf(isin, symbol, security_name) {
        non_blank(group.etf_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the ETF ledger before pushing".into()))
    } else {
        non_blank(group.shares_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the Shares ledger before pushing".into()))
    }
}

fn norm_item(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Render a demerger group's Journal voucher (cost reallocation across batches).
fn render_demerger_message(group: &TradeGroupRow, tally: &[StockBatchBalance]) -> Result<String> {
    Ok(render_reallocation(group.id, &build_demerger(group, tally)?))
}

/// Serialize a batch-reallocation intermediate (demerger or split) to its
/// `<TALLYMESSAGE>` Journal voucher: inventory bucketed by (ledger, side) so a
/// single Shares book collapses to one Dr / one Cr line that nets to zero.
fn render_reallocation(group_id: i64, d: &Demerger) -> String {
    let remote_id = format!("TALLYBRIDGE-TRADE-{group_id}");

    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{}</DATE>\n", d.date.format("%Y%m%d")));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&d.narration)));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");

    // Bucket inventory by (ledger, side), first-seen order — so a single Shares
    // ledger collapses retained + demerged into one debit line and the consume
    // into one credit line, while a split (Shares + ETF) keeps them apart.
    let mut buckets: Vec<((String, bool), Vec<&DemInv>)> = Vec::new();
    for inv in &d.invs {
        let key = (inv.ledger.clone(), inv.is_debit);
        match buckets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(inv),
            None => buckets.push((key, vec![inv])),
        }
    }
    for ((ledger, is_debit), invs) in &buckets {
        let net: i64 = invs.iter().map(|i| if *is_debit { -i.cost } else { i.cost }).sum();
        let deemed = if net < 0 { "Yes" } else { "No" };
        xml.push_str("<ALLLEDGERENTRIES.LIST>\n");
        xml.push_str(&format!(" <LEDGERNAME>{}</LEDGERNAME>\n", escape(ledger)));
        xml.push_str(&format!(" <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>\n"));
        xml.push_str(" <LEDGERFROMITEM>No</LEDGERFROMITEM>\n");
        xml.push_str(" <ISPARTYLEDGER>No</ISPARTYLEDGER>\n");
        xml.push_str(&format!(" <ISLASTDEEMEDPOSITIVE>{deemed}</ISLASTDEEMEDPOSITIVE>\n"));
        xml.push_str(&format!(" <AMOUNT>{}</AMOUNT>\n", rupees(net)));
        xml.push_str(&format!(" <VATEXPAMOUNT>{}</VATEXPAMOUNT>\n", rupees(net)));
        for inv in invs {
            write_demerger_inventory(&mut xml, inv);
        }
        xml.push_str("</ALLLEDGERENTRIES.LIST>\n");
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    xml
}

fn write_demerger_inventory(xml: &mut String, inv: &DemInv) {
    let signed = if inv.is_debit { -inv.cost } else { inv.cost };
    let deemed = if inv.is_debit { "Yes" } else { "No" };
    let rate = if inv.qty != 0 { inv.cost * 100 / inv.qty } else { 0 };
    xml.push_str(" <INVENTORYALLOCATIONS.LIST>\n");
    xml.push_str(&format!("  <STOCKITEMNAME>{}</STOCKITEMNAME>\n", escape(&inv.stock_item)));
    xml.push_str(&format!("  <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!("  <ISLASTDEEMEDPOSITIVE>{deemed}</ISLASTDEEMEDPOSITIVE>\n"));
    if inv.cost != 0 {
        xml.push_str(&format!("  <RATE>{}/Nos</RATE>\n", rate_str(rate)));
        xml.push_str(&format!("  <AMOUNT>{}</AMOUNT>\n", rupees(signed)));
    }
    xml.push_str(&format!("  <ACTUALQTY> {} Nos</ACTUALQTY>\n", inv.qty));
    xml.push_str(&format!("  <BILLEDQTY> {} Nos</BILLEDQTY>\n", inv.qty));
    xml.push_str("  <BATCHALLOCATIONS.LIST>\n");
    xml.push_str(&format!("   <MFDON>{}</MFDON>\n", inv.mfdon.format("%Y%m%d")));
    xml.push_str(&format!("   <GODOWNNAME>{}</GODOWNNAME>\n", escape(&inv.godown)));
    xml.push_str(&format!("   <BATCHNAME>{}</BATCHNAME>\n", escape(&inv.batch)));
    if inv.cost != 0 {
        xml.push_str(&format!("   <AMOUNT>{}</AMOUNT>\n", rupees(signed)));
    }
    xml.push_str(&format!("   <ACTUALQTY> {} Nos</ACTUALQTY>\n", inv.qty));
    xml.push_str(&format!("   <BILLEDQTY> {} Nos</BILLEDQTY>\n", inv.qty));
    if inv.cost != 0 {
        xml.push_str(&format!("   <BATCHRATE>{}/Nos</BATCHRATE>\n", rate_str(rate)));
    }
    xml.push_str("  </BATCHALLOCATIONS.LIST>\n");
    xml.push_str(" </INVENTORYALLOCATIONS.LIST>\n");
}

/// Preview lines mirroring the demerger XML: one per inventory movement.
fn demerger_lines(d: &Demerger) -> Vec<VoucherLine> {
    d.invs
        .iter()
        .map(|inv| {
            let signed = if inv.is_debit { -inv.cost } else { inv.cost };
            let rate = if inv.qty != 0 { inv.cost * 100 / inv.qty } else { 0 };
            VoucherLine {
                ledger: inv.ledger.clone(),
                amount: signed,
                is_party: false,
                inventory: Some(InventoryPreview {
                    stock_item: inv.stock_item.clone(),
                    qty: inv.qty,
                    rate,
                    batches: vec![BatchAlloc {
                        batch: inv.batch.clone(),
                        mfdon: Some(inv.mfdon),
                        godown: inv.godown.clone(),
                        qty: inv.qty,
                    }],
                }),
            }
        })
        .collect()
}

// --- Split (corporate-action) voucher ---------------------------------------

/// Whether a corporate-action kind is a stock split / consolidation.
fn is_split_kind(kind: Option<&str>) -> bool {
    kind.map(|k| {
        let norm: String = k.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        norm.starts_with("split") || norm.starts_with("consolidat") || norm.starts_with("subdiv")
    })
    .unwrap_or(false)
}

/// A group entirely of split lines — renders as a quantity reallocation on the
/// same stock item (value preserved), reusing the demerger serialization.
fn is_split_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group
            .trades
            .iter()
            .all(|t| t.action == "corporateAction" && is_split_kind(t.corporate_action.as_deref()))
}

/// Build a split as a batch reallocation: consume each Tally lot of the stock
/// and re-receive it with the quantity scaled by `to/from`, keeping the lot's
/// cost (so the per-unit rate scales by the inverse and total value is
/// unchanged). The stock item is the group line's own (editable on Review).
fn build_split(group: &TradeGroupRow, tally: &[StockBatchBalance]) -> Result<Demerger> {
    let from = group.split_ratio_from.filter(|&f| f > 0);
    let to = group.split_ratio_to.filter(|&t| t > 0);
    let (Some(from), Some(to)) = (from, to) else {
        return Err(Error::InvalidInput(
            "enter the split ratio (old : new quantity) before pushing".into(),
        ));
    };

    let head = &group.trades[0];
    let item = non_blank(Some(head.stock_item.as_str()))
        .ok_or_else(|| Error::InvalidInput("assign the stock item being split before pushing".into()))?;
    let ledger = inventory_ledger(group, head.isin.as_deref(), &head.symbol, head.security_name.as_deref())?;

    let want = norm_item(item);
    let lots: Vec<&StockBatchBalance> =
        tally.iter().filter(|b| norm_item(&b.stock_item) == want && b.qty > 0).collect();
    if lots.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no Tally lots found for \"{item}\" — check the stock-item name and that Tally is reachable"
        )));
    }
    let total_cost: i64 = lots.iter().map(|l| l.value).sum();
    if total_cost <= 0 {
        return Err(Error::InvalidInput(
            "the holding has no acquisition cost — a zero-value split can't be booked".into(),
        ));
    }

    let date = group.trade_date;
    let new_batch = |orig: &str| format!("{orig} Split {}", date.format("%Y%m%d"));

    let mut invs = Vec::new();
    for l in &lots {
        let new_qty = (l.qty * to + from / 2) / from; // round(old × to / from)
        if new_qty <= 0 {
            return Err(Error::InvalidInput(format!(
                "lot \"{}\" ({} units) rounds to zero shares under the {from}:{to} ratio",
                l.batch, l.qty
            )));
        }
        // Re-receive the scaled quantity at the same cost (Dr, new dated batch).
        invs.push(DemInv {
            ledger: ledger.to_string(),
            is_debit: true,
            stock_item: item.to_string(),
            qty: new_qty,
            cost: l.value,
            batch: new_batch(&l.batch),
            mfdon: date,
            godown: l.godown.clone().unwrap_or_default(),
        });
        // Consume the original lot at its full cost (Cr).
        invs.push(DemInv {
            ledger: ledger.to_string(),
            is_debit: false,
            stock_item: item.to_string(),
            qty: l.qty,
            cost: l.value,
            batch: l.batch.clone(),
            mfdon: l.acquired.unwrap_or(date),
            godown: l.godown.clone().unwrap_or_default(),
        });
    }

    let narration = non_blank(group.narration.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Split of {item} in the ratio {from}:{to}"));
    Ok(Demerger { date, narration, invs })
}

// --- Rights issue (corporate-action) voucher --------------------------------

/// Whether a corporate-action kind is a rights issue.
fn is_right_issue_kind(kind: Option<&str>) -> bool {
    kind.map(|k| {
        let norm: String = k.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        norm.starts_with("right")
    })
    .unwrap_or(false)
}

/// A group entirely of rights-issue lines — renders as an inventory receipt at
/// the user-entered subscription rate, the shares ledger debited against a
/// suspense ledger credited.
fn is_right_issue_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group
            .trades
            .iter()
            .all(|t| t.action == "corporateAction" && is_right_issue_kind(t.corporate_action.as_deref()))
}

/// Validate a rights-issue group and build its two ledger entries: the Shares/
/// ETF ledger debited (with a "{date} Right Issue" batch) for the subscribed
/// quantity × the review rate, balanced by the suspense ledger credited. The
/// report's printed rate is the *market* rate, not the subscription cost, so the
/// rate is a required review input (`right_issue_rate`, 1e-4 rupees).
fn build_right_issue(group: &TradeGroupRow) -> Result<Vec<Entry>> {
    let qty: i64 = group.trades.iter().map(|t| t.quantity).sum();
    if qty <= 0 {
        return Err(Error::InvalidInput("the rights issue has no quantity".into()));
    }
    let rate = group.right_issue_rate.filter(|&r| r > 0).ok_or_else(|| {
        Error::InvalidInput("enter the rights-issue subscription rate before pushing".into())
    })?;
    let t0 = &group.trades[0];
    let stock_item = non_blank(Some(t0.stock_item.as_str()))
        .ok_or_else(|| Error::InvalidInput("assign a stock item for the rights shares before pushing".into()))?
        .to_string();
    let inv_ledger =
        inventory_ledger(group, t0.isin.as_deref(), &t0.symbol, t0.security_name.as_deref())?.to_string();
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown before pushing".into()))?
        .to_string();
    let suspense = non_blank(group.suspense_ledger_name.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the suspense ledger before pushing".into()))?
        .to_string();

    let amount = value_paise(qty, rate);
    let batch = format!("{} Right Issue", group.trade_date.format("%Y%m%d"));
    Ok(vec![
        Entry {
            ledger: inv_ledger,
            amount: -amount, // shares received (debited)
            is_party: false,
            inventory: vec![Inv {
                stock_item,
                rate,
                qty,
                amount: -amount,
                batches: vec![Batch {
                    name: batch,
                    mfdon: Some(group.trade_date),
                    godown,
                    rate,
                    qty,
                    amount: -amount,
                }],
            }],
        },
        Entry { ledger: suspense, amount, is_party: false, inventory: Vec::new() },
    ])
}

/// Render a rights-issue group's Journal voucher (shares Dr, suspense Cr).
fn render_right_issue_message(group: &TradeGroupRow) -> Result<String> {
    let entries = build_right_issue(group)?;
    let narration = narration_of(group);
    let remote_id = format!("TALLYBRIDGE-TRADE-{}", group.id);

    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{}</DATE>\n", group.trade_date.format("%Y%m%d")));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&narration)));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");
    for e in &entries {
        write_entry(&mut xml, e);
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    Ok(xml)
}

fn write_entry(xml: &mut String, e: &Entry) {
    let deemed = if e.amount < 0 { "Yes" } else { "No" };
    xml.push_str("<ALLLEDGERENTRIES.LIST>\n");
    xml.push_str(&format!(" <LEDGERNAME>{}</LEDGERNAME>\n", escape(&e.ledger)));
    xml.push_str(&format!(" <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>\n"));
    xml.push_str(" <LEDGERFROMITEM>No</LEDGERFROMITEM>\n");
    xml.push_str(&format!(
        " <ISPARTYLEDGER>{}</ISPARTYLEDGER>\n",
        if e.is_party { "Yes" } else { "No" }
    ));
    xml.push_str(&format!(" <ISLASTDEEMEDPOSITIVE>{deemed}</ISLASTDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!(" <AMOUNT>{}</AMOUNT>\n", rupees(e.amount)));
    xml.push_str(&format!(" <VATEXPAMOUNT>{}</VATEXPAMOUNT>\n", rupees(e.amount)));
    for inv in &e.inventory {
        write_inventory(xml, inv);
    }
    xml.push_str("</ALLLEDGERENTRIES.LIST>\n");
}

fn write_inventory(xml: &mut String, inv: &Inv) {
    let deemed = if inv.amount < 0 { "Yes" } else { "No" };
    xml.push_str(" <INVENTORYALLOCATIONS.LIST>\n");
    xml.push_str(&format!("  <STOCKITEMNAME>{}</STOCKITEMNAME>\n", escape(&inv.stock_item)));
    xml.push_str(&format!("  <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!("  <ISLASTDEEMEDPOSITIVE>{deemed}</ISLASTDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!("  <RATE>{}/Nos</RATE>\n", rate_str(inv.rate)));
    xml.push_str(&format!("  <AMOUNT>{}</AMOUNT>\n", rupees(inv.amount)));
    xml.push_str(&format!("  <ACTUALQTY> {} Nos</ACTUALQTY>\n", inv.qty));
    xml.push_str(&format!("  <BILLEDQTY> {} Nos</BILLEDQTY>\n", inv.qty));
    for b in &inv.batches {
        write_batch(xml, b);
    }
    xml.push_str(" </INVENTORYALLOCATIONS.LIST>\n");
}

fn write_batch(xml: &mut String, b: &Batch) {
    xml.push_str("  <BATCHALLOCATIONS.LIST>\n");
    if let Some(d) = b.mfdon {
        xml.push_str(&format!("   <MFDON>{}</MFDON>\n", d.format("%Y%m%d")));
    }
    xml.push_str(&format!("   <GODOWNNAME>{}</GODOWNNAME>\n", escape(&b.godown)));
    xml.push_str(&format!("   <BATCHNAME>{}</BATCHNAME>\n", escape(&b.name)));
    xml.push_str(&format!("   <AMOUNT>{}</AMOUNT>\n", rupees(b.amount)));
    xml.push_str(&format!("   <ACTUALQTY> {} Nos</ACTUALQTY>\n", b.qty));
    xml.push_str(&format!("   <BILLEDQTY> {} Nos</BILLEDQTY>\n", b.qty));
    xml.push_str(&format!("   <BATCHRATE>{}/Nos</BATCHRATE>\n", rate_str(b.rate)));
    xml.push_str("  </BATCHALLOCATIONS.LIST>\n");
}

/// Paise → Tally decimal string ("-39673.00").
fn rupees(paise: i64) -> String {
    let sign = if paise < 0 { "-" } else { "" };
    let a = paise.abs();
    format!("{sign}{}.{:02}", a / 100, a % 100)
}

/// 1e-4-rupee rate → decimal string, at least 2 dp, 4 when the contract's
/// WAP carries them ("795.00", "72.9437").
fn rate_str(rate: i64) -> String {
    let sign = if rate < 0 { "-" } else { "" };
    let a = rate.abs();
    let (whole, frac) = (a / 10_000, a % 10_000);
    if frac % 100 == 0 {
        format!("{sign}{whole}.{:02}", frac / 100)
    } else {
        format!("{sign}{whole}.{frac:04}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{StockBatchBalance, TradeCharge, TradeGroupRow, TradeLine};
    use crate::trades::holdings::fifo_allocate;
    use chrono::NaiveDate;

    fn line_isin(id: i64, symbol: &str, isin: &str, action: &str, qty: i64, rate: i64) -> TradeLine {
        TradeLine { isin: Some(isin.into()), ..line(id, symbol, action, qty, rate) }
    }

    fn line(id: i64, symbol: &str, action: &str, qty: i64, rate: i64) -> TradeLine {
        TradeLine {
            id,
            isin: None,
            symbol: symbol.into(),
            security_name: None,
            action: action.into(),
            corporate_action: (action == "corporateAction").then(|| "BONUS".into()),
            quantity: qty,
            rate,
            amount: value_paise(qty, rate),
            exchange: None,
            order_no: None,
            trade_ref: None,
            stock_item: symbol.into(),
            dedupe_key: String::new(),
        }
    }

    fn charge(name: &str, amount: i64, ledger: Option<&str>) -> TradeCharge {
        TradeCharge {
            id: 0,
            kind: crate::trades::charges::charge_kind(name).into(),
            name: name.into(),
            amount,
            ledger_guid: ledger.map(|l| format!("guid-{l}")),
            ledger_name: ledger.map(Into::into),
        }
    }

    fn group(trades: Vec<TradeLine>, charges: Vec<TradeCharge>) -> TradeGroupRow {
        TradeGroupRow {
            id: 1,
            broker: "nj".into(),
            investor: "NAVIN".into(),
            demat: None,
            trade_date: NaiveDate::from_ymd_opt(2025, 5, 26).unwrap(),
            contract_no: Some("110987".into()),
            source_kind: "contractNote".into(),
            company: Some("Navin Hasmukhlal Desai 2425".into()),
            broker_ledger_guid: Some("bl".into()),
            broker_ledger_name: Some("Broker - NJ India Invest Pvt Ltd (Margin)".into()),
            shares_ledger_guid: Some("sh".into()),
            shares_ledger_name: Some("Shares".into()),
            etf_ledger_guid: None,
            etf_ledger_name: Some("ETF".into()),
            capital_ledger_guid: Some("cap".into()),
            capital_ledger_name: Some("Cap - Navin Hasmukhlal Desai".into()),
            parent_stock_item: None,
            demerger_cost_bps: None,
            split_ratio_from: None,
            split_ratio_to: None,
            right_issue_rate: None,
            suspense_ledger_guid: None,
            suspense_ledger_name: None,
            godown: Some("NJ India Invest Pvt Ltd".into()),
            net_obligation: None,
            narration: None,
            tally_voucher_id: None,
            deleted: false,
            deleted_comment: None,
            file_name: "f".into(),
            imported_at: chrono::Utc::now().naive_utc(),
            trades,
            charges,
        }
    }

    fn bal(item: &str, godown: &str, batch: &str, acquired: &str, qty: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some(godown.into()),
            batch: batch.into(),
            acquired: Some(NaiveDate::parse_from_str(acquired, "%Y-%m-%d").unwrap()),
            qty,
            rate: 0,
            value: 0,
        }
    }

    /// Every top-level ledger AMOUNT, for the zero-sum balance check.
    fn ledger_amounts(xml: &str) -> Vec<i64> {
        xml.lines()
            .filter(|l| l.starts_with(" <AMOUNT>")) // one leading space = ledger level
            .map(|l| {
                let v = l.trim().replace("<AMOUNT>", "").replace("</AMOUNT>", "");
                (v.parse::<f64>().unwrap() * 100.0).round() as i64
            })
            .collect()
    }

    #[test]
    fn sell_voucher_matches_the_template_shape() {
        // SBIN 50 @795 sold from a pre-existing 2020-05-18 batch; 77 of charges;
        // broker receivable 39673.00.
        let g = group(
            vec![line(1, "SBIN", "sell", 50, 7_950_000)],
            vec![
                charge("Demat Charges", 1_000, Some("Exps - (Trading) Demat Charges")),
                charge("Brokerage", 2_000, Some("Exps - (Trading) Brokerage")),
                charge("STT", 4_000, Some("Exps - (Trading) STT")),
                charge("IGST", 563, Some("Exps - (Trading) GST - IGST")),
                charge("TOC NSE", 118, Some("Exps - (Trading) TOC NSE")),
                charge("SEBI", 4, Some("Exps - (Trading) TOC SEBI")),
                charge("IPF", 4, Some("Exps - (Trading) TOC IPF")),
                charge("Rounding", 11, Some("Exps - (Trading) Rounding")),
            ],
        );
        let tally = vec![bal("SBIN", "NJ India Invest Pvt Ltd", "20200518", "2020-05-18", 100)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo, &[]).unwrap();

        assert!(xml.contains("REMOTEID=\"TALLYBRIDGE-TRADE-1\""));
        assert!(xml.contains("<DATE>20250526</DATE>"));
        assert!(xml.contains("<PARTYLEDGERNAME>Broker - NJ India Invest Pvt Ltd (Margin)</PARTYLEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>-39673.00</AMOUNT>")); // broker Dr
        assert!(xml.contains("<AMOUNT>39750.00</AMOUNT>")); // shares Cr
        assert!(xml.contains("<STOCKITEMNAME>SBIN</STOCKITEMNAME>"));
        assert!(xml.contains("<RATE>795.00/Nos</RATE>"));
        // Batch allocation drawn FIFO from the 2020-05-18 lot.
        assert!(xml.contains("<BATCHALLOCATIONS.LIST>"));
        assert!(xml.contains("<GODOWNNAME>NJ India Invest Pvt Ltd</GODOWNNAME>"));
        assert!(xml.contains("<BATCHNAME>20200518</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20200518</MFDON>"));
        assert!(xml.contains("<BATCHRATE>795.00/Nos</BATCHRATE>"));

        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn a_credit_charge_is_credited_not_debited() {
        // A rounding adjustment printed as CR (not DR) is a negative
        // TradeCharge.amount — the renderer must credit its expense ledger
        // (reducing the cost), not debit it like every other charge, and the
        // voucher must still balance to zero.
        let g = group(
            vec![line(1, "SBIN", "sell", 50, 7_950_000)],
            vec![
                charge("STT", 4_000, Some("Exps - (Trading) STT")),
                charge("Rounding", -11, Some("Exps - (Trading) Rounding")),
            ],
        );
        let tally = vec![bal("SBIN", "NJ India Invest Pvt Ltd", "20200518", "2020-05-18", 100)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo, &[]).unwrap();
        // The credit line is positive (Cr) in Tally's convention, unlike the
        // STT debit line right above it.
        assert!(xml.contains("<LEDGERNAME>Exps - (Trading) STT</LEDGERNAME>\n <ISDEEMEDPOSITIVE>Yes"));
        assert!(xml.contains(
            "<LEDGERNAME>Exps - (Trading) Rounding</LEDGERNAME>\n <ISDEEMEDPOSITIVE>No"
        ));
        assert!(xml.contains("<AMOUNT>0.11</AMOUNT>")); // the credit, positive
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn buy_creates_a_pur_batch() {
        let g = group(vec![line(1, "JSWINFRA", "buy", 50, 3_237_500)], vec![charge(
            "STT",
            3_200,
            Some("Exps - (Trading) STT"),
        )]);
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo, &[]).unwrap();
        assert!(xml.contains("<BATCHNAME>20250526 Pur</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20250526</MFDON>"));
        // Shares debited (buy), broker credited (payable).
        assert!(xml.contains("<AMOUNT>-16187.50</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn mixed_note_books_shares_and_etf_under_their_own_ledgers() {
        // One note with an equity share (INE…) and a gold ETF (INF…): the
        // share must book under "Shares", the ETF under "ETF", in the same
        // voucher, and it must still balance.
        let g = group(
            vec![
                line_isin(1, "BAJAJHFL", "INE377Y01014", "buy", 10, 1_616_000),
                line_isin(2, "GOLDBEES", "INF204KB17I5", "buy", 100, 730_000),
            ],
            vec![charge("STT", 3_200, Some("Exps - (Trading) STT"))],
        );
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo, &[]).unwrap();

        // Both inventory ledgers appear, each with its own stock item.
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>"));
        assert!(xml.contains("<LEDGERNAME>ETF</LEDGERNAME>"));
        assert!(xml.contains("<STOCKITEMNAME>BAJAJHFL</STOCKITEMNAME>"));
        assert!(xml.contains("<STOCKITEMNAME>GOLDBEES</STOCKITEMNAME>"));
        // Shares Dr = 10 × 161.60 = 1616.00; ETF Dr = 100 × 73.00 = 7300.00.
        assert!(xml.contains("<AMOUNT>-1616.00</AMOUNT>"));
        assert!(xml.contains("<AMOUNT>-7300.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);

        // The preview mirrors it: one Shares line and one ETF line.
        let p = preview(&g, &fifo, &[]);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
        assert!(p.lines.iter().any(|l| l.ledger == "ETF" && l.inventory.is_some()));
    }

    #[test]
    fn etf_trade_without_an_etf_ledger_is_blocked() {
        let mut g = group(vec![line_isin(1, "GOLDBEES", "INF204KB17I5", "buy", 100, 730_000)], vec![]);
        g.etf_ledger_name = None; // no ETF ledger assigned
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let err = render_trade_message(&g, &fifo, &[]).unwrap_err().to_string();
        assert!(err.contains("ETF ledger"), "{err}");
        // A pure-shares note is unaffected by the missing ETF ledger.
        let shares = group(vec![line_isin(1, "BAJAJHFL", "INE377Y01014", "buy", 10, 1_616_000)], vec![]);
        let mut shares = shares;
        shares.etf_ledger_name = None;
        let fifo2 = fifo_allocate(&[], std::slice::from_ref(&shares));
        assert!(render_trade_message(&shares, &fifo2, &[]).is_ok());
    }

    #[test]
    fn split_sell_across_two_batches_still_balances() {
        // Sell 60 SBIN @800: 40 from an old lot, 20 from a newer lot.
        let g = group(vec![line(7, "SBIN", "sell", 60, 8_000_000)], vec![]);
        let tally = vec![
            bal("SBIN", "NJ India Invest Pvt Ltd", "oldlot", "2020-01-01", 40),
            bal("SBIN", "NJ India Invest Pvt Ltd", "newlot", "2023-01-01", 100),
        ];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo, &[]).unwrap();
        assert!(xml.contains("<BATCHNAME>oldlot</BATCHNAME>"));
        assert!(xml.contains("<BATCHNAME>newlot</BATCHNAME>"));
        // Two batch amounts: 40*800=32000, 20*800=16000; inventory 48000 Cr.
        assert!(xml.contains("<AMOUNT>48000.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn preview_mirrors_the_render_and_flags_blocks() {
        let g = group(vec![line(1, "SBIN", "sell", 50, 7_950_000)], vec![charge(
            "STT",
            4_000,
            Some("Exps - (Trading) STT"),
        )]);
        let tally = vec![bal("SBIN", "NJ India Invest Pvt Ltd", "b", "2020-05-18", 100)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let p = preview(&g, &fifo, &[]);
        assert!(!p.blocked);
        let party = p.lines.iter().find(|l| l.is_party).unwrap();
        assert!(party.amount < 0); // broker debited
        let shares = p.lines.iter().find(|l| l.inventory.is_some()).unwrap();
        let inv = shares.inventory.as_ref().unwrap();
        assert_eq!(inv.stock_item, "SBIN");
        assert_eq!(inv.batches.len(), 1);
        assert_eq!(inv.batches[0].qty, 50);

        // A short holding blocks the group with a reason (nothing rendered).
        let fifo_short = fifo_allocate(&[], std::slice::from_ref(&g));
        let blocked = preview(&g, &fifo_short, &[]);
        assert!(blocked.blocked);
        assert!(blocked.block_reason.unwrap().contains("batch stock"));
        assert!(render_trade_message(&g, &fifo_short, &[]).is_err());
    }

    /// A non-bonus corporate action with a custom printed kind.
    fn ca_line(id: i64, symbol: &str, isin: &str, kind: &str, qty: i64) -> TradeLine {
        TradeLine {
            corporate_action: Some(kind.into()),
            ..line_isin(id, symbol, isin, "corporateAction", qty, 0)
        }
    }

    #[test]
    fn bonus_voucher_is_a_zero_cost_receipt_balanced_on_capital() {
        // Reliance bonus of 5 (+1 in a second lot) → one 6-share receipt into a
        // "{date} Bonus" batch, zero value, with the ±0.01 capital pair.
        let g = group(
            vec![
                ca_line(1, "RELIANCE", "INE002A01018", "BONUS", 5),
                ca_line(2, "RELIANCE", "INE002A01018", "BONUS", 1),
            ],
            vec![],
        );
        let xml = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap();

        assert!(xml.contains("REMOTEID=\"TALLYBRIDGE-TRADE-1\""));
        assert!(xml.contains("<DATE>20250526</DATE>"));
        // No party ledger on a bonus voucher.
        assert!(!xml.contains("<PARTYLEDGERNAME>"));
        // Zero-value receipt of 6 shares under the Shares ledger.
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>"));
        assert!(xml.contains("<STOCKITEMNAME>RELIANCE</STOCKITEMNAME>"));
        assert!(xml.contains("<ACTUALQTY> 6 Nos</ACTUALQTY>"));
        assert!(xml.contains("<BATCHNAME>20250526 Bonus</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20250526</MFDON>"));
        assert!(xml.contains("<GODOWNNAME>NJ India Invest Pvt Ltd</GODOWNNAME>"));
        // The inventory line carries no rate/amount (zero cost).
        assert!(!xml.contains("<RATE>"));
        // Self-cancelling capital pair (Dr 0.01 / Cr 0.01) on the investor's cap.
        assert!(xml.contains("<LEDGERNAME>Cap - Navin Hasmukhlal Desai</LEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>-0.01</AMOUNT>"));
        assert!(xml.contains("<AMOUNT>0.01</AMOUNT>"));

        // The preview mirrors it: a receipt line plus two capital lines.
        let p = preview(&g, &FifoPlan::default(), &[]);
        assert!(!p.blocked);
        assert_eq!(p.lines.len(), 3);
        assert!(p.lines[0].inventory.as_ref().unwrap().batches[0].batch.ends_with("Bonus"));
    }

    #[test]
    fn bonus_without_a_capital_ledger_is_blocked() {
        let mut g = group(vec![ca_line(1, "RELIANCE", "INE002A01018", "BONUS", 5)], vec![]);
        g.capital_ledger_name = None;
        let err = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string();
        assert!(err.contains("capital ledger"), "{err}");
        assert!(preview(&g, &FifoPlan::default(), &[]).blocked);
    }

    #[test]
    fn split_scales_quantity_and_preserves_value() {
        // A 1:5 split of ITC: two lots (10 @ ₹1951.71, 280 @ 0). Each lot is
        // consumed at full cost and re-received at 5× quantity for the SAME cost
        // (per-unit rate ÷5); the voucher nets to zero.
        let mut g = group(vec![ca_line(1, "ITC Ltd", "INE154A01025", "SPLIT", 0)], vec![]);
        g.split_ratio_from = Some(1);
        g.split_ratio_to = Some(5);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 1, 13).unwrap();
        let tally = vec![
            bal_val("ITC Ltd", "20200710 Pur", "2020-07-10", 10, 195171),
            bal_val("ITC Ltd", "20100812 Bonus", "2010-08-12", 280, 0),
        ];
        let xml = render_trade_message(&g, &FifoPlan::default(), &tally).unwrap();

        // Same stock item throughout; single Shares ledger; balances to zero.
        assert!(xml.contains("<STOCKITEMNAME>ITC Ltd</STOCKITEMNAME>"));
        assert!(!xml.contains("<STOCKITEMNAME>ITC Hotels"));
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        // Re-received 50 units (10×5) at the original ₹1951.71 (rate ÷5 = 39.03).
        assert!(xml.contains("<ACTUALQTY> 50 Nos</ACTUALQTY>"));
        assert!(xml.contains("<AMOUNT>-1951.71</AMOUNT>")); // re-receive (Dr)
        assert!(xml.contains("<AMOUNT>1951.71</AMOUNT>")); // consume (Cr)
        assert!(xml.contains("<BATCHNAME>20200710 Pur Split 20250113</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20250113</MFDON>"));
        // Zero-cost bonus lot: 280 → 1400, no rate/amount.
        assert!(xml.contains("<ACTUALQTY> 1400 Nos</ACTUALQTY>"));

        let p = preview(&g, &FifoPlan::default(), &tally);
        assert!(!p.blocked, "{:?}", p.block_reason);
    }

    #[test]
    fn split_without_a_ratio_is_blocked() {
        let g = group(vec![ca_line(1, "ITC Ltd", "INE154A01025", "SPLIT", 0)], vec![]);
        let err = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string();
        assert!(err.contains("split ratio"), "{err}");
    }

    #[test]
    fn refusals() {
        let empty_fifo = FifoPlan::default();
        // Corporate actions the renderer doesn't handle (e.g. a merger) pend.
        let ca = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "MERGER", 4)], vec![]);
        assert!(matches!(
            render_trade_message(&ca, &empty_fifo, &[]),
            Err(Error::NotImplemented(_))
        ));

        // A charge without its expense ledger cannot render.
        let g = group(vec![line(1, "SBIN", "buy", 50, 7_950_000)], vec![charge("STT", 4_000, None)]);
        assert!(render_trade_message(&g, &empty_fifo, &[]).is_err());
    }

    fn bal_val(item: &str, batch: &str, acquired: &str, qty: i64, value: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some("Main Location".into()),
            batch: batch.into(),
            acquired: Some(NaiveDate::parse_from_str(acquired, "%Y-%m-%d").unwrap()),
            qty,
            rate: 0,
            value,
        }
    }

    #[test]
    fn demerger_splits_each_parent_lot_by_cost_ratio() {
        // ITC → ITC + ITC Hotels, 13.51% of cost to ITC Hotels, 1 new per 10 ITC.
        // Parent lots: 10 @ ₹1951.71 (purchased) + 280 @ 0 (bonus). Demerged
        // total from the report = 29 (1 + 28). Books under the single Shares
        // ledger; matches the verified sample's amounts.
        let mut g = group(vec![ca_line(1, "ITC Hotels Ltd", "INE379A01028", "DE-MERGE", 29)], vec![]);
        g.parent_stock_item = Some("ITC Ltd".into());
        g.demerger_cost_bps = Some(1351); // 13.51%
        g.trade_date = NaiveDate::from_ymd_opt(2025, 1, 13).unwrap();
        let tally = vec![
            bal_val("ITC Ltd", "20200710 Pur", "2020-07-10", 10, 195171),
            bal_val("ITC Ltd", "20100812 Bonus", "2010-08-12", 280, 0),
        ];
        let xml = render_trade_message(&g, &FifoPlan::default(), &tally).unwrap();

        assert!(xml.contains("<DATE>20250113</DATE>"));
        // Purchased lot: ITC Hotels gets 1 @ ₹263.68 (13.51%), ITC keeps ₹1688.03.
        assert!(xml.contains("<STOCKITEMNAME>ITC Hotels Ltd</STOCKITEMNAME>"));
        assert!(xml.contains("<AMOUNT>-263.68</AMOUNT>")); // demerged receipt (Dr)
        assert!(xml.contains("<BATCHNAME>20200710 Pur Demerged ITC Ltd 20250113</BATCHNAME>"));
        assert!(xml.contains("<BATCHNAME>20100812 Bonus Demerged ITC Ltd 20250113</BATCHNAME>"));
        // Consume the original lot at full cost (Cr), mfdon = original date.
        assert!(xml.contains("<BATCHNAME>20200710 Pur</BATCHNAME>"));
        assert!(xml.contains("<AMOUNT>1951.71</AMOUNT>")); // parent consume (Cr)
        // New batches carry the demerge date as mfdon.
        assert!(xml.contains("<MFDON>20250113</MFDON>"));
        // Single Shares ledger for both stocks; the whole voucher balances.
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>"));
        assert!(!xml.contains("<LEDGERNAME>ITC"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);

        // 28 demerged ITC Hotels shares come from the zero-cost bonus lot (no rate).
        assert!(xml.contains("<ACTUALQTY> 28 Nos</ACTUALQTY>"));

        // Preview mirrors it and isn't blocked.
        let p = preview(&g, &FifoPlan::default(), &tally);
        assert!(!p.blocked, "{:?}", p.block_reason);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
    }

    #[test]
    fn demerger_is_blocked_without_parent_or_ratio_or_lots() {
        let mut g = group(vec![ca_line(1, "ITC Hotels Ltd", "INE379A01028", "DE-MERGE", 29)], vec![]);
        // No parent stock item / ratio yet.
        assert!(render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string().contains("parent stock"));
        g.parent_stock_item = Some("ITC Ltd".into());
        assert!(render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string().contains("cost %"));
        g.demerger_cost_bps = Some(1351);
        // Ratio set but no Tally lots for the parent → blocked.
        let err = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string();
        assert!(err.contains("no Tally lots"), "{err}");
    }

    #[test]
    fn right_issue_receipts_shares_against_suspense_at_the_review_rate() {
        // A rights issue of 20 shares subscribed at ₹150 each: the Shares ledger
        // is debited 20 × 150 = ₹3000 into a "{date} Right Issue" batch and the
        // suspense ledger is credited the same; the voucher balances to zero.
        let mut g = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "RIGHT ISSUE", 20)], vec![]);
        g.right_issue_rate = Some(1_500_000); // ₹150.00 in 1e-4 rupees
        g.suspense_ledger_name = Some("Suspense A/c".into());
        let xml = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap();

        assert!(xml.contains("REMOTEID=\"TALLYBRIDGE-TRADE-1\""));
        assert!(xml.contains("<DATE>20250526</DATE>"));
        // No party ledger on a rights-issue voucher.
        assert!(!xml.contains("<PARTYLEDGERNAME>"));
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>"));
        assert!(xml.contains("<LEDGERNAME>Suspense A/c</LEDGERNAME>"));
        assert!(xml.contains("<STOCKITEMNAME>TATACONSUM</STOCKITEMNAME>"));
        assert!(xml.contains("<RATE>150.00/Nos</RATE>"));
        assert!(xml.contains("<ACTUALQTY> 20 Nos</ACTUALQTY>"));
        assert!(xml.contains("<BATCHNAME>20250526 Right Issue</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20250526</MFDON>"));
        assert!(xml.contains("<GODOWNNAME>NJ India Invest Pvt Ltd</GODOWNNAME>"));
        assert!(xml.contains("<AMOUNT>-3000.00</AMOUNT>")); // shares Dr
        assert!(xml.contains("<AMOUNT>3000.00</AMOUNT>")); // suspense Cr
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);

        let p = preview(&g, &FifoPlan::default(), &[]);
        assert!(!p.blocked, "{:?}", p.block_reason);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
    }

    #[test]
    fn right_issue_is_blocked_without_rate_or_suspense() {
        let mut g = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "RIGHT ISSUE", 20)], vec![]);
        // No subscription rate yet.
        let err = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string();
        assert!(err.contains("subscription rate"), "{err}");
        g.right_issue_rate = Some(1_500_000);
        // Rate set but no suspense ledger → blocked.
        let err = render_trade_message(&g, &FifoPlan::default(), &[]).unwrap_err().to_string();
        assert!(err.contains("suspense ledger"), "{err}");
        assert!(preview(&g, &FifoPlan::default(), &[]).blocked);
    }

    #[test]
    fn four_decimal_rates_survive() {
        assert_eq!(rate_str(729_437), "72.9437");
        assert_eq!(rate_str(7_950_000), "795.00");
        assert_eq!(rupees(-3_967_300), "-39673.00");
        assert_eq!(rupees(5), "0.05");
    }
}
