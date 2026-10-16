//! Tally master commands: companies, ledgers, stock items, godowns — each
//! master tagged with the group roles it plays (see `group_roles`).
//!
//! Masters are served from the encrypted-DB cache and refreshed from Tally on
//! demand or when stale (TTL). If Tally is unreachable the cache is still
//! served, flagged stale with a warning. Ledgers are always keyed by GUID.

use chrono::NaiveDateTime;
use tauri::State;

use crate::db::{
    cache::{self, DEFAULT_TTL_SECS},
    store,
};
use crate::error::{Error, Result};
use crate::group_roles::RoleKind;
use crate::models::{
    CompanyList, LedgerList, TallyCompany, TallyConnection, TallyLedger, TallyMasterList,
    TallyMasterRef,
};
use crate::state::AppState;
use crate::tally::TallyClient;

#[tauri::command]
pub async fn tally_ping(state: State<'_, AppState>) -> Result<bool> {
    Ok(state.tally.ping().await)
}

/// The saved Tally connection (host + port), defaults applied when unset.
#[tauri::command]
pub async fn get_tally_connection(state: State<'_, AppState>) -> Result<TallyConnection> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked".into()))?;
    let host = store::get_setting(conn, TallyClient::HOST_SETTING_KEY)?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| TallyClient::DEFAULT_HOST.to_string());
    let port = store::get_setting(conn, TallyClient::PORT_SETTING_KEY)?
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| TallyClient::DEFAULT_PORT.to_string());
    Ok(TallyConnection { host, port })
}

/// Persist the Tally connection (host + port) and apply it to the live client
/// so subsequent requests hit the new endpoint immediately.
#[tauri::command]
pub async fn set_tally_connection(
    state: State<'_, AppState>,
    host: String,
    port: String,
) -> Result<()> {
    {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked".into()))?;
        store::set_setting(conn, TallyClient::HOST_SETTING_KEY, host.trim())?;
        store::set_setting(conn, TallyClient::PORT_SETTING_KEY, port.trim())?;
    }
    state
        .tally
        .set_endpoint(TallyClient::build_endpoint(&host, &port));
    Ok(())
}

/// Load the saved host/port from the (unlocked) DB and apply it to the live
/// client. Called right after unlock/setup so the endpoint matches settings.
pub fn apply_tally_endpoint(state: &AppState) -> Result<()> {
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        let host = store::get_setting(conn, TallyClient::HOST_SETTING_KEY)?.unwrap_or_default();
        let port = store::get_setting(conn, TallyClient::PORT_SETTING_KEY)?.unwrap_or_default();
        state
            .tally
            .set_endpoint(TallyClient::build_endpoint(&host, &port));
        // Last known company names, for messages about a company not open in
        // Tally (never used to address one — that is always resolved live).
        state.tally.seed_company_names(&cache::read_companies(conn)?.0);
    }
    Ok(())
}

/// Companies, from cache unless `refresh` (or the cache is stale/empty).
#[tauri::command]
pub async fn fetch_companies(state: State<'_, AppState>, refresh: bool) -> Result<CompanyList> {
    let cached = read_cached_companies(&state)?;
    let (cache_vec, fetched_at) = cached.unwrap_or((Vec::new(), None));
    let stale = cache::is_stale(fetched_at, DEFAULT_TTL_SECS);

    if !refresh && !cache_vec.is_empty() && !stale {
        return Ok(CompanyList {
            companies: cache_vec,
            stale: false,
            from_cache: true,
            fetched_at,
            warning: None,
        });
    }

    match state.tally.fetch_companies().await {
        Ok(fresh) => {
            write_cached_companies(&state, &fresh)?;
            Ok(CompanyList {
                companies: fresh,
                stale: false,
                from_cache: false,
                fetched_at: Some(now()),
                warning: None,
            })
        }
        Err(e) => {
            if cache_vec.is_empty() {
                Err(Error::Tally(format!(
                    "Tally is unreachable and no cached companies are available: {e}"
                )))
            } else {
                Ok(CompanyList {
                    companies: cache_vec,
                    stale: true,
                    from_cache: true,
                    fetched_at,
                    warning: Some(format!("Tally unreachable ({e}); showing cached data")),
                })
            }
        }
    }
}

