//! CRUD for `intercompany_links` — the local cache/source of truth behind
//! the Settings "Intercompany Accounts" section. See
//! `db/sql/0001_schema.sql` and `commands/intercompany.rs`.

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
        child_company: r.get(10)?,
        parent_card_guid: r.get(11)?,
        parent_card_name: r.get(12)?,
        sync_warning: None,
    })
}

const SELECT_COLUMNS: &str = "id, company_a, ledger_a_guid, ledger_a_name, group_kind_a,
                               company_b, ledger_b_guid, ledger_b_name, group_kind_b,
                               synced_to_tally, child_company, parent_card_guid, parent_card_name";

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

/// Record which side of an add-on card link is the add-on holder's (the
/// child) and its parent card ledger (`None`s clear it).
pub fn set_parent_card(conn: &Connection, id: i64, child_company: Option<&str>, parent: Option<(&str, &str)>) -> Result<()> {
    conn.execute(
        "UPDATE intercompany_links SET child_company = ?2, parent_card_guid = ?3, parent_card_name = ?4 WHERE id = ?1",
        params![id, child_company, parent.map(|p| p.0), parent.map(|p| p.1)],
    )?;
    Ok(())
}

/// Adopt parent cards Tally already records (the PARENTCARDLEDGER UDF on a
/// cached add-on ledger) into add-on links that don't name one yet.
pub fn adopt_parent_cards(conn: &Connection) -> Result<usize> {
    let mut n = 0;
    for link in list(conn)?.into_iter().filter(|l| l.parent_card_guid.is_none()) {
        for (company, guid) in [(&link.company_a, &link.ledger_a_guid), (&link.company_b, &link.ledger_b_guid)] {
            let found: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT p.guid, p.name FROM tally_ledgers l JOIN tally_ledgers p ON p.guid = l.parent_card_ledger_guid
                     WHERE l.guid = ?1 AND l.link_group = 'addonCard'",
                    [guid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((pg, pn)) = found {
                set_parent_card(conn, link.id, Some(company), Some((&pg, pn.as_deref().unwrap_or(&pg))))?;
                n += 1;
                break;
            }
        }
    }
    Ok(n)
}

/// An add-on card ledger's parent card: `(parent card ledger GUID, its
/// company)` — from its link, else the PARENTCARDLEDGER UDF on the cache.
pub fn parent_card_of(conn: &Connection, addon_ledger: &str) -> Result<Option<(String, String)>> {
    let from_link: Option<String> = conn
        .query_row(
            "SELECT parent_card_guid FROM intercompany_links
             WHERE parent_card_guid IS NOT NULL
               AND ((company_a = child_company AND ledger_a_guid = ?1)
                 OR (company_b = child_company AND ledger_b_guid = ?1))",
            [addon_ledger],
            |r| r.get(0),
        )
        .optional()?;
    let guid = match from_link {
        Some(g) => Some(g),
        None => conn
            .query_row("SELECT parent_card_ledger_guid FROM tally_ledgers WHERE guid = ?1", [addon_ledger], |r| {
                r.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten(),
    };
    let Some(guid) = guid.filter(|g| !g.trim().is_empty()) else { return Ok(None) };
    let company: Option<String> =
        conn.query_row("SELECT company FROM tally_ledgers WHERE guid = ?1", [&guid], |r| r.get(0)).optional()?;
    Ok(company.map(|c| (guid, c)))
}

/// How many active, unpushed fund-transfer / cross-posting entries (or
/// cross-posted split lines) book one of `guids` as their pair ledger.
pub fn unpushed_pair_uses(conn: &Connection, guids: &[&str]) -> Result<i64> {
    let mut n = 0;
    for g in guids {
        n += conn.query_row(
            "SELECT COUNT(*) FROM ledger_entries
             WHERE deleted = 0 AND tally_voucher_id IS NULL
               AND (fund_transfer_status = 'linked' OR cross_post_status = 'posted')
               AND (debit_ledger_guid = ?1 OR credit_ledger_guid = ?1)",
            [g],
            |r| r.get::<_, i64>(0),
        )?;
        n += conn.query_row(
            "SELECT COUNT(*) FROM entry_splits l JOIN ledger_entries e ON e.id = l.entry_id
             WHERE l.ledger_guid = ?1 AND l.link_id IS NOT NULL AND e.deleted = 0 AND e.tally_voucher_id IS NULL",
            [g],
            |r| r.get::<_, i64>(0),
        )?;
    }
    Ok(n)
}

/// Net of the app's active, not-yet-pushed entries on `guid`, in Tally's
/// sign (credits positive, debits negative) — what pushing them would add to
/// the ledger's Tally balance.
pub fn pending_net(conn: &Connection, guid: &str) -> Result<i64> {
    let whole: i64 = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN credit_ledger_guid = ?1 THEN amount ELSE 0 END), 0)
              - COALESCE(SUM(CASE WHEN debit_ledger_guid = ?1 THEN amount ELSE 0 END), 0)
         FROM ledger_entries
         WHERE deleted = 0 AND tally_voucher_id IS NULL
           AND (debit_ledger_guid = ?1 OR credit_ledger_guid = ?1)",
        [guid],
        |r| r.get(0),
    )?;
    // Split lines (e.g. a cross-posted line through this loan ledger) sit on
    // the entry's open side: credited when the bank is debited.
    let split: i64 = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN e.debit_locked = 1 THEN l.amount ELSE -l.amount END), 0)
         FROM entry_splits l JOIN ledger_entries e ON e.id = l.entry_id
         WHERE l.ledger_guid = ?1 AND e.deleted = 0 AND e.tally_voucher_id IS NULL",
        [guid],
        |r| r.get(0),
    )?;
    Ok(whole + split)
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
        // A ledger sits on one link at most (unique constraint).
        let again = insert(&conn, &input("ga", "gd"), LinkGroupKind::FamilyLoan, LinkGroupKind::FamilyLoan, true);
        assert!(again.is_err());

        let deleted = delete(&conn, link.id).unwrap().unwrap();
        assert_eq!(deleted.id, link.id);
        assert!(list(&conn).unwrap().is_empty());
        assert!(delete(&conn, link.id).unwrap().is_none());
    }

    #[test]
    fn pending_net_counts_only_active_unpushed_entries_in_tally_sign() {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO statements(id, file_name, file_hash, company, bank_ledger_guid)
             VALUES (1, 'f', 'h', 'C', 'bank')",
            [],
        )
        .unwrap();
        let add = |key: &str, dr: &str, cr: &str, amount: i64, deleted: i64, voucher: Option<&str>| {
            conn.execute(
                "INSERT INTO ledger_entries(statement_id, entry_date, debit_ledger_guid,
                     credit_ledger_guid, amount, narration, dedupe_key, deleted, tally_voucher_id)
                 VALUES (1, '2026-04-01', ?1, ?2, ?3, '', ?4, ?5, ?6)",
                params![dr, cr, amount, key, deleted, voucher],
            )
            .unwrap();
        };
        add("k1", "loan", "bank", 1_000, 0, None); // debit: -1,000
        add("k2", "bank", "loan", 300, 0, None); // credit: +300
        add("k3", "loan", "bank", 5_000, 1, None); // deleted
        add("k4", "loan", "bank", 7_000, 0, Some("1")); // already in Tally
        assert_eq!(pending_net(&conn, "loan").unwrap(), -700);
        assert_eq!(pending_net(&conn, "other").unwrap(), 0);
    }

    #[test]
    fn an_add_on_link_names_its_parent_card() {
        let conn = crate::db::open_in_memory().unwrap();
        let led = |guid: &str, name: &str, bank: bool, addon: bool, parent_card: Option<&str>| crate::models::TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: Some(if addon { "Add-on Card" } else if bank { "Bank Accounts" } else { "Indirect Expenses" }.into()),
            is_bank: bank,
            link_group: addon.then_some(LinkGroupKind::AddonCard),
            parent_card_ledger_guid: parent_card.map(String::from),
            ..Default::default()
        };
        // XYZ holds the card (4321); ABC holds an add-on, tracked in ABC's books.
        crate::db::cache::upsert_ledgers(&conn, "xyz", &[led("xyz-cc", "HDFC CC 4321", true, false, None), led("xyz-addon", "Add-on ABC", false, true, None)]).unwrap();
        crate::db::cache::upsert_ledgers(&conn, "abc", &[led("abc-addon", "HDFC Add-on", false, true, Some("xyz-cc"))]).unwrap();
        let link = insert(
            &conn,
            &IntercompanyLinkInput {
                company_a: "xyz".into(),
                ledger_a_guid: "xyz-addon".into(),
                ledger_a_name: "Add-on ABC".into(),
                company_b: "abc".into(),
                ledger_b_guid: "abc-addon".into(),
                ledger_b_name: "HDFC Add-on".into(),
            },
            LinkGroupKind::AddonCard,
            LinkGroupKind::AddonCard,
            true,
        )
        .unwrap();
        // Tally's UDF is adopted into the link on a scan.
        assert_eq!(adopt_parent_cards(&conn).unwrap(), 1);
        let l = get(&conn, link.id).unwrap().unwrap();
        assert_eq!((l.child_company.as_deref(), l.parent_card_guid.as_deref()), (Some("abc"), Some("xyz-cc")));
        assert_eq!(parent_card_of(&conn, "abc-addon").unwrap(), Some(("xyz-cc".into(), "xyz".into())));
        // The parent's own side has none.
        assert_eq!(parent_card_of(&conn, "xyz-addon").unwrap(), None);
        // Cleared on the link and gone from Tally: none.
        set_parent_card(&conn, link.id, None, None).unwrap();
        crate::db::cache::upsert_ledgers(&conn, "abc", &[led("abc-addon", "HDFC Add-on", false, true, None)]).unwrap();
        assert_eq!(parent_card_of(&conn, "abc-addon").unwrap(), None);
    }
}
