//! Card refund links in the DB: runs [`crate::ingest::card_refunds::find`]
//! over a card's deposits after a statement import and keeps what it links
//! (`card_refund_links`), and reads the links back for the Daybook.
//!
//! Only plain lines take part (no contra / fund transfer, no generated mirror,
//! not deleted, not a fee line); a line already in a live link is left as it
//! is, and a purchase is refunded at most once. A link whose purchase or
//! refund line was deleted no longer counts.

use chrono::{Duration, NaiveDate};
use rusqlite::{params, Connection};

use crate::daybook::narration;
use crate::error::Result;
use crate::ingest::card_refunds::{self, Line, Purchase, FEE_DAYS, MAX_DAYS};
use crate::models::{CardFee, CardFeeOf};

const LIVE: &str = "EXISTS (SELECT 1 FROM ledger_entries f WHERE f.id = k.entry_id AND f.deleted = 0)
     AND EXISTS (SELECT 1 FROM ledger_entries p WHERE p.id = k.purchase_entry_id AND p.deleted = 0)";

const PLAIN: &str = "e.deleted = 0 AND e.is_mirror = 0 AND e.contra_status = 'none' AND e.fund_transfer_status = 'none'";

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The payee of a statement narration (else the narration itself).
fn payee(statement: &str) -> String {
    narration::parse(statement).counterparty.filter(|c| !c.trim().is_empty()).unwrap_or_else(|| statement.to_string())
}

fn date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// Links the refunds of `ledger` around `from..=to`: deposits from
/// [`FEE_DAYS`] before it to [`MAX_DAYS`] after it (an earlier month's
/// statement imported late still finds its later refunds), against purchases
/// up to [`MAX_DAYS`] before them. Returns how many refund lines were linked.
pub fn link_range(conn: &Connection, ledger: &str, from: NaiveDate, to: NaiveDate) -> Result<usize> {
    let (dfrom, dto) = ((from - Duration::days(FEE_DAYS)).to_string(), (to + Duration::days(MAX_DAYS + FEE_DAYS)).to_string());
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.entry_date, e.amount, COALESCE(json_extract(e.metadata, '$.statementNarration'), '')
           FROM ledger_entries e
          WHERE e.debit_locked = 1 AND e.credit_locked = 0 AND e.debit_ledger_guid = ?1 AND {PLAIN}
            AND e.entry_date BETWEEN ?2 AND ?3
            AND NOT EXISTS (SELECT 1 FROM card_refund_links k WHERE k.entry_id = e.id AND {LIVE})
          ORDER BY e.entry_date, e.id"
    ))?;
    let deposits: Vec<Line> = stmt
        .query_map(params![ledger, dfrom, dto], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
        })?
        .filter_map(|r| r.ok())
        // The whole narration too: the payee alone may have lost "PAYMENT RECEIVED".
        .filter(|(_, _, _, s)| !card_refunds::not_a_refund(s))
        .filter_map(|(id, d, amount, s)| Some(Line { id, date: date(&d)?, amount, payee: payee(&s) }))
        .collect();
    if deposits.is_empty() {
        return Ok(0);
    }
    let (pfrom, pto) = ((from - Duration::days(MAX_DAYS + FEE_DAYS)).to_string(), dto.clone());
    let mut stmt = conn.prepare(&format!(
        "SELECT e.id, e.entry_date, e.amount, COALESCE(json_extract(e.metadata, '$.statementNarration'), ''),
                (SELECT f.rate_bps FROM card_fee_links f WHERE f.purchase_entry_id = e.id AND f.role = 'markup'
                    AND EXISTS (SELECT 1 FROM ledger_entries x WHERE x.id = f.entry_id AND x.deleted = 0))
           FROM ledger_entries e
          WHERE e.credit_locked = 1 AND e.debit_locked = 0 AND e.credit_ledger_guid = ?1 AND {PLAIN}
            AND e.entry_date BETWEEN ?2 AND ?3
            AND NOT EXISTS (SELECT 1 FROM card_fee_links f WHERE f.entry_id = e.id)
            AND NOT EXISTS (SELECT 1 FROM card_refund_links k WHERE k.purchase_entry_id = e.id AND k.role = 'refund' AND {LIVE})
          ORDER BY e.entry_date, e.id"
    ))?;
    let purchases: Vec<Purchase> = stmt
        .query_map(params![ledger, pfrom, pto], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<u32>>(4)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .filter_map(|(id, d, amount, s, bps)| {
            Some(Purchase { line: Line { id, date: date(&d)?, amount, payee: payee(&s) }, markup_bps: bps })
        })
        .collect();
    let links = card_refunds::find(&deposits, &purchases);
    let now = now_ms();
    for l in &links {
        conn.execute(
            "INSERT OR REPLACE INTO card_refund_links (entry_id, purchase_entry_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![l.entry, l.purchase, l.role, now],
        )?;
        // Phones matched to the purchase hear of it (`Change.cardRefund`).
        super::mobile::touch_linked(conn, l.purchase)?;
    }
    Ok(links.len())
}

