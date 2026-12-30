use std::collections::HashSet;

use chrono::NaiveDate;

use sha2::{Digest, Sha256};
use tauri::State;

use crate::error::{Error, Result};
use crate::ingest::{self, contra};
use crate::models::{
    OpeningAnchorPoint,
    AccountSuggestion, BalanceCheck, BalanceReeval, ConfirmImportArgs, EntityMatch, ImportPreview,
    ImportSaveResult, ParsedTransaction, PreviewRow, StatementAccountGuess, TransferCandidate,
};
use crate::state::AppState;
use crate::{csv_import, db};

/// Read a statement file and suggest which company · bank ledger it belongs
/// to (the import starts from the file): the account number and its last
/// digits against the cached bank ledgers of every company, and the learner's
/// memory of earlier imports (`ingest::account`).
#[tauri::command]
pub async fn suggest_statement_account(state: State<'_, AppState>, path: String) -> Result<StatementAccountGuess> {
    let bytes = std::fs::read(&path)?;
    let text = csv_import::read_text(std::path::Path::new(&path), &bytes)?;
    let parsed = csv_import::parse(&text)?;
    let file_name = file_name_of(&path);
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
    suggest_account(conn, parsed.entity.as_deref(), &parsed.headers, &file_name)
}

fn file_name_of(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn suggest_account(
    conn: &rusqlite::Connection,
    entity: Option<&str>,
    headers: &[String],
    file_name: &str,
) -> Result<StatementAccountGuess> {
    let (companies, _) = db::cache::read_companies(conn)?;
    let mut cands = Vec::new();
    for c in &companies {
        for l in db::cache::read_ledgers(conn, &c.guid, true)?.0 {
            cands.push(ingest::account::Candidate {
                guid: l.guid,
                name: l.name,
                company: c.guid.clone(),
                account_no: l.bank_account_no,
            });
        }
    }
    let query = ingest::account::features(entity, headers, file_name);
    let examples = db::learn::examples(conn, ingest::account::DOMAIN, ingest::account::FIELD)?;
    let (ranked, sure) = ingest::account::rank(entity, &query, &cands, &examples);
    let name_of = |guid: &str| companies.iter().find(|c| c.guid == guid).map(|c| c.name.clone()).unwrap_or_default();
    Ok(StatementAccountGuess {
        entity: entity.map(String::from),
        suggestions: ranked
            .into_iter()
            .take(5)
            .map(|r| {
                let c = &cands[r.index];
                AccountSuggestion {
                    company: c.company.clone(),
                    company_name: name_of(&c.company),
                    ledger_guid: c.guid.clone(),
                    ledger_name: c.name.clone(),
                    score: r.score,
                    reason: r.reasons.join(" · "),
                }
            })
            .collect(),
        sure,
        member_company: None,
    })
}

/// Teach the statement-account learner the ledger the user imported into
/// (against what was suggested): kept = accepted, changed = a correction.
fn learn_account(conn: &rusqlite::Connection, args: &ConfirmImportArgs) -> Result<()> {
    use crate::learn::{rewards_for, Candidate};
    // Mailed statements all carry the same canonical headers: they say nothing.
    let headers: &[String] = if args.sources_doc_id.is_some() { &[] } else { &args.headers };
    let query = ingest::account::features(args.entity.as_deref(), headers, &args.file_name);
    let chosen = Candidate { id: args.bank_ledger_guid.clone(), name: args.bank_ledger_name.clone() };
    let suggested = match args.suggested_ledger_guid.as_deref().filter(|g| !g.is_empty()) {
        Some(g) => {
            let company: Option<String> = conn
                .query_row("SELECT company FROM tally_ledgers WHERE guid = ?1", [g], |r| r.get(0))
                .ok();
            db::cache::ledger_by_guid(conn, g)?.map(|l| (Candidate { id: l.guid, name: l.name }, company.unwrap_or_default()))
        }
        None => None,
    };
    for (cand, outcome) in rewards_for(suggested.as_ref().map(|(c, _)| c), Some(&chosen), false) {
        let company = if cand.id == chosen.id {
            Some(args.company.clone())
        } else {
            suggested.as_ref().map(|(_, co)| co.clone())
        };
        db::learn::record(
            conn,
            ingest::account::DOMAIN,
            ingest::account::FIELD,
            company.as_deref(),
            &query,
            cand,
            outcome,
            Some(&format!("statement:{}", args.file_hash)),
        )?;
    }
    Ok(())
}

/// Parse a statement for import into a company's bank ledger, and reconcile
/// it: confirm the account against the ledger, compute idempotency keys and
/// flag overlaps with earlier imports, verify the balances, and hint at
/// contra (inter-account transfer) candidates. Nothing is persisted here.
#[tauri::command]
pub async fn import_statement(
    state: State<'_, AppState>,
    path: String,
    company: String,
    bank_ledger_guid: String,
) -> Result<ImportPreview> {
    if company.trim().is_empty() || bank_ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput(
            "select a company and a bank ledger before importing".into(),
        ));
    }
    let bytes = std::fs::read(&path)?;
    let text = csv_import::read_text(std::path::Path::new(&path), &bytes)?;
    let parsed = csv_import::parse(&text)?;
    let file_hash = hex_sha256(&bytes);
    let file_name = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    preview_parsed(&state, parsed, file_hash, file_name, company, bank_ledger_guid, PreviewSource::File).await
}

