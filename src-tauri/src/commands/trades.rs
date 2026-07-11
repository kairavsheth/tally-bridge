//! Trade import commands: parse broker files into trade groups, preview with
//! idempotency conflicts + basic Tally matching, persist, and serve the
//! review screen. Parsing and matching live in `crate::trades`; persistence
//! in `db::trades` — this layer only wires them to DB/Tally context.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};
use tauri::State;

use crate::error::{Error, Result};
use crate::models::{
    ConfirmTradeImportArgs, TallyLedger, TradeFilePreview, TradeGroupPreview, TradeGroupRow,
    TradeImportPreview, TradeImportSaveResult, TradeReviewPatch,
};
use crate::state::AppState;
use crate::{db, trades};

/// Parse the selected contract-note files into trade groups, flag idempotency
/// conflicts against earlier imports, and suggest company/ledger matches.
/// Nothing is persisted here.
///
/// Accepts `.xml`/`.xlsx`/`.xls`/`.csv` contract notes directly and `.pdf`
/// contract notes via the user's configured PDF→Markdown converter (docling).
/// A file that fails to parse (bad converter, wrong file kind, unreadable PDF)
/// does not fail the whole batch — it comes back as a file with no groups and
/// the error in its warnings.
///
/// `brokers` optionally overrides the detected broker per file (parallel to
/// `paths`) — needed when a note doesn't name its broker; the preview is
/// re-run with the override since the broker is part of every trade's
/// identity key.
#[tauri::command]
pub async fn import_trade_files(
    state: State<'_, AppState>,
    paths: Vec<String>,
    brokers: Option<Vec<String>>,
) -> Result<TradeImportPreview> {
    if paths.is_empty() {
        return Err(Error::InvalidInput("select at least one file to import".into()));
    }

    // The PDF converter command + arguments (from Settings). Read under a
    // brief lock, then released — conversion shells out to an external
    // process and must not hold the DB lock across the await.
    let (converter_command, converter_args) = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
        match db::store::get_setting(conn, trades::convert::CONVERTER_COMMAND_KEY)? {
            // Explicitly configured (an empty string means the user cleared it
            // to disable PDF import — respect that, don't re-apply the default).
            Some(command) => {
                let args = db::store::get_setting(conn, trades::convert::CONVERTER_ARGS_KEY)?
                    .unwrap_or_default();
                (command, args)
            }
            // Never configured: fall back to the old single-field setting, pre
            // command/args split ("docling {input}" -> command "docling", args
            // "{input}"), so a value already saved before this split still
            // works; otherwise use the docling default so PDF import works out
            // of the box.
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
        }
    };

    // Phase 1 — read + parse every file (async for PDFs), no lock held. Errors
    // are captured per file rather than aborting the batch.
    struct Prepared {
        file_name: String,
        file_hash: String,
        broker_override: Option<String>,
        parsed: std::result::Result<trades::ParsedTradeFile, String>,
    }
    let mut prepared: Vec<Prepared> = Vec::with_capacity(paths.len());
    for (i, path) in paths.iter().enumerate() {
        let p = std::path::Path::new(path);
        let file_name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let broker_override = brokers.as_ref().and_then(|b| b.get(i)).cloned();

        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                prepared.push(Prepared {
                    file_name,
                    file_hash: String::new(),
                    broker_override,
                    parsed: Err(format!("could not read the file: {e}")),
                });
                continue;
            }
        };
        let file_hash = hex_sha256(&bytes);
        let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let parsed = if ext == "pdf" {
            trades::parse_pdf(&converter_command, &converter_args, &bytes, &file_hash).await
        } else {
            trades::parse_file(p, &bytes)
        }
        .map_err(|e| e.to_string());
        prepared.push(Prepared { file_name, file_hash, broker_override, parsed });
    }

    // Phase 2 — matching + conflict detection under the DB lock.
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;

    let (companies, _) = db::cache::read_companies(conn)?;
    let company_names: Vec<String> = companies.iter().map(|c| c.name.clone()).collect();
    // Per-company master caches, loaded lazily (matching is best-effort).
    let mut ledger_cache: HashMap<String, Vec<TallyLedger>> = HashMap::new();
    // Stock-item and godown names per company (voucher XML uses names).
    let mut master_cache: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();

    let mut files = Vec::with_capacity(prepared.len());
    // Keys seen in earlier files of this same selection: overlaps inside one
    // batch cannot be resolved by the conflict modal (nothing is saved yet),
    // so they are surfaced as a warning instead.
    let mut batch_keys: HashSet<String> = HashSet::new();

    for item in prepared {
        let Prepared { file_name, file_hash, broker_override, parsed } = item;
        let mut parsed = match parsed {
            Ok(p) => p,
            Err(e) => {
                // A file that could not be parsed still appears in the preview,
                // with nothing to import and the reason shown.
                files.push(TradeFilePreview {
                    file_name,
                    file_hash,
                    broker: String::new(),
                    groups: Vec::new(),
                    skipped_dividends: 0,
                    warnings: vec![e],
                    already_imported: false,
                });
                continue;
            }
        };

        let broker = broker_override
            .map(|b| trades::broker_slug(&b))
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| parsed.broker.clone());
        if broker.is_empty() {
            parsed.warnings.push(
                "file does not name a broker — set one so trades get a stable identity".into(),
            );
        }

        let already_imported = db::trades::find_import_by_hash(conn, &file_hash)?.is_some();

        let mut groups = Vec::with_capacity(parsed.groups.len());
        let mut file_keys: HashSet<String> = HashSet::new();
        let mut batch_overlap = false;
        for mut g in parsed.groups {
            trades::assign_dedupe_keys(&broker, &mut g);
            let keys: Vec<String> = g.trades.iter().map(|t| t.dedupe_key.clone()).collect();
            batch_overlap |= keys.iter().any(|k| batch_keys.contains(k));
            file_keys.extend(keys.iter().cloned());

            let conflict = if already_imported {
                None // the whole file is blocked anyway
            } else {
                db::trades::find_conflicts(conn, &keys, None)?
            };

            // Basic matching: investor -> company, then ledgers within it.
            let company =
                trades::matching::match_company(&g.investor, g.trade_date, &company_names);
            let mut broker_ledger = None;
            let mut shares_ledger = None;
            let mut etf_ledger = None;
            let mut capital_ledger = None;
            let mut stcg_ledger = None;
            let mut ltcg_ledger = None;
            let mut godown = None;
            if let Some(company) = &company {
                let ledgers = match ledger_cache.entry(company.clone()) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let (l, _) = db::cache::read_ledgers(conn, company, false)?;
                        e.insert(l)
                    }
                };
                broker_ledger = trades::matching::suggest_broker_ledger(ledgers, &broker)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                shares_ledger = trades::matching::suggest_shares_ledger(ledgers)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                etf_ledger = trades::matching::suggest_etf_ledger(ledgers)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                // The investor's capital ledger carries a bonus voucher's
                // balancing 1-paise entry.
                capital_ledger = trades::matching::suggest_capital_ledger(ledgers, &g.investor)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                // Capital-gains income ledgers (used only by sell groups' CG
                // voucher, but suggested for every group so review is pre-filled).
                stcg_ledger = trades::matching::suggest_stcg_ledger(ledgers)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                ltcg_ledger = trades::matching::suggest_ltcg_ledger(ledgers)
                    .map(|l| (l.guid.clone(), l.name.clone()));
                for c in &mut g.charges {
                    if let Some(l) = trades::matching::suggest_charge_ledger(ledgers, &c.kind) {
                        c.ledger_guid = Some(l.guid.clone());
                        c.ledger_name = Some(l.name.clone());
                    }
                }

                let (stock_items, godowns) = match master_cache.entry(company.clone()) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let (si, _) = db::cache::read_stock_items(conn, company)?;
                        let (gd, _) = db::cache::read_godowns(conn, company)?;
                        e.insert((
                            si.into_iter().map(|i| i.name).collect(),
                            gd.into_iter().map(|i| i.name).collect(),
                        ))
                    }
                };
                // Godowns represent the broker/demat the holdings sit in.
                godown = trades::matching::suggest_godown(godowns, &broker).cloned();
                // Snap each trade's stock item to Tally's canonical name.
                for t in &mut g.trades {
                    if let Some(item) = trades::matching::canonical_stock_item(stock_items, &t.symbol)
                    {
                        t.stock_item = item.clone();
                    }
                }
            }

            groups.push(TradeGroupPreview {
                broker: broker.clone(),
                investor: g.investor,
                demat: g.demat,
                trade_date: g.trade_date,
                contract_no: g.contract_no,
                source_kind: g.source_kind,
                trades: g.trades,
                charges: g.charges,
                net_obligation: g.net_obligation,
                company,
                broker_ledger_guid: broker_ledger.as_ref().map(|l| l.0.clone()),
                broker_ledger_name: broker_ledger.map(|l| l.1),
                shares_ledger_guid: shares_ledger.as_ref().map(|l| l.0.clone()),
                shares_ledger_name: shares_ledger.map(|l| l.1),
                etf_ledger_guid: etf_ledger.as_ref().map(|l| l.0.clone()),
                etf_ledger_name: etf_ledger.map(|l| l.1),
                capital_ledger_guid: capital_ledger.as_ref().map(|l| l.0.clone()),
                capital_ledger_name: capital_ledger.map(|l| l.1),
                stcg_ledger_guid: stcg_ledger.as_ref().map(|l| l.0.clone()),
                stcg_ledger_name: stcg_ledger.map(|l| l.1),
                ltcg_ledger_guid: ltcg_ledger.as_ref().map(|l| l.0.clone()),
                ltcg_ledger_name: ltcg_ledger.map(|l| l.1),
                godown,
                conflict,
            });
        }
        if batch_overlap {
            parsed.warnings.push(
                "some trades here also appear in another selected file — import the files in \
                 separate runs to choose between them"
                    .into(),
            );
        }
        batch_keys.extend(file_keys);

        files.push(TradeFilePreview {
            file_name,
            file_hash,
            broker,
            groups,
            skipped_dividends: parsed.skipped_dividends,
            warnings: parsed.warnings,
            already_imported,
        });
    }

    Ok(TradeImportPreview { files })
}

