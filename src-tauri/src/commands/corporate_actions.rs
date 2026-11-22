//! Corporate Actions: fetch from the BharatStock API for every security held
//! since the last fetch, review/enter the variable inputs, and create the
//! voucher groups the trade push books. The pure logic is in
//! `crate::corporate_actions`, persistence in `db::corporate_actions`.
//!
//! **Securities are correlated by exchange ticker**, kept in two Tally custom
//! fields on the stock item (NSE / BSE symbol — TDL `tdl/TallyBridgeTickers.txt`)
//! rather than the ISIN, which changes on a split, demerger, ….
//!
//! **The fetch** (`fetch_corporate_actions`, the Import Trades button):
//! 1. *Tally* — per company: every stock item's tickers, the batch holdings at
//!    the window start and today, and the stock items traded in the window →
//!    the securities held at any point since the last fetch. A stock item with
//!    no ticker is listed as `missing` (with name-matched suggestions from the
//!    exchanges' security lists) and skipped; a ticker no longer in the
//!    exchange's list is flagged (renamed / merged away) but still used.
//! 2. *Corporate actions* — an NSE-listed security's whole history comes from
//!    **NSE's public feed** (`nse`, no key or quota; its name from NSE's own
//!    security list); a **BSE-only** one from BharatStock (resolve its ticker
//!    once, then page back to its cursor — the newest ex-date already fetched),
//!    rotating the configured keys; when every key is out for the day the run
//!    stops with that error, keeping what it fetched. Either way the company
//!    name must agree with the Tally stock item's (else it waits for the
//!    user's confirmation), and only actions from the cursor on are kept.
//! 3. *Entitlement* — per action: the holding at the close before the ex-date
//!    (Tally snapshot at the ex-date + unpushed earlier trades), per company
//!    and per godown.
//!
//! The window ("since") advances to today only after a complete run, so
//! nothing is skipped by a run cut short.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::NaiveDate;
use rusqlite::Connection;
use tauri::{AppHandle, Emitter, State};

use crate::corporate_actions::api::{ActionsPage, ApiError, CorporateActionItem, StockDetail};
use crate::corporate_actions::keys::{self, KeyRing};
use crate::corporate_actions::listings::{self, ListingIndex};
use crate::corporate_actions::{self as ca, eligibility, names, subject};
use crate::db;
use crate::db::corporate_actions::{self as cadb, HoldingCalc, MappingRow, StockState, StoredAction};
use crate::error::{Error, Result};
use crate::models::{
    CaActionInputs, CaActionRow, CaApiKeyStatus, CaFetchProgress, CaFetchResult, CaHoldingInputs, CaHoldingRow,
    CaOverview, CaStockMapping, CaSuggestion, StockBatchBalance, TradeGroupRow,
};
use crate::state::AppState;
use crate::tally::{LiveMasters, MasterSet};
use super::trade_vouchers::resolve_group;

/// Run `f` against the unlocked database (never held across an await).
fn with_db<T>(state: &AppState, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

fn with_db_mut<T>(state: &AppState, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard.as_mut().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

/// Today in UTC — the API's quota day.
fn utc_day() -> String {
    chrono::Utc::now().date_naive().to_string()
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Clears the "fetch running" flag however the fetch ends.
struct Running<'a>(&'a AtomicBool);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// --- API calls with key rotation ----------------------------------------------

enum Req<'a> {
    Stock { ticker: &'a str, exchange: &'a str },
    Actions { symbol: &'a str, exchange: Option<&'a str>, page: u32 },
}

enum Resp {
    Stock(StockDetail),
    Actions(ActionsPage),
}

/// One API request on the key with the most requests left, rotating past keys
/// the API refuses (quota → out for today, invalid → skipped this run). Usage
/// is persisted after every attempt. `Err(Quota)` with the ring's message when
/// no key is left.
async fn call(state: &AppState, ring: &mut KeyRing, requests: &mut i64, req: &Req<'_>) -> std::result::Result<Resp, ApiError> {
    loop {
        let Some(i) = ring.next() else {
            return Err(ApiError::Quota(ring.exhausted_message()));
        };
        let key = ring.keys[i].key.clone();
        let res = match req {
            Req::Stock { ticker, exchange } => state.market.stock(&key, ticker, Some(exchange)).await.map(Resp::Stock),
            Req::Actions { symbol, exchange, page } => {
                state.market.corporate_actions(&key, symbol, *exchange, *page).await.map(Resp::Actions)
            }
        };
        let id = ring.keys[i].id.clone();
        let day = utc_day();
        let (counted, exhausted) = match &res {
            Ok(_) => (true, false),
            Err(ApiError::Quota(_)) => (false, true),
            Err(e) => (e.counted(), false),
        };
        if counted {
            ring.keys[i].used += 1;
            *requests += 1;
        }
        if exhausted {
            ring.keys[i].exhausted = true;
        }
        if counted || exhausted {
            let _ = with_db(state, |c| cadb::record_request(c, &id, &day, counted, exhausted));
        }
        match res {
            Err(ApiError::Quota(_)) => continue,
            Err(ApiError::InvalidKey(_)) => {
                ring.keys[i].invalid = true;
                continue;
            }
            other => return other,
        }
    }
}

fn progress(app: &AppHandle, stage: &str, current: usize, total: usize, label: &str) {
    let _ = app.emit(
        "ca-fetch-progress",
        CaFetchProgress { stage: stage.into(), current, total, label: label.into() },
    );
}

// --- Fetch ----------------------------------------------------------------------

/// NSE/BSE security lists, downloaded at most once a day (cached in state).
pub(crate) async fn exchange_listings(state: &AppState, today: NaiveDate) -> (Option<Arc<ListingIndex>>, Vec<String>) {
    if let Some((d, idx)) = state.listings.lock().unwrap().as_ref() {
        if *d == today {
            return (Some(idx.clone()), Vec::new());
        }
    }
    let (idx, warnings) = listings::download(today).await;
    if idx.is_empty() {
        return (None, warnings);
    }
    let idx = Arc::new(idx);
    *state.listings.lock().unwrap() = Some((today, idx.clone()));
    (Some(idx), warnings)
}

fn non_blank(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase)
}