/// Ledgers for a company. `bank_only` filters to the Bank / Bank-OD roles.
/// Each ledger carries the group roles it plays (Settings → Tally groups);
/// the account groups are refreshed with the ledgers so a role picked at a
/// group covers its subgroups.
#[tauri::command]
pub async fn fetch_ledgers(
    state: State<'_, AppState>,
    company: String,
    bank_only: bool,
    refresh: bool,
) -> Result<LedgerList> {
    let cached = read_cached_ledgers(&state, &company, bank_only)?;
    let (cache_vec, fetched_at) = cached.unwrap_or((Vec::new(), None));
    let stale = cache::is_stale(fetched_at, DEFAULT_TTL_SECS);
    let active_roles = active_roles(&state, RoleKind::Ledger)?;

    if !refresh && !cache_vec.is_empty() && !stale {
        return Ok(LedgerList {
            ledgers: cache_vec,
            active_roles,
            stale: false,
            from_cache: true,
            fetched_at,
            warning: None,
        });
    }

    match state.tally.fetch_ledgers(&company).await {
        Ok(fresh) => {
            // Groups first, so the ledgers are classified against the new tree.
            // A failed group fetch keeps the old tree (immediate parents still
            // classify).
            if let Ok(groups) = state.tally.fetch_account_groups(&company).await {
                write_cached_groups(state.inner(), &company, RoleKind::Ledger, &groups)?;
            }
            write_cached_ledgers(&state, &company, &fresh)?;
            // Re-read: roles/flags are derived by the cache.
            let (ledgers, _) = read_cached_ledgers(&state, &company, bank_only)?.unwrap_or_default();
            Ok(LedgerList {
                ledgers,
                active_roles,
                stale: false,
                from_cache: false,
                fetched_at: Some(now()),
                warning: None,
            })
        }
        Err(e) => {
            if cache_vec.is_empty() {
                Err(Error::Tally(format!(
                    "Tally is unreachable and no cached ledgers are available: {e}"
                )))
            } else {
                Ok(LedgerList {
                    ledgers: cache_vec,
                    active_roles,
                    stale: true,
                    from_cache: true,
                    fetched_at,
                    warning: Some(format!("Tally unreachable ({e}); showing cached data")),
                })
            }
        }
    }
}

/// Stock items of a company (name-keyed; trade-import stock item picker).
#[tauri::command]
pub async fn fetch_stock_items(
    state: State<'_, AppState>,
    company: String,
    refresh: bool,
) -> Result<TallyMasterList> {
    fetch_masters(&state, &company, MasterKind::StockItems, refresh, "stock items").await
}

/// Godowns of a company — the brokers/demat accounts holdings sit in.
#[tauri::command]
pub async fn fetch_godowns(
    state: State<'_, AppState>,
    company: String,
    refresh: bool,
) -> Result<TallyMasterList> {
    fetch_masters(&state, &company, MasterKind::Godowns, refresh, "godowns").await
}

#[derive(Clone, Copy)]
enum MasterKind {
    StockItems,
    Godowns,
}

