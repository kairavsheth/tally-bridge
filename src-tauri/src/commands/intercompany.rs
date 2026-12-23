//! Intercompany / family-loan / add-on-card account linking.
//!
//! A link couples one company's "Family Loans"/"Add-on Cards" ledger with
//! its counterpart in another company, **within the same group** — a Family
//! Loans ledger can only link to another Family Loans ledger, likewise for
//! Add-on Cards — or two ordinary **income / expense** heads (e.g. pocket
//! money: the parent's expense ↔ the child's income), which then become pair
//! ledgers for fund transfers / cross-postings (`cache::mark_linked_heads`). A ledger may be on only one link at a time. Saving and
//! deleting push the LINKEDCOMPANY/LINKEDLEDGER UDFs (see `tally::xml`) —
//! holding the counterpart's company and ledger **GUIDs**, so a rename never
//! breaks a link — to both ledgers in Tally on a best-effort basis — the local `intercompany_links` row is
//! always the one the Settings UI trusts; a push failure is surfaced via
//! `sync_warning` rather than blocking the save (same offline-friendly
//! posture as the rest of the ledger cache).

use tauri::State;

use chrono::Local;

use crate::db::{self, cache, intercompany as store};
use crate::error::{Error, Result};
use crate::intercompany;
use crate::models::{
    BalanceStatus, IntercompanyBalance, IntercompanyBalanceReport, IntercompanyLink, IntercompanyLinkInput,
    IntercompanyScan, LinkGroupKind, TallyLedger,
};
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

    let mut input = input;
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
        // Display labels come from the cache by GUID, not from the caller.
        if let Some(name) = cache::ledger_name(conn, &input.ledger_a_guid)? {
            input.ledger_a_name = name;
        }
        if let Some(name) = cache::ledger_name(conn, &input.ledger_b_guid)? {
            input.ledger_b_name = name;
        }
        if group_kind_a != group_kind_b {
            return Err(Error::InvalidInput(
                "both ledgers must be of the same kind: two Family Loans ledgers, two Add-on Cards ledgers, \
                 or two income / expense heads"
                    .into(),
            ));
        }
        (group_kind_a, group_kind_b)
    };

    let push_a = state
        .tally
        .alter_ledger_link(
            &input.company_a,
            &input.ledger_a_guid,
            Some((&input.company_b, &input.ledger_b_guid)),
        )
        .await;
    let push_b = state
        .tally
        .alter_ledger_link(
            &input.company_b,
            &input.ledger_b_guid,
            Some((&input.company_a, &input.ledger_a_guid)),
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
    cache::mark_linked_heads(conn)?;
    link.sync_warning = sync_warning;
    Ok(link)
}

#[tauri::command]
pub async fn delete_intercompany_link(state: State<'_, AppState>, id: i64) -> Result<()> {
    let existing = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        if let Some(link) = store::get(conn, id)? {
            // An income / expense head stops being a pair ledger once unlinked,
            // so transfers still booked through it would lose their pair side.
            if link.group_kind_a == LinkGroupKind::IncomeExpense {
                let used = store::unpushed_pair_uses(conn, &[&link.ledger_a_guid, &link.ledger_b_guid])?;
                if used > 0 {
                    return Err(Error::InvalidInput(format!(
                        "{used} unpushed fund transfer / cross-posting entr{} still book through this link; \
                         convert them to regular entries first",
                        if used == 1 { "y" } else { "ies" }
                    )));
                }
            }
        }
        let existing = store::delete(conn, id)?;
        cache::mark_linked_heads(conn)?;
        existing
    };
    let Some(link) = existing else {
        return Ok(());
    };

    // Best-effort: clear the UDFs in Tally too. Failure doesn't block the
    // local delete (mirrors the cache's offline-tolerant posture).
    let _ = state.tally.alter_ledger_link(&link.company_a, &link.ledger_a_guid, None).await;
    let _ = state.tally.alter_ledger_link(&link.company_b, &link.ledger_b_guid, None).await;
    Ok(())
}