/// One held security: its tickers and the (company, stock item)s holding it.
#[derive(Default, Clone)]
struct Held {
    nse: Option<String>,
    bse: Option<String>,
    holders: Vec<(String, String)>,
}

/// Fetch the corporate actions of every security held since the last fetch.
/// See the module docs for the three phases. Errors that stop the run early
/// (every API key out for the day, the API unreachable) come back in
/// `CaFetchResult.error` with whatever was fetched before them kept.
#[tauri::command]
pub async fn fetch_corporate_actions(app: AppHandle, state: State<'_, AppState>) -> Result<CaFetchResult> {
    if state.ca_fetch_running.swap(true, Ordering::SeqCst) {
        return Err(Error::InvalidInput("a corporate-actions fetch is already running".into()));
    }
    let _running = Running(&state.ca_fetch_running);
    let today = chrono::Local::now().date_naive();
    let day = utc_day();

    let (keys_list, usage, companies, initial_from, last_run, mut stocks) = with_db(&state, |c| {
        Ok((
            cadb::api_keys(c)?,
            cadb::usage(c, &day)?,
            db::cache::read_companies(c)?.0,
            cadb::initial_from(c, today)?,
            cadb::last_run(c)?,
            cadb::stock_states(c)?,
        ))
    })?;
    // BharatStock keys are only needed for BSE-only securities.
    let mut ring = KeyRing::new(&keys_list, |id| usage.get(id).copied().unwrap_or((0, false)));
    // Only the companies chosen for Tally Bridge (Settings → Companies) — never
    // every company open in Tally.
    if companies.is_empty() {
        return Err(Error::InvalidInput(
            "no companies are set up in Tally Bridge yet — add them in Settings → Companies".into(),
        ));
    }
    let since = last_run.unwrap_or(initial_from).min(today);
    let forced: HashSet<String> =
        stocks.values().filter(|s| s.refetch_from.is_some()).map(|s| s.security.clone()).collect();

    let mut result = CaFetchResult::default();
    let mut incomplete = false;

    progress(&app, "tally", 0, companies.len(), "NSE / BSE security lists");
    let (index, list_warnings) = exchange_listings(state.inner(), today).await;
    result.warnings.extend(list_warnings);

    // Phase 1 — Tally: who held what since `since`, and each stock's tickers.
    // A security never fetched
    // before also counts if it was held at any point since the first-fetch
    // date, so a late-fixed mapping still gets the actions of a holding sold
    // since.
    let mut snaps: HashMap<(String, NaiveDate), Vec<StockBatchBalance>> = HashMap::new();
    let mut by_security: BTreeMap<String, Held> = BTreeMap::new();
    let mut mapping: Vec<MappingRow> = Vec::new();
    let mut read_ok: Vec<String> = Vec::new();
    // Per company (GUID): the live masters — Tally's snapshots name stock
    // items and godowns, so names are mapped to GUIDs through these.
    let mut lives: HashMap<String, LiveMasters> = HashMap::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    for (n, co) in companies.iter().enumerate() {
        let company = &co.guid;
        labels.insert(co.guid.clone(), co.name.clone());
        progress(&app, "tally", n + 1, companies.len(), &co.name);
        let (first_d, then_d, now_d) = (initial_from.min(today), since, today);
        let fetched = async {
            let live = state.tally.live_masters(company, MasterSet::ALL).await?;
            let tickers = state.tally.fetch_stock_tickers(company).await?;
            let first = state.tally.fetch_stock_holdings_live(&live, first_d).await?;
            let then = state.tally.fetch_stock_holdings_live(&live, then_d).await?;
            let now = state.tally.fetch_stock_holdings_live(&live, now_d).await?;
            Ok::<_, Error>((live, tickers, first, then, now))
        }
        .await;
        let (live, tickers, first, then, now) = match fetched {
            Ok(x) => x,
            Err(e) => {
                result.warnings.push(format!("{}: couldn't read stock from Tally ({e})", co.name));
                incomplete = true;
                continue;
            }
        };
        labels.insert(co.guid.clone(), live.company.name.clone());
        // Stock groups first, so the Shares / ETF roles cover subgroups.
        let stock_groups = state.tally.fetch_stock_groups(&co.guid).await.ok();
        let (traded, traded_ever, non_share) = with_db(&state, |c| {
            if let Some(g) = &stock_groups {
                db::cache::upsert_groups(c, company, crate::group_roles::RoleKind::Stock, g)?;
            }
            // Refresh the cache first so traded items carry their current names.
            db::cache::upsert_companies(c, &[crate::models::TallyCompany {
                guid: live.company.guid.clone(),
                name: live.company.name.clone(),
            }])?;
            db::cache::upsert_ledgers(c, company, &live.ledger_list)?;
            db::cache::upsert_stock_items(c, company, &live.stock_item_list)?;
            db::cache::upsert_godowns(c, company, &live.godown_list)?;
            Ok((
                cadb::traded_items_since(c, company, since)?,
                cadb::traded_items_since(c, company, initial_from)?,
                cadb::non_share_items(c, company)?,
            ))
        })?;
        let non_share: HashSet<String> = non_share.iter().map(|n| norm(n)).collect();
        // Stock item name (normalised) → GUID: Tally's own, else a traded
        // line's (an item since deleted from Tally).
        let mut item_guid: HashMap<String, String> = HashMap::new();
        for (guid, name) in traded.iter().chain(traded_ever.iter()) {
            item_guid.insert(norm(name), guid.clone());
        }
        for m in &live.stock_item_list {
            item_guid.insert(norm(&m.name), m.guid.clone());
        }
        let traded: Vec<String> = traded.into_iter().map(|(_, n)| n).collect();
        let traded_ever: Vec<String> = traded_ever.into_iter().map(|(_, n)| n).collect();

        // Held at some point in the window: in either snapshot, or traded.
        let mut held: BTreeMap<String, String> = BTreeMap::new();
        for b in then.iter().chain(now.iter()).filter(|b| b.qty > 0) {
            held.entry(norm(&b.stock_item)).or_insert_with(|| b.stock_item.clone());
        }
        for t in traded {
            held.entry(norm(&t)).or_insert(t);
        }
        // Held at some point since the first-fetch date.
        let mut ever: BTreeMap<String, String> = BTreeMap::new();
        for b in first.iter().chain(now.iter()).filter(|b| b.qty > 0) {
            ever.entry(norm(&b.stock_item)).or_insert_with(|| b.stock_item.clone());
        }
        for t in traded_ever {
            ever.entry(norm(&t)).or_insert(t);
        }
        let by_name: HashMap<String, &crate::tally::xml::StockTickers> =
            tickers.iter().map(|t| (norm(&t.name), t)).collect();
        // Securities forced by "refetch from", and never-fetched ones held
        // since the first-fetch date, count as held.
        for (key, t) in &by_name {
            let Some(sec) = cadb::security_key(t.nse.as_deref(), t.bse.as_deref()) else { continue };
            let never_fetched = !stocks.get(&sec).is_some_and(|s| s.fetched) && ever.contains_key(key);
            if forced.contains(&sec) || never_fetched {
                held.entry(key.clone()).or_insert_with(|| t.name.clone());
            }
        }

        // Only Shares / ETF stock items (when those group roles are set).
        held.retain(|key, _| !non_share.contains(key));

        let mut rows: Vec<MappingRow> = Vec::new();
        for (key, item) in &held {
            let Some(t) = by_name.get(key) else {
                rows.push(MappingRow {
                    company: company.to_string(),
                    stock_item_guid: item_guid.get(key).cloned().unwrap_or_else(|| format!("missing:{key}")),
                    stock_item: item.clone(),
                    status: "missing".into(),
                    detail: Some("traded, but there is no such stock item in Tally".into()),
                    ..Default::default()
                });
                continue;
            };
            let mut row = MappingRow {
                company: company.to_string(),
                stock_item_guid: item_guid.get(key).cloned().unwrap_or_else(|| format!("missing:{key}")),
                stock_item: t.name.clone(),
                nse: non_blank(t.nse.as_deref()),
                bse: non_blank(t.bse.as_deref()),
                status: "ok".into(),
                ..Default::default()
            };
            if row.nse.is_none() && row.bse.is_none() {
                // Tickers are entered when the stock item is created (or by
                // hand / an agent for old items) — never inferred from trades.
                row.status = "missing".into();
                row.detail = Some("no NSE / BSE ticker on the stock item in Tally — set them".into());
                row.suggestions = index.as_ref().map(|idx| idx.suggest_by_name(&t.name, 3)).unwrap_or_default();
            } else if let Some(idx) = &index {
                // A ticker no longer listed (renamed / merged away) is flagged
                // but still used — the API may still know it.
                let nse_gone = row.nse.as_ref().is_some_and(|s| idx.has_nse() && idx.nse(s).is_none());
                let bse_gone = row.bse.as_ref().is_some_and(|s| idx.has_bse() && idx.bse(s).is_none());
                let nse_ok = row.nse.as_ref().is_some_and(|s| idx.nse(s).is_some());
                let bse_ok = row.bse.as_ref().is_some_and(|s| idx.bse(s).is_some());
                if (nse_gone || bse_gone) && !nse_ok && !bse_ok {
                    row.status = "unlisted".into();
                    row.detail = Some(
                        "not in the exchange's current list — renamed or merged away? (still fetched; update the ticker if renamed)"
                            .into(),
                    );
                    row.suggestions = idx.suggest_by_name(&t.name, 3);
                }
            }
            row.security = cadb::security_key(row.nse.as_deref(), row.bse.as_deref());
            rows.push(row);
        }
        // One stock item per security per company.
        let mut count: HashMap<String, Vec<String>> = HashMap::new();
        for r in &rows {
            if let Some(sec) = &r.security {
                count.entry(sec.clone()).or_default().push(r.stock_item.clone());
            }
        }
        for mut r in rows {
            if let Some(sec) = r.security.clone() {
                if count[&sec].len() > 1 && !cadb::mapping_needs_user(&r.status) {
                    let others: Vec<&str> = count[&sec].iter().filter(|n| **n != r.stock_item).map(String::as_str).collect();
                    r.status = "duplicate".into();
                    r.detail = Some(format!("the same ticker is on {}", others.join(", ")));
                }
                if !cadb::mapping_needs_user(&r.status) {
                    let h = by_security.entry(sec).or_default();
                    h.nse = h.nse.take().or(r.nse.clone());
                    h.bse = h.bse.take().or(r.bse.clone());
                    h.holders.push((company.to_string(), r.stock_item.clone()));
                }
            }
            mapping.push(r);
        }
        snaps.insert((company.to_string(), first_d), first);
        snaps.insert((company.to_string(), then_d), then);
        snaps.insert((company.to_string(), now_d), now);
        lives.insert(company.to_string(), live);
        read_ok.push(company.to_string());
    }
    result.companies = read_ok.len();
    result.securities = by_security.len();
    with_db(&state, |c| cadb::replace_mappings(c, &read_ok, &mapping))?;

    // Phase 2 — corporate actions: NSE's own feed for every NSE-listed
    // security (no key, no quota), BharatStock only for BSE-only ones.
    struct Fetched {
        security: String,
        holders: Vec<(String, String)>,
        cursor: NaiveDate,
        items: Vec<CorporateActionItem>,
    }
    let mut fetched: Vec<Fetched> = Vec::new();
    let mut stopped: Option<String> = None;
    let total = by_security.len();
    // NSE first, then the BSE-only ones (which may run out of API quota).
    let mut order: Vec<(&String, &Held)> = by_security.iter().collect();
    order.sort_by_key(|(_, h)| h.nse.is_none());
    let mut nse_calls = 0usize;
    'securities: for (n, (sec, held)) in order.into_iter().enumerate() {
        progress(&app, "api", n + 1, total, &held.holders[0].1);
        let st = stocks.entry(sec.clone()).or_insert_with(|| StockState { security: sec.clone(), ..Default::default() });
        let mut nse_items: Option<Vec<CorporateActionItem>> = None;

        if let Some(sym) = held.nse.as_deref() {
            // --- NSE: the whole history in one call; names from NSE's list.
            if nse_calls > 0 {
                tokio::time::sleep(crate::corporate_actions::nse::SPACING).await;
            }
            nse_calls += 1;
            let listing = index.as_ref().and_then(|idx| idx.nse(sym));
            match state.nse.actions(sym, listing.is_some_and(|l| l.sme)).await {
                Ok(a) => {
                    let name = listing.map(|l| l.name.clone()).or(a.company_name).unwrap_or_default();
                    let isin_now = listing.map(|l| l.isin.clone()).or(st.isin.clone());
                    if st.symbol.as_deref() != Some(sym) || st.company_name.as_deref() != Some(name.as_str()) {
                        with_db(&state, |c| cadb::save_resolution(c, sec, "NSE", sym, &name, isin_now.as_deref()))?;
                    }
                    st.exchange = Some("NSE".into());
                    st.symbol = Some(sym.to_string());
                    st.company_name = Some(name);
                    st.isin = isin_now;
                    nse_items = Some(a.items);
                }
                Err(e) => {
                    result.warnings.push(format!("{sec}: {e}"));
                    incomplete = true;
                    with_db(&state, |c| {
                        cadb::set_mapping_status(c, sec, "error", Some(&e))?;
                        cadb::set_stock_error(c, sec, &e)
                    })?;
                    continue;
                }
            }
        } else if st.symbol.is_none() {
            // --- BSE-only: BharatStock (needs a key). Resolve the ticker once.
            let Some(ticker) = held.bse.as_deref() else { continue };
            if ring.keys.is_empty() {
                let msg = "BSE-only — add a BharatStock API key (Settings → Corporate actions) to fetch it";
                incomplete = true;
                with_db(&state, |c| cadb::set_mapping_status(c, sec, "error", Some(msg)))?;
                continue;
            }
            match call(&state, &mut ring, &mut result.requests, &Req::Stock { ticker, exchange: "BSE" }).await {
                Ok(Resp::Stock(d)) => {
                    if !d.symbol.trim().eq_ignore_ascii_case(ticker) {
                        let msg = format!("the API answered BSE:{ticker} with a different listing ({} — {})", d.symbol, d.company_name);
                        with_db(&state, |c| {
                            cadb::set_mapping_status(c, sec, "mismatch", Some(&msg))?;
                            cadb::set_stock_error(c, sec, &msg)
                        })?;
                        continue;
                    }
                    if !d.is_active {
                        result.warnings.push(format!(
                            "BSE:{ticker} ({}) is no longer an active listing — its corporate actions up to then are still fetched",
                            d.company_name
                        ));
                    }
                    let isin_now = Some(d.isin.trim().to_ascii_uppercase()).filter(|i| i.len() == 12);
                    with_db(&state, |c| cadb::save_resolution(c, sec, "BSE", &d.symbol, &d.company_name, isin_now.as_deref()))?;
                    st.exchange = Some("BSE".into());
                    st.symbol = Some(d.symbol);
                    st.company_name = Some(d.company_name);
                    st.isin = isin_now.or(st.isin.take());
                }
                Ok(Resp::Actions(_)) => unreachable!(),
                Err(ApiError::Quota(m)) | Err(ApiError::Network(m)) => {
                    stopped = Some(m);
                    break 'securities;
                }
                Err(ApiError::NotFound(_)) => {
                    let msg = format!("the API has no listing for BSE:{ticker}");
                    with_db(&state, |c| {
                        cadb::set_mapping_status(c, sec, "notFound", Some(&msg))?;
                        cadb::set_stock_error(c, sec, &msg)
                    })?;
                    continue;
                }
                Err(e) => {
                    let msg = e.to_string();
                    result.warnings.push(format!("{sec}: {msg}"));
                    incomplete = true;
                    with_db(&state, |c| {
                        cadb::set_mapping_status(c, sec, "error", Some(&msg))?;
                        cadb::set_stock_error(c, sec, &msg)
                    })?;
                    continue;
                }
            }
        }

        // The company name must agree with the Tally stock item's.
        let symbol = st.symbol.clone().unwrap_or_default();
        let api_name = st.company_name.clone().unwrap_or_default();
        let best = held.holders.iter().map(|(_, n)| names::score(n, &api_name, &symbol)).fold(0.0f32, f32::max);
        if best < names::AGREE && !st.confirmed {
            let msg = format!(
                "Tally \"{}\" vs {}'s \"{api_name}\" ({symbol}) — confirm they are the same security",
                held.holders[0].1,
                st.exchange.as_deref().unwrap_or("the exchange")
            );
            with_db(&state, |c| cadb::set_mapping_status(c, sec, "needsConfirmation", Some(&msg)))?;
            continue;
        }
        if st.isin.is_none() {
            st.isin = index
                .as_ref()
                .and_then(|idx| {
                    held.nse.as_deref().and_then(|s| idx.nse(s)).or_else(|| held.bse.as_deref().and_then(|s| idx.bse(s)))
                })
                .map(|l| l.isin.clone());
        }
        let cursor = st.refetch_from.or(st.last_ex_date).unwrap_or(initial_from);

        let items = match nse_items {
            Some(items) => items,
            None => {
                // BharatStock pages, newest first, back to the cursor.
                let mut items = Vec::new();
                let mut page = 1u32;
                loop {
                    let req = Req::Actions { symbol: &symbol, exchange: Some("BSE"), page };
                    match call(&state, &mut ring, &mut result.requests, &req).await {
                        Ok(Resp::Actions(p)) => {
                            let older = p.data.last().and_then(|i| i.effective_date()).is_some_and(|d| d < cursor);
                            let last = p.pagination.page >= p.pagination.total_pages || p.data.is_empty();
                            items.extend(p.data);
                            if last || older || page >= 25 {
                                break;
                            }
                            page += 1;
                        }
                        Ok(Resp::Stock(_)) => unreachable!(),
                        Err(ApiError::Quota(m)) | Err(ApiError::Network(m)) => {
                            stopped = Some(m);
                            break 'securities;
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            result.warnings.push(format!("{sec}: {msg}"));
                            incomplete = true;
                            let _ = with_db(&state, |c| cadb::set_stock_error(c, sec, &msg));
                            continue 'securities;
                        }
                    }
                }
                items
            }
        };
        fetched.push(Fetched { security: sec.clone(), holders: held.holders.clone(), cursor, items });
    }
    result.fetched = fetched.len();

    // Phase 3 — entitlement per action, then persist.
    let mut pending: HashMap<String, Vec<TradeGroupRow>> = HashMap::new();
    let total = fetched.len();
    for (n, f) in fetched.iter().enumerate() {
        progress(&app, "holdings", n + 1, total, &f.holders[0].1);
        let st = stocks.get(&f.security).cloned().unwrap_or_default();
        let mut newest: Option<NaiveDate> = None;
        let mut ok = true;
        for item in &f.items {
            let Some(kind) = subject::kind_of(&item.action_type, &item.subject) else { continue };
            let Some(d) = item.effective_date() else {
                result.warnings.push(format!("{}: \"{}\" has no ex-date or record date — skipped", f.security, item.subject));
                continue;
            };
            // Future ex-dates are fetched again once they've passed.
            if d < f.cursor || d > today {
                continue;
            }
            let mut calc = Vec::new();
            let mut checked = Vec::new();
            for (company, stock_item) in &f.holders {
                let label = labels.get(company).cloned().unwrap_or_else(|| company.clone());
                let Some(live) = lives.get(company) else { continue };
                let key = (company.clone(), d);
                if !snaps.contains_key(&key) {
                    match state.tally.fetch_stock_holdings_live(live, d).await {
                        Ok(rows) => {
                            snaps.insert(key.clone(), rows);
                        }
                        Err(e) => {
                            result.warnings.push(format!("{label}: couldn't read the holding on {d} ({e})"));
                            ok = false;
                            continue;
                        }
                    }
                }
                if !pending.contains_key(company) {
                    // Unpushed trades, with their *current* names (as the
                    // Tally snapshots name stock items and godowns).
                    let groups = with_db(&state, |c| db::trades::groups_to_push(c, company))?;
                    let groups = groups.iter().map(|g| resolve_group(g, live).0).collect();
                    pending.insert(company.clone(), groups);
                }
                let Some(item_guid) = live.stock_item_list.iter().find(|m| m.name == *stock_item).map(|m| m.guid.clone())
                else {
                    result.warnings.push(format!("{label}: \"{stock_item}\" is no longer a stock item in Tally"));
                    continue;
                };
                let at_ex = &snaps[&key];
                let now = snaps.get(&(company.clone(), today)).map(Vec::as_slice).unwrap_or(&[]);
                let ex_by = eligibility::tally_by_godown(at_ex, stock_item);
                let now_by = eligibility::tally_by_godown(now, stock_item);
                for (godown, qty) in eligibility::entitled(stock_item, d, at_ex, &pending[company]) {
                    let Some(godown_guid) = live.godown_list.iter().find(|m| m.name == godown).map(|m| m.guid.clone())
                    else {
                        result.warnings.push(format!("{label}: godown \"{godown}\" is not in Tally — holding skipped"));
                        continue;
                    };
                    calc.push(HoldingCalc {
                        company: company.clone(),
                        stock_item_guid: item_guid.clone(),
                        godown_guid,
                        stock_item: stock_item.clone(),
                        warning: eligibility::moved_after(
                            ex_by.get(&godown).copied().unwrap_or(0),
                            now_by.get(&godown).copied().unwrap_or(0),
                        ),
                        godown,
                        qty,
                    });
                }
                checked.push(company.clone());
            }
            let auto_ignore = (kind == "other" && subject::is_informational(&item.subject))
                .then_some("Auto-ignored: this kind of action doesn't change the holding");
            let inserted = with_db(&state, |c| {
                let (id, inserted) = cadb::upsert_action(
                    c,
                    &f.security,
                    st.isin.as_deref(),
                    st.symbol.as_deref(),
                    st.company_name.as_deref(),
                    item,
                    kind,
                    auto_ignore,
                )?;
                cadb::sync_holdings(c, id, &checked, &calc)?;
                Ok(inserted)
            })?;
            if inserted {
                result.new_actions += 1;
            } else {
                result.updated_actions += 1;
            }
            newest = newest.max(Some(d));
        }
        if ok {
            with_db(&state, |c| cadb::advance_cursor(c, &f.security, newest))?;
        } else {
            incomplete = true;
        }
    }

    result.complete = stopped.is_none() && !incomplete;
    if result.complete {
        with_db(&state, |c| cadb::set_last_run(c, today))?;
    }
    result.error = stopped;
    result.remaining_requests = ring.remaining();
    result.mapping_issues =
        with_db(&state, |c| Ok(cadb::mappings(c)?.iter().filter(|m| cadb::mapping_needs_user(&m.status)).count()))?;
    Ok(result)
}

