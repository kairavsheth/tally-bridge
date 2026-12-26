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
    CompanyChoices, CompanyList, LedgerList, TallyStatus, TallyCompany, TallyConnection, TallyLedger, TallyMasterList,
    TallyMasterRef,
};
use crate::state::AppState;
use crate::tally::{Probe, Startup};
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
        // The write guard first, and failing closed: an error further down
        // must never leave the test build unguarded.
        state.tally.set_write_guard(write_guard(crate::build_channel::is_test(), conn));
        let host = store::get_setting(conn, TallyClient::HOST_SETTING_KEY)?.unwrap_or_default();
        let port = store::get_setting(conn, TallyClient::PORT_SETTING_KEY)?.unwrap_or_default();
        state
            .tally
            .set_endpoint(TallyClient::build_endpoint(&host, &port));
        // Last known company names, for messages about a company not open in
        // Tally (never used to address one — that is always resolved live).
        state.tally.seed_company_names(&cache::read_all_company_names(conn)?);
    }
    Ok(())
}

/// Setting: the company GUIDs the **test build** may write to (JSON array).
pub const TEST_WRITE_COMPANIES_KEY: &str = "test.tallyWriteCompanies";

/// The write guard for this build: `None` in the real app; in the test build
/// the companies marked as test companies (none marked = no writes at all).
/// Never `None` in the test build: a setting it can't read allows nothing.
pub(crate) fn write_guard(is_test: bool, conn: &rusqlite::Connection) -> Option<std::collections::HashSet<String>> {
    if !is_test {
        return None;
    }
    Some(read_test_write_companies(conn).unwrap_or_default().into_iter().collect())
}

/// The guard a client starts with before any database is open: in the test
/// build, nothing may be written until the test companies are read.
pub(crate) fn startup_write_guard(is_test: bool) -> Option<std::collections::HashSet<String>> {
    is_test.then(Default::default)
}

fn read_test_write_companies(conn: &rusqlite::Connection) -> Result<Vec<String>> {
    Ok(store::get_setting(conn, TEST_WRITE_COMPANIES_KEY)?
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default())
}

/// Test build only: which companies it may write to.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestWriteCompanies {
    pub is_test_build: bool,
    pub companies: Vec<String>,
}

#[tauri::command]
pub fn test_write_companies(state: State<'_, AppState>) -> Result<TestWriteCompanies> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    Ok(TestWriteCompanies {
        is_test_build: crate::build_channel::is_test(),
        companies: read_test_write_companies(conn)?,
    })
}

/// Mark the companies the test build may write to (replaces the set). Refused
/// in the real app, which has no guard.
#[tauri::command]
pub fn set_test_write_companies(state: State<'_, AppState>, companies: Vec<String>) -> Result<TestWriteCompanies> {
    if !crate::build_channel::is_test() {
        return Err(Error::InvalidInput("only the test build has test companies".into()));
    }
    {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        store::set_setting(conn, TEST_WRITE_COMPANIES_KEY, &serde_json::to_string(&companies).map_err(|e| Error::InvalidInput(e.to_string()))?)?;
    }
    apply_tally_endpoint(state.inner())?;
    test_write_companies(state)
}

/// The **Tally Bridge** companies (the ones the user chose at setup / in
/// Settings → Companies — never every company open in Tally), from cache
/// unless `refresh` or the cache is stale. A refresh only re-reads their
/// current names; no company is ever added this way. Empty until set up.
#[tauri::command]
pub async fn fetch_companies(state: State<'_, AppState>, refresh: bool) -> Result<CompanyList> {
    let cached = read_cached_companies(&state)?;
    let (cache_vec, fetched_at) = cached.unwrap_or((Vec::new(), None));
    let stale = cache::is_stale(fetched_at, DEFAULT_TTL_SECS);

    if cache_vec.is_empty() || (!refresh && !stale) {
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
            let (companies, fetched_at) = read_cached_companies(&state)?.unwrap_or_default();
            Ok(CompanyList { companies, stale: false, from_cache: false, fetched_at, warning: None })
        }
        Err(e) => Ok(CompanyList {
            companies: cache_vec,
            stale: true,
            from_cache: true,
            fetched_at,
            warning: Some(format!("Tally unreachable ({e}); showing cached data")),
        }),
    }
}