/// Import statement's queue of mailed statements (`sources`): what Sources
/// collected for this PC and hasn't been saved or dismissed yet.
#[tauri::command]
pub async fn sources_statement_queue(state: State<'_, AppState>) -> Result<Vec<crate::sources::QueueItem>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
    crate::sources::statement_queue(conn)
}

/// Which company · bank ledger one account of a mailed statement belongs to:
/// the same ranking as a file picked by hand, plus the mailbox owner's company
/// as a hint.
#[tauri::command]
pub async fn suggest_sources_account(state: State<'_, AppState>, id: String, part: usize) -> Result<StatementAccountGuess> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
    let q = crate::sources::queued_reading(conn, &id)?;
    let (parsed, _, file_name) = crate::sources::queued_part(&q, &id, part)?;
    // The canonical headers of a mailed statement say nothing about the account.
    let mut guess = suggest_account(conn, parsed.entity.as_deref(), &[], &file_name)?;
    if let Some(member) = q.member_name.as_deref() {
        let companies: Vec<(String, String)> =
            db::cache::read_companies(conn)?.0.into_iter().map(|c| (c.guid, c.name)).collect();
        guess.member_company = crate::sources::reading::member_company(member, &companies);
    }
    Ok(guess)
}

/// The reconciled preview of one account of a mailed statement — the same
/// checks as a statement file (OD negation, account number, duplicates,
/// transfers, balances).
#[tauri::command]
pub async fn preview_sources_statement(
    state: State<'_, AppState>,
    id: String,
    part: usize,
    company: String,
    bank_ledger_guid: String,
) -> Result<ImportPreview> {
    if company.trim().is_empty() || bank_ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput("select a company and a bank ledger before importing".into()));
    }
    let (parsed, file_hash, file_name) = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
        let q = crate::sources::queued_reading(conn, &id)?;
        crate::sources::queued_part(&q, &id, part)?
    };
    preview_parsed(&state, parsed, file_hash, file_name, company, bank_ledger_guid, PreviewSource::File).await
}

/// Takes a mailed file off the queue (a reason is required); it is kept.
#[tauri::command]
pub async fn sources_dismiss(state: State<'_, AppState>, id: String, comment: String) -> Result<()> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    crate::sources::dismiss(conn, &id, &comment)
}

/// Where a preview's rows came from. A statement **file** prints an OD
/// account's balances negated and names its account itself; a **passbook**
/// typed by hand (Bank › Passbook entry) is already in the app's sign
/// convention and is entered against the account the user picked.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewSource {
    File,
    Passbook,
    /// Your shares from a Splitwise export (`ingest::splitwise`), against the
    /// Splitwise ledger: no balances to reconcile (the ledger also carries
    /// your bank entries) and no transfer detection (nothing here is a bank
    /// movement).
    Splitwise,
}

