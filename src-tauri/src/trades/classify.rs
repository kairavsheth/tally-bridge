//! Trade-domain adapter for the assignment learner (`crate::learn`): turns a
//! stored trade group into its **assignment slots** — company, the group's
//! ledgers, the godown, one expense ledger per charge and one stock item per
//! line — each with the context features, name keywords and current value
//! the classifier needs. Pure; the command layer supplies masters/history.
//!
//! Which slots exist mirrors the review screen's requirements (`isReady` in
//! `features/trades/format.ts`): a bonus/demerger/split/rights group has no
//! broker side, only sell groups need the capital-gains ledgers, etc.

use crate::learn::{clean, FeatureBag, Query};
use crate::models::{ReviewSlot, TradeGroupRow, TradeReviewItem};

use super::{
    is_bonus_line, is_buyback_line, is_demerger_line, is_gift_in_line, is_gift_out_line, is_ipo_line, is_merger_line, is_right_issue_line, is_split_line,
    matching,
};

/// **Routine ledgers**: fields whose ledger is the same for every group of a
/// company. Once a company's standard is set (Classify Trades -> Routine
/// ledgers), these slots take it automatically and are never queued for
/// review. `(learner field, label)`.
pub const ROUTINE_FIELDS: &[(&str, &str)] = &[
    ("sharesLedger", "Shares ledger (inventory)"),
    ("etfLedger", "ETF ledger (inventory)"),
    ("stcgLedger", "Short-term capital-gains ledger"),
    ("ltcgLedger", "Long-term capital-gains ledger"),
    ("deductibleCapLedger", "Ledger to capitalise deductible expenses"),
    ("dividendLedger", "Dividend income ledger (buybacks)"),
];

/// Settings key holding the routine ledgers: JSON `{company: {field: {id, name}}}`.
pub const ROUTINE_SETTING_KEY: &str = "trades.routineLedgers";

pub fn is_routine_field(field: &str) -> bool {
    ROUTINE_FIELDS.iter().any(|(f, _)| *f == field)
}

/// Which master list a slot draws its candidates from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MasterKind {
    Company,
    Ledger,
    StockItem,
    Godown,
}

impl MasterKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MasterKind::Company => "company",
            MasterKind::Ledger => "ledger",
            MasterKind::StockItem => "stockItem",
            MasterKind::Godown => "godown",
        }
    }
}

/// One assignable slot of a group.
#[derive(Debug, Clone)]
pub struct SlotSpec {
    /// Unique within the group: `brokerLedger`, `chargeLedger:40`, `stockItem:17`.
    pub slot: String,
    /// The learner field (slot without its per-row suffix).
    pub field: &'static str,
    pub master: MasterKind,
    /// Human label for the review screen.
    pub label: String,
    /// Whether the voucher can't be built without it.
    pub required: bool,
    pub query: Query,
    /// Current stored value: (GUID when the column stores one, name).
    pub current_id: Option<String>,
    pub current_name: Option<String>,
    /// The group roles (`group_roles`) its candidates are drawn from — empty
    /// = every master of its kind. See [`slot_roles`].
    pub roles: Vec<&'static str>,
}

/// Coarse kind of the whole group, a context feature for every slot.
pub fn group_kind(g: &TradeGroupRow) -> &'static str {
    let all = |f: fn(&str, Option<&str>) -> bool| {
        !g.trades.is_empty() && g.trades.iter().all(|t| f(&t.action, t.corporate_action.as_deref()))
    };
    if all(is_bonus_line) {
        "bonus"
    } else if all(is_demerger_line) {
        "demerger"
    } else if all(is_split_line) {
        "split"
    } else if all(is_right_issue_line) {
        "rightIssue"
    } else if all(is_ipo_line) {
        "ipo"
    } else if all(is_merger_line) {
        "merger"
    } else if all(is_buyback_line) {
        "buyback"
    } else if all(is_gift_in_line) {
        "giftIn"
    } else if all(is_gift_out_line) {
        "giftOut"
    } else if g.trades.iter().any(|t| t.action == "corporateAction") {
        "corporateAction"
    } else {
        let buy = g.trades.iter().any(|t| t.action == "buy");
        let sell = g.trades.iter().any(|t| t.action == "sell");
        match (buy, sell) {
            (true, true) => "mixed",
            (false, true) => "sell",
            _ => "buy",
        }
    }
}

