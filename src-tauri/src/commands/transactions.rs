//! Ledger-entry grid commands: list, edit the open side / narration,
//! soft-delete, and contra merge/unmerge. The bank side of an entry is
//! locked; merged contras lock both sides (narration stays editable).

use tauri::State;

use crate::db::store;
use crate::error::{Error, Result};
use crate::models::{
    ContraSuggestion, EntryDetail, EntryFilterContext, EntryPage, EntryQuery, EntryRef,
    LedgerEntryRow, NarrationSegment,
};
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

#[tauri::command]
pub async fn list_entries(
    state: State<'_, AppState>,
    statement_id: i64,
    include_deleted: bool,
) -> Result<Vec<LedgerEntryRow>> {
    with_db(&state, |conn| store::list_entries(conn, statement_id, include_deleted))
}

/// Fetch a single entry by id (e.g. to drill into a duplicate's original).
#[tauri::command]
pub async fn get_entry(state: State<'_, AppState>, entry_id: i64) -> Result<Option<LedgerEntryRow>> {
    with_db(&state, |conn| store::get_entry(conn, entry_id))
}

/// Day Book: query a page of entries across all statements with a flat filter.
#[tauri::command]
pub async fn query_entries(state: State<'_, AppState>, query: EntryQuery) -> Result<EntryPage> {
    with_db(&state, |conn| store::query_entries(conn, &query))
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

/// Assign the open (counterpart) ledger of an entry. Refused on a locked side.
#[tauri::command]
pub async fn set_entry_counterpart(
    state: State<'_, AppState>,
    entry_id: i64,
    ledger_guid: String,
    ledger_name: String,
) -> Result<()> {
    with_db(&state, |conn| store::set_counterpart(conn, entry_id, &ledger_guid, &ledger_name))
}

/// Narration is editable even on locked/merged entries.
#[tauri::command]
pub async fn set_entry_narration(
    state: State<'_, AppState>,
    entry_id: i64,
    narration: String,
) -> Result<()> {
    with_db(&state, |conn| store::set_narration(conn, entry_id, &narration))
}

/// Soft-delete an entry (a comment is mandatory).
#[tauri::command]
pub async fn delete_entry(
    state: State<'_, AppState>,
    entry_id: i64,
    comment: String,
) -> Result<()> {
    with_db(&state, |conn| store::soft_delete(conn, entry_id, &comment))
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

/// Suggest the matching contra counterpart for an entry, if any (same date
/// and amount in another of our accounts, opposite side).
#[tauri::command]
pub async fn suggest_contra_partner(
    state: State<'_, AppState>,
    entry_id: i64,
) -> Result<Option<ContraSuggestion>> {
    with_db(&state, |conn| store::find_contra_partner_for_entry(conn, entry_id))
}

/// Merge two entries as a confirmed contra (comment mandatory).
#[tauri::command]
pub async fn merge_contra(
    state: State<'_, AppState>,
    survivor_id: i64,
    other_id: i64,
    comment: String,
) -> Result<()> {
    with_db(&state, |conn| store::merge_contra(conn, survivor_id, other_id, &comment))
}

#[tauri::command]
pub async fn unmerge_contra(state: State<'_, AppState>, survivor_id: i64) -> Result<()> {
    with_db(&state, |conn| store::unmerge_contra(conn, survivor_id))
}

/// Confirm a fund transfer between two entries: both remain (different
/// companies) but are cross-referenced and locked from re-tagging.
#[tauri::command]
pub async fn link_fund_transfer(
    state: State<'_, AppState>,
    entry_id: i64,
    partner_id: i64,
) -> Result<()> {
    with_db(&state, |conn| store::link_fund_transfer(conn, entry_id, partner_id))
}

/// Reverse a fund-transfer link (its "unmerge").
#[tauri::command]
pub async fn unlink_fund_transfer(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::unlink_fund_transfer(conn, entry_id))
}

/// Clear a contra/fund-transfer/cross-posting tag — the entry becomes a normal
/// transaction (a merge/link is undone, a mirror dropped), but any auto-detection
/// stays in metadata and is still shown in the Day Book. This is the "convert to
/// regular" action.
#[tauri::command]
pub async fn clear_transfer_tag(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::clear_transfer_tag(conn, entry_id))
}

/// Confirm a pending cash withdrawal/deposit: shift it from potential contra to
/// a cash contra. The cash ledger is then chosen inline (auto-selected when the
/// company has a single Cash-in-Hand ledger; the cash side never locks).
#[tauri::command]
pub async fn confirm_cash_contra(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::confirm_cash_contra(conn, entry_id))
}

/// Candidate opposite entries for a manual contra/transfer conversion (same
/// date + amount + opposite direction; contra ⇒ same company, transfer ⇒ other).
#[tauri::command]
pub async fn transfer_candidates(
    state: State<'_, AppState>,
    entry_id: i64,
    kind: String,
) -> Result<Vec<EntryRef>> {
    with_db(&state, |conn| store::transfer_candidates(conn, entry_id, &kind))
}

/// Manually convert a normal entry to a cash contra (an undetected cash
/// withdrawal/deposit; no opposite statement entry, no potential stage). The
/// cash ledger is then chosen inline.
#[tauri::command]
pub async fn convert_to_cash_contra(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::convert_to_cash_contra(conn, entry_id))
}