// --- Overview, keys, settings ---------------------------------------------------

fn key_statuses(conn: &Connection) -> Result<(Vec<CaApiKeyStatus>, i64)> {
    let list = cadb::api_keys(conn)?;
    let usage = cadb::usage(conn, &utc_day())?;
    let ring = KeyRing::new(&list, |id| usage.get(id).copied().unwrap_or((0, false)));
    let statuses = ring
        .keys
        .iter()
        .map(|k| CaApiKeyStatus {
            id: k.id.clone(),
            masked: keys::mask(&k.key),
            used_today: k.used,
            limit: keys::DAILY_LIMIT,
            exhausted: k.exhausted || k.used >= keys::DAILY_LIMIT,
        })
        .collect();
    Ok((statuses, ring.remaining()))
}

/// Keys, quota, window and counts for the Settings section and the Import
/// Trades button.
#[tauri::command]
pub async fn ca_overview(state: State<'_, AppState>) -> Result<CaOverview> {
    let today = chrono::Local::now().date_naive();
    with_db(&state, |c| {
        let (keys, remaining_requests) = key_statuses(c)?;
        let rows = build_rows(c, cadb::actions(c)?)?;
        Ok(CaOverview {
            keys,
            remaining_requests,
            initial_from: cadb::initial_from(c, today)?,
            last_run: cadb::last_run(c)?,
            mapping_issues: cadb::mappings(c)?.iter().filter(|m| cadb::mapping_needs_user(&m.status)).count(),
            needs_input: rows.iter().filter(|r| r.status == "needsInput").count(),
            ready: rows.iter().filter(|r| r.status == "ready").count(),
        })
    })
}

