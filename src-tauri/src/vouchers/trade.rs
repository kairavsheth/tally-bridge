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
    BatchAlloc, InventoryPreview, TradeGroupRow, TradeVoucherPreview, VoucherLine,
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

/// Render the `<TALLYMESSAGE>` block for one trade group, using its FIFO plan.
pub fn render_trade_message(group: &TradeGroupRow, fifo: &FifoPlan) -> Result<String> {
    if is_bonus_group(group) {
        return render_bonus_message(group);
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
    fn refusals() {
        let empty_fifo = FifoPlan::default();
        // Non-bonus corporate actions are still pending review.
        let ca = group(vec![ca_line(1, "ITCHOTELS", "INE379A01028", "DE-MERGE", 4)], vec![]);
        assert!(matches!(
            render_trade_message(&ca, &empty_fifo),
            Err(Error::NotImplemented(_))
        ));

        // A charge without its expense ledger cannot render.
        let g = group(vec![line(1, "SBIN", "buy", 50, 7_950_000)], vec![charge("STT", 4_000, None)]);
        assert!(render_trade_message(&g, &empty_fifo).is_err());
    }

    #[test]
    fn four_decimal_rates_survive() {
        assert_eq!(rate_str(729_437), "72.9437");
        assert_eq!(rate_str(7_950_000), "795.00");
        assert_eq!(rupees(-3_967_300), "-39673.00");
        assert_eq!(rupees(5), "0.05");
    }
}