/// Every slot of a group, company first (the other slots' candidates depend
/// on it).
pub fn slots(g: &TradeGroupRow) -> Vec<SlotSpec> {
    let kind = group_kind(g);
    let ca_only = matches!(kind, "bonus" | "demerger" | "split" | "rightIssue" | "ipo" | "merger" | "giftIn" | "giftOut");
    let sells = g.trades.iter().any(|t| t.action == "sell") && !ca_only;
    let buyback = kind == "buyback";
    let etf = |t: &crate::models::TradeLine| {
        matching::is_etf(t.isin.as_deref(), &t.symbol, t.security_name.as_deref())
    };
    let need_shares = g.trades.iter().any(|t| !etf(t)) || matches!(kind, "demerger" | "merger");
    let need_etf = g.trades.iter().any(etf);
    let investor = &g.investor;
    let broker = &g.broker;
    let demat = g.demat.as_deref().unwrap_or("");

    // Context shared by group-level slots.
    let base = |bag: &mut FeatureBag, w_broker: f32, w_demat: f32, w_inv: f32| {
        bag.cat("broker", broker, w_broker)
            .exact("demat", demat, w_demat)
            .text("inv", investor, w_inv)
            .cat("gkind", kind, 0.3)
            .cat("src", &g.source_kind, 0.1);
    };

    let mut out = Vec::new();

    // Company: investor identity (+ the trade date's FY tokens for the name).
    {
        let mut bag = FeatureBag::new();
        bag.text("inv", investor, 1.0).exact("demat", demat, 0.8).cat("broker", broker, 0.2);
        let mut kw = clean::keywords(investor);
        kw.extend(matching::fy_tokens(g.trade_date).iter().map(|t| clean::compact(t)));
        out.push(SlotSpec {
            slot: "company".into(),
            field: "company",
            master: MasterKind::Company,
            roles: Vec::new(),
            label: "Company".into(),
            required: true,
            query: Query { features: bag.build(), keywords: kw, required: vec![], exact: vec![], facets: vec![] },
            // Stored by GUID; the command layer resolves the display name.
            current_id: g.company.clone(),
            current_name: g.company.clone(),
        });
    }

    let mut ledger = |slot: &'static str,
                      label: &str,
                      required: bool,
                      bag: FeatureBag,
                      keywords: Vec<String>,
                      req: &[&str],
                      cur: (&Option<String>, &Option<String>)| {
        out.push(SlotSpec {
            slot: slot.into(),
            field: slot,
            master: MasterKind::Ledger,
            roles: Vec::new(),
            label: label.into(),
            required,
            query: Query {
                features: bag.build(),
                keywords,
                required: req.iter().map(|r| r.to_string()).collect(),
                exact: vec![],
                facets: vec![],
            },
            current_id: cur.0.clone(),
            current_name: cur.1.clone(),
        });
    };

    if !ca_only {
        let mut bag = FeatureBag::new();
        base(&mut bag, 1.0, 1.0, 0.3);
        let mut kw = clean::keywords(broker);
        kw.extend(["broker", "margin"].map(String::from));
        let req = clean::keywords(broker);
        let req: Vec<&str> = req.iter().map(String::as_str).collect();
        ledger(
            "brokerLedger",
            if buyback {
                "Proceeds received in (ledger)"
            } else if g.source_kind == "offMarket" {
                "Paid from / received in (ledger)"
            } else {
                "Broker / demat ledger"
            },
            true,
            bag,
            kw,
            &req,
            (&g.broker_ledger_guid, &g.broker_ledger_name),
        );
    }
    if need_shares || g.shares_ledger_guid.is_some() {
        let mut bag = FeatureBag::new();
        base(&mut bag, 0.3, 0.2, 0.2);
        bag.cat("asset", "equity", 1.0);
        ledger(
            "sharesLedger",
            "Shares ledger (inventory)",
            need_shares,
            bag,
            clean::keywords("shares"),
            &["shares"],
            (&g.shares_ledger_guid, &g.shares_ledger_name),
        );
    }
    if need_etf || g.etf_ledger_guid.is_some() {
        let mut bag = FeatureBag::new();
        base(&mut bag, 0.3, 0.2, 0.2);
        bag.cat("asset", "etf", 1.0);
        ledger(
            "etfLedger",
            "ETF ledger (inventory)",
            need_etf,
            bag,
            clean::keywords("etf"),
            &["etf"],
            (&g.etf_ledger_guid, &g.etf_ledger_name),
        );
    }
    if kind == "bonus" || sells {
        let mut bag = FeatureBag::new();
        base(&mut bag, 0.1, 0.4, 1.0);
        let mut kw = clean::keywords(investor);
        kw.extend(["cap", "capital"].map(String::from));
        ledger(
            "capitalLedger",
            "Capital ledger (bonus balancing entry)",
            true,
            bag,
            kw,
            &["cap", "capital"],
            (&g.capital_ledger_guid, &g.capital_ledger_name),
        );
    }
    if sells {
        for (slot, label, word) in [
            ("stcgLedger", "Short-term capital-gains ledger", "stcg"),
            ("ltcgLedger", "Long-term capital-gains ledger", "ltcg"),
        ] {
            let mut bag = FeatureBag::new();
            base(&mut bag, 0.2, 0.2, 0.2);
            bag.cat("gain", word, 1.0);
            let cur = if word == "stcg" {
                (&g.stcg_ledger_guid, &g.stcg_ledger_name)
            } else {
                (&g.ltcg_ledger_guid, &g.ltcg_ledger_name)
            };
            ledger(slot, label, true, bag, vec![word.into(), "share".into()], &[word], cur);
        }
    }

    // A gift books against the ledger the user chose (stored in the suspense
    // columns, like an IPO's paid-from ledger).
    if matches!(kind, "giftIn" | "giftOut") {
        let mut bag = FeatureBag::new();
        base(&mut bag, 0.1, 0.1, 0.3);
        ledger(
            "suspenseLedger",
            if kind == "giftIn" { "Gift ledger (gift received)" } else { "Gift ledger (gift given)" },
            true,
            bag,
            vec!["gift".into()],
            &["gift"],
            (&g.suspense_ledger_guid, &g.suspense_ledger_name),
        );
    }

    if buyback {
        let mut bag = FeatureBag::new();
        base(&mut bag, 0.1, 0.1, 0.3);
        bag.cat("income", "dividend", 1.0);
        ledger(
            "dividendLedger",
            "Dividend income ledger (buyback proceeds)",
            true,
            bag,
            vec!["dividend".into(), "income".into()],
            &["dividend"],
            (&g.dividend_ledger_guid, &g.dividend_ledger_name),
        );
    }

    // On a sell group the capital_ledger column is the *ledger to capitalise
    // deductible expenses* (an intermediate ledger the CG voucher credits) —
    // a different decision from a bonus group's capital-account balancing
    // entry, so it is its own learner field (and a routine ledger).
    if sells {
        if let Some(s) = out.iter_mut().find(|s| s.slot == "capitalLedger") {
            s.field = "deductibleCapLedger";
            s.label = "Ledger to capitalise deductible expenses".into();
            s.query.keywords = ["capitalise", "capitalize", "capitalisation", "deductible"]
                .iter()
                .flat_map(|w| clean::keywords(w))
                .collect();
            s.query.required = s.query.keywords.clone();
            // The CG voucher only books it for deductible charges (a buyback
            // from the corporate-actions module has none).
            s.required = g.charges.iter().any(|c| c.deductible);
        }
    }

    // Charges: kind + printed label (+ a little broker/side context).
    for c in &g.charges {
        let mut bag = FeatureBag::new();
        bag.cat("kind", &c.kind, 1.0)
            .text("label", &c.name, 0.8)
            .cat("broker", broker, 0.2)
            .cat("gkind", kind, 0.2);
        let hints = matching::charge_keywords(&c.kind);
        let mut kw = clean::keywords(&c.name);
        for h in hints {
            kw.extend(clean::keywords(h));
        }
        // Contract-note levies book to trading expense ledgers ("Exps -
        // (Trading) STT" over "Exps - (MF) STT").
        kw.push("trading".into());
        // The exchange the trades went through tells NSE vs BSE turnover
        // ledgers apart ("Exps - (Trading) TOC NSE").
        for t in &g.trades {
            for e in clean::keywords(t.exchange.as_deref().unwrap_or("")) {
                if !kw.contains(&e) {
                    kw.push(e);
                }
            }
        }
        let required: Vec<String> = hints.iter().map(|h| h.to_string()).collect();
        out.push(SlotSpec {
            slot: format!("chargeLedger:{}", c.id),
            field: "chargeLedger",
            master: MasterKind::Ledger,
            roles: Vec::new(),
            label: format!("Expense ledger · {}", c.name),
            required: true,
            query: Query { features: bag.build(), keywords: kw, required, exact: vec![], facets: vec![] },
            current_id: c.ledger_guid.clone(),
            current_name: c.ledger_name.clone(),
        });
    }

    // Godown: the broker/demat the holding sits in.
    {
        let mut bag = FeatureBag::new();
        bag.cat("broker", broker, 1.0).exact("demat", demat, 1.0).text("inv", investor, 0.2);
        let kw = clean::keywords(broker);
        out.push(SlotSpec {
            slot: "godown".into(),
            field: "godown",
            master: MasterKind::Godown,
            roles: Vec::new(),
            label: "Godown (broker / demat)".into(),
            required: true,
            query: Query { features: bag.build(), required: kw.clone(), keywords: kw, exact: vec![], facets: vec![] },
            current_id: g.godown_guid.clone(),
            current_name: g.godown_guid.as_ref().and(g.godown.clone()),
        });
    }

    // Stock items: ISIN is the strongest identity; symbol/name for the rest.
    for t in &g.trades {
        let mut bag = FeatureBag::new();
        bag.exact("isin", t.isin.as_deref().unwrap_or(""), 1.5)
            .exact("sym", &t.symbol, 1.0)
            .text("sec", t.security_name.as_deref().unwrap_or(""), 0.6);
        let mut kw = clean::keywords(&t.symbol);
        kw.extend(clean::keywords(t.security_name.as_deref().unwrap_or("")));
        let mut exact = vec![clean::compact(&t.symbol)];
        if let Some(n) = t.security_name.as_deref() {
            exact.push(clean::compact(n));
        }
        out.push(SlotSpec {
            slot: format!("stockItem:{}", t.id),
            field: "stockItem",
            master: MasterKind::StockItem,
            roles: Vec::new(),
            label: format!("Stock item · {}", t.symbol),
            required: true,
            query: Query { features: bag.build(), keywords: kw, required: vec![], exact, facets: vec![] },
            // Assigned only once it has a GUID (the name alone defaults to the
            // symbol and is just a label).
            current_id: t.stock_item_guid.clone(),
            current_name: t.stock_item_guid.as_ref().map(|_| t.stock_item.clone()),
        });
    }

    for s in &mut out {
        s.roles = slot_roles(g, s);
    }
    out
}