/// The reconciled preview of parsed (or typed) statement rows — shared by
/// statement import and passbook entry, so both get exactly the same account,
/// duplicate, transfer and balance checks.
pub(crate) async fn preview_parsed(
    state: &State<'_, AppState>,
    mut parsed: crate::models::ParsedStatement,
    file_hash: String,
    file_name: String,
    company: String,
    bank_ledger_guid: String,
    source: PreviewSource,
) -> Result<ImportPreview> {
    // Which rows are skipped by default (overlaps with what is already
    // imported, and repeats within the file) decides where the expected
    // opening is anchored: the first row that will actually be imported.
    let keys = ingest::dedupe::compute(&bank_ledger_guid, &parsed.transactions);
    let existing = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;
        db::store::active_dedupe_keys(conn, &bank_ledger_guid)?
    };
    let default_skip: Vec<bool> = {
        let mut seen = HashSet::new();
        keys.iter()
            .map(|k| {
                let within_file = !seen.insert(k.dedupe_key.clone());
                existing.contains_key(&k.dedupe_key) || within_file
            })
            .collect()
    };
    let point = anchor_point(
        parsed
            .transactions
            .iter()
            .zip(default_skip.iter())
            .map(|(t, &skip)| (t.txn_date, t.amount, skip)),
    );
    // Live, before taking the DB lock (never held across the network).
    let anchor = if source == PreviewSource::Splitwise {
        OpeningAnchor { book: None, before: None, warning: None }
    } else {
        opening_anchor(state, &company, &bank_ledger_guid, point.from_date).await
    };
    if let Some(w) = &anchor.warning {
        parsed.warnings.push(w.clone());
    }

    // Everything below needs the DB (ledger cache + existing entries).
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before importing".into()))?;

    let ledger = db::cache::ledger_by_guid(conn, &bank_ledger_guid)?.ok_or_else(|| {
        Error::InvalidInput("selected ledger is not in the cache; refresh ledgers".into())
    })?;

    // OD (overdraft / credit-card) statements print their balances with the
    // opposite sign to a regular account; negate BOTH the opening and the
    // closing so they are in the same convention as the transactions
    // (deposits/payments +, withdrawals/purchases −). Negating only the
    // opening left the closing comparing against a sign-flipped computed value.
    if ledger.is_od && source == PreviewSource::File {
        let mut adjusted = false;
        if let Some(o) = parsed.balances.opening {
            parsed.balances.opening = Some(-o);
            adjusted = true;
        }
        if let Some(c) = parsed.balances.closing {
            parsed.balances.closing = Some(-c);
            adjusted = true;
        }
        if adjusted {
            parsed.warnings.push(
                "OD account: opening/closing balance signs adjusted (statement prints them negated)"
                    .into(),
            );
        }
    }

    let entity_match: EntityMatch = match source {
        PreviewSource::File => ingest::entity::match_account(
            parsed.entity.as_deref(),
            ledger.bank_account_no.as_deref(),
        ),
        // Typed against the account the user picked — nothing to confirm.
        PreviewSource::Passbook => EntityMatch {
            extracted: None,
            ledger_account: ledger.bank_account_no.clone(),
            status: "matched".into(),
            message: "Entered by hand from this account's passbook".into(),
        },
        PreviewSource::Splitwise => EntityMatch {
            extracted: None,
            ledger_account: None,
            status: "matched".into(),
            message: "Your shares from a Splitwise export".into(),
        },
    };

    let existing = db::store::active_dedupe_keys(conn, &bank_ledger_guid)?;

    // Expected opening = Tally book balance (negated into the statement's sign
    // convention — debit/asset balances are negative in Tally) + net of our
    // pending entries, anchored on the first kept row's date (see
    // `OpeningAnchor` / `anchor_point`).
    let (expected_opening, _) =
        anchor.expected(conn, &bank_ledger_guid, ledger.closing_balance, point.leading_duplicate_net)?;
    // Preview seeds the check with the default skips; the UI recomputes it
    // live as the user toggles Skip (and re-anchors when the first kept row
    // moves).
    let balance_check: BalanceCheck =
        ingest::balance::check(&parsed.balances, &parsed.transactions, &default_skip, expected_opening);
    let known = db::store::known_accounts(conn, &company, &bank_ledger_guid)?;
    // Our accounts in *other* companies — cross-company fund-transfer targets.
    let known_external = db::store::known_external_accounts(conn, &company)?;
    // The company's Cash-in-Hand ledger, for cash withdrawal/deposit contras.
    let cash_ledger = db::store::cash_ledger_for_company(conn, &company)?;

    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(parsed.transactions.len());
    for (t, k) in parsed.transactions.iter().zip(keys.iter()) {
        let duplicate_of = match existing.get(&k.dedupe_key).copied() {
            Some(id) => db::store::entry_ref(conn, id)?,
            None => None,
        };
        let within_file_duplicate = !seen.insert(k.dedupe_key.clone());

        // Detection: contra (same-company account named) takes precedence over a
        // cross-company fund transfer. At most one candidate per row.
        let contra_hits = if source == PreviewSource::Splitwise {
            Vec::new()
        } else {
            contra::referenced_accounts(&t.particulars, &known)
        };
        let transfer = if source == PreviewSource::Splitwise {
            None
        } else if let Some(counterpart_guid) = contra_hits.first().cloned() {
            let counterpart_ledger = db::cache::ledger_by_guid(conn, &counterpart_guid)?
                .map(|l| l.name)
                .unwrap_or_default();
            // Opposite-side entry already imported (same date + amount)?
            let mut partner = None;
            for other_guid in &contra_hits {
                if let Some((id, _)) =
                    db::store::find_contra_partner(conn, other_guid, t.txn_date, t.amount)?
                {
                    partner = db::store::entry_ref(conn, id)?;
                    break;
                }
            }
            let hint = match &partner {
                Some(p) => format!("matches {} — will merge as a contra on save", p.ledger_name),
                None => format!("mentions your {counterpart_ledger} account — possible contra"),
            };
            Some(TransferCandidate {
                kind: "contra".into(),
                counterpart_guid,
                counterpart_ledger,
                counterpart_company: company.clone(),
                partner,
                hint,
            })
        } else if let Some(ext) =
            ingest::fund_transfer::referenced(&t.particulars, &known_external).first().copied()
        {
            let partner =
                match db::store::find_contra_partner(conn, &ext.ledger_guid, t.txn_date, t.amount)? {
                    Some((id, _)) => db::store::entry_ref(conn, id)?,
                    None => None,
                };
            let hint = match &partner {
                Some(_) => format!(
                    "matches {} in {} — will link as a fund transfer on save",
                    ext.ledger_name, db::cache::company_label(conn, &ext.company)
                ),
                None => format!(
                    "mentions your {} account in {} — possible fund transfer",
                    ext.ledger_name, db::cache::company_label(conn, &ext.company)
                ),
            };
            Some(TransferCandidate {
                kind: "fundTransfer".into(),
                counterpart_guid: ext.ledger_guid.clone(),
                counterpart_ledger: ext.ledger_name.clone(),
                counterpart_company: ext.company.clone(),
                partner,
                hint,
            })
        } else {
            // This row names no account, but an earlier import (the side that
            // *did* name it) may have left a waiting signature — surface that
            // here so the asymmetric side shows the link before it is saved.
            let dir = if t.amount >= 0 { "cr" } else { "dr" };
            match db::store::find_signature_partner(
                conn,
                &bank_ledger_guid,
                &t.txn_date.to_string(),
                t.amount.abs(),
                dir,
            )? {
                Some(sp) => {
                    let verb = if sp.kind == "fundTransfer" {
                        "link as a fund transfer"
                    } else {
                        "merge as a contra"
                    };
                    Some(TransferCandidate {
                        hint: format!(
                            "{} named this account — will {verb} on save",
                            sp.counterpart_ledger
                        ),
                        kind: sp.kind,
                        counterpart_guid: sp.counterpart_guid,
                        counterpart_ledger: sp.counterpart_ledger,
                        counterpart_company: sp.counterpart_company,
                        partner: Some(sp.partner),
                    })
                }
                // No account named and no waiting signature — but the narration
                // may still be a cash withdrawal/deposit (ATM/WD/deposit/…),
                // which is a contra against the company's Cash ledger. There is
                // no opposite statement to merge, so flag it for the user to
                // confirm in the Day Book.
                None => match &cash_ledger {
                    Some((guid, name)) if ingest::cash::is_cash_transaction(&t.particulars) => {
                        Some(TransferCandidate {
                            kind: "cashContra".into(),
                            counterpart_guid: guid.clone(),
                            counterpart_ledger: name.clone(),
                            counterpart_company: company.clone(),
                            partner: None,
                            hint: format!(
                                "looks like a cash withdrawal/deposit — confirm as {name} contra in the Day Book"
                            ),
                        })
                    }
                    _ => None,
                },
            }
        };

        rows.push(PreviewRow {
            txn_date: t.txn_date,
            particulars: t.particulars.clone(),
            amount: t.amount,
            reference: t.reference.clone(),
            running_balance: t.running_balance,
            raw: t.raw.clone(),
            card_holder: t.card_holder.clone(),
            card_holder_card: t.card_holder_card.clone(),
            dedupe_key: k.dedupe_key.clone(),
            occurrence_index: k.occurrence_index,
            // Skip overlaps by default; the user can override per row.
            skip: duplicate_of.is_some() || within_file_duplicate,
            duplicate_of,
            within_file_duplicate,
            transfer,
        });
    }

    let already_imported = db::store::find_statement_by_hash(conn, &file_hash)?.is_some();

    Ok(ImportPreview {
        file_name,
        file_hash,
        company,
        bank_ledger_guid,
        bank_ledger_name: ledger.name,
        period_from: parsed.period_from,
        period_to: parsed.period_to,
        entity: parsed.entity,
        delimiter: parsed.delimiter,
        headers: parsed.headers,
        balances: parsed.balances,
        entity_match,
        balance_check,
        opening_anchor: point,
        rows,
        skipped_leading: parsed.skipped_leading,
        skipped_trailing: parsed.skipped_trailing,
        warnings: parsed.warnings,
        already_imported,
    })
}

