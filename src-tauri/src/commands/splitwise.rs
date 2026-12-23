//! Bank › Splitwise import: a Splitwise CSV export is read (`read_splitwise`),
//! looked at from one member's side (`analyse_splitwise`, re-run as the user
//! picks the member, a start date or types a share), and your shares are
//! previewed as a statement against the Splitwise ledger
//! (`preview_splitwise` → the statement import's own preview); the screen then
//! saves through `confirm_import`. The booking is explained in
//! `ingest::splitwise`.

use chrono::NaiveDate;
use tauri::State;

use crate::commands::import::{preview_parsed, PreviewSource};
use crate::csv_import;
use crate::error::{Error, Result};
use crate::ingest::splitwise;
use crate::models::{ImportPreview, SplitwiseAnalysis, SplitwiseFileInfo, SplitwiseShareOverride};
use crate::state::AppState;

fn load(path: &str) -> Result<splitwise::SplitwiseFile> {
    let bytes = std::fs::read(path)?;
    let text = csv_import::read_text(std::path::Path::new(path), &bytes)?;
    splitwise::parse(&text)
}

fn member_index(file: &splitwise::SplitwiseFile, member: &str) -> Result<usize> {
    file.members
        .iter()
        .position(|m| m == member)
        .ok_or_else(|| Error::InvalidInput(format!("\"{member}\" is not a member in this file")))
}

/// Read a Splitwise export: its members and span.
#[tauri::command]
pub async fn read_splitwise(path: String) -> Result<SplitwiseFileInfo> {
    let file = load(&path)?;
    let mut currencies: Vec<String> = file.rows.iter().map(|r| r.currency.clone()).collect();
    currencies.sort();
    currencies.dedup();
    Ok(SplitwiseFileInfo {
        file_name: std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
        members: file.members.clone(),
        row_count: file.rows.len(),
        date_from: file.rows.iter().map(|r| r.date).min(),
        date_to: file.rows.iter().map(|r| r.date).max(),
        currencies,
    })
}

/// The member whose name matches the company's (a person is their company).
#[tauri::command]
pub async fn guess_splitwise_member(members: Vec<String>, company_name: String) -> Result<Option<String>> {
    Ok(splitwise::guess_member(&members, &company_name).map(|i| members[i].clone()))
}

/// Every row from `member`'s side: share, whether it is booked, and why not.
#[tauri::command]
pub async fn analyse_splitwise(
    path: String,
    member: String,
    start_date: Option<NaiveDate>,
    overrides: Vec<SplitwiseShareOverride>,
) -> Result<SplitwiseAnalysis> {
    let file = load(&path)?;
    let me = member_index(&file, &member)?;
    splitwise::analyse(&file, me, start_date, &overrides)
}

/// Preview your shares as a statement of the Splitwise ledger — the same
/// duplicate check (a newer export repeats every old row) and save as a
/// statement file. Nothing is persisted.
#[tauri::command]
pub async fn preview_splitwise(
    state: State<'_, AppState>,
    path: String,
    company: String,
    ledger_guid: String,
    member: String,
    start_date: Option<NaiveDate>,
    overrides: Vec<SplitwiseShareOverride>,
) -> Result<ImportPreview> {
    if company.trim().is_empty() || ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput("choose the company and its Splitwise ledger first".into()));
    }
    let file = load(&path)?;
    let me = member_index(&file, &member)?;
    let analysis = splitwise::analyse(&file, me, start_date, &overrides)?;
    if analysis.needs_share > 0 {
        return Err(Error::InvalidInput(format!(
            "type your share on the {} row{} marked \"Type your share\" (0 if it isn't yours)",
            analysis.needs_share,
            if analysis.needs_share == 1 { "" } else { "s" }
        )));
    }
    let parsed = splitwise::build(&analysis)?;
    let file_hash = splitwise::file_hash(&ledger_guid, &parsed, &analysis.member);
    let file_name = splitwise::file_name(&path, parsed.period_from, parsed.period_to);
    preview_parsed(&state, parsed, file_hash, file_name, company, ledger_guid, PreviewSource::Splitwise).await
}
