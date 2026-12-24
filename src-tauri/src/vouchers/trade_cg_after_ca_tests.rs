//! Capital gains on shares sold **after a corporate action** (audit task T-9).
//!
//! Each scenario replays a whole made-up history through the push's FIFO
//! replay — buy, then one corporate action, then a sale — and checks the sale's
//! capital-gains voucher: which lots are short- or long-term, and at what cost.
//! The rules under test (an engineering summary, to be confirmed by a CA):
//!
//! | action | holding period starts | cost of the lots |
//! | --- | --- | --- |
//! | bonus | the date the bonus shares were received | zero; the original shares keep theirs |
//! | split | the original purchase date | the same total, spread over the new quantity |
//! | demerger | the original purchase date, for both companies | divided by the demerger's cost % |
//! | rights issue | the date the rights shares were received | the price paid for them |
//!
//! "Long-term" for listed equity = held **more than** 12 calendar months
//! (`trades::holding_period`), so a sale on the anniversary is still
//! short-term and the day after is long-term. All names and figures are
//! invented.

use super::*;
use crate::models::{TradeGroupRow, TradeLine};
use crate::trades::holdings::fifo_allocate;

const GODOWN: &str = "Demo Broker Demat";
const SHARES: &str = "Shares";
const STCG: &str = "STCG on Sale of Shares";
const LTCG: &str = "LTCG on Sale of Shares";

/// ₹ → 1e-4 rupees (a trade rate).
fn rate(rupees: i64) -> i64 {
    rupees * 10_000
}

/// ₹ → paise.
fn rs(rupees: i64) -> i64 {
    rupees * 100
}

/// A group of the one made-up investor, with every ledger a push needs.
fn base(id: i64, date: &str, trades: Vec<TradeLine>) -> TradeGroupRow {
    let named = |n: &str| Some(n.to_string());
    TradeGroupRow {
        investor: "DEMO INVESTOR".into(),
        contract_no: Some(format!("CN{id}")),
        company: named("Demo Investor Co"),
        broker_ledger_name: named("Broker - Demo Broker"),
        shares_ledger_name: named(SHARES),
        etf_ledger_name: named("ETF"),
        capital_ledger_name: named("Capital - Demo Investor"),
        stcg_ledger_name: named(STCG),
        ltcg_ledger_name: named(LTCG),
        suspense_ledger_name: named("Bank - Demo"),
        godown: named(GODOWN),
        trades,
        ..crate::test_support::trade_group(id, date)
    }
}

fn trade(id: i64, item: &str, isin: &str, action: &str, qty: i64, rate: i64) -> TradeLine {
    TradeLine { isin: Some(isin.into()), ..crate::test_support::trade_line(id, item, action, qty, rate) }
}

fn ca(id: i64, item: &str, isin: &str, label: &str, qty: i64) -> TradeLine {
    TradeLine { corporate_action: Some(label.into()), ..trade(id, item, isin, "corporateAction", qty, 0) }
}

fn buy(id: i64, date: &str, item: &str, isin: &str, qty: i64, rupees: i64) -> TradeGroupRow {
    base(id, date, vec![trade(id * 10, item, isin, "buy", qty, rate(rupees))])
}

fn sell(id: i64, date: &str, item: &str, isin: &str, qty: i64, rupees: i64) -> TradeGroupRow {
    base(id, date, vec![trade(id * 10, item, isin, "sell", qty, rate(rupees))])
}

fn bonus(id: i64, date: &str, item: &str, isin: &str, qty: i64) -> TradeGroupRow {
    base(id, date, vec![ca(id * 10, item, isin, "BONUS", qty)])
}

fn split(id: i64, date: &str, item: &str, isin: &str, from: i64, to: i64) -> TradeGroupRow {
    TradeGroupRow {
        split_ratio_from: Some(from),
        split_ratio_to: Some(to),
        ..base(id, date, vec![ca(id * 10, item, isin, "SPLIT", 0)])
    }
}

fn demerger(id: i64, date: &str, parent: &str, new_item: &str, new_isin: &str, qty: i64, bps: i64) -> TradeGroupRow {
    TradeGroupRow {
        parent_stock_item: Some(parent.into()),
        demerger_cost_bps: Some(bps),
        ..base(id, date, vec![ca(id * 10, new_item, new_isin, "DE-MERGE", qty)])
    }
}

