//! Trade import commands: parse broker **contract notes** into trade groups,
//! reconcile them (with the Claude Code fallback for files that don't),
//! detect duplicates, persist, and serve the review screen. Parsing lives in
//! `crate::trades`; persistence in `db::trades` — this layer only wires them
//! to DB/settings context.
//!
//! The preview takes no input: the parsed files stay server-side
//! (`AppState::pending_trade_files`) and confirming imports exactly those —
//! the frontend only names which files to import and, for a duplicate, the
//! overwrite reason.

use std::collections::HashSet;
use std::path::Path;

use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};

use crate::db::trades::{group_keys, norm_contract_no, NewTradeFile};
use crate::error::{Error, Result};
use crate::models::{
    ConfirmTradeImportArgs, TradeDuplicate, TradeGroupRow, TradeImportFile, TradeImportGroup,
    TradeImportPreview, TradeImportProgress, TradeImportSaveResult,
};
use crate::state::{AppState, PendingTradeFile};
use crate::trades::{self, ai_fix, ParsedTradeFile, ParsedTradeGroup};
use crate::db;

/// Event carrying `TradeImportProgress` while files are parsed.
const PROGRESS_EVENT: &str = "trade-import-progress";

/// Settings › Contract-note import: the resolved command line of a tool as
/// typed (not yet saved), and with `run` a `--version` test of it. Needs no
/// unlocked database — it reads nothing.
#[tauri::command]
pub async fn check_trade_tool(
    tool: trades::tool_check::TradeTool,
    command: String,
    args: Option<String>,
    run: bool,
) -> Result<trades::tool_check::TradeToolCheck> {
    tokio::task::spawn_blocking(move || trades::tool_check::check(tool, &command, args.as_deref().unwrap_or(""), run))
        .await
        .map_err(|e| Error::InvalidInput(format!("tool check failed: {e}")))
}

/// External tool commands, read from Settings.
struct Tools {
    converter_command: String,
    converter_args: String,
    ai_command: String,
}

fn read_tools(state: &AppState) -> Result<Tools> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
    let (converter_command, converter_args) =
        match db::store::get_setting(conn, trades::convert::CONVERTER_COMMAND_KEY)? {
            // Explicitly configured (an empty string means the user cleared it
            // to disable PDF conversion — respect that).
            Some(command) => {
                let args = db::store::get_setting(conn, trades::convert::CONVERTER_ARGS_KEY)?
                    .unwrap_or_default();
                (command, args)
            }
            // Never configured: the old single-field setting ("docling
            // {input}"), else the docling default.
            None => match db::store::get_setting(conn, "trades.pdfConverter")? {
                Some(old) if !old.trim().is_empty() => {
                    let mut it = old.trim().splitn(2, char::is_whitespace);
                    let cmd = it.next().unwrap_or_default().to_string();
                    let args = it.next().unwrap_or_default().trim().to_string();
                    (cmd, args)
                }
                _ => (
                    trades::convert::DEFAULT_CONVERTER_COMMAND.to_string(),
                    trades::convert::DEFAULT_CONVERTER_ARGS.to_string(),
                ),
            },
        };
    let ai_command = db::store::get_setting(conn, ai_fix::AI_COMMAND_KEY)?
        .unwrap_or_else(|| ai_fix::DEFAULT_AI_COMMAND.to_string());
    Ok(Tools { converter_command, converter_args, ai_command })
}

/// One file after parsing + reconciliation (before duplicate detection).
struct Prepared {
    preview: TradeImportFile,
    parsed: Option<ParsedTradeFile>,
    bytes: Vec<u8>,
}

