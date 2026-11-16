//! Trade-group → Tally Journal voucher XML (+ a structured preview).
//!
//! One trade group renders as one Journal voucher (mirrors the verified
//! template): the broker's margin ledger is the party side carrying the
//! pay-in/pay-out obligation, inventory moves under the group's Shares ledger
//! (buys debit / sells credit, one `INVENTORYALLOCATIONS.LIST` per line), and
//! every charge debits its own expense ledger. Each inventory line carries a
//! `BATCHALLOCATIONS.LIST`: a **buy** creates a new batch `"{YYYYMMDD} Pur"`
//! (trade date; `"{YYYYMMDD}a Pur"`, `"…b Pur"` … when the stock receives lots
//! at several costs that day in that godown), a **sell** draws from existing
//! batches **FIFO** — every batch name, draw and corporate-action lot comes
//! from the company's replay (`trades::holdings::FifoPlan`), recomputed live
//! from Tally on every load, never persisted.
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
use crate::trades::holding_period;
use crate::trades::holdings::{acquisition_date, FifoPlan};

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
    /// The base value (rate × qty), signed (negative = a buy debit).
    amount: i64,
    /// Additional cost of acquisition folded into the stock item on a buy — the
    /// deductible charges allocated to this line, signed (negative = a debit).
    /// Zero on a sell.
    addl_amount: i64,
    /// The deductible charges making up `addl_amount`, as `(ledger, signed
    /// paise)` — rendered as the batch's `ADDITIONALDETAILS.LIST`.
    addl_details: Vec<(String, i64)>,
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

/// The narration for a group (the user's, else the auto-filled contract +
/// trade summary — the same text the Classify Trades screen fills in).
fn narration_of(group: &TradeGroupRow) -> String {
    group
        .narration
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::trades::classify::default_narration(group))
}

