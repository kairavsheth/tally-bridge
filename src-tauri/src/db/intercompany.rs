//! CRUD for `intercompany_links` — the local cache/source of truth behind
//! the Settings "Intercompany Accounts" section. See
//! `db/sql/0005_intercompany_links.sql` and `commands/intercompany.rs`.

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
use crate::models::{IntercompanyLink, IntercompanyLinkInput, LinkGroupKind};

fn row_to_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<IntercompanyLink> {
    Ok(IntercompanyLink {
        id: r.get(0)?,
        company_a: r.get(1)?,
        ledger_a_guid: r.get(2)?,
        ledger_a_name: r.get(3)?,
        group_kind_a: r.get::<_, String>(4)?.parse().unwrap_or(LinkGroupKind::FamilyLoan),
        company_b: r.get(5)?,
        ledger_b_guid: r.get(6)?,
        ledger_b_name: r.get(7)?,
        group_kind_b: r.get::<_, String>(8)?.parse().unwrap_or(LinkGroupKind::FamilyLoan),
        synced_to_tally: r.get::<_, i64>(9)? != 0,
        sync_warning: None,
    })
}

const SELECT_COLUMNS: &str = "id, company_a, ledger_a_guid, ledger_a_name, group_kind_a,
                               company_b, ledger_b_guid, ledger_b_name, group_kind_b,
                               synced_to_tally";

pub fn list(conn: &Connection) -> Result<Vec<IntercompanyLink>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_COLUMNS} FROM intercompany_links ORDER BY company_a, ledger_a_name"
    ))?;
    let rows = stmt.query_map([], row_to_link)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<IntercompanyLink>> {
    Ok(conn
        .query_row(
            &format!("SELECT {SELECT_COLUMNS} FROM intercompany_links WHERE id = ?1"),
            [id],
            row_to_link,
        )
        .optional()?)
}

/// True if `guid` is already the A- or B-side of an existing link (a ledger
/// may only be linked once).
pub fn ledger_already_linked(conn: &Connection, guid: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM intercompany_links WHERE ledger_a_guid = ?1 OR ledger_b_guid = ?1",
        [guid],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

pub fn insert(
    conn: &Connection,
    input: &IntercompanyLinkInput,
    group_kind_a: LinkGroupKind,
    group_kind_b: LinkGroupKind,
    synced_to_tally: bool,
) -> Result<IntercompanyLink> {
    conn.execute(
        "INSERT INTO intercompany_links
             (company_a, ledger_a_guid, ledger_a_name, group_kind_a,
              company_b, ledger_b_guid, ledger_b_name, group_kind_b, synced_to_tally)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            input.company_a,
            input.ledger_a_guid,
            input.ledger_a_name,
            group_kind_a.as_str(),
            input.company_b,
            input.ledger_b_guid,
            input.ledger_b_name,
            group_kind_b.as_str(),
            synced_to_tally as i64,
        ],
    )?;
    let id = conn.last_insert_rowid();
    Ok(get(conn, id)?.expect("just inserted"))
}

/// Returns the deleted row (if any) so the caller can best-effort unlink it
/// in Tally too.
pub fn delete(conn: &Connection, id: i64) -> Result<Option<IntercompanyLink>> {
    let existing = get(conn, id)?;
    if existing.is_some() {
        conn.execute("DELETE FROM intercompany_links WHERE id = ?1", [id])?;
    }
    Ok(existing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(a_guid: &str, b_guid: &str) -> IntercompanyLinkInput {
        IntercompanyLinkInput {
            company_a: "Acme A".into(),
            ledger_a_guid: a_guid.into(),
            ledger_a_name: "Loan from B".into(),
            company_b: "Acme B".into(),
            ledger_b_guid: b_guid.into(),
            ledger_b_name: "Loan from A".into(),
        }
    }

    #[test]
    fn insert_list_get_delete_roundtrip() {
        let conn = crate::db::open_in_memory().unwrap();
        let link = insert(
            &conn,
            &input("ga", "gb"),
            LinkGroupKind::FamilyLoan,
            LinkGroupKind::FamilyLoan,
            true,
        )
        .unwrap();
        assert!(link.id > 0);
        assert!(link.synced_to_tally);

        let all = list(&conn).unwrap();
        assert_eq!(all.len(), 1);

        let fetched = get(&conn, link.id).unwrap().unwrap();
        assert_eq!(fetched.ledger_a_guid, "ga");

        assert!(ledger_already_linked(&conn, "ga").unwrap());
        assert!(ledger_already_linked(&conn, "gb").unwrap());
        assert!(!ledger_already_linked(&conn, "gc").unwrap());

        let deleted = delete(&conn, link.id).unwrap().unwrap();
        assert_eq!(deleted.id, link.id);
        assert!(list(&conn).unwrap().is_empty());
        assert!(delete(&conn, link.id).unwrap().is_none());
    }

    #[test]
    fn duplicate_guid_rejected_by_unique_constraint() {
        let conn = crate::db::open_in_memory().unwrap();
        insert(&conn, &input("ga", "gb"), LinkGroupKind::FamilyLoan, LinkGroupKind::FamilyLoan, true)
            .unwrap();
        let result = insert(
            &conn,
            &input("ga", "gd"),
            LinkGroupKind::FamilyLoan,
            LinkGroupKind::FamilyLoan,
            true,
        );
        assert!(result.is_err());
    }
}