fn rights(id: i64, date: &str, item: &str, isin: &str, qty: i64, rupees: i64) -> TradeGroupRow {
    TradeGroupRow {
        right_issue_rate: Some(rate(rupees)),
        ..base(id, date, vec![ca(id * 10, item, isin, "RIGHT ISSUE", qty)])
    }
}

/// The capital-gains voucher of a sale, by ledger (Dr negative, Cr positive).
#[derive(Debug, Default, PartialEq)]
struct Cg {
    /// Shares ledger: −(sale value − cost of the lots sold).
    shares: i64,
    stcg: i64,
    ltcg: i64,
}

/// Replay `history` (oldest first, no earlier Tally stock) and return the
/// capital-gains voucher of group `sale_id`. Every group of the history must
/// render, and every voucher must balance.
fn cg_of(history: &[TradeGroupRow], sale_id: i64) -> Cg {
    let fifo = fifo_allocate(&[], history);
    for g in history {
        assert!(!fifo.is_short(g.id), "group {} ran out of stock", g.id);
        for v in render_messages(g, &fifo).unwrap_or_else(|e| panic!("group {}: {e}", g.id)) {
            assert_eq!(ledger_total(&v.xml), 0, "group {} voucher {} doesn't balance", g.id, v.remote_id);
        }
    }
    let sale = history.iter().find(|g| g.id == sale_id).unwrap();
    let entries = build_capital_gains(sale, &fifo).unwrap().expect("a capital-gains voucher");
    let mut cg = Cg::default();
    for e in entries {
        match e.ledger.as_str() {
            SHARES => cg.shares += e.amount,
            STCG => cg.stcg += e.amount,
            LTCG => cg.ltcg += e.amount,
            other => panic!("unexpected ledger {other} in the capital-gains voucher"),
        }
    }
    cg
}

/// Short-term gain, long-term gain and the total cost of the lots sold, given
/// the sale value — the shape every assertion below takes.
fn expect(sale_value: i64, cost: i64, stcg: i64, ltcg: i64) -> Cg {
    assert_eq!(stcg + ltcg, sale_value - cost, "test arithmetic");
    Cg { shares: -(sale_value - cost), stcg, ltcg }
}

/// Sum of the top-level ledger amounts of a rendered voucher, in paise.
fn ledger_total(xml: &str) -> i64 {
    xml.lines()
        .filter(|l| l.starts_with(" <AMOUNT>"))
        .map(|l| {
            let v = l.trim().trim_start_matches("<AMOUNT>").trim_end_matches("</AMOUNT>");
            (v.parse::<f64>().unwrap() * 100.0).round() as i64
        })
        .sum()
}

// ---------------------------------------------------------------- bonus

const ALPHA: &str = "Alpha Industries Ltd";
const ALPHA_ISIN: &str = "INE000A01016";

/// Bought 10 @ ₹100 on 10 Jan 2024; 1:1 bonus received 3 Jun 2024.
fn alpha_with_bonus() -> Vec<TradeGroupRow> {
    vec![buy(1, "2024-01-10", ALPHA, ALPHA_ISIN, 10, 100), bonus(2, "2024-06-03", ALPHA, ALPHA_ISIN, 10)]
}

#[test]
fn bonus_shares_are_zero_cost_and_held_from_the_bonus_date() {
    // Sell all 20 @ ₹150 on 20 Jan 2025: the 10 bought (> 12 months, cost
    // ₹1000) are long-term, gain ₹500; the 10 bonus (7 months, cost 0) are
    // short-term, gain ₹1500 — one sale, part long and part short.
    let mut h = alpha_with_bonus();
    h.push(sell(3, "2025-01-20", ALPHA, ALPHA_ISIN, 20, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(3000), rs(1000), rs(1500), rs(500)));
}

#[test]
fn bonus_shares_turn_long_term_the_day_after_their_first_anniversary() {
    // FIFO sells the bought lot first, so 15 of 20 = all 10 bought + 5 bonus.
    // On 3 Jun 2025 (exactly 12 months after the bonus) the bonus part is
    // still short-term; on 4 Jun 2025 it is long-term. Cost: ₹1000 + 0.
    let mut h = alpha_with_bonus();
    h.push(sell(3, "2025-06-03", ALPHA, ALPHA_ISIN, 15, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(2250), rs(1000), rs(750), rs(500)));

    let mut h = alpha_with_bonus();
    h.push(sell(3, "2025-06-04", ALPHA, ALPHA_ISIN, 15, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(2250), rs(1000), 0, rs(1250)));
}

