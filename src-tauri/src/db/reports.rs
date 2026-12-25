//! Read-only queries behind the Reports screen: every **unpushed** entry of a
//! company turned into postings ([`crate::reports::Posting`]), the unpushed
//! span, and how many unpushed trade groups the report leaves out.
//!
//! An entry counts when it is active (not deleted) and has no voucher in
//! Tally yet. Its debit side is a debit posting, its credit side a credit
//! posting; an open side with no ledger goes to the *Not classified*
//! pseudo-ledger. A split entry posts its bank side for the full amount and
//! one posting per split line (a negative line on the bank's own side), as the
//! push renders it. Cross-posting mirrors are entries of their own company.

use std::collections::HashSet;

use chrono::NaiveDate;
use rusqlite::{params, Connection};

use crate::error::Result;
use crate::models::UnpushedSpan;
use crate::reports::{Posting, UNCLASSIFIED, UNCLASSIFIED_NAME};

struct Row {
    id: i64,
    date: NaiveDate,
    dg: Option<String>,
    dn: Option<String>,
    cg: Option<String>,
    cn: Option<String>,
    dl: bool,
    cl: bool,
    amount: i64,
    narration: String,
    split_count: i64,
}

const ACTIVE_UNPUSHED: &str = "e.deleted = 0 AND e.tally_voucher_id IS NULL AND s.company = ?1";

fn voucher_type(dl: bool, cl: bool) -> &'static str {
    match (dl, cl) {
        (true, true) => "Contra",
        (true, false) => "Receipt",
        (false, true) => "Payment",
        (false, false) => "Journal",
    }
}