/// Name the add-on holder's side of an add-on card link (`child_company`)
/// and its parent card ledger — a card ledger of the **other** company; the
/// child ledger's PARENTCARDLEDGER UDF is written in Tally (best effort, like
/// the link UDFs: a failure keeps the local choice and is reported). `None`
/// clears it. An expense report of the add-on holder then matches entries
/// imported in the parent card's statement.
#[tauri::command]
pub async fn set_addon_parent_card(
    state: State<'_, AppState>,
    link_id: i64,
    child_company: Option<String>,
    parent_card_guid: Option<String>,
) -> Result<IntercompanyLink> {
    let (link, parent) = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        let link = store::get(conn, link_id)?.ok_or_else(|| Error::InvalidInput("link not found".into()))?;
        if link.group_kind_a != LinkGroupKind::AddonCard {
            return Err(Error::InvalidInput("only an add-on card link has a parent card".into()));
        }
        let parent = match (child_company.as_deref(), parent_card_guid.as_deref().filter(|g| !g.is_empty())) {
            (Some(child), Some(guid)) => {
                let other = if child == link.company_a {
                    &link.company_b
                } else if child == link.company_b {
                    &link.company_a
                } else {
                    return Err(Error::InvalidInput("the add-on side must be one of the link's companies".into()));
                };
                let (company, name, is_bank): (String, String, bool) = conn
                    .query_row("SELECT company, name, is_bank FROM tally_ledgers WHERE guid = ?1", [guid], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
                    })
                    .map_err(|_| Error::InvalidInput("the parent card ledger is not in the cache; refresh ledgers".into()))?;
                if &company != other || !is_bank {
                    return Err(Error::InvalidInput(
                        "the parent card must be a bank / card ledger of the other company".into(),
                    ));
                }
                Some((guid.to_string(), name))
            }
            (None, None) | (Some(_), None) => None,
            (None, Some(_)) => return Err(Error::InvalidInput("choose which side holds the add-on card".into())),
        };
        (link, parent)
    };
    let child = parent.as_ref().and(child_company.clone());
    // The child ledger carries the UDF; the other side's is cleared.
    let mut warning = None;
    for (company, guid) in [(&link.company_a, &link.ledger_a_guid), (&link.company_b, &link.ledger_b_guid)] {
        let value = (child.as_deref() == Some(company.as_str())).then(|| parent.as_ref().map(|p| p.0.as_str())).flatten();
        if let Err(e) = state.tally.alter_ledger_parent_card(company, guid, value).await {
            warning.get_or_insert(format!("Could not update the parent card in Tally: {e}"));
        }
    }
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    store::set_parent_card(conn, link_id, child.as_deref(), parent.as_ref().map(|(g, n)| (g.as_str(), n.as_str())))?;
    let mut out = store::get(conn, link_id)?.expect("exists");
    out.sync_warning = warning;
    Ok(out)
}

/// Setting recording when every company combination was last scanned for
/// links Tally already records — absent ⇒ the first-run scan is still due.
pub const SCANNED_AT_KEY: &str = "intercompany.scannedAt";
/// Setting holding the last `IntercompanyBalanceReport` (JSON).
pub const LAST_CHECK_KEY: &str = "intercompany.lastBalanceCheck";

/// Scan **every combination** of companies for LINKEDCOMPANY/LINKEDLEDGER
/// UDFs that already point at each other (by GUID) but aren't tracked locally
/// yet, and record them. Only reciprocal pairs are imported — a one-sided UDF
/// is left alone rather than guessed at. Runs automatically on first unlock
/// (the frontend checks `SCANNED_AT_KEY`; it is only written by a scan that
/// reached Tally for every company) and on demand from Settings.
#[tauri::command]
pub async fn scan_intercompany_links(state: State<'_, AppState>) -> Result<IntercompanyScan> {
    let companies = super::tally::fetch_companies(state.clone(), true).await?;
    let mut warnings: Vec<String> = companies.warning.into_iter().collect();

    // Live ledgers (fresh UDFs) per company, cached ledgers when Tally is down.
    let mut ledgers = Vec::new();
    for c in &companies.companies {
        match super::tally::fetch_ledgers(state.clone(), c.guid.clone(), false, true).await {
            Ok(list) => {
                if let Some(w) = list.warning {
                    warnings.push(format!("{}: {w}", c.name));
                }
                ledgers.push((c.guid.clone(), list.ledgers));
            }
            Err(e) => warnings.push(format!("{}: {e}", c.name)),
        }
    }

    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    let mut discovered = Vec::new();
    for found in intercompany::reciprocal_links(&ledgers) {
        if store::ledger_already_linked(conn, &found.ledger_a_guid)?
            || store::ledger_already_linked(conn, &found.ledger_b_guid)?
        {
            continue;
        }
        let input = IntercompanyLinkInput {
            company_a: found.company_a,
            ledger_a_guid: found.ledger_a_guid,
            ledger_a_name: found.ledger_a_name,
            company_b: found.company_b,
            ledger_b_guid: found.ledger_b_guid,
            ledger_b_name: found.ledger_b_name,
        };
        discovered.push(store::insert(conn, &input, found.kind, found.kind, true)?);
    }
    cache::mark_linked_heads(conn)?;
    // Parent cards Tally already records on add-on ledgers.
    store::adopt_parent_cards(conn)?;
    // A scan that had to fall back to cached data (Tally unreachable) stays
    // due, so the first-run scan retries on the next unlock.
    if warnings.is_empty() {
        db::store::set_setting(conn, SCANNED_AT_KEY, &Local::now().naive_local().to_string())?;
    }
    Ok(IntercompanyScan { discovered, companies_scanned: ledgers.len(), warnings })
}

