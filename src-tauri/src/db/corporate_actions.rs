//! Persistence for the corporate-actions module: API key usage, per-ISIN
//! resolution + fetch cursor, the held-stock mapping list, the actions with
//! their entitled holdings, and turning a finished action into trade groups
//! (`source_kind = corporateAction`) that the trade push books.

use std::collections::HashMap;

use chrono::{NaiveDate, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension};

use crate::corporate_actions::api::CorporateActionItem;
use crate::corporate_actions::{self as ca, keys, CaActionInputs, CaHoldingInputs};
use crate::error::{Error, Result};

use super::store::{get_setting, set_setting};

/// Setting: the date the very first fetch looks back to (ISO date).
pub const INITIAL_FROM_KEY: &str = "corporateActions.initialFrom";
/// Setting: the last complete fetch (ISO date) — the next one considers
/// holdings since then.
pub const LAST_RUN_KEY: &str = "corporateActions.lastRun";

/// The broker slug of every corporate-action trade group / import.
pub const CA_BROKER: &str = "corporate-action";

// --- Keys + usage -------------------------------------------------------------

pub fn api_keys(conn: &Connection) -> Result<Vec<String>> {
    Ok(get_setting(conn, keys::KEYS_SETTING)?
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default())
}

pub fn set_api_keys(conn: &Connection, list: &[String]) -> Result<()> {
    set_setting(conn, keys::KEYS_SETTING, &serde_json::to_string(list).unwrap_or_else(|_| "[]".into()))
}

/// Today's usage per key id: (requests, exhausted).
pub fn usage(conn: &Connection, day: &str) -> Result<HashMap<String, (i64, bool)>> {
    let mut stmt = conn.prepare("SELECT key_id, count, exhausted FROM ca_api_usage WHERE day = ?1")?;
    let rows = stmt.query_map([day], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get::<_, i64>(2)? != 0))))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Record one request on a key (`counted`) and/or that the API refused it for
/// quota today (`exhausted`).
pub fn record_request(conn: &Connection, key_id: &str, day: &str, counted: bool, exhausted: bool) -> Result<()> {
    conn.execute(
        "INSERT INTO ca_api_usage (key_id, day, count, exhausted) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (key_id, day) DO UPDATE SET
           count = count + excluded.count,
           exhausted = MAX(exhausted, excluded.exhausted)",
        params![key_id, day, counted as i64, exhausted as i64],
    )?;
    Ok(())
}

pub fn initial_from(conn: &Connection, today: NaiveDate) -> Result<NaiveDate> {
    Ok(get_setting(conn, INITIAL_FROM_KEY)?
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_else(|| today - chrono::Duration::days(365)))
}

pub fn last_run(conn: &Connection) -> Result<Option<NaiveDate>> {
    Ok(get_setting(conn, LAST_RUN_KEY)?.and_then(|s| s.trim().parse().ok()))
}

pub fn set_last_run(conn: &Connection, d: NaiveDate) -> Result<()> {
    set_setting(conn, LAST_RUN_KEY, &d.to_string())
}

// --- Per-security state --------------------------------------------------------

/// A security's key: its NSE ticker, else its BSE ticker ("NSE:RELIANCE").
pub fn security_key(nse: Option<&str>, bse: Option<&str>) -> Option<String> {
    let t = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase);
    t(nse).map(|s| format!("NSE:{s}")).or_else(|| t(bse).map(|s| format!("BSE:{s}")))
}

#[derive(Debug, Clone, Default)]
pub struct StockState {
    pub security: String,
    /// The listing the API answered for.
    pub exchange: Option<String>,
    pub symbol: Option<String>,
    pub company_name: Option<String>,
    pub isin: Option<String>,
    pub confirmed: bool,
    pub last_ex_date: Option<NaiveDate>,
    pub refetch_from: Option<NaiveDate>,
    /// Its corporate actions were fetched at least once.
    pub fetched: bool,
}

pub fn stock_states(conn: &Connection) -> Result<HashMap<String, StockState>> {
    let mut stmt = conn.prepare(
        "SELECT security, exchange, symbol, company_name, isin, confirmed, last_ex_date, refetch_from,
                last_fetched_at IS NOT NULL
         FROM ca_stocks",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(StockState {
            security: r.get(0)?,
            exchange: r.get(1)?,
            symbol: r.get(2)?,
            company_name: r.get(3)?,
            isin: r.get(4)?,
            confirmed: r.get::<_, i64>(5)? != 0,
            last_ex_date: r.get(6)?,
            refetch_from: r.get(7)?,
            fetched: r.get::<_, i64>(8)? != 0,
        })
    })?;
    let mut out = HashMap::new();
    for s in rows {
        let s = s?;
        out.insert(s.security.clone(), s);
    }
    Ok(out)
}

fn ensure_stock(conn: &Connection, security: &str) -> Result<()> {
    conn.execute("INSERT OR IGNORE INTO ca_stocks (security) VALUES (?1)", [security])?;
    Ok(())
}

pub fn save_resolution(
    conn: &Connection,
    security: &str,
    exchange: &str,
    symbol: &str,
    company_name: &str,
    isin: Option<&str>,
) -> Result<()> {
    ensure_stock(conn, security)?;
    conn.execute(
        "UPDATE ca_stocks SET exchange = ?2, symbol = ?3, company_name = ?4, isin = COALESCE(?5, isin),
                resolved_at = datetime('now'), last_error = NULL
         WHERE security = ?1",
        params![security, exchange, symbol, company_name, isin],
    )?;
    Ok(())
}

pub fn set_stock_error(conn: &Connection, security: &str, err: &str) -> Result<()> {
    ensure_stock(conn, security)?;
    conn.execute("UPDATE ca_stocks SET last_error = ?2 WHERE security = ?1", params![security, err])?;
    Ok(())
}

