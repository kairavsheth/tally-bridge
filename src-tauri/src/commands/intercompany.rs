//! Intercompany / family-loan / add-on-card account linking.
//!
//! A link couples one company's "Family Loans"/"Add-on Cards" ledger with
//! its counterpart in another company, **within the same group** — a Family
//! Loans ledger can only link to another Family Loans ledger, likewise for
//! Add-on Cards. A ledger may be on only one link at a time. Saving and
//! deleting push the
//! LINKEDCOMPANY/LINKEDLEDGER UDFs (see `tally::xml`) to both ledgers in
//! Tally on a best-effort basis — the local `intercompany_links` row is
//! always the one the Settings UI trusts; a push failure is surfaced via
//! `sync_warning` rather than blocking the save (same offline-friendly
//! posture as the rest of the ledger cache).

use tauri::State;

use crate::db::{cache, intercompany as store};
use crate::error::{Error, Result};
use crate::models::{IntercompanyLink, IntercompanyLinkInput, LinkGroupKind, TallyLedger};
use crate::state::AppState;

#[tauri::command]
pub async fn list_intercompany_links(state: State<'_, AppState>) -> Result<Vec<IntercompanyLink>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    store::list(conn)
}

#[tauri::command]
pub async fn save_intercompany_link(
    state: State<'_, AppState>,
    input: IntercompanyLinkInput,
) -> Result<IntercompanyLink> {
    if input.ledger_a_guid.is_empty() || input.ledger_b_guid.is_empty() {
        return Err(Error::InvalidInput("both ledgers are required".into()));
    }
    if input.ledger_a_guid == input.ledger_b_guid {
        return Err(Error::InvalidInput("a ledger cannot be linked to itself".into()));
    }

    let (group_kind_a, group_kind_b) = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        if store::ledger_already_linked(conn, &input.ledger_a_guid)?
            || store::ledger_already_linked(conn, &input.ledger_b_guid)?
        {
            return Err(Error::InvalidInput("one of these ledgers is already linked".into()));
        }
        let group_kind_a = linkable_group(conn, &input.ledger_a_guid)?;
        let group_kind_b = linkable_group(conn, &input.ledger_b_guid)?;
        if group_kind_a != group_kind_b {
            return Err(Error::InvalidInput(
                "both ledgers must be in the same group (Family Loans or Add-on Cards)".into(),
            ));
        }
        (group_kind_a, group_kind_b)
    };

    let push_a = state
        .tally
        .alter_ledger_link(
            &input.company_a,
            &input.ledger_a_name,
            &input.ledger_a_guid,
            &input.company_b,
            &input.ledger_b_name,
        )
        .await;
    let push_b = state
        .tally
        .alter_ledger_link(
            &input.company_b,
            &input.ledger_b_name,
            &input.ledger_b_guid,
            &input.company_a,
            &input.ledger_a_name,
        )
        .await;

    let sync_warning = match (&push_a, &push_b) {
        (Ok(()), Ok(())) => None,
        (Err(e), _) => Some(format!("Could not update {} in Tally: {e}", input.ledger_a_name)),
        (_, Err(e)) => Some(format!("Could not update {} in Tally: {e}", input.ledger_b_name)),
    };
    let synced_to_tally = sync_warning.is_none();

    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    let mut link = store::insert(conn, &input, group_kind_a, group_kind_b, synced_to_tally)?;
    link.sync_warning = sync_warning;
    Ok(link)
}

#[tauri::command]
pub async fn delete_intercompany_link(state: State<'_, AppState>, id: i64) -> Result<()> {
    let existing = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        store::delete(conn, id)?
    };
    let Some(link) = existing else {
        return Ok(());
    };

    // Best-effort: clear the UDFs in Tally too. Failure doesn't block the
    // local delete (mirrors the cache's offline-tolerant posture).
    let _ = state
        .tally
        .alter_ledger_link(&link.company_a, &link.ledger_a_name, &link.ledger_a_guid, "", "")
        .await;
    let _ = state
        .tally
        .alter_ledger_link(&link.company_b, &link.ledger_b_name, &link.ledger_b_guid, "", "")
        .await;
    Ok(())
}

/// Scan two companies' ledgers for LINKEDCOMPANY/LINKEDLEDGER UDFs that
/// already point at each other but aren't tracked locally yet, and record
/// them. A link is only imported when both sides reciprocally name each
/// other — a one-sided UDF is left alone rather than guessed at.
#[tauri::command]
pub async fn discover_intercompany_links(
    state: State<'_, AppState>,
    company_a: String,
    company_b: String,
) -> Result<Vec<IntercompanyLink>> {
    let ledgers_a = super::tally::fetch_ledgers(state.clone(), company_a.clone(), false, true).await?.ledgers;
    let ledgers_b = super::tally::fetch_ledgers(state.clone(), company_b.clone(), false, true).await?.ledgers;

    let mut discovered = Vec::new();
    for a in ledgers_a.iter().filter(|l| l.link_group.is_some()) {
        let (Some(linked_company), Some(linked_ledger)) = (&a.linked_company, &a.linked_ledger) else {
            continue;
        };
        if !linked_company.eq_ignore_ascii_case(company_b.trim()) {
            continue;
        }
        let Some(b) = ledgers_b
            .iter()
            .find(|l| l.link_group == a.link_group && l.name.eq_ignore_ascii_case(linked_ledger.trim()))
        else {
            continue;
        };
        let reciprocal = b
            .linked_company
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(company_a.trim()))
            && b.linked_ledger.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(a.name.trim()));
        if !reciprocal {
            continue;
        }

        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        if store::ledger_already_linked(conn, &a.guid)? || store::ledger_already_linked(conn, &b.guid)? {
            continue;
        }
        let input = IntercompanyLinkInput {
            company_a: company_a.clone(),
            ledger_a_guid: a.guid.clone(),
            ledger_a_name: a.name.clone(),
            company_b: company_b.clone(),
            ledger_b_guid: b.guid.clone(),
            ledger_b_name: b.name.clone(),
        };
        let link = store::insert(conn, &input, a.link_group.unwrap(), b.link_group.unwrap(), true)?;
        discovered.push(link);
    }
    Ok(discovered)
}

fn linkable_group(conn: &rusqlite::Connection, guid: &str) -> Result<LinkGroupKind> {
    let ledger: TallyLedger = cache::ledger_by_guid(conn, guid)?
        .ok_or_else(|| Error::InvalidInput("ledger not found in cache; refresh and retry".into()))?;
    ledger.link_group.ok_or_else(|| {
        Error::InvalidInput(format!(
            "{} is not in a Family Loans or Add-on Cards group",
            ledger.name
        ))
    })
}
