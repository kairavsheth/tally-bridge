//! Push-to-Tally commands: the home/summary status and the chronological,
//! resumable voucher creation.
//!
//! The push posts **one voucher per envelope**, in date order, and writes the
//! per-entry acknowledgment (`tally_voucher_id` + `voucher_log`) immediately
//! after each success — so a crash mid-run never re-creates earlier vouchers,
//! and a re-run skips everything already pushed.
//!
//! Entries reference their company and ledgers by GUID. Right before posting,
//! each company's current name and ledger names are re-fetched live from Tally
//! (`TallyClient::live_masters`) and the voucher is rendered with those — a
//! company or ledger renamed in Tally since classification still posts
//! correctly, and one deleted from Tally fails that entry with a clear error.

use std::collections::HashMap;

use chrono::NaiveDate;
use tauri::State;

use crate::db::{cache, store};
use crate::error::{Error, Result};
use crate::models::{LedgerEntryRow, PushSummary, SplitLine, VoucherResult};
use crate::state::AppState;
use crate::tally::{xml, LiveMasters, MasterSet};
use crate::vouchers;

/// Whole-book push readiness up to an optional cutoff date: per-account
/// coverage, closing balances, and entry validity, plus the gate the UI uses
/// to enable the Push button.
#[tauri::command]
pub async fn push_summary(
    state: State<'_, AppState>,
    cutoff: Option<NaiveDate>,
) -> Result<PushSummary> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked".into()))?;
    store::push_summary(conn, cutoff)
}

/// Re-read the ledgers (so the closing balances) of every company with an
/// imported statement from Tally, for the push screen's balance check — the
/// cache is otherwise up to a day old, and a push leaves it holding the
/// balances from before the push. Best effort: a company Tally can't answer
/// for keeps its cached balances and comes back as a warning.
#[tauri::command]
pub async fn refresh_push_balances(state: State<'_, AppState>) -> Result<Vec<String>> {
    let companies: Vec<String> = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked".into()))?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT company FROM statements
             WHERE file_hash NOT LIKE '__generated__:%' AND voided = 0",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    let mut warnings = Vec::new();
    for company in companies {
        match state.tally.fetch_ledgers(&company).await {
            Ok(ledgers) => {
                let guard = state.db.lock().unwrap();
                if let Some(conn) = guard.as_ref() {
                    cache::upsert_ledgers(conn, &company, &ledgers)?;
                }
            }
            Err(e) => {
                let name = {
                    let guard = state.db.lock().unwrap();
                    guard
                        .as_ref()
                        .and_then(|c| {
                            c.query_row("SELECT name FROM tally_companies WHERE guid = ?1", [&company], |r| {
                                r.get::<_, String>(0)
                            })
                            .ok()
                        })
                        .unwrap_or_else(|| company.clone())
                };
                warnings.push(format!(
                    "{name}: couldn't read balances from Tally ({e}); showing the last balances read"
                ));
            }
        }
    }
    Ok(warnings)
}

/// Whether a ledger is "money" (cash, or a non-OD bank) per its cached group
/// roles — the voucher-type input. Unknown ledgers are not money.
fn ledger_is_money(conn: &rusqlite::Connection, guid: Option<&str>) -> Result<bool> {
    match guid {
        Some(g) => Ok(cache::ledger_by_guid(conn, g)?
            .is_some_and(|l| crate::group_roles::is_money(l.is_bank, l.is_od, l.is_cash))),
        None => Ok(false),
    }
}

/// One entry to push, with its voucher-type inputs, prepared while the DB lock
/// is held so the network loop below holds no lock across an await.
struct Pending {
    entry: LedgerEntryRow,
    debit_money: bool,
    credit_money: bool,
    /// A split entry's lines (empty otherwise).
    splits: Vec<SplitLine>,
}