/// The purchase a refund line refunds, if it is one. `role` is `refund` /
/// `refundMarkup` / `refundGst`; `rate_bps` is the purchase's markup rate (0
/// when it has none).
pub fn refund_of(conn: &Connection, entry_id: i64) -> Result<Option<CardFeeOf>> {
    let row: Option<(i64, String)> = conn
        .query_row(
            &format!("SELECT k.purchase_entry_id, k.role FROM card_refund_links k WHERE k.entry_id = ?1 AND {LIVE}"),
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let Some((purchase, role)) = row else { return Ok(None) };
    let rate_bps = markup_bps(conn, purchase)?;
    Ok(super::store::entry_ref(conn, purchase)?.map(|purchase| CardFeeOf { role: wire_role(&role), rate_bps, purchase }))
}

/// The refund lines of a purchase, the refund first.
pub fn refunds_for(conn: &Connection, entry_id: i64) -> Result<Vec<CardFee>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT k.entry_id, k.role FROM card_refund_links k WHERE k.purchase_entry_id = ?1 AND {LIVE}
          ORDER BY CASE k.role WHEN 'refund' THEN 0 WHEN 'markup' THEN 1 ELSE 2 END, k.entry_id"
    ))?;
    let rows: Vec<(i64, String)> = stmt.query_map([entry_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let rate_bps = markup_bps(conn, entry_id)?;
    let mut out = Vec::new();
    for (id, role) in rows {
        if let Some(entry) = super::store::entry_ref(conn, id)? {
            out.push(CardFee { role: wire_role(&role), rate_bps, entry });
        }
    }
    Ok(out)
}

fn wire_role(role: &str) -> String {
    match role {
        "markup" => "refundMarkup",
        "gst" => "refundGst",
        _ => "refund",
    }
    .to_string()
}

fn markup_bps(conn: &Connection, purchase: i64) -> Result<u32> {
    Ok(conn
        .query_row(
            "SELECT f.rate_bps FROM card_fee_links f JOIN ledger_entries m ON m.id = f.entry_id AND m.deleted = 0
              WHERE f.purchase_entry_id = ?1 AND f.role = 'markup'",
            [purchase],
            |r| r.get::<_, u32>(0),
        )
        .unwrap_or(0))
}

/// After a statement import: link the refunds around its period (never fails
/// the import). Runs after the fee lines are linked, so a foreign purchase's
/// markup rate is known.
pub fn after_statement_import(conn: &Connection, statement_id: i64) {
    let row: rusqlite::Result<(String, Option<String>, Option<String>)> = conn.query_row(
        "SELECT bank_ledger_guid, from_date, to_date FROM statements WHERE id = ?1",
        [statement_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    );
    let Ok((ledger, Some(from), Some(to))) = row else { return };
    let (Some(from), Some(to)) = (date(&from), date(&to)) else { return };
    if let Err(e) = link_range(conn, &ledger, from, to) {
        eprintln!("card refund linking failed: {e}");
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

    fn entry(c: &Connection, date: &str, amount: i64, text: &str, deposit: bool) -> i64 {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0)).unwrap();
        let (d, cr) = if deposit { (Some(LED), None) } else { (None, Some(LED)) };
        c.execute(
            "INSERT INTO ledger_entries (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
                debit_locked, credit_locked, amount, narration, dedupe_key, metadata)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, '', ?7, json_object('statementNarration', ?8))",
            params![date, d, cr, deposit as i64, !deposit as i64, amount, format!("k{n}"), text],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    #[test]
    fn a_foreign_refund_and_its_fee_refunds_link_to_the_purchase_both_ways() {
        let c = db();
        // Invented figures: a 3.5 % markup + 18 % GST on it, then all of it credited back.
        let p = entry(&c, "2026-05-02", 120_000, "CLOUDBOX INC", false);
        entry(&c, "2026-05-04", 4_200, "MARKUP FEE", false);
        entry(&c, "2026-05-04", 756, "IGST", false);
        crate::db::card_fees::after_statement_import(&c, 1);
        let r = entry(&c, "2026-05-20", 120_000, "CLOUDBOX INC REFUND", true);
        let m = entry(&c, "2026-05-21", 4_200, "MARKUP FEE REVERSAL", true);
        let g = entry(&c, "2026-05-21", 756, "IGST REVERSAL", true);
        entry(&c, "2026-05-25", 120_000, "PAYMENT RECEIVED", true); // a bill payment: no payee match
        after_statement_import(&c, 1);
        let of = refund_of(&c, r).unwrap().unwrap();
        assert_eq!((of.role.as_str(), of.rate_bps, of.purchase.id), ("refund", 350, p));
        assert_eq!(refund_of(&c, m).unwrap().unwrap().role, "refundMarkup");
        assert_eq!(refund_of(&c, g).unwrap().unwrap().role, "refundGst");
        let back: Vec<_> = refunds_for(&c, p).unwrap().into_iter().map(|f| (f.role, f.entry.id)).collect();
        assert_eq!(back, vec![("refund".into(), r), ("refundMarkup".into(), m), ("refundGst".into(), g)]);
        // Again: nothing new; a deleted refund frees the purchase.
        assert_eq!(link_range(&c, LED, "2026-05-01".parse().unwrap(), "2026-05-31".parse().unwrap()).unwrap(), 0);
        c.execute("UPDATE ledger_entries SET deleted = 1 WHERE id = ?1", [r]).unwrap();
        assert!(refund_of(&c, r).unwrap().is_none());
    }
}
