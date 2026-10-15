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

pub fn upsert_companies(conn: &Connection, companies: &[TallyCompany]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM tally_companies", [])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO tally_companies (name, guid, fetched_at)
             VALUES (?1, ?2, datetime('now'))",
        )?;
        for c in companies {
            stmt.execute(params![c.name, c.guid])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Cached companies and the oldest `fetched_at` among them.
pub fn read_companies(conn: &Connection) -> Result<(Vec<TallyCompany>, Option<NaiveDateTime>)> {
    let mut stmt =
        conn.prepare("SELECT name, guid, fetched_at FROM tally_companies ORDER BY name")?;
    let rows = stmt.query_map([], |r| {
        Ok((TallyCompany { name: r.get(0)?, guid: r.get(1)? }, r.get::<_, Option<NaiveDateTime>>(2)?))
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

/// Replace a company's cached ledgers wholesale. Their roles/flags are then
/// derived from the user's group roles (the parsed flags are only guesses).
pub fn upsert_ledgers(conn: &Connection, company: &str, ledgers: &[TallyLedger]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM tally_ledgers WHERE company = ?1", [company])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO tally_ledgers
                 (guid, company, name, parent, is_bank, bank_account_no,
                  opening_balance, closing_balance, link_group, linked_company,
                  linked_ledger, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, datetime('now'))",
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
                l.linked_company,
                l.linked_ledger,
            ])?;
        }
    }
    tx.commit()?;
    reclassify(conn, Some(company))
}

const LEDGER_COLUMNS: &str = "guid, name, parent, is_bank, is_od, is_cash, bank_account_no,
                      opening_balance, closing_balance, link_group,
                      linked_company, linked_ledger, roles, fetched_at";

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
            linked_company: r.get(10)?,
            linked_ledger: r.get(11)?,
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
            let mut stmt = tx.prepare("SELECT name, parent FROM tally_stock_items WHERE company = ?1")?;
            let rows = stmt.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut upd =
            tx.prepare("UPDATE tally_stock_items SET roles = ?3 WHERE company = ?1 AND name = ?2")?;
        for (name, parent) in &items {
            let roles = group_roles::roles_of(&config, &tree, RoleKind::Stock, parent.as_deref());
            upd.execute(params![company, name, group_roles::join_roles(&roles)])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// --- name-only master caches (stock items, godowns) -------------------------

/// The two name-keyed master caches share one shape; the table name is a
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
        for i in items {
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
    Ok(())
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
    }

    #[test]
    fn master_caches_roundtrip_per_company() {
        let conn = crate::db::open_in_memory().unwrap();
        let items = vec![
            TallyMasterRef { name: "SBIN".into(), guid: Some("g1".into()), ..Default::default() },
            TallyMasterRef { name: "GOLDETF".into(), guid: None, ..Default::default() },
        ];
        upsert_stock_items(&conn, "Acme", &items).unwrap();
        upsert_godowns(&conn, "Acme", &[TallyMasterRef { name: "NJ India".into(), guid: None, ..Default::default() }])
            .unwrap();

        let (si, ts) = read_stock_items(&conn, "Acme").unwrap();
        assert_eq!(si.len(), 2);
        assert!(ts.is_some());
        let (gd, _) = read_godowns(&conn, "Acme").unwrap();
        assert_eq!(gd.len(), 1);
        assert!(read_stock_items(&conn, "Other").unwrap().0.is_empty());

        // Wholesale replacement per company.
        upsert_stock_items(&conn, "Acme", &[TallyMasterRef { name: "ITC".into(), guid: None, ..Default::default() }])
            .unwrap();
        assert_eq!(read_stock_items(&conn, "Acme").unwrap().0.len(), 1);
    }

    #[test]
    fn upsert_replaces_company_ledgers() {
        let conn = crate::db::open_in_memory().unwrap();
        upsert_ledgers(&conn, "Acme", &[ledger("g1", "A", "Bank Accounts", None)]).unwrap();
        upsert_ledgers(&conn, "Acme", &[ledger("g2", "B", "Bank Accounts", None)]).unwrap();
        let (all, _) = read_ledgers(&conn, "Acme", false).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].guid, "g2");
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

        upsert_stock_items(&conn, "Acme", &[grp("SBIN", "Equity")]).unwrap();
        let cfg = GroupRoles([("shares".to_string(), vec!["Equity".to_string()])].into_iter().collect());
        crate::db::store::set_setting(&conn, group_roles::SETTING_KEY, &cfg.to_json()).unwrap();
        reclassify(&conn, Some("Acme")).unwrap();
        assert_eq!(read_stock_items(&conn, "Acme").unwrap().0[0].roles, vec!["shares".to_string()]);
    }
}