/// Render an entry with its ledgers' **current** names from the live snapshot
/// (the stored names are display labels only).
fn render_live(p: &Pending, live: &LiveMasters) -> Result<vouchers::RenderedVoucher> {
    // Tally refuses a voucher dated before the company's books begin.
    if let Some(problem) = live.company.date_problem(p.entry.entry_date) {
        return Err(Error::InvalidInput(problem));
    }
    let mut entry = p.entry.clone();
    if !p.splits.is_empty() {
        let (guid, name, money) = if entry.debit_locked {
            (&entry.debit_ledger_guid, &mut entry.debit_ledger_name, p.debit_money)
        } else {
            (&entry.credit_ledger_guid, &mut entry.credit_ledger_name, p.credit_money)
        };
        let guid = guid.as_deref().filter(|g| !g.is_empty()).ok_or_else(|| {
            Error::InvalidInput(format!("entry {} has no bank ledger", p.entry.id))
        })?;
        *name = Some(live.ledger(guid)?.to_string());
        let mut lines = p.splits.clone();
        for l in &mut lines {
            l.ledger_name = live.ledger(&l.ledger_guid)?.to_string();
        }
        return vouchers::render_split_message(&entry, money, &lines);
    }
    for (guid, name) in [
        (&entry.debit_ledger_guid, &mut entry.debit_ledger_name),
        (&entry.credit_ledger_guid, &mut entry.credit_ledger_name),
    ] {
        let guid = guid.as_deref().filter(|g| !g.is_empty()).ok_or_else(|| {
            Error::InvalidInput(format!("entry {} is not fully classified", p.entry.id))
        })?;
        *name = Some(live.ledger(guid)?.to_string());
    }
    vouchers::render_tally_message(&entry, p.debit_money, p.credit_money)
}

/// Create vouchers in Tally for every ready entry on/before `cutoff`,
/// chronologically — for one `company` (GUID), or every company when `None`.
/// Refuses to start while any in-scope entry (of that company) is unclassified
/// or still a potential transfer (the UI gates this too). Reports a per-entry
/// outcome; failures are logged and skipped, not fatal, so a partial Tally
/// outage doesn't lose the entries that did succeed.
#[tauri::command]
pub async fn push_vouchers(
    state: State<'_, AppState>,
    cutoff: NaiveDate,
    company: Option<String>,
    accept_uncovered: Option<Vec<String>>,
) -> Result<Vec<VoucherResult>> {
    let r = push_vouchers_run(state, cutoff, company, accept_uncovered.unwrap_or_default()).await;
    crate::telemetry::capture(match &r {
        Ok(v) => crate::telemetry::push_done(
            "bank",
            v.iter().filter(|x| x.ok).count() as i64,
            v.iter().filter(|x| !x.ok).count() as i64,
        ),
        Err(e) => crate::telemetry::push_failed("bank", crate::telemetry::ErrorKind::of(e)),
    });
    r
}