/// The group roles a slot's candidates come from (Settings → Tally groups):
/// a role the user hasn't configured filters nothing, so these only narrow
/// the pickers once set up.
pub fn slot_roles(g: &TradeGroupRow, s: &SlotSpec) -> Vec<&'static str> {
    use crate::group_roles as gr;
    match s.field {
        "brokerLedger" if group_kind(g) == "buyback" => vec![gr::BROKER, gr::BANK, gr::BANK_OD],
        // An off-market counterparty is a bank, a relative's loan account …
        "brokerLedger" if g.source_kind == "offMarket" => Vec::new(),
        "brokerLedger" => vec![gr::BROKER],
        "sharesLedger" | "etfLedger" => vec![gr::INVESTMENT],
        "capitalLedger" => vec![gr::CAPITAL],
        "stcgLedger" | "ltcgLedger" => vec![gr::CAPITAL_GAINS],
        "dividendLedger" => vec![gr::DIVIDEND],
        "chargeLedger" => vec![gr::TRADE_EXPENSE],
        "stockItem" => {
            let line = s.slot.strip_prefix("stockItem:").and_then(|id| id.parse::<i64>().ok());
            let etf = g
                .trades
                .iter()
                .find(|t| Some(t.id) == line)
                .is_some_and(|t| matching::is_etf(t.isin.as_deref(), &t.symbol, t.security_name.as_deref()));
            vec![if etf { gr::ETF } else { gr::SHARES }]
        }
        _ => Vec::new(),
    }
}

