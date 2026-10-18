//! Off-market trades and gifts (Corporate Actions → Off-market & gifts):
//! entered by hand, written as trade groups by `db::offmarket`, pushed from
//! Push Trades to Tally — an off-market trade like a contract note (charges,
//! FIFO, capital gains), a gift against the gift ledger the user chose.

use tauri::State;

use crate::db;
use crate::error::{Error, Result};
use crate::models::{CreateGiftArgs, CreateOffMarketArgs, OffMarketRow, OffMarketSuggestions};
use crate::state::AppState;

fn with_db<T>(state: &AppState, f: impl FnOnce(&mut rusqlite::Connection) -> Result<T>) -> Result<T> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard.as_mut().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

/// Every booked (not deleted) off-market trade and gift, newest first.
#[tauri::command]
pub async fn list_offmarket_entries(state: State<'_, AppState>) -> Result<Vec<OffMarketRow>> {
    with_db(&state, |conn| db::offmarket::entries(conn))
}

/// The form's ledger suggestions for a company.
#[tauri::command]
pub async fn offmarket_suggestions(state: State<'_, AppState>, company: String) -> Result<OffMarketSuggestions> {
    with_db(&state, |conn| db::offmarket::suggestions(conn, &company))
}

/// Book an off-market trade; returns its trade group id.
#[tauri::command]
pub async fn create_offmarket_trade(state: State<'_, AppState>, args: CreateOffMarketArgs) -> Result<i64> {
    let today = chrono::Local::now().date_naive();
    with_db(&state, |conn| db::offmarket::create_trade(conn, &args, today))
}

/// Book a gift given or received; returns its trade group id.
#[tauri::command]
pub async fn create_gift(state: State<'_, AppState>, args: CreateGiftArgs) -> Result<i64> {
    let today = chrono::Local::now().date_naive();
    with_db(&state, |conn| db::offmarket::create_gift(conn, &args, today))
}
