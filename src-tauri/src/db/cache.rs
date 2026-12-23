//! Cache of Tally masters (companies, ledgers) in the encrypted DB.
//!
//! Ledgers are referenced everywhere by GUID; names and balances are cache.
//! The cache is refreshed on demand and judged stale past a TTL. When Tally
//! is unreachable the (possibly stale) cache is still served, with a warning
//! so the UI can flag it.

use chrono::{NaiveDateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
use crate::group_roles::{self, GroupRoles, GroupTree, RoleKind};
use crate::models::{LinkGroupKind, TallyCompany, TallyLedger, TallyMasterRef};

/// How long cached masters are considered fresh.
pub const DEFAULT_TTL_SECS: i64 = 24 * 60 * 60;

/// True if `fetched_at` is older than the TTL (or missing).
pub fn is_stale(fetched_at: Option<NaiveDateTime>, ttl_secs: i64) -> bool {
    match fetched_at {
        None => true,
        Some(ts) => (Utc::now().naive_utc() - ts).num_seconds() > ttl_secs,
    }
}

/// Refresh the names of the **Bridge** companies from a live Tally list (by
/// GUID). Never inserts: only companies the user selected (setup / Settings →
/// Companies, [`set_bridge_companies`]) live in Tally Bridge, however many
/// others are open in Tally. A removed company's name is refreshed too, so its
/// old data keeps a current label.
pub fn upsert_companies(conn: &Connection, companies: &[TallyCompany]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare(
            "UPDATE tally_companies SET name = ?2, fetched_at = datetime('now') WHERE guid = ?1",
        )?;
        for c in companies {
            stmt.execute(params![c.guid, c.name])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Replace the set of companies that belong to Tally Bridge. Each chosen
/// company is inserted (or brought back, its name refreshed); every other
/// company is marked out of Bridge (`in_bridge = 0`) but kept, so entries
/// booked under it still show its name (its cached masters stay as labels;
/// it is never fetched again until it is re-added).
pub fn set_bridge_companies(conn: &Connection, companies: &[TallyCompany]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("UPDATE tally_companies SET in_bridge = 0", [])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO tally_companies (guid, name, in_bridge, fetched_at)
             VALUES (?1, ?2, 1, datetime('now'))
             ON CONFLICT(guid) DO UPDATE SET name = excluded.name, in_bridge = 1,
                                             fetched_at = excluded.fetched_at",
        )?;
        for c in companies {
            stmt.execute(params![c.guid, c.name])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// The Bridge companies (those the user selected) and the oldest `fetched_at`
/// among them. Companies removed from Bridge are excluded.
pub fn read_companies(conn: &Connection) -> Result<(Vec<TallyCompany>, Option<NaiveDateTime>)> {
    let mut stmt = conn.prepare(
        "SELECT guid, name, fetched_at FROM tally_companies WHERE in_bridge = 1 ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((TallyCompany { guid: r.get(0)?, name: r.get(1)? }, r.get::<_, Option<NaiveDateTime>>(2)?))
    })?;
    let mut companies = Vec::new();
    let mut oldest: Option<NaiveDateTime> = None;
    for row in rows {
        let (c, ts) = row?;
        companies.push(c);
        oldest = min_opt(oldest, ts);
    }
    Ok((companies, oldest))
}

/// Every company ever known — Bridge or since removed — for display names
/// only (a removed company's old data still needs a label).
pub fn read_all_company_names(conn: &Connection) -> Result<Vec<TallyCompany>> {
    let mut stmt = conn.prepare("SELECT guid, name FROM tally_companies ORDER BY name")?;
    let rows = stmt.query_map([], |r| Ok(TallyCompany { guid: r.get(0)?, name: r.get(1)? }))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Last known name of a company (display only — never sent to Tally).
pub fn company_name(conn: &Connection, guid: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT name FROM tally_companies WHERE guid = ?1", [guid], |r| r.get(0))
        .optional()?)
}

/// A company's display label: its last known name, else the GUID itself.
pub fn company_label(conn: &Connection, guid: &str) -> String {
    company_name(conn, guid).ok().flatten().unwrap_or_else(|| guid.to_string())
}

/// Replace a company's (by GUID) cached ledgers wholesale. Their roles/flags
/// are then derived from the user's group roles (the parsed flags are only
/// guesses), and every stored display name pointing at them is refreshed.
pub fn upsert_ledgers(conn: &Connection, company: &str, ledgers: &[TallyLedger]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM tally_ledgers WHERE company = ?1", [company])?;
    {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO tally_ledgers
                 (guid, company, name, parent, is_bank, bank_account_no,
                  opening_balance, closing_balance, link_group, linked_company_guid,
                  linked_ledger_guid, parent_card_ledger_guid, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, datetime('now'))",
        )?;
        for l in ledgers {
            stmt.execute(params![
                l.guid,
                company,
                l.name,
                l.parent,
                l.is_bank as i64,
                l.bank_account_no,
                l.opening_balance,
                l.closing_balance,
                l.link_group.map(LinkGroupKind::as_str),
                l.linked_company_guid,
                l.linked_ledger_guid,
                l.parent_card_ledger_guid,
            ])?;
        }
    }
    tx.commit()?;
    reclassify(conn, Some(company))?;
    refresh_display_names(conn, company)
}

const LEDGER_COLUMNS: &str = "guid, name, parent, is_bank, is_od, is_cash, bank_account_no,
                      opening_balance, closing_balance, link_group,
                      linked_company_guid, linked_ledger_guid, roles, fetched_at, parent_card_ledger_guid";

fn ledger_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(TallyLedger, Option<NaiveDateTime>)> {
    Ok((
        TallyLedger {
            guid: r.get(0)?,
            name: r.get(1)?,
            parent: r.get(2)?,
            is_bank: r.get::<_, i64>(3)? != 0,
            is_od: r.get::<_, i64>(4)? != 0,
            is_cash: r.get::<_, i64>(5)? != 0,
            bank_account_no: r.get(6)?,
            opening_balance: r.get(7)?,
            closing_balance: r.get(8)?,
            link_group: r.get::<_, Option<String>>(9)?.and_then(|s| s.parse().ok()),
            linked_company_guid: r.get(10)?,
            linked_ledger_guid: r.get(11)?,
            parent_card_ledger_guid: r.get(14)?,
            roles: group_roles::split_roles(&r.get::<_, String>(12)?),
        },
        r.get::<_, Option<NaiveDateTime>>(13)?,
    ))
}

/// Cached ledgers for a company (optionally only bank/bank-OD), plus the
/// oldest `fetched_at`.
pub fn read_ledgers(
    conn: &Connection,
    company: &str,
    bank_only: bool,
) -> Result<(Vec<TallyLedger>, Option<NaiveDateTime>)> {
    let sql = format!(
        "SELECT {LEDGER_COLUMNS} FROM tally_ledgers
         WHERE company = ?1 AND (?2 = 0 OR is_bank = 1)
         ORDER BY name"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![company, bank_only as i64], ledger_from_row)?;
    let mut ledgers = Vec::new();
    let mut oldest: Option<NaiveDateTime> = None;
    for row in rows {
        let (l, ts) = row?;
        ledgers.push(l);
        oldest = min_opt(oldest, ts);
    }
    Ok((ledgers, oldest))
}

/// Look up a single cached ledger by GUID (any company).
pub fn ledger_by_guid(conn: &Connection, guid: &str) -> Result<Option<TallyLedger>> {
    let sql = format!("SELECT {LEDGER_COLUMNS} FROM tally_ledgers WHERE guid = ?1");
    Ok(conn.query_row(&sql, [guid], ledger_from_row).optional()?.map(|(l, _)| l))
}

// --- group roles -------------------------------------------------------------

/// The user's group-role settings.
pub fn load_group_roles(conn: &Connection) -> Result<GroupRoles> {
    let raw = crate::db::store::get_setting(conn, group_roles::SETTING_KEY)?;
    Ok(GroupRoles::from_json(raw.as_deref()))
}

/// Replace a company's cached groups of one kind (account / stock groups),
/// then re-derive its masters' roles against the new tree.
pub fn upsert_groups(conn: &Connection, company: &str, kind: RoleKind, groups: &[TallyMasterRef]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM tally_groups WHERE company = ?1 AND kind = ?2",
        params![company, kind.as_str()],
    )?;
    {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO tally_groups (company, kind, name, parent, fetched_at)
             VALUES (?1, ?2, ?3, ?4, datetime('now'))",
        )?;
        for g in groups {
            stmt.execute(params![company, kind.as_str(), g.name, g.parent])?;
        }
    }
    tx.commit()?;
    reclassify(conn, Some(company))
}

/// Cached groups of one kind across every company: `(company, name, parent)`.
pub fn read_groups(conn: &Connection, kind: RoleKind) -> Result<Vec<(String, String, Option<String>)>> {
    let mut stmt = conn.prepare(
        "SELECT company, name, parent FROM tally_groups WHERE kind = ?1 ORDER BY name, company",
    )?;
    let rows = stmt.query_map([kind.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn group_tree(conn: &Connection, company: &str, kind: RoleKind) -> Result<GroupTree> {
    let mut stmt =
        conn.prepare("SELECT name, parent FROM tally_groups WHERE company = ?1 AND kind = ?2")?;
    let rows = stmt
        .query_map(params![company, kind.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(GroupTree::new(rows.iter().map(|(n, p)| (n.as_str(), p.as_deref()))))
}

/// Re-derive every cached ledger's and stock item's roles and flags (of one
/// company, or all) from the group-role settings and the cached group trees.
/// Run whenever any of the three changes, and on every DB open.
pub fn reclassify(conn: &Connection, company: Option<&str>) -> Result<()> {
    let config = load_group_roles(conn)?;
    let companies: Vec<String> = match company {
        Some(c) => vec![c.to_string()],
        None => {
            let mut stmt = conn.prepare(
                "SELECT company FROM tally_ledgers UNION SELECT company FROM tally_stock_items",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    let tx = conn.unchecked_transaction()?;
    for company in &companies {
        let tree = group_tree(&tx, company, RoleKind::Ledger)?;
        let ledgers: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare("SELECT guid, parent FROM tally_ledgers WHERE company = ?1")?;
            let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        {
            let mut upd = tx.prepare(
                "UPDATE tally_ledgers SET is_bank = ?2, is_od = ?3, is_cash = ?4, link_group = ?5, roles = ?6
                 WHERE guid = ?1 AND company = ?7",
            )?;
            for (guid, parent) in &ledgers {
                let roles = group_roles::roles_of(&config, &tree, RoleKind::Ledger, parent.as_deref());
                let f = group_roles::ledger_flags(&roles);
                upd.execute(params![
                    guid,
                    f.is_bank as i64,
                    f.is_od as i64,
                    f.is_cash as i64,
                    f.link_group.map(LinkGroupKind::as_str),
                    group_roles::join_roles(&roles),
                    company,
                ])?;
            }
        }

        let tree = group_tree(&tx, company, RoleKind::Stock)?;
        let items: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare("SELECT guid, parent FROM tally_stock_items WHERE company = ?1")?;
            let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut upd = tx.prepare("UPDATE tally_stock_items SET roles = ?2 WHERE guid = ?1")?;
        for (guid, parent) in &items {
            let roles = group_roles::roles_of(&config, &tree, RoleKind::Stock, parent.as_deref());
            upd.execute(params![guid, group_roles::join_roles(&roles)])?;
        }
    }
    mark_linked_heads(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Mark every cached ledger that is one side of an income / expense link
/// (`intercompany_links.group_kind_* = 'incomeExpense'`) as a pair ledger
/// (`link_group = 'incomeExpense'`), and clear the mark from heads no longer
/// linked. Such a head has no group role of its own — it is linkable because
/// it is linked — so this runs after every group-role re-derivation and
/// after a link is saved or removed. A ledger whose group already makes it a
/// Family-Loan / Add-on-Card, bank or cash ledger is never re-marked.
pub fn mark_linked_heads(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE tally_ledgers SET link_group = NULL
         WHERE link_group = 'incomeExpense'
           AND guid NOT IN (SELECT ledger_a_guid FROM intercompany_links WHERE group_kind_a = 'incomeExpense'
                            UNION SELECT ledger_b_guid FROM intercompany_links WHERE group_kind_b = 'incomeExpense')",
        [],
    )?;
    conn.execute(
        "UPDATE tally_ledgers SET link_group = 'incomeExpense'
         WHERE link_group IS NULL AND is_bank = 0 AND is_cash = 0
           AND guid IN (SELECT ledger_a_guid FROM intercompany_links WHERE group_kind_a = 'incomeExpense'
                        UNION SELECT ledger_b_guid FROM intercompany_links WHERE group_kind_b = 'incomeExpense')",
        [],
    )?;
    Ok(())
}

// --- display names ------------------------------------------------------------

/// Every stored display label of a master: (table, GUID column, name column,
/// master cache table). The GUID column is the reference; the name column is
/// refreshed from the cache so the UI shows the current Tally name.
const DISPLAY_NAMES: &[(&str, &str, &str, &str)] = &[
    ("ledger_entries", "debit_ledger_guid", "debit_ledger_name", "tally_ledgers"),
    ("ledger_entries", "credit_ledger_guid", "credit_ledger_name", "tally_ledgers"),
    ("intercompany_links", "ledger_a_guid", "ledger_a_name", "tally_ledgers"),
    ("intercompany_links", "ledger_b_guid", "ledger_b_name", "tally_ledgers"),
    ("trade_groups", "broker_ledger_guid", "broker_ledger_name", "tally_ledgers"),
    ("trade_groups", "shares_ledger_guid", "shares_ledger_name", "tally_ledgers"),
    ("trade_groups", "etf_ledger_guid", "etf_ledger_name", "tally_ledgers"),
    ("trade_groups", "capital_ledger_guid", "capital_ledger_name", "tally_ledgers"),
    ("trade_groups", "suspense_ledger_guid", "suspense_ledger_name", "tally_ledgers"),
    ("trade_groups", "stcg_ledger_guid", "stcg_ledger_name", "tally_ledgers"),
    ("trade_groups", "ltcg_ledger_guid", "ltcg_ledger_name", "tally_ledgers"),
    ("trade_groups", "dividend_ledger_guid", "dividend_ledger_name", "tally_ledgers"),
    ("trade_groups", "godown_guid", "godown", "tally_godowns"),
    ("trade_groups", "parent_stock_item_guid", "parent_stock_item", "tally_stock_items"),
    ("trade_charges", "ledger_guid", "ledger_name", "tally_ledgers"),
    ("trade_lines", "stock_item_guid", "stock_item", "tally_stock_items"),
    ("corporate_action_holdings", "stock_item_guid", "stock_item", "tally_stock_items"),
    ("corporate_action_holdings", "godown_guid", "godown", "tally_godowns"),
    ("ca_stock_items", "stock_item_guid", "stock_item", "tally_stock_items"),
    ("learn_examples", "label_id", "label_name", "tally_ledgers"),
    ("learn_examples", "label_id", "label_name", "tally_stock_items"),
    ("learn_examples", "label_id", "label_name", "tally_godowns"),
    ("learn_assignments", "label_id", "label_name", "tally_ledgers"),
    ("learn_assignments", "label_id", "label_name", "tally_stock_items"),
    ("learn_assignments", "label_id", "label_name", "tally_godowns"),
];

/// Refresh every stored display name that points (by GUID) at one company's
/// cached masters — so a master renamed in Tally shows its new name everywhere
/// after the next fetch. Names are labels only; nothing is keyed on them.
pub fn refresh_display_names(conn: &Connection, company: &str) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for (table, guid_col, name_col, master) in DISPLAY_NAMES {
        // All identifiers are compile-time constants (never caller input).
        tx.execute(
            &format!(
                "UPDATE {table} SET {name_col} = m.name FROM {master} m
                 WHERE m.guid = {table}.{guid_col} AND m.company = ?1
                   AND {table}.{name_col} IS NOT m.name"
            ),
            [company],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Current cached name of a ledger by GUID (display).
pub fn ledger_name(conn: &Connection, guid: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT name FROM tally_ledgers WHERE guid = ?1", [guid], |r| r.get(0)).optional()?)
}

/// Current cached name of a stock item by GUID (display).
pub fn stock_item_name(conn: &Connection, guid: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT name FROM tally_stock_items WHERE guid = ?1", [guid], |r| r.get(0)).optional()?)
}

// --- stock item / godown caches ---------------------------------------------

/// The two GUID-keyed master caches share one shape; the table name is a
/// compile-time constant (never interpolate caller input into SQL).
#[derive(Clone, Copy)]
enum MasterTable {
    StockItems,
    Godowns,
}

impl MasterTable {
    fn name(self) -> &'static str {
        match self {
            MasterTable::StockItems => "tally_stock_items",
            MasterTable::Godowns => "tally_godowns",
        }
    }
}

fn upsert_masters(
    conn: &Connection,
    table: MasterTable,
    company: &str,
    items: &[TallyMasterRef],
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(&format!("DELETE FROM {} WHERE company = ?1", table.name()), [company])?;
    {
        let mut stmt = tx.prepare(match table {
            MasterTable::StockItems => {
                "INSERT OR REPLACE INTO tally_stock_items (company, name, guid, parent, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'))"
            }
            MasterTable::Godowns => {
                "INSERT OR REPLACE INTO tally_godowns (company, name, guid, fetched_at)
                 VALUES (?1, ?2, ?3, datetime('now'))"
            }
        })?;
        // A master is only referenceable by GUID; skip any Tally sent without.
        for i in items.iter().filter(|i| !i.guid.is_empty()) {
            match table {
                MasterTable::StockItems => stmt.execute(params![company, i.name, i.guid, i.parent])?,
                MasterTable::Godowns => stmt.execute(params![company, i.name, i.guid])?,
            };
        }
    }
    tx.commit()?;
    if matches!(table, MasterTable::StockItems) {
        reclassify(conn, Some(company))?;
    }
    refresh_display_names(conn, company)
}

fn read_masters(
    conn: &Connection,
    table: MasterTable,
    company: &str,
) -> Result<(Vec<TallyMasterRef>, Option<NaiveDateTime>)> {
    let cols = match table {
        MasterTable::StockItems => "name, guid, fetched_at, parent, roles",
        MasterTable::Godowns => "name, guid, fetched_at, NULL, ''",
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {cols} FROM {} WHERE company = ?1 ORDER BY name",
        table.name()
    ))?;
    let rows = stmt.query_map([company], |r| {
        Ok((
            TallyMasterRef {
                name: r.get(0)?,
                guid: r.get(1)?,
                parent: r.get(3)?,
                roles: group_roles::split_roles(&r.get::<_, String>(4)?),
            },
            r.get::<_, Option<NaiveDateTime>>(2)?,
        ))
    })?;
    let mut items = Vec::new();
    let mut oldest: Option<NaiveDateTime> = None;
    for row in rows {
        let (i, ts) = row?;
        items.push(i);
        oldest = min_opt(oldest, ts);
    }
    Ok((items, oldest))
}

pub fn upsert_stock_items(conn: &Connection, company: &str, items: &[TallyMasterRef]) -> Result<()> {
    upsert_masters(conn, MasterTable::StockItems, company, items)
}

pub fn read_stock_items(
    conn: &Connection,
    company: &str,
) -> Result<(Vec<TallyMasterRef>, Option<NaiveDateTime>)> {
    read_masters(conn, MasterTable::StockItems, company)
}

pub fn upsert_godowns(conn: &Connection, company: &str, items: &[TallyMasterRef]) -> Result<()> {
    upsert_masters(conn, MasterTable::Godowns, company, items)
}

pub fn read_godowns(
    conn: &Connection,
    company: &str,
) -> Result<(Vec<TallyMasterRef>, Option<NaiveDateTime>)> {
    read_masters(conn, MasterTable::Godowns, company)
}

fn min_opt(a: Option<NaiveDateTime>, b: Option<NaiveDateTime>) -> Option<NaiveDateTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn ledger(guid: &str, name: &str, parent: &str, acct: Option<&str>) -> TallyLedger {
        TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: Some(parent.into()),
            bank_account_no: acct.map(Into::into),
            opening_balance: Some(1000),
            closing_balance: Some(2000),
            ..Default::default()
        }
    }

    #[test]
    fn staleness_window() {
        let now = Utc::now().naive_utc();
        assert!(!is_stale(Some(now), DEFAULT_TTL_SECS));
        assert!(is_stale(Some(now - Duration::seconds(DEFAULT_TTL_SECS + 1)), DEFAULT_TTL_SECS));
        assert!(is_stale(None, DEFAULT_TTL_SECS));
    }

    #[test]
    fn ledger_roundtrip_and_bank_filter() {
        let conn = crate::db::open_in_memory().unwrap();
        let ledgers = vec![
            ledger("g1", "HDFC Bank A/c", "Bank Accounts", Some("50100123456789")),
            ledger("g2", "ICICI OD", "Bank OD A/c", Some("777888999")),
            ledger("g3", "Sales", "Sales Accounts", None),
        ];
        upsert_ledgers(&conn, "Acme", &ledgers).unwrap();

        let (all, ts) = read_ledgers(&conn, "Acme", false).unwrap();
        assert_eq!(all.len(), 3);
        assert!(ts.is_some());

        let (banks, _) = read_ledgers(&conn, "Acme", true).unwrap();
        assert_eq!(banks.len(), 2);

        let one = ledger_by_guid(&conn, "g1").unwrap().unwrap();
        assert_eq!(one.bank_account_no.as_deref(), Some("50100123456789"));

        // An upsert replaces the company's ledgers wholesale.
        upsert_ledgers(&conn, "Acme", &[ledger("g4", "B", "Bank Accounts", None)]).unwrap();
        let (all, _) = read_ledgers(&conn, "Acme", false).unwrap();
        assert_eq!(all.iter().map(|l| l.guid.as_str()).collect::<Vec<_>>(), vec!["g4"]);
    }

    #[test]
    fn master_caches_roundtrip_per_company() {
        let conn = crate::db::open_in_memory().unwrap();
        let items = vec![
            TallyMasterRef { name: "SBIN".into(), guid: "s1".into(), ..Default::default() },
            TallyMasterRef { name: "GOLDETF".into(), guid: "s2".into(), ..Default::default() },
        ];
        upsert_stock_items(&conn, "Acme", &items).unwrap();
        upsert_godowns(&conn, "Acme", &[TallyMasterRef { name: "NJ India".into(), guid: "d1".into(), ..Default::default() }])
            .unwrap();

        let (si, ts) = read_stock_items(&conn, "Acme").unwrap();
        assert_eq!(si.len(), 2);
        assert!(ts.is_some());
        let (gd, _) = read_godowns(&conn, "Acme").unwrap();
        assert_eq!(gd.len(), 1);
        assert!(read_stock_items(&conn, "Other").unwrap().0.is_empty());

        // Wholesale replacement per company.
        upsert_stock_items(&conn, "Acme", &[TallyMasterRef { name: "ITC".into(), guid: "s3".into(), ..Default::default() }])
            .unwrap();
        assert_eq!(read_stock_items(&conn, "Acme").unwrap().0.len(), 1);
    }

    /// Renaming a company or a ledger in Tally keeps every link: companies and
    /// ledgers are keyed by GUID, and stored display names follow the rename.
    #[test]
    fn renames_keep_links_and_refresh_display_names() {
        let conn = crate::db::open_in_memory().unwrap();
        set_bridge_companies(&conn, &[TallyCompany { guid: "c1".into(), name: "Acme".into() }]).unwrap();
        upsert_ledgers(&conn, "c1", &[ledger("c1-1", "HDFC", "Bank Accounts", None)]).unwrap();
        conn.execute(
            "INSERT INTO statements (id, file_name, file_hash, company, bank_ledger_guid) VALUES (1, 'f', 'h', 'c1', 'c1-1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ledger_entries (statement_id, entry_date, debit_ledger_guid, debit_ledger_name, amount, narration, dedupe_key)
             VALUES (1, '2026-04-01', 'c1-1', 'HDFC', 100, '', 'k')",
            [],
        )
        .unwrap();

        // Company and ledger renamed in Tally: same GUIDs, new names.
        upsert_companies(&conn, &[TallyCompany { guid: "c1".into(), name: "Acme Ltd".into() }]).unwrap();
        upsert_ledgers(&conn, "c1", &[ledger("c1-1", "HDFC Bank A/c", "Bank Accounts", None)]).unwrap();

        assert_eq!(company_name(&conn, "c1").unwrap().as_deref(), Some("Acme Ltd"));
        assert_eq!(read_companies(&conn).unwrap().0.len(), 1);
        assert_eq!(ledger_by_guid(&conn, "c1-1").unwrap().unwrap().name, "HDFC Bank A/c");
        let shown: String = conn
            .query_row("SELECT debit_ledger_name FROM ledger_entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(shown, "HDFC Bank A/c");
    }

    /// Only the companies the user chose live in Bridge: a refresh from Tally
    /// renames them but never adds the other open companies, and a removed
    /// company keeps its name (for old data) while dropping out of the list.
    #[test]
    fn only_selected_companies_belong_to_bridge() {
        let conn = crate::db::open_in_memory().unwrap();
        let co = |g: &str, n: &str| TallyCompany { guid: g.into(), name: n.into() };
        set_bridge_companies(&conn, &[co("a", "Alpha"), co("b", "Beta")]).unwrap();

        // Tally has a third company open; the refresh only renames ours.
        upsert_companies(&conn, &[co("a", "Alpha Ltd"), co("b", "Beta"), co("x", "Extra")]).unwrap();
        let names: Vec<String> = read_companies(&conn).unwrap().0.into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["Alpha Ltd", "Beta"]);
        assert_eq!(company_name(&conn, "x").unwrap(), None);

        // Remove Beta, add Extra.
        set_bridge_companies(&conn, &[co("a", "Alpha Ltd"), co("x", "Extra")]).unwrap();
        let guids: Vec<String> = read_companies(&conn).unwrap().0.into_iter().map(|c| c.guid).collect();
        assert_eq!(guids, ["a", "x"]);
        assert_eq!(company_name(&conn, "b").unwrap().as_deref(), Some("Beta"));
        assert_eq!(read_all_company_names(&conn).unwrap().len(), 3);

        // Re-adding Beta brings it back.
        set_bridge_companies(&conn, &[co("b", "Beta")]).unwrap();
        let guids: Vec<String> = read_companies(&conn).unwrap().0.into_iter().map(|c| c.guid).collect();
        assert_eq!(guids, ["b"]);
    }

    #[test]
    fn group_roles_reclassify_with_subgroups() {
        let conn = crate::db::open_in_memory().unwrap();
        upsert_ledgers(
            &conn,
            "Acme",
            &[
                ledger("g1", "HDFC", "Savings", Some("123456")),
                ledger("g2", "Zerodha", "Brokers", None),
                ledger("g3", "Cash", "Cash-in-Hand", None),
            ],
        )
        .unwrap();
        // Unset: built-in guesses only (read back ordered by name).
        let cash = ledger_by_guid(&conn, "g3").unwrap().unwrap();
        assert!(cash.is_cash);
        assert!(!ledger_by_guid(&conn, "g1").unwrap().unwrap().is_bank);

        let grp = |n: &str, p: &str| TallyMasterRef { name: n.into(), parent: Some(p.into()), ..Default::default() };
        upsert_groups(&conn, "Acme", RoleKind::Ledger, &[grp("Savings", "Bank Accounts"), grp("Brokers", "Current Assets")])
            .unwrap();
        // "Savings" sits under Bank Accounts → bank by the guess on its ancestor.
        assert!(ledger_by_guid(&conn, "g1").unwrap().unwrap().is_bank);

        let cfg = GroupRoles([("broker".to_string(), vec!["Current Assets".to_string()])].into_iter().collect());
        crate::db::store::set_setting(&conn, group_roles::SETTING_KEY, &cfg.to_json()).unwrap();
        reclassify(&conn, None).unwrap();
        let z = ledger_by_guid(&conn, "g2").unwrap().unwrap();
        assert_eq!(z.roles, vec!["broker".to_string()]);

        upsert_stock_items(&conn, "Acme", &[TallyMasterRef { guid: "s1".into(), ..grp("SBIN", "Equity") }]).unwrap();
        let cfg = GroupRoles([("shares".to_string(), vec!["Equity".to_string()])].into_iter().collect());
        crate::db::store::set_setting(&conn, group_roles::SETTING_KEY, &cfg.to_json()).unwrap();
        reclassify(&conn, Some("Acme")).unwrap();
        assert_eq!(read_stock_items(&conn, "Acme").unwrap().0[0].roles, vec!["shares".to_string()]);
    }
}