#[tauri::command]
pub async fn add_ca_api_key(state: State<'_, AppState>, key: String) -> Result<CaOverview> {
    let key = key.trim().to_string();
    if key.len() < 8 || key.chars().any(char::is_whitespace) {
        return Err(Error::InvalidInput("that doesn't look like an API key".into()));
    }
    with_db(&state, |c| {
        let mut list = cadb::api_keys(c)?;
        if list.iter().any(|k| k.trim() == key) {
            return Err(Error::InvalidInput("this key is already added".into()));
        }
        list.push(key);
        cadb::set_api_keys(c, &list)
    })?;
    ca_overview(state).await
}

#[tauri::command]
pub async fn remove_ca_api_key(state: State<'_, AppState>, id: String) -> Result<CaOverview> {
    with_db(&state, |c| {
        let list: Vec<String> = cadb::api_keys(c)?.into_iter().filter(|k| keys::key_id(k) != id).collect();
        cadb::set_api_keys(c, &list)
    })?;
    ca_overview(state).await
}

/// The date the very first fetch looks back to.
#[tauri::command]
pub async fn set_ca_initial_from(state: State<'_, AppState>, date: NaiveDate) -> Result<CaOverview> {
    with_db(&state, |c| db::store::set_setting(c, cadb::INITIAL_FROM_KEY, &date.to_string()))?;
    ca_overview(state).await
}