/// A successful fetch: move the cursor to the newest ex-date seen (never
/// backwards) and clear any "refetch from".
pub fn advance_cursor(conn: &Connection, security: &str, newest: Option<NaiveDate>) -> Result<()> {
    ensure_stock(conn, security)?;
    conn.execute(
        "UPDATE ca_stocks SET
            last_ex_date = CASE
                WHEN ?2 IS NULL THEN last_ex_date
                WHEN last_ex_date IS NULL OR refetch_from IS NOT NULL OR ?2 > last_ex_date THEN ?2
                ELSE last_ex_date END,
            refetch_from = NULL, last_fetched_at = datetime('now'), last_error = NULL
         WHERE security = ?1",
        params![security, newest],
    )?;
    Ok(())
}

pub fn set_confirmed(conn: &Connection, security: &str, confirmed: bool) -> Result<()> {
    ensure_stock(conn, security)?;
    conn.execute("UPDATE ca_stocks SET confirmed = ?2 WHERE security = ?1", params![security, confirmed as i64])?;
    Ok(())
}

/// "Refetch from": one security (`Some(key)`), or every known one plus the
/// held-since window (`None`).
pub fn set_refetch(conn: &Connection, security: Option<&str>, from: NaiveDate) -> Result<()> {
    match security {
        Some(k) => {
            ensure_stock(conn, k)?;
            conn.execute("UPDATE ca_stocks SET refetch_from = ?2 WHERE security = ?1", params![k, from])?;
        }
        None => {
            conn.execute("UPDATE ca_stocks SET refetch_from = ?1", [from])?;
            set_setting(conn, LAST_RUN_KEY, &from.to_string())?;
        }
    }
    Ok(())
}

// --- Held-stock mapping -------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct MappingRow {
    /// Company GUID.
    pub company: String,
    /// The stock item's GUID (the key) and its name (display).
    pub stock_item_guid: String,
    pub stock_item: String,
    pub nse: Option<String>,
    pub bse: Option<String>,
    pub security: Option<String>,
    pub status: String,
    pub detail: Option<String>,
    pub suggestions: Vec<crate::corporate_actions::listings::TickerSuggestion>,
}

/// Replace the mapping rows of the companies just read from Tally.
pub fn replace_mappings(conn: &Connection, companies: &[String], rows: &[MappingRow]) -> Result<()> {
    for c in companies {
        conn.execute("DELETE FROM ca_stock_items WHERE company = ?1", [c])?;
    }
    for r in rows {
        upsert_mapping(conn, r)?;
    }
    Ok(())
}

pub fn upsert_mapping(conn: &Connection, r: &MappingRow) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO ca_stock_items
             (company, stock_item, nse, bse, security, status, detail, suggestions, stock_item_guid)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            r.company,
            r.stock_item,
            r.nse,
            r.bse,
            r.security,
            r.status,
            r.detail,
            (!r.suggestions.is_empty()).then(|| serde_json::to_string(&r.suggestions).unwrap_or_default()),
            r.stock_item_guid,
        ],
    )?;
    Ok(())
}

/// Update the status of every mapping row of a security (after its API check).
pub fn set_mapping_status(conn: &Connection, security: &str, status: &str, detail: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE ca_stock_items SET status = ?2, detail = ?3 WHERE security = ?1",
        params![security, status, detail],
    )?;
    Ok(())
}

/// SQL predicate on a `tally_stock_items` row aliased `s`: it plays the
/// Shares or ETF role (`roles` is comma-separated role keys).
const SHARES_OR_ETF: &str = "(',' || s.roles || ',' LIKE '%,shares,%' OR ',' || s.roles || ',' LIKE '%,etf,%')";

/// Whether the Shares / ETF stock-group roles are configured, so corporate
/// actions consider only stock items in those groups.
fn stock_roles_active(conn: &Connection) -> Result<bool> {
    let roles = super::cache::load_group_roles(conn)?;
    Ok(roles.is_active(crate::group_roles::SHARES) || roles.is_active(crate::group_roles::ETF))
}