/// The cache-or-fetch dance shared by both master kinds (same policy as
/// companies/ledgers: fresh cache wins, else fetch, else stale cache + warn).
/// Stock items come with their stock groups (roles: Shares / ETF).
async fn fetch_masters(
    state: &State<'_, AppState>,
    company: &str,
    kind: MasterKind,
    refresh: bool,
    label: &str,
) -> Result<TallyMasterList> {
    let cached = read_cached_masters(state, company, kind)?;
    let (cache_vec, fetched_at) = cached.unwrap_or((Vec::new(), None));
    let stale = cache::is_stale(fetched_at, DEFAULT_TTL_SECS);
    let active_roles = match kind {
        MasterKind::StockItems => active_roles(state, RoleKind::Stock)?,
        MasterKind::Godowns => Vec::new(),
    };

    if !refresh && !cache_vec.is_empty() && !stale {
        return Ok(TallyMasterList {
            items: cache_vec,
            active_roles,
            stale: false,
            from_cache: true,
            fetched_at,
            warning: None,
        });
    }

    let fresh = match kind {
        MasterKind::StockItems => state.tally.fetch_stock_items(company).await,
        MasterKind::Godowns => state.tally.fetch_godowns(company).await,
    };
    match fresh {
        Ok(fresh) => {
            if matches!(kind, MasterKind::StockItems) {
                if let Ok(groups) = state.tally.fetch_stock_groups(company).await {
                    write_cached_groups(state.inner(), company, RoleKind::Stock, &groups)?;
                }
            }
            write_cached_masters(state, company, kind, &fresh)?;
            let (items, _) = read_cached_masters(state, company, kind)?.unwrap_or_default();
            Ok(TallyMasterList {
                items,
                active_roles,
                stale: false,
                from_cache: false,
                fetched_at: Some(now()),
                warning: None,
            })
        }
        Err(e) => {
            if cache_vec.is_empty() {
                Err(Error::Tally(format!(
                    "Tally is unreachable and no cached {label} are available: {e}"
                )))
            } else {
                Ok(TallyMasterList {
                    items: cache_vec,
                    active_roles,
                    stale: true,
                    from_cache: true,
                    fetched_at,
                    warning: Some(format!("Tally unreachable ({e}); showing cached data")),
                })
            }
        }
    }
}

/// The group roles that filter pickers of this kind (configured or guessed).
fn active_roles(state: &State<'_, AppState>, kind: RoleKind) -> Result<Vec<String>> {
    let guard = state.db.lock().unwrap();
    match guard.as_ref() {
        Some(conn) => Ok(cache::load_group_roles(conn)?.active_roles(kind)),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn write_cached_groups(
    state: &AppState,
    company: &str,
    kind: RoleKind,
    groups: &[TallyMasterRef],
) -> Result<()> {
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        cache::upsert_groups(conn, company, kind, groups)?;
    }
    Ok(())
}

// --- cache access (lock held only briefly, never across an await) ----------

fn read_cached_companies(
    state: &State<'_, AppState>,
) -> Result<Option<(Vec<TallyCompany>, Option<NaiveDateTime>)>> {
    let guard = state.db.lock().unwrap();
    match guard.as_ref() {
        Some(conn) => Ok(Some(cache::read_companies(conn)?)),
        None => Ok(None),
    }
}

fn write_cached_companies(state: &State<'_, AppState>, companies: &[TallyCompany]) -> Result<()> {
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        cache::upsert_companies(conn, companies)?;
    }
    Ok(())
}

fn read_cached_ledgers(
    state: &State<'_, AppState>,
    company: &str,
    bank_only: bool,
) -> Result<Option<(Vec<TallyLedger>, Option<NaiveDateTime>)>> {
    let guard = state.db.lock().unwrap();
    match guard.as_ref() {
        Some(conn) => Ok(Some(cache::read_ledgers(conn, company, bank_only)?)),
        None => Ok(None),
    }
}

fn write_cached_ledgers(
    state: &State<'_, AppState>,
    company: &str,
    ledgers: &[TallyLedger],
) -> Result<()> {
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        cache::upsert_ledgers(conn, company, ledgers)?;
    }
    Ok(())
}

fn read_cached_masters(
    state: &State<'_, AppState>,
    company: &str,
    kind: MasterKind,
) -> Result<Option<(Vec<TallyMasterRef>, Option<NaiveDateTime>)>> {
    let guard = state.db.lock().unwrap();
    match guard.as_ref() {
        Some(conn) => Ok(Some(match kind {
            MasterKind::StockItems => cache::read_stock_items(conn, company)?,
            MasterKind::Godowns => cache::read_godowns(conn, company)?,
        })),
        None => Ok(None),
    }
}

fn write_cached_masters(
    state: &State<'_, AppState>,
    company: &str,
    kind: MasterKind,
    items: &[TallyMasterRef],
) -> Result<()> {
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        match kind {
            MasterKind::StockItems => cache::upsert_stock_items(conn, company, items)?,
            MasterKind::Godowns => cache::upsert_godowns(conn, company, items)?,
        }
    }
    Ok(())
}

fn now() -> NaiveDateTime {
    chrono::Utc::now().naive_utc()
}