/// Is Tally up, and is every Tally Bridge company open in it? With `launch`,
/// a Tally that isn't running is started (local endpoint) and waited for;
/// without it (background re-checks) nothing is launched. Never fails for a
/// Tally problem — that comes back as `state: "unreachable"` + a message.
#[tauri::command]
pub async fn tally_status(state: State<'_, AppState>, launch: bool) -> Result<TallyStatus> {
    let endpoint = state.tally.endpoint();
    let unreachable = |message: String| TallyStatus {
        state: "unreachable".into(),
        message: Some(message),
        endpoint: endpoint.clone(),
        ..Default::default()
    };
    let started = if launch {
        match state.tally.ensure_running().await {
            Ok(s) => s,
            Err(why) => return Ok(unreachable(why)),
        }
    } else {
        match state.tally.probe().await {
            Probe::Tally => Startup::Running,
            Probe::Down => return Ok(unreachable(format!("Tally isn't running (nothing answers at {endpoint})."))),
            Probe::Busy => {
                return Ok(unreachable("Tally is running but not responding — it may be showing a message.".into()))
            }
            Probe::Foreign => {
                return Ok(unreachable(format!("Something other than Tally is answering at {endpoint}.")))
            }
        }
    };
    let open = match state.tally.fetch_companies_no_launch().await {
        Ok(open) => open,
        Err(e) => return Ok(unreachable(format!("Tally answered but its company list couldn't be read: {e}"))),
    };
    write_cached_companies(&state, &open)?;
    let (bridge, _) = read_cached_companies(&state)?.unwrap_or_default();
    Ok(TallyStatus {
        state: if started == Startup::Launched { "launched" } else { "ready" }.into(),
        message: None,
        endpoint,
        missing: missing_companies(&bridge, &open),
        open_companies: open,
    })
}

/// Tally Bridge companies not among those open in Tally (by GUID).
fn missing_companies(bridge: &[TallyCompany], open: &[TallyCompany]) -> Vec<TallyCompany> {
    bridge.iter().filter(|b| !open.iter().any(|o| o.guid == b.guid)).cloned().collect()
}

/// For the company picker (setup / Settings → Companies): the companies open
/// in Tally right now (launching Tally if needed) and the current Bridge set.
#[tauri::command]
pub async fn company_choices(state: State<'_, AppState>) -> Result<CompanyChoices> {
    let (bridge, _) = read_cached_companies(&state)?
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    match state.tally.fetch_companies().await {
        Ok(open) => {
            write_cached_companies(&state, &open)?;
            let (bridge, _) = read_cached_companies(&state)?.unwrap_or_default();
            Ok(CompanyChoices { open, bridge, warning: None })
        }
        Err(e) => Ok(CompanyChoices { open: Vec::new(), bridge, warning: Some(e.to_string()) }),
    }
}

/// Replace the set of Tally Bridge companies (setup / Settings → Companies).
/// At least one is required. A removed company's data stays (with its name)
/// but it leaves every picker and is never fetched again until re-added.
#[tauri::command]
pub async fn set_bridge_companies(
    state: State<'_, AppState>,
    companies: Vec<TallyCompany>,
) -> Result<CompanyList> {
    let mut chosen: Vec<TallyCompany> = Vec::new();
    for c in companies {
        let (guid, name) = (c.guid.trim().to_string(), c.name.trim().to_string());
        if guid.is_empty() || name.is_empty() {
            return Err(Error::InvalidInput("a company needs its Tally GUID and name".into()));
        }
        if !chosen.iter().any(|x| x.guid == guid) {
            chosen.push(TallyCompany { guid, name });
        }
    }
    if chosen.is_empty() {
        return Err(Error::InvalidInput("choose at least one company for Tally Bridge".into()));
    }
    {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
        cache::set_bridge_companies(conn, &chosen)?;
    }
    state.tally.seed_company_names(&chosen);
    let (companies, fetched_at) = read_cached_companies(&state)?.unwrap_or_default();
    Ok(CompanyList { companies, stale: false, from_cache: true, fetched_at, warning: None })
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
        // Tally answered with an empty list. A company can genuinely have no
        // stock items / godowns, but an empty answer is also what a Tally that
        // didn't really answer looks like — so never present it as a plain
        // "no items", and never let it wipe a list we had before.
        Ok(fresh) if fresh.is_empty() => {
            let warning = Some(empty_list_warning(label, cache_vec.len()));
            if cache_vec.is_empty() {
                Ok(TallyMasterList {
                    items: Vec::new(),
                    active_roles,
                    stale: false,
                    from_cache: false,
                    fetched_at: Some(now()),
                    warning,
                })
            } else {
                Ok(TallyMasterList {
                    items: cache_vec,
                    active_roles,
                    stale: true,
                    from_cache: true,
                    fetched_at,
                    warning,
                })
            }
        }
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
            // A refusal (Tally answered, but not with a list) reads differently
            // from Tally not answering at all — and keeps its own wording
            // instead of a second "Tally rejected the request" prefix.
            let why = fetch_failure(&e);
            if cache_vec.is_empty() {
                Err(Error::Tally(format!("couldn't get the {label} from Tally, and none are cached: {why}")))
            } else {
                Ok(TallyMasterList {
                    items: cache_vec,
                    active_roles,
                    stale: true,
                    from_cache: true,
                    fetched_at,
                    warning: Some(format!("Couldn't refresh the {label} from Tally ({why}); showing cached data")),
                })
            }
        }
    }
}