/// Parse the selected contract notes, reconcile them, send any that fail to
/// the Claude Code fallback, and flag duplicates. Nothing is persisted and
/// nothing is assigned (company, ledgers, … are Classify Trades' job).
///
/// Every file comes back — one that can't be imported carries an `error`
/// (unreadable, not a contract note, or still unreconciled) and must be
/// removed from the selection before importing. Progress is emitted as
/// `trade-import-progress` events.
#[tauri::command]
pub async fn import_trade_files(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
    sources_ids: Option<Vec<String>>,
) -> Result<TradeImportPreview> {
    let sources_ids = sources_ids.unwrap_or_default();
    if paths.is_empty() && sources_ids.is_empty() {
        return Err(Error::InvalidInput("select at least one contract note".into()));
    }
    let tools = read_tools(&state)?;

    // The mailed contract notes' bytes, read under a short lock.
    let mut inputs: Vec<(String, std::io::Result<Vec<u8>>, Option<String>)> = paths
        .iter()
        .map(|p| (file_name_of(p), std::fs::read(p), None))
        .collect();
    if !sources_ids.is_empty() {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
        for id in &sources_ids {
            let (name, bytes) = crate::sources::queued_contract(conn, id)?;
            inputs.push((name, Ok(bytes), Some(id.clone())));
        }
    }

    // Phase 1 — read, parse, reconcile, AI-fix: no lock held (external
    // processes run here).
    let total = inputs.len();
    let mut prepared = Vec::with_capacity(total);
    for (i, (file_name, bytes, sources_id)) in inputs.into_iter().enumerate() {
        let progress = |stage: &str| {
            let _ = app.emit(
                PROGRESS_EVENT,
                TradeImportProgress { current: i + 1, total, file_name: file_name.clone(), stage: stage.into() },
            );
        };
        let mut p = prepare_file(&file_name, bytes, &tools, &progress).await;
        p.preview.sources_doc_id = sources_id;
        prepared.push(p);
    }

    // Phase 2 — duplicates (DB + within this selection), under the lock.
    let _ = app.emit(
        PROGRESS_EVENT,
        TradeImportProgress { current: total, total, file_name: String::new(), stage: "checking".into() },
    );
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;

    let mut batch = BatchIdentities::default();
    let mut files = Vec::with_capacity(prepared.len());
    let mut pending = std::collections::HashMap::new();
    for Prepared { mut preview, parsed, bytes } in prepared {
        let importable = preview.error.is_none();
        if let (true, Some(p)) = (importable, parsed.as_ref()) {
            let mut dup = db::trades::find_duplicates(conn, &p.broker, &preview.file_hash, &p.groups)?;
            if let Some(other) = batch.clash(&preview.file_hash, p) {
                dup.get_or_insert_with(TradeDuplicate::default).in_batch = Some(other);
            }
            preview.duplicate = dup;
            batch.add(&preview.file_name, &preview.file_hash, p);
        }
        if let Some(p) = parsed {
            if !preview.file_hash.is_empty() {
                pending.insert(
                    preview.file_hash.clone(),
                    PendingTradeFile {
                        file: NewTradeFile {
                            file_name: preview.file_name.clone(),
                            file_hash: preview.file_hash.clone(),
                            broker: p.broker,
                            groups: p.groups,
                            ai_corrected: preview.ai_corrected,
                            overwrite_reason: None,
                            source: Some((preview.format.clone(), bytes)),
                        },
                        importable,
                    },
                );
            }
        }
        files.push(preview);
    }
    *state.pending_trade_files.lock().unwrap() = pending;
    Ok(TradeImportPreview { files })
}

/// Import trades' queue of mailed contract notes (Sources link).
#[tauri::command]
pub async fn sources_contract_queue(state: State<'_, AppState>) -> Result<Vec<crate::sources::ContractQueueItem>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    crate::sources::contract_queue(conn)
}

fn file_name_of(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.into())
}

