use std::collections::HashSet;

use sha2::{Digest, Sha256};
use tauri::State;

use crate::error::{Error, Result};
use crate::ingest::{self, contra};
use crate::models::{
    BalanceCheck, BalanceReeval, ConfirmImportArgs, EntityMatch, ImportPreview, ImportSaveResult,
    ParsedTransaction, PreviewRow, StatementSummary, TransferCandidate,
};
use crate::state::AppState;
use crate::{csv_import, db, rules};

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
    let text = String::from_utf8_lossy(&bytes);
    let mut parsed = csv_import::parse(&text)?;
    let file_hash = hex_sha256(&bytes);
    let file_name = std::path::Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());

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
    if ledger.is_od {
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

    let entity_match: EntityMatch = ingest::entity::match_account(
        parsed.entity.as_deref(),
        ledger.bank_account_no.as_deref(),
    );

    // Expected opening = Tally book balance (negated into the statement's sign
    // convention — debit/asset balances are negative in Tally) + net of our
    // pending entries.
    let expected_opening =
        db::store::expected_opening(ledger.closing_balance, db::store::net_pending(conn, &bank_ledger_guid)?);
    // Preview seeds the check over all rows (no skips yet); the UI recomputes
    // it live as the user toggles Skip.
    let no_skips = vec![false; parsed.transactions.len()];
    let balance_check: BalanceCheck =
        ingest::balance::check(&parsed.balances, &parsed.transactions, &no_skips, expected_opening);

    let keys = ingest::dedupe::compute(&bank_ledger_guid, &parsed.transactions);
    let existing = db::store::active_dedupe_keys(conn, &bank_ledger_guid)?;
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
        let contra_hits = contra::referenced_accounts(&t.particulars, &known);
        let transfer = if let Some(counterpart_guid) = contra_hits.first().cloned() {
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
        entity: parsed.entity,
        delimiter: parsed.delimiter,
        headers: parsed.headers,
        balances: parsed.balances,
        entity_match,
        balance_check,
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
) -> Result<BalanceReeval> {
    // Refresh from Tally first — never hold the DB lock across the await.
    let warning = match state.tally.fetch_ledgers(&company).await {
        Ok(fresh) => {
            let guard = state.db.lock().unwrap();
            if let Some(conn) = guard.as_ref() {
                db::cache::upsert_ledgers(conn, &company, &fresh)?;
            }
            None
        }
        Err(e) => Some(format!("Tally is unreachable ({e}); used the cached balance.")),
    };

    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let ledger = db::cache::ledger_by_guid(conn, &bank_ledger_guid)?
        .ok_or_else(|| Error::InvalidInput("selected ledger is not in the cache".into()))?;
    let net_pending = db::store::net_pending(conn, &bank_ledger_guid)?;
    let expected_opening = db::store::expected_opening(ledger.closing_balance, net_pending);
    Ok(BalanceReeval {
        expected_opening,
        tally_closing_balance: ledger.closing_balance,
        net_pending,
        warning,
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
    if args.override_balance
        && args.override_comment.as_deref().map(str::trim).unwrap_or("").is_empty()
    {
        return Err(Error::InvalidInput(
            "a comment is required to override the balance check".into(),
        ));
    }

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
        })
        .collect();
    let skip: Vec<bool> = args.rows.iter().map(|r| r.skip).collect();
    let book_balance =
        db::cache::ledger_by_guid(conn, &args.bank_ledger_guid)?.and_then(|l| l.closing_balance);
    let expected_opening = db::store::expected_opening(
        book_balance,
        db::store::net_pending(conn, &args.bank_ledger_guid)?,
    );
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

    let compiled: Vec<rules::CompiledRule> = db::store::load_rules(conn)?
        .into_iter()
        .filter(|r| r.enabled)
        .filter_map(|r| rules::CompiledRule::compile(r).ok())
        .collect();

    db::store::save_import(conn, &args, &compiled, &flagged)
}

#[tauri::command]
pub async fn list_statements(state: State<'_, AppState>) -> Result<Vec<StatementSummary>> {
    let guard = state.db.lock().unwrap();
    let Some(conn) = guard.as_ref() else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT s.id, s.file_name, s.company,
                (SELECT name FROM tally_ledgers WHERE guid = s.bank_ledger_guid),
                s.imported_at,
                (SELECT COUNT(*) FROM ledger_entries e WHERE e.statement_id = s.id AND e.deleted = 0),
                s.from_date, s.to_date
         FROM statements s
         WHERE s.file_hash NOT LIKE '__generated__:%'
         ORDER BY s.id DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(StatementSummary {
            id: r.get(0)?,
            file_name: r.get(1)?,
            company: r.get(2)?,
            bank_ledger_name: r.get(3)?,
            imported_at: r.get(4)?,
            entry_count: r.get(5)?,
            from_date: r.get(6)?,
            to_date: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