// --- Stock mapping ----------------------------------------------------------------

fn mapping_rows(conn: &Connection) -> Result<Vec<CaStockMapping>> {
    let stocks = cadb::stock_states(conn)?;
    Ok(cadb::mappings(conn)?
        .into_iter()
        .map(|m| {
            let st = m.security.as_ref().and_then(|k| stocks.get(k));
            let score = st.and_then(|s| {
                Some(names::score(&m.stock_item, s.company_name.as_deref()?, s.symbol.as_deref().unwrap_or("")))
            });
            CaStockMapping {
                company: m.company,
                stock_item_guid: m.stock_item_guid,
                stock_item: m.stock_item,
                nse: m.nse,
                bse: m.bse,
                security: m.security,
                status: m.status,
                detail: m.detail,
                api_symbol: st.and_then(|s| s.symbol.clone()),
                api_exchange: st.and_then(|s| s.exchange.clone()),
                api_company_name: st.and_then(|s| s.company_name.clone()),
                isin: st.and_then(|s| s.isin.clone()),
                name_score: score,
                confirmed: st.is_some_and(|s| s.confirmed),
                suggestions: m.suggestions,
                last_ex_date: st.and_then(|s| s.last_ex_date),
                refetch_from: st.and_then(|s| s.refetch_from),
            }
        })
        .collect())
}