/// Check that both sides of every link carry equal and opposite balances in
/// Tally (live, falling back to the cache with a warning), net of the app's
/// pending entries. The report is kept in `settings` for the alert banner.
#[tauri::command]
pub async fn check_intercompany_balances(state: State<'_, AppState>) -> Result<IntercompanyBalanceReport> {
    let links = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        store::list(conn)?
    };

    let mut companies: Vec<&str> = links.iter().flat_map(|l| [l.company_a.as_str(), l.company_b.as_str()]).collect();
    companies.sort_unstable();
    companies.dedup();
    let mut warnings = Vec::new();
    for company in companies {
        // Never hold the DB lock across the await.
        let fetched = state.tally.fetch_ledgers(company).await;
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        match fetched {
            Ok(fresh) => cache::upsert_ledgers(conn, company, &fresh)?,
            Err(e) => warnings.push(format!(
                "{}: Tally is unreachable ({e}); compared cached balances.",
                cache::company_label(conn, company)
            )),
        }
    }

    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    let closing = |guid: &str| -> Result<Option<i64>> {
        Ok(cache::ledger_by_guid(conn, guid)?.and_then(|l| l.closing_balance))
    };
    let mut balances = Vec::with_capacity(links.len());
    for l in links {
        let (balance_a, balance_b) = (closing(&l.ledger_a_guid)?, closing(&l.ledger_b_guid)?);
        let pending_a = store::pending_net(conn, &l.ledger_a_guid)?;
        let pending_b = store::pending_net(conn, &l.ledger_b_guid)?;
        let cmp = intercompany::compare_balances(balance_a, balance_b, pending_a, pending_b);
        balances.push(IntercompanyBalance {
            link_id: l.id,
            company_a: l.company_a,
            ledger_a_name: l.ledger_a_name,
            company_b: l.company_b,
            ledger_b_name: l.ledger_b_name,
            balance_a,
            balance_b,
            pending_a,
            pending_b,
            difference: cmp.difference,
            projected_difference: cmp.projected_difference,
            status: cmp.status,
        });
    }
    let report = IntercompanyBalanceReport {
        checked_at: Local::now().naive_local(),
        mismatches: balances.iter().filter(|b| b.status == BalanceStatus::Mismatch).count(),
        balances,
        warnings,
    };
    let json = serde_json::to_string(&report).map_err(|e| Error::InvalidInput(e.to_string()))?;
    db::store::set_setting(conn, LAST_CHECK_KEY, &json)?;
    Ok(report)
}

/// The last stored balance report, if any check has run.
#[tauri::command]
pub async fn last_intercompany_balance_check(
    state: State<'_, AppState>,
) -> Result<Option<IntercompanyBalanceReport>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    Ok(db::store::get_setting(conn, LAST_CHECK_KEY)?.and_then(|s| serde_json::from_str(&s).ok()))
}

fn linkable_group(conn: &rusqlite::Connection, guid: &str) -> Result<LinkGroupKind> {
    let ledger: TallyLedger = cache::ledger_by_guid(conn, guid)?
        .ok_or_else(|| Error::InvalidInput("ledger not found in cache; refresh and retry".into()))?;
    intercompany::link_kind(&ledger).ok_or_else(|| {
        Error::InvalidInput(format!(
            "{} is a bank or cash ledger; only Family Loans / Add-on Cards ledgers or income / expense heads can be linked",
            ledger.name
        ))
    })
}