/// Read → parse → reconcile → (fallback → re-reconcile) one file (picked by
/// hand, or mailed: only the name's extension is used).
async fn prepare_file(
    file_name: &str,
    read: std::io::Result<Vec<u8>>,
    tools: &Tools,
    progress: &impl Fn(&str),
) -> Prepared {
    let file_name = file_name.to_string();
    let p = Path::new(&file_name);
    let format = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let mut preview = TradeImportFile {
        file_name: file_name.clone(),
        file_hash: String::new(),
        format: format.clone(),
        broker: String::new(),
        groups: Vec::new(),
        error: None,
        issues: Vec::new(),
        ai_corrected: false,
        ai_issues: Vec::new(),
        ai_notes: None,
        ai_error: None,
        duplicate: None,
        sources_doc_id: None,
    };

    progress("reading");
    let bytes = match read {
        Ok(b) => b,
        Err(e) => {
            preview.error = Some(format!("could not read the file: {e}"));
            return Prepared { preview, parsed: None, bytes: Vec::new() };
        }
    };
    preview.file_hash = hex_sha256(&bytes);
    if !trades::CONTRACT_NOTE_EXTENSIONS.contains(&format.as_str()) {
        preview.error = Some(format!(
            "unsupported file type — contract notes are imported from {}",
            trades::CONTRACT_NOTE_EXTENSIONS.join(", ")
        ));
        return Prepared { preview, parsed: None, bytes };
    }

    // Deterministic parse (+ the artifacts the fallback should see).
    let mut extras: Vec<(String, String)> = Vec::new();
    let parsed = if format == "pdf" {
        progress("converting");
        let tag = preview.file_hash.clone();
        let (res, art) =
            trades::parse_pdf(&tools.converter_command, &tools.converter_args, &bytes, &tag).await;
        if let Some(md) = art.markdown {
            extras.push(("docling.md".into(), md));
        }
        if let Some(text) = art.text_layer {
            extras.push(("pdf-text.txt".into(), text));
        }
        res
    } else {
        progress("parsing");
        if format == "xlsx" || format == "xls" {
            if let Some(text) = trades::sheets_as_text(p, &bytes) {
                extras.push(("sheets.tsv".into(), text));
            }
        }
        trades::parse_file(p, &bytes)
    };

    let (mut parsed, issues): (Option<ParsedTradeFile>, Vec<String>) = match parsed {
        Ok(f) => {
            let issues = issue_texts(&f);
            (Some(f), issues)
        }
        Err(e) => (None, vec![format!("the parser could not read it: {e}")]),
    };

    if !issues.is_empty() {
        preview.ai_issues = issues.clone();
        let mut open_issues = issues;
        if tools.ai_command.trim().is_empty() {
            preview.ai_error = Some("the Claude Code fallback is disabled in Settings".into());
        } else {
            progress("aiFix");
            let req = ai_fix::FixRequest {
                file_name: file_name.clone(),
                ext: format.clone(),
                bytes: bytes.clone(),
                extras,
                parsed: parsed.clone(),
                issues: open_issues.clone(),
                tag: preview.file_hash.clone(),
            };
            match ai_fix::fix(&tools.ai_command, req).await {
                Ok(ai_fix::FixOutcome::Corrected(fixed, notes)) => {
                    open_issues = issue_texts(&fixed);
                    preview.ai_notes = notes;
                    if open_issues.is_empty() {
                        preview.ai_corrected = true;
                    }
                    parsed = Some(fixed);
                }
                Ok(ai_fix::FixOutcome::NotContractNote(reason)) => {
                    preview.error = Some(format!("not a broker contract note: {reason}"));
                }
                Err(e) => preview.ai_error = Some(e.to_string()),
            }
        }
        if preview.error.is_none() && !open_issues.is_empty() {
            preview.error = Some(if preview.ai_notes.is_some() {
                "still does not reconcile after Claude Code's correction".into()
            } else {
                "does not reconcile".into()
            });
            preview.issues = open_issues;
        }
    }

    if let Some(f) = parsed.as_mut() {
        preview.broker = f.broker.clone();
        for g in &mut f.groups {
            trades::assign_dedupe_keys(&f.broker, g);
        }
        preview.groups = f.groups.iter().map(summarize).collect();
    }
    Prepared { preview, parsed, bytes }
}

fn issue_texts(f: &ParsedTradeFile) -> Vec<String> {
    trades::reconcile::check(f).into_iter().map(|i| i.message).collect()
}

fn summarize(g: &ParsedTradeGroup) -> TradeImportGroup {
    let value = |side: &str| g.trades.iter().filter(|t| t.action == side).map(|t| t.amount).sum();
    TradeImportGroup {
        investor: g.investor.clone(),
        demat: g.demat.clone(),
        trade_date: g.trade_date,
        contract_no: g.contract_no.clone(),
        trades: g.trades.clone(),
        charge_count: g.charges.len(),
        charges_total: g.charges.iter().map(|c| c.amount).sum(),
        net_obligation: g.net_obligation,
        buy_value: value("buy"),
        sell_value: value("sell"),
    }
}

/// Identities of the files earlier in one selection, so two selected files
/// that duplicate each other are caught before either is saved.
#[derive(Default)]
struct BatchIdentities {
    hashes: Vec<(String, String)>,
    contracts: Vec<(String, String)>,
    keys: Vec<(String, String)>,
}

impl BatchIdentities {
    fn add(&mut self, file_name: &str, hash: &str, p: &ParsedTradeFile) {
        self.hashes.push((hash.into(), file_name.into()));
        for g in &p.groups {
            if let Some(no) = g.contract_no.as_deref().map(norm_contract_no).filter(|n| !n.is_empty()) {
                self.contracts.push((format!("{}|{no}", p.broker), file_name.into()));
            }
            for k in group_keys(&p.broker, g) {
                self.keys.push((k, file_name.into()));
            }
        }
    }

