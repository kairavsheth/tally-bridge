//! Push Trades to Tally: per company, an **accurate FIFO replay** of every
//! trade voucher, a **holdings-report quantity gate**, and a chronological
//! push that creates the new vouchers and **re-books** the already-pushed
//! ones whose allocation the new ones change.
//!
//! - **Replay** (`trades::holdings`): the replay starts at `D`, the earliest
//!   pending group's date. Tally's batch snapshot is fetched as of `D` (every
//!   voucher before it, ours and the user's) and **every** active group dated
//!   on/after `D` — pushed and pending — is replayed in date order. So an
//!   earlier trade imported late re-orders the consumption of everything after
//!   it.
//! - **Re-booking**: each pushed group in the window is re-rendered against
//!   the replay. Its *fingerprint* (SHA-256 of a GUID-canonical render — names
//!   swapped for GUIDs, so a master rename alone doesn't count) is compared to
//!   the one stored when it was booked (`trade_booked_vouchers`; groups pushed
//!   before that table fall back to their last pushed XML in the log). A
//!   difference re-books it: the same stable REMOTEID is posted again, which
//!   Tally applies as an ALTER.
//! - **Holdings gate**: the user uploads a holdings report per godown (demat)
//!   (`trades::holding_report`). Each holding the replay moves is compared —
//!   quantity only — with the report at the report's date. A group pushes
//!   only when every holding it moves matches (and it is dated on/before the
//!   report), or the user **overrides** that holding with a reason (friction:
//!   a required comment + a danger confirm on the screen); the reason is stored
//!   on every group pushed under it (`trade_groups.push_override_comment`).
//! - **Partial push**: the push set is the verified groups only, replayed
//!   *without* the held-back ones — so nothing pushed ever draws on a batch a
//!   held-back group would create. A pushed voucher needing a re-book that
//!   isn't itself verified pulls back the pending groups that caused it.
//!   Vouchers post in date order and the run stops at the first failure (later
//!   allocations depend on earlier ones); every success is acknowledged
//!   immediately, so a re-run resumes.
//!
//! Groups store every Tally reference by GUID. Each call re-fetches the
//! company's current masters live (`TallyClient::live_masters`) and works on a
//! **name-resolved copy** of each group ([`resolve_group`]). A reference whose
//! GUID is gone from Tally blocks its group.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use sha2::{Digest, Sha256};
use tauri::State;

use crate::db::{cache, trades as tdb};
use crate::error::{Error, Result};
use crate::models::{
    HoldingOverride, HoldingRow, HoldingsReportFile, HoldingsReportInfo, HoldingsReportRow, HoldingsReportSection,
    HoldingsTarget, HoldingsUploadResult, StockBatchBalance, TallyMasterRef, TradeCompanyPush, TradeGroupRow,
    TradePushSummary, TradeVoucherPreview, TradeVoucherResult,
};
use crate::state::AppState;
use crate::tally::xml::StockBatchSettings;
use crate::tally::{LiveMasters, MasterSet};
use crate::trades::holding_period::{self, InstrumentClass};
use crate::trades::holdings::{fifo_allocate, norm_item, FifoPlan};
use crate::vouchers::trade::{self, RenderedVoucher};

fn with_db<T>(state: &AppState, f: impl FnOnce(&rusqlite::Connection) -> Result<T>) -> Result<T> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock before pushing".into()))?;
    f(conn)
}

/// Fetch a company's current masters live and refresh the cache (and with it
/// every stored display name) from them.
async fn live_masters(state: &AppState, company: &str) -> Result<LiveMasters> {
    let live = state.tally.live_masters(company, MasterSet::ALL).await?;
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        cache::upsert_companies(
            conn,
            &[crate::models::TallyCompany { guid: live.company.guid.clone(), name: live.company.name.clone() }],
        )?;
        cache::upsert_ledgers(conn, company, &live.ledger_list)?;
        cache::upsert_stock_items(conn, company, &live.stock_item_list)?;
        cache::upsert_godowns(conn, company, &live.godown_list)?;
    }
    Ok(live)
}

/// A copy of `g` whose every name is the referenced master's **current** Tally
/// name, looked up by GUID in the live snapshot. A reference without a GUID is
/// blanked (the renderer then blocks with "assign …"); one whose GUID is gone
/// from Tally is blanked too and reported in the returned errors.
pub fn resolve_group(g: &TradeGroupRow, live: &LiveMasters) -> (TradeGroupRow, Vec<String>) {
    let mut r = g.clone();
    let mut errors = Vec::new();

    fn resolve(
        guid: &mut Option<String>,
        name: &mut Option<String>,
        lookup: impl Fn(&str) -> Result<String>,
        errors: &mut Vec<String>,
    ) {
        match guid.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            Some(id) => match lookup(id) {
                Ok(current) => *name = Some(current),
                Err(e) => {
                    errors.push(e.to_string());
                    *guid = None;
                    *name = None;
                }
            },
            None => {
                *guid = None;
                *name = None;
            }
        }
    }
    let ledger = |id: &str| live.ledger(id).map(str::to_string);
    let stock_item = |id: &str| live.stock_item(id).map(str::to_string);
    let godown = |id: &str| live.godown(id).map(str::to_string);

    resolve(&mut r.broker_ledger_guid, &mut r.broker_ledger_name, ledger, &mut errors);
    resolve(&mut r.shares_ledger_guid, &mut r.shares_ledger_name, ledger, &mut errors);
    resolve(&mut r.etf_ledger_guid, &mut r.etf_ledger_name, ledger, &mut errors);
    resolve(&mut r.capital_ledger_guid, &mut r.capital_ledger_name, ledger, &mut errors);
    resolve(&mut r.suspense_ledger_guid, &mut r.suspense_ledger_name, ledger, &mut errors);
    resolve(&mut r.stcg_ledger_guid, &mut r.stcg_ledger_name, ledger, &mut errors);
    resolve(&mut r.ltcg_ledger_guid, &mut r.ltcg_ledger_name, ledger, &mut errors);
    resolve(&mut r.dividend_ledger_guid, &mut r.dividend_ledger_name, ledger, &mut errors);
    resolve(&mut r.godown_guid, &mut r.godown, godown, &mut errors);
    resolve(&mut r.parent_stock_item_guid, &mut r.parent_stock_item, stock_item, &mut errors);
    for c in &mut r.charges {
        resolve(&mut c.ledger_guid, &mut c.ledger_name, ledger, &mut errors);
    }
    for t in &mut r.trades {
        let mut name = Some(t.stock_item.clone());
        resolve(&mut t.stock_item_guid, &mut name, stock_item, &mut errors);
        t.stock_item = name.unwrap_or_default();
    }
    (r, errors)
}