async fn push_vouchers_run(
    state: State<'_, AppState>,
    cutoff: NaiveDate,
    company: Option<String>,
    accept_uncovered: Vec<String>,
) -> Result<Vec<VoucherResult>> {
    let company = company.as_deref().filter(|c| !c.is_empty());
    // 1. Validate + snapshot under a brief lock; never hold it across the network.
    let pending: Vec<Pending> = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before pushing".into()))?;

        let (incomplete, potential) = store::push_blockers(conn, Some(cutoff), company)?;
        if incomplete > 0 || potential > 0 {
            return Err(Error::InvalidInput(format!(
                "cannot push: {incomplete} unclassified and {potential} unresolved transfer \
                 entr(y/ies) up to {cutoff} must be completed first"
            )));
        }
        let to_review = store::unreviewed_in_scope(conn, Some(cutoff))?
            .into_iter()
            .filter(|u| company.map_or(true, |c| c == u.1))
            .count();
        if to_review > 0 {
            return Err(Error::InvalidInput(format!(
                "cannot push: {to_review} entr(y/ies) up to {cutoff} are still to review on Classify Bank"
            )));
        }

        // Month-close check: an account in scope whose statements don't cover
        // the cutoff pushes only once the user has said so for that account.
        let summary = store::push_summary(conn, Some(cutoff))?;
        let unasked: Vec<String> = summary
            .uncovered
            .iter()
            .filter(|u| company.map_or(true, |c| c == u.company))
            .filter(|u| !accept_uncovered.contains(&u.ledger_guid))
            .map(|u| u.ledger_name.clone())
            .collect();
        if !unasked.is_empty() {
            return Err(Error::InvalidInput(format!(
                "cannot push: the statements of {} don't cover {cutoff}; confirm to push anyway",
                unasked.join(", ")
            )));
        }

        let entries = store::entries_to_push(conn, Some(cutoff), company)?;
        let mut pending = Vec::with_capacity(entries.len());
        for entry in entries {
            // The voucher type depends on both ledgers' group roles.
            let debit_money = ledger_is_money(conn, entry.debit_ledger_guid.as_deref())?;
            let credit_money = ledger_is_money(conn, entry.credit_ledger_guid.as_deref())?;
            let splits = if entry.split_count > 0 { crate::db::split::split_lines(conn, entry.id)? } else { Vec::new() };
            pending.push(Pending { entry, debit_money, credit_money, splits });
        }
        pending
    };

    // 2. Re-fetch each company's current name + ledger names live from Tally,
    //    once per company per push, and refresh the cache with them.
    let mut live: HashMap<String, std::result::Result<LiveMasters, String>> = HashMap::new();
    for p in &pending {
        if live.contains_key(&p.entry.company) {
            continue;
        }
        let snapshot = state.tally.live_masters(&p.entry.company, MasterSet::LEDGERS).await;
        if let Ok(snap) = &snapshot {
            let guard = state.db.lock().unwrap();
            if let Some(conn) = guard.as_ref() {
                cache::upsert_companies(conn, &[crate::models::TallyCompany {
                    guid: snap.company.guid.clone(),
                    name: snap.company.name.clone(),
                }])?;
                cache::upsert_ledgers(conn, &snap.company.guid, &snap.ledger_list)?;
            }
        }
        live.insert(p.entry.company.clone(), snapshot.map_err(|e| e.to_string()));
    }

    // 3. Post one at a time, in chronological order, acknowledging each
    //    immediately (durable per entry).
    let mut results = Vec::with_capacity(pending.len());
    for p in pending {
        let entry_id = p.entry.id;
        let rendered = match live.get(&p.entry.company) {
            Some(Ok(snap)) => render_live(&p, snap).map(|r| (snap, r)).map_err(|e| e.to_string()),
            Some(Err(e)) => Err(e.clone()),
            None => Err("company not resolved".into()),
        };
        let (snap, rendered) = match rendered {
            Ok(x) => x,
            Err(error) => {
                results.push(VoucherResult { entry_id, ok: false, tally_response: None, error: Some(error) });
                continue;
            }
        };
        let p = Rendered { entry_id, message: rendered.message, remote_id: rendered.remote_id };
        let outcome = state.tally.push_voucher(&snap.company, &p.message).await;
        let result = match outcome {
            Ok(body) => {
                let parsed = xml::parse_voucher_response(&body);
                let guard = state.db.lock().unwrap();
                let conn = guard
                    .as_ref()
                    .ok_or_else(|| Error::Auth("database is locked".into()))?;
                match parsed {
                    Ok(()) => {
                        store::mark_voucher_pushed(conn, p.entry_id, &p.remote_id)?;
                        store::log_voucher(conn, p.entry_id, &p.message, Some(&body), true)?;
                        VoucherResult {
                            entry_id: p.entry_id,
                            ok: true,
                            tally_response: Some(body),
                            error: None,
                        }
                    }
                    Err(e) => {
                        store::log_voucher(conn, p.entry_id, &p.message, Some(&body), false)?;
                        VoucherResult {
                            entry_id: p.entry_id,
                            ok: false,
                            tally_response: Some(body),
                            error: Some(e.to_string()),
                        }
                    }
                }
            }
            Err(e) => {
                let guard = state.db.lock().unwrap();
                let conn = guard
                    .as_ref()
                    .ok_or_else(|| Error::Auth("database is locked".into()))?;
                store::log_voucher(conn, p.entry_id, &p.message, None, false)?;
                VoucherResult {
                    entry_id: p.entry_id,
                    ok: false,
                    tally_response: None,
                    error: Some(e.to_string()),
                }
            }
        };
        results.push(result);
    }

    Ok(results)
}

/// A voucher rendered with live names, ready to post.
struct Rendered {
    entry_id: i64,
    message: String,
    remote_id: String,
}