#[test]
fn a_bonus_leaves_the_original_shares_cost_and_date_alone() {
    // Selling only 10 (the bought lot, FIFO) after the bonus: cost stays the
    // full ₹1000 (not spread over 20 shares) and the period runs from the buy.
    let mut h = alpha_with_bonus();
    h.push(sell(3, "2025-01-10", ALPHA, ALPHA_ISIN, 10, 150));
    // 10 Jan 2025 = exactly 12 months → still short-term.
    assert_eq!(cg_of(&h, 3), expect(rs(1500), rs(1000), rs(500), 0));

    let mut h = alpha_with_bonus();
    h.push(sell(3, "2025-01-11", ALPHA, ALPHA_ISIN, 10, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(1500), rs(1000), 0, rs(500)));
}

// ---------------------------------------------------------------- split

const BETA: &str = "Beta Motors Ltd";
const BETA_ISIN: &str = "INE000B01014";

/// Bought 10 @ ₹1000 (cost ₹10,000) on 10 Jan 2024; 1 → 5 split on 2 Sep 2024.
fn beta_with_split() -> Vec<TradeGroupRow> {
    vec![buy(1, "2024-01-10", BETA, BETA_ISIN, 10, 1000), split(2, "2024-09-02", BETA, BETA_ISIN, 1, 5)]
}

#[test]
fn split_shares_keep_the_purchase_date_and_total_cost() {
    // 50 shares after the split, still costing ₹10,000 (₹200 each). Sold
    // 11 Jan 2025 — four months after the split but more than 12 months after
    // the buy → long-term.
    let mut h = beta_with_split();
    h.push(sell(3, "2025-01-11", BETA, BETA_ISIN, 50, 250));
    assert_eq!(cg_of(&h, 3), expect(rs(12_500), rs(10_000), 0, rs(2500)));

    // On the purchase anniversary itself it is still short-term.
    let mut h = beta_with_split();
    h.push(sell(3, "2025-01-10", BETA, BETA_ISIN, 50, 250));
    assert_eq!(cg_of(&h, 3), expect(rs(12_500), rs(10_000), rs(2500), 0));
}

#[test]
fn a_partial_sale_after_a_split_takes_cost_per_new_share() {
    // 20 of the 50 split shares carry 20 × ₹200 = ₹4000 of the cost.
    let mut h = beta_with_split();
    h.push(sell(3, "2025-02-03", BETA, BETA_ISIN, 20, 250));
    assert_eq!(cg_of(&h, 3), expect(rs(5000), rs(4000), 0, rs(1000)));
}

#[test]
fn a_split_mixes_long_and_short_lots_by_their_own_purchase_dates() {
    // Two buys either side of a year before the sale, then a 1 → 2 split:
    // 10 @ ₹400 on 10 Jan 2024 (→ 20 shares, ₹4000) and 10 @ ₹500 on
    // 10 Jun 2024 (→ 20 shares, ₹5000). Selling all 40 @ ₹300 on 1 Mar 2025:
    // the January lot is long-term (gain ₹2000), the June lot short-term
    // (gain ₹1000).
    let h = vec![
        buy(1, "2024-01-10", BETA, BETA_ISIN, 10, 400),
        buy(2, "2024-06-10", BETA, BETA_ISIN, 10, 500),
        split(3, "2024-09-02", BETA, BETA_ISIN, 1, 2),
        sell(4, "2025-03-01", BETA, BETA_ISIN, 40, 300),
    ];
    assert_eq!(cg_of(&h, 4), expect(rs(12_000), rs(9000), rs(1000), rs(2000)));
}

// ---------------------------------------------------------------- demerger

const GAMMA: &str = "Gamma Holdings Ltd";
const GAMMA_ISIN: &str = "INE000C01012";
const SPINCO: &str = "Gamma Spinco Ltd";
const SPINCO_ISIN: &str = "INE000D01010";