/// The group roles of a routine ledger field's picker.
pub fn routine_roles(field: &str) -> Vec<&'static str> {
    use crate::group_roles as gr;
    match field {
        "sharesLedger" | "etfLedger" => vec![gr::INVESTMENT],
        "stcgLedger" | "ltcgLedger" => vec![gr::CAPITAL_GAINS],
        "dividendLedger" => vec![gr::DIVIDEND],
        _ => Vec::new(),
    }
}

/// Whether a slot still wants a human decision (mirrors `slotPending` in
/// `components/SlotReview.tsx`).
pub fn slot_pending(s: &ReviewSlot) -> bool {
    match s.state.as_deref() {
        Some("routine" | "reviewed") => false,
        Some("auto" | "suggested" | "conflict") => true,
        _ => s.required && s.current_name.is_none(),
    }
}

/// Groups entered on the Corporate Actions screen — corporate actions, IPO
/// allotments, off-market trades and gifts: their values are entered there,
/// not proposed by the learner — a filled slot counts as decided.
pub fn is_corporate_action_source(g: &TradeGroupRow) -> bool {
    matches!(g.source_kind.as_str(), "corporateAction" | "ipo" | "offMarket" | "gift")
}

/// A group's review status, from its slots. `classified` = it has verdicts.
pub fn group_status(g: &TradeGroupRow, slots: &[ReviewSlot], classified: bool) -> TradeReviewItem {
    let classified = classified || is_corporate_action_source(g);
    let to_assign = slots.iter().filter(|s| slot_pending(s) && s.current_name.is_none()).count();
    let to_review = slots.iter().filter(|s| slot_pending(s) && s.current_name.is_some()).count();

    // Corporate actions imported from the old transaction reports (other than
    // a bonus) have no input screen any more — flagged, never pushable. Those
    // from the corporate-actions module carry their inputs and render.
    let ca_pending = !is_corporate_action_source(g)
        && g.trades
            .iter()
            .any(|t| t.action == "corporateAction" && !is_bonus_line(&t.action, t.corporate_action.as_deref()));

    let status = if g.deleted {
        "deleted"
    } else if g.tally_voucher_id.is_some() {
        "pushed"
    } else if !classified {
        "unclassified"
    } else if to_assign > 0 {
        "toAssign"
    } else if to_review > 0 {
        "toReview"
    } else {
        "reviewed"
    };
    TradeReviewItem {
        group_id: g.id,
        status: status.into(),
        to_review,
        to_assign,
        ca_pending,
        slots: slots.to_vec(),
    }
}