/// Re-evaluate the expected opening against Tally — for when the user fixed a
/// historic entry there and the preview's mismatch is now stale. Refreshes the
/// account's balance from Tally (falling back to cache if unreachable) and
/// recomputes `expected_opening`; the frontend updates the preview's
/// reconciliation in place, keeping the user's skip/comment decisions.
#[tauri::command]
pub async fn reevaluate_balance(
    state: State<'_, AppState>,
    company: String,
    bank_ledger_guid: String,
    // The first kept row's date and the net of the skipped, already-imported
    // rows on that day before it (`anchor_point`, mirrored by the preview) —
    // display only; `confirm_import` recomputes both itself.
    from_date: Option<NaiveDate>,
    leading_duplicate_net: Option<i64>,
    // Also re-read the account's current balance (the offline fallback).
    // Default true; the preview's automatic re-anchor on a Skip change sends
    // false.
    refresh_ledgers: Option<bool>,
) -> Result<BalanceReeval> {
    // Refresh from Tally first — never hold the DB lock across the await.
    let anchor = opening_anchor(&state, &company, &bank_ledger_guid, from_date).await;
    let warning = if refresh_ledgers.unwrap_or(true) {
        match state.tally.fetch_ledgers(&company).await {
            Ok(fresh) => {
                let guard = state.db.lock().unwrap();
                if let Some(conn) = guard.as_ref() {
                    db::cache::upsert_ledgers(conn, &company, &fresh)?;
                }
                None
            }
            Err(e) => Some(format!("Tally is unreachable ({e}); used the cached balance.")),
        }
    } else {
        None
    };

    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let ledger = db::cache::ledger_by_guid(conn, &bank_ledger_guid)?
        .ok_or_else(|| Error::InvalidInput("selected ledger is not in the cache".into()))?;
    let (expected_opening, net_pending) =
        anchor.expected(conn, &bank_ledger_guid, ledger.closing_balance, leading_duplicate_net.unwrap_or(0))?;
    Ok(BalanceReeval {
        expected_opening,
        tally_closing_balance: anchor.book.or(ledger.closing_balance),
        net_pending,
        warning: anchor.warning.or(warning),
    })
}