/// Ids of `company`'s unpushed entries dated on or before `to` (to notice a
/// push that finished while a report was being read).
pub fn unpushed_ids(conn: &Connection, company: &str, to: NaiveDate) -> Result<HashSet<i64>> {
    let sql = format!(
        "SELECT e.id FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE {ACTIVE_UNPUSHED} AND e.entry_date <= ?2"
    );
    let mut st = conn.prepare(&sql)?;
    let ids = st.query_map(params![company, to], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

/// Unpushed postings of `company` dated on or before `to`.
pub fn unpushed_postings(conn: &Connection, company: &str, to: NaiveDate) -> Result<Vec<Posting>> {
    let sql = format!(
        "SELECT e.id, e.entry_date, e.debit_ledger_guid, e.debit_ledger_name, e.credit_ledger_guid,
                e.credit_ledger_name, e.debit_locked, e.credit_locked, e.amount,
                COALESCE(NULLIF(e.narration, ''), json_extract(e.metadata, '$.statementNarration'), ''),
                (SELECT COUNT(*) FROM entry_splits WHERE entry_id = e.id)
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE {ACTIVE_UNPUSHED} AND e.entry_date <= ?2
         ORDER BY e.entry_date, e.id"
    );
    let mut st = conn.prepare(&sql)?;
    let rows: Vec<Row> = st
        .query_map(params![company, to], |r| {
            Ok(Row {
                id: r.get(0)?,
                date: r.get(1)?,
                dg: r.get(2)?,
                dn: r.get(3)?,
                cg: r.get(4)?,
                cn: r.get(5)?,
                dl: r.get(6)?,
                cl: r.get(7)?,
                amount: r.get(8)?,
                narration: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
                split_count: r.get(10)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let unreviewed: HashSet<i64> = crate::db::daybook::unreviewed(conn, &ids)?;

    let mut out = Vec::new();
    for r in rows {
        let reviewed = !unreviewed.contains(&r.id);
        let vt = voucher_type(r.dl, r.cl).to_string();
        let name = |g: &Option<String>, n: &Option<String>| -> (String, String) {
            match g.as_deref().filter(|s| !s.is_empty()) {
                Some(g) => (g.to_string(), n.clone().unwrap_or_default()),
                None => (UNCLASSIFIED.to_string(), UNCLASSIFIED_NAME.to_string()),
            }
        };
        let base = Posting {
            entry_id: r.id,
            date: r.date,
            narration: r.narration.clone(),
            voucher_type: vt,
            reviewed,
            ..Default::default()
        };
        if r.split_count > 0 {
            // The bank side for the full amount, then one posting per line.
            let bank_debit = r.dl;
            let (bg, bn) = if bank_debit { name(&r.dg, &r.dn) } else { name(&r.cg, &r.cn) };
            let lines = crate::db::split::split_lines(conn, r.id)?;
            let others: Vec<String> = lines.iter().map(|l| l.ledger_name.clone()).collect();
            out.push(Posting {
                ledger_guid: bg,
                ledger_name: bn.clone(),
                dr: if bank_debit { r.amount } else { 0 },
                cr: if bank_debit { 0 } else { r.amount },
                other: others.join(", "),
                ..base.clone()
            });
            for l in lines {
                // A negative line is a deduction on the bank's own side.
                let line_debit = bank_debit == (l.amount < 0);
                let a = l.amount.abs();
                out.push(Posting {
                    ledger_guid: l.ledger_guid.clone(),
                    ledger_name: l.ledger_name.clone(),
                    dr: if line_debit { a } else { 0 },
                    cr: if line_debit { 0 } else { a },
                    other: bn.clone(),
                    ..base.clone()
                });
            }
            continue;
        }
        let (dg, dn) = name(&r.dg, &r.dn);
        let (cg, cn) = name(&r.cg, &r.cn);
        out.push(Posting { ledger_guid: dg.clone(), ledger_name: dn.clone(), dr: r.amount, other: cn.clone(), ..base.clone() });
        out.push(Posting { ledger_guid: cg, ledger_name: cn, cr: r.amount, other: dn, ..base });
    }
    // The status word, now that every posting of an entry is known.
    let unclassified: HashSet<i64> =
        out.iter().filter(|p| p.ledger_guid == UNCLASSIFIED).map(|p| p.entry_id).collect();
    for p in out.iter_mut() {
        p.status = if unclassified.contains(&p.entry_id) {
            "Needs ledger".into()
        } else if p.reviewed {
            "Done".into()
        } else {
            "Check".into()
        };
        if unclassified.contains(&p.entry_id) {
            p.reviewed = false;
        }
    }
    Ok(out)
}

/// First and last date of `company`'s unpushed entries.
pub fn unpushed_span(conn: &Connection, company: &str) -> Result<UnpushedSpan> {
    let sql = format!(
        "SELECT MIN(e.entry_date), MAX(e.entry_date), COUNT(*)
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE {ACTIVE_UNPUSHED}"
    );
    Ok(conn.query_row(&sql, [company], |r| {
        Ok(UnpushedSpan { from: r.get(0)?, to: r.get(1)?, count: r.get(2)? })
    })?)
}

/// Unpushed trade groups of `company` dated in the period (the report doesn't
/// count them yet, and says so).
pub fn unpushed_trade_groups(conn: &Connection, company: &str, from: NaiveDate, to: NaiveDate) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM trade_groups
         WHERE deleted = 0 AND tally_voucher_id IS NULL AND company = ?1
           AND trade_date >= ?2 AND trade_date <= ?3",
        params![company, from, to],
        |r| r.get(0),
    )?)
}

/// The company's name as last cached (for the report heading).
pub fn company_name(conn: &Connection, company: &str) -> String {
    conn.query_row("SELECT name FROM tally_companies WHERE guid = ?1", [company], |r| r.get::<_, String>(0))
        .unwrap_or_else(|_| company.to_string())
}

/// The cached account-group tree (`name → parent`), when Tally can't be read.
pub fn cached_groups(conn: &Connection, company: &str) -> Result<Vec<(String, String)>> {
    let mut st = conn.prepare("SELECT name, COALESCE(parent, '') FROM tally_groups WHERE company = ?1 AND kind = 'ledger'")?;
    let rows = st.query_map([company], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// The cached ledgers (`guid, name, parent`), when Tally can't be read.
pub fn cached_ledgers(conn: &Connection, company: &str) -> Result<Vec<(String, String, String)>> {
    let mut st = conn.prepare("SELECT guid, name, COALESCE(parent, '') FROM tally_ledgers WHERE company = ?1")?;
    let rows = st.query_map([company], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    /// One statement of `company` on the bank ledger "bank" and an entry on it.
    fn entry(conn: &Connection, company: &str, date: NaiveDate, deposit: bool, amount: i64, other: Option<&str>) -> i64 {
        conn.execute(
            "INSERT OR IGNORE INTO statements (file_name, file_hash, company, bank_ledger_guid) VALUES ('s.csv', ?1, ?1, 'bank')",
            [company],
        )
        .unwrap();
        let sid: i64 = conn.query_row("SELECT id FROM statements WHERE file_hash = ?1", [company], |r| r.get(0)).unwrap();
        let (dg, dn, cg, cn, dl, cl) = if deposit {
            (Some("bank"), Some("HDFC"), other, other, 1, 0)
        } else {
            (other, other, Some("bank"), Some("HDFC"), 0, 1)
        };
        conn.execute(
            "INSERT INTO ledger_entries (statement_id, entry_date, debit_ledger_guid, debit_ledger_name, credit_ledger_guid,
               credit_ledger_name, debit_locked, credit_locked, amount, narration, dedupe_key, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '', ?10, '{\"statementNarration\":\"UPI SHOP\"}')",
            params![sid, date, dg, dn, cg, cn, dl, cl, amount, format!("k{date}{amount}")],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    #[test]
    fn postings_cover_both_sides_skip_pushed_and_deleted_and_park_unclassified() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = entry(&conn, "co", d(12, 2), false, 500, Some("food"));
        let b = entry(&conn, "co", d(12, 3), true, 300, None);
        let pushed = entry(&conn, "co", d(12, 4), false, 900, Some("food"));
        let deleted = entry(&conn, "co", d(12, 5), false, 700, Some("food"));
        let _other_company = entry(&conn, "co2", d(12, 5), false, 100, Some("food"));
        let _late = entry(&conn, "co", d(12, 31), false, 50, Some("food"));
        conn.execute("UPDATE ledger_entries SET tally_voucher_id = 'V' WHERE id = ?1", [pushed]).unwrap();
        conn.execute("UPDATE ledger_entries SET deleted = 1 WHERE id = ?1", [deleted]).unwrap();

        let p = unpushed_postings(&conn, "co", d(12, 30)).unwrap();
        assert_eq!(p.len(), 4);
        let pa: Vec<&Posting> = p.iter().filter(|x| x.entry_id == a).collect();
        assert_eq!((pa[0].ledger_guid.as_str(), pa[0].dr, pa[0].cr), ("food", 500, 0));
        assert_eq!((pa[1].ledger_guid.as_str(), pa[1].dr, pa[1].cr), ("bank", 0, 500));
        assert_eq!(pa[0].voucher_type, "Payment");
        assert_eq!(pa[0].narration, "UPI SHOP");
        assert_eq!(pa[0].other, "HDFC");
        let pb: Vec<&Posting> = p.iter().filter(|x| x.entry_id == b).collect();
        assert_eq!((pb[1].ledger_guid.as_str(), pb[1].cr), (UNCLASSIFIED, 300));
        assert!(pb.iter().all(|x| x.status == "Needs ledger" && !x.reviewed));
        // Debits equal credits.
        assert_eq!(p.iter().map(|x| x.dr).sum::<i64>(), p.iter().map(|x| x.cr).sum::<i64>());

        let span = unpushed_span(&conn, "co").unwrap();
        assert_eq!((span.from, span.to, span.count), (Some(d(12, 2)), Some(d(12, 31)), 3));
    }

    #[test]
    fn a_split_posts_the_bank_in_full_and_each_line_with_deductions_on_the_bank_side() {
        let conn = crate::db::open_in_memory().unwrap();
        // A deposit of 1000 = rent 1100 − a 100 fee.
        let e = entry(&conn, "co", d(12, 2), true, 1000, None);
        for (n, g, amt) in [(1, "rent", 1100), (2, "fee", -100)] {
            conn.execute(
                "INSERT INTO entry_splits (entry_id, line_no, ledger_guid, ledger_name, amount) VALUES (?1, ?2, ?3, ?3, ?4)",
                params![e, n, g, amt],
            )
            .unwrap();
        }
        let p = unpushed_postings(&conn, "co", d(12, 30)).unwrap();
        let by = |g: &str| p.iter().find(|x| x.ledger_guid == g).map(|x| (x.dr, x.cr)).unwrap();
        assert_eq!(by("bank"), (1000, 0));
        assert_eq!(by("rent"), (0, 1100));
        assert_eq!(by("fee"), (100, 0));
        assert!(!p.iter().any(|x| x.ledger_guid == UNCLASSIFIED));
        assert_eq!(p.iter().map(|x| x.dr).sum::<i64>(), p.iter().map(|x| x.cr).sum::<i64>());
    }
}