/// Names of a company's cached stock items outside the Shares / ETF groups
/// (empty while those roles are unset; an item whose group isn't known yet
/// counts as a share) — skipped by the corporate-actions
/// fetch and hidden from the Stock mapping list.
pub fn non_share_items(conn: &Connection, company: &str) -> Result<Vec<String>> {
    if !stock_roles_active(conn)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT s.name FROM tally_stock_items s
         WHERE s.company = ?1 AND COALESCE(s.parent, '') <> '' AND NOT {SHARES_OR_ETF}"
    ))?;
    let rows = stmt.query_map([company], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The mapping list. While the Shares / ETF roles are set, a stock item Tally
/// files outside those groups is left out (one Tally no longer has, or whose
/// group isn't known yet, stays).
pub fn mappings(conn: &Connection) -> Result<Vec<MappingRow>> {
    let filter = if stock_roles_active(conn)? {
        format!("WHERE s.guid IS NULL OR COALESCE(s.parent, '') = '' OR {SHARES_OR_ETF}")
    } else {
        String::new()
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT m.company, m.stock_item, m.nse, m.bse, m.security, m.status, m.detail, m.suggestions,
                m.stock_item_guid
         FROM ca_stock_items m
         LEFT JOIN tally_stock_items s ON s.guid = m.stock_item_guid
         {filter}
         ORDER BY CASE WHEN m.status IN ('ok', 'filled') THEN 1 ELSE 0 END, m.company, m.stock_item"
    ))?;
    let rows = stmt.query_map([], |r| {
        let sugg: Option<String> = r.get(7)?;
        Ok(MappingRow {
            company: r.get(0)?,
            stock_item_guid: r.get(8)?,
            stock_item: r.get(1)?,
            nse: r.get(2)?,
            bse: r.get(3)?,
            security: r.get(4)?,
            status: r.get(5)?,
            detail: r.get(6)?,
            suggestions: sugg.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Whether a mapping status still needs the user (blocks the security).
pub fn mapping_needs_user(status: &str) -> bool {
    !matches!(status, "ok" | "filled" | "unlisted")
}

/// Stock items (GUID, current name) this company traded (any import, active)
/// on or after `from` — held at some point in the window even if sold out
/// since. The name is the cached current name (as Tally's snapshots name it),
/// else the stored label for an item gone from Tally.
pub fn traded_items_since(conn: &Connection, company: &str, from: NaiveDate) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT l.stock_item_guid, COALESCE(s.name, l.stock_item)
         FROM trade_lines l JOIN trade_groups g ON g.id = l.group_id
         LEFT JOIN tally_stock_items s ON s.guid = l.stock_item_guid
         WHERE g.company = ?1 AND g.deleted = 0 AND g.trade_date >= ?2
           AND l.stock_item_guid IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![company, from], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

// --- Actions + holdings ---------------------------------------------------------

/// Insert an API record as an action (or find the existing one). Returns
/// `(id, inserted)`. An informational "other" record is stored ignored.
#[allow(clippy::too_many_arguments)]
pub fn upsert_action(
    conn: &Connection,
    security: &str,
    isin: Option<&str>,
    symbol: Option<&str>,
    company_name: Option<&str>,
    item: &CorporateActionItem,
    kind: &str,
    auto_ignore: Option<&str>,
) -> Result<(i64, bool)> {
    let raw = serde_json::to_string(item).unwrap_or_default();
    let n = conn.execute(
        "INSERT OR IGNORE INTO corporate_actions
            (security, isin, symbol, company_name, action_type, kind, subject, ex_date, record_date,
             ratio_from, ratio_to, face_value, raw, ignored, ignore_comment)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            security,
            isin,
            symbol,
            company_name,
            item.action_type,
            kind,
            item.subject,
            item.ex_date,
            item.record_date,
            item.ratio_from,
            item.ratio_to,
            item.face_value,
            raw,
            auto_ignore.is_some() as i64,
            auto_ignore,
        ],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM corporate_actions
         WHERE security = ?1 AND action_type = ?2 AND ex_date IS ?3 AND subject = ?4",
        params![security, item.action_type, item.ex_date, item.subject],
        |r| r.get(0),
    )?;
    if n == 0 {
        // Refresh the API's fields on an existing record (kind/inputs are the user's).
        conn.execute(
            "UPDATE corporate_actions SET symbol = COALESCE(?2, symbol), company_name = COALESCE(?3, company_name),
                record_date = ?4, ratio_from = ?5, ratio_to = ?6, face_value = ?7, raw = ?8,
                isin = COALESCE(?9, isin)
             WHERE id = ?1",
            params![id, symbol, company_name, item.record_date, item.ratio_from, item.ratio_to, item.face_value, raw, isin],
        )?;
    }
    Ok((id, n > 0))
}

/// One entitled holding as computed by a fetch.
#[derive(Debug, Clone)]
pub struct HoldingCalc {
    /// Company GUID.
    pub company: String,
    pub stock_item_guid: String,
    /// Display label (the current name).
    pub stock_item: String,
    pub godown_guid: String,
    pub godown: String,
    pub qty: i64,
    pub warning: Option<String>,
}

/// Bring an action's holdings in line with a fresh computation for the
/// companies in `checked`: update quantities/warnings, add new holdings, drop
/// ones no longer entitled. A holding that already has a voucher group keeps
/// its row (its quantity is what was booked).
pub fn sync_holdings(conn: &Connection, action_id: i64, checked: &[String], calc: &[HoldingCalc]) -> Result<()> {
    for h in calc {
        conn.execute(
            "INSERT INTO corporate_action_holdings
                 (action_id, company, stock_item, godown, eligible_qty, warning, stock_item_guid, godown_guid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (action_id, company, stock_item_guid, godown_guid) DO UPDATE SET
               eligible_qty = CASE WHEN group_id IS NULL THEN excluded.eligible_qty ELSE eligible_qty END,
               warning = excluded.warning,
               stock_item = excluded.stock_item,
               godown = excluded.godown",
            params![action_id, h.company, h.stock_item, h.godown, h.qty, h.warning, h.stock_item_guid, h.godown_guid],
        )?;
    }
    for company in checked {
        let mut stmt = conn.prepare(
            "SELECT id, stock_item_guid, godown_guid FROM corporate_action_holdings
             WHERE action_id = ?1 AND company = ?2 AND group_id IS NULL",
        )?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map(params![action_id, company], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, item, godown) in rows {
            if !calc.iter().any(|h| &h.company == company && h.stock_item_guid == item && h.godown_guid == godown) {
                conn.execute("DELETE FROM corporate_action_holdings WHERE id = ?1", [id])?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct StoredHolding {
    pub id: i64,
    pub company: String,
    pub stock_item_guid: String,
    pub stock_item: String,
    pub godown_guid: String,
    pub godown: String,
    pub eligible_qty: i64,
    pub warning: Option<String>,
    pub participated: Option<bool>,
    pub inputs: CaHoldingInputs,
    pub group_id: Option<i64>,
    pub group_deleted: bool,
    pub pushed: bool,
}

#[derive(Debug, Clone)]
pub struct StoredAction {
    pub id: i64,
    pub security: String,
    pub isin: Option<String>,
    pub symbol: Option<String>,
    pub company_name: Option<String>,
    pub action_type: String,
    pub kind: String,
    pub subject: String,
    pub ex_date: Option<NaiveDate>,
    pub record_date: Option<NaiveDate>,
    pub ratio_from: Option<f64>,
    pub ratio_to: Option<f64>,
    pub face_value: Option<f64>,
    pub inputs: CaActionInputs,
    pub ignored: bool,
    pub ignore_comment: Option<String>,
    pub fetched_at: NaiveDateTime,
    pub holdings: Vec<StoredHolding>,
}

impl StoredAction {
    /// The entitlement date: the ex-date, else the record date.
    pub fn date(&self) -> Option<NaiveDate> {
        self.ex_date.or(self.record_date)
    }
}

fn holdings_of(conn: &Connection, action_id: i64) -> Result<Vec<StoredHolding>> {
    let mut stmt = conn.prepare(
        "SELECT h.id, h.company, h.stock_item, h.godown, h.eligible_qty, h.warning, h.participated,
                h.inputs, h.group_id, COALESCE(g.deleted, 0), g.tally_voucher_id,
                h.stock_item_guid, h.godown_guid
         FROM corporate_action_holdings h LEFT JOIN trade_groups g ON g.id = h.group_id
         WHERE h.action_id = ?1 ORDER BY h.company, h.godown, h.stock_item",
    )?;
    let rows = stmt.query_map([action_id], |r| {
        let inputs: String = r.get(7)?;
        Ok(StoredHolding {
            id: r.get(0)?,
            company: r.get(1)?,
            stock_item_guid: r.get(11)?,
            stock_item: r.get(2)?,
            godown_guid: r.get(12)?,
            godown: r.get(3)?,
            eligible_qty: r.get(4)?,
            warning: r.get(5)?,
            participated: r.get::<_, Option<i64>>(6)?.map(|v| v != 0),
            inputs: serde_json::from_str(&inputs).unwrap_or_default(),
            group_id: r.get(8)?,
            group_deleted: r.get::<_, i64>(9)? != 0,
            pushed: r.get::<_, Option<String>>(10)?.is_some(),
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

const ACTION_COLS: &str = "id, isin, symbol, company_name, action_type, kind, subject, ex_date, record_date,
     ratio_from, ratio_to, face_value, inputs, ignored, ignore_comment, fetched_at, security";

fn action_from_row(r: &rusqlite::Row) -> rusqlite::Result<StoredAction> {
    let inputs: String = r.get(12)?;
    Ok(StoredAction {
        id: r.get(0)?,
        isin: r.get(1)?,
        security: r.get(16)?,
        symbol: r.get(2)?,
        company_name: r.get(3)?,
        action_type: r.get(4)?,
        kind: r.get(5)?,
        subject: r.get(6)?,
        ex_date: r.get(7)?,
        record_date: r.get(8)?,
        ratio_from: r.get(9)?,
        ratio_to: r.get(10)?,
        face_value: r.get(11)?,
        inputs: serde_json::from_str(&inputs).unwrap_or_default(),
        ignored: r.get::<_, i64>(13)? != 0,
        ignore_comment: r.get(14)?,
        fetched_at: r.get(15)?,
        holdings: Vec::new(),
    })
}

/// Every stored action (newest ex-date first) with its holdings.
pub fn actions(conn: &Connection) -> Result<Vec<StoredAction>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTION_COLS} FROM corporate_actions ORDER BY COALESCE(ex_date, record_date) DESC, id DESC"
    ))?;
    let mut out: Vec<StoredAction> = stmt.query_map([], action_from_row)?.collect::<std::result::Result<_, _>>()?;
    for a in &mut out {
        a.holdings = holdings_of(conn, a.id)?;
    }
    Ok(out)
}

pub fn action(conn: &Connection, id: i64) -> Result<StoredAction> {
    let mut a = conn
        .query_row(&format!("SELECT {ACTION_COLS} FROM corporate_actions WHERE id = ?1"), [id], action_from_row)
        .optional()?
        .ok_or_else(|| Error::InvalidInput(format!("corporate action {id} not found")))?;
    a.holdings = holdings_of(conn, id)?;
    Ok(a)
}

/// The holding's live voucher group (not deleted), if any.
fn live_group(h: &StoredHolding) -> Option<i64> {
    h.group_id.filter(|_| !h.group_deleted)
}

/// Inputs changed: a voucher group already created from the old inputs is
/// withdrawn (soft-deleted) so it is re-created from the new ones; a pushed
/// one makes the holding read-only.
fn withdraw_group(conn: &Connection, h: &StoredHolding, why: &str) -> Result<()> {
    if h.pushed {
        return Err(Error::InvalidInput(format!(
            "{} · {} · {} was already pushed to Tally — it can't change",
            h.company, h.godown, h.stock_item
        )));
    }
    if let Some(gid) = live_group(h) {
        conn.execute(
            "UPDATE trade_groups SET deleted = 1, deleted_comment = ?2
             WHERE id = ?1 AND deleted = 0 AND tally_voucher_id IS NULL",
            params![gid, why],
        )?;
    }
    conn.execute("UPDATE corporate_action_holdings SET group_id = NULL WHERE id = ?1", [h.id])?;
    Ok(())
}

/// Set an action's kind and action-level inputs.
pub fn set_action(conn: &Connection, id: i64, kind: &str, inputs: &CaActionInputs) -> Result<()> {
    if !ca::KINDS.contains(&kind) {
        return Err(Error::InvalidInput(format!("unknown corporate-action kind {kind:?}")));
    }
    validate_action_inputs(inputs)?;
    let a = action(conn, id)?;
    if a.kind != kind || a.inputs != *inputs {
        for h in a.holdings.iter().filter(|h| live_group(h).is_some() || h.pushed) {
            withdraw_group(conn, h, "Superseded: the corporate action's inputs changed")?;
        }
    }
    conn.execute(
        "UPDATE corporate_actions SET kind = ?2, inputs = ?3 WHERE id = ?1",
        params![id, kind, serde_json::to_string(inputs).unwrap_or_else(|_| "{}".into())],
    )?;
    Ok(())
}

fn validate_action_inputs(a: &CaActionInputs) -> Result<()> {
    if a.ratio_new.is_some_and(|v| v <= 0) || a.ratio_old.is_some_and(|v| v <= 0) {
        return Err(Error::InvalidInput("a ratio must be two positive whole numbers".into()));
    }
    if a.cost_bps.is_some_and(|v| !(0..=10_000).contains(&v)) {
        return Err(Error::InvalidInput("the cost % must be between 0 and 100".into()));
    }
    if a.rate.is_some_and(|v| v <= 0) {
        return Err(Error::InvalidInput("the price must be positive".into()));
    }
    Ok(())
}

/// Set one holding's answer + inputs; returns its action id.
pub fn set_holding(conn: &Connection, id: i64, participated: Option<bool>, inputs: &CaHoldingInputs) -> Result<i64> {
    if inputs.qty.is_some_and(|q| q < 0) || inputs.rate.is_some_and(|r| r <= 0) {
        return Err(Error::InvalidInput("quantity and price must be positive".into()));
    }
    let action_id: i64 = conn
        .query_row("SELECT action_id FROM corporate_action_holdings WHERE id = ?1", [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::InvalidInput("holding not found".into()))?;
    let a = action(conn, action_id)?;
    let h = a.holdings.iter().find(|h| h.id == id).expect("holding of its action");
    if (h.participated != participated || h.inputs != *inputs) && (live_group(h).is_some() || h.pushed) {
        withdraw_group(conn, h, "Superseded: the corporate action's inputs changed")?;
    }
    conn.execute(
        "UPDATE corporate_action_holdings SET participated = ?2, inputs = ?3 WHERE id = ?1",
        params![id, participated.map(|p| p as i64), serde_json::to_string(inputs).unwrap_or_else(|_| "{}".into())],
    )?;
    Ok(action_id)
}

/// Ignore an action (comment required); withdraws unpushed voucher groups.
pub fn ignore(conn: &Connection, id: i64, comment: &str) -> Result<()> {
    let comment = comment.trim();
    if comment.is_empty() {
        return Err(Error::InvalidInput("a comment is required to ignore a corporate action".into()));
    }
    let a = action(conn, id)?;
    if a.holdings.iter().any(|h| h.pushed) {
        return Err(Error::InvalidInput("part of this action was already pushed to Tally".into()));
    }
    for h in a.holdings.iter().filter(|h| live_group(h).is_some()) {
        withdraw_group(conn, h, &format!("Corporate action ignored: {comment}"))?;
    }
    conn.execute(
        "UPDATE corporate_actions SET ignored = 1, ignore_comment = ?2 WHERE id = ?1",
        params![id, comment],
    )?;
    Ok(())
}

pub fn unignore(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("UPDATE corporate_actions SET ignored = 0, ignore_comment = NULL WHERE id = ?1", [id])?;
    Ok(())
}

/// Ledgers used on this company's earlier corporate actions of a kind (most
/// recent first) — the strongest suggestion for the same input again.
pub fn previous_ledgers(conn: &Connection, company: &str, kind: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT h.inputs FROM corporate_action_holdings h JOIN corporate_actions a ON a.id = h.action_id
         WHERE h.company = ?1 AND a.kind = ?2 ORDER BY a.ex_date DESC, h.id DESC LIMIT 50",
    )?;
    let rows: Vec<String> = stmt.query_map(params![company, kind], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    let mut out: Vec<(String, String)> = Vec::new();
    for raw in rows {
        let i: CaHoldingInputs = serde_json::from_str(&raw).unwrap_or_default();
        if let (Some(g), Some(n)) = (i.ledger_guid, i.ledger_name) {
            if !out.iter().any(|(og, _)| *og == g) {
                out.push((g, n));
            }
        }
    }
    Ok(out)
}

/// The broker ledgers this company's trades in a godown (GUID) were booked
/// against (most used first) — where buyback proceeds usually land.
pub fn broker_ledgers_for(conn: &Connection, company: &str, godown: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT broker_ledger_guid, broker_ledger_name, COUNT(*) n FROM trade_groups
         WHERE company = ?1 AND godown_guid = ?2 AND deleted = 0 AND broker <> ?3
           AND broker_ledger_guid IS NOT NULL AND broker_ledger_name IS NOT NULL
         GROUP BY broker_ledger_guid, broker_ledger_name ORDER BY n DESC LIMIT 3",
    )?;
    let rows = stmt.query_map(params![company, godown, CA_BROKER], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// A bonus group's capital ledger used before in this company.
pub fn capital_ledgers_for(conn: &Connection, company: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT g.capital_ledger_guid, g.capital_ledger_name, COUNT(*) n
         FROM trade_groups g JOIN trade_lines l ON l.group_id = g.id
         WHERE g.company = ?1 AND g.deleted = 0 AND l.action = 'corporateAction'
           AND upper(trim(l.corporate_action)) = 'BONUS'
           AND g.capital_ledger_guid IS NOT NULL AND g.capital_ledger_name IS NOT NULL
         GROUP BY 1, 2 ORDER BY n DESC LIMIT 3",
    )?;
    let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

// --- Creating the voucher groups ------------------------------------------------

/// A company's routine ledgers: `{company: {field: {id, name}}}`.
#[derive(serde::Deserialize)]
pub(crate) struct Routine {
    pub id: String,
    pub name: String,
}

pub(crate) fn routine(conn: &Connection) -> Result<HashMap<String, HashMap<String, Routine>>> {
    Ok(get_setting(conn, crate::trades::classify::ROUTINE_SETTING_KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

/// The company routine ledgers an action's vouchers need that aren't set yet,
/// in the user's words: the Shares (or ETF, by ISIN) ledger for every kind, and
/// for a buyback the dividend income + STCG/LTCG (capital loss) ledgers.
pub fn routine_missing(conn: &Connection, kind: &str, isin: Option<&str>, company: &str) -> Result<Vec<String>> {
    let routines = routine(conn)?;
    let set = routines.get(company);
    let has = |f: &str| set.is_some_and(|m| m.contains_key(f));
    let mut need: Vec<(&str, &str)> = Vec::new();
    if crate::trades::matching::is_etf(isin, "", None) {
        need.push(("etfLedger", "ETF"));
    } else {
        need.push(("sharesLedger", "Shares"));
    }
    if kind == "buyback" {
        need.extend([("dividendLedger", "Dividend income"), ("stcgLedger", "STCG"), ("ltcgLedger", "LTCG")]);
    }
    Ok(need
        .into_iter()
        .filter(|(f, _)| !has(f))
        .map(|(_, l)| format!("the company's routine {l} ledger (Classify Trades → Routine ledgers)"))
        .collect())
}

/// Create (or re-create) the voucher groups of every ready holding of an
/// action: one trade group per (company, stock item, godown), dated the
/// ex-date, under a per-run `trade_imports` row. A holding with a live,
/// unpushed group is re-created; a pushed one is left alone; a declined
/// rights/buyback holding gets none. Returns the groups created.
pub fn create_groups(conn: &mut Connection, action_id: i64) -> Result<usize> {
    let a = action(conn, action_id)?;
    if a.ignored {
        return Err(Error::InvalidInput("this corporate action is ignored".into()));
    }
    let date = a.date().ok_or_else(|| Error::InvalidInput("the action has no ex-date or record date".into()))?;
    let ready: Vec<&StoredHolding> = a
        .holdings
        .iter()
        .filter(|h| !h.pushed)
        .filter(|h| !(ca::is_optional_kind(&a.kind) && h.participated == Some(false)))
        .collect();
    if ready.is_empty() {
        return Err(Error::InvalidInput("no holding of this action needs a voucher".into()));
    }
    for h in &ready {
        let mut missing = ca::missing_inputs(&a.kind, &a.inputs, &h.inputs, h.eligible_qty, h.participated);
        if missing.is_empty() {
            missing = routine_missing(conn, &a.kind, a.isin.as_deref(), &h.company)?;
        }
        if !missing.is_empty() {
            return Err(Error::InvalidInput(format!(
                "{} · {}: enter {} first",
                crate::db::cache::company_label(conn, &h.company),
                h.godown,
                missing.join(", ")
            )));
        }
    }
    // A demerger's / merger's new stock item, per holding, by GUID: the
    // holding's own pick, else the action-level pick (a name, since one action
    // spans companies) found among that company's stock items.
    let mut new_items: HashMap<i64, Option<(String, String)>> = HashMap::new();
    for h in &ready {
        let item = match (&h.inputs.new_stock_item_guid, &h.inputs.new_stock_item) {
            (Some(g), n) if !g.trim().is_empty() => {
                let name = crate::db::cache::stock_item_name(conn, g)?.or_else(|| n.clone()).unwrap_or_default();
                Some((g.clone(), name))
            }
            _ => match a.inputs.new_stock_item.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(name) => {
                    let guid: Option<String> = conn
                        .query_row(
                            "SELECT guid FROM tally_stock_items WHERE company = ?1 AND lower(name) = lower(?2)",
                            params![h.company, name],
                            |r| r.get(0),
                        )
                        .optional()?;
                    guid.map(|g| (g, name.to_string()))
                }
                None => None,
            },
        };
        if matches!(a.kind.as_str(), "demerger" | "merger") && item.is_none() {
            return Err(Error::InvalidInput(format!(
                "{} · {}: choose the new stock item (it isn't a stock item of this company)",
                crate::db::cache::company_label(conn, &h.company),
                h.godown
            )));
        }
        new_items.insert(h.id, item);
    }
    let routines = routine(conn)?;
    let symbol = a.symbol.clone().unwrap_or_else(|| a.security.rsplit(':').next().unwrap_or_default().to_string());

    let tx = conn.transaction()?;
    let runs: i64 = tx.query_row(
        "SELECT COUNT(*) FROM trade_imports WHERE file_hash LIKE ?1",
        [format!("corporate-action:{action_id}:%")],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO trade_imports (file_name, file_hash, broker, group_count) VALUES (?1, ?2, ?3, ?4)",
        params![
            format!("Corporate action · {symbol} · {}", a.subject),
            format!("corporate-action:{action_id}:{}", runs + 1),
            CA_BROKER,
            ready.len() as i64
        ],
    )?;
    let import_id = tx.last_insert_rowid();

    let mut created = 0;
    for h in ready {
        if live_group(h).is_some() {
            withdraw_group(&tx, h, "Superseded: the corporate action's vouchers were re-created")?;
        }
        let r = routines.get(&h.company);
        let rl = |field: &str| r.and_then(|m| m.get(field)).map(|x| (x.id.clone(), x.name.clone()));
        let (shares_g, shares_n) = rl("sharesLedger").unzip();
        let (etf_g, etf_n) = rl("etfLedger").unzip();
        let qty = ca::holding_qty(&a.kind, &a.inputs, &h.inputs, h.eligible_qty).unwrap_or(0);
        let rate = h.inputs.rate.or(a.inputs.rate).unwrap_or(0);
        let new_item = new_items.get(&h.id).cloned().flatten();
        let ratio = (a.inputs.ratio_old, a.inputs.ratio_new);

        // Per kind: (action, label, line stock item, line isin, rate, amount,
        // parent item, ledger columns …).
        let held = (h.stock_item_guid.clone(), h.stock_item.clone());
        let (action, label, (item_guid, item), isin): (&str, &str, (String, String), Option<String>) = match a.kind.as_str() {
            "bonus" => ("corporateAction", "BONUS", held.clone(), a.isin.clone()),
            "split" => ("corporateAction", "SPLIT", held.clone(), a.isin.clone()),
            "rights" => ("corporateAction", "RIGHTS", held.clone(), a.isin.clone()),
            "buyback" => ("sell", "BUYBACK", held.clone(), a.isin.clone()),
            "demerger" => ("corporateAction", "DEMERGER", new_item.clone().unwrap_or_default(), None),
            "merger" => ("corporateAction", "MERGER", new_item.clone().unwrap_or_default(), None),
            other => return Err(Error::InvalidInput(format!("a {other:?} action can't be booked"))),
        };
        let amount = if matches!(a.kind.as_str(), "rights" | "buyback") { (qty * rate + 50) / 100 } else { 0 };
        let narration = match a.kind.as_str() {
            // Split / demerger / merger narrate themselves (ratio, cost %).
            "split" | "demerger" | "merger" => None,
            _ => Some(format!(
                "{} — {symbol}: {} (ex-date {})",
                match a.kind.as_str() {
                    "bonus" => "Bonus shares",
                    "rights" => "Rights issue",
                    _ => "Buyback",
                },
                a.subject,
                date.format("%d-%m-%Y")
            )),
        };
        let parent = matches!(a.kind.as_str(), "demerger" | "merger").then(|| held.clone());
        let (parent_guid, parent_name) = parent.clone().unzip();
        // Text fields of a generated group: the company's and godown's names
        // as labels (references are the GUID columns).
        let investor = crate::db::cache::company_label(&tx, &h.company);
        let (hl_g, hl_n) = (h.inputs.ledger_guid.clone(), h.inputs.ledger_name.clone());
        let pick = |want: bool, v: &Option<String>| if want { v.clone() } else { None };
        let kind = a.kind.as_str();
        let (cap_g, cap_n) = if kind == "bonus" { (hl_g.clone(), hl_n.clone()) } else { (None, None) };
        let (div_g, div_n) = if kind == "buyback" { rl("dividendLedger").unzip() } else { (None, None) };
        let (stcg_g, stcg_n) = if kind == "buyback" { rl("stcgLedger").unzip() } else { (None, None) };
        let (ltcg_g, ltcg_n) = if kind == "buyback" { rl("ltcgLedger").unzip() } else { (None, None) };

        tx.execute(
            "INSERT INTO trade_groups
                (import_id, broker, investor, demat, trade_date, contract_no, source_kind, company,
                 broker_ledger_guid, broker_ledger_name, shares_ledger_guid, shares_ledger_name,
                 etf_ledger_guid, etf_ledger_name, capital_ledger_guid, capital_ledger_name,
                 parent_stock_item, demerger_cost_bps, split_ratio_from, split_ratio_to,
                 right_issue_rate, suspense_ledger_guid, suspense_ledger_name,
                 stcg_ledger_guid, stcg_ledger_name, ltcg_ledger_guid, ltcg_ledger_name,
                 godown, narration, dividend_ledger_guid, dividend_ledger_name,
                 godown_guid, parent_stock_item_guid)
             VALUES (?1,?2,?3,?4,?5,NULL,'corporateAction',?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,
                     ?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31)",
            params![
                import_id,
                CA_BROKER,
                investor,
                h.godown,
                date,
                h.company,
                pick(kind == "buyback", &hl_g),
                pick(kind == "buyback", &hl_n),
                shares_g,
                shares_n,
                etf_g,
                etf_n,
                cap_g,
                cap_n,
                parent_name,
                (kind == "demerger").then_some(a.inputs.cost_bps).flatten(),
                matches!(kind, "split" | "merger").then_some(ratio.0).flatten(),
                matches!(kind, "split" | "merger").then_some(ratio.1).flatten(),
                (kind == "rights").then_some(rate),
                pick(kind == "rights", &hl_g),
                pick(kind == "rights", &hl_n),
                stcg_g,
                stcg_n,
                ltcg_g,
                ltcg_n,
                h.godown,
                narration,
                div_g,
                div_n,
                h.godown_guid,
                parent_guid,
            ],
        )?;
        let group_id = tx.last_insert_rowid();
        let line_symbol = if parent.is_some() { item.clone() } else { symbol.clone() };
        let key = crate::trades::dedupe_key(CA_BROKER, Some(&h.godown_guid), &h.company, isin.as_deref(), &line_symbol, date);
        tx.execute(
            "INSERT INTO trade_lines
                (group_id, isin, symbol, security_name, action, corporate_action,
                 quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key,
                 stock_item_guid)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,NULL,NULL,NULL,?10,?11,?12)",
            params![
                group_id,
                isin,
                line_symbol,
                // A demerger/merger line is the *new* company: the API name is the old one's.
                if parent.is_some() { None } else { a.company_name.clone() },
                action,
                label,
                qty,
                if matches!(kind, "rights" | "buyback") { rate } else { 0 },
                amount,
                item,
                key,
                item_guid,
            ],
        )?;
        tx.execute("UPDATE corporate_action_holdings SET group_id = ?2 WHERE id = ?1", params![h.id, group_id])?;
        created += 1;
    }
    tx.commit()?;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_in_memory;

    fn item(kind: &str, subject: &str, ex: &str) -> CorporateActionItem {
        CorporateActionItem {
            action_type: kind.into(),
            subject: subject.into(),
            ex_date: Some(ex.parse().unwrap()),
            record_date: None,
            bc_start_date: None,
            bc_end_date: None,
            ratio_from: None,
            ratio_to: None,
            dividend_per_share: None,
            face_value: Some(10.0),
        }
    }

    fn calc(company: &str, godown: &str, qty: i64) -> HoldingCalc {
        HoldingCalc { company: company.into(), stock_item_guid: "si-rel".into(), stock_item: "Reliance Inds".into(), godown_guid: format!("gd-{godown}"), godown: godown.into(), qty, warning: None }
    }

    #[test]
    fn usage_accumulates_per_key_and_day() {
        let conn = open_in_memory().unwrap();
        record_request(&conn, "k1", "2026-10-06", true, false).unwrap();
        record_request(&conn, "k1", "2026-10-06", true, false).unwrap();
        record_request(&conn, "k1", "2026-10-06", false, true).unwrap();
        record_request(&conn, "k1", "2026-10-07", true, false).unwrap();
        let u = usage(&conn, "2026-10-06").unwrap();
        assert_eq!(u.get("k1"), Some(&(2, true)));
    }

    #[test]
    fn actions_dedupe_and_holdings_sync() {
        let conn = open_in_memory().unwrap();
        let it = item("bonus", "Bonus 1:1", "2024-10-28");
        let (id, new) = upsert_action(&conn, "NSE:RELIANCE", Some("INE002A01018"), Some("RELIANCE"), None, &it, "bonus", None).unwrap();
        assert!(new);
        let (id2, new2) = upsert_action(&conn, "NSE:RELIANCE", Some("INE002A01018"), Some("RELIANCE"), None, &it, "bonus", None).unwrap();
        assert_eq!((id2, new2), (id, false));

        let cos = vec!["A 2425".to_string()];
        sync_holdings(&conn, id, &cos, &[calc("A 2425", "Zerodha", 40), calc("A 2425", "NJ", 5)]).unwrap();
        sync_holdings(&conn, id, &cos, &[calc("A 2425", "Zerodha", 50)]).unwrap();
        let a = action(&conn, id).unwrap();
        assert_eq!(a.holdings.len(), 1);
        assert_eq!(a.holdings[0].eligible_qty, 50);
    }

    #[test]
    fn creating_groups_books_trade_groups_and_inputs_changes_withdraw_them() {
        let mut conn = open_in_memory().unwrap();
        set_setting(
            &conn,
            crate::trades::classify::ROUTINE_SETTING_KEY,
            r#"{"A 2425":{"sharesLedger":{"id":"g-sh","name":"Shares"}}}"#,
        )
        .unwrap();
        let (id, _) =
            upsert_action(&conn, "NSE:RELIANCE", Some("INE002A01018"), Some("RELIANCE"), Some("Reliance Industries"), &item("bonus", "Bonus 1:2", "2024-10-28"), "bonus", None)
                .unwrap();
        sync_holdings(&conn, id, &["A 2425".into()], &[calc("A 2425", "Zerodha", 75)]).unwrap();
        // Missing inputs refuse.
        assert!(create_groups(&mut conn, id).is_err());
        set_action(&conn, id, "bonus", &CaActionInputs { ratio_new: Some(1), ratio_old: Some(2), ..Default::default() }).unwrap();
        let hid = action(&conn, id).unwrap().holdings[0].id;
        set_holding(
            &conn,
            hid,
            None,
            &CaHoldingInputs { ledger_guid: Some("g-cap".into()), ledger_name: Some("Cap - A".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(create_groups(&mut conn, id).unwrap(), 1);
        let a = action(&conn, id).unwrap();
        let gid = a.holdings[0].group_id.unwrap();
        let g = crate::db::trades::group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.source_kind, "corporateAction");
        assert_eq!(g.company.as_deref(), Some("A 2425"));
        assert_eq!(g.godown.as_deref(), Some("Zerodha"));
        assert_eq!(g.shares_ledger_name.as_deref(), Some("Shares"));
        assert_eq!(g.capital_ledger_name.as_deref(), Some("Cap - A"));
        assert_eq!(g.trade_date, "2024-10-28".parse::<NaiveDate>().unwrap());
        assert_eq!((g.trades[0].quantity, g.trades[0].stock_item.as_str()), (37, "Reliance Inds"));
        assert!(crate::trades::is_bonus_line(&g.trades[0].action, g.trades[0].corporate_action.as_deref()));

        // Changing the ratio withdraws the unpushed group.
        set_action(&conn, id, "bonus", &CaActionInputs { ratio_new: Some(1), ratio_old: Some(1), ..Default::default() }).unwrap();
        assert!(action(&conn, id).unwrap().holdings[0].group_id.is_none());
        assert!(crate::db::trades::group_row(&conn, gid).unwrap().unwrap().deleted);
        assert_eq!(create_groups(&mut conn, id).unwrap(), 1);

        // A pushed group locks the holding.
        let gid = action(&conn, id).unwrap().holdings[0].group_id.unwrap();
        crate::db::trades::mark_group_pushed(&conn, gid, "R").unwrap();
        assert!(set_action(&conn, id, "bonus", &CaActionInputs::default()).is_err());
        assert!(ignore(&conn, id, "x").is_err());
    }

    #[test]
    fn buyback_books_against_the_receipt_and_dividend_ledgers() {
        let mut conn = open_in_memory().unwrap();
        // The bonus test above sets a routine Shares ledger; here everything a
        // buyback needs except the dividend ledger, which must block creation.
        let base = r#""sharesLedger":{"id":"g-sh","name":"Shares"},"stcgLedger":{"id":"g-st","name":"STCG"},"ltcgLedger":{"id":"g-lt","name":"LTCG"}"#;
        set_setting(&conn, crate::trades::classify::ROUTINE_SETTING_KEY, &format!(r#"{{"A":{{{base}}}}}"#)).unwrap();
        let (id, _) =
            upsert_action(&conn, "NSE:INFY", Some("INE009A01021"), Some("INFY"), None, &item("buyback", "Buyback @ Rs 1850", "2025-01-10"), "buyback", None).unwrap();
        sync_holdings(&conn, id, &["A".into()], &[calc("A", "Zerodha", 100)]).unwrap();
        let hid = action(&conn, id).unwrap().holdings[0].id;
        set_action(&conn, id, "buyback", &CaActionInputs { rate: Some(18_500_000), ..Default::default() }).unwrap();
        set_holding(
            &conn,
            hid,
            Some(true),
            &CaHoldingInputs { qty: Some(12), ledger_guid: Some("b".into()), ledger_name: Some("HDFC Bank".into()), ..Default::default() },
        )
        .unwrap();
        let err = create_groups(&mut conn, id).unwrap_err().to_string();
        assert!(err.contains("Dividend income"), "{err}");
        set_setting(
            &conn,
            crate::trades::classify::ROUTINE_SETTING_KEY,
            &format!(r#"{{"A":{{{base},"dividendLedger":{{"id":"g-div","name":"Dividend Income"}}}}}}"#),
        )
        .unwrap();
        create_groups(&mut conn, id).unwrap();
        let gid = action(&conn, id).unwrap().holdings[0].group_id.unwrap();
        let g = crate::db::trades::group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.dividend_ledger_name.as_deref(), Some("Dividend Income"));
        assert!(crate::trades::is_buyback_line(&g.trades[0].action, g.trades[0].corporate_action.as_deref()));
        assert_eq!(g.trades[0].action, "sell");
        assert_eq!(g.trades[0].amount, 12 * 1850 * 100);
        assert_eq!(g.broker_ledger_name.as_deref(), Some("HDFC Bank"));

        // Declined → nothing to book.
        set_holding(&conn, hid, Some(false), &CaHoldingInputs::default()).unwrap();
        assert!(create_groups(&mut conn, id).is_err());
    }
}