#[tauri::command]
pub async fn ca_stock_mappings(state: State<'_, AppState>) -> Result<Vec<CaStockMapping>> {
    with_db(&state, mapping_rows)
}

/// Set a stock item's NSE / BSE tickers by hand (or from a suggestion): saved
/// to Tally's custom fields, and to the mapping list (checked against the API
/// on the next fetch).
#[tauri::command]
pub async fn set_ca_stock_tickers(
    state: State<'_, AppState>,
    company: String,
    stock_item_guid: String,
    nse: Option<String>,
    bse: Option<String>,
) -> Result<Vec<CaStockMapping>> {
    let clean = |t: Option<String>| -> Result<Option<String>> {
        let t = non_blank(t.as_deref());
        if let Some(v) = &t {
            if v.len() > 20 || !v.chars().all(|c| c.is_ascii_alphanumeric() || "-&_.".contains(c)) {
                return Err(Error::InvalidInput(format!("{v:?} doesn't look like an exchange ticker")));
            }
        }
        Ok(t)
    };
    let (nse, bse) = (clean(nse)?, clean(bse)?);
    state
        .tally
        .set_stock_tickers(&company, &stock_item_guid, nse.as_deref().unwrap_or(""), bse.as_deref().unwrap_or(""))
        .await?;
    with_db(&state, |c| {
        let stock_item = db::cache::stock_item_name(c, &stock_item_guid)?.unwrap_or_else(|| stock_item_guid.clone());
        let security = cadb::security_key(nse.as_deref(), bse.as_deref());
        cadb::upsert_mapping(
            c,
            &MappingRow {
                company,
                stock_item_guid,
                stock_item,
                status: if security.is_some() { "ok" } else { "missing" }.into(),
                detail: Some(if security.is_some() {
                    "set by you and saved to Tally — checked against the API on the next fetch".into()
                } else {
                    "tickers cleared".into()
                }),
                nse,
                bse,
                security,
                suggestions: Vec::new(),
            },
        )?;
        mapping_rows(c)
    })
}

/// Confirm (or un-confirm) that a security's Tally stock item and the API's
/// company are the same despite a weak name match.
#[tauri::command]
pub async fn confirm_ca_stock(state: State<'_, AppState>, security: String, confirmed: bool) -> Result<()> {
    with_db(&state, |c| {
        cadb::set_confirmed(c, &security, confirmed)?;
        if confirmed {
            cadb::set_mapping_status(c, &security, "ok", Some("confirmed by you"))?;
        }
        Ok(())
    })
}

/// Fetch again from `from`: one security, or (none) every security and the
/// held-since window — on the next fetch.
#[tauri::command]
pub async fn refetch_ca_stock(state: State<'_, AppState>, security: Option<String>, from: NaiveDate) -> Result<()> {
    with_db(&state, |c| cadb::set_refetch(c, security.as_deref(), from))
}