/// Bought 100 Gamma @ ₹200 (₹20,000) on 10 Jan 2024; on 1 Aug 2024 it demerges
/// 1 Spinco for every 2 Gamma (50 Spinco) with 25 % of the cost moving to
/// Spinco: Spinco ₹5000, Gamma keeps ₹15,000.
fn gamma_with_demerger() -> Vec<TradeGroupRow> {
    vec![
        buy(1, "2024-01-10", GAMMA, GAMMA_ISIN, 100, 200),
        demerger(2, "2024-08-01", GAMMA, SPINCO, SPINCO_ISIN, 50, 2500),
    ]
}

#[test]
fn demerged_company_shares_keep_the_parents_purchase_date_and_cost_share() {
    // 50 Spinco @ ₹150 on 15 Jan 2025: long-term (from the Jan 2024 buy, not
    // the Aug 2024 demerger), cost ₹5000.
    let mut h = gamma_with_demerger();
    h.push(sell(3, "2025-01-15", SPINCO, SPINCO_ISIN, 50, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(7500), rs(5000), 0, rs(2500)));

    // Before the parent's anniversary it is short-term.
    let mut h = gamma_with_demerger();
    h.push(sell(3, "2025-01-10", SPINCO, SPINCO_ISIN, 50, 150));
    assert_eq!(cg_of(&h, 3), expect(rs(7500), rs(5000), rs(2500), 0));
}

#[test]
fn the_parent_keeps_its_purchase_date_and_the_remaining_cost() {
    // 100 Gamma @ ₹180 on 15 Jan 2025: long-term, cost ₹15,000 (75 %).
    let mut h = gamma_with_demerger();
    h.push(sell(3, "2025-01-15", GAMMA, GAMMA_ISIN, 100, 180));
    assert_eq!(cg_of(&h, 3), expect(rs(18_000), rs(15_000), 0, rs(3000)));
}

#[test]
fn selling_both_companies_together_after_a_demerger() {
    // One contract note selling both on 10 Jan 2025 (exactly 12 months after
    // the buy): both short-term; costs ₹15,000 + ₹5000 = the original ₹20,000.
    let mut h = gamma_with_demerger();
    h.push(base(
        3,
        "2025-01-10",
        vec![
            trade(30, GAMMA, GAMMA_ISIN, "sell", 100, rate(180)),
            trade(31, SPINCO, SPINCO_ISIN, "sell", 50, rate(150)),
        ],
    ));
    assert_eq!(cg_of(&h, 3), expect(rs(25_500), rs(20_000), rs(5500), 0));
}

// ---------------------------------------------------------------- rights issue

const DELTA: &str = "Delta Chemicals Ltd";
const DELTA_ISIN: &str = "INE000E01018";

/// Bought 10 @ ₹100 on 10 Jan 2024; 5 rights shares subscribed @ ₹80 on
/// 15 Jul 2024.
fn delta_with_rights() -> Vec<TradeGroupRow> {
    vec![buy(1, "2024-01-10", DELTA, DELTA_ISIN, 10, 100), rights(2, "2024-07-15", DELTA, DELTA_ISIN, 5, 80)]
}

#[test]
fn rights_shares_cost_what_was_paid_and_are_held_from_allotment() {
    // All 15 @ ₹120 on 1 Mar 2025: the 10 bought are long-term (gain ₹200),
    // the 5 rights (cost ₹400, held 7 months) short-term (gain ₹200).
    let mut h = delta_with_rights();
    h.push(sell(3, "2025-03-01", DELTA, DELTA_ISIN, 15, 120));
    assert_eq!(cg_of(&h, 3), expect(rs(1800), rs(1400), rs(200), rs(200)));
}

#[test]
fn rights_shares_turn_long_term_the_day_after_their_first_anniversary() {
    let mut h = delta_with_rights();
    h.push(sell(3, "2025-07-15", DELTA, DELTA_ISIN, 15, 120));
    assert_eq!(cg_of(&h, 3), expect(rs(1800), rs(1400), rs(200), rs(200)));

    let mut h = delta_with_rights();
    h.push(sell(3, "2025-07-16", DELTA, DELTA_ISIN, 15, 120));
    assert_eq!(cg_of(&h, 3), expect(rs(1800), rs(1400), 0, rs(400)));
}
