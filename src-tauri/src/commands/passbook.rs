//! Bank › Passbook entry: rows typed by hand from a physical passbook are
//! previewed and saved exactly like a statement file — `preview_passbook`
//! builds the statement (`ingest::passbook`) and runs the statement import's
//! own preview; the screen then saves through `confirm_import`.

use chrono::NaiveDate;
use tauri::State;

use crate::commands::import::{opening_anchor, preview_parsed, PreviewSource};
use crate::error::{Error, Result};
use crate::ingest;
use crate::models::{ImportPreview, PassbookOpening, PassbookRow};
use crate::state::AppState;
use crate::db;

/// The balance the app expects a passbook entry starting on `first_date` to
/// open at: Tally's balance as of the day before + our unpushed entries before
/// it — the statement import's own anchor (current balance + every pending
/// entry, with a warning, when Tally can't answer).
#[tauri::command]
pub async fn passbook_opening(
    state: State<'_, AppState>,
    company: String,
    bank_ledger_guid: String,
    first_date: Option<NaiveDate>,
) -> Result<PassbookOpening> {
    if company.trim().is_empty() || bank_ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput("select a company and a bank ledger first".into()));
    }
    let anchor = opening_anchor(&state, &company, &bank_ledger_guid, first_date).await;
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let ledger = db::cache::ledger_by_guid(conn, &bank_ledger_guid)?
        .ok_or_else(|| Error::InvalidInput("selected ledger is not in the cache; refresh ledgers".into()))?;
    let (expected_opening, _) = anchor.expected(conn, &bank_ledger_guid, ledger.closing_balance, 0)?;
    Ok(PassbookOpening { expected_opening, warning: anchor.warning })
}

/// Preview typed passbook rows as a statement: the same duplicate, contra /
/// fund-transfer / cash detection and balance reconciliation as a statement
/// file. Nothing is persisted (the screen saves with `confirm_import`).
#[tauri::command]
pub async fn preview_passbook(
    state: State<'_, AppState>,
    company: String,
    bank_ledger_guid: String,
    label: Option<String>,
    opening: Option<i64>,
    rows: Vec<PassbookRow>,
) -> Result<ImportPreview> {
    if company.trim().is_empty() || bank_ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput("select a company and a bank ledger first".into()));
    }
    let parsed = ingest::passbook::build(opening, &rows)?;
    let file_hash = ingest::passbook::file_hash(&bank_ledger_guid, &parsed);
    let file_name = ingest::passbook::file_name(label.as_deref(), parsed.period_from, parsed.period_to);
    preview_parsed(&state, parsed, file_hash, file_name, company, bank_ledger_guid, PreviewSource::Passbook).await
}