// --- Actions ------------------------------------------------------------------------

/// Ledger suggestions for a holding's ledger input, best first.
fn ledger_suggestions(
    conn: &Connection,
    cache: &mut HashMap<String, Vec<crate::models::TallyLedger>>,
    kind: &str,
    company: &str,
    godown: &str,
) -> Result<Vec<CaSuggestion>> {
    let mut out: Vec<CaSuggestion> = Vec::new();
    let mut push = |id: String, name: String, reason: &str| {
        if out.len() < 5 && !out.iter().any(|s| s.id == id) {
            out.push(CaSuggestion { id, name, reason: reason.into() });
        }
    };
    for (g, n) in cadb::previous_ledgers(conn, company, kind)? {
        push(g, n, "used on an earlier one");
    }
    if !cache.contains_key(company) {
        cache.insert(company.to_string(), db::cache::read_ledgers(conn, company, false)?.0);
    }
    let ledgers = &cache[company];
    let named = |words: &[&str]| -> Vec<(String, String)> {
        ledgers
            .iter()
            .filter(|l| {
                let w = names::words(&l.name);
                words.iter().any(|x| w.iter().any(|y| y == x))
            })
            .map(|l| (l.guid.clone(), l.name.clone()))
            .collect()
    };
    let banks = || -> Vec<(String, String)> {
        ledgers.iter().filter(|l| l.is_bank).map(|l| (l.guid.clone(), l.name.clone())).collect()
    };
    match kind {
        "bonus" => {
            for (g, n) in cadb::capital_ledgers_for(conn, company)? {
                push(g, n, "capital ledger of earlier bonus vouchers");
            }
            let capital = ledgers.iter().filter(|l| l.roles.iter().any(|r| r == crate::group_roles::CAPITAL));
            for l in capital {
                push(l.guid.clone(), l.name.clone(), "in your Capital accounts groups");
            }
            for (g, n) in named(&["cap", "capital"]) {
                push(g, n, "a capital ledger");
            }
        }
        "rights" => {
            for (g, n) in named(&["suspense"]) {
                push(g, n, "a suspense ledger");
            }
            for (g, n) in banks() {
                push(g, n, "a bank account");
            }
        }
        "buyback" => {
            for (g, n) in cadb::broker_ledgers_for(conn, company, godown)? {
                push(g, n, "this demat's broker ledger");
            }
            for (g, n) in banks() {
                push(g, n, "a bank account");
            }
        }
        _ => {}
    }
    Ok(out)
}