/// Convert a normal entry to a contra against the chosen same-company opposite.
#[tauri::command]
pub async fn convert_to_contra(
    state: State<'_, AppState>,
    entry_id: i64,
    partner_id: i64,
    comment: String,
) -> Result<()> {
    with_db(&state, |conn| store::convert_to_contra(conn, entry_id, partner_id, &comment))
}

/// Convert a normal entry to a fund transfer against the chosen other-company
/// opposite, setting both open sides from the linked family-loan/add-on pair.
#[tauri::command]
pub async fn convert_to_transfer(
    state: State<'_, AppState>,
    entry_id: i64,
    partner_id: i64,
    link_id: i64,
) -> Result<()> {
    with_db(&state, |conn| store::convert_to_transfer(conn, entry_id, partner_id, link_id))
}

/// Convert a normal entry to a cross-posting: book it under another company via
/// a linked pair, auto-creating the mirror entry there with the chosen external
/// head.
#[tauri::command]
pub async fn convert_to_cross_posting(
    state: State<'_, AppState>,
    entry_id: i64,
    link_id: i64,
    external_ledger_guid: String,
    external_ledger_name: String,
) -> Result<()> {
    with_db(&state, |conn| {
        store::convert_to_cross_posting(
            conn,
            entry_id,
            link_id,
            &external_ledger_guid,
            &external_ledger_name,
        )
    })
}

/// Re-resolve a linked transfer/cross-posting's family-loan/add-on pair from a
/// new intercompany link (propagates to the partner entry).
#[tauri::command]
pub async fn set_transfer_pair(
    state: State<'_, AppState>,
    entry_id: i64,
    link_id: i64,
) -> Result<()> {
    with_db(&state, |conn| store::set_transfer_pair(conn, entry_id, link_id))
}

/// Bulk: soft-delete many entries with one shared comment.
#[tauri::command]
pub async fn bulk_delete_entries(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    comment: String,
) -> Result<usize> {
    with_db(&state, |conn| store::bulk_soft_delete(conn, &entry_ids, &comment))
}

/// Restore a single soft-deleted entry.
#[tauri::command]
pub async fn restore_entry(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::restore_entry(conn, entry_id))
}

/// Bulk: restore many soft-deleted entries (non-restorable ones are skipped).
#[tauri::command]
pub async fn bulk_restore(state: State<'_, AppState>, entry_ids: Vec<i64>) -> Result<usize> {
    with_db(&state, |conn| store::bulk_restore(conn, &entry_ids))
}

/// Bulk: classify many entries to one external ledger (editable rows only).
#[tauri::command]
pub async fn bulk_set_counterpart(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    ledger_guid: String,
    ledger_name: String,
) -> Result<usize> {
    with_db(&state, |conn| store::bulk_set_counterpart(conn, &entry_ids, &ledger_guid, &ledger_name))
}

/// Bulk: apply one narration to many entries.
#[tauri::command]
pub async fn bulk_set_narration(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    narration: String,
) -> Result<usize> {
    with_db(&state, |conn| store::bulk_set_narration(conn, &entry_ids, &narration))
}

/// Bulk: revert many entries to normal transactions.
#[tauri::command]
pub async fn bulk_convert_regular(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
) -> Result<usize> {
    with_db(&state, |conn| store::bulk_convert_regular(conn, &entry_ids))
}

/// Bulk: cross-post many entries to one company / linked pair / external head.
#[tauri::command]
pub async fn bulk_cross_post(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    link_id: i64,
    external_ledger_guid: String,
    external_ledger_name: String,
) -> Result<usize> {
    with_db(&state, |conn| {
        store::bulk_cross_post(conn, &entry_ids, link_id, &external_ledger_guid, &external_ledger_name)
    })
}

/// The full original statement/expense detail behind one entry (for the
/// expanded row). Heavy fields are fetched here, not on every grid row.
#[tauri::command]
pub async fn entry_detail(state: State<'_, AppState>, entry_id: i64) -> Result<Option<EntryDetail>> {
    with_db(&state, |conn| store::entry_detail(conn, entry_id))
}

/// Clear an entry's open (counterpart) ledger back to blank/incomplete.
#[tauri::command]
pub async fn clear_entry_counterpart(state: State<'_, AppState>, entry_id: i64) -> Result<()> {
    with_db(&state, |conn| store::clear_counterpart(conn, entry_id))
}

/// All entry ids matching a query (for "select all matching" bulk actions).
#[tauri::command]
pub async fn query_entry_ids(state: State<'_, AppState>, query: EntryQuery) -> Result<Vec<i64>> {
    with_db(&state, |conn| store::query_entry_ids(conn, &query))
}

/// Field names available for @mention narration templates (statement headers,
/// expense column keys, built-ins).
#[tauri::command]
pub async fn narration_field_options(state: State<'_, AppState>) -> Result<Vec<String>> {
    with_db(&state, |conn| store::narration_field_options(conn))
}

/// Bulk: apply an @mention narration template (per-row field substitution).
#[tauri::command]
pub async fn bulk_apply_narration_template(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    segments: Vec<NarrationSegment>,
) -> Result<usize> {
    with_db(&state, |conn| store::bulk_apply_narration_template(conn, &entry_ids, &segments))
}