/// The auto-filled narration: the contract number (else the trade date) and a
/// summary of the trades, quantities netted per action + symbol — e.g.
/// "Contract No.CN123: Buy 50 SBIN, Sell 10 ITC".
pub fn default_narration(g: &TradeGroupRow) -> String {
    let head = match g.contract_no.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(no) => format!("Contract No.{no}"),
        None => format!("Trades of {}", g.trade_date.format("%d-%m-%Y")),
    };
    let mut parts: Vec<(String, String, i64)> = Vec::new();
    for t in &g.trades {
        let verb = match t.action.as_str() {
            "buy" => "Buy".to_string(),
            "sell" => "Sell".to_string(),
            _ => t.corporate_action.clone().unwrap_or_else(|| "Corporate action".into()),
        };
        match parts.iter_mut().find(|(v, s, _)| *v == verb && *s == t.symbol) {
            Some(p) => p.2 += t.quantity,
            None => parts.push((verb, t.symbol.clone(), t.quantity)),
        }
    }
    let summary: Vec<String> = parts.iter().map(|(v, s, q)| format!("{v} {q} {s}")).collect();
    let mut out = if summary.is_empty() { head } else { format!("{head}: {}", summary.join(", ")) };
    // Keep it readable in Tally's narration field.
    if out.chars().count() > 240 {
        out = out.chars().take(239).collect::<String>() + "…";
    }
    out
}

