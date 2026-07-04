//! Cache of Tally masters (companies, ledgers) in the encrypted DB.
//!
//! Ledgers are referenced everywhere by GUID; names and balances are cache.
//! The cache is refreshed on demand and judged stale past a TTL. When Tally
//! is unreachable the (possibly stale) cache is still served, with a warning
//! so the UI can flag it.

use chrono::{NaiveDateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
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

/// Replace a company's cached ledgers wholesale.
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
    Ok(())
}

/// Cached ledgers for a company (optionally only bank/bank-OD), plus the
/// oldest `fetched_at`.
pub fn read_ledgers(
    conn: &Connection,
    company: &str,
    bank_only: bool,
) -> Result<(Vec<TallyLedger>, Option<NaiveDateTime>)> {
    let sql = "SELECT guid, name, parent, is_bank, bank_account_no,
                      opening_balance, closing_balance, link_group,
                      linked_company, linked_ledger, fetched_at
               FROM tally_ledgers
               WHERE company = ?1 AND (?2 = 0 OR is_bank = 1)
               ORDER BY name";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![company, bank_only as i64], |r| {
        let parent: Option<String> = r.get(2)?;
        Ok((
            TallyLedger {
                guid: r.get(0)?,
                name: r.get(1)?,
                is_bank: r.get::<_, i64>(3)? != 0,
                is_cash: parent.as_deref().is_some_and(crate::tally::xml::is_cash_group),
                parent,
                bank_account_no: r.get(4)?,
                opening_balance: r.get(5)?,
                closing_balance: r.get(6)?,
                link_group: r.get::<_, Option<String>>(7)?.and_then(|s| s.parse().ok()),
                linked_company: r.get(8)?,
                linked_ledger: r.get(9)?,
            },
            r.get::<_, Option<NaiveDateTime>>(10)?,
        ))
    })?;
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
    Ok(conn
        .query_row(
            "SELECT guid, name, parent, is_bank, bank_account_no,
                    opening_balance, closing_balance, link_group,
                    linked_company, linked_ledger
             FROM tally_ledgers WHERE guid = ?1",
            [guid],
            |r| {
                let parent: Option<String> = r.get(2)?;
                Ok(TallyLedger {
                    guid: r.get(0)?,
                    name: r.get(1)?,
                    is_bank: r.get::<_, i64>(3)? != 0,
                    is_cash: parent.as_deref().is_some_and(crate::tally::xml::is_cash_group),
                    parent,
                    bank_account_no: r.get(4)?,
                    opening_balance: r.get(5)?,
                    closing_balance: r.get(6)?,
                    link_group: r.get::<_, Option<String>>(7)?.and_then(|s| s.parse().ok()),
                    linked_company: r.get(8)?,
                    linked_ledger: r.get(9)?,
                })
            },
        )
        .optional()?)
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
        let mut stmt = tx.prepare(&format!(
            "INSERT INTO {} (company, name, guid, fetched_at)
             VALUES (?1, ?2, ?3, datetime('now'))",
            table.name()
        ))?;
        for i in items {
            stmt.execute(params![company, i.name, i.guid])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn read_masters(
    conn: &Connection,
    table: MasterTable,
    company: &str,
) -> Result<(Vec<TallyMasterRef>, Option<NaiveDateTime>)> {
    let mut stmt = conn.prepare(&format!(
        "SELECT name, guid, fetched_at FROM {} WHERE company = ?1 ORDER BY name",
        table.name()
    ))?;
    let rows = stmt.query_map([company], |r| {
        Ok((
            TallyMasterRef { name: r.get(0)?, guid: r.get(1)? },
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
            is_bank: crate::tally::xml::is_bank_group(parent),
            is_cash: crate::tally::xml::is_cash_group(parent),
            bank_account_no: acct.map(Into::into),
            opening_balance: Some(1000),
            closing_balance: Some(2000),
            link_group: crate::tally::xml::link_group_kind(parent),
            linked_company: None,
            linked_ledger: None,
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
            TallyMasterRef { name: "SBIN".into(), guid: Some("g1".into()) },
            TallyMasterRef { name: "GOLDETF".into(), guid: None },
        ];
        upsert_stock_items(&conn, "Acme", &items).unwrap();
        upsert_godowns(&conn, "Acme", &[TallyMasterRef { name: "NJ India".into(), guid: None }])
            .unwrap();

        let (si, ts) = read_stock_items(&conn, "Acme").unwrap();
        assert_eq!(si.len(), 2);
        assert!(ts.is_some());
        let (gd, _) = read_godowns(&conn, "Acme").unwrap();
        assert_eq!(gd.len(), 1);
        assert!(read_stock_items(&conn, "Other").unwrap().0.is_empty());

        // Wholesale replacement per company.
        upsert_stock_items(&conn, "Acme", &[TallyMasterRef { name: "ITC".into(), guid: None }])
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
}