/// Persist a reviewed import. Refuses a severe balance mismatch unless
/// overridden with a comment; requires a comment on every skipped or
/// duplicate-overridden row.
#[tauri::command]
pub async fn confirm_import(
    state: State<'_, AppState>,
    args: ConfirmImportArgs,
) -> Result<ImportSaveResult> {
    let kind = if args.file_hash.starts_with(crate::ingest::passbook::HASH_PREFIX) {
        "passbook"
    } else if args.file_hash.starts_with(crate::ingest::splitwise::HASH_PREFIX) {
        "splitwise"
    } else {
        "file"
    };
    let (rows, skipped) = (args.rows.len() as i64, args.rows.iter().filter(|r| r.skip).count() as i64);
    let r = confirm_import_run(state, args).await;
    if r.is_ok() {
        crate::telemetry::capture(crate::telemetry::statement_imported(kind, rows, skipped));
    }
    r
}

async fn confirm_import_run(
    state: State<'_, AppState>,
    args: ConfirmImportArgs,
) -> Result<ImportSaveResult> {
    if args.company.trim().is_empty() || args.bank_ledger_guid.trim().is_empty() {
        return Err(Error::InvalidInput("company and bank ledger are required".into()));
    }
    if args.file_hash.is_empty() {
        return Err(Error::InvalidInput("missing file hash; re-run the import".into()));
    }
    for row in &args.rows {
        if (row.skip || row.override_duplicate)
            && row.comment.as_deref().map(str::trim).unwrap_or("").is_empty()
        {
            return Err(Error::InvalidInput(
                "a comment is required for every skipped or overridden transaction".into(),
            ));
        }
    }
    if let (Some(f), Some(t)) = (args.period_from, args.period_to) {
        if f > t {
            return Err(Error::InvalidInput("the statement period ends before it starts".into()));
        }
    }
    if args.override_balance
        && args.override_comment.as_deref().map(str::trim).unwrap_or("").is_empty()
    {
        return Err(Error::InvalidInput(
            "a comment is required to override the balance check".into(),
        ));
    }

    // Anchor the expected opening on the first kept row (see `anchor_point`).
    let point =
        anchor_point(args.rows.iter().map(|r| (r.txn_date, r.amount, r.skip)));
    // A Splitwise import has no balances to chain (the preview skips Tally too).
    let anchor = if args.file_hash.starts_with(crate::ingest::splitwise::HASH_PREFIX) {
        OpeningAnchor { book: None, before: None, warning: None }
    } else {
        opening_anchor(&state, &args.company, &args.bank_ledger_guid, point.from_date).await
    };

    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock before saving".into()))?;

    // Re-verify server-side. The check is over the kept rows, but it needs
    // every row + skip flag to offset the opening by leading skipped rows.
    let rows: Vec<ParsedTransaction> = args
        .rows
        .iter()
        .map(|r| ParsedTransaction {
            txn_date: r.txn_date,
            particulars: r.particulars.clone(),
            amount: r.amount,
            reference: r.reference.clone(),
            running_balance: r.running_balance,
            raw: r.raw.clone(),
            card_holder: r.card_holder.clone(),
            card_holder_card: r.card_holder_card.clone(),
        })
        .collect();
    let skip: Vec<bool> = args.rows.iter().map(|r| r.skip).collect();
    let book_balance =
        db::cache::ledger_by_guid(conn, &args.bank_ledger_guid)?.and_then(|l| l.closing_balance);
    let (expected_opening, _) =
        anchor.expected(conn, &args.bank_ledger_guid, book_balance, point.leading_duplicate_net)?;
    let check = ingest::balance::check(&args.balances, &rows, &skip, expected_opening);
    if check.severity == "severe" && !args.override_balance {
        return Err(Error::InvalidInput(format!(
            "balance check failed ({}); override with a comment to import anyway",
            check.message
        )));
    }

    // A kept row whose running balance doesn't tally needs its own comment.
    let flagged = ingest::balance::flagged_rows(&args.balances, &rows, &skip);
    for (i, row) in args.rows.iter().enumerate() {
        if flagged[i]
            && !row.skip
            && row.comment.as_deref().map(str::trim).unwrap_or("").is_empty()
        {
            return Err(Error::InvalidInput(
                "a comment is required to import a row whose running balance does not tally".into(),
            ));
        }
    }

    let result = db::store::save_import(conn, &args, &flagged)?;
    // The learner must never fail an import that is already saved. A typed
    // passbook says nothing about which account a *file* belongs to.
    let splitwise = args.file_hash.starts_with(crate::ingest::splitwise::HASH_PREFIX);
    let typed = splitwise || args.file_hash.starts_with(crate::ingest::passbook::HASH_PREFIX);
    if let Err(e) = if typed { Ok(()) } else { learn_account(conn, &args) } {
        eprintln!("statement-account learning failed: {e}");
    }
    // A Splitwise row's category is the entry's expense category — the
    // classifier's strongest input for the expense head (never fails the save).
    if splitwise {
        if let Err(e) = db::splitwise::enrich_statement(conn, result.statement_id, &args.file_hash, &args.file_name) {
            eprintln!("splitwise enrichment failed: {e}");
        }
    }
    // A mailed statement leaves Import statement's queue once all its accounts are in.
    if let Some(id) = args.sources_doc_id.as_deref() {
        if let Err(e) = crate::sources::mark_imported_if_done(conn, id) {
            eprintln!("mailed statement queue update failed: {e}");
        }
    }
    // A card's markup and GST lines, linked to their purchases (never fails the import).
    db::card_fees::after_statement_import(conn, result.statement_id);
    // Refunds (and the markup / GST credited back), linked to their purchases.
    db::card_refunds::after_statement_import(conn, result.statement_id);
    // Phone transactions waiting for this statement (never fails the import).
    db::mobile_match::after_statement_import(conn, result.statement_id);
    Ok(result)
}