/// Build the ordered ledger entries for a group given its FIFO plan, or return
/// the reason the group cannot be pushed (blocked).
fn build_entries(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Vec<Entry>> {
    if group.trades.iter().any(|t| t.action == "corporateAction") {
        return Err(Error::NotImplemented("corporate-action trade vouchers are pending review"));
    }
    if group.trades.iter().any(|t| crate::trades::is_gift_out_line(&t.action, t.corporate_action.as_deref())) {
        return Err(Error::InvalidInput("a gift can't share a voucher with trades".into()));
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

    // Charges are split across the group's scrips: on a buy each scrip's
    // deductible share folds into its cost of acquisition; on a sell it stays
    // expensed (and reduces the gain in the separate CG voucher).
    let split = crate::trades::charge_split::ChargeSplit::compute(group)?;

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
                // Deductible charges allocated to this scrip become additional
                // cost of acquisition (Tally ADDLAMOUNT + ADDITIONALDETAILS).
                let addl = split.line_deductible_total(group, t.id);
                let details: Vec<(String, i64)> = split
                    .line_deductible_details(group, t.id)
                    .into_iter()
                    .map(|(ledger, a)| (ledger, -a)) // a debit adds to cost
                    .collect();
                b.buy_total += amt;
                b.buy_addl += addl;
                b.buys.push(Inv {
                    stock_item: t.stock_item.clone(),
                    rate: t.rate,
                    qty: t.quantity,
                    amount: -amt, // inventory debited on a buy (base value)
                    addl_amount: -addl,
                    addl_details: details,
                    batches: vec![Batch {
                        name: fifo
                            .receipt_batch(group.id, t.id)
                            .map(str::to_string)
                            .unwrap_or_else(|| batch_name.clone()),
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
                    addl_amount: 0,
                    addl_details: Vec::new(),
                    batches,
                });
            }
            _ => {}
        }
    }

    let buy_total: i64 = buckets.iter().map(|b| b.buy_total).sum();
    let sell_total: i64 = buckets.iter().map(|b| b.sell_total).sum();
    let charge_total: i64 = group.charges.iter().map(|c| c.amount).sum();
    // Balances the voucher: positive = payable to the broker (credit). Every
    // charge is still owed to the broker (deductible ones just move into stock
    // cost rather than an expense), so this is unchanged and ledger-agnostic.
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
            // The Shares/ETF debit carries the base value plus the deductible
            // charges folded into cost.
            entries.push(Entry {
                ledger: b.ledger.clone(),
                amount: -(b.buy_total + b.buy_addl),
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
    // Charge ledger lines: a non-deductible charge (STT) is expensed whole; a
    // deductible charge's buy portion is already folded into stock cost, so only
    // its *sell* portion remains as an expense line.
    for (i, c) in group.charges.iter().enumerate() {
        let expense = if c.deductible { split.charge_sell_share(group, i) } else { c.amount };
        if expense == 0 {
            continue;
        }
        entries.push(Entry {
            ledger: c.ledger_name.clone().unwrap_or_default(),
            amount: -expense,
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
    /// Σ base buy value (rate × qty), excluding folded-in charges.
    buy_total: i64,
    /// Σ deductible charges folded into buy costs under this ledger.
    buy_addl: i64,
    sells: Vec<Inv>,
    sell_total: i64,
}

impl Bucket {
    fn new(ledger: &str) -> Self {
        Bucket {
            ledger: ledger.to_string(),
            buys: Vec::new(),
            buy_total: 0,
            buy_addl: 0,
            sells: Vec::new(),
            sell_total: 0,
        }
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

/// Render the `<TALLYMESSAGE>` block for one trade group. `fifo` is the
/// company's replay: sell allocations, receipt batch names, and the lots a
/// demerger / split / merger acts on.
pub fn render_trade_message(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<String> {
    let lots = fifo.ca_lots(group.id);
    if is_bonus_group(group) {
        return render_bonus_message(group, fifo);
    }
    if is_demerger_group(group) {
        return render_demerger_message(group, lots);
    }
    if is_split_group(group) {
        return Ok(render_reallocation(group.id, &build_split(group, lots)?));
    }
    if is_merger_group(group) {
        return Ok(render_reallocation(group.id, &build_merger(group, lots)?));
    }
    if is_right_issue_group(group) || is_ipo_group(group) {
        return render_right_issue_message(group, fifo);
    }
    if is_buyback_group(group) {
        let entries = build_buyback(group, fifo)?;
        return Ok(render_journal(group, &entries, group.broker_ledger_name.as_deref()));
    }
    if is_gift_in_group(group) || is_gift_out_group(group) {
        return Ok(render_gift(group.id, &build_gift(group, fifo)?));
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
pub fn preview(group: &TradeGroupRow, fifo: &FifoPlan) -> TradeVoucherPreview {
    let tally = fifo.ca_lots(group.id);
    let base = TradeVoucherPreview {
        group_id: group.id,
        date: group.trade_date,
        investor: group.investor.clone(),
        contract_no: group.contract_no.clone(),
        narration: narration_of(group),
        blocked: false,
        block_reason: None,
        lines: Vec::new(),
        capital_gains: false,
        ..Default::default()
    };
    if is_bonus_group(group) {
        return match build_bonus(group, fifo) {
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
    if is_merger_group(group) {
        return match build_merger(group, tally) {
            Ok(d) => TradeVoucherPreview { narration: d.narration.clone(), lines: demerger_lines(&d), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_buyback_group(group) {
        return match build_buyback(group, fifo) {
            Ok(entries) => TradeVoucherPreview { lines: entries.iter().map(entry_to_line).collect(), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_right_issue_group(group) || is_ipo_group(group) {
        return match build_right_issue(group, fifo) {
            Ok(entries) => TradeVoucherPreview { lines: entries.iter().map(entry_to_line).collect(), ..base },
            Err(e) => TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..base },
        };
    }
    if is_gift_in_group(group) || is_gift_out_group(group) {
        return match build_gift(group, fifo) {
            Ok(g) => TradeVoucherPreview { lines: gift_lines(&g), ..base },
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
    /// `"{YYYYMMDD} Bonus"`, date-suffixed when several bonus lots of the
    /// stock land in the godown that day.
    batch: String,
}

/// Validate a bonus group and gather its render inputs, or return the reason it
/// can't be pushed (surfaced as the group's block reason).
fn build_bonus(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Bonus> {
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
    let batch = fifo
        .receipt_batch(group.id, t0.id)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{} Bonus", group.trade_date.format("%Y%m%d")));
    Ok(Bonus { date: group.trade_date, inv_ledger, stock_item, qty, godown, capital_ledger, batch })
}

/// Render a bonus group as its zero-cost stock-receipt Journal voucher.
fn render_bonus_message(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<String> {
    let b = build_bonus(group, fifo)?;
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
    xml.push_str(&format!("   <BATCHNAME>{}</BATCHNAME>\n", escape(&b.batch)));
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
            batch: b.batch.clone(),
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

/// Validate a demerger group and build its split over `tally` — the parent's
/// lots the replay hands it (`FifoPlan::ca_lots`).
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
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown (demat) before pushing".into()))?;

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

    // The parent's lots held in this godown (demat) on the demerger date, as
    // the company's FIFO replay consumes them — a demerger only affects the
    // demat it's reported for.
    let lots: Vec<&StockBatchBalance> = tally.iter().filter(|b| b.qty > 0).collect();
    if lots.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no lots of the parent stock \"{parent_item}\" are held in godown \"{godown}\" on the demerger date — check the stock item, godown, and that Tally is reachable"
        )));
    }
    // A wholly zero-cost parent (e.g. bonus shares) is fine: it demerges into
    // zero-cost retained + zero-cost demerged lots, and the renderer adds a
    // self-cancelling ±1-paise pair so the otherwise-valueless voucher persists.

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

    write_inventory_buckets(&mut xml, &d.invs);
    // A wholly zero-value reallocation (every lot zero-cost, e.g. a bonus-share
    // demerger) carries no monetary amount anywhere — Tally would discard it.
    // Add a self-cancelling ±1-paise pair on the inventory ledger (Dr 0.01 /
    // Cr 0.01) so the voucher persists, with zero net effect on the ledger.
    if let Some(first) = d.invs.first() {
        if d.invs.iter().all(|i| i.cost == 0) {
            write_entry(&mut xml, &Entry { ledger: first.ledger.clone(), amount: -1, is_party: false, inventory: Vec::new() });
            write_entry(&mut xml, &Entry { ledger: first.ledger.clone(), amount: 1, is_party: false, inventory: Vec::new() });
        }
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    xml
}

/// Inventory movements as ledger lines, bucketed by (ledger, side) in
/// first-seen order — so a single Shares ledger collapses retained + demerged
/// into one debit line and the consume into one credit line, while a split
/// (Shares + ETF) keeps them apart. Each line's AMOUNT is its lots' net cost.
fn write_inventory_buckets(xml: &mut String, all: &[DemInv]) {
    let mut buckets: Vec<((String, bool), Vec<&DemInv>)> = Vec::new();
    for inv in all {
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
            write_demerger_inventory(xml, inv);
        }
        xml.push_str("</ALLLEDGERENTRIES.LIST>\n");
    }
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

/// Preview lines mirroring the demerger XML: one per inventory movement, plus
/// the self-cancelling ±1-paise pair when the whole voucher is zero-value.
fn demerger_lines(d: &Demerger) -> Vec<VoucherLine> {
    let mut lines: Vec<VoucherLine> = d.invs.iter().map(dem_inv_line).collect();
    if let Some(first) = d.invs.first() {
        if d.invs.iter().all(|i| i.cost == 0) {
            lines.push(VoucherLine { ledger: first.ledger.clone(), amount: -1, is_party: false, inventory: None });
            lines.push(VoucherLine { ledger: first.ledger.clone(), amount: 1, is_party: false, inventory: None });
        }
    }
    lines
}

/// One inventory movement as a preview line.
fn dem_inv_line(inv: &DemInv) -> VoucherLine {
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
/// (in this godown) and re-receive it, keeping the lot's cost (so the per-unit
/// rate scales by the inverse and total value is unchanged). The **new total
/// quantity is `round(total × to/from)` over the whole godown holding**, then
/// distributed across the lots (largest-remainder) — never rounded per lot, so
/// 50 shares at 10:1 give 5, not 4. A lot whose share rounds to zero is
/// absorbed into the largest lot (its value carried, so the voucher still
/// balances). The stock item is the group line's own (editable on Review).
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
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown (demat) before pushing".into()))?;

    // The lots held in this godown on the split date, as the replay consumes them.
    let lots: Vec<&StockBatchBalance> = tally.iter().filter(|b| b.qty > 0).collect();
    if lots.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no lots of \"{item}\" are held in godown \"{godown}\" on the split date — check the stock item, godown, and that Tally is reachable"
        )));
    }
    // A wholly zero-cost holding (bonus shares) is fine: it re-scales into
    // zero-cost lots and the renderer's ±1-paise pair keeps the voucher valid.

    // The new total over the whole godown holding, distributed across the lots.
    let total_old: i64 = lots.iter().map(|l| l.qty).sum();
    let total_new = (total_old * to + from / 2) / from;
    if total_new <= 0 {
        return Err(Error::InvalidInput(format!(
            "the {from}:{to} split of {total_old} units rounds to zero shares"
        )));
    }
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let new_qtys = largest_remainder(total_new, &weights);
    // The largest new lot absorbs the value of any lot that rounds to zero.
    let absorb = new_qtys.iter().enumerate().max_by_key(|(_, q)| **q).map(|(i, _)| i).unwrap();
    let carried: i64 =
        lots.iter().zip(&new_qtys).filter(|(_, q)| **q == 0).map(|(l, _)| l.value).sum();

    let date = group.trade_date;
    let new_batch = |orig: &str| format!("{orig} Split {}", date.format("%Y%m%d"));

    let mut invs = Vec::new();
    for (i, l) in lots.iter().enumerate() {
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
        let nq = new_qtys[i];
        if nq == 0 {
            continue; // rounds to zero — its value is carried into the largest lot
        }
        // Re-receive the distributed quantity at the lot's cost (+ any carried).
        invs.push(DemInv {
            ledger: ledger.to_string(),
            is_debit: true,
            stock_item: item.to_string(),
            qty: nq,
            cost: l.value + if i == absorb { carried } else { 0 },
            batch: new_batch(&l.batch),
            mfdon: date,
            godown: l.godown.clone().unwrap_or_default(),
        });
    }

    let narration = non_blank(group.narration.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Split of {item} in the ratio {from}:{to}"));
    Ok(Demerger { date, narration, invs })
}

// --- Merger (corporate-action) voucher --------------------------------------

/// A group entirely of merger / amalgamation lines — the holding of the merging
/// company (`parent_stock_item`) is replaced by the merged-into company's
/// shares (the line's stock item) at an old : new ratio, cost carried over.
fn is_merger_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group.trades.iter().all(|t| crate::trades::is_merger_line(&t.action, t.corporate_action.as_deref()))
}

/// Build a merger as a batch reallocation across stock items: every Tally lot
/// of the merging company in this godown is consumed at full cost (Cr), and the
/// merged-into company's shares are received (Dr) lot by lot, **keeping each
/// lot's cost** and its original-acquisition-date batch prefix (so the holding
/// period and FIFO order survive the merger) in a `"{original batch} Merged
/// {old stock} {YYYYMMDD}"` batch dated the merger. Like a split, the new
/// total is `round(total × to / from)` over the whole godown holding,
/// distributed by largest remainder; a lot whose share rounds to zero hands its
/// cost to the largest lot. Cash paid for fractional entitlements is not booked.
fn build_merger(group: &TradeGroupRow, tally: &[StockBatchBalance]) -> Result<Demerger> {
    let old_item = non_blank(group.parent_stock_item.as_deref()).ok_or_else(|| {
        Error::InvalidInput("assign the merging company's stock item before pushing".into())
    })?;
    let from = group.split_ratio_from.filter(|&f| f > 0);
    let to = group.split_ratio_to.filter(|&t| t > 0);
    let (Some(from), Some(to)) = (from, to) else {
        return Err(Error::InvalidInput("enter the merger ratio (old : new shares) before pushing".into()));
    };
    let head = &group.trades[0];
    let new_item = non_blank(Some(head.stock_item.as_str())).ok_or_else(|| {
        Error::InvalidInput("assign the merged-into company's stock item before pushing".into())
    })?;
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown (demat) before pushing".into()))?;
    let old_ledger = inventory_ledger(group, None, old_item, None)?;
    let new_ledger = inventory_ledger(group, head.isin.as_deref(), &head.symbol, head.security_name.as_deref())?;

    // The merging company's lots held in this godown on the merger date.
    let lots: Vec<&StockBatchBalance> = tally.iter().filter(|b| b.qty > 0).collect();
    if lots.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no lots of \"{old_item}\" are held in godown \"{godown}\" on the merger date — check the stock item, godown, and that Tally is reachable"
        )));
    }
    let total_old: i64 = lots.iter().map(|l| l.qty).sum();
    let total_new = (total_old * to + from / 2) / from;
    if total_new <= 0 {
        return Err(Error::InvalidInput(format!(
            "the {from}:{to} merger of {total_old} units rounds to zero shares"
        )));
    }
    let weights: Vec<i64> = lots.iter().map(|l| l.qty).collect();
    let new_qtys = largest_remainder(total_new, &weights);
    let absorb = new_qtys.iter().enumerate().max_by_key(|(_, q)| **q).map(|(i, _)| i).unwrap();
    let carried: i64 = lots.iter().zip(&new_qtys).filter(|(_, q)| **q == 0).map(|(l, _)| l.value).sum();

    let date = group.trade_date;
    let new_batch = |orig: &str| format!("{orig} Merged {old_item} {}", date.format("%Y%m%d"));
    let mut invs = Vec::new();
    for (i, l) in lots.iter().enumerate() {
        let nq = new_qtys[i];
        if nq > 0 {
            invs.push(DemInv {
                ledger: new_ledger.to_string(),
                is_debit: true,
                stock_item: new_item.to_string(),
                qty: nq,
                cost: l.value + if i == absorb { carried } else { 0 },
                batch: new_batch(&l.batch),
                mfdon: date,
                godown: l.godown.clone().unwrap_or_default(),
            });
        }
    }
    for l in &lots {
        invs.push(DemInv {
            ledger: old_ledger.to_string(),
            is_debit: false,
            stock_item: old_item.to_string(),
            qty: l.qty,
            cost: l.value,
            batch: l.batch.clone(),
            mfdon: l.acquired.unwrap_or(date),
            godown: l.godown.clone().unwrap_or_default(),
        });
    }
    let narration = non_blank(group.narration.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Merger of {old_item} into {new_item} in the ratio {from}:{to}"));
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

/// A group entirely of IPO-allotment lines (Corporate Actions → IPO
/// allotments) — books exactly like a rights issue: the allotment rate is
/// `right_issue_rate`, the paid-from ledger `suspense_ledger_*`, into a
/// "{allotment date} IPO" batch.
fn is_ipo_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group.trades.iter().all(|t| crate::trades::is_ipo_line(&t.action, t.corporate_action.as_deref()))
}

/// Validate a rights-issue (or IPO-allotment) group and build its two ledger
/// entries: the Shares/ETF ledger debited (with a "{date} Right Issue" /
/// "{date} IPO" batch) for the subscribed / allotted quantity × the entered
/// rate, balanced by the suspense / paid-from ledger credited. The report's
/// printed rate is the *market* rate, not the subscription cost, so the rate
/// is a required input (`right_issue_rate`, 1e-4 rupees).
fn build_right_issue(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Vec<Entry>> {
    let ipo = is_ipo_group(group);
    let what = if ipo { "IPO allotment" } else { "rights issue" };
    let qty: i64 = group.trades.iter().map(|t| t.quantity).sum();
    if qty <= 0 {
        return Err(Error::InvalidInput(format!("the {what} has no quantity")));
    }
    let rate = group.right_issue_rate.filter(|&r| r > 0).ok_or_else(|| {
        Error::InvalidInput(if ipo {
            "enter the IPO allotment rate before pushing".into()
        } else {
            "enter the rights-issue subscription rate before pushing".into()
        })
    })?;
    let t0 = &group.trades[0];
    let stock_item = non_blank(Some(t0.stock_item.as_str()))
        .ok_or_else(|| Error::InvalidInput(format!("assign a stock item for the {what} shares before pushing")))?
        .to_string();
    let inv_ledger =
        inventory_ledger(group, t0.isin.as_deref(), &t0.symbol, t0.security_name.as_deref())?.to_string();
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown before pushing".into()))?
        .to_string();
    let suspense = non_blank(group.suspense_ledger_name.as_deref())
        .ok_or_else(|| {
            Error::InvalidInput(if ipo {
                "assign the ledger the IPO was paid from before pushing".into()
            } else {
                "assign the suspense ledger before pushing".into()
            })
        })?
        .to_string();

    let amount = value_paise(qty, rate);
    let batch = fifo.receipt_batch(group.id, t0.id).map(str::to_string).unwrap_or_else(|| {
        format!("{} {}", group.trade_date.format("%Y%m%d"), if ipo { "IPO" } else { "Right Issue" })
    });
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
                addl_amount: 0,
                addl_details: Vec::new(),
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

/// Render a rights-issue / IPO group's Journal voucher (shares Dr, suspense /
/// paid-from Cr).
fn render_right_issue_message(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<String> {
    let entries = build_right_issue(group, fifo)?;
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

// --- Buyback (corporate-action) voucher -------------------------------------

/// A group entirely of buyback lines (sell lines labelled BUYBACK).
fn is_buyback_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group.trades.iter().all(|t| crate::trades::is_buyback_line(&t.action, t.corporate_action.as_deref()))
}

/// A buyback, as taxed since 1 Oct 2024: the **whole consideration is a
/// deemed dividend** and the **cost of the shares bought back is a capital
/// loss**. One Journal voucher:
/// - Dr the ledger the proceeds were received in (party), Cr the dividend
///   income ledger — the consideration (qty × buyback price);
/// - Cr the Shares/ETF ledger with the shares going out **at cost** (FIFO
///   batches, each at its stored cost), Dr the STCG / LTCG ledger with that
///   cost as the loss, per batch by holding period (long-term when held more
///   than the instrument class's months — `trades::holding_period`).
///
/// Balances by construction (proceeds both sides, cost both sides).
fn build_buyback(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Vec<Entry>> {
    let received = non_blank(group.broker_ledger_name.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the ledger the buyback proceeds were received in before pushing".into()))?;
    let dividend = non_blank(group.dividend_ledger_name.as_deref()).ok_or_else(|| {
        Error::InvalidInput("set the dividend income ledger (Settings → Trade defaults) before pushing".into())
    })?;
    non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown before pushing".into()))?;
    if group.trades.iter().any(|t| t.stock_item.trim().is_empty()) {
        return Err(Error::InvalidInput("assign the stock item before pushing".into()));
    }
    if fifo.is_short(group.id) {
        return Err(Error::InvalidInput(
            "not enough batch stock in Tally to cover the shares bought back — import the missing earlier purchases first"
                .into(),
        ));
    }

    let mut proceeds = 0i64;
    let mut stcg = 0i64;
    let mut ltcg = 0i64;
    // Shares going out at cost, bucketed by Shares/ETF ledger.
    let mut outs: Vec<(String, i64, Vec<Inv>)> = Vec::new();
    for t in &group.trades {
        proceeds += value_paise(t.quantity, t.rate);
        let ledger = inventory_ledger(group, t.isin.as_deref(), &t.symbol, t.security_name.as_deref())?;
        let class = fifo.instrument_class(&t.stock_item, t.isin.as_deref(), &t.symbol, t.security_name.as_deref());
        let mut batches = Vec::new();
        let mut cost = 0i64;
        for d in fifo.line_draws(group.id, t.id) {
            let acq = acquisition_date(&d.batch, d.mfdon).ok_or_else(|| {
                Error::InvalidInput(format!(
                    "batch \"{}\" carries no acquisition date — can't classify the loss as long- or short-term",
                    d.batch
                ))
            })?;
            if holding_period::is_long_term(class, acq, group.trade_date) {
                ltcg += d.cost;
            } else {
                stcg += d.cost;
            }
            cost += d.cost;
            batches.push(Batch {
                name: d.batch.clone(),
                mfdon: d.mfdon,
                godown: d.godown.clone(),
                rate: if d.qty > 0 { d.cost * 100 / d.qty } else { 0 },
                qty: d.qty,
                amount: d.cost,
            });
        }
        let inv = Inv {
            stock_item: t.stock_item.clone(),
            rate: if t.quantity > 0 { cost * 100 / t.quantity } else { 0 },
            qty: t.quantity,
            amount: cost, // inventory credited (out) at cost
            addl_amount: 0,
            addl_details: Vec::new(),
            batches,
        };
        match outs.iter_mut().find(|(l, _, _)| l == ledger) {
            Some((_, total, invs)) => {
                *total += cost;
                invs.push(inv);
            }
            None => outs.push((ledger.to_string(), cost, vec![inv])),
        }
    }

    let mut entries = vec![
        Entry { ledger: received.to_string(), amount: -proceeds, is_party: true, inventory: Vec::new() },
        Entry { ledger: dividend.to_string(), amount: proceeds, is_party: false, inventory: Vec::new() },
    ];
    for (ledger, total, invs) in outs {
        entries.push(Entry { ledger, amount: total, is_party: false, inventory: invs });
    }
    if stcg != 0 {
        let l = non_blank(group.stcg_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the STCG ledger (short-term capital loss) before pushing".into()))?;
        entries.push(Entry { ledger: l.to_string(), amount: -stcg, is_party: false, inventory: Vec::new() });
    }
    if ltcg != 0 {
        let l = non_blank(group.ltcg_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the LTCG ledger (long-term capital loss) before pushing".into()))?;
        entries.push(Entry { ledger: l.to_string(), amount: -ltcg, is_party: false, inventory: Vec::new() });
    }
    Ok(entries)
}

/// Serialize a plain Journal voucher of ledger entries (optional party).
fn render_journal(group: &TradeGroupRow, entries: &[Entry], party: Option<&str>) -> String {
    let remote_id = format!("TALLYBRIDGE-TRADE-{}", group.id);
    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{}</DATE>\n", group.trade_date.format("%Y%m%d")));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&narration_of(group))));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    if let Some(p) = party.and_then(|p| non_blank(Some(p))) {
        xml.push_str(&format!("  <PARTYLEDGERNAME>{}</PARTYLEDGERNAME>\n", escape(p)));
    }
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");
    for e in entries {
        write_entry(&mut xml, e);
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    xml
}

// --- Gift vouchers (Corporate Actions → Off-market & gifts) ------------------

/// A group entirely of gift-received lines (one per donor lot).
fn is_gift_in_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group.trades.iter().all(|t| crate::trades::is_gift_in_line(&t.action, t.corporate_action.as_deref()))
}

/// A group entirely of gift-given lines (sell lines labelled GIFT).
fn is_gift_out_group(group: &TradeGroupRow) -> bool {
    !group.trades.is_empty()
        && group.trades.iter().all(|t| crate::trades::is_gift_out_line(&t.action, t.corporate_action.as_deref()))
}

/// A gift ready to render: the shares moving at cost, against the gift ledger
/// the user chose (`suspense_ledger_*` — "Inc - Gifts Received" /
/// "Gift (Shares) Given to Family" …).
struct Gift {
    date: NaiveDate,
    narration: String,
    /// Received (shares Dr, gift ledger Cr) or given (gift ledger Dr, shares Cr).
    inbound: bool,
    ledger: String,
    invs: Vec<DemInv>,
    /// Σ cost of the lots, paise (≥ 0).
    total: i64,
}

fn gift_common(group: &TradeGroupRow, inbound: bool) -> Result<(&str, &str)> {
    let godown = non_blank(group.godown.as_deref())
        .ok_or_else(|| Error::InvalidInput("assign the godown (demat) before pushing".into()))?;
    let ledger = non_blank(group.suspense_ledger_name.as_deref()).ok_or_else(|| {
        Error::InvalidInput(format!(
            "assign the ledger the gift {} before pushing",
            if inbound { "received is credited to" } else { "given is debited to" }
        ))
    })?;
    if group.trades.iter().any(|t| t.stock_item.trim().is_empty() || t.quantity <= 0) {
        return Err(Error::InvalidInput("assign the stock item and quantity of the gifted shares before pushing".into()));
    }
    Ok((godown, ledger))
}

/// A **gift received** (mirrors the user's own Tally voucher): each donor lot
/// is received at the donor's cost into `"{donor batch} {YYYYMMDD} Gift"`
/// (MFDON = the gift date; the donor's acquisition date leads the name, so the
/// holding period carries over), Shares/ETF Dr; the gift ledger Cr for the
/// total. A zero-cost lot (bonus) carries no rate / amount.
fn build_gift_in(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Gift> {
    let (godown, ledger) = gift_common(group, true)?;
    let mut invs = Vec::new();
    for t in &group.trades {
        let batch = fifo
            .receipt_batch(group.id, t.id)
            .map(str::to_string)
            .unwrap_or_else(|| crate::trades::gift_batch_name(t.trade_ref.as_deref(), group.trade_date));
        if acquisition_date(t.trade_ref.as_deref().unwrap_or(""), None).is_none() {
            return Err(Error::InvalidInput(format!(
                "the gifted lot of {} {} carries no acquisition date — enter the donor's batch",
                t.quantity, t.stock_item
            )));
        }
        invs.push(DemInv {
            ledger: inventory_ledger(group, t.isin.as_deref(), &t.symbol, t.security_name.as_deref())?.to_string(),
            is_debit: true,
            stock_item: t.stock_item.clone(),
            qty: t.quantity,
            cost: t.amount.max(0),
            batch,
            mfdon: group.trade_date,
            godown: godown.to_string(),
        });
    }
    let total = invs.iter().map(|i| i.cost).sum();
    Ok(Gift { date: group.trade_date, narration: narration_of(group), inbound: true, ledger: ledger.to_string(), invs, total })
}

/// A **gift given**: the shares leave FIFO at their cost (each drawn batch as
/// it stands, its own MFDON), Shares/ETF Cr; the gift ledger Dr for the total.
/// Not a transfer for capital gains — no CG voucher.
fn build_gift_out(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Gift> {
    let (_, ledger) = gift_common(group, false)?;
    if fifo.is_short(group.id) {
        return Err(Error::InvalidInput(
            "not enough batch stock in Tally to cover the gifted shares — import the missing earlier purchases first"
                .into(),
        ));
    }
    let mut invs = Vec::new();
    for t in &group.trades {
        let inv_ledger = inventory_ledger(group, t.isin.as_deref(), &t.symbol, t.security_name.as_deref())?;
        for d in fifo.line_draws(group.id, t.id) {
            invs.push(DemInv {
                ledger: inv_ledger.to_string(),
                is_debit: false,
                stock_item: t.stock_item.clone(),
                qty: d.qty,
                cost: d.cost,
                batch: d.batch.clone(),
                mfdon: d.mfdon.or_else(|| acquisition_date(&d.batch, None)).unwrap_or(group.trade_date),
                godown: d.godown.clone(),
            });
        }
    }
    if invs.is_empty() {
        return Err(Error::InvalidInput("no lots to give — the holding isn't known to the replay".into()));
    }
    let total = invs.iter().map(|i| i.cost).sum();
    Ok(Gift { date: group.trade_date, narration: narration_of(group), inbound: false, ledger: ledger.to_string(), invs, total })
}

fn build_gift(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Gift> {
    if is_gift_in_group(group) {
        build_gift_in(group, fifo)
    } else {
        build_gift_out(group, fifo)
    }
}

/// The gift ledger's line(s): the total on its side, or — a wholly zero-cost
/// gift (bonus lots only) — a self-cancelling ±1-paise pair so Tally keeps
/// the otherwise valueless voucher (the bonus voucher's trick).
fn gift_ledger_entries(g: &Gift) -> Vec<Entry> {
    let entry = |amount| Entry { ledger: g.ledger.clone(), amount, is_party: false, inventory: Vec::new() };
    if g.total == 0 {
        vec![entry(-1), entry(1)]
    } else {
        vec![entry(if g.inbound { g.total } else { -g.total })]
    }
}

/// Serialize a gift's Journal voucher: given = gift ledger Dr, shares Cr;
/// received = shares Dr, gift ledger Cr (the order of the user's vouchers).
fn render_gift(group_id: i64, g: &Gift) -> String {
    let remote_id = format!("TALLYBRIDGE-TRADE-{group_id}");
    let mut xml = String::new();
    xml.push_str("<TALLYMESSAGE xmlns:UDF=\"TallyUDF\">\n");
    xml.push_str(&format!(
        " <VOUCHER REMOTEID=\"{}\" VCHTYPE=\"Journal\" ACTION=\"Create\" OBJVIEW=\"Accounting Voucher View\">\n",
        escape(&remote_id)
    ));
    xml.push_str(&format!("  <DATE>{}</DATE>\n", g.date.format("%Y%m%d")));
    xml.push_str(&format!("  <NARRATION>{}</NARRATION>\n", escape(&g.narration)));
    xml.push_str("  <VOUCHERTYPENAME>Journal</VOUCHERTYPENAME>\n");
    xml.push_str("  <PERSISTEDVIEW>Accounting Voucher View</PERSISTEDVIEW>\n");
    xml.push_str("  <ISINVOICE>No</ISINVOICE>\n");
    xml.push_str("  <ASPAYSLIP>No</ASPAYSLIP>\n");
    xml.push_str("  <ISDELETED>No</ISDELETED>\n");
    let ledger = gift_ledger_entries(g);
    if !g.inbound {
        ledger.iter().for_each(|e| write_entry(&mut xml, e));
    }
    write_inventory_buckets(&mut xml, &g.invs);
    if g.inbound {
        ledger.iter().for_each(|e| write_entry(&mut xml, e));
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    xml
}

/// Preview lines mirroring `render_gift`.
fn gift_lines(g: &Gift) -> Vec<VoucherLine> {
    let ledger: Vec<VoucherLine> = gift_ledger_entries(g).iter().map(entry_to_line).collect();
    let invs = g.invs.iter().map(dem_inv_line);
    if g.inbound {
        invs.chain(ledger).collect()
    } else {
        ledger.into_iter().chain(invs).collect()
    }
}

// --- Capital-gains voucher --------------------------------------------------

/// The narration for a group's capital-gains voucher.
fn cg_narration(group: &TradeGroupRow) -> String {
    match &group.contract_no {
        Some(no) => format!("Capital gains on Contract No.{no}"),
        None => format!("Capital gains on trades of {}", group.trade_date),
    }
}

/// Build the separate capital-gains voucher entries for a group's sells, or
/// `None` when the group has no plain sells (a buy-only or corporate-action
/// group). Errs (blocking the whole group) when it can't be rendered.
///
/// Per consumed batch: gain = sale value − stored cost − deductible charges
/// (apportioned by quantity). Classified LTCG or STCG by the batch's
/// acquisition date vs the trade date under the instrument class's
/// calendar-month rule (`trades::holding_period::is_long_term`). The Shares/ETF ledger is debited
/// for the gain-over-cost, the ledger to capitalise deductible expenses (the
/// intermediate ledger in `capital_ledger_*`) credited for the deductible
/// charges, and the STCG/LTCG income ledgers credited for the gains — balancing
/// by construction.
fn build_capital_gains(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Option<Vec<Entry>>> {
    // A buyback books its capital loss in its own (single) voucher; a gift
    // isn't a transfer for capital gains.
    if group.trades.iter().any(|t| t.action == "corporateAction")
        || is_buyback_group(group)
        || group.trades.iter().any(|t| crate::trades::is_gift_out_line(&t.action, t.corporate_action.as_deref()))
    {
        return Ok(None);
    }
    if !group.trades.iter().any(|t| t.action == "sell") {
        return Ok(None);
    }
    if fifo.is_short(group.id) {
        // The trade voucher itself is already blocked (build_entries reports the
        // shortfall); don't double-report it here.
        return Ok(None);
    }

    let split = crate::trades::charge_split::ChargeSplit::compute(group)?;

    // Dr side bucketed by the sale's inventory ledger (Shares/ETF), first-seen
    // order; the gain + capitalisation ledgers on the Cr side.
    let mut dr_buckets: Vec<(String, i64)> = Vec::new(); // (ledger, gain over cost)
    let mut stcg = 0i64;
    let mut ltcg = 0i64;
    let mut deductible_total = 0i64;

    for t in &group.trades {
        if t.action != "sell" {
            continue;
        }
        let ledger =
            inventory_ledger(group, t.isin.as_deref(), &t.symbol, t.security_name.as_deref())?;
        let draws = fifo.line_draws(group.id, t.id);
        let class = fifo.instrument_class(&t.stock_item, t.isin.as_deref(), &t.symbol, t.security_name.as_deref());
        // The line's deductible charges, apportioned across its draws by qty.
        let line_ded = split.line_deductible_total(group, t.id);
        let weights: Vec<i64> = draws.iter().map(|d| d.qty).collect();
        let ded_alloc = crate::trades::charge_split::apportion(line_ded, &weights);
        for (d, ded) in draws.iter().zip(ded_alloc) {
            let sale = value_paise(d.qty, t.rate);
            let gross = sale - d.cost; // gain before the deductible charges
            let net = gross - ded; // the taxable capital gain
            let acq = acquisition_date(&d.batch, d.mfdon).ok_or_else(|| {
                Error::InvalidInput(format!(
                    "batch \"{}\" carries no acquisition date — can't classify it as LTCG or STCG",
                    d.batch
                ))
            })?;
            let is_ltcg = holding_period::is_long_term(class, acq, group.trade_date);
            match dr_buckets.iter_mut().find(|(l, _)| *l == ledger) {
                Some((_, g)) => *g += gross,
                None => dr_buckets.push((ledger.to_string(), gross)),
            }
            deductible_total += ded;
            if is_ltcg {
                ltcg += net;
            } else {
                stcg += net;
            }
        }
    }

    let mut entries = Vec::new();
    // Dr: the Shares/ETF ledger(s) absorb the gain over cost (sale − cost).
    for (ledger, gross) in dr_buckets {
        if gross != 0 {
            entries.push(Entry { ledger, amount: -gross, is_party: false, inventory: Vec::new() });
        }
    }
    // Cr: the deductible charges move to the ledger to capitalise deductible
    // expenses (an intermediate ledger, not the capital account directly).
    if deductible_total != 0 {
        let cap = non_blank(group.capital_ledger_name.as_deref()).ok_or_else(|| {
            Error::InvalidInput(
                "assign the ledger to capitalise deductible expenses before pushing the capital-gains voucher".into(),
            )
        })?;
        entries.push(Entry {
            ledger: cap.to_string(),
            amount: deductible_total,
            is_party: false,
            inventory: Vec::new(),
        });
    }
    // Cr: the short-/long-term gains to their income ledgers.
    if stcg != 0 {
        let l = non_blank(group.stcg_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the STCG ledger before pushing".into()))?;
        entries.push(Entry { ledger: l.to_string(), amount: stcg, is_party: false, inventory: Vec::new() });
    }
    if ltcg != 0 {
        let l = non_blank(group.ltcg_ledger_name.as_deref())
            .ok_or_else(|| Error::InvalidInput("assign the LTCG ledger before pushing".into()))?;
        entries.push(Entry { ledger: l.to_string(), amount: ltcg, is_party: false, inventory: Vec::new() });
    }
    if entries.is_empty() {
        return Ok(None); // no gain and no deductible charges → nothing to book
    }
    Ok(Some(entries))
}

/// Render a group's capital-gains Journal voucher (no party ledger).
fn render_cg_message(group: &TradeGroupRow, entries: &[Entry]) -> String {
    let remote_id = format!("TALLYBRIDGE-TRADE-{}-CG", group.id);
    let narration = cg_narration(group);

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
    for e in entries {
        write_entry(&mut xml, e);
    }
    xml.push_str(" </VOUCHER>\n</TALLYMESSAGE>\n");
    xml
}

/// A rendered Tally voucher: its stable REMOTEID and the `<TALLYMESSAGE>` XML.
#[derive(Debug)]
pub struct RenderedVoucher {
    pub remote_id: String,
    pub xml: String,
}

/// Every Tally voucher a group produces: its trade voucher (always first), plus
/// a separate capital-gains voucher when it has sells. Errs (blocking the whole
/// group) if any of them can't render, so a sell voucher is never pushed without
/// its CG voucher.
pub fn render_messages(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<Vec<RenderedVoucher>> {
    let mut out = vec![RenderedVoucher {
        remote_id: format!("TALLYBRIDGE-TRADE-{}", group.id),
        xml: render_trade_message(group, fifo)?,
    }];
    if let Some(entries) = build_capital_gains(group, fifo)? {
        out.push(RenderedVoucher {
            remote_id: format!("TALLYBRIDGE-TRADE-{}-CG", group.id),
            xml: render_cg_message(group, &entries),
        });
    }
    Ok(out)
}

/// Preview(s) for a group: its trade voucher, plus a capital-gains voucher
/// preview when it has sells. If the CG voucher can't render, the trade preview
/// is blocked with that reason (so the whole group won't push).
pub fn previews(group: &TradeGroupRow, fifo: &FifoPlan) -> Vec<TradeVoucherPreview> {
    let main = preview(group, fifo);
    if main.blocked {
        return vec![main];
    }
    match build_capital_gains(group, fifo) {
        Ok(Some(entries)) => {
            let cg = TradeVoucherPreview {
                group_id: group.id,
                date: group.trade_date,
                investor: group.investor.clone(),
                contract_no: group.contract_no.clone(),
                narration: cg_narration(group),
                blocked: false,
                block_reason: None,
                lines: entries.iter().map(entry_to_line).collect(),
                capital_gains: true,
                ..Default::default()
            };
            vec![main, cg]
        }
        Ok(None) => vec![main],
        Err(e) => vec![TradeVoucherPreview { blocked: true, block_reason: Some(e.to_string()), ..main }],
    }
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
    if inv.addl_amount != 0 {
        xml.push_str(&format!("  <ADDLAMOUNT>{}</ADDLAMOUNT>\n", rupees(inv.addl_amount)));
    }
    xml.push_str(&format!("  <ISDEEMEDPOSITIVE>{deemed}</ISDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!("  <ISLASTDEEMEDPOSITIVE>{deemed}</ISLASTDEEMEDPOSITIVE>\n"));
    xml.push_str(&format!("  <RATE>{}/Nos</RATE>\n", rate_str(inv.rate)));
    xml.push_str(&format!("  <AMOUNT>{}</AMOUNT>\n", rupees(inv.amount)));
    xml.push_str(&format!("  <ACTUALQTY> {} Nos</ACTUALQTY>\n", inv.qty));
    xml.push_str(&format!("  <BILLEDQTY> {} Nos</BILLEDQTY>\n", inv.qty));
    for b in &inv.batches {
        write_batch(xml, b, inv.addl_amount, &inv.addl_details);
    }
    xml.push_str(" </INVENTORYALLOCATIONS.LIST>\n");
}

fn write_batch(xml: &mut String, b: &Batch, addl_amount: i64, addl_details: &[(String, i64)]) {
    xml.push_str("  <BATCHALLOCATIONS.LIST>\n");
    if let Some(d) = b.mfdon {
        xml.push_str(&format!("   <MFDON>{}</MFDON>\n", d.format("%Y%m%d")));
    }
    xml.push_str(&format!("   <GODOWNNAME>{}</GODOWNNAME>\n", escape(&b.godown)));
    xml.push_str(&format!("   <BATCHNAME>{}</BATCHNAME>\n", escape(&b.name)));
    if addl_amount != 0 {
        xml.push_str(&format!("   <ADDLAMOUNT>{}</ADDLAMOUNT>\n", rupees(addl_amount)));
    }
    xml.push_str(&format!("   <AMOUNT>{}</AMOUNT>\n", rupees(b.amount)));
    xml.push_str(&format!("   <ACTUALQTY> {} Nos</ACTUALQTY>\n", b.qty));
    xml.push_str(&format!("   <BILLEDQTY> {} Nos</BILLEDQTY>\n", b.qty));
    xml.push_str(&format!("   <BATCHRATE>{}/Nos</BATCHRATE>\n", rate_str(b.rate)));
    // The deductible charges folded into this scrip's cost of acquisition.
    for (ledger, amount) in addl_details {
        xml.push_str("   <ADDITIONALDETAILS.LIST>\n");
        xml.push_str(&format!("    <NAME>{}</NAME>\n", escape(ledger)));
        xml.push_str(&format!("    <AMOUNT>{}</AMOUNT>\n", rupees(*amount)));
        xml.push_str("   </ADDITIONALDETAILS.LIST>\n");
    }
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
// Paise literals are written rupees_paise (e.g. 12_000_00 = ₹12,000.00).
#[allow(clippy::inconsistent_digit_grouping)]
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
            stock_item_guid: None,
            stock_item: symbol.into(),
            dedupe_key: String::new(),
        }
    }

    fn charge(name: &str, amount: i64, ledger: Option<&str>) -> TradeCharge {
        let kind = crate::trades::charges::charge_kind(name).to_string();
        TradeCharge {
            deductible: crate::trades::charge_deductible_default(&kind),
            split_method: crate::trades::charge_split_default(&kind).into(),
            split_custom: None,
            id: 0,
            kind,
            name: name.into(),
            amount,
            ledger_guid: ledger.map(|l| format!("guid-{l}")),
            ledger_name: ledger.map(Into::into),
        }
    }

    fn group(trades: Vec<TradeLine>, charges: Vec<TradeCharge>) -> TradeGroupRow {
        TradeGroupRow {
            import_id: 0,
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
            stcg_ledger_guid: Some("stcg".into()),
            stcg_ledger_name: Some("STCG on Sale of Shares / MF".into()),
            ltcg_ledger_guid: Some("ltcg".into()),
            ltcg_ledger_name: Some("LTCG on Sale of Shares / MF".into()),
            dividend_ledger_guid: Some("div".into()),
            dividend_ledger_name: Some("Dividend Income".into()),
            godown_guid: None,
            parent_stock_item_guid: None,
            godown: Some("NJ India Invest Pvt Ltd".into()),
            net_obligation: None,
            narration: None,
            tally_voucher_id: None,
            push_override_comment: None,
            deleted: false,
            deleted_comment: None,
            file_name: "f".into(),
            imported_at: chrono::Utc::now().naive_utc(),
            trades,
            charges,
        }
    }

    fn bal(item: &str, godown: &str, batch: &str, acquired: &str, qty: i64) -> StockBatchBalance {
        bal_v(item, godown, batch, acquired, qty, 0)
    }

    fn bal_v(item: &str, godown: &str, batch: &str, acquired: &str, qty: i64, value: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            godown: Some(godown.into()),
            batch: batch.into(),
            acquired: Some(NaiveDate::parse_from_str(acquired, "%Y-%m-%d").unwrap()),
            qty,
            rate: 0,
            value,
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
        let xml = render_trade_message(&g, &fifo).unwrap();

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
        let xml = render_trade_message(&g, &fifo).unwrap();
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
        let xml = render_trade_message(&g, &fifo).unwrap();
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
        let xml = render_trade_message(&g, &fifo).unwrap();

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
        let p = preview(&g, &fifo);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
        assert!(p.lines.iter().any(|l| l.ledger == "ETF" && l.inventory.is_some()));
    }

    #[test]
    fn etf_trade_without_an_etf_ledger_is_blocked() {
        let mut g = group(vec![line_isin(1, "GOLDBEES", "INF204KB17I5", "buy", 100, 730_000)], vec![]);
        g.etf_ledger_name = None; // no ETF ledger assigned
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let err = render_trade_message(&g, &fifo).unwrap_err().to_string();
        assert!(err.contains("ETF ledger"), "{err}");
        // A pure-shares note is unaffected by the missing ETF ledger.
        let shares = group(vec![line_isin(1, "BAJAJHFL", "INE377Y01014", "buy", 10, 1_616_000)], vec![]);
        let mut shares = shares;
        shares.etf_ledger_name = None;
        let fifo2 = fifo_allocate(&[], std::slice::from_ref(&shares));
        assert!(render_trade_message(&shares, &fifo2).is_ok());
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
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert!(xml.contains("<BATCHNAME>oldlot</BATCHNAME>"));
        assert!(xml.contains("<BATCHNAME>newlot</BATCHNAME>"));
        // Two batch amounts: 40*800=32000, 20*800=16000; inventory 48000 Cr.
        assert!(xml.contains("<AMOUNT>48000.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn buy_folds_deductible_charges_into_cost() {
        // Reproduces the sample buy voucher: S1 4 @3100.00; deductible charges
        // (brokerage 20 + IGST 3.60 + SEBI 0.37 + stamp 2.00 = 25.97) fold into
        // the stock cost (ADDLAMOUNT + ADDITIONALDETAILS), STT 12.40 stays a
        // separate line, broker payable 12438.37.
        let g = group(
            vec![line(1, "S1", "buy", 4, 31_000_000)],
            vec![
                charge("Brokerage", 2_000, Some("Exps - (Trading) Brokerage")),
                charge("IGST", 360, Some("Exps - (Trading) GST - IGST")),
                charge("SEBI", 37, Some("Exps - (Trading) TOC SEBI")),
                charge("Stamp Duty", 200, Some("Exps - Stamp Duty")),
                charge("STT", 1_240, Some("Exps - (Trading) STT")),
            ],
        );
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();

        // Shares debited with base + folded cost; the base and the add-on split.
        assert!(xml.contains("<AMOUNT>-12425.97</AMOUNT>")); // Shares ledger Dr
        assert!(xml.contains("<ADDLAMOUNT>-25.97</ADDLAMOUNT>"));
        assert!(xml.contains("<RATE>3100.00/Nos</RATE>"));
        // Each deductible charge appears as a cost breakdown line.
        assert!(xml.contains("<NAME>Exps - (Trading) Brokerage</NAME>\n    <AMOUNT>-20.00</AMOUNT>"));
        assert!(xml.contains("<NAME>Exps - Stamp Duty</NAME>\n    <AMOUNT>-2.00</AMOUNT>"));
        // STT (non-deductible) is still its own ledger line, debited.
        assert!(xml.contains("<LEDGERNAME>Exps - (Trading) STT</LEDGERNAME>\n <ISDEEMEDPOSITIVE>Yes"));
        // No standalone brokerage ledger line — it went into cost instead.
        assert!(!xml.contains("<LEDGERNAME>Exps - (Trading) Brokerage</LEDGERNAME>"));
        // Broker payable and zero-sum.
        assert!(xml.contains("<AMOUNT>12438.37</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn deductible_charges_split_evenly_and_proportionally_across_scrips() {
        // Two buys A(10@100) and B(30@100). Brokerage 40 splits evenly (20/20);
        // GST 8 splits proportionally by value 1000:3000 (2.00/6.00). STT 4 is
        // non-deductible. Line A add-on = 22.00, line B = 26.00.
        let g = group(
            vec![line(1, "AAA", "buy", 10, 1_000_000), line(2, "BBB", "buy", 30, 1_000_000)],
            vec![
                charge("Brokerage", 4_000, Some("Exps - (Trading) Brokerage")),
                charge("IGST", 800, Some("Exps - (Trading) GST - IGST")),
                charge("STT", 400, Some("Exps - (Trading) STT")),
            ],
        );
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert!(xml.contains("<ADDLAMOUNT>-22.00</ADDLAMOUNT>"));
        assert!(xml.contains("<ADDLAMOUNT>-26.00</ADDLAMOUNT>"));
        // Broker payable = 4000 base + 48 deductible + 4 STT = 4052.00.
        assert!(xml.contains("<AMOUNT>4052.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn capital_gains_voucher_books_stcg_against_shares_and_capital() {
        // Reproduces the sample CG voucher: sell S1 4 @6620.00 from a lot whose
        // stored cost is 12425.97; deductible sale charges 36.00. Gain =
        // 26480 − 12425.97 − 36 = 14018.03 (STCG, held < 1yr). Shares Dr
        // 14054.03, Capital Cr 36.00, STCG Cr 14018.03.
        let g = group(
            vec![line(1, "S1", "sell", 4, 66_200_000)],
            vec![
                charge("Demat Charges", 1_000, Some("Exps - (Trading) Demat Charges")),
                charge("TOC NSE", 79, Some("Exps - (Trading) TOC NSE")),
                charge("TOC IPF", 3, Some("Exps - (Trading) TOC IPF")),
                charge("Brokerage", 2_000, Some("Exps - (Trading) Brokerage")),
                charge("Rounding", -40, Some("Exps - (Trading) Rounding")),
                charge("SEBI", 3, Some("Exps - (Trading) TOC SEBI")),
                charge("IGST", 555, Some("Exps - (Trading) GST - IGST")),
                charge("STT", 2_600, Some("Exps - (Trading) STT")),
            ],
        );
        // The consumed lot: cost 12425.97, acquired 25 days before the trade
        // date (2025-05-26) → short-term.
        let tally = vec![bal_v("S1", "NJ India Invest Pvt Ltd", "20250501", "2025-05-01", 4, 1_242_597)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));

        let entries = build_capital_gains(&g, &fifo).unwrap().expect("a CG voucher");
        let xml = render_cg_message(&g, &entries);

        assert!(xml.contains("REMOTEID=\"TALLYBRIDGE-TRADE-1-CG\""));
        assert!(!xml.contains("PARTYLEDGERNAME")); // no party ledger
        // Shares Dr = gain over cost (14054.03).
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>\n <ISDEEMEDPOSITIVE>Yes"));
        assert!(xml.contains("<AMOUNT>-14054.03</AMOUNT>"));
        // Capital ledger Cr = deductible charges (36.00).
        assert!(xml.contains("<LEDGERNAME>Cap - Navin Hasmukhlal Desai</LEDGERNAME>\n <ISDEEMEDPOSITIVE>No"));
        assert!(xml.contains("<AMOUNT>36.00</AMOUNT>"));
        // STCG ledger Cr = the gain (14018.03); no LTCG line.
        assert!(xml.contains("<LEDGERNAME>STCG on Sale of Shares / MF</LEDGERNAME>\n <ISDEEMEDPOSITIVE>No"));
        assert!(xml.contains("<AMOUNT>14018.03</AMOUNT>"));
        assert!(!xml.contains("LTCG on Sale"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);

        // A sell group surfaces the CG voucher as a second preview, and
        // render_messages yields both envelopes.
        let previews = previews(&g, &fifo);
        assert_eq!(previews.len(), 2);
        assert!(previews.iter().any(|p| p.capital_gains));
        assert_eq!(render_messages(&g, &fifo).unwrap().len(), 2);
    }

    #[test]
    fn long_held_lot_books_ltcg() {
        // Same sale but the lot was acquired > 1 year before → LTCG.
        let g = group(
            vec![line(1, "S1", "sell", 4, 66_200_000)],
            vec![charge("STT", 2_600, Some("Exps - (Trading) STT"))],
        );
        let tally = vec![bal_v("S1", "NJ India Invest Pvt Ltd", "20230101", "2023-01-01", 4, 1_242_597)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let entries = build_capital_gains(&g, &fifo).unwrap().expect("a CG voucher");
        let xml = render_cg_message(&g, &entries);
        // No deductible charges (only STT) → no capital-ledger line, gain to LTCG.
        assert!(xml.contains("<LEDGERNAME>LTCG on Sale of Shares / MF</LEDGERNAME>"));
        assert!(!xml.contains("STCG on Sale"));
        assert!(!xml.contains("Cap - Navin")); // nothing deductible to move
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn a_capital_loss_reverses_the_cg_posting() {
        // Sell 4 @100.00 (proceeds 400) from a lot costing 1000.00, with 10.00
        // deductible brokerage. Taxable loss = 400 − 1000 − 10 = −610. The
        // posting flips: Shares is credited (to bring the sale back up to cost),
        // the STCG ledger is debited (the loss), the capital ledger still
        // credited with the deductible charge.
        let g = group(
            vec![line(1, "S1", "sell", 4, 1_000_000)],
            vec![charge("Brokerage", 1_000, Some("Exps - (Trading) Brokerage"))],
        );
        let tally = vec![bal_v("S1", "NJ India Invest Pvt Ltd", "20250501", "2025-05-01", 4, 100_000)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let entries = build_capital_gains(&g, &fifo).unwrap().expect("a CG voucher");
        let xml = render_cg_message(&g, &entries);

        // Shares credited by cost − proceeds = 600.00 (No = credit).
        assert!(xml.contains("<LEDGERNAME>Shares</LEDGERNAME>\n <ISDEEMEDPOSITIVE>No"));
        assert!(xml.contains("<AMOUNT>600.00</AMOUNT>"));
        // STCG ledger debited by the 610.00 loss (Yes = debit).
        assert!(xml.contains("<LEDGERNAME>STCG on Sale of Shares / MF</LEDGERNAME>\n <ISDEEMEDPOSITIVE>Yes"));
        assert!(xml.contains("<AMOUNT>-610.00</AMOUNT>"));
        // Capital ledger still credited the deductible 10.00.
        assert!(xml.contains("<LEDGERNAME>Cap - Navin Hasmukhlal Desai</LEDGERNAME>\n <ISDEEMEDPOSITIVE>No"));
        assert!(xml.contains("<AMOUNT>10.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
    }

    #[test]
    fn a_sell_group_missing_its_cg_ledger_blocks() {
        let mut g = group(
            vec![line(1, "S1", "sell", 4, 66_200_000)],
            vec![charge("Brokerage", 2_000, Some("Exps - (Trading) Brokerage"))],
        );
        g.stcg_ledger_name = None; // gain is short-term but no STCG ledger
        let tally = vec![bal_v("S1", "NJ India Invest Pvt Ltd", "20250501", "2025-05-01", 4, 1_242_597)];
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let err = render_messages(&g, &fifo).unwrap_err().to_string();
        assert!(err.contains("STCG ledger"), "{err}");
        // The trade preview is blocked with the CG reason (so it won't push).
        let previews = previews(&g, &fifo);
        assert!(previews.iter().all(|p| p.blocked));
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
        let p = preview(&g, &fifo);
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
        let blocked = preview(&g, &fifo_short);
        assert!(blocked.blocked);
        assert!(blocked.block_reason.unwrap().contains("batch stock"));
        assert!(render_trade_message(&g, &fifo_short).is_err());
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
        let xml = render_trade_message(&g, &FifoPlan::default()).unwrap();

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
        let p = preview(&g, &FifoPlan::default());
        assert!(!p.blocked);
        assert_eq!(p.lines.len(), 3);
        assert!(p.lines[0].inventory.as_ref().unwrap().batches[0].batch.ends_with("Bonus"));
    }

    #[test]
    fn bonus_without_a_capital_ledger_is_blocked() {
        let mut g = group(vec![ca_line(1, "RELIANCE", "INE002A01018", "BONUS", 5)], vec![]);
        g.capital_ledger_name = None;
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("capital ledger"), "{err}");
        assert!(preview(&g, &FifoPlan::default()).blocked);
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
        let xml = render_trade_message(&g, &fifo_allocate(&tally, std::slice::from_ref(&g))).unwrap();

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

        let p = preview(&g, &fifo_allocate(&tally, std::slice::from_ref(&g)));
        assert!(!p.blocked, "{:?}", p.block_reason);
    }

    #[test]
    fn merger_replaces_the_holding_carrying_cost_and_batch_dates() {
        // 3 new for 10 old: 50 + 17 = 67 units → round(67 × 3/10) = 20 new,
        // distributed 15 / 5 (largest remainder); each lot's cost carried.
        let mut l = ca_line(1, "HDFC Bank Ltd", "", "MERGER", 20);
        l.isin = None;
        let mut g = group(vec![l], vec![]);
        g.parent_stock_item = Some("HDFC Ltd".into());
        g.split_ratio_from = Some(10);
        g.split_ratio_to = Some(3);
        g.trade_date = NaiveDate::from_ymd_opt(2023, 7, 13).unwrap();
        let tally = vec![
            bal_val("HDFC Ltd", "20190101 Pur", "2019-01-01", 50, 1_000_000),
            bal_val("HDFC Ltd", "20210101 Pur", "2021-01-01", 17, 400_000),
            bal_val("ITC Ltd", "20200710 Pur", "2020-07-10", 10, 195_171),
        ];
        let xml = render_trade_message(&g, &fifo_allocate(&tally, std::slice::from_ref(&g))).unwrap();
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        assert!(xml.contains("<STOCKITEMNAME>HDFC Bank Ltd</STOCKITEMNAME>"));
        assert!(xml.contains("<STOCKITEMNAME>HDFC Ltd</STOCKITEMNAME>"));
        assert!(!xml.contains("ITC"));
        assert!(xml.contains("<BATCHNAME>20190101 Pur Merged HDFC Ltd 20230713</BATCHNAME>"));
        assert!(xml.contains("<ACTUALQTY> 15 Nos</ACTUALQTY>"));
        assert!(xml.contains("<ACTUALQTY> 5 Nos</ACTUALQTY>"));
        assert!(xml.contains("<AMOUNT>-10000.00</AMOUNT>")); // first lot's cost re-received
        let p = preview(&g, &fifo_allocate(&tally, std::slice::from_ref(&g)));
        assert!(!p.blocked, "{:?}", p.block_reason);
        assert!(p.narration.contains("Merger of HDFC Ltd into HDFC Bank Ltd"));

        g.parent_stock_item = None;
        assert!(preview(&g, &fifo_allocate(&tally, std::slice::from_ref(&g))).blocked);
    }

    #[test]
    fn buyback_books_dividend_income_and_the_cost_as_a_capital_loss() {
        // 12 INFY bought back @ ₹1850 = ₹22,200 proceeds (deemed dividend).
        // FIFO draws 10 from a 2019 lot (cost ₹8,000 → long-term loss) and 2
        // from a recent lot (cost ₹3,000 → short-term loss).
        let mut l = line_isin(1, "Infosys Ltd", "INE009A01021", "sell", 12, 18_500_000);
        l.corporate_action = Some("BUYBACK".into());
        let mut g = group(vec![l], vec![]);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 1, 10).unwrap();
        g.broker_ledger_name = Some("HDFC Bank".into());
        let tally = vec![
            bal_val("Infosys Ltd", "20190101 Pur", "2019-01-01", 10, 800_000),
            bal_val("Infosys Ltd", "20241201 Pur", "2024-12-01", 4, 600_000),
        ];
        let fifo = crate::trades::holdings::fifo_allocate(&tally, std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        assert!(xml.contains("<PARTYLEDGERNAME>HDFC Bank</PARTYLEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>-22200.00</AMOUNT>")); // proceeds received (Dr)
        assert!(xml.contains("<LEDGERNAME>Dividend Income</LEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>22200.00</AMOUNT>")); // dividend income (Cr)
        assert!(xml.contains("<AMOUNT>11000.00</AMOUNT>")); // shares out at cost (Cr)
        assert!(xml.contains("<AMOUNT>-8000.00</AMOUNT>")); // LTCG loss
        assert!(xml.contains("<AMOUNT>-3000.00</AMOUNT>")); // STCG loss
        assert!(xml.contains("<BATCHNAME>20190101 Pur</BATCHNAME>"));
        // No separate capital-gains voucher.
        assert_eq!(render_messages(&g, &fifo).unwrap().len(), 1);
        let p = previews(&g, &fifo);
        assert_eq!(p.len(), 1);
        assert!(!p[0].blocked, "{:?}", p[0].block_reason);

        g.dividend_ledger_name = None;
        assert!(preview(&g, &fifo).block_reason.unwrap().contains("dividend income"));
    }

    #[test]
    fn gift_given_draws_fifo_at_cost_against_the_gift_ledger() {
        // The user's own voucher: 75 RIL gifted — 2 + 73 from two demerger-
        // re-created lots, Gift (Shares) Given to Family Dr 69,899.74.
        let mut l = line_isin(1, "Reliance Industries Ltd.", "INE002A01018", "sell", 75, 0);
        l.corporate_action = Some("GIFT".into());
        let mut g = group(vec![l], vec![]);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 10, 21).unwrap();
        g.broker_ledger_name = None;
        g.suspense_ledger_name = Some("Gift (Shares) Given to Family".into());
        let tally = vec![
            bal_val("Reliance Industries Ltd.", "20100122 Pur 20240428 Demerge to Jio", "2010-01-22", 2, 1_993_68),
            bal_val("Reliance Industries Ltd.", "20100907 Pur 20240428 Demerge to Jio", "2010-09-07", 80, 74_417_60),
        ];
        let fifo = crate::trades::holdings::fifo_allocate(&tally, std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        assert!(!xml.contains("PARTYLEDGERNAME"));
        assert!(xml.contains("<LEDGERNAME>Gift (Shares) Given to Family</LEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>-69899.74</AMOUNT>"), "{xml}"); // 1993.68 + 73 × 930.22
        assert!(xml.contains("<AMOUNT>69899.74</AMOUNT>"));
        assert!(xml.contains("<RATE>996.84/Nos</RATE>"));
        assert!(xml.contains("<BATCHNAME>20100907 Pur 20240428 Demerge to Jio</BATCHNAME>"));
        assert!(xml.contains("<MFDON>20100122</MFDON>"));
        // Not a transfer for capital gains: no CG voucher.
        assert_eq!(render_messages(&g, &fifo).unwrap().len(), 1);
        assert!(!preview(&g, &fifo).blocked);

        // More than is held: blocked, never rendered short.
        g.trades[0].quantity = 100;
        let fifo = crate::trades::holdings::fifo_allocate(&tally, std::slice::from_ref(&g));
        assert!(preview(&g, &fifo).block_reason.unwrap().contains("not enough"));
        g.trades[0].quantity = 75;
        g.suspense_ledger_name = None;
        assert!(preview(&g, &fifo).block_reason.unwrap().contains("gift given"));
    }

    #[test]
    fn gift_received_keeps_the_donors_lots_and_acquisition_dates() {
        // The user's own voucher: 10 @ 1198.17 + 65 bonus (zero cost) received
        // as a gift into "{donor batch} 20251021 Gift" batches.
        let lot = |id: i64, batch: &str, qty: i64, cost: i64| TradeLine {
            corporate_action: Some("GIFT".into()),
            trade_ref: Some(batch.into()),
            rate: if qty > 0 { cost * 100 / qty } else { 0 },
            amount: cost,
            ..line_isin(id, "Reliance Industries Ltd.", "INE002A01018", "corporateAction", qty, 0)
        };
        let mut g = group(vec![lot(1, "20240904 Pur", 10, 11_981_70), lot(2, "20241101 Bonus", 65, 0)], vec![]);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 10, 21).unwrap();
        g.suspense_ledger_name = Some("Inc - Gifts Received".into());
        let fifo = crate::trades::holdings::fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        assert!(xml.contains("<BATCHNAME>20240904 Pur 20251021 Gift</BATCHNAME>"), "{xml}");
        assert!(xml.contains("<BATCHNAME>20241101 Bonus 20251021 Gift</BATCHNAME>"));
        assert!(xml.contains("<RATE>1198.17/Nos</RATE>"));
        assert!(xml.contains("<AMOUNT>-11981.70</AMOUNT>")); // Shares Dr
        assert!(xml.contains("<LEDGERNAME>Inc - Gifts Received</LEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>11981.70</AMOUNT>")); // gift ledger Cr
        assert!(xml.contains("<MFDON>20251021</MFDON>"));
        assert_eq!(xml.matches("<RATE>").count(), 1, "the bonus lot carries no rate");
        assert!(!preview(&g, &fifo).blocked);

        // The lots keep the donor's acquisition date: a sale two months later
        // of the 2024-09 lot is long-term, and it draws the oldest lot first.
        let mut sale = group(vec![line_isin(9, "Reliance Industries Ltd.", "INE002A01018", "sell", 10, 13_000_000)], vec![]);
        sale.id = 2;
        sale.trade_date = NaiveDate::from_ymd_opt(2025, 12, 1).unwrap();
        let fifo = crate::trades::holdings::fifo_allocate(&[], &[g.clone(), sale.clone()]);
        let d = fifo.line_draws(2, 9);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].batch.as_str(), d[0].cost), ("20240904 Pur 20251021 Gift", 11_981_70));
        assert_eq!(acquisition_date(&d[0].batch, d[0].mfdon), NaiveDate::from_ymd_opt(2024, 9, 4));

        // A wholly zero-cost gift keeps the voucher alive with a ±1 paise pair.
        let mut bonus_only = group(vec![lot(1, "20241101 Bonus", 65, 0)], vec![]);
        bonus_only.suspense_ledger_name = Some("Inc - Gifts Received".into());
        let fifo = crate::trades::holdings::fifo_allocate(&[], std::slice::from_ref(&bonus_only));
        let xml = render_trade_message(&bonus_only, &fifo).unwrap();
        assert!(xml.contains("<AMOUNT>-0.01</AMOUNT>") && xml.contains("<AMOUNT>0.01</AMOUNT>"));
    }

    #[test]
    fn split_without_a_ratio_is_blocked() {
        let g = group(vec![ca_line(1, "ITC Ltd", "INE154A01025", "SPLIT", 0)], vec![]);
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("split ratio"), "{err}");
    }

    #[test]
    fn refusals() {
        let empty_fifo = FifoPlan::default();
        // Corporate actions the renderer doesn't handle (e.g. an off-market
        // transfer) pend.
        let ca = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "Off market", 4)], vec![]);
        assert!(matches!(
            render_trade_message(&ca, &empty_fifo),
            Err(Error::NotImplemented(_))
        ));

        // A charge without its expense ledger cannot render.
        let g = group(vec![line(1, "SBIN", "buy", 50, 7_950_000)], vec![charge("STT", 4_000, None)]);
        assert!(render_trade_message(&g, &empty_fifo).is_err());
    }

    fn bal_val(item: &str, batch: &str, acquired: &str, qty: i64, value: i64) -> StockBatchBalance {
        StockBatchBalance {
            stock_item: item.into(),
            // Match the `group()` helper's godown — a corporate action only
            // affects lots in its own godown (demat).
            godown: Some("NJ India Invest Pvt Ltd".into()),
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
        let xml = render_trade_message(&g, &fifo_allocate(&tally, std::slice::from_ref(&g))).unwrap();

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
        let p = preview(&g, &fifo_allocate(&tally, std::slice::from_ref(&g)));
        assert!(!p.blocked, "{:?}", p.block_reason);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
    }

    #[test]
    fn a_zero_cost_demerger_renders_with_a_balancing_paise() {
        // The parent holding is entirely bonus shares (zero cost): it demerges
        // into zero-cost retained + zero-cost demerged lots. With no monetary
        // amount anywhere, a self-cancelling ±1-paise pair on the Shares ledger
        // keeps the voucher from being discarded by Tally.
        let mut g = group(vec![ca_line(1, "ITC Hotels Ltd", "INE379A01028", "DE-MERGE", 29)], vec![]);
        g.parent_stock_item = Some("ITC Ltd".into());
        g.demerger_cost_bps = Some(1351);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 1, 13).unwrap();
        let tally = vec![
            bal_val("ITC Ltd", "20200710 Bonus", "2020-07-10", 10, 0),
            bal_val("ITC Ltd", "20100812 Bonus", "2010-08-12", 280, 0),
        ];
        let xml = render_trade_message(&g, &fifo_allocate(&tally, std::slice::from_ref(&g))).unwrap();

        // The demerged shares still move (quantity), but no cost anywhere.
        assert!(xml.contains("<STOCKITEMNAME>ITC Hotels Ltd</STOCKITEMNAME>"));
        assert!(xml.contains("<ACTUALQTY> 28 Nos</ACTUALQTY>"));
        // The balancing ±1-paise pair persists the otherwise-zero voucher.
        assert!(xml.contains("<AMOUNT>-0.01</AMOUNT>"));
        assert!(xml.contains("<AMOUNT>0.01</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);

        let p = preview(&g, &fifo_allocate(&tally, std::slice::from_ref(&g)));
        assert!(!p.blocked, "{:?}", p.block_reason);
    }

    #[test]
    fn demerger_is_blocked_without_parent_or_ratio_or_lots() {
        let mut g = group(vec![ca_line(1, "ITC Hotels Ltd", "INE379A01028", "DE-MERGE", 29)], vec![]);
        // No parent stock item / ratio yet.
        assert!(render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string().contains("parent stock"));
        g.parent_stock_item = Some("ITC Ltd".into());
        assert!(render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string().contains("cost %"));
        g.demerger_cost_bps = Some(1351);
        // Ratio set but no lots of the parent held → blocked.
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("no lots of the parent stock"), "{err}");
    }

    #[test]
    fn same_day_buys_at_different_rates_get_their_own_batches() {
        let g = group(
            vec![line(1, "SBIN", "buy", 10, 8_000_000), line(2, "SBIN", "buy", 5, 8_100_000)],
            vec![],
        );
        let fifo = fifo_allocate(&[], std::slice::from_ref(&g));
        let xml = render_trade_message(&g, &fifo).unwrap();
        assert!(xml.contains("<BATCHNAME>20250526a Pur</BATCHNAME>"), "{xml}");
        assert!(xml.contains("<BATCHNAME>20250526b Pur</BATCHNAME>"), "{xml}");
    }

    #[test]
    fn holding_period_is_calendar_months_not_365_days() {
        // Bought 2024-03-01, sold 2025-03-01: 365 days but exactly 12 months
        // (not *more than*) → STCG. Sold 2025-03-02 → LTCG.
        let tally = vec![bal_v("SBIN", "NJ India Invest Pvt Ltd", "20240301 Pur", "2024-03-01", 10, 500_000)];
        let mut g = group(vec![line(1, "SBIN", "sell", 10, 600_000)], vec![]);
        g.trade_date = NaiveDate::from_ymd_opt(2025, 3, 1).unwrap();
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let cg = &render_messages(&g, &fifo).unwrap()[1].xml;
        assert!(cg.contains("STCG") && !cg.contains("LTCG"), "{cg}");
        g.trade_date = NaiveDate::from_ymd_opt(2025, 3, 2).unwrap();
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let cg = &render_messages(&g, &fifo).unwrap()[1].xml;
        assert!(cg.contains("LTCG") && !cg.contains("STCG"), "{cg}");
    }

    #[test]
    fn a_debt_etf_bought_after_april_2023_is_always_short_term() {
        let tally = vec![bal_v("LIQUIDBEES", "NJ India Invest Pvt Ltd", "20230501 Pur", "2023-05-01", 10, 500_000)];
        let mut g = group(vec![line_isin(1, "LIQUIDBEES", "INF732E01037", "sell", 10, 600_000)], vec![]);
        g.trade_date = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let fifo = fifo_allocate(&tally, std::slice::from_ref(&g));
        let cg = &render_messages(&g, &fifo).unwrap()[1].xml;
        assert!(cg.contains("STCG") && !cg.contains("LTCG"), "{cg}");
    }

    #[test]
    fn right_issue_receipts_shares_against_suspense_at_the_review_rate() {
        // A rights issue of 20 shares subscribed at ₹150 each: the Shares ledger
        // is debited 20 × 150 = ₹3000 into a "{date} Right Issue" batch and the
        // suspense ledger is credited the same; the voucher balances to zero.
        let mut g = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "RIGHT ISSUE", 20)], vec![]);
        g.right_issue_rate = Some(1_500_000); // ₹150.00 in 1e-4 rupees
        g.suspense_ledger_name = Some("Suspense A/c".into());
        let xml = render_trade_message(&g, &FifoPlan::default()).unwrap();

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

        let p = preview(&g, &FifoPlan::default());
        assert!(!p.blocked, "{:?}", p.block_reason);
        assert!(p.lines.iter().any(|l| l.ledger == "Shares" && l.inventory.is_some()));
    }

    #[test]
    fn ipo_allotment_books_like_a_rights_issue_into_an_ipo_batch() {
        // 50 shares allotted at ₹72: Shares Dr ₹3600 into "{date} IPO", the
        // paid-from (bank) ledger Cr ₹3600.
        let mut g = group(vec![ca_line(1, "NEWCO", "INE0ABC01011", "IPO", 50)], vec![]);
        g.source_kind = "ipo".into();
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("IPO allotment rate"), "{err}");
        g.right_issue_rate = Some(720_000);
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("paid from"), "{err}");
        g.suspense_ledger_name = Some("HDFC Bank".into());
        let xml = render_trade_message(&g, &FifoPlan::default()).unwrap();
        assert!(!xml.contains("<PARTYLEDGERNAME>"));
        assert!(xml.contains("<BATCHNAME>20250526 IPO</BATCHNAME>"));
        assert!(xml.contains("<RATE>72.00/Nos</RATE>"));
        assert!(xml.contains("<LEDGERNAME>HDFC Bank</LEDGERNAME>"));
        assert!(xml.contains("<AMOUNT>-3600.00</AMOUNT>"));
        assert!(xml.contains("<AMOUNT>3600.00</AMOUNT>"));
        assert_eq!(ledger_amounts(&xml).iter().sum::<i64>(), 0);
        assert!(!preview(&g, &FifoPlan::default()).blocked);
    }

    #[test]
    fn right_issue_is_blocked_without_rate_or_suspense() {
        let mut g = group(vec![ca_line(1, "TATACONSUM", "INE192A01025", "RIGHT ISSUE", 20)], vec![]);
        // No subscription rate yet.
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("subscription rate"), "{err}");
        g.right_issue_rate = Some(1_500_000);
        // Rate set but no suspense ledger → blocked.
        let err = render_trade_message(&g, &FifoPlan::default()).unwrap_err().to_string();
        assert!(err.contains("suspense ledger"), "{err}");
        assert!(preview(&g, &FifoPlan::default()).blocked);
    }

    #[test]
    fn four_decimal_rates_survive() {
        assert_eq!(rate_str(729_437), "72.9437");
        assert_eq!(rate_str(7_950_000), "795.00");
        assert_eq!(rupees(-3_967_300), "-39673.00");
        assert_eq!(rupees(5), "0.05");
    }
}
