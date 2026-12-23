//! Split transactions: one statement entry booked against several counterpart
//! ledgers (rent + deposit received together, a bill paid for two heads …).
//!
//! The entry keeps its locked bank side; while split its **open side is
//! NULL** and its `entry_splits` lines carry the counterparts, their amounts
//! summing to the entry's. A line may be **cross-posted**: its ledger is then
//! our half of an intercompany link, and a generated mirror entry
//! (`is_mirror = 1`, `mirror_source_id` / `cross_post_partner_id` = the
//! source, dedupe key `XSPLIT|{entry}|{line}`) books the line's amount against
//! an external head in the other company — the single-line cross-posting's
//! mirror, per line. The mirror is judged by (and pushed after) its source,
//! exactly like a whole-entry cross-posting's.
//!
//! The split is saved whole ([`set_split`] replaces every line) and validated
//! here, not trusted from the editor. Push renders a split entry as one
//! voucher: the bank line for the full amount against one line per split
//! line (`vouchers::render_split_message`).

use rusqlite::{params, Connection};

use super::store::{self, EntryFacts};
use crate::error::{Error, Result};
use crate::models::{SplitLine, SplitLineInput};

/// The split lines of an entry, in order (empty when not split), with each
/// cross-posted line's company and head read from its mirror.
pub fn split_lines(conn: &Connection, entry_id: i64) -> Result<Vec<SplitLine>> {
    // The mirror's head is the side that isn't the link's other half.
    let mut st = conn.prepare(
        "SELECT l.id, l.line_no, l.ledger_guid, l.ledger_name, l.amount, l.note, l.link_id,
                l.mirror_entry_id, ms.company,
                CASE WHEN m.debit_ledger_guid = o.other THEN m.credit_ledger_guid ELSE m.debit_ledger_guid END,
                CASE WHEN m.debit_ledger_guid = o.other THEN m.credit_ledger_name ELSE m.debit_ledger_name END
         FROM entry_splits l
         LEFT JOIN ledger_entries m ON m.id = l.mirror_entry_id
         LEFT JOIN statements ms ON ms.id = m.statement_id
         LEFT JOIN (SELECT s2.id AS line_id,
                           CASE WHEN k.ledger_a_guid = s2.ledger_guid THEN k.ledger_b_guid ELSE k.ledger_a_guid END AS other
                    FROM entry_splits s2 JOIN intercompany_links k ON k.id = s2.link_id
                    WHERE s2.entry_id = ?1) o ON o.line_id = l.id
         WHERE l.entry_id = ?1
         ORDER BY l.line_no",
    )?;
    let rows = st.query_map([entry_id], |r| {
        let mirror: Option<i64> = r.get(7)?;
        Ok(SplitLine {
            id: r.get(0)?,
            line_no: r.get(1)?,
            ledger_guid: r.get(2)?,
            ledger_name: r.get(3)?,
            amount: r.get(4)?,
            note: r.get(5)?,
            link_id: r.get(6)?,
            mirror_entry_id: mirror,
            cross_post_company: if mirror.is_some() { r.get(8)? } else { None },
            head_guid: if mirror.is_some() { r.get(9)? } else { None },
            head_name: if mirror.is_some() { r.get(10)? } else { None },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A line ready to write (validated, names resolved).
struct Resolved {
    ledger_guid: String,
    ledger_name: String,
    amount: i64,
    note: String,
    cross: Option<CrossLine>,
}

/// A cross-posted line's other side.
struct CrossLine {
    link_id: i64,
    /// The cross-posted company.
    company: String,
    /// The link's other half (guid, name) — the mirror's loan side.
    pair: (String, String),
    /// The external head there (guid, name).
    head: (String, String),
}

fn ledger_name(conn: &Connection, guid: &str, company: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT name FROM tally_ledgers WHERE guid = ?1 AND company = ?2",
            params![guid, company],
            |r| r.get(0),
        )
        .optional()?)
}

/// Validate the editor's lines against the entry: at least two, each a
/// positive amount summing to the entry's, each an external ledger of the
/// entry's company — or a cross-posting through one of its links to an
/// external head of the other company.
fn resolve(conn: &Connection, f: &EntryFacts, lines: &[SplitLineInput]) -> Result<Vec<Resolved>> {
    if lines.len() < 2 {
        return Err(Error::InvalidInput(
            "a split needs at least two lines — for one ledger, set the counterpart instead".into(),
        ));
    }
    let total: i64 = lines.iter().map(|l| l.amount).sum();
    if let Some(i) = lines.iter().position(|l| l.amount == 0) {
        return Err(Error::InvalidInput(format!("line {}: enter an amount (a deduction can be negative)", i + 1)));
    }
    if total != f.amount {
        return Err(Error::InvalidInput(format!(
            "the lines add up to ₹{}.{:02}, not the entry's ₹{}.{:02}",
            total / 100,
            total % 100,
            f.amount / 100,
            f.amount % 100
        )));
    }
    let links = super::daybook::links_for(conn, &f.company, None)?;
    let mut out = Vec::with_capacity(lines.len());
    for (i, l) in lines.iter().enumerate() {
        let n = i + 1;
        let note = l.note.trim().to_string();
        match &l.cross_post {
            None => {
                let guid = l
                    .ledger_guid
                    .as_deref()
                    .filter(|g| !g.is_empty())
                    .ok_or_else(|| Error::InvalidInput(format!("line {n}: choose a ledger")))?;
                if !store::ledger_is_external(conn, guid, &f.company)? {
                    return Err(Error::InvalidInput(format!(
                        "line {n}: the ledger must be an external head of the entry's company \
                         (not a bank, cash or linked loan / add-on ledger — cross-post the line for those)"
                    )));
                }
                let name = ledger_name(conn, guid, &f.company)?.unwrap_or_else(|| guid.to_string());
                out.push(Resolved { ledger_guid: guid.into(), ledger_name: name, amount: l.amount, note, cross: None });
            }
            Some(cp) => {
                let link = links.iter().find(|k| k.own_guid == cp.pair_guid).ok_or_else(|| {
                    Error::InvalidInput(format!("line {n}: that ledger is not on an intercompany link of this company"))
                })?;
                let (own, other) = store::link_half_for(conn, link.link_id, &f.company)?;
                if !store::ledger_is_external(conn, &cp.head_guid, &other.0)? {
                    return Err(Error::InvalidInput(format!(
                        "line {n}: the cross-posting head must be an external ledger in the cross-posted company"
                    )));
                }
                let head_name = ledger_name(conn, &cp.head_guid, &other.0)?.unwrap_or_else(|| cp.head_guid.clone());
                out.push(Resolved {
                    ledger_guid: own.1,
                    ledger_name: own.2,
                    amount: l.amount,
                    note,
                    cross: Some(CrossLine {
                        link_id: link.link_id,
                        company: other.0,
                        pair: (other.1, other.2),
                        head: (cp.head_guid.clone(), head_name),
                    }),
                });
            }
        }
    }
    Ok(out)
}

/// Whether the entry is one a split can be saved on: active, not pushed, a
/// plain statement entry (one locked bank side, no contra / transfer /
/// cross-posting) — or already split.
fn ensure_splittable(conn: &Connection, entry_id: i64) -> Result<EntryFacts> {
    store::ensure_not_pushed(conn, entry_id)?;
    let f = store::entry_facts(conn, entry_id)?;
    if f.deleted {
        return Err(Error::InvalidInput("entry is deleted".into()));
    }
    if f.is_mirror {
        return Err(Error::InvalidInput("a generated mirror entry cannot be split".into()));
    }
    if f.contra_status != "none" || f.fund_transfer_status != "none" || f.cross_post_status != "none" {
        return Err(Error::InvalidInput(
            "only a normal transaction can be split — convert it to regular first".into(),
        ));
    }
    if f.debit_locked == f.credit_locked {
        return Err(Error::InvalidInput("this entry has no single bank side to split against".into()));
    }
    Ok(f)
}

/// Retire the mirrors of an entry's cross-posted lines (soft-deleted, so a
/// failed push's log keeps its row) and drop its lines.
fn drop_lines(tx: &Connection, entry_id: i64, reason: &str) -> Result<()> {
    tx.execute(
        "UPDATE ledger_entries SET deleted = 1, deleted_comment = ?2, deleted_at = ?3
         WHERE is_mirror = 1 AND deleted = 0
           AND id IN (SELECT mirror_entry_id FROM entry_splits WHERE entry_id = ?1)",
        params![entry_id, reason, store::now()],
    )?;
    tx.execute("DELETE FROM entry_splits WHERE entry_id = ?1", [entry_id])?;
    Ok(())
}

/// The open-side columns of an entry (the side that isn't the locked bank).
fn open_cols(f: &EntryFacts) -> (&'static str, &'static str) {
    if f.debit_locked {
        ("credit_ledger_guid", "credit_ledger_name")
    } else {
        ("debit_ledger_guid", "debit_ledger_name")
    }
}

/// Save an entry's split, replacing any earlier one. The open side is
/// cleared, the entry is complete (`valid`) and each cross-posted line gets
/// a fresh mirror in its company.
pub fn set_split(conn: &mut Connection, entry_id: i64, lines: &[SplitLineInput]) -> Result<()> {
    let f = ensure_splittable(conn, entry_id)?;
    let lines = resolve(conn, &f, lines)?;
    let (narration, meta): (String, String) = conn.query_row(
        "SELECT narration, metadata FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let statement_narration = serde_json::from_str::<serde_json::Value>(&meta)
        .ok()
        .and_then(|v| v.get("statementNarration").and_then(|s| s.as_str()).map(String::from));
    let (guid_col, name_col) = open_cols(&f);
    let tx = conn.transaction()?;
    drop_lines(&tx, entry_id, "Split lines changed")?;
    tx.execute(
        &format!("UPDATE ledger_entries SET {guid_col} = NULL, {name_col} = NULL, status = 'valid' WHERE id = ?1"),
        [entry_id],
    )?;
    for (i, l) in lines.iter().enumerate() {
        let line_no = (i + 1) as i64;
        let mut mirror_id: Option<i64> = None;
        if let Some(CrossLine { company, pair, head, .. }) = &l.cross {
            // As a whole-entry cross-posting: the loan (pair) side sits on the
            // bank's side, the external head on the other.
            let stmt_id = store::get_or_create_generated_statement(&tx, company)?;
            // A negative line (a deduction) books the other way round.
            let (dg, dn, cg, cn) = if f.debit_locked == (l.amount > 0) {
                (&pair.0, &pair.1, &head.0, &head.1)
            } else {
                (&head.0, &head.1, &pair.0, &pair.1)
            };
            let mirror_narration = if l.note.is_empty() { narration.clone() } else { l.note.clone() };
            tx.execute(
                "INSERT INTO ledger_entries
                     (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
                      debit_ledger_name, credit_ledger_name, debit_locked, credit_locked,
                      amount, narration, status, dedupe_key, is_mirror, mirror_source_id,
                      cross_post_status, cross_post_partner_id, metadata)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7, ?8, 'valid', ?9, 1, ?10, 'posted', ?10,
                         json_object('statementNarration', ?11, 'splitLine', ?12))",
                params![
                    stmt_id,
                    f.date,
                    dg,
                    cg,
                    dn,
                    cn,
                    l.amount.abs(),
                    mirror_narration,
                    format!("XSPLIT|{entry_id}|{line_no}"),
                    entry_id,
                    statement_narration,
                    line_no,
                ],
            )?;
            mirror_id = Some(tx.last_insert_rowid());
        }
        tx.execute(
            "INSERT INTO entry_splits (entry_id, line_no, ledger_guid, ledger_name, amount, note, link_id, mirror_entry_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                entry_id,
                line_no,
                l.ledger_guid,
                l.ledger_name,
                l.amount,
                l.note,
                l.cross.as_ref().map(|c| c.link_id),
                mirror_id
            ],
        )?;
    }
    store::delete_signatures_for_entry(&tx, entry_id)?;
    tx.commit()?;
    Ok(())
}

/// Undo a split: the lines and their mirrors go, and the entry is a normal,
/// unclassified one again (open side empty, `incomplete`).
pub fn clear_split(conn: &mut Connection, entry_id: i64) -> Result<()> {
    store::ensure_not_pushed(conn, entry_id)?;
    let f = store::entry_facts(conn, entry_id)?;
    if !f.split {
        return Err(Error::InvalidInput("this entry is not split".into()));
    }
    let (guid_col, name_col) = open_cols(&f);
    let tx = conn.transaction()?;
    drop_lines(&tx, entry_id, "Split removed")?;
    tx.execute(
        &format!("UPDATE ledger_entries SET {guid_col} = NULL, {name_col} = NULL, status = 'incomplete' WHERE id = ?1"),
        [entry_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Inside a statement void: retire the voided entry's split mirrors (the
/// lines stay with the voided entry for the record).
pub(crate) fn retire_mirrors_tx(tx: &Connection, entry_id: i64, reason: &str) -> Result<()> {
    tx.execute(
        "UPDATE ledger_entries SET deleted = 1, deleted_comment = ?2, deleted_at = ?3
         WHERE is_mirror = 1 AND deleted = 0
           AND id IN (SELECT mirror_entry_id FROM entry_splits WHERE entry_id = ?1)",
        params![entry_id, reason, store::now()],
    )?;
    Ok(())
}

/// A stable value for a split (its lines, in order) — the review slot's id,
/// so an accepted split that is changed later is back to review.
pub fn fingerprint(lines: &[SplitLine]) -> String {
    let parts: Vec<String> = lines
        .iter()
        .map(|l| match (&l.link_id, &l.head_guid) {
            (Some(k), Some(h)) => format!("{}={}@{k}>{h}", l.ledger_guid, l.amount),
            _ => format!("{}={}", l.ledger_guid, l.amount),
        })
        .collect();
    format!("split:{}", parts.join(";"))
}

/// "Rent Income ₹10,000.00 · Deposit ₹5,000.00" — the review slot's display.
pub fn summary(lines: &[SplitLine]) -> String {
    lines
        .iter()
        .map(|l| {
            let who = l.head_name.as_deref().map(|h| format!("{h} (cross-posted)")).unwrap_or_else(|| l.ledger_name.clone());
            let sign = if l.amount < 0 { "−" } else { "" };
            let a = l.amount.abs();
            format!("{who} {sign}₹{}.{:02}", a / 100, a % 100)
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