/// What the statement-import opening check compares against. Preferably
/// Tally's balance **as of the day before the statement's first transaction**
/// (`book`) — so a gap-filling earlier statement, or a voucher entered in Tally
/// after the statement's period, doesn't read as a mismatch — paired with our
/// pending entries dated before that day. When Tally can't answer (offline),
/// falls back to the account's current (cached) balance + every pending entry,
/// with a warning.
pub(crate) struct OpeningAnchor {
    book: Option<i64>,
    before: Option<NaiveDate>,
    pub(crate) warning: Option<String>,
}

pub(crate) async fn opening_anchor(
    state: &State<'_, AppState>,
    company: &str,
    bank_ledger_guid: &str,
    first_date: Option<NaiveDate>,
) -> OpeningAnchor {
    let none = |warning| OpeningAnchor { book: None, before: None, warning };
    let Some(first) = first_date else { return none(None) };
    let Some(day_before) = first.pred_opt() else { return none(None) };
    match state.tally.ledger_closing_as_of(company, bank_ledger_guid, day_before).await {
        Ok(Some(book)) => OpeningAnchor { book: Some(book), before: Some(first), warning: None },
        Ok(None) => none(Some(
            "Tally returned no balance for this account as of the statement start; compared against its current balance".into(),
        )),
        Err(e) => none(Some(format!(
            "couldn't read the account's balance as of the statement start from Tally ({e}); compared against its cached current balance"
        ))),
    }
}

