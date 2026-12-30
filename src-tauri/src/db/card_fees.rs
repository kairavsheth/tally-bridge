//! Card fee links in the DB: runs [`crate::ingest::card_fees::find`] over a
//! card's withdrawals after a statement import and keeps what it links
//! (`card_fee_links`), and reads the links back for the entry's source column.
//!
//! Only plain withdrawals take part (no contra / fund transfer, no generated
//! mirror, not deleted), and a line already in a live link is left as it is.
//! A link whose purchase or fee line was deleted since no longer counts, so
//! the line can be linked again. The card's learned rates are the rates of
//! its earlier links, newest first.

use chrono::{Duration, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
use crate::ingest::card_fees::{self, Line, MAX_DAYS};
use crate::models::{CardFee, CardFeeOf};

/// A live link: neither side deleted.
const LIVE: &str = "EXISTS (SELECT 1 FROM ledger_entries f WHERE f.id = k.entry_id AND f.deleted = 0)
     AND EXISTS (SELECT 1 FROM ledger_entries p WHERE p.id = k.purchase_entry_id AND p.deleted = 0)";

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Links the fee lines of `ledger` dated `from..=to` (padded by
/// [`MAX_DAYS`] each way). Returns how many fee lines were linked.
pub fn link_range(conn: &Connection, ledger: &str, from: NaiveDate, to: NaiveDate) -> Result<usize> {
    let pad = Duration::days(MAX_DAYS);
    let (from, to) = ((from - pad).to_string(), (to + pad).to_string());
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.entry_date, e.amount, e.txn_ref FROM ledger_entries e
          WHERE e.credit_locked = 1 AND e.debit_locked = 0 AND e.credit_ledger_guid = ?1
            AND e.deleted = 0 AND e.is_mirror = 0
            AND e.contra_status = 'none' AND e.fund_transfer_status = 'none'
            AND e.entry_date BETWEEN ?2 AND ?3
            AND NOT EXISTS (SELECT 1 FROM card_fee_links k
                             WHERE (k.entry_id = e.id OR k.purchase_entry_id = e.id) AND {LIVE})
          ORDER BY e.entry_date, e.id"
    ))?;
    let lines: Vec<Line> = stmt
        .query_map(params![ledger, from, to], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?))
        })?
        .filter_map(|r| r.ok())
        .filter_map(|(id, date, amount, reference)| {
            let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
            Some(Line { id, date, amount, reference })
        })
        .collect();
    let links = card_fees::find(&lines, &learned_rates(conn, ledger)?);
    let now = now_ms();
    for l in &links {
        for (entry, role) in [(l.markup, "markup"), (l.gst, "gst")] {
            conn.execute(
                "INSERT OR REPLACE INTO card_fee_links (entry_id, purchase_entry_id, role, rate_bps, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![entry, l.purchase, role, l.rate_bps, now],
            )?;
        }
        // A phone payment matched to the purchase learns its fees.
        super::mobile::touch_linked(conn, l.purchase)?;
    }
    Ok(links.len())
}

/// The rates of the card's live links, newest first, each once.
pub fn learned_rates(conn: &Connection, ledger: &str) -> Result<Vec<u32>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT k.rate_bps FROM card_fee_links k JOIN ledger_entries p ON p.id = k.purchase_entry_id
          WHERE k.role = 'markup' AND p.credit_ledger_guid = ?1 AND p.credit_locked = 1 AND {LIVE}
          ORDER BY k.created_at DESC, k.entry_id DESC"
    ))?;
    let mut out: Vec<u32> = Vec::new();
    for r in stmt.query_map([ledger], |r| r.get::<_, u32>(0))? {
        let r = r?;
        if !out.contains(&r) {
            out.push(r);
        }
    }
    Ok(out)
}

