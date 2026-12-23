//! Ledger-entry grid commands: list, edit the open side / narration,
//! soft-delete, and contra merge/unmerge. The bank side of an entry is
//! locked; merged contras lock both sides (narration stays editable).

use tauri::State;

use crate::db::store;
use crate::error::{Error, Result};
use crate::models::{EntryDetail, EntryFilterContext, LedgerEntryRow};
use crate::state::AppState;

fn with_db<T>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&mut rusqlite::Connection) -> Result<T>,
) -> Result<T> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked".into()))?;
    f(conn)
}

/// Fetch a single entry by id (e.g. to drill into a duplicate's original).
#[tauri::command]
pub async fn get_entry(state: State<'_, AppState>, entry_id: i64) -> Result<Option<LedgerEntryRow>> {
    with_db(&state, |conn| store::get_entry(conn, entry_id))
}

/// The live data context (companies, ledgers, keys, values) for the query bar.
#[tauri::command]
pub async fn entry_filter_context(state: State<'_, AppState>) -> Result<EntryFilterContext> {
    with_db(&state, |conn| store::entry_filter_context(conn))
}

/// Read a UI setting (used for saved/recent Day Book queries).
#[tauri::command]
pub async fn get_setting(state: State<'_, AppState>, key: String) -> Result<Option<String>> {
    with_db(&state, |conn| store::get_setting(conn, &key))
}

/// Write a UI setting.
#[tauri::command]
pub async fn set_setting(state: State<'_, AppState>, key: String, value: String) -> Result<()> {
    with_db(&state, |conn| store::set_setting(conn, &key, &value))
}

/// Soft-delete an entry (a comment is mandatory).
#[tauri::command]
pub async fn delete_entry(
    state: State<'_, AppState>,
    entry_id: i64,
    comment: String,
) -> Result<()> {
    // Deleting from the Daybook is undoable (Ctrl+Z, `db::undo`).
    with_db(&state, |conn| crate::db::undo::record(conn, "Delete entry", |c| store::soft_delete(c, entry_id, &comment)))
}

/// Void an imported statement (wrong account / wrong file): soft-deletes all
/// its entries with the reason and releases the file for re-import. Returns
/// how many entries were voided.
#[tauri::command]
pub async fn void_statement(
    state: State<'_, AppState>,
    statement_id: i64,
    comment: String,
) -> Result<usize> {
    with_db(&state, |conn| store::void_statement(conn, statement_id, &comment))
}

/// Every imported statement, for Bank › Statements.
#[tauri::command]
pub async fn list_statements(state: State<'_, AppState>) -> Result<Vec<crate::models::StatementSummary>> {
    with_db(&state, |conn| store::list_statements(conn))
}

/// Confirm a gap between a bank account's statements had no transactions:
/// it then counts as covered (Bank › Statements).
#[tauri::command]
pub async fn confirm_statement_gap(
    state: State<'_, AppState>,
    bank_ledger_guid: String,
    after: chrono::NaiveDate,
    before: chrono::NaiveDate,
    comment: String,
) -> Result<i64> {
    with_db(&state, |conn| store::confirm_statement_gap(conn, &bank_ledger_guid, after, before, &comment))
}

/// Undo a gap confirmation.
#[tauri::command]
pub async fn unconfirm_statement_gap(state: State<'_, AppState>, id: i64) -> Result<()> {
    with_db(&state, |conn| store::unconfirm_statement_gap(conn, id))
}

/// Restore a single soft-deleted entry.
#[tauri::command]
pub async fn restore_entry(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| crate::db::undo::record(conn, "Restore entry", |c| store::restore_entry(c, entry_id)))
}

/// The full original statement/expense detail behind one entry (for the
/// expanded row). Heavy fields are fetched here, not on every grid row.
#[tauri::command]
pub async fn entry_detail(state: State<'_, AppState>, entry_id: i64) -> Result<Option<EntryDetail>> {
    with_db(&state, |conn| store::entry_detail(conn, entry_id))
}

/// Field names available for @mention narration templates (statement headers,
/// expense column keys, built-ins).
#[tauri::command]
pub async fn narration_field_options(state: State<'_, AppState>) -> Result<Vec<String>> {
    with_db(&state, |conn| store::narration_field_options(conn))
}
