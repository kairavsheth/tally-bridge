//! Shared test fixtures (compiled for `cargo test` only). A module's tests
//! override the fields they care about with struct-update syntax, so adding a
//! field to a model touches only these builders.

use chrono::NaiveDate;

use crate::models::{TradeGroupRow, TradeLine};

/// A blank contract-note trade group: broker `nj`, nothing assigned, not
/// pushed, no trades or charges.
pub fn trade_group(id: i64, date: &str) -> TradeGroupRow {
    TradeGroupRow {
        id,
        import_id: 1,
        broker: "nj".into(),
        investor: "X".into(),
        demat: None,
        trade_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
        contract_no: None,
        source_kind: "contractNote".into(),
        company: None,
        broker_ledger_guid: None,
        broker_ledger_name: None,
        shares_ledger_guid: None,
        shares_ledger_name: None,
        etf_ledger_guid: None,
        etf_ledger_name: None,
        capital_ledger_guid: None,
        capital_ledger_name: None,
        parent_stock_item_guid: None,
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
        godown: None,
        net_obligation: None,
        narration: None,
        tally_voucher_id: None,
        push_override_comment: None,
        deleted: false,
        deleted_comment: None,
        file_name: "f".into(),
        imported_at: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap(),
        trades: Vec::new(),
        charges: Vec::new(),
    }
}

/// A trade line of `qty` @ `rate` (1e-4 rupees); the amount is the value in
/// paise. The stock item label is the symbol, unassigned (no GUID).
pub fn trade_line(id: i64, symbol: &str, action: &str, qty: i64, rate: i64) -> TradeLine {
    TradeLine {
        id,
        isin: None,
        symbol: symbol.into(),
        security_name: None,
        action: action.into(),
        corporate_action: None,
        quantity: qty,
        rate,
        amount: (qty * rate + 50) / 100,
        exchange: None,
        order_no: None,
        trade_ref: None,
        stock_item_guid: None,
        stock_item: symbol.into(),
        dedupe_key: String::new(),
    }
}
