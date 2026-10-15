//! Push-to-Tally commands: the home/summary status and the chronological,
//! resumable voucher creation.
//!
//! The push posts **one voucher per envelope**, in date order, and writes the
//! per-entry acknowledgment (`tally_voucher_id` + `voucher_log`) immediately
//! after each success — so a crash mid-run never re-creates earlier vouchers,
//! and a re-run skips everything already pushed.

use chrono::NaiveDate;
use tauri::State;

use crate::db::{cache, store};
use crate::error::{Error, Result};
use crate::models::{PushSummary, VoucherResult};
use crate::state::AppState;
use crate::tally::xml;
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

/// Whether a ledger is "money" (cash, or a non-OD bank) per its cached group
/// roles — the voucher-type input. Unknown ledgers are not money.
fn ledger_is_money(conn: &rusqlite::Connection, guid: Option<&str>) -> Result<bool> {
    match guid {
        Some(g) => Ok(cache::ledger_by_guid(conn, g)?
            .is_some_and(|l| crate::group_roles::is_money(l.is_bank, l.is_od, l.is_cash))),
        None => Ok(false),
    }
}

/// One voucher to create, prepared while the DB lock is held so the network
/// loop below holds no lock across an await.
struct Pending {
    entry_id: i64,
    company: String,
    message: String,
    remote_id: String,
}

/// Create vouchers in Tally for every ready entry on/before `cutoff`,
/// chronologically. Refuses to start while any in-scope entry is unclassified
/// or still a potential transfer (the UI gates this too). Reports a per-entry
/// outcome; failures are logged and skipped, not fatal, so a partial Tally
/// outage doesn't lose the entries that did succeed.
#[tauri::command]
pub async fn push_vouchers(
    state: State<'_, AppState>,
    cutoff: NaiveDate,
) -> Result<Vec<VoucherResult>> {
    // 1. Validate + render under a brief lock; never hold it across the network.
    let pending: Vec<Pending> = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before pushing".into()))?;

        let (incomplete, potential) = store::push_blockers(conn, Some(cutoff))?;
        if incomplete > 0 || potential > 0 {
            return Err(Error::InvalidInput(format!(
                "cannot push: {incomplete} unclassified and {potential} unresolved transfer \
                 entr(y/ies) up to {cutoff} must be completed first"
            )));
        }

        let entries = store::entries_to_push(conn, Some(cutoff))?;
        let mut pending = Vec::with_capacity(entries.len());
        for e in &entries {
            // The voucher type depends on both ledgers' group roles.
            let debit_money = ledger_is_money(conn, e.debit_ledger_guid.as_deref())?;
            let credit_money = ledger_is_money(conn, e.credit_ledger_guid.as_deref())?;
            let rendered = vouchers::render_tally_message(e, debit_money, credit_money)?;
            pending.push(Pending {
                entry_id: e.id,
                company: e.company.clone(),
                message: rendered.message,
                remote_id: rendered.remote_id,
            });
        }
        pending
    };

    // 2. Post one at a time, in chronological order, acknowledging each
    //    immediately (durable per entry).
    let mut results = Vec::with_capacity(pending.len());
    for p in pending {
        let outcome = state.tally.push_voucher(&p.company, &p.message).await;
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