/// The purchase a fee line was billed for, if it is one.
pub fn fee_of(conn: &Connection, entry_id: i64) -> Result<Option<CardFeeOf>> {
    let row: Option<(i64, String, u32)> = conn
        .query_row(
            &format!(
                "SELECT k.purchase_entry_id, k.role, k.rate_bps FROM card_fee_links k WHERE k.entry_id = ?1 AND {LIVE}"
            ),
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let Some((purchase, role, rate_bps)) = row else { return Ok(None) };
    Ok(super::store::entry_ref(conn, purchase)?.map(|purchase| CardFeeOf { role, rate_bps, purchase }))
}

/// The fee lines billed for a purchase, markup first.
pub fn fees_for(conn: &Connection, entry_id: i64) -> Result<Vec<CardFee>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT k.entry_id, k.role, k.rate_bps FROM card_fee_links k WHERE k.purchase_entry_id = ?1 AND {LIVE}
          ORDER BY CASE k.role WHEN 'markup' THEN 0 ELSE 1 END, k.entry_id"
    ))?;
    let rows: Vec<(i64, String, u32)> =
        stmt.query_map([entry_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (id, role, rate_bps) in rows {
        if let Some(entry) = super::store::entry_ref(conn, id)? {
            out.push(CardFee { role, rate_bps, entry });
        }
    }
    Ok(out)
}

/// A fee or refund line was deleted or restored: phones matched to its
/// purchase re-read the purchase's fees and refunds (`Change.cardFees` /
/// `Change.cardRefund`).
pub fn touch_purchase_of(conn: &Connection, fee_entry: i64) -> Result<()> {
    let purchase: Option<i64> = conn
        .query_row(
            "SELECT purchase_entry_id FROM card_fee_links WHERE entry_id = ?1
             UNION ALL SELECT purchase_entry_id FROM card_refund_links WHERE entry_id = ?1 LIMIT 1",
            [fee_entry],
            |r| r.get(0),
        )
        .optional()?;
    match purchase {
        Some(p) => super::mobile::touch_linked(conn, p),
        None => Ok(()),
    }
}

/// After a statement import: link the fee lines around its period (never
/// fails the import).
pub fn after_statement_import(conn: &Connection, statement_id: i64) {
    let row: rusqlite::Result<(String, Option<String>, Option<String>)> = conn.query_row(
        "SELECT bank_ledger_guid, from_date, to_date FROM statements WHERE id = ?1",
        [statement_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    );
    let Ok((ledger, Some(from), Some(to))) = row else { return };
    let date = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
    let (Some(from), Some(to)) = (date(&from), date(&to)) else { return };
    if let Err(e) = link_range(conn, &ledger, from, to) {
        eprintln!("card fee linking failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LED: &str = "co-1-card";

    fn db() -> Connection {
        let c = crate::db::open_in_memory().unwrap();
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-1', 'Family')", []).unwrap();
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no, is_bank) VALUES (?1, 'co-1', 'Card 4321', 'XXXX4321', 1)",
            [LED],
        )
        .unwrap();
        c.execute(
            "INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid, from_date, to_date)
             VALUES ('s.csv', 'h1', 'co-1', ?1, '2026-05-01', '2026-05-31')",
            [LED],
        )
        .unwrap();
        c
    }

    fn entry(c: &Connection, date: &str, amount: i64, reference: Option<&str>, deposit: bool) -> i64 {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0)).unwrap();
        let (d, cr) = if deposit { (Some(LED), None) } else { (None, Some(LED)) };
        c.execute(
            "INSERT INTO ledger_entries (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
                debit_locked, credit_locked, amount, narration, txn_ref, dedupe_key, metadata)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, '', ?7, ?8, '{}')",
            params![date, d, cr, deposit as i64, !deposit as i64, amount, reference, format!("k{n}")],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn an_import_links_the_markup_and_gst_and_the_link_reads_both_ways() {
        let c = db();
        let p = entry(&c, "2026-05-02", 400_000, None, false);
        entry(&c, "2026-05-03", 7_000, None, true); // a deposit of the same size: never a fee
        let m = entry(&c, "2026-05-04", 7_000, Some("R1"), false);
        let g = entry(&c, "2026-05-04", 1_260, Some("R1"), false);
        after_statement_import(&c, 1);
        let of = fee_of(&c, m).unwrap().unwrap();
        assert_eq!((of.role.as_str(), of.rate_bps, of.purchase.id), ("markup", 175, p));
        assert_eq!(fee_of(&c, g).unwrap().unwrap().role, "gst");
        let fees = fees_for(&c, p).unwrap();
        assert_eq!(fees.iter().map(|f| (f.role.as_str(), f.entry.id)).collect::<Vec<_>>(), vec![("markup", m), ("gst", g)]);
        assert_eq!(learned_rates(&c, LED).unwrap(), vec![175]);
        // Running it again changes nothing.
        assert_eq!(link_range(&c, LED, "2026-05-01".parse().unwrap(), "2026-05-31".parse().unwrap()).unwrap(), 0);
    }

    #[test]
    fn a_learned_rate_decides_the_next_months_tie_and_a_deleted_purchase_frees_its_fees() {
        let c = db();
        // May: 2 % learned from a lone fit.
        let p1 = entry(&c, "2026-05-02", 310_000, None, false);
        entry(&c, "2026-05-04", 6_200, None, false);
        entry(&c, "2026-05-04", 1_116, None, false);
        after_statement_import(&c, 1);
        assert_eq!(fees_for(&c, p1).unwrap().len(), 2);
        // June: 62.00 is 2.5 % of 2,480.00 and 2 % of 3,100.00; the card's 2 % wins.
        entry(&c, "2026-06-02", 248_000, None, false);
        let p2 = entry(&c, "2026-06-02", 310_000, None, false);
        let m2 = entry(&c, "2026-06-04", 6_200, None, false);
        entry(&c, "2026-06-04", 1_116, None, false);
        link_range(&c, LED, "2026-06-01".parse().unwrap(), "2026-06-30".parse().unwrap()).unwrap();
        assert_eq!(fee_of(&c, m2).unwrap().unwrap().purchase.id, p2);
        // The purchase is deleted: its fees show no purchase and can link again.
        c.execute("UPDATE ledger_entries SET deleted = 1 WHERE id = ?1", [p2]).unwrap();
        assert!(fee_of(&c, m2).unwrap().is_none());
        assert!(fees_for(&c, p2).unwrap().is_empty());
    }
}