/// Why a master fetch failed, in words: Tally's own refusal as it said it,
/// anything else (no connection, a timeout …) as the error reads.
fn fetch_failure(e: &Error) -> String {
    match e {
        Error::Tally(why) => why.clone(),
        other => other.to_string(),
    }
}

/// The warning for an empty stock-item / godown list from Tally. It can't
/// tell a real "none" from a reply that went wrong, so it says both.
/// `cached` = how many the app had cached before (kept and shown).
fn empty_list_warning(label: &str, cached: usize) -> String {
    if cached > 0 {
        format!(
            "Tally sent back no {label} for this company, though {cached} were there before. \
             Showing the earlier list. Check the company is open in Tally, then refresh (Ctrl+R)."
        )
    } else {
        format!(
            "Tally sent back no {label} for this company. If it does have {label}, Tally may not \
             have answered properly: check the company is open in Tally, then refresh (Ctrl+R)."
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_build_refuses_writes_when_its_settings_cant_be_read() {
        let client = TallyClient::new("http://localhost:9000");
        // Before any database: closed in the test build, open in the real app.
        client.set_write_guard(startup_write_guard(true));
        assert!(client.check_write("C").is_err());
        assert!(startup_write_guard(false).is_none());
        // No settings table at all: the read fails, nothing is allowed.
        let broken = rusqlite::Connection::open_in_memory().unwrap();
        client.set_write_guard(write_guard(true, &broken));
        assert!(client.check_write("C").is_err());
        // A malformed setting allows nothing either.
        broken.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT)").unwrap();
        store::set_setting(&broken, TEST_WRITE_COMPANIES_KEY, "{not json").unwrap();
        client.set_write_guard(write_guard(true, &broken));
        assert!(client.check_write("C").is_err());
        // Marked companies, and only they.
        store::set_setting(&broken, TEST_WRITE_COMPANIES_KEY, r#"["C"]"#).unwrap();
        client.set_write_guard(write_guard(true, &broken));
        assert!(client.check_write("C").is_ok() && client.check_write("D").is_err());
        // The real app has no guard.
        assert!(write_guard(false, &broken).is_none());
    }

    #[test]
    fn a_refused_list_is_not_called_unreachable() {
        let refused = Error::Tally("Tally sent back no godown list for C: Tally replied: Unknown Request".into());
        let why = fetch_failure(&refused);
        assert!(!why.contains("rejected the request") && why.contains("Unknown Request"), "{why}");
        let msg = Error::Tally(format!("couldn't get the godowns from Tally, and none are cached: {why}")).to_string();
        assert_eq!(msg.matches("Tally rejected the request").count(), 1, "{msg}");
        assert!(!msg.contains("unreachable"), "{msg}");
    }

    #[test]
    fn empty_list_warning_never_claims_a_certain_failure() {
        let none = empty_list_warning("godowns", 0);
        assert!(none.contains("no godowns"));
        assert!(none.contains("If it does have godowns"));
        let kept = empty_list_warning("stock items", 12);
        assert!(kept.contains("12 were there before"));
        assert!(kept.contains("Showing the earlier list"));
    }

    #[test]
    fn missing_lists_bridge_companies_not_open_in_tally() {
        let co = |g: &str, n: &str| TallyCompany { guid: g.into(), name: n.into() };
        let bridge = [co("a", "Alpha"), co("b", "Beta")];
        // Renamed in Tally (same GUID) still counts as open; extras ignored.
        let open = [co("a", "Alpha Renamed"), co("x", "Extra")];
        let missing = missing_companies(&bridge, &open);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "Beta");
        assert!(missing_companies(&bridge, &bridge).is_empty());
    }
}