    /// The earlier file of this selection that `p` duplicates, if any.
    fn clash(&self, hash: &str, p: &ParsedTradeFile) -> Option<String> {
        let find = |list: &[(String, String)], id: &str| {
            list.iter().find(|(k, _)| k == id).map(|(_, f)| f.clone())
        };
        if let Some(f) = find(&self.hashes, hash) {
            return Some(f);
        }
        for g in &p.groups {
            if let Some(no) = g.contract_no.as_deref().map(norm_contract_no).filter(|n| !n.is_empty()) {
                if let Some(f) = find(&self.contracts, &format!("{}|{no}", p.broker)) {
                    return Some(f);
                }
            }
            for k in group_keys(&p.broker, g) {
                if let Some(f) = find(&self.keys, &k) {
                    return Some(f);
                }
            }
        }
        None
    }
}

/// Import previewed files (by hash). Everything is re-verified first — each
/// file must be importable, and a duplicate (of earlier imports or of another
/// file in this batch) needs an overwrite reason / is refused — so a bad file
/// fails the whole batch before anything is written. Each file then saves in
/// its own transaction.
#[tauri::command]
pub async fn confirm_trade_import(
    state: State<'_, AppState>,
    args: ConfirmTradeImportArgs,
) -> Result<TradeImportSaveResult> {
    if args.files.is_empty() {
        return Err(Error::InvalidInput("no files to import".into()));
    }
    let mut pending = state.pending_trade_files.lock().unwrap();
    let mut to_save: Vec<NewTradeFile> = Vec::with_capacity(args.files.len());
    let mut seen: HashSet<&str> = HashSet::new();
    for f in &args.files {
        if !seen.insert(f.file_hash.as_str()) {
            continue;
        }
        let entry = pending.get(&f.file_hash).ok_or_else(|| {
            Error::InvalidInput("the import preview has expired — select the files again".into())
        })?;
        if !entry.importable {
            return Err(Error::InvalidInput(format!(
                "{} can't be imported — remove it from the selection",
                entry.file.file_name
            )));
        }
        let mut file = entry.file.clone();
        file.overwrite_reason =
            f.overwrite_reason.as_deref().map(str::trim).filter(|r| !r.is_empty()).map(String::from);
        to_save.push(file);
    }

    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock before saving".into()))?;

    // Pre-flight: duplicates, before anything is written.
    let mut batch = BatchIdentities::default();
    for f in &to_save {
        let parsed = ParsedTradeFile { broker: f.broker.clone(), groups: f.groups.clone(), ..Default::default() };
        if let Some(other) = batch.clash(&f.file_hash, &parsed) {
            return Err(Error::InvalidInput(format!(
                "{} duplicates {other} in this selection — remove one of them",
                f.file_name
            )));
        }
        batch.add(&f.file_name, &f.file_hash, &parsed);
        if let Some(dup) = db::trades::find_duplicates(conn, &f.broker, &f.file_hash, &f.groups)? {
            if dup.pushed {
                return Err(Error::InvalidInput(format!(
                    "{} duplicates trades already pushed to Tally — remove it",
                    f.file_name
                )));
            }
            if f.overwrite_reason.is_none() {
                return Err(Error::InvalidInput(format!(
                    "{} was already imported — remove it, or overwrite with a reason",
                    f.file_name
                )));
            }
        }
    }

    let mut result = TradeImportSaveResult::default();
    for f in &to_save {
        let out = db::trades::save_file(conn, f)?;
        pending.remove(&f.file_hash);
        result.saved_files += 1;
        result.saved_groups += out.saved_groups;
        result.saved_trades += out.saved_trades;
        result.superseded_groups += out.superseded_groups;
        result.import_ids.push(out.import_id);
    }
    Ok(result)
}

/// Stored trade groups (Classify Trades), newest first.
#[tauri::command]
pub async fn list_trade_groups(
    state: State<'_, AppState>,
    include_deleted: bool,
) -> Result<Vec<TradeGroupRow>> {
    let guard = state.db.lock().unwrap();
    let Some(conn) = guard.as_ref() else {
        return Ok(Vec::new());
    };
    db::trades::list_groups(conn, include_deleted)
}

#[tauri::command]
pub async fn delete_trade_group(
    state: State<'_, AppState>,
    group_id: i64,
    comment: String,
) -> Result<()> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::delete_group(conn, group_id, &comment)
}

#[tauri::command]
pub async fn restore_trade_group(state: State<'_, AppState>, group_id: i64) -> Result<()> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::restore_group(conn, group_id)
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
