//! Tauri command handlers — the only IPC surface.
//!
//! Keep these thin: validate arguments, fetch state, delegate to the domain
//! modules, map to `crate::error::Error`. Business logic does not live here.

pub mod auth;
pub mod bank_classify;
pub mod corporate_actions;
pub mod expense;
pub mod group_roles;
pub mod import;
pub mod intercompany;
pub mod ipo;
pub mod offmarket;
pub mod passbook;
pub mod reports;
pub mod sources;
pub mod splitwise;
pub mod mobile;
pub mod stock_items;
pub mod tally;
pub mod telemetry;
pub mod trade_classify;
pub mod trade_vouchers;
pub mod trades;
pub mod transactions;
pub mod vouchers;