impl OpeningAnchor {
    /// The expected opening (statement sign) and the pending net it used.
    /// `leading_duplicates` = the net of the statement's leading rows that are
    /// already imported (dated on/after the anchor day, so outside the as-of
    /// balance and the pending net, yet before the first new row).
    pub(crate) fn expected(
        &self,
        conn: &rusqlite::Connection,
        bank_ledger_guid: &str,
        cached_closing: Option<i64>,
        leading_duplicates: i64,
    ) -> Result<(Option<i64>, i64)> {
        match self.book {
            Some(book) => {
                let pending = db::store::net_pending(conn, bank_ledger_guid, self.before)?;
                Ok((db::store::expected_opening(Some(book), pending + leading_duplicates), pending))
            }
            // Current balance: already includes every known entry, duplicates too.
            None => {
                let pending = db::store::net_pending(conn, bank_ledger_guid, None)?;
                Ok((db::store::expected_opening(cached_closing, pending), pending))
            }
        }
    }
}

/// Where the expected opening is anchored, given every row in file order as
/// `(date, amount, skipped)`.
///
/// The opening check compares against the balance just before the **first
/// kept row** (`ingest::balance::compute_continuity_opening`), so Tally's
/// balance is read as of the day before **that row's date** — not the
/// statement's first date. Leading rows skipped as already imported, or
/// skipped by hand because they are already in the books, dated before it are
/// then inside Tally's as-of balance (or our pending entries before that day).
/// What the as-of balance can't see are skipped rows dated **on** the anchor
/// day itself ahead of the first kept row — a day split across two downloads,
/// half of it imported with the earlier statement: their net is added
/// (`leading_duplicate_net`). They are skipped as already in the books
/// whether the duplicate check caught them or the user skipped them by hand
/// (an export whose narration differs isn't always recognised).
///
/// With every row skipped there is nothing to import; the statement's first
/// date is used.
fn anchor_point(
    rows: impl IntoIterator<Item = (NaiveDate, i64, bool)>,
) -> OpeningAnchorPoint {
    let rows: Vec<_> = rows.into_iter().collect();
    let Some(first_kept) = rows.iter().position(|r| !r.2) else {
        return OpeningAnchorPoint {
            from_date: rows.iter().map(|r| r.0).min(),
            leading_duplicate_net: 0,
        };
    };
    let day = rows[first_kept].0;
    let leading_duplicate_net = rows[..first_kept]
        .iter()
        .filter(|(date, _, skip)| *skip && *date >= day)
        .map(|r| r.1)
        .sum();
    OpeningAnchorPoint { from_date: Some(day), leading_duplicate_net }
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn anchor_is_the_first_kept_row_not_the_statement_start() {
        // A 1 Apr – 30 Jun statement whose April rows were imported earlier
        // (skipped as duplicates) or skipped by hand: Tally is read as of the
        // day before the first kept row (1 May), not before 1 Apr.
        let rows = [
            (d("2026-04-01"), 500, true),  // already imported
            (d("2026-04-20"), -200, true), // skipped by hand
            (d("2026-05-01"), 900, false),
            (d("2026-05-03"), -100, true),
        ];
        let p = anchor_point(rows);
        assert_eq!(p.from_date, Some(d("2026-05-01")));
        assert_eq!(p.leading_duplicate_net, 0);
    }

    #[test]
    fn a_day_split_across_two_statements_adds_its_skipped_half() {
        // The earlier download ended mid-way through 1 May: those rows are
        // skipped here (caught as duplicates or by hand) and are not in
        // Tally's balance as of 30 Apr, so they are added on top of it.
        let rows = [
            (d("2026-04-30"), 500, true),  // before the anchor day: inside Tally's balance
            (d("2026-05-01"), -200, true), // anchor day, already imported
            (d("2026-05-01"), 70, true),   // anchor day, skipped by hand
            (d("2026-05-01"), 900, false),
            (d("2026-05-01"), 40, true),   // after the first kept row: not leading
        ];
        let p = anchor_point(rows);
        assert_eq!(p.from_date, Some(d("2026-05-01")));
        assert_eq!(p.leading_duplicate_net, -130);
    }

    #[test]
    fn nothing_skipped_or_everything_skipped_anchors_on_the_first_date() {
        let kept = [(d("2026-04-01"), 1, false), (d("2026-04-02"), 2, false)];
        assert_eq!(anchor_point(kept).from_date, Some(d("2026-04-01")));
        let all = [(d("2026-04-02"), 1, true), (d("2026-04-01"), 2, true)];
        let p = anchor_point(all);
        assert_eq!((p.from_date, p.leading_duplicate_net), (Some(d("2026-04-01")), 0));
    }

    #[test]
    fn suggests_the_account_from_the_file_and_learns_a_correction() {
        let conn = crate::db::open_in_memory().unwrap();
        let co = |g: &str, n: &str| crate::models::TallyCompany { guid: g.into(), name: n.into() };
        db::cache::set_bridge_companies(&conn, &[co("A", "Company A"), co("B", "Company B")]).unwrap();
        let led = |guid: &str, name: &str, acct: Option<&str>| crate::models::TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: Some("Bank Accounts".into()),
            is_bank: true,
            bank_account_no: acct.map(String::from),
            ..Default::default()
        };
        db::cache::upsert_ledgers(&conn, "A", &[led("a-sb", "A Savings", Some("50100012345678")), led("a-cc", "A Card 4321", None)]).unwrap();
        db::cache::upsert_ledgers(&conn, "B", &[led("b-sb", "B Savings", Some("0099887766"))]).unwrap();
        let headers = vec!["Date".to_string(), "Description".into(), "AMT".into()];

        let g = suggest_account(&conn, Some("XXXXXXXX4321"), &headers, "Billedstatements_4321.xls").unwrap();
        assert!(g.sure);
        assert_eq!((g.suggestions[0].ledger_guid.as_str(), g.suggestions[0].company.as_str()), ("a-cc", "A"));

        // A file that names no account: nothing to go on, until the user's
        // choice is taught at save.
        let g = suggest_account(&conn, None, &headers, "AcctStatement.csv").unwrap();
        assert!(g.suggestions.is_empty());
        let mut args = crate::db::store::tests::bank_args("b-sb", "B Savings", "h1", vec![]);
        args.company = "B".into();
        args.entity = None;
        args.headers = headers.clone();
        args.file_name = "AcctStatement.csv".into();
        learn_account(&conn, &args).unwrap();
        let g = suggest_account(&conn, None, &headers, "AcctStatement.csv").unwrap();
        assert_eq!(g.suggestions[0].ledger_guid, "b-sb");
        assert!(g.sure, "{:?}", g.suggestions);

        // A correction against the suggestion: the chosen one takes over.
        args.bank_ledger_guid = "a-sb".into();
        args.bank_ledger_name = "A Savings".into();
        args.company = "A".into();
        args.suggested_ledger_guid = Some("b-sb".into());
        learn_account(&conn, &args).unwrap();
        let g = suggest_account(&conn, None, &headers, "AcctStatement.csv").unwrap();
        assert_eq!(g.suggestions[0].ledger_guid, "a-sb", "{:?}", g.suggestions);
    }
}