/// `g` with every master name replaced by its GUID — rendered against the same
/// replay it yields a voucher whose bytes change only when what is *booked*
/// changes (amounts, quantities, batches), not when a master is renamed.
fn canonical_group(g: &TradeGroupRow) -> TradeGroupRow {
    let mut c = g.clone();
    c.broker_ledger_name = c.broker_ledger_guid.clone();
    c.shares_ledger_name = c.shares_ledger_guid.clone();
    c.etf_ledger_name = c.etf_ledger_guid.clone();
    c.capital_ledger_name = c.capital_ledger_guid.clone();
    c.suspense_ledger_name = c.suspense_ledger_guid.clone();
    c.stcg_ledger_name = c.stcg_ledger_guid.clone();
    c.ltcg_ledger_name = c.ltcg_ledger_guid.clone();
    c.dividend_ledger_name = c.dividend_ledger_guid.clone();
    c.godown = c.godown_guid.clone();
    c.parent_stock_item = c.parent_stock_item_guid.clone();
    for ch in &mut c.charges {
        ch.ledger_name = ch.ledger_guid.clone();
    }
    for t in &mut c.trades {
        t.stock_item = t.stock_item_guid.clone().unwrap_or_default();
    }
    c
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A group's rendered vouchers with each one's canonical fingerprint.
struct Rendered {
    vouchers: Vec<(RenderedVoucher, String)>,
}

fn render(g: &TradeGroupRow, plan: &FifoPlan) -> Result<Rendered> {
    let real = trade::render_messages(g, plan)?;
    let canon = trade::render_messages(&canonical_group(g), plan)?;
    let fps: HashMap<String, String> = canon.into_iter().map(|v| (v.remote_id, sha256_hex(&v.xml))).collect();
    Ok(Rendered {
        vouchers: real
            .into_iter()
            .map(|v| {
                let fp = fps.get(&v.remote_id).cloned().unwrap_or_default();
                (v, fp)
            })
            .collect(),
    })
}

// --- Inputs ------------------------------------------------------------------

/// What one company's push is computed from (DB side).
struct CompanyData {
    company: String,
    replay_from: NaiveDate,
    /// The replay window: every active group dated on/after `replay_from`.
    groups: Vec<TradeGroupRow>,
    /// Pushed group id -> booked (remote id, fingerprint).
    booked: HashMap<i64, Vec<(String, String)>>,
    /// (pushed group id, remote id) -> last pushed XML, for groups pushed
    /// before booked vouchers were recorded.
    legacy_xml: HashMap<(i64, String), String>,
    /// The holdings-report sections assigned to this company's godowns (one
    /// per godown at most; filled by [`resolve_sections`]).
    reports: Vec<AssignedSection>,
    /// Godown GUID -> (investor names, demat / client codes) on its groups.
    identities: HashMap<String, (Vec<String>, Vec<String>)>,
    /// Stock item GUID -> instrument class override.
    classes: HashMap<String, InstrumentClass>,
    /// ISIN -> stock item GUID (from assigned trade lines).
    isin_items: HashMap<String, String>,
    /// Symbol -> stock item GUID (from assigned trade lines).
    symbol_items: HashMap<String, String>,
    /// Stock item GUID -> (NSE, BSE) tickers.
    tickers: Vec<(String, Option<String>, Option<String>)>,
}

/// The Tally side: live masters, the batch snapshot as of the replay start,
/// and the current snapshot (for the "Tally now" column + consistency).
struct TallyData {
    live: LiveMasters,
    snapshot: Vec<StockBatchBalance>,
    current: Vec<StockBatchBalance>,
    /// Each stock item's batch settings by GUID (`None` = Tally couldn't be
    /// asked; the pre-flight then warns instead of checking).
    batch_settings: Option<HashMap<String, StockBatchSettings>>,
}

fn trade_rid(id: i64) -> String {
    format!("TALLYBRIDGE-TRADE-{id}")
}

fn load_classes(conn: &rusqlite::Connection) -> Result<HashMap<String, InstrumentClass>> {
    let raw: HashMap<String, String> = crate::db::store::get_setting(conn, holding_period::CLASSES_KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(raw.into_iter().filter_map(|(k, v)| Some((k, InstrumentClass::parse(&v)?))).collect())
}

/// Load a company's push inputs; `None` when it has nothing pending.
fn load_company(conn: &rusqlite::Connection, company: &str) -> Result<Option<CompanyData>> {
    let pending = tdb::groups_to_push(conn, company)?;
    let Some(replay_from) = pending.iter().map(|g| g.trade_date).min() else {
        return Ok(None);
    };
    let groups = tdb::groups_for_replay(conn, company, replay_from)?;
    let mut booked = HashMap::new();
    let mut legacy_xml = HashMap::new();
    for g in groups.iter().filter(|g| g.tally_voucher_id.is_some()) {
        let b = tdb::booked_vouchers(conn, g.id)?;
        if b.is_empty() {
            for rid in [trade_rid(g.id), format!("{}-CG", trade_rid(g.id))] {
                if let Some(xml) = tdb::last_pushed_xml(conn, g.id, &rid)? {
                    legacy_xml.insert((g.id, rid), xml);
                }
            }
        }
        booked.insert(g.id, b);
    }
    let mut stmt =
        conn.prepare("SELECT stock_item_guid, nse, bse FROM ca_stock_items WHERE company = ?1")?;
    let tickers = stmt
        .query_map([company], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(Some(CompanyData {
        company: company.to_string(),
        replay_from,
        groups,
        booked,
        legacy_xml,
        reports: Vec::new(),
        identities: tdb::godown_identities(conn, company)?,
        classes: load_classes(conn)?,
        isin_items: tdb::isin_stock_items(conn, company)?,
        symbol_items: tdb::symbol_stock_items(conn, company)?,
        tickers,
    }))
}

async fn load_tally(state: &AppState, data: &CompanyData) -> Result<TallyData> {
    let live = live_masters(state, &data.company).await?;
    let snapshot = state.tally.fetch_stock_holdings_live(&live, data.replay_from).await?;
    // "Now" = the opening of the day after today / the last trade (so every
    // voucher dated up to then counts).
    let last = data.groups.iter().map(|g| g.trade_date).max().unwrap_or(data.replay_from);
    let now = chrono::Local::now().date_naive().max(last).succ_opt().unwrap_or(last);
    let current = state.tally.fetch_stock_holdings_live(&live, now).await?;
    let batch_settings = match state.tally.fetch_stock_batch_settings(&live.company).await {
        Ok(list) => Some(list.into_iter().map(|s| (s.guid.clone(), s)).collect()),
        Err(e) => {
            eprintln!("trade push: could not read stock items' batch settings: {e}");
            None
        }
    };
    Ok(TallyData { live, snapshot, current, batch_settings })
}

// --- Analysis (pure) ---------------------------------------------------------

/// Pre-flight checks on a name-resolved group before anything is posted:
/// Tally must accept its date (on/after the books begin) and every stock item
/// it moves must keep batches with a manufacturing date — each inventory line
/// is written with a batch allocation (batch name + `MFDON`), which an item
/// that isn't batch-wise silently drops, leaving Tally's FIFO lots wrong.
/// An item Tally didn't report a setting for is not blocked.
fn preflight(g: &TradeGroupRow, tally: &TallyData) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(p) = tally.live.company.date_problem(g.trade_date) {
        problems.push(p);
    }
    if let Some(settings) = &tally.batch_settings {
        let mut seen = HashSet::new();
        let items = g
            .trades
            .iter()
            .filter_map(|t| t.stock_item_guid.as_deref())
            .chain(g.parent_stock_item_guid.as_deref());
        for guid in items {
            if !seen.insert(guid) {
                continue;
            }
            let Some(s) = settings.get(guid) else { continue };
            let mut off = Vec::new();
            if s.batch_wise == Some(false) {
                off.push("Maintain in batches");
            }
            if s.mfg_date == Some(false) {
                off.push("Track date of manufacturing");
            }
            if !off.is_empty() {
                problems.push(format!(
                    "stock item \"{}\" has {} turned off in Tally — turn {} on (alter the stock item) so the \
                     voucher's batches are kept",
                    s.name,
                    off.join(" and "),
                    if off.len() == 1 { "it" } else { "them" }
                ));
            }
        }
    }
    problems
}

/// Stock items moved by the pending groups that Tally reported neither batch
/// setting for (absent from its reply, or both fields missing) — the
/// pre-flight couldn't check them, so the push says so instead of staying
/// silent. Names, sorted.
fn unreported_batch_settings(groups: &[TradeGroupRow], settings: &HashMap<String, StockBatchSettings>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in groups.iter().filter(|g| g.tally_voucher_id.is_none()) {
        let lines = g.trades.iter().filter_map(|t| t.stock_item_guid.as_deref().map(|guid| (guid, t.stock_item.as_str())));
        let parent = g.parent_stock_item_guid.as_deref().map(|guid| (guid, g.parent_stock_item.as_deref().unwrap_or(guid)));
        for (guid, label) in lines.chain(parent) {
            let reported = settings.get(guid).is_some_and(|s| s.batch_wise.is_some() || s.mfg_date.is_some());
            if !reported {
                let name = settings.get(guid).map(|s| s.name.clone()).unwrap_or_else(|| label.to_string());
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    out.sort();
    out
}

/// One group's place in the next push.
struct PushItem {
    group_id: i64,
    date: NaiveDate,
    rebook: bool,
    vouchers: Vec<(RenderedVoucher, String)>,
    /// "SBIN in NJ: reason" — stored on the group once pushed.
    override_notes: Vec<String>,
}

struct Analysis {
    push: TradeCompanyPush,
    items: Vec<PushItem>,
}

/// The verification state of one holding (display item, godown).
struct KeyState {
    matched: bool,
    as_of: Option<NaiveDate>,
    override_comment: Option<String>,
    reason: String,
}

fn hkey(item: &str, godown: &str) -> (String, String) {
    (norm_item(item), godown.to_string())
}

/// A holdings-report section assigned to one godown of a company.
#[derive(Debug, Clone)]
struct AssignedSection {
    report: tdb::StoredHoldingReport,
    section: usize,
    label: Option<String>,
    godown_guid: String,
    godown: String,
    /// user | clientCode | investor | holdings
    assigned_by: String,
}

/// Map a section's rows to the company's stock items: the user's mapping,
/// else the ISIN (as assigned on trade lines), else the symbol (as traded),
/// else an NSE/BSE ticker, else the stock item name equal to the row's
/// symbol / name.
fn map_report_rows(
    r: &tdb::StoredHoldingReport,
    range: std::ops::Range<usize>,
    data: &CompanyData,
    live: &LiveMasters,
) -> Vec<HoldingsReportRow> {
    let by_name: HashMap<String, &TallyMasterRef> =
        live.stock_item_list.iter().map(|m| (norm_item(&m.name), m)).collect();
    let name_of = |guid: &str| live.stock_item(guid).ok().map(str::to_string);
    r.report
        .holdings(r.qty_column)
        .into_iter()
        .filter(|h| range.contains(&h.index))
        .map(|h| {
            let mut mapped: Option<(String, String, &str)> = None;
            if let Some((guid, label)) = r.mappings.get(&h.index) {
                mapped = Some((guid.clone(), name_of(guid).unwrap_or_else(|| label.clone()), "user"));
            }
            if mapped.is_none() {
                if let Some(guid) = h.isin.as_deref().and_then(|i| data.isin_items.get(&i.to_ascii_uppercase())) {
                    if let Some(n) = name_of(guid) {
                        mapped = Some((guid.clone(), n, "isin"));
                    }
                }
            }
            if mapped.is_none() {
                if let Some(guid) = h.symbol.as_deref().and_then(|s| data.symbol_items.get(&s.trim().to_ascii_uppercase())) {
                    if let Some(n) = name_of(guid) {
                        mapped = Some((guid.clone(), n, "symbol"));
                    }
                }
            }
            if mapped.is_none() {
                if let Some(sym) = h.symbol.as_deref().map(|s| s.trim().to_ascii_uppercase()) {
                    let hit = data.tickers.iter().find(|(_, nse, bse)| {
                        nse.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&sym))
                            || bse.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&sym))
                    });
                    if let Some((guid, _, _)) = hit {
                        if let Some(n) = name_of(guid) {
                            mapped = Some((guid.clone(), n, "ticker"));
                        }
                    }
                }
            }
            if mapped.is_none() {
                for cand in [h.symbol.as_deref(), h.name.as_deref()].into_iter().flatten() {
                    if let Some(m) = by_name.get(&norm_item(cand)) {
                        mapped = Some((m.guid.clone(), m.name.clone(), "name"));
                        break;
                    }
                }
            }
            HoldingsReportRow {
                index: h.index,
                isin: h.isin,
                symbol: h.symbol,
                name: h.name,
                qty: h.qty,
                stock_item_guid: mapped.as_ref().map(|m| m.0.clone()),
                stock_item: mapped.as_ref().map(|m| m.1.clone()),
                mapped_by: mapped.map(|m| m.2.to_string()),
            }
        })
        .collect()
}

/// The push status of one company — pure over its DB and Tally inputs.
fn analyse(data: &CompanyData, tally: &TallyData, overrides: &[HoldingOverride]) -> Analysis {
    let live = &tally.live;
    let mut blockers = Vec::new();
    let mut warnings = Vec::new();

    // 1. Resolve every group in the window to current names.
    let mut resolved = Vec::with_capacity(data.groups.len());
    let mut broken: HashMap<i64, String> = HashMap::new();
    for g in &data.groups {
        let (r, mut errors) = resolve_group(g, live);
        errors.extend(preflight(&r, tally));
        if !errors.is_empty() {
            broken.insert(g.id, errors.join("; "));
        }
        resolved.push(r);
    }
    if tally.batch_settings.is_none() {
        warnings.push(
            "couldn't read the stock items' batch settings from Tally, so \"Maintain in batches\" / \
             \"Track date of manufacturing\" weren't checked"
                .to_string(),
        );
    }
    if let Some(settings) = &tally.batch_settings {
        let unknown = unreported_batch_settings(&resolved, settings);
        if !unknown.is_empty() {
            let shown: Vec<&str> = unknown.iter().take(5).map(String::as_str).collect();
            let more = if unknown.len() > shown.len() { format!(" and {} more", unknown.len() - shown.len()) } else { String::new() };
            warnings.push(format!(
                "Tally didn't report \"Maintain in batches\" / \"Track date of manufacturing\" for {}{more}, so \
                 they weren't checked — make sure both are on for these stock items",
                shown.join(", ")
            ));
        }
    }
    let pending: HashSet<i64> = resolved.iter().filter(|g| g.tally_voucher_id.is_none()).map(|g| g.id).collect();
    let by_id: HashMap<i64, &TradeGroupRow> = resolved.iter().map(|g| (g.id, g)).collect();
    let class_names: HashMap<String, InstrumentClass> = data
        .classes
        .iter()
        .filter_map(|(guid, c)| Some((live.stock_item(guid).ok()?.to_string(), *c)))
        .collect();
    let replay = |ids: &dyn Fn(i64) -> bool| -> FifoPlan {
        let subset: Vec<TradeGroupRow> = resolved.iter().filter(|g| ids(g.id)).cloned().collect();
        let mut p = fifo_allocate(&tally.snapshot, &subset);
        p.set_instrument_classes(class_names.clone());
        p
    };

    // 2. The full replay (every group) — the projection the report must match.
    let full = replay(&|_| true);

    // Consistency: replaying only what we pushed must give what Tally holds
    // now; a gap means stock entries Tally Bridge didn't make on/after D.
    let pushed_only = replay(&|id| !pending.contains(&id));
    let mut current: HashMap<(String, String), (String, i64)> = HashMap::new();
    for b in &tally.current {
        if let Some(gd) = b.godown.as_deref() {
            let e = current.entry(hkey(&b.stock_item, gd)).or_insert_with(|| (b.stock_item.clone(), 0));
            e.1 += b.qty;
        }
    }
    let tally_now = |item: &str, godown: &str| current.get(&hkey(item, godown)).map(|e| e.1).unwrap_or(0);
    {
        let mut keys: HashSet<(String, String)> = pushed_only.keys().into_iter().collect();
        keys.extend(current.iter().map(|(k, (item, _))| (item.clone(), k.1.clone())));
        let mut keys: Vec<_> = keys.into_iter().collect();
        keys.sort();
        let mut seen = HashSet::new();
        for (item, godown) in keys {
            if !seen.insert(hkey(&item, &godown)) {
                continue;
            }
            let expect = pushed_only.qty_at(&item, &godown, None, |_| true);
            let now = tally_now(&item, &godown);
            if expect != now {
                warnings.push(format!(
                    "{item} in {godown}: Tally holds {now} but Tally Bridge's own vouchers since {} account for \
                     {expect} — a stock entry on/after that date was made or edited outside Tally Bridge, and \
                     the FIFO replay can't see it",
                    data.replay_from.format("%d-%m-%Y")
                ));
            }
        }
    }

    // 3. Holdings comparison over the godowns the replayed groups book into
    //    (pending ones, and pushed ones that may need a re-book).
    let mut godowns: Vec<TallyMasterRef> = Vec::new();
    for g in &resolved {
        if let (Some(name), Some(guid)) = (g.godown.as_deref(), g.godown_guid.as_deref()) {
            if !godowns.iter().any(|m| m.guid == guid) {
                godowns.push(TallyMasterRef { name: name.to_string(), guid: guid.to_string(), ..Default::default() });
            }
        }
    }
    godowns.sort_by(|a, b| a.name.cmp(&b.name));
    let mut reports = Vec::new();
    // godown name -> (as_of, item key -> (item, report qty))
    type ReportQty = HashMap<(String, String), (String, i64)>;
    let mut report_qty: HashMap<String, (NaiveDate, ReportQty)> = HashMap::new();
    for a in &data.reports {
        let r = &a.report;
        let godown = live.godown(&a.godown_guid).map(str::to_string).unwrap_or_else(|_| a.godown.clone());
        let sec = &r.report.sections()[a.section];
        let rows = map_report_rows(r, sec.start..sec.end, data, live);
        let mut q: HashMap<(String, String), (String, i64)> = HashMap::new();
        for row in &rows {
            if let Some(item) = row.stock_item.as_deref() {
                q.entry(hkey(item, &godown)).or_insert_with(|| (item.to_string(), 0)).1 += row.qty;
            }
        }
        report_qty.insert(godown.clone(), (r.as_of, q));
        reports.push(HoldingsReportInfo {
            id: r.id,
            section: a.section,
            label: a.label.clone(),
            company: data.company.clone(),
            godown_guid: a.godown_guid.clone(),
            godown,
            file_name: r.file_name.clone(),
            as_of: r.as_of,
            as_of_source: r.as_of_source.clone(),
            uploaded_at: r.uploaded_at.clone(),
            assigned_by: a.assigned_by.clone(),
            headers: r.report.headers.clone(),
            qty_columns: r.report.qty_columns.clone(),
            qty_column: r.qty_column,
            rows,
        });
    }
    let override_of = |item: &str, godown: &str| -> Option<String> {
        overrides
            .iter()
            .find(|o| o.company == data.company && o.godown == godown && norm_item(&o.stock_item) == norm_item(item))
            .map(|o| o.comment.trim().to_string())
            .filter(|c| !c.is_empty())
    };

    let godown_names: HashSet<&str> = godowns.iter().map(|m| m.name.as_str()).collect();
    let mut row_keys: Vec<(String, String)> =
        full.keys().into_iter().filter(|(_, gd)| godown_names.contains(gd.as_str())).collect();
    for (gd, (_, q)) in &report_qty {
        if godown_names.contains(gd.as_str()) {
            for (item, _) in q.values() {
                if !row_keys.iter().any(|(i, g)| g == gd && norm_item(i) == norm_item(item)) {
                    row_keys.push((item.clone(), gd.clone()));
                }
            }
        }
    }
    row_keys.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    let item_guid: HashMap<String, String> =
        live.stock_item_list.iter().map(|m| (norm_item(&m.name), m.guid.clone())).collect();
    let godown_guid: HashMap<&str, &str> = godowns.iter().map(|m| (m.name.as_str(), m.guid.as_str())).collect();

    let mut key_state: HashMap<(String, String), KeyState> = HashMap::new();
    let mut holdings = Vec::new();
    for (item, godown) in row_keys {
        let report = report_qty.get(&godown);
        let as_of = report.map(|r| r.0);
        let projected = full.qty_at(&item, &godown, as_of, |_| true);
        let without_pending = full.qty_at(&item, &godown, as_of, |id| !pending.contains(&id));
        let rq = report.map(|r| r.1.get(&hkey(&item, &godown)).map(|e| e.1).unwrap_or(0));
        let now = tally_now(&item, &godown);
        if now == 0 && projected == 0 && rq.unwrap_or(0) == 0 && full.baseline_qty(&item, &godown) == 0 {
            // Nothing held, ever, and nothing in the report: but a group may
            // still move it within the window (bought and sold) — verified.
            key_state.insert(hkey(&item, &godown), KeyState {
                matched: report.is_some(),
                as_of,
                override_comment: override_of(&item, &godown),
                reason: format!("no holdings report for {godown}"),
            });
            continue;
        }
        let (status, reason) = match rq {
            None => ("noReport", format!("no holdings report for {godown}")),
            Some(q) if q == projected => ("matched", String::new()),
            Some(q) => (
                "mismatch",
                format!("{item} in {godown}: projected {projected}, holdings report {q} (as of {})", as_of.unwrap()),
            ),
        };
        let ov = if status == "matched" { None } else { override_of(&item, &godown) };
        key_state.insert(hkey(&item, &godown), KeyState {
            matched: status == "matched",
            as_of,
            override_comment: ov.clone(),
            reason,
        });
        let class = full.instrument_class(&item, None, &item, None);
        // A line's ISIN refines the default class.
        let class = if full.has_class_override(&item) {
            class
        } else {
            resolved
                .iter()
                .flat_map(|g| &g.trades)
                .find(|t| norm_item(&t.stock_item) == norm_item(&item))
                .map(|t| holding_period::default_class(t.isin.as_deref(), &t.symbol, t.security_name.as_deref()))
                .unwrap_or(class)
        };
        holdings.push(HoldingRow {
            stock_item_guid: item_guid.get(&norm_item(&item)).cloned(),
            stock_item: item.clone(),
            godown_guid: godown_guid.get(godown.as_str()).map(|s| s.to_string()),
            godown,
            tally_qty: now,
            pending_qty: projected - without_pending,
            projected,
            report_qty: rq,
            as_of,
            status: status.to_string(),
            override_comment: ov,
            instrument_class: class.as_str().to_string(),
            class_overridden: full.has_class_override(&item),
        });
    }

    // Is a group verified? Every holding it moves matched (and the group dated
    // within the report) or overridden.
    let verify = |g: &TradeGroupRow, plan: &FifoPlan| -> (bool, Vec<String>, Vec<String>) {
        let mut reasons = Vec::new();
        let mut notes = Vec::new();
        for (item, godown) in plan.touched(g.id) {
            match key_state.get(&hkey(&item, &godown)) {
                Some(KeyState { override_comment: Some(c), .. }) => notes.push(format!("{item} in {godown}: {c}")),
                Some(KeyState { matched: true, as_of: Some(d), .. }) if g.trade_date <= *d => {}
                Some(KeyState { matched: true, as_of: Some(d), .. }) => reasons.push(format!(
                    "{item} in {godown}: dated after the holdings report (as of {d})"
                )),
                Some(s) => reasons.push(s.reason.clone()),
                None => match override_of(&item, &godown) {
                    Some(c) => notes.push(format!("{item} in {godown}: {c}")),
                    None => reasons.push(format!("no holdings report for {godown}")),
                },
            }
        }
        reasons.dedup();
        (reasons.is_empty(), reasons, notes)
    };

    // 4. The push set: verified, renderable pending groups — replayed without
    //    the held-back ones, shrunk until every needed re-book is pushable.
    let full_render: HashMap<i64, Result<Rendered>> =
        resolved.iter().map(|g| (g.id, render(g, &full))).collect();
    let mut cand: HashSet<i64> = pending
        .iter()
        .copied()
        .filter(|id| !broken.contains_key(id) && full_render[id].is_ok() && verify(by_id[id], &full).0)
        .collect();
    let pushed_plan = &pushed_only;
    let stale = |id: i64, r: &Rendered| -> bool {
        let booked = &data.booked[&id];
        if booked.is_empty() {
            // Pushed before fingerprints were recorded: compare real XML.
            r.vouchers.iter().any(|(v, _)| data.legacy_xml.get(&(id, v.remote_id.clone())) != Some(&v.xml))
        } else {
            r.vouchers.len() != booked.len()
                || r.vouchers.iter().any(|(v, fp)| !booked.iter().any(|(rid, bfp)| *rid == v.remote_id && bfp == fp))
        }
    };
    let (plan_s, rebooks, bad_rebooks) = loop {
        let plan_s = replay(&|id| !pending.contains(&id) || cand.contains(&id));
        let mut drop: HashSet<i64> = cand.iter().copied().filter(|id| render(by_id[id], &plan_s).is_err()).collect();
        let mut rebooks = Vec::new();
        let mut bad = Vec::new();
        for g in resolved.iter().filter(|g| !pending.contains(&g.id)) {
            match render(g, &plan_s) {
                Ok(r) if !stale(g.id, &r) => {}
                Ok(r) if !broken.contains_key(&g.id) && verify(g, &plan_s).0 => rebooks.push((g.id, r)),
                other => {
                    let why = match (&other, broken.get(&g.id)) {
                        (_, Some(b)) => b.clone(),
                        (Err(e), _) => e.to_string(),
                        (Ok(_), _) => verify(g, &plan_s).1.join("; "),
                    };
                    bad.push((g.id, why));
                }
            }
        }
        for (bid, _) in &bad {
            let b = by_id[bid];
            // Already stale without any candidate? Then the candidates didn't
            // cause it (it's reported, not pulled back on).
            let caused = match render(b, pushed_plan) {
                Ok(r) => !stale(*bid, &r),
                Err(_) => false,
            };
            if !caused {
                continue;
            }
            let keys: HashSet<(String, String)> = plan_s.touched(*bid).into_iter().collect();
            let mut hit: Vec<i64> = cand
                .iter()
                .copied()
                .filter(|c| by_id[c].trade_date <= b.trade_date && plan_s.touched(*c).iter().any(|k| keys.contains(k)))
                .collect();
            if hit.is_empty() {
                // Linked through a chain we can't see: be conservative.
                hit = cand.iter().copied().filter(|c| by_id[c].trade_date <= b.trade_date).collect();
            }
            drop.extend(hit);
        }
        if drop.is_empty() {
            break (plan_s, rebooks, bad);
        }
        cand.retain(|id| !drop.contains(id));
    };
    for (id, why) in &bad_rebooks {
        let g = by_id[id];
        blockers.push(format!(
            "{} {} (pushed): its booked voucher no longer matches the FIFO replay but can't be re-booked — {why}",
            g.investor, g.trade_date
        ));
    }

    // 5. Previews + the ordered push items.
    let mut vouchers: Vec<TradeVoucherPreview> = Vec::new();
    let mut items = Vec::new();
    let (mut ready, mut blocked, mut unverified) = (0i64, 0i64, 0i64);
    for g in resolved.iter().filter(|g| pending.contains(&g.id)) {
        let in_push = cand.contains(&g.id);
        let plan = if in_push { &plan_s } else { &full };
        let (ok, reasons, notes) = verify(g, plan);
        let mut previews = trade::previews(g, plan);
        let is_blocked = broken.contains_key(&g.id) || previews.iter().any(|v| v.blocked);
        for v in &mut previews {
            if let Some(reason) = broken.get(&g.id) {
                v.blocked = true;
                v.block_reason = Some(reason.clone());
            }
            v.verified = ok;
            v.verify_reason = (!ok).then(|| reasons.join("; "));
            v.overrides = notes.clone();
            v.will_push = in_push;
        }
        if is_blocked {
            blocked += 1;
            if let Some(v) = previews.iter().find(|v| v.blocked) {
                blockers.push(format!("{} {}: {}", g.investor, g.trade_date, v.block_reason.as_deref().unwrap_or("blocked")));
            }
        } else if in_push {
            ready += 1;
        } else {
            unverified += 1;
        }
        vouchers.extend(previews);
        if in_push {
            if let Ok(r) = render(g, &plan_s) {
                items.push(PushItem { group_id: g.id, date: g.trade_date, rebook: false, vouchers: r.vouchers, override_notes: notes });
            }
        }
    }
    let rebook_groups = rebooks.len() as i64;
    for (id, r) in rebooks {
        let g = by_id[&id];
        let (_, _, notes) = verify(g, &plan_s);
        let mut previews = trade::previews(g, &plan_s);
        for v in &mut previews {
            v.rebook = true;
            v.verified = true;
            v.overrides = notes.clone();
            v.push_override_comment = g.push_override_comment.clone();
            v.will_push = true;
        }
        vouchers.extend(previews);
        items.push(PushItem { group_id: id, date: g.trade_date, rebook: true, vouchers: r.vouchers, override_notes: notes });
    }
    vouchers.sort_by(|a, b| a.date.cmp(&b.date).then(a.group_id.cmp(&b.group_id)).then(a.capital_gains.cmp(&b.capital_gains)));
    items.sort_by(|a, b| a.date.cmp(&b.date).then(a.group_id.cmp(&b.group_id)));

    Analysis {
        push: TradeCompanyPush {
            company: data.company.clone(),
            replay_from: data.replay_from,
            holdings,
            godowns,
            reports,
            vouchers,
            ready_groups: ready,
            rebook_groups,
            blocked_groups: blocked,
            unverified_groups: unverified,
            blockers,
            warnings,
            holdings_unavailable: false,
            ready_to_push: !items.is_empty(),
        },
        items,
    }
}

/// A company whose Tally side couldn't be read: listed, nothing pushable.
fn unavailable(data: &CompanyData, reason: String) -> TradeCompanyPush {
    TradeCompanyPush {
        company: data.company.clone(),
        replay_from: data.replay_from,
        holdings: Vec::new(),
        godowns: Vec::new(),
        reports: Vec::new(),
        vouchers: Vec::new(),
        ready_groups: 0,
        rebook_groups: 0,
        blocked_groups: data.groups.iter().filter(|g| g.tally_voucher_id.is_none()).count() as i64,
        unverified_groups: 0,
        blockers: vec![reason],
        warnings: Vec::new(),
        holdings_unavailable: true,
        ready_to_push: false,
    }
}

fn check_overrides(overrides: &[HoldingOverride]) -> Result<()> {
    if overrides.iter().any(|o| o.comment.trim().is_empty()) {
        return Err(Error::InvalidInput("every holdings override needs a reason".into()));
    }
    Ok(())
}

// --- Holdings-report sections -> godowns ------------------------------------

/// The full replay of one company (every group in its window), name-resolved
/// — the projection a report section is compared against.
fn full_plan(data: &CompanyData, tally: &TallyData) -> FifoPlan {
    let resolved: Vec<TradeGroupRow> = data.groups.iter().map(|g| resolve_group(g, &tally.live).0).collect();
    fifo_allocate(&tally.snapshot, &resolved)
}

/// Every godown a section can go to: those the companies' groups book into.
fn targets_of(companies: &[(CompanyData, TallyData)]) -> Vec<HoldingsTarget> {
    let mut out: Vec<HoldingsTarget> = Vec::new();
    for (data, tally) in companies {
        for g in &data.groups {
            let Some(guid) = g.godown_guid.as_deref().filter(|s| !s.is_empty()) else { continue };
            if out.iter().any(|t| t.company == data.company && t.godown_guid == guid) {
                continue;
            }
            let godown = tally.live.godown(guid).map(str::to_string).unwrap_or_else(|_| g.godown.clone().unwrap_or_default());
            out.push(HoldingsTarget { company: data.company.clone(), godown_guid: guid.to_string(), godown });
        }
    }
    out
}

/// Resolve every report section to a godown — the user's decision, else the
/// automatic match (`trades::holding_match`) — keep the **newest** report
/// (as-of date, then upload) per godown, and hand each company its assigned
/// sections. Returns the files with every section's verdict for the screen.
fn resolve_sections(
    companies: &mut [(CompanyData, TallyData)],
    reports: &[tdb::StoredHoldingReport],
) -> (Vec<HoldingsReportFile>, Vec<HoldingsTarget>) {
    use crate::trades::holding_match::{choose, overlap, same_code, same_investor, Candidate};
    let targets = targets_of(companies);
    let plans: Vec<FifoPlan> = companies.iter().map(|(d, t)| full_plan(d, t)).collect();
    let company_ix: HashMap<String, usize> =
        companies.iter().enumerate().map(|(i, (d, _))| (d.company.clone(), i)).collect();

    // (report position, section) -> (target index, assigned_by)
    let mut chosen: Vec<((usize, usize), usize, String)> = Vec::new();
    let mut files: Vec<HoldingsReportFile> = Vec::new();
    for (ri, r) in reports.iter().enumerate() {
        let mut sections = Vec::new();
        for (si, sec) in r.report.sections().iter().enumerate() {
            let mut out = HoldingsReportSection {
                index: si,
                label: sec.label.clone(),
                client_code: sec.client_code.clone(),
                rows: sec.end - sec.start,
                status: "unassigned".into(),
                target: None,
                assigned_by: None,
                note: None,
                candidates: Vec::new(),
            };
            // Each candidate godown: identity from the books, overlap from the
            // replay at the report date.
            let cands: Vec<Candidate> = targets
                .iter()
                .map(|t| {
                    let ci = company_ix[&t.company];
                    let (data, tally) = &companies[ci];
                    let (investors, codes) = data.identities.get(&t.godown_guid).cloned().unwrap_or_default();
                    let rows: Vec<(Option<String>, i64)> = map_report_rows(r, sec.start..sec.end, data, &tally.live)
                        .into_iter()
                        .map(|row| (row.stock_item, row.qty))
                        .collect();
                    let ov = overlap(&rows, |item| plans[ci].qty_at(item, &t.godown, Some(r.as_of), |_| true));
                    Candidate { investors, codes, overlap: ov }
                })
                .collect();
            let verdict = choose(sec.label.as_deref(), sec.client_code.as_deref(), &cands);
            out.candidates = verdict.ranked.iter().map(|&i| (targets[i].clone(), cands[i].overlap)).collect();
            match r.decisions.get(&si) {
                Some(tdb::SectionDecision::Ignored) => out.status = "ignored".into(),
                Some(tdb::SectionDecision::Assigned { company, godown_guid, godown }) => {
                    match targets.iter().position(|t| &t.company == company && &t.godown_guid == godown_guid) {
                        Some(ti) => chosen.push(((ri, si), ti, "user".into())),
                        None => {
                            out.status = "assigned".into();
                            out.assigned_by = Some("user".into());
                            out.target = Some(HoldingsTarget {
                                company: company.clone(),
                                godown_guid: godown_guid.clone(),
                                godown: godown.clone(),
                            });
                            out.note = Some("that godown has nothing pending to push".into());
                        }
                    }
                }
                None => match (verdict.chosen, verdict.by) {
                    (Some(ti), Some(by)) => chosen.push(((ri, si), ti, by.as_str().to_string())),
                    _ => {
                        let known = cands.iter().any(|c| {
                            sec.label.as_deref().is_some_and(|l| c.investors.iter().any(|i| same_investor(l, i)))
                                || sec.client_code.as_deref().is_some_and(|k| c.codes.iter().any(|x| same_code(k, x)))
                        });
                        out.note = Some(match (&sec.label, &sec.client_code) {
                            (None, None) => "the file names no investor and no godown's holdings clearly match — choose its godown".into(),
                            _ if !known => "no godown with pending trades belongs to this investor — ignore it or choose a godown".into(),
                            _ => "this investor has several godowns and the holdings don't tell them apart — choose one".into(),
                        })
                    }
                },
            }
            sections.push(out);
        }
        files.push(HoldingsReportFile {
            id: r.id,
            file_name: r.file_name.clone(),
            as_of: r.as_of,
            as_of_source: r.as_of_source.clone(),
            uploaded_at: r.uploaded_at.clone(),
            headers: r.report.headers.clone(),
            qty_columns: r.report.qty_columns.clone(),
            qty_column: r.qty_column,
            sections,
        });
    }

    // Newest report per godown wins (`reports` is newest first); a user
    // assignment beats an automatic one on the same report date.
    chosen.sort_by(|a, b| {
        let (ra, rb) = (&reports[a.0 .0], &reports[b.0 .0]);
        rb.as_of
            .cmp(&ra.as_of)
            .then((b.2 == "user").cmp(&(a.2 == "user")))
            .then(rb.id.cmp(&ra.id))
    });
    let mut taken: HashMap<usize, (usize, usize)> = HashMap::new();
    for ((ri, si), ti, by) in chosen {
        let sec = &mut files[ri].sections[si];
        sec.target = Some(targets[ti].clone());
        sec.assigned_by = Some(by.clone());
        if let Some(&(wr, _)) = taken.get(&ti) {
            sec.status = "superseded".into();
            sec.note = Some(format!(
                "{} (as of {}) is used for this godown",
                reports[wr].file_name,
                reports[wr].as_of.format("%d-%m-%Y")
            ));
            continue;
        }
        sec.status = "assigned".into();
        taken.insert(ti, (ri, si));
        let t = &targets[ti];
        let ci = company_ix[&t.company];
        companies[ci].0.reports.push(AssignedSection {
            report: reports[ri].clone(),
            section: si,
            label: reports[ri].report.sections()[si].label.clone(),
            godown_guid: t.godown_guid.clone(),
            godown: t.godown.clone(),
            assigned_by: by,
        });
    }
    (files, targets)
}

/// Everything a push overview / push needs: every company with pending groups
/// (with its Tally side, or why it's unreachable) and the resolved reports.
struct Gathered {
    companies: Vec<(CompanyData, TallyData)>,
    unreachable: Vec<(CompanyData, String)>,
    reports: Vec<HoldingsReportFile>,
    targets: Vec<HoldingsTarget>,
}

async fn gather(state: &AppState) -> Result<Gathered> {
    let (datas, reports) = with_db(state, |conn| {
        let mut out = Vec::new();
        for company in tdb::companies_with_pending(conn)? {
            if let Some(d) = load_company(conn, &company)? {
                out.push(d);
            }
        }
        Ok((out, tdb::holding_reports(conn)?))
    })?;
    let mut companies = Vec::new();
    let mut unreachable = Vec::new();
    for data in datas {
        match load_tally(state, &data).await {
            Ok(t) => companies.push((data, t)),
            Err(e) => unreachable.push((data, e.to_string())),
        }
    }
    let (reports, targets) = resolve_sections(&mut companies, &reports);
    Ok(Gathered { companies, unreachable, reports, targets })
}

// --- Commands ----------------------------------------------------------------

/// Overview for the Push Trades to Tally screen: per company with pending
/// groups, the holdings comparison, the reports, and the voucher previews —
/// computed with the user's current (unsaved) holdings `overrides`.
#[tauri::command]
pub async fn trade_push_overview(
    state: State<'_, AppState>,
    overrides: Option<Vec<HoldingOverride>>,
) -> Result<TradePushSummary> {
    let overrides = overrides.unwrap_or_default();
    check_overrides(&overrides)?;
    let g = gather(&state).await?;
    let mut companies = Vec::new();
    let mut warnings = Vec::new();
    for (data, tally) in &g.companies {
        companies.push(analyse(data, tally, &overrides).push);
    }
    for (data, e) in &g.unreachable {
        let label = with_db(&state, |c| Ok(cache::company_label(c, &data.company)))?;
        warnings.push(format!("could not read {label} from Tally ({e}); its vouchers can't be pushed until it's reachable"));
        companies.push(unavailable(data, format!("Tally unreachable: {e}")));
    }
    Ok(TradePushSummary { companies, warnings, reports: g.reports, targets: g.targets })
}

/// Push one company (GUID): create the verified pending vouchers and re-book
/// the pushed ones whose allocation changed, chronologically. Everything is
/// re-fetched and re-computed here (never trusting a stale preview) —
/// including which report section checks which godown. Each success is
/// acknowledged immediately; the run stops at the first failure.
#[tauri::command]
pub async fn push_trade_vouchers(
    state: State<'_, AppState>,
    company: String,
    overrides: Option<Vec<HoldingOverride>>,
) -> Result<Vec<TradeVoucherResult>> {
    let r = push_trade_vouchers_run(state, company, overrides).await;
    crate::telemetry::capture(match &r {
        Ok(v) => crate::telemetry::push_done(
            "trade",
            v.iter().filter(|x| x.ok).count() as i64,
            v.iter().filter(|x| !x.ok).count() as i64,
        ),
        Err(e) => crate::telemetry::push_failed("trade", crate::telemetry::ErrorKind::of(e)),
    });
    r
}

async fn push_trade_vouchers_run(
    state: State<'_, AppState>,
    company: String,
    overrides: Option<Vec<HoldingOverride>>,
) -> Result<Vec<TradeVoucherResult>> {
    let overrides = overrides.unwrap_or_default();
    check_overrides(&overrides)?;
    let g = gather(&state).await?;
    if let Some((_, e)) = g.unreachable.iter().find(|(d, _)| d.company == company) {
        return Err(Error::Tally(e.clone()));
    }
    let Some((data, tally)) = g.companies.iter().find(|(d, _)| d.company == company) else {
        return Ok(Vec::new());
    };
    let analysis = analyse(data, tally, &overrides);
    if analysis.items.is_empty() {
        return Err(Error::InvalidInput(
            "nothing is ready to push for this company — match the holdings (or override) and resolve the blockers first"
                .into(),
        ));
    }

    let mut results = Vec::with_capacity(analysis.items.len());
    for item in analysis.items {
        let mut ok = true;
        let mut last_response = None;
        let mut error = None;
        for (v, fingerprint) in &item.vouchers {
            let outcome = state.tally.push_voucher(&tally.live.company, &v.xml).await;
            let posted = with_db(&state, |conn| match outcome {
                Ok(body) => {
                    let parsed = crate::tally::xml::parse_voucher_response(&body);
                    tdb::log_trade_voucher(conn, item.group_id, &v.xml, Some(&body), parsed.is_ok())?;
                    if parsed.is_ok() {
                        tdb::record_booked_voucher(conn, item.group_id, &v.remote_id, fingerprint, &v.xml)?;
                    }
                    Ok((Some(body), parsed.err().map(|e| e.to_string())))
                }
                Err(e) => {
                    tdb::log_trade_voucher(conn, item.group_id, &v.xml, None, false)?;
                    Ok((None, Some(e.to_string())))
                }
            })?;
            last_response = posted.0;
            if let Some(e) = posted.1 {
                ok = false;
                error = Some(e);
                break;
            }
        }
        if ok {
            with_db(&state, |conn| {
                if !item.rebook {
                    tdb::mark_group_pushed(conn, item.group_id, &trade_rid(item.group_id))?;
                }
                if !item.override_notes.is_empty() {
                    tdb::append_push_override(conn, item.group_id, &item.override_notes.join("\n"))?;
                }
                Ok(())
            })?;
        }
        results.push(TradeVoucherResult {
            group_id: item.group_id,
            rebook: item.rebook,
            ok,
            tally_response: last_response,
            error,
        });
        if !ok {
            break; // later allocations depend on this one
        }
    }
    Ok(results)
}

/// Upload holdings reports (several files at once; one file may cover several
/// investors). The as-of date is read from each file, else assumed today
/// (flagged so the user confirms it). Each file's outcome is reported; a file
/// that doesn't parse doesn't stop the others.
#[tauri::command]
pub fn upload_trade_holdings_reports(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<Vec<HoldingsUploadResult>> {
    let today = chrono::Local::now().date_naive();
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let path = std::path::PathBuf::from(path);
        let file_name = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let parsed = std::fs::read(&path)
            .map_err(Error::from)
            .and_then(|bytes| Ok((crate::trades::holding_report::parse(&path, &bytes)?, sha256_hex_bytes(&bytes))));
        let result = parsed.and_then(|(report, hash)| {
            let (as_of, source) = match report.as_of {
                Some(d) => (d, "file"),
                None => (today, "assumed"),
            };
            with_db(&state, |conn| tdb::save_holding_report(conn, &file_name, &hash, as_of, source, &report))
                .map(|id| (id, report.sections().len()))
        });
        out.push(match result {
            Ok((id, sections)) => HoldingsUploadResult { file_name, report_id: Some(id), sections, error: None },
            Err(e) => HoldingsUploadResult { file_name, report_id: None, sections: 0, error: Some(e.to_string()) },
        });
    }
    Ok(out)
}

fn sha256_hex_bytes(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// Assign a report section to a company's godown, ignore it, or (neither)
/// return it to the automatic match.
#[tauri::command]
pub fn assign_trade_holdings_section(
    state: State<'_, AppState>,
    id: i64,
    section: usize,
    company: Option<String>,
    godown_guid: Option<String>,
    ignored: bool,
) -> Result<()> {
    with_db(&state, |conn| {
        let decision = match (ignored, company, godown_guid) {
            (true, _, _) => Some(tdb::SectionDecision::Ignored),
            (false, Some(company), Some(godown_guid)) => {
                let (godowns, _) = cache::read_godowns(conn, &company)?;
                let godown = godowns
                    .iter()
                    .find(|g| g.guid == godown_guid)
                    .map(|g| g.name.clone())
                    .ok_or_else(|| Error::InvalidInput("unknown godown — refresh the push screen".into()))?;
                Some(tdb::SectionDecision::Assigned { company, godown_guid, godown })
            }
            (false, None, None) => None,
            _ => return Err(Error::InvalidInput("choose both the company and the godown".into())),
        };
        tdb::set_section_decision(conn, id, section, decision.as_ref())
    })
}

/// Change a holdings report's quantity column / as-of date, or map one of
/// its rows to a stock item (`stock_item_guid: None` clears the mapping).
#[tauri::command]
pub fn update_trade_holdings_report(
    state: State<'_, AppState>,
    id: i64,
    qty_column: Option<usize>,
    as_of: Option<NaiveDate>,
    map_row: Option<usize>,
    stock_item_guid: Option<String>,
) -> Result<()> {
    with_db(&state, |conn| {
        let map = match map_row {
            None => None,
            Some(row) => Some((
                row,
                match stock_item_guid.as_deref().filter(|g| !g.is_empty()) {
                    None => None,
                    Some(guid) => {
                        let name = cache::stock_item_name(conn, guid)?
                            .ok_or_else(|| Error::InvalidInput("unknown stock item".into()))?;
                        Some((guid.to_string(), name))
                    }
                },
            )),
        };
        tdb::update_holding_report(conn, id, qty_column, as_of, map)
    })
}

/// Retire a holdings report.
#[tauri::command]
pub fn remove_trade_holdings_report(state: State<'_, AppState>, id: i64) -> Result<()> {
    with_db(&state, |conn| tdb::remove_holding_report(conn, id))
}

/// Set (or clear, `class: None`) a stock item's instrument class — the
/// holding-period rule its capital gains use.
#[tauri::command]
pub fn set_trade_instrument_class(
    state: State<'_, AppState>,
    stock_item_guid: String,
    class: Option<String>,
) -> Result<()> {
    with_db(&state, |conn| {
        let mut raw: HashMap<String, String> = crate::db::store::get_setting(conn, holding_period::CLASSES_KEY)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        match class.as_deref() {
            Some(c) => {
                InstrumentClass::parse(c).ok_or_else(|| Error::InvalidInput(format!("unknown instrument class {c}")))?;
                raw.insert(stock_item_guid, c.to_string());
            }
            None => {
                raw.remove(&stock_item_guid);
            }
        }
        crate::db::store::set_setting(conn, holding_period::CLASSES_KEY, &serde_json::to_string(&raw).unwrap_or_default())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TallyLedger, TallyMasterRef, TradeCharge, TradeLine};
    use crate::tally::LiveCompany;
    use crate::trades::holding_report::ParsedHoldingReport;

    /// A c1 group whose names are stale labels (the live masters below carry
    /// the current ones) and whose Shares ledger is gone from Tally.
    fn group() -> TradeGroupRow {
        let named = |n: &str| Some(n.to_string());
        TradeGroupRow {
            company: named("c1"),
            broker_ledger_guid: named("c1-l1"),
            broker_ledger_name: named("NJ (old name)"),
            shares_ledger_guid: named("c1-gone"),
            shares_ledger_name: named("Shares"),
            godown_guid: named("c1-g1"),
            godown: named("Old godown"),
            ..crate::test_support::trade_group(1, "2026-04-01")
        }
    }

    /// An SBIN line, assigned to c1's stock item.
    fn line(id: i64, action: &str, qty: i64, rate: i64) -> TradeLine {
        TradeLine {
            isin: Some("INE062A01020".into()),
            stock_item_guid: Some("c1-s1".into()),
            ..crate::test_support::trade_line(id, "SBIN", action, qty, rate)
        }
    }

    fn live() -> LiveMasters {
        let l = |guid: &str, name: &str| TallyLedger { guid: guid.into(), name: name.into(), ..Default::default() };
        LiveMasters::from_lists(
            LiveCompany { guid: "c1".into(), name: "Acme".into(), ..Default::default() },
            vec![
                l("c1-l1", "NJ India Invest"),
                l("c1-l2", "Brokerage"),
                l("c1-sh", "Shares"),
                l("c1-stcg", "STCG"),
                l("c1-ltcg", "LTCG"),
                l("c1-cap", "Capitalise"),
            ],
            vec![TallyMasterRef { guid: "c1-s1".into(), name: "State Bank of India".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c1-g1".into(), name: "NJ Demat".into(), ..Default::default() }],
        )
    }

    /// A ready group of `trades` on `date` (pushed when `voucher` is set).
    fn ready(id: i64, date: &str, trades: Vec<TradeLine>, voucher: bool) -> TradeGroupRow {
        let mut g = group();
        g.id = id;
        g.trade_date = NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap();
        g.shares_ledger_guid = Some("c1-sh".into());
        g.stcg_ledger_guid = Some("c1-stcg".into());
        g.ltcg_ledger_guid = Some("c1-ltcg".into());
        g.capital_ledger_guid = Some("c1-cap".into());
        g.trades = trades;
        g.tally_voucher_id = voucher.then(|| trade_rid(id));
        g
    }

    fn snapshot(qty: i64) -> Vec<StockBatchBalance> {
        vec![StockBatchBalance {
            stock_item: "State Bank of India".into(),
            godown: Some("NJ Demat".into()),
            batch: "20200101 Pur".into(),
            acquired: NaiveDate::from_ymd_opt(2020, 1, 1),
            qty,
            rate: 0,
            value: qty * 50_000,
        }]
    }

    /// A stored report of (ISIN, qty) rows split into (label, code, start, end) sections.
    fn stored(id: i64, rows: &[(&str, i64)], sections: &[(Option<&str>, Option<&str>, usize, usize)], as_of: &str) -> tdb::StoredHoldingReport {
        tdb::StoredHoldingReport {
            id,
            file_name: format!("h{id}.xlsx"),
            as_of: NaiveDate::parse_from_str(as_of, "%Y-%m-%d").unwrap(),
            as_of_source: "file".into(),
            report: ParsedHoldingReport {
                headers: vec!["ISIN".into(), "Qty".into()],
                rows: rows.iter().map(|(i, q)| vec![i.to_string(), q.to_string()]).collect(),
                isin_col: Some(0),
                symbol_col: None,
                name_col: None,
                qty_columns: vec![1],
                qty_col: 1,
                sections: sections
                    .iter()
                    .map(|(l, c, s, e)| crate::trades::holding_report::ReportSection {
                        label: l.map(Into::into),
                        client_code: c.map(Into::into),
                        start: *s,
                        end: *e,
                    })
                    .collect(),
                as_of: None,
            },
            qty_column: 1,
            mappings: HashMap::new(),
            uploaded_at: String::new(),
            decisions: HashMap::new(),
        }
    }

    /// One SBIN report section assigned to c1's NJ Demat godown.
    fn report(qty: i64, as_of: &str) -> AssignedSection {
        AssignedSection {
            report: stored(7, &[("INE062A01020", qty)], &[], as_of),
            section: 0,
            label: None,
            godown_guid: "c1-g1".into(),
            godown: "NJ Demat".into(),
            assigned_by: "user".into(),
        }
    }

    fn data(groups: Vec<TradeGroupRow>, reports: Vec<AssignedSection>) -> CompanyData {
        let replay_from = groups.iter().filter(|g| g.tally_voucher_id.is_none()).map(|g| g.trade_date).min().unwrap();
        let booked = groups.iter().filter(|g| g.tally_voucher_id.is_some()).map(|g| (g.id, Vec::new())).collect();
        CompanyData {
            company: "c1".into(),
            replay_from,
            groups,
            booked,
            legacy_xml: HashMap::new(),
            reports,
            identities: [("c1-g1".to_string(), (vec!["KISHAN DESAI".to_string()], vec![]))].into(),
            classes: HashMap::new(),
            isin_items: [("INE062A01020".to_string(), "c1-s1".to_string())].into(),
            symbol_items: HashMap::new(),
            tickers: Vec::new(),
        }
    }

    /// A second company `c2` (investor "Anjali Desai", godown "Zerodha")
    /// holding `qty` SBIN with one pending buy.
    fn company_c2(qty: i64) -> (CompanyData, TallyData) {
        let mut g = ready(50, "2026-04-01", vec![line(51, "buy", 1, 8_000_000)], false);
        g.company = Some("c2".into());
        g.investor = "Anjali Desai".into();
        g.godown_guid = Some("c2-g1".into());
        for t in &mut g.trades {
            t.stock_item_guid = Some("c2-s1".into());
        }
        g.shares_ledger_guid = Some("c2-sh".into());
        let mut d = data(vec![g], vec![]);
        d.company = "c2".into();
        d.identities = [("c2-g1".to_string(), (vec!["ANJALI DESAI".to_string()], vec!["1208160012345678".to_string()]))].into();
        d.isin_items = [("INE062A01020".to_string(), "c2-s1".to_string())].into();
        let live = LiveMasters::from_lists(
            LiveCompany { guid: "c2".into(), name: "Anjali".into(), ..Default::default() },
            vec![TallyLedger { guid: "c2-sh".into(), name: "Shares".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c2-s1".into(), name: "SBI".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c2-g1".into(), name: "Zerodha".into(), ..Default::default() }],
        );
        let snap = vec![StockBatchBalance {
            stock_item: "SBI".into(),
            godown: Some("Zerodha".into()),
            batch: "20200101 Pur".into(),
            acquired: NaiveDate::from_ymd_opt(2020, 1, 1),
            qty: qty - 1,
            rate: 0,
            value: 0,
        }];
        (d, TallyData { live, snapshot: snap.clone(), current: snap, batch_settings: Some(HashMap::new()) })
    }

    /// Company c1 (investor "X", godown "NJ Demat") holding `qty` SBIN after
    /// its one pending buy of 10.
    fn company_c1(qty: i64) -> (CompanyData, TallyData) {
        let buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        (data(vec![buy], vec![]), TallyData { live: live(), snapshot: snapshot(qty - 10), current: snapshot(qty - 10), batch_settings: batched() })
    }

    #[test]
    fn a_combined_report_routes_each_investor_section_to_its_company() {
        // NJ-style: one file, one section per investor.
        let r = stored(
            1,
            &[("INE062A01020", 15), ("INE062A01020", 30)],
            &[(Some("Kishan Desai"), None, 0, 1), (Some("Anjali Desai"), None, 1, 2)],
            "2026-04-30",
        );
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, targets) = resolve_sections(&mut cs, &[r]);
        assert_eq!(targets.len(), 2);
        let s = &files[0].sections;
        assert_eq!((s[0].status.as_str(), s[0].assigned_by.as_deref()), ("assigned", Some("investor")));
        assert_eq!(s[0].target.as_ref().unwrap().godown_guid, "c1-g1");
        assert_eq!(s[1].target.as_ref().unwrap().godown_guid, "c2-g1");
        assert_eq!((cs[0].0.reports.len(), cs[1].0.reports.len()), (1, 1));
        // And c1's push is then checked against its own section only.
        let (d, t) = &cs[0];
        let a = analyse(d, t, &[]);
        assert_eq!(a.push.holdings[0].status, "matched");
        assert_eq!(a.items.len(), 1);
    }

    #[test]
    fn a_client_code_or_the_holdings_identify_a_file_without_a_name() {
        // Groww-style: a client code that is the tail of c2's demat id.
        let coded = stored(1, &[("INE062A01020", 30)], &[(None, Some("12345678"), 0, 1)], "2026-04-30");
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, _) = resolve_sections(&mut cs, &[coded]);
        assert_eq!(files[0].sections[0].assigned_by.as_deref(), Some("clientCode"));
        assert_eq!(files[0].sections[0].target.as_ref().unwrap().godown_guid, "c2-g1");

        // Zerodha-style: no identity; the quantities only agree with c1.
        let anon = stored(2, &[("INE062A01020", 15)], &[], "2026-04-30");
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, _) = resolve_sections(&mut cs, &[anon]);
        let s = &files[0].sections[0];
        assert_eq!((s.status.as_str(), s.assigned_by.as_deref()), ("assigned", Some("holdings")));
        assert_eq!(s.target.as_ref().unwrap().godown_guid, "c1-g1");
    }

    #[test]
    fn an_unknown_investor_stays_unassigned_and_the_user_decides() {
        let r = stored(1, &[("INE062A01020", 15)], &[(Some("Rita Navin Desai"), None, 0, 1)], "2026-04-30");
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, _) = resolve_sections(&mut cs, std::slice::from_ref(&r));
        let s = &files[0].sections[0];
        assert_eq!(s.status, "unassigned");
        assert!(cs.iter().all(|(d, _)| d.reports.is_empty()));
        // Ranked suggestion: c1 (its holdings agree).
        assert_eq!(s.candidates[0].0.godown_guid, "c1-g1");

        // The user assigns it to c1 / ignores it.
        let mut assigned = r.clone();
        assigned.decisions.insert(0, tdb::SectionDecision::Assigned {
            company: "c1".into(),
            godown_guid: "c1-g1".into(),
            godown: "NJ Demat".into(),
        });
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, _) = resolve_sections(&mut cs, &[assigned]);
        assert_eq!(files[0].sections[0].assigned_by.as_deref(), Some("user"));
        assert_eq!(cs[0].0.reports.len(), 1);

        let mut ignored = r;
        ignored.decisions.insert(0, tdb::SectionDecision::Ignored);
        let mut cs = vec![company_c1(15), company_c2(30)];
        let (files, _) = resolve_sections(&mut cs, &[ignored]);
        assert_eq!(files[0].sections[0].status, "ignored");
    }

    #[test]
    fn the_newest_report_for_a_godown_wins() {
        // `holding_reports` returns newest first.
        let newer = stored(2, &[("INE062A01020", 15)], &[(Some("Kishan Desai"), None, 0, 1)], "2026-04-30");
        let older = stored(1, &[("INE062A01020", 5)], &[(Some("Kishan Desai"), None, 0, 1)], "2026-04-02");
        let mut cs = vec![company_c1(15)];
        let (files, _) = resolve_sections(&mut cs, &[newer, older]);
        assert_eq!(files[0].sections[0].status, "assigned");
        assert_eq!(files[1].sections[0].status, "superseded");
        assert_eq!(cs[0].0.reports.len(), 1);
        assert_eq!(cs[0].0.reports[0].report.id, 2);
    }

    #[test]
    fn resolve_group_uses_current_names_and_flags_missing_guids() {
        let mut g = group();
        g.trades.push(TradeLine { stock_item: "SBI (old)".into(), ..line(1, "buy", 1, 1) });
        g.charges.push(TradeCharge {
            id: 1,
            kind: "brokerage".into(),
            name: "Brokerage".into(),
            amount: 100,
            ledger_guid: Some("c1-l2".into()),
            ledger_name: Some("old".into()),
            ..serde_json::from_value(serde_json::json!({"id":0,"kind":"","name":"","amount":0})).unwrap()
        });
        let (r, errors) = resolve_group(&g, &live());
        assert_eq!(r.broker_ledger_name.as_deref(), Some("NJ India Invest"));
        assert_eq!(r.godown.as_deref(), Some("NJ Demat"));
        assert_eq!(r.trades[0].stock_item, "State Bank of India");
        assert_eq!(r.charges[0].ledger_name.as_deref(), Some("Brokerage"));
        // The Shares ledger was deleted in Tally: blanked + reported.
        assert!(r.shares_ledger_name.is_none());
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn pushes_only_when_the_holdings_report_matches() {
        let buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        let tally = TallyData { live: live(), snapshot: snapshot(5), current: snapshot(5), batch_settings: batched() };
        // No report: held back.
        let a = analyse(&data(vec![buy.clone()], vec![]), &tally, &[]);
        assert!(a.items.is_empty());
        assert_eq!(a.push.unverified_groups, 1);
        assert_eq!(a.push.holdings[0].status, "noReport");
        // A mismatching report: held back, with the reason.
        let a = analyse(&data(vec![buy.clone()], vec![report(12, "2026-04-02")]), &tally, &[]);
        assert!(a.items.is_empty());
        assert!(a.push.vouchers[0].verify_reason.as_deref().unwrap().contains("projected 15"), "{:?}", a.push.vouchers[0]);
        // Matching: pushable.
        let a = analyse(&data(vec![buy.clone()], vec![report(15, "2026-04-02")]), &tally, &[]);
        assert_eq!(a.items.len(), 1);
        assert_eq!(a.push.holdings[0].status, "matched");
        // A mismatch overridden with a reason: pushable, the reason carried.
        let ov = HoldingOverride {
            company: "c1".into(),
            godown: "NJ Demat".into(),
            stock_item: "State Bank of India".into(),
            comment: "pledged shares not in report".into(),
        };
        let a = analyse(&data(vec![buy], vec![report(12, "2026-04-02")]), &tally, &[ov]);
        assert_eq!(a.items.len(), 1);
        assert_eq!(a.items[0].override_notes, vec!["State Bank of India in NJ Demat: pledged shares not in report"]);
    }

    /// A matching buy of 10 into the 5 already held (holdings report 15).
    fn matched_buy() -> (TradeGroupRow, CompanyData) {
        let buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        let d = data(vec![buy.clone()], vec![report(15, "2026-04-02")]);
        (buy, d)
    }

    /// Tally reporting SBI (c1-s1) batch-wise with a manufacturing date.
    fn batched() -> Option<HashMap<String, StockBatchSettings>> {
        tally_with(None, Some(vec![(true, true)])).batch_settings
    }

    #[test]
    fn stock_items_tally_reported_no_batch_settings_for_are_named() {
        let (_, d) = matched_buy();
        // The item is in Tally's reply but without either field.
        let mut t = tally_with(None, Some(vec![(true, true)]));
        let s = t.batch_settings.as_mut().unwrap().get_mut("c1-s1").unwrap();
        s.batch_wise = None;
        s.mfg_date = None;
        let a = analyse(&d, &t, &[]);
        assert_eq!(a.items.len(), 1, "not blocked");
        assert!(a.push.warnings.iter().any(|w| w.contains("didn't report") && w.contains("State Bank of India")), "{:?}", a.push.warnings);
        // Not in the reply at all: the same warning.
        let a = analyse(&d, &TallyData { batch_settings: Some(HashMap::new()), ..tally_with(None, None) }, &[]);
        assert!(a.push.warnings.iter().any(|w| w.contains("didn't report")), "{:?}", a.push.warnings);
    }

    fn tally_with(books_from: Option<&str>, settings: Option<Vec<(bool, bool)>>) -> TallyData {
        let mut live = live();
        live.company.books_from = books_from.map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap());
        let batch_settings = settings.map(|s| {
            s.into_iter()
                .map(|(batch_wise, mfg_date)| {
                    ("c1-s1".to_string(), StockBatchSettings {
                        guid: "c1-s1".into(),
                        name: "State Bank of India".into(),
                        batch_wise: Some(batch_wise),
                        mfg_date: Some(mfg_date),
                    })
                })
                .collect()
        });
        TallyData { live, snapshot: snapshot(5), current: snapshot(5), batch_settings }
    }

    #[test]
    fn a_voucher_dated_before_the_books_begin_is_blocked() {
        let (_, d) = matched_buy();
        // Books begin after the trade: blocked, with the reason.
        let a = analyse(&d, &tally_with(Some("2026-04-02"), Some(vec![(true, true)])), &[]);
        assert!(a.items.is_empty());
        assert_eq!(a.push.blocked_groups, 1);
        let why = a.push.vouchers[0].block_reason.as_deref().unwrap();
        assert!(why.contains("before the books of \"Acme\" begin in Tally (2 Apr 2026)"), "{why}");
        assert!(a.push.blockers[0].contains("before the books"), "{:?}", a.push.blockers);
        // On the books-beginning date itself: fine.
        let a = analyse(&d, &tally_with(Some("2026-04-01"), Some(vec![(true, true)])), &[]);
        assert_eq!(a.items.len(), 1);
        // Tally didn't report it: nothing to check.
        let a = analyse(&d, &tally_with(None, Some(vec![(true, true)])), &[]);
        assert_eq!(a.items.len(), 1);
    }

    #[test]
    fn a_stock_item_without_batches_or_mfg_date_blocks_its_group() {
        let (_, d) = matched_buy();
        let a = analyse(&d, &tally_with(None, Some(vec![(false, true)])), &[]);
        assert!(a.items.is_empty());
        let why = a.push.vouchers[0].block_reason.as_deref().unwrap();
        assert!(why.contains("\"State Bank of India\" has Maintain in batches turned off"), "{why}");
        let a = analyse(&d, &tally_with(None, Some(vec![(false, false)])), &[]);
        let why = a.push.vouchers[0].block_reason.as_deref().unwrap();
        assert!(why.contains("Maintain in batches and Track date of manufacturing turned off"), "{why}");
        // Both on: pushable, no warning.
        let a = analyse(&d, &tally_with(None, Some(vec![(true, true)])), &[]);
        assert_eq!(a.items.len(), 1);
        assert!(a.push.warnings.is_empty(), "{:?}", a.push.warnings);
        // The settings couldn't be read: not blocked, but the user is told.
        let a = analyse(&d, &tally_with(None, None), &[]);
        assert_eq!(a.items.len(), 1);
        assert!(a.push.warnings.iter().any(|w| w.contains("batch settings")), "{:?}", a.push.warnings);
    }

    /// T-20: what is posted carries Tally's current names, never the labels
    /// stored on the group.
    #[test]
    fn pushed_xml_uses_the_live_names_not_the_stored_labels() {
        let (_, d) = matched_buy();
        let a = analyse(&d, &tally_with(None, Some(vec![(true, true)])), &[]);
        let xml = &a.items[0].vouchers[0].0.xml;
        assert!(xml.contains("NJ India Invest") && xml.contains("State Bank of India") && xml.contains("NJ Demat"), "{xml}");
        assert!(!xml.contains("NJ (old name)") && !xml.contains("Old godown"), "{xml}");
    }

    #[test]
    fn a_late_earlier_trade_rebooks_the_pushed_sell_after_it() {
        // Snapshot (as of the late buy's date) holds 5 from 2020; a sell of 5 on
        // 2026-06-01 is already pushed (it drew the 2020 lot). A 2026-04-01 buy
        // of 10 and a 2026-05-01 sell of 5 arrive late: the May sell now takes
        // the 2020 lot and the pushed June sell must be re-booked onto the April
        // batch.
        let pushed_sell = ready(3, "2026-06-01", vec![line(3, "sell", 5, 9_000_000)], true);
        let late_buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        let late_sell = ready(2, "2026-05-01", vec![line(2, "sell", 5, 8_500_000)], false);
        let mut d = data(vec![late_buy, late_sell, pushed_sell.clone()], vec![report(5, "2026-06-30")]);
        // What was booked for the June sell: rendered against the old world.
        let old_plan = fifo_allocate(&snapshot(5), &[resolve_group(&pushed_sell, &live()).0]);
        let old = render(&resolve_group(&pushed_sell, &live()).0, &old_plan).unwrap();
        d.booked.insert(3, old.vouchers.iter().map(|(v, fp)| (v.remote_id.clone(), fp.clone())).collect());
        let tally = TallyData { live: live(), snapshot: snapshot(5), current: snapshot(0), batch_settings: batched() };

        let a = analyse(&d, &tally, &[]);
        assert!(a.push.warnings.is_empty(), "{:?}", a.push.warnings);
        assert_eq!(a.push.rebook_groups, 1, "{:?}", a.push.blockers);
        let order: Vec<(i64, bool)> = a.items.iter().map(|i| (i.group_id, i.rebook)).collect();
        assert_eq!(order, vec![(1, false), (2, false), (3, true)]);
        let june = &a.items[2].vouchers[0].0.xml;
        assert!(june.contains("<BATCHNAME>20260401 Pur</BATCHNAME>"), "{june}");

        // Unchanged since booking: no re-book.
        let mut d2 = data(vec![pushed_sell.clone(), ready(4, "2026-07-01", vec![line(4, "buy", 1, 1_000_000)], false)], vec![report(1, "2026-07-02")]);
        d2.replay_from = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        d2.booked.insert(3, old.vouchers.iter().map(|(v, fp)| (v.remote_id.clone(), fp.clone())).collect());
        let a = analyse(&d2, &tally, &[]);
        assert_eq!(a.push.rebook_groups, 0);
    }

    #[test]
    fn a_held_back_group_is_left_out_of_the_push_replay() {
        // The buy's holding mismatches (no override) so it's held back; the
        // sell that needed it is then short in the push replay — also held.
        let buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        let sell = ready(2, "2026-04-05", vec![line(2, "sell", 12, 8_500_000)], false);
        let tally = TallyData { live: live(), snapshot: snapshot(5), current: snapshot(5), batch_settings: batched() };
        let a = analyse(&data(vec![buy, sell], vec![report(99, "2026-04-30")]), &tally, &[]);
        assert!(a.items.is_empty());
    }

    #[test]
    fn foreign_stock_entries_are_flagged() {
        let buy = ready(1, "2026-04-01", vec![line(1, "buy", 10, 8_000_000)], false);
        // Tally now shows 7, though nothing pushed since the snapshot (5).
        let tally = TallyData { live: live(), snapshot: snapshot(5), current: snapshot(7), batch_settings: batched() };
        let a = analyse(&data(vec![buy], vec![]), &tally, &[]);
        assert_eq!(a.push.warnings.len(), 1, "{:?}", a.push.warnings);
    }
}