/// Tally stock items that may be a demerger's / merger's new company: those
/// sharing words with the subject (beyond the old company's own name).
fn stock_item_suggestions(
    conn: &Connection,
    cache: &mut HashMap<String, Vec<String>>,
    company: &str,
    old_item: &str,
    subject_text: &str,
) -> Result<Vec<String>> {
    if !cache.contains_key(company) {
        let items = db::cache::read_stock_items(conn, company)?.0.into_iter().map(|m| m.name).collect();
        cache.insert(company.to_string(), items);
    }
    let noise = ["demerger", "demerged", "merger", "amalgamation", "scheme", "arrangement", "into", "with", "from", "for"];
    let own: HashSet<String> = names::words(old_item).into_iter().collect();
    let want: Vec<String> = names::words(subject_text)
        .into_iter()
        .filter(|w| w.len() > 2 && !noise.contains(&w.as_str()) && !own.contains(w) && !w.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if want.is_empty() {
        return Ok(Vec::new());
    }
    let mut scored: Vec<(usize, &String)> = cache[company]
        .iter()
        .filter(|n| norm(n) != norm(old_item))
        .map(|n| {
            let w = names::words(n);
            (want.iter().filter(|x| w.contains(x)).count(), n)
        })
        .filter(|(s, _)| *s > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    Ok(scored.into_iter().take(5).map(|(_, n)| n.clone()).collect())
}

/// Build the screen rows for stored actions (suggestions + status).
fn build_rows(conn: &Connection, actions: Vec<StoredAction>) -> Result<Vec<CaActionRow>> {
    let mut ledger_cache = HashMap::new();
    let mut item_cache = HashMap::new();
    let mut out = Vec::with_capacity(actions.len());
    for a in actions {
        let suggested = subject::suggest(&a.kind, &a.subject, a.ratio_from, a.ratio_to, a.face_value);
        let takes_ledger = matches!(a.kind.as_str(), "bonus" | "rights" | "buyback");
        let takes_item = matches!(a.kind.as_str(), "demerger" | "merger");
        let mut holdings = Vec::with_capacity(a.holdings.len());
        let mut action_items: Vec<String> = Vec::new();
        for h in &a.holdings {
            let declined = ca::is_optional_kind(&a.kind) && h.participated == Some(false);
            let missing = if declined || h.pushed {
                Vec::new()
            } else {
                let mut m = ca::missing_inputs(&a.kind, &a.inputs, &h.inputs, h.eligible_qty, h.participated);
                if ca::KINDS.contains(&a.kind.as_str()) && a.kind != "other" {
                    m.extend(cadb::routine_missing(conn, &a.kind, a.isin.as_deref(), &h.company)?);
                }
                m
            };
            let items = if takes_item && !h.pushed {
                stock_item_suggestions(conn, &mut item_cache, &h.company, &h.stock_item, &a.subject)?
            } else {
                Vec::new()
            };
            for i in &items {
                if !action_items.contains(i) {
                    action_items.push(i.clone());
                }
            }
            holdings.push(CaHoldingRow {
                id: h.id,
                company: h.company.clone(),
                stock_item_guid: h.stock_item_guid.clone(),
                stock_item: h.stock_item.clone(),
                godown_guid: h.godown_guid.clone(),
                godown: h.godown.clone(),
                eligible_qty: h.eligible_qty,
                warning: h.warning.clone().filter(|_| ca::is_reallocation_kind(&a.kind)),
                participated: h.participated,
                inputs: h.inputs.clone(),
                qty: ca::holding_qty(&a.kind, &a.inputs, &h.inputs, h.eligible_qty),
                missing,
                group_id: h.group_id,
                group_deleted: h.group_deleted,
                pushed: h.pushed,
                ledger_suggestions: if takes_ledger && !h.pushed {
                    ledger_suggestions(conn, &mut ledger_cache, &a.kind, &h.company, &h.godown_guid)?
                } else {
                    Vec::new()
                },
                stock_item_suggestions: items,
            });
        }
        let status = action_status(&a, &holdings);
        out.push(CaActionRow {
            id: a.id,
            security: a.security,
            isin: a.isin,
            symbol: a.symbol,
            company_name: a.company_name,
            action_type: a.action_type,
            kind: a.kind,
            subject: a.subject,
            ex_date: a.ex_date,
            record_date: a.record_date,
            ratio_from: a.ratio_from,
            ratio_to: a.ratio_to,
            face_value: a.face_value,
            inputs: a.inputs,
            suggested,
            ignored: a.ignored,
            ignore_comment: a.ignore_comment,
            status,
            holdings,
            fetched_at: a.fetched_at,
            stock_item_suggestions: action_items,
        });
    }
    Ok(out)
}

/// ignored | notHeld | declined | needsInput | ready | created | pushed
fn action_status(a: &StoredAction, holdings: &[CaHoldingRow]) -> String {
    if a.ignored {
        return "ignored".into();
    }
    if holdings.is_empty() {
        return "notHeld".into();
    }
    let parts: Vec<&CaHoldingRow> = holdings
        .iter()
        .filter(|h| !(ca::is_optional_kind(&a.kind) && h.participated == Some(false)))
        .collect();
    if parts.is_empty() {
        return "declined".into();
    }
    if parts.iter().any(|h| !h.pushed && !h.missing.is_empty()) {
        return "needsInput".into();
    }
    if parts.iter().all(|h| h.pushed) {
        return "pushed".into();
    }
    if parts.iter().any(|h| !h.pushed && (h.group_id.is_none() || h.group_deleted)) {
        return "ready".into();
    }
    "created".into()
}

#[tauri::command]
pub async fn list_corporate_actions(state: State<'_, AppState>) -> Result<Vec<CaActionRow>> {
    with_db(&state, |c| build_rows(c, cadb::actions(c)?))
}

fn row(conn: &Connection, id: i64) -> Result<CaActionRow> {
    Ok(build_rows(conn, vec![cadb::action(conn, id)?])?.remove(0))
}

/// Set an action's kind and action-level inputs (withdraws vouchers already
/// created from the old inputs).
#[tauri::command]
pub async fn set_ca_action(
    state: State<'_, AppState>,
    id: i64,
    kind: String,
    inputs: CaActionInputs,
) -> Result<CaActionRow> {
    with_db(&state, |c| {
        cadb::set_action(c, id, &kind, &inputs)?;
        row(c, id)
    })
}

/// Set one holding's yes/no + inputs.
#[tauri::command]
pub async fn set_ca_holding(
    state: State<'_, AppState>,
    holding_id: i64,
    participated: Option<bool>,
    inputs: CaHoldingInputs,
) -> Result<CaActionRow> {
    with_db(&state, |c| {
        let id = cadb::set_holding(c, holding_id, participated, &inputs)?;
        row(c, id)
    })
}

#[tauri::command]
pub async fn ignore_corporate_action(state: State<'_, AppState>, id: i64, comment: String) -> Result<CaActionRow> {
    with_db(&state, |c| {
        cadb::ignore(c, id, &comment)?;
        row(c, id)
    })
}

#[tauri::command]
pub async fn unignore_corporate_action(state: State<'_, AppState>, id: i64) -> Result<CaActionRow> {
    with_db(&state, |c| {
        cadb::unignore(c, id)?;
        row(c, id)
    })
}

/// Create (or re-create) the voucher groups of an action's ready holdings —
/// they then appear on Push Trades to Tally (and Classify Trades).
#[tauri::command]
pub async fn create_ca_vouchers(state: State<'_, AppState>, id: i64) -> Result<CaActionRow> {
    with_db_mut(&state, |c| {
        cadb::create_groups(c, id)?;
        row(c, id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn holding(pushed: bool, group: Option<i64>, participated: Option<bool>, missing: &[&str]) -> CaHoldingRow {
        CaHoldingRow {
            id: 1,
            company: "A".into(),
            stock_item_guid: "x".into(),
            stock_item: "X".into(),
            godown_guid: "g".into(),
            godown: "G".into(),
            eligible_qty: 10,
            warning: None,
            participated,
            inputs: CaHoldingInputs::default(),
            qty: None,
            missing: missing.iter().map(|s| s.to_string()).collect(),
            group_id: group,
            group_deleted: false,
            pushed,
            ledger_suggestions: vec![],
            stock_item_suggestions: vec![],
        }
    }

    #[test]
    fn status_follows_the_holdings() {
        let conn = open_in_memory().unwrap();
        let item = CorporateActionItem {
            action_type: "rights".into(),
            subject: "Rights 1:10".into(),
            ex_date: Some("2025-01-01".parse().unwrap()),
            record_date: None,
            bc_start_date: None,
            bc_end_date: None,
            ratio_from: None,
            ratio_to: None,
            dividend_per_share: None,
            face_value: None,
        };
        let (id, _) = cadb::upsert_action(&conn, "NSE:RELIANCE", None, None, None, &item, "rights", None).unwrap();
        let a = cadb::action(&conn, id).unwrap();
        assert_eq!(action_status(&a, &[]), "notHeld");
        assert_eq!(action_status(&a, &[holding(false, None, None, &["x"])]), "needsInput");
        assert_eq!(action_status(&a, &[holding(false, None, Some(false), &[])]), "declined");
        assert_eq!(action_status(&a, &[holding(false, None, Some(true), &[])]), "ready");
        assert_eq!(action_status(&a, &[holding(false, Some(3), Some(true), &[])]), "created");
        assert_eq!(action_status(&a, &[holding(true, Some(3), Some(true), &[])]), "pushed");
    }
}