/// Persist a reviewed trade import. Conflicts are re-detected server-side;
/// each conflicted group needs a keepNew/keepOld resolution (keepNew
/// soft-deletes the superseded groups). Files are saved one transaction each.
#[tauri::command]
pub async fn confirm_trade_import(
    state: State<'_, AppState>,
    args: ConfirmTradeImportArgs,
) -> Result<TradeImportSaveResult> {
    if args.files.is_empty() {
        return Err(Error::InvalidInput("nothing to save".into()));
    }
    for f in &args.files {
        if f.file_hash.is_empty() || f.file_name.is_empty() {
            return Err(Error::InvalidInput("missing file identity; re-run the import".into()));
        }
        if f.groups.iter().any(|g| g.trades.is_empty()) {
            return Err(Error::InvalidInput("a trade group without trades cannot be saved".into()));
        }
    }

    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock before saving".into()))?;

    let mut result = TradeImportSaveResult::default();
    for f in &args.files {
        if f.groups.is_empty() {
            continue; // e.g. a report that only carried dividends
        }
        let out = db::trades::save_file(conn, f)?;
        result.saved_groups += out.saved_groups;
        result.saved_trades += out.saved_trades;
        result.skipped_groups += out.skipped_groups;
        result.superseded_groups += out.superseded_groups;
    }
    Ok(result)
}

/// Stored trade groups for the review screen, newest first.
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

/// Apply review edits (company / ledgers / stock items / narration) to one
/// group and return it re-read.
#[tauri::command]
pub async fn save_trade_review(
    state: State<'_, AppState>,
    patch: TradeReviewPatch,
) -> Result<TradeGroupRow> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::apply_review_patch(conn, &patch)?;
    db::trades::group_row(conn, patch.group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))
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