/// Charge kinds with a deductible-from-capital-gains default, `(kind, label)`.
pub const CHARGE_KINDS: &[(&str, &str)] = &[
    ("brokerage", "Brokerage"),
    ("stt", "STT"),
    ("stampDuty", "Stamp duty"),
    ("gstIgst", "IGST"),
    ("gstCgst", "CGST"),
    ("gstSgst", "SGST"),
    ("gstUtgst", "UTGST"),
    ("exchangeTxn", "Exchange transaction charges"),
    ("sebi", "SEBI fees"),
    ("ipft", "IPFT"),
    ("clearing", "Clearing charges"),
    ("demat", "Demat / DP charges"),
    ("other", "Other"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::{classify, Candidate, Config};
    use crate::models::{TradeCharge, TradeLine};

    fn line(id: i64, symbol: &str, isin: &str, action: &str) -> TradeLine {
        TradeLine {
            id,
            isin: Some(isin.into()),
            symbol: symbol.into(),
            security_name: None,
            action: action.into(),
            corporate_action: None,
            quantity: 1,
            rate: 10_000,
            amount: 100,
            exchange: None,
            order_no: None,
            trade_ref: None,
            stock_item_guid: None,
            stock_item: symbol.into(),
            dedupe_key: String::new(),
        }
    }

    fn group(trades: Vec<TradeLine>) -> TradeGroupRow {
        let json = serde_json::json!({
            "id": 1, "importId": 1, "broker": "nj", "investor": "Navin Hasmukhlal Desai", "demat": "1208160000123456",
            "tradeDate": "2024-10-16", "contractNo": null, "sourceKind": "contractNote",
            "company": null, "brokerLedgerGuid": null, "brokerLedgerName": null,
            "sharesLedgerGuid": null, "sharesLedgerName": null, "etfLedgerGuid": null,
            "etfLedgerName": null, "capitalLedgerGuid": null, "capitalLedgerName": null,
            "parentStockItem": null, "demergerCostBps": null, "splitRatioFrom": null,
            "splitRatioTo": null, "rightIssueRate": null, "suspenseLedgerGuid": null,
            "suspenseLedgerName": null, "stcgLedgerGuid": null, "stcgLedgerName": null,
            "ltcgLedgerGuid": null, "ltcgLedgerName": null, "godown": null,
            "netObligation": null, "narration": null, "tallyVoucherId": null,
            "deleted": false, "deletedComment": null, "fileName": "a.pdf",
            "importedAt": "2024-10-17T10:00:00", "trades": [], "charges": []
        });
        let mut g: TradeGroupRow = serde_json::from_value(json).unwrap();
        g.trades = trades;
        g.charges = vec![TradeCharge {
            id: 9,
            kind: "stt".into(),
            name: "Securities Transaction Tax".into(),
            amount: 100,
            ledger_guid: None,
            ledger_name: None,
            deductible: false,
            split_method: "proportional".into(),
            split_custom: None,
        }];
        g
    }

    fn slot<'a>(s: &'a [SlotSpec], name: &str) -> &'a SlotSpec {
        s.iter().find(|x| x.slot == name).unwrap_or_else(|| panic!("no slot {name}"))
    }

    fn rslot(state: Option<&str>, current: Option<&str>, required: bool) -> ReviewSlot {
        ReviewSlot {
            slot: "x".into(),
            field: "x".into(),
            master: "ledger".into(),
            label: "x".into(),
            required,
            current_id: current.map(String::from),
            current_name: current.map(String::from),
            state: state.map(String::from),
            assigned_id: None,
            assigned_name: None,
            confidence: 0.0,
            suggestions: vec![],
            reason: None,
            roles: vec![],
            hidden: false,
        }
    }

    #[test]
    fn status_counts_review_vs_assign() {
        let g = group(vec![line(1, "SBIN", "INE062A01020", "buy")]);
        let slots = vec![
            rslot(Some("auto"), Some("Shares"), true),
            rslot(Some("conflict"), Some("Old"), true),
            rslot(Some("suggested"), None, true),
            rslot(Some("routine"), Some("STCG"), true),
            rslot(Some("reviewed"), Some("Broker"), true),
        ];
        let st = group_status(&g, &slots, true);
        assert_eq!((st.to_review, st.to_assign), (2, 1));
        assert_eq!(st.status, "toAssign");
        let st = group_status(&g, &slots[..2], true);
        assert_eq!(st.status, "toReview");
        let st = group_status(&g, &slots[3..], true);
        assert_eq!(st.status, "reviewed");
        assert_eq!(group_status(&g, &slots, false).status, "unclassified");

        // Any corporate action but a bonus is parked (CA-pending).
        let mut split = line(1, "X", "INE000A01001", "corporateAction");
        split.corporate_action = Some("SPLIT".into());
        assert!(group_status(&group(vec![split]), &slots[3..], true).ca_pending);
        let mut bonus = line(1, "X", "INE000A01001", "corporateAction");
        bonus.corporate_action = Some("BONUS".into());
        assert!(!group_status(&group(vec![bonus]), &slots[3..], true).ca_pending);
        let mut merger = line(1, "X", "INE000A01001", "corporateAction");
        merger.corporate_action = Some("MERGER".into());
        assert!(group_status(&group(vec![merger]), &slots[3..], true).ca_pending);
    }

    #[test]
    fn narration_summarises_the_trades() {
        let mut g = group(vec![
            line(1, "SBIN", "INE062A01020", "buy"),
            line(2, "SBIN", "INE062A01020", "buy"),
            line(3, "ITC", "INE154A01025", "sell"),
        ]);
        g.contract_no = Some("CN-77".into());
        assert_eq!(default_narration(&g), "Contract No.CN-77: Buy 2 SBIN, Sell 1 ITC");
        g.contract_no = None;
        assert_eq!(default_narration(&g), "Trades of 16-10-2024: Buy 2 SBIN, Sell 1 ITC");
    }

    #[test]
    fn slot_set_follows_group_kind() {
        let buy = slots(&group(vec![line(1, "SBIN", "INE062A01020", "buy")]));
        let names: Vec<&str> = buy.iter().map(|s| s.slot.as_str()).collect();
        assert_eq!(
            names,
            vec!["company", "brokerLedger", "sharesLedger", "chargeLedger:9", "godown", "stockItem:1"]
        );

        let sell = slots(&group(vec![line(1, "GOLDBEES", "INF204KB17I5", "sell")]));
        let names: Vec<&str> = sell.iter().map(|s| s.slot.as_str()).collect();
        for s in ["etfLedger", "capitalLedger", "stcgLedger", "ltcgLedger"] {
            assert!(names.contains(&s), "{names:?}");
        }
        assert!(!names.contains(&"sharesLedger"));

        let mut bonus = line(1, "SBIN", "INE062A01020", "corporateAction");
        bonus.corporate_action = Some("BONUS".into());
        let names: Vec<String> = slots(&group(vec![bonus])).into_iter().map(|s| s.slot).collect();
        assert!(!names.contains(&"brokerLedger".to_string()));
        assert!(names.contains(&"capitalLedger".to_string()));
    }

    #[test]
    fn buyback_groups_need_a_dividend_ledger() {
        let mut l = line(1, "INFY", "INE009A01021", "sell");
        l.corporate_action = Some("BUYBACK".into());
        let mut g = group(vec![l]);
        g.charges.clear();
        assert_eq!(group_kind(&g), "buyback");
        let s = slots(&g);
        assert_eq!(slot(&s, "dividendLedger").field, "dividendLedger");
        assert!(slot(&s, "brokerLedger").label.contains("received"));
        // No charges → the capitalise-deductible ledger isn't required.
        assert!(!slot(&s, "capitalLedger").required);
        assert!(is_routine_field("dividendLedger"));
    }

    #[test]
    fn company_slot_picks_the_fy_and_the_exact_entity() {
        let s = slots(&group(vec![line(1, "SBIN", "INE062A01020", "buy")]));
        let companies: Vec<Candidate> = [
            "Navin Hasmukhlal Desai 2425",
            "Navin Hasmukhlal Desai 2324",
            "Navin Hasmukhlal Desai - HUF 2425",
            "Anjali Navin Desai 2425",
        ]
        .iter()
        .map(|n| Candidate { id: n.to_string(), name: n.to_string() })
        .collect();
        let d = classify(&slot(&s, "company").query, &companies, &[], &Config::default());
        assert_eq!(d.suggestions[0].name, "Navin Hasmukhlal Desai 2425");
    }

    #[test]
    fn charge_and_stock_slots_name_match() {
        let mut l = line(1, "GOLDETF", "INF769K01JP9", "buy");
        l.security_name = Some("Mirae Asset Gold ETF".into());
        let s = slots(&group(vec![l]));
        let ledgers: Vec<Candidate> = ["Exps - (Trading) STT", "Exps - (Trading) Brokerage", "Shares", "ETF"]
            .iter()
            .map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() })
            .collect();
        let d = classify(&slot(&s, "chargeLedger:9").query, &ledgers, &[], &Config::default());
        assert_eq!(d.assigned.unwrap().name, "Exps - (Trading) STT");
        let d = classify(&slot(&s, "etfLedger").query, &ledgers, &[], &Config::default());
        assert_eq!(d.assigned.unwrap().name, "ETF");

        let items: Vec<Candidate> = ["Gold ETF", "ITC Ltd.", "Gold Bars (999) - 005 Gms"]
            .iter()
            .map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() })
            .collect();
        let d = classify(&slot(&s, "stockItem:1").query, &items, &[], &Config::default());
        assert_eq!(d.assigned.unwrap().name, "Gold ETF");
    }

    #[test]
    fn slot_roles_by_field_and_line_kind() {
        let g = group(vec![line(1, "SBIN", "INE062A01020", "buy"), line(2, "NIFTYBEES", "INF204KB14I2", "buy")]);
        let s = slots(&g);
        assert_eq!(slot(&s, "brokerLedger").roles, vec!["broker"]);
        assert_eq!(slot(&s, "chargeLedger:9").roles, vec!["tradeExpense"]);
        assert_eq!(slot(&s, "stockItem:1").roles, vec!["shares"]);
        assert_eq!(slot(&s, "stockItem:2").roles, vec!["etf"]);
        assert!(slot(&s, "godown").roles.is_empty());
    }
}
