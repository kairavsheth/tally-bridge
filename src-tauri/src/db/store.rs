//! SQL persistence for statement imports, the ledger-entry grid, soft
//! deletes/overrides, and contra merge/unmerge.
//!
//! Ledgers are referenced by GUID; the bank side of every imported entry is
//! locked. Idempotency is enforced by a partial unique index on `dedupe_key`
//! over active (non-deleted) rows — skipping a duplicate records a
//! soft-deleted entry instead of an active one.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{Error, Result};
use crate::expense::matching::Candidate;
use crate::ingest::contra::KnownAccount;
use crate::mobile::matching::MatchCandidate;
use crate::models::{
    ConfirmExpenseArgs, ConfirmImportArgs, DateGap,
    EntryFilterContext, EntryPage, EntryQuery, ExpenseApplyResult, ExpenseValues, FilterClause,
    ImportSaveResult, LedgerEntryRow, LedgerLite, PushAccountStatus, PushCompanyStatus, PushSummary,
    UncoveredAccount,
};

pub fn find_statement_by_hash(conn: &Connection, file_hash: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM statements WHERE file_hash = ?1", [file_hash], |r| r.get(0))
        .optional()?)
}

/// Void an imported statement — the undo for an import saved against the wrong
/// account (or a wrong file). Every entry of the statement is soft-deleted with
/// the reason; links to other statements are undone first (a merged contra is
/// unmerged so the other side revives as a potential, a fund-transfer link is
/// unlinked, a cross-posting's mirror dropped), and waiting signatures go. The
/// statement row is kept for audit but marked voided, its file hash released
/// (renamed `{hash}~voided~{id}`) so the same file can be re-imported, and it
/// no longer counts toward coverage. Refused when any of its entries — or a
/// linked partner — is already pushed to Tally.
/// Every imported statement (newest period first), skipping the synthetic
/// cross-posting statements. For Bank › Statements.
pub fn list_statements(conn: &Connection) -> Result<Vec<crate::models::StatementSummary>> {
    let mut stmt = conn.prepare(
        "SELECT s.id, s.file_name, s.file_hash, s.company, s.bank_ledger_guid, l.name,
                s.from_date, s.to_date, s.imported_at,
                (SELECT COUNT(*) FROM ledger_entries e WHERE e.statement_id = s.id AND e.deleted = 0),
                (SELECT COUNT(*) FROM ledger_entries e WHERE e.statement_id = s.id AND e.deleted = 0
                    AND e.tally_voucher_id IS NOT NULL),
                (SELECT COUNT(*) FROM ledger_entries e WHERE e.statement_id = s.id AND e.deleted = 1),
                s.overridden, s.voided, s.voided_comment
         FROM statements s LEFT JOIN tally_ledgers l ON l.guid = s.bank_ledger_guid
         WHERE s.file_hash NOT LIKE '__generated__:%'
         ORDER BY COALESCE(s.to_date, s.imported_at) DESC, s.id DESC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(crate::models::StatementSummary {
                id: r.get(0)?,
                file_name: r.get(1)?,
                file_hash: r.get(2)?,
                company: r.get(3)?,
                bank_ledger_guid: r.get(4)?,
                bank_ledger_name: r.get(5)?,
                from_date: r.get(6)?,
                to_date: r.get(7)?,
                imported_at: r.get(8)?,
                entries: r.get(9)?,
                pushed: r.get(10)?,
                deleted: r.get(11)?,
                overridden: r.get::<_, i64>(12)? != 0,
                voided: r.get::<_, i64>(13)? != 0,
                voided_comment: r.get(14)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn void_statement(conn: &mut Connection, statement_id: i64, comment: &str) -> Result<usize> {
    let comment = comment.trim();
    if comment.is_empty() {
        return Err(Error::InvalidInput("a reason is required to void a statement".into()));
    }
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT file_hash, voided FROM statements WHERE id = ?1",
            [statement_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((hash, voided)) = row else {
        return Err(Error::InvalidInput("statement not found".into()));
    };
    if voided != 0 {
        return Err(Error::InvalidInput("this statement is already voided".into()));
    }
    if hash.starts_with("__generated__:") {
        return Err(Error::InvalidInput("generated cross-postings are not a statement".into()));
    }
    // Every entry, including superseded ones (merged into a contra survivor
    // that lives in another statement and carries this account's ledger).
    let ids: Vec<i64> = {
        let mut st = conn.prepare(
            "SELECT id FROM ledger_entries
             WHERE statement_id = ?1 AND (deleted = 0 OR contra_status = 'superseded')
             ORDER BY id",
        )?;
        let ids = st.query_map([statement_id], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        ids
    };
    for &id in &ids {
        ensure_not_pushed(conn, id)?;
    }

    let tx = conn.transaction()?;
    for &id in &ids {
        crate::db::mobile_match::on_entry_removed(&tx, id, "voided")?;
        let (contra, contra_partner, ft, cp, is_mirror): (String, Option<i64>, String, String, bool) = tx.query_row(
            "SELECT contra_status, contra_partner_id, fund_transfer_status, cross_post_status, is_mirror
             FROM ledger_entries WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        match contra.as_str() {
            "merged" => unmerge_contra_tx(&tx, id)?,
            "superseded" => {
                if let Some(survivor) = contra_partner {
                    unmerge_contra_tx(&tx, survivor)?;
                }
            }
            _ => {}
        }
        if ft == "linked" {
            tx.execute(
                "UPDATE ledger_entries SET fund_transfer_status = 'potential', fund_transfer_partner_id = NULL
                 WHERE id = (SELECT fund_transfer_partner_id FROM ledger_entries WHERE id = ?1)",
                [id],
            )?;
        }
        if cp == "posted" && !is_mirror {
            undo_cross_posting_tx(&tx, id)?;
        }
        crate::db::split::retire_mirrors_tx(&tx, id, "Source statement voided")?;
        delete_signatures_for_entry(&tx, id)?;
    }
    let reason = format!("Statement voided: {comment}");
    let n = tx.execute(
        "UPDATE ledger_entries
         SET deleted_comment = CASE WHEN deleted = 1 THEN deleted_comment ELSE ?2 END,
             deleted_at = CASE WHEN deleted = 1 THEN deleted_at ELSE ?3 END,
             deleted = 1,
             contra_status = CASE WHEN contra_status IN ('merged', 'superseded', 'potential')
                                  THEN 'none' ELSE contra_status END,
             contra_partner_id = NULL,
             fund_transfer_status = 'none', fund_transfer_partner_id = NULL
         WHERE statement_id = ?1",
        params![statement_id, reason, now()],
    )?;
    // The other side of a merge we just undid (revived in its own statement)
    // must not keep pointing at an entry that is now voided.
    tx.execute(
        "UPDATE ledger_entries SET contra_partner_id = NULL
         WHERE contra_partner_id IN (SELECT id FROM ledger_entries WHERE statement_id = ?1)",
        [statement_id],
    )?;
    tx.execute(
        "UPDATE statements
         SET voided = 1, voided_comment = ?2, voided_at = ?3, file_hash = file_hash || '~voided~' || id
         WHERE id = ?1",
        params![statement_id, comment, now()],
    )?;
    tx.commit()?;
    Ok(n)
}

/// Active (non-deleted) dedupe keys already stored for an account, mapped to
/// the entry id, so the preview can flag overlaps with earlier imports.
pub fn active_dedupe_keys(conn: &Connection, bank_guid: &str) -> Result<HashMap<String, i64>> {
    let like = format!("{}|%", bank_guid.replace('%', "\\%").replace('_', "\\_"));
    let mut stmt = conn.prepare(
        "SELECT dedupe_key, id FROM ledger_entries
         WHERE deleted = 0 AND dedupe_key LIKE ?1 ESCAPE '\\'",
    )?;
    let rows = stmt.query_map([like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut map = HashMap::new();
    for row in rows {
        let (k, id) = row?;
        map.insert(k, id);
    }
    Ok(map)
}

/// Net of pending (active, not-yet-pushed) entries for an account, in signed
/// paise (deposit positive). Added to the Tally book balance this gives the
/// opening we expect the next statement to declare. Pushed entries are already
/// inside Tally's balance, so they must not be counted again. `before` limits
/// it to entries dated before that day (pairs with a Tally balance as of the
/// day before); `None` = every pending entry (pairs with the current balance).
pub fn net_pending(conn: &Connection, bank_guid: &str, before: Option<chrono::NaiveDate>) -> Result<i64> {
    let before = before.map(|d| d.to_string()).unwrap_or_default();
    let credits: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM ledger_entries
         WHERE deleted = 0 AND tally_voucher_id IS NULL
           AND debit_locked = 1 AND debit_ledger_guid = ?1
           AND (?2 = '' OR entry_date < ?2)",
        params![bank_guid, before],
        |r| r.get(0),
    )?;
    let debits: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM ledger_entries
         WHERE deleted = 0 AND tally_voucher_id IS NULL
           AND credit_locked = 1 AND credit_ledger_guid = ?1
           AND (?2 = '' OR entry_date < ?2)",
        params![bank_guid, before],
        |r| r.get(0),
    )?;
    Ok(credits - debits)
}

/// The opening balance we expect a fresh statement to declare, expressed in
/// the **bank statement's** sign convention (positive = funds available).
///
/// Tally keeps a bank account in the **books'** convention, which is the
/// reverse: a bank asset with money in it carries a *debit* balance, exported
/// as a negative number; a bank-OD liability you owe carries a positive
/// (credit) number. The statement shows the customer's view, where available
/// funds are positive. So the book balance is negated, then adjusted by the
/// net of our pending (not-yet-pushed) entries (already in statement sign).
pub fn expected_opening(book_balance: Option<i64>, net_pending: i64) -> Option<i64> {
    book_balance.map(|book| -book + net_pending)
}

/// Our other bank accounts in this company (for contra matching), each with
/// its digits-only account number.
pub fn known_accounts(
    conn: &Connection,
    company: &str,
    exclude_guid: &str,
) -> Result<Vec<KnownAccount>> {
    let mut stmt = conn.prepare(
        "SELECT guid, bank_account_no FROM tally_ledgers
         WHERE company = ?1 AND is_bank = 1 AND guid <> ?2 AND bank_account_no IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![company, exclude_guid], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (guid, acct) = row?;
        if let Some(account_digits) = crate::ingest::contra::account_digits(&acct) {
            out.push(KnownAccount { ledger_guid: guid, account_digits });
        }
    }
    Ok(out)
}

/// The company's Cash-in-Hand ledgers (guid + name), the candidate counterparts
/// for a cash withdrawal/deposit. Usually one; several are possible.
pub fn cash_ledgers_for_company(conn: &Connection, company: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT guid, name FROM tally_ledgers WHERE company = ?1 AND is_cash = 1 ORDER BY name",
    )?;
    let rows = stmt.query_map([company], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The company's first Cash-in-Hand ledger, if any — used by the import preview
/// to decide whether a cash withdrawal/deposit can be flagged at all.
pub fn cash_ledger_for_company(conn: &Connection, company: &str) -> Result<Option<(String, String)>> {
    Ok(cash_ledgers_for_company(conn, company)?.into_iter().next())
}

/// Our bank accounts in *other* companies (for fund-transfer matching), each
/// with its display name, company, and digits-only account number. The current
/// company is excluded — those accounts are contra candidates, handled
/// separately.
pub fn known_external_accounts(
    conn: &Connection,
    company: &str,
) -> Result<Vec<crate::ingest::fund_transfer::ExternalAccount>> {
    let mut stmt = conn.prepare(
        "SELECT guid, name, company, bank_account_no FROM tally_ledgers
         WHERE company <> ?1 AND is_bank = 1 AND bank_account_no IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![company], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (guid, name, comp, acct) = row?;
        if let Some(account_digits) = crate::ingest::contra::account_digits(&acct) {
            out.push(crate::ingest::fund_transfer::ExternalAccount {
                ledger_guid: guid,
                ledger_name: name,
                company: comp,
                account_digits,
            });
        }
    }
    Ok(out)
}

/// Find an existing active entry in another account that is the opposite side
/// of a transfer: same date, same amount, opposite direction. `signed_amount`
/// is the current transaction's signed paise (deposit positive). Returns the
/// partner entry id and the other account's ledger name.
pub fn find_contra_partner(
    conn: &Connection,
    other_bank_guid: &str,
    date: chrono::NaiveDate,
    signed_amount: i64,
) -> Result<Option<(i64, String)>> {
    let amount = signed_amount.abs();
    // A deposit here pairs with a withdrawal there (bank on the credit side),
    // and vice versa.
    let sql = if signed_amount >= 0 {
        "SELECT id, credit_ledger_name FROM ledger_entries
         WHERE deleted = 0 AND credit_locked = 1 AND credit_ledger_guid = ?1
           AND entry_date = ?2 AND amount = ?3
           AND contra_status NOT IN ('merged', 'superseded')
           AND tally_voucher_id IS NULL
         ORDER BY id LIMIT 1"
    } else {
        "SELECT id, debit_ledger_name FROM ledger_entries
         WHERE deleted = 0 AND debit_locked = 1 AND debit_ledger_guid = ?1
           AND entry_date = ?2 AND amount = ?3
           AND contra_status NOT IN ('merged', 'superseded')
           AND tally_voucher_id IS NULL
         ORDER BY id LIMIT 1"
    };
    let found = conn
        .query_row(sql, params![other_bank_guid, date.to_string(), amount], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    Ok(found.map(|(id, name)| (id, name.unwrap_or_default())))
}

/// Every linkable opposite entry in `other_bank_guid` (same date + amount, the
/// counterpart's bank on the opposite locked side). Unlike [`find_contra_partner`]
/// this returns all candidates so the caller can disambiguate look-alikes.
fn contra_partner_candidates(
    conn: &Connection,
    other_bank_guid: &str,
    date: &str,
    amount_abs: i64,
    this_is_deposit: bool,
) -> Result<Vec<i64>> {
    let sql = if this_is_deposit {
        "SELECT id FROM ledger_entries
         WHERE deleted = 0 AND credit_locked = 1 AND credit_ledger_guid = ?1
           AND entry_date = ?2 AND amount = ?3
           AND contra_status NOT IN ('merged', 'superseded')
           AND fund_transfer_status <> 'linked' AND cross_post_status = 'none'
           AND tally_voucher_id IS NULL
         ORDER BY id"
    } else {
        "SELECT id FROM ledger_entries
         WHERE deleted = 0 AND debit_locked = 1 AND debit_ledger_guid = ?1
           AND entry_date = ?2 AND amount = ?3
           AND contra_status NOT IN ('merged', 'superseded')
           AND fund_transfer_status <> 'linked' AND cross_post_status = 'none'
           AND tally_voucher_id IS NULL
         ORDER BY id"
    };
    let mut stmt = conn.prepare(sql)?;
    let ids = stmt
        .query_map(params![other_bank_guid, date, amount_abs], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// Whether `entry_id` left a waiting signature naming `account_guid` as its
/// counterpart — corroborating a link between the two.
fn entry_signature_names(conn: &Connection, entry_id: i64, account_guid: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM transfer_signatures WHERE entry_id = ?1 AND counterpart_guid = ?2",
        params![entry_id, account_guid],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Resolve the opposite entry for a **narration-detected** transfer/contra.
/// Narration identifies the counterpart *account*; among the candidates there a
/// signature that names *this* account verifies the specific entry — so several
/// same-date/amount transfers don't cross-link. Falls back to the preview-found
/// partner, then a lone candidate; returns `None` (leave it potential) when
/// genuinely ambiguous (several uncorroborated candidates).
fn resolve_narration_opposite(
    conn: &Connection,
    own_guid: &str,
    counterpart_guid: &str,
    date: &str,
    amount_abs: i64,
    this_is_deposit: bool,
    preview_partner: Option<i64>,
) -> Result<Option<i64>> {
    let candidates =
        contra_partner_candidates(conn, counterpart_guid, date, amount_abs, this_is_deposit)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    // A candidate whose own signature names this account is the verified match.
    for &c in &candidates {
        if entry_signature_names(conn, c, own_guid)? {
            return Ok(Some(c));
        }
    }
    // Otherwise trust the preview partner if it is a candidate, then a lone
    // candidate; refuse to guess between several uncorroborated look-alikes.
    if let Some(p) = preview_partner {
        if candidates.contains(&p) {
            return Ok(Some(p));
        }
    }
    if candidates.len() == 1 {
        return Ok(Some(candidates[0]));
    }
    Ok(None)
}

fn ledger_account_digits(conn: &Connection, guid: &str) -> Result<Option<String>> {
    let acct: Option<String> = conn
        .query_row(
            "SELECT bank_account_no FROM tally_ledgers WHERE guid = ?1",
            [guid],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(acct.as_deref().and_then(crate::ingest::contra::account_digits))
}

// --- Transfer (contra / fund transfer) signatures & references --------------

/// Opposite of a statement direction ("cr" deposit <-> "dr" withdrawal).
fn invert_direction(d: &str) -> &'static str {
    if d == "cr" { "dr" } else { "cr" }
}

/// A human reference to a stored entry, built from its own fields (account,
/// amount, direction, date) so it is independent of the statement it came from.
pub fn entry_ref(conn: &Connection, entry_id: i64) -> Result<Option<crate::models::EntryRef>> {
    let row = conn
        .query_row(
            "SELECT e.entry_date, e.amount, e.debit_locked,
                    CASE WHEN e.debit_locked = 1 THEN e.debit_ledger_guid ELSE e.credit_ledger_guid END,
                    CASE WHEN e.debit_locked = 1 THEN e.debit_ledger_name ELSE e.credit_ledger_name END,
                    s.company
             FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
             WHERE e.id = ?1",
            [entry_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((date_s, amount, debit_locked, bank_guid, bank_name, company)) = row else {
        return Ok(None);
    };
    let entry_date = chrono::NaiveDate::parse_from_str(&date_s, "%Y-%m-%d")
        .map_err(|e| Error::InvalidInput(format!("bad stored date: {e}")))?;
    let account_tail = match &bank_guid {
        Some(g) => ledger_account_digits(conn, g)?
            .map(|d| d[d.len().saturating_sub(4)..].to_string()),
        None => None,
    };
    Ok(Some(crate::models::EntryRef {
        id: entry_id,
        ledger_name: bank_name.unwrap_or_default(),
        account_tail,
        company,
        entry_date,
        amount,
        // Bank on the debit side = a deposit (Cr); on the credit side = a Dr.
        direction: if debit_locked { "cr".into() } else { "dr".into() },
    }))
}

struct SignatureMatch {
    entry_id: i64,
    kind: String,
    /// The originating (waiting) entry's own account and company — the
    /// counterpart, from the importing side's point of view.
    own_guid: String,
    company: String,
}

/// Record a potential transfer whose opposite side is not yet imported. Keyed
/// by the *counterpart* account it names; a later import finds it by its own
/// account and the inverted direction.
#[allow(clippy::too_many_arguments)]
fn insert_signature(
    conn: &Connection,
    entry_id: i64,
    company: &str,
    own_guid: &str,
    counterpart_guid: &str,
    counterpart_company: &str,
    date: &str,
    amount_abs: i64,
    direction: &str,
    kind: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO transfer_signatures
            (entry_id, company, own_guid, counterpart_guid, counterpart_company,
             entry_date, amount, direction, kind, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            entry_id, company, own_guid, counterpart_guid, counterpart_company,
            date, amount_abs, direction, kind, now()
        ],
    )?;
    Ok(())
}

/// Find a waiting signature for an importing transaction: a potential transfer
/// that named *this* account, on the same date and amount, opposite direction.
/// Only an active, not-yet-merged partner qualifies.
fn find_signature_match(
    conn: &Connection,
    own_guid: &str,
    date: &str,
    amount_abs: i64,
    own_direction: &str,
) -> Result<Option<SignatureMatch>> {
    let want = invert_direction(own_direction);
    Ok(conn
        .query_row(
            "SELECT sig.entry_id, sig.kind, sig.own_guid, sig.company
             FROM transfer_signatures sig
             JOIN ledger_entries e ON e.id = sig.entry_id
             WHERE sig.counterpart_guid = ?1 AND sig.entry_date = ?2
               AND sig.amount = ?3 AND sig.direction = ?4
               AND e.deleted = 0
               AND e.contra_status NOT IN ('merged', 'superseded')
               AND e.fund_transfer_status <> 'linked'
             ORDER BY sig.id LIMIT 1",
            params![own_guid, date, amount_abs, want],
            |r| {
                Ok(SignatureMatch {
                    entry_id: r.get(0)?,
                    kind: r.get(1)?,
                    own_guid: r.get(2)?,
                    company: r.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Apply a confirmed transfer link inside a transaction: contras collapse to
/// one record, fund transfers stay as two cross-referenced entries.
fn apply_transfer_link(
    conn: &Connection,
    kind: &str,
    survivor_id: i64,
    partner_id: i64,
    file_name: &str,
) -> Result<()> {
    if kind == "fundTransfer" {
        link_fund_transfer_tx(conn, survivor_id, partner_id)
    } else {
        merge_contra_tx(
            conn,
            survivor_id,
            partner_id,
            &format!("auto-merged contra on import of {file_name}"),
        )
    }
}

/// Record (or refresh) the transfer detection in an entry's metadata. Used for
/// the side that had no narration signal but was linked via a signature.
fn write_transfer_detection(
    conn: &Connection,
    entry_id: i64,
    kind: &str,
    counterpart_guid: &str,
    counterpart_company: &str,
) -> Result<()> {
    let counterpart_ledger = ledger_name_of(conn, counterpart_guid)?;
    let meta: String =
        conn.query_row("SELECT metadata FROM ledger_entries WHERE id = ?1", [entry_id], |r| r.get(0))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&meta).unwrap_or_else(|_| serde_json::json!({}));
    v["transferDetection"] = serde_json::json!({
        "kind": kind,
        "counterpartGuid": counterpart_guid,
        "counterpartLedger": counterpart_ledger,
        "counterpartCompany": counterpart_company,
        "clearedByUser": false,
    });
    conn.execute(
        "UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1",
        params![entry_id, v.to_string()],
    )?;
    Ok(())
}

fn ledger_name_of(conn: &Connection, guid: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT name FROM tally_ledgers WHERE guid = ?1", [guid], |r| r.get(0))
        .optional()?)
}

pub(crate) fn delete_signatures_for_entry(conn: &Connection, entry_id: i64) -> Result<()> {
    conn.execute("DELETE FROM transfer_signatures WHERE entry_id = ?1", [entry_id])?;
    Ok(())
}

/// A waiting signature surfaced for the preview: the originating account (the
/// counterpart, from the importing side's view) and its entry as a reference.
pub struct SignaturePartner {
    pub kind: String,
    pub counterpart_guid: String,
    pub counterpart_ledger: String,
    pub counterpart_company: String,
    pub partner: crate::models::EntryRef,
}

/// Preview-time counterpart of [`find_signature_match`]: if a signature named
/// *this* account (opposite direction, same date+amount), return the
/// originating entry so the preview can show the transfer that the asymmetric
/// side (which does not name the other) would otherwise miss.
pub fn find_signature_partner(
    conn: &Connection,
    own_guid: &str,
    date: &str,
    amount_abs: i64,
    own_direction: &str,
) -> Result<Option<SignaturePartner>> {
    let Some(m) = find_signature_match(conn, own_guid, date, amount_abs, own_direction)? else {
        return Ok(None);
    };
    let Some(partner) = entry_ref(conn, m.entry_id)? else {
        return Ok(None);
    };
    let counterpart_ledger = ledger_name_of(conn, &m.own_guid)?.unwrap_or_default();
    Ok(Some(SignaturePartner {
        kind: m.kind,
        counterpart_guid: m.own_guid,
        counterpart_ledger,
        counterpart_company: m.company,
        partner,
    }))
}

/// Whether an entry can still be matched as a transfer counterpart (active and
/// not already merged/linked).
fn entry_is_linkable(conn: &Connection, entry_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM ledger_entries
             WHERE id = ?1 AND deleted = 0 AND tally_voucher_id IS NULL
               AND contra_status NOT IN ('merged', 'superseded')
               AND fund_transfer_status <> 'linked'",
            [entry_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Refuse to change an entry that is already a voucher in Tally — or whose
/// transfer / cross-posting partner is (the two share a narration and a linked
/// pair, so editing one edits the other). The app's copy must never drift from
/// what was pushed; the UI hides these actions, this is the backend's own check.
pub(crate) fn ensure_not_pushed(conn: &Connection, entry_id: i64) -> Result<()> {
    let pushed: Option<i64> = conn
        .query_row(
            "SELECT id FROM ledger_entries
             WHERE tally_voucher_id IS NOT NULL
               AND id IN (SELECT ?1
                          UNION SELECT contra_partner_id FROM ledger_entries WHERE id = ?1
                          UNION SELECT fund_transfer_partner_id FROM ledger_entries WHERE id = ?1
                          UNION SELECT cross_post_partner_id FROM ledger_entries WHERE id = ?1
                          UNION SELECT mirror_entry_id FROM entry_splits WHERE entry_id = ?1)
             LIMIT 1",
            [entry_id],
            |r| r.get(0),
        )
        .optional()?;
    match pushed {
        None => Ok(()),
        Some(id) if id == entry_id => Err(Error::InvalidInput(
            "this entry is already pushed to Tally and can no longer be changed".into(),
        )),
        Some(_) => Err(Error::InvalidInput(
            "the linked entry is already pushed to Tally, so this one can no longer be changed".into(),
        )),
    }
}

/// Whether the entry (or its transfer partner) is already a voucher in Tally.
pub(crate) fn entry_push_locked(conn: &Connection, entry_id: i64) -> Result<bool> {
    match ensure_not_pushed(conn, entry_id) {
        Ok(()) => Ok(false),
        Err(Error::InvalidInput(_)) => Ok(true),
        Err(e) => Err(e),
    }
}

/// The entry's `metadata` JSON (an empty object when missing or unparsable).
pub(crate) fn entry_metadata(conn: &Connection, entry_id: i64) -> Result<serde_json::Value> {
    let s: String = conn.query_row("SELECT metadata FROM ledger_entries WHERE id = ?1", [entry_id], |r| r.get(0))?;
    Ok(serde_json::from_str(&s).unwrap_or_else(|_| serde_json::json!({})))
}

/// Replace an entry's `metadata`, refusing a pushed entry like every mutator.
pub(crate) fn write_entry_metadata(conn: &Connection, entry_id: i64, metadata: &serde_json::Value) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    conn.execute("UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1", params![entry_id, metadata.to_string()])?;
    Ok(())
}

/// Cross-reference two fund-transfer entries (they live in different companies
/// and cannot collapse into one voucher, so both remain).
fn link_fund_transfer_tx(conn: &Connection, a_id: i64, b_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE ledger_entries
         SET fund_transfer_status = 'linked', fund_transfer_partner_id = ?2 WHERE id = ?1",
        params![a_id, b_id],
    )?;
    conn.execute(
        "UPDATE ledger_entries
         SET fund_transfer_status = 'linked', fund_transfer_partner_id = ?2 WHERE id = ?1",
        params![b_id, a_id],
    )?;
    Ok(())
}

/// Confirm a fund transfer between two entries (manual counterpart of the
/// import-time auto-link): cross-reference both and consume their signatures.
pub fn link_fund_transfer(conn: &mut Connection, a_id: i64, b_id: i64) -> Result<()> {
    ensure_not_pushed(conn, a_id)?;
    ensure_not_pushed(conn, b_id)?;
    if a_id == b_id {
        return Err(Error::InvalidInput("cannot link an entry with itself".into()));
    }
    let tx = conn.transaction()?;
    link_fund_transfer_tx(&tx, a_id, b_id)?;
    delete_signatures_for_entry(&tx, a_id)?;
    delete_signatures_for_entry(&tx, b_id)?;
    tx.commit()?;
    Ok(())
}

/// Reverse a fund-transfer link (the "unmerge" of a fund transfer): both
/// entries fall back to potential, cross-references cleared.
pub fn unlink_fund_transfer(conn: &Connection, entry_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    let partner: Option<i64> = conn
        .query_row(
            "SELECT fund_transfer_partner_id FROM ledger_entries
             WHERE id = ?1 AND fund_transfer_status = 'linked'",
            [entry_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(partner_id) = partner else {
        return Err(Error::InvalidInput("entry is not a linked fund transfer".into()));
    };
    conn.execute(
        "UPDATE ledger_entries
         SET fund_transfer_status = 'potential', fund_transfer_partner_id = NULL
         WHERE id IN (?1, ?2)",
        params![entry_id, partner_id],
    )?;
    Ok(())
}

/// Clear a contra/fund-transfer tag: the entry becomes a normal transaction
/// (merged contras are split, links undone first), but the original detection
/// stays in metadata and any waiting signature is dropped.
pub fn clear_transfer_tag(conn: &mut Connection, entry_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    // A split entry returns to a normal, unclassified one (lines and the
    // mirrors of cross-posted lines dropped).
    if entry_facts(conn, entry_id)?.split {
        return crate::db::split::clear_split(conn, entry_id);
    }
    let (contra_status, ft_status, cp_status): (String, String, String) = conn.query_row(
        "SELECT contra_status, fund_transfer_status, cross_post_status
         FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // Cross-posting reverts the source to a normal incomplete entry and drops
    // the generated mirror entirely (no detection metadata to preserve).
    if cp_status == "posted" {
        return undo_cross_posting(conn, entry_id);
    }
    if contra_status == "cash" {
        // A confirmed cash contra has no partner and an unlocked cash side —
        // just clear it (the bank side stays locked); it becomes incomplete.
        set_open_side(conn, entry_id, None)?;
    } else if contra_status == "merged" {
        unmerge_contra(conn, entry_id)?;
    }
    if ft_status == "linked" {
        // A manually converted transfer set both open sides from the linked
        // pair; reopen them so the entry truly returns to a normal incomplete.
        let partner: Option<i64> = conn
            .query_row(
                "SELECT fund_transfer_partner_id FROM ledger_entries WHERE id = ?1",
                [entry_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        set_open_side(conn, entry_id, None)?;
        if let Some(pid) = partner {
            set_open_side(conn, pid, None)?;
        }
        unlink_fund_transfer(conn, entry_id)?;
    }
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE ledger_entries SET contra_status = 'none', contra_partner_id = NULL,
             fund_transfer_status = 'none', fund_transfer_partner_id = NULL
         WHERE id = ?1",
        [entry_id],
    )?;
    delete_signatures_for_entry(&tx, entry_id)?;
    // Mark the detection cleared in metadata (keep the rest of the record).
    let meta: String = tx.query_row(
        "SELECT metadata FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| r.get(0),
    )?;
    if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&meta) {
        if let Some(det) = v.get_mut("transferDetection") {
            if det.is_object() {
                det["clearedByUser"] = serde_json::Value::Bool(true);
                tx.execute(
                    "UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1",
                    params![entry_id, v.to_string()],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Persist a confirmed import. Each kept transaction becomes one ledger entry
/// with the bank ledger locked on the correct side and the open side left
/// for classification; a contra/fund transfer whose opposite side is already present
/// is auto-merged/linked, otherwise it leaves a signature for a later import;
/// skipped duplicates are written as soft-deleted entries with the user's
/// comment.
pub fn save_import(
    conn: &mut Connection,
    args: &ConfirmImportArgs,
    // Per-row flag: a kept row whose running balance does not tally. Aligned
    // with `args.rows`. Such rows are recorded as overridden with the comment.
    flagged: &[bool],
) -> Result<ImportSaveResult> {
    if args.rows.is_empty() {
        return Err(Error::InvalidInput("nothing to save".into()));
    }
    if find_statement_by_hash(conn, &args.file_hash)?.is_some() {
        return Err(Error::InvalidInput(
            "this file was already imported (matching file hash)".into(),
        ));
    }

    let kept: Vec<_> = args.rows.iter().filter(|r| !r.skip).collect();
    // Coverage = the declared statement period, widened to the kept rows (a
    // period for 1–30 Apr whose first transaction is on the 3rd still covers
    // the 1st); without a period, just the kept rows' dates.
    let from_date = kept.iter().map(|r| r.txn_date).chain(args.period_from).min();
    let to_date = kept.iter().map(|r| r.txn_date).chain(args.period_to).max();

    let tx = conn.transaction()?;
    let b = &args.balances;
    tx.execute(
        "INSERT INTO statements
             (file_name, file_hash, company, bank_ledger_guid, entity, entity_verified,
              from_date, to_date, opening_balance, closing_balance, total_debits,
              total_credits, debit_count, credit_count, overridden, override_comment,
              raw_headers)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            args.file_name,
            args.file_hash,
            args.company,
            args.bank_ledger_guid,
            args.entity,
            args.entity_verified as i64,
            from_date.map(|d| d.to_string()),
            to_date.map(|d| d.to_string()),
            b.opening,
            b.closing,
            b.total_debits,
            b.total_credits,
            b.debit_count,
            b.credit_count,
            args.override_balance as i64,
            args.override_comment,
            serde_json::to_string(&args.headers).unwrap_or_else(|_| "[]".into()),
        ],
    )?;
    let statement_id = tx.last_insert_rowid();

    let mut saved = 0usize;
    let mut skipped = 0usize;
    let mut contra_flagged = 0usize;
    let mut fund_transfer_flagged = 0usize;
    let mut merged = 0usize;

    for (idx, row) in args.rows.iter().enumerate() {
        // A kept row whose running balance doesn't tally is imported as an
        // overridden entry carrying the user's comment.
        let balance_overridden = !row.skip && flagged.get(idx).copied().unwrap_or(false);
        let is_deposit = row.amount >= 0;
        let direction = if is_deposit { "cr" } else { "dr" };
        // Bank side is locked; deposit -> bank on debit, withdrawal -> credit.
        let (debit_guid, debit_name, debit_locked, credit_guid, credit_name, credit_locked) =
            if is_deposit {
                (Some(args.bank_ledger_guid.clone()), Some(args.bank_ledger_name.clone()), 1, None, None, 0)
            } else {
                (None, None, 0, Some(args.bank_ledger_guid.clone()), Some(args.bank_ledger_name.clone()), 1)
            };

        let both_sides = debit_name.is_some() && credit_name.is_some();
        let status = if both_sides { "valid" } else { "incomplete" };

        // A skipped duplicate is recorded as a soft delete; overriding a
        // duplicate keeps it active but with a distinct key so the unique
        // index is preserved.
        let mut dedupe_key = row.dedupe_key.clone();
        let (deleted, deleted_at) = if row.skip { (1i64, Some(now())) } else { (0, None) };
        if !row.skip && row.override_duplicate {
            dedupe_key = format!("{dedupe_key}|OVR|{statement_id}");
        }
        // Overridden = imported despite a duplicate flag or a running-balance
        // mismatch; both carry the user's comment.
        let overridden = row.override_duplicate || balance_overridden;
        let override_comment = if overridden { row.comment.clone() } else { None };

        // Persist the contra/fund-transfer detection in metadata so it survives
        // even if the user later clears the tag.
        let transfer_detection = row.transfer.as_ref().map(|t| {
            serde_json::json!({
                "kind": t.kind,
                "counterpartGuid": t.counterpart_guid,
                "counterpartLedger": t.counterpart_ledger,
                "counterpartCompany": t.counterpart_company,
                "clearedByUser": t.cleared,
            })
        });
        let metadata = serde_json::json!({
            "raw": row.raw,
            "reference": row.reference,
            "transferDetection": transfer_detection,
            // The editable narration defaults to blank; keep the parser's
            // particulars here as the preserved, read-only original.
            "statementNarration": row.particulars,
            // Who used the card (card statements' primary / add-on holder):
            // matched by the expense import, an input of the classifier.
            "cardHolder": row.card_holder,
            "cardHolderCard": row.card_holder_card,
        });

        tx.execute(
            "INSERT INTO ledger_entries
                 (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
                  debit_ledger_name, credit_ledger_name, debit_locked, credit_locked,
                  amount, narration, running_balance, status, txn_ref, occurrence_index,
                  dedupe_key, deleted, deleted_comment, deleted_at, overridden,
                  override_comment, contra_status, contra_partner_id, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     ?15, ?16, ?17, ?18, ?19, ?20, 'none', NULL, ?21)",
            params![
                statement_id,
                row.txn_date.to_string(),
                debit_guid,
                credit_guid,
                debit_name,
                credit_name,
                debit_locked,
                credit_locked,
                row.amount.abs(),
                // Editable narration starts blank; the original particulars are
                // preserved in metadata.statementNarration (above).
                "",
                row.running_balance,
                status,
                row.reference,
                row.occurrence_index,
                dedupe_key,
                deleted,
                if row.skip { row.comment.clone() } else { None },
                deleted_at,
                overridden as i64,
                override_comment,
                metadata.to_string(),
            ],
        )?;
        let entry_id = tx.last_insert_rowid();

        if row.skip {
            skipped += 1;
            continue;
        }
        saved += 1;

        let date_s = row.txn_date.to_string();
        let amount_abs = row.amount.abs();

        // 1. Narration entity detection is PRIMARY: this row named a counterpart
        //    account. Link to the opposite entry in *that* account, verifying the
        //    specific entry by signature so same-date/amount look-alikes don't
        //    cross-link. If none is present yet, leave a signature and mark it
        //    potential.
        if let Some(t) = row.transfer.as_ref() {
            if t.cleared {
                continue;
            }
            // Cash contra: a bank↔cash movement has no opposite statement to
            // merge with, so it is just tagged potential and confirmed later in
            // the Day Book (the cash ledger lives in metadata.transferDetection).
            if t.kind == "cashContra" {
                tx.execute(
                    "UPDATE ledger_entries SET contra_status = 'potential' WHERE id = ?1",
                    [entry_id],
                )?;
                contra_flagged += 1;
                continue;
            }
            let opposite = resolve_narration_opposite(
                &tx,
                &args.bank_ledger_guid,
                &t.counterpart_guid,
                &date_s,
                amount_abs,
                row.amount >= 0,
                t.partner_id,
            )?;
            if let Some(pid) = opposite {
                apply_transfer_link(&tx, &t.kind, entry_id, pid, &args.file_name)?;
                delete_signatures_for_entry(&tx, pid)?;
                merged += 1;
            } else {
                insert_signature(
                    &tx,
                    entry_id,
                    &args.company,
                    &args.bank_ledger_guid,
                    &t.counterpart_guid,
                    &t.counterpart_company,
                    &date_s,
                    amount_abs,
                    direction,
                    &t.kind,
                )?;
                if t.kind == "fundTransfer" {
                    tx.execute(
                        "UPDATE ledger_entries SET fund_transfer_status = 'potential' WHERE id = ?1",
                        [entry_id],
                    )?;
                    fund_transfer_flagged += 1;
                } else {
                    tx.execute(
                        "UPDATE ledger_entries SET contra_status = 'potential' WHERE id = ?1",
                        [entry_id],
                    )?;
                    contra_flagged += 1;
                }
            }
            continue;
        }

        // 2. No narration entity → signature lookup is the FALLBACK: the
        //    asymmetric side that did not name the other finds the partner an
        //    earlier import left (keyed by this account, opposite direction).
        if let Some(m) =
            find_signature_match(&tx, &args.bank_ledger_guid, &date_s, amount_abs, direction)?
        {
            if entry_is_linkable(&tx, m.entry_id)? {
                apply_transfer_link(&tx, &m.kind, entry_id, m.entry_id, &args.file_name)?;
                delete_signatures_for_entry(&tx, m.entry_id)?;
                write_transfer_detection(&tx, entry_id, &m.kind, &m.own_guid, &m.company)?;
                merged += 1;
            }
        }
    }
    tx.commit()?;

    Ok(ImportSaveResult {
        statement_id,
        saved,
        skipped,
        contra_flagged,
        fund_transfer_flagged,
        merged,
    })
}

/// Columns shared by the entry readers before partner references are resolved.
/// The table must be aliased `e` (the trailing correlated subquery needs it).
const ENTRY_COLUMNS: &str =
    "e.id, e.statement_id, e.entry_date, e.debit_ledger_guid, e.credit_ledger_guid,
     e.debit_ledger_name, e.credit_ledger_name, e.debit_locked, e.credit_locked,
     e.amount, e.narration, e.running_balance, e.status, e.deleted, e.deleted_comment,
     e.overridden, e.override_comment, e.contra_status, e.contra_partner_id,
     e.fund_transfer_status, e.fund_transfer_partner_id, e.metadata,
     (SELECT company FROM statements WHERE id = e.statement_id) AS company,
     e.cross_post_status, e.cross_post_partner_id, e.is_mirror, e.tally_voucher_id,
     (SELECT overridden FROM statements WHERE id = e.statement_id) AS statement_overridden,
     (SELECT COUNT(*) FROM entry_splits WHERE entry_id = e.id) AS split_count";

/// Raw entry columns plus the two partner ids and metadata, to be hydrated
/// (partner references and transfer detection) with a second pass.
struct RawEntry {
    base: LedgerEntryRow,
    contra_partner_id: Option<i64>,
    fund_transfer_partner_id: Option<i64>,
    cross_post_partner_id: Option<i64>,
    metadata: String,
}

/// Derive the effective transaction kind from the status columns. Priority:
/// crossPosting → contra → fundTransfer → normal.
fn effective_entry_type(contra: &str, fund_transfer: &str, cross_post: &str) -> String {
    if cross_post != "none" {
        "crossPosting".into()
    } else if contra != "none" {
        "contra".into()
    } else if fund_transfer != "none" {
        "fundTransfer".into()
    } else {
        "normal".into()
    }
}

fn read_raw_entry(r: &rusqlite::Row) -> rusqlite::Result<RawEntry> {
    let metadata: String = r.get(21)?;
    let contra_status: String = r.get(17)?;
    let fund_transfer_status: String = r.get(19)?;
    let cross_post_status: String = r.get(23)?;
    let split_count: i64 = r.get(28)?;
    let entry_type = if split_count > 0 {
        "split".into()
    } else {
        effective_entry_type(&contra_status, &fund_transfer_status, &cross_post_status)
    };
    Ok(RawEntry {
        base: LedgerEntryRow {
            id: r.get(0)?,
            statement_id: r.get(1)?,
            entry_date: r.get(2)?,
            debit_ledger_guid: r.get(3)?,
            credit_ledger_guid: r.get(4)?,
            debit_ledger_name: r.get(5)?,
            credit_ledger_name: r.get(6)?,
            debit_locked: r.get::<_, i64>(7)? != 0,
            credit_locked: r.get::<_, i64>(8)? != 0,
            amount: r.get(9)?,
            narration: r.get(10)?,
            running_balance: r.get(11)?,
            status: r.get(12)?,
            deleted: r.get::<_, i64>(13)? != 0,
            deleted_comment: r.get(14)?,
            overridden: r.get::<_, i64>(15)? != 0,
            override_comment: r.get(16)?,
            contra_status,
            contra_partner: None,
            fund_transfer_status,
            fund_transfer_partner: None,
            cross_post_status,
            cross_post_partner: None,
            is_mirror: r.get::<_, i64>(25)? != 0,
            tally_voucher_id: r.get(26)?,
            entry_type,
            transfer_detection: None,
            expense: expense_from_metadata(&metadata),
            counterparty: statement_narration_from_metadata(&metadata)
                .and_then(|n| crate::daybook::narration::parse(&n).counterparty),
            statement_narration: statement_narration_from_metadata(&metadata),
            company: r.get(22)?,
            statement_overridden: r.get::<_, i64>(27)? != 0,
            card_holder: card_holder_from_metadata(&metadata),
            split_count,
        },
        contra_partner_id: r.get(18)?,
        fund_transfer_partner_id: r.get(20)?,
        cross_post_partner_id: r.get(24)?,
        metadata,
    })
}

/// Resolve a raw entry's partner references (as human [`EntryRef`]s) and its
/// persisted transfer detection.
fn hydrate_entry(conn: &Connection, raw: RawEntry) -> Result<LedgerEntryRow> {
    let mut row = raw.base;
    if let Some(id) = raw.contra_partner_id {
        row.contra_partner = entry_ref(conn, id)?;
    }
    if let Some(id) = raw.fund_transfer_partner_id {
        row.fund_transfer_partner = entry_ref(conn, id)?;
    }
    if let Some(id) = raw.cross_post_partner_id {
        row.cross_post_partner = entry_ref(conn, id)?;
    }
    row.transfer_detection = transfer_detection_from_metadata(&raw.metadata);
    Ok(row)
}

/// Fetch a single entry by id (used to drill into a referenced transaction).
pub fn get_entry(conn: &Connection, entry_id: i64) -> Result<Option<LedgerEntryRow>> {
    let sql = format!("SELECT {ENTRY_COLUMNS} FROM ledger_entries e WHERE e.id = ?1");
    let raw = conn.query_row(&sql, [entry_id], read_raw_entry).optional()?;
    raw.map(|raw| hydrate_entry(conn, raw)).transpose()
}

/// Parse a JSON array of `{key, value}` objects into [`MetaField`]s.
fn meta_fields_from_json(v: Option<&serde_json::Value>) -> Vec<crate::models::MetaField> {
    v.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|o| {
                    Some(crate::models::MetaField {
                        key: o.get("key")?.as_str()?.to_string(),
                        value: o.get("value").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The full original statement / expense detail behind one entry, for the
/// expanded row. Heavy fields (raw columns) are fetched here on demand rather
/// than on every grid row, to keep the page payload lean.
pub fn entry_detail(conn: &Connection, entry_id: i64) -> Result<Option<crate::models::EntryDetail>> {
    let row = conn
        .query_row(
            "SELECT e.metadata, e.running_balance, e.txn_ref, e.occurrence_index,
                    e.dedupe_key, e.override_comment, e.deleted_comment, s.raw_headers,
                    s.overridden, s.override_comment, e.is_mirror, s.file_name, s.from_date, s.to_date
             FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
             WHERE e.id = ?1",
            [entry_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)? != 0,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, i64>(10)? != 0,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                ))
            },
        )
        .optional()?;
    let Some((
        meta_s,
        running_balance,
        txn_ref,
        occ,
        dedupe,
        override_c,
        deleted_c,
        headers_s,
        statement_overridden,
        statement_override_c,
        is_mirror,
        file_name,
        from_date,
        to_date,
    )) = row
    else {
        return Ok(None);
    };
    // The statement the entry came from (a generated mirror has none).
    let statement = (!is_mirror).then(|| crate::models::EntryStatementInfo {
        file_name: file_name.unwrap_or_default(),
        from_date,
        to_date,
    });

    let meta: serde_json::Value = serde_json::from_str(&meta_s).unwrap_or_else(|_| serde_json::json!({}));
    let headers: Vec<String> = headers_s
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default();

    // Zip the preserved raw values with the statement headers (label by position
    // when a header is missing).
    let raw_vals: Vec<String> = meta
        .get("raw")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default();
    let statement_columns = raw_vals
        .iter()
        .enumerate()
        .map(|(i, value)| crate::models::MetaField {
            key: headers.get(i).cloned().unwrap_or_else(|| format!("Column {}", i + 1)),
            value: value.clone(),
        })
        .collect();

    let expense_columns = meta_fields_from_json(meta.get("expense").and_then(|e| e.get("columns")));

    Ok(Some(crate::models::EntryDetail {
        id: entry_id,
        statement_narration: statement_narration_from_metadata(&meta_s),
        statement_columns,
        expense_columns,
        running_balance,
        reference: meta.get("reference").and_then(|v| v.as_str()).map(String::from),
        txn_ref,
        occurrence_index: occ,
        dedupe_key: dedupe,
        override_comment: override_c,
        deleted_comment: deleted_c,
        statement_overridden,
        statement_override_comment: statement_override_c,
        mobile: mobile_detail(conn, &meta)?,
        account: entry_ref(conn, entry_id)?,
        statement,
        card_fee_of: match crate::db::card_fees::fee_of(conn, entry_id)? {
            Some(f) => Some(f),
            None => crate::db::card_refunds::refund_of(conn, entry_id)?,
        },
        card_fees: {
            let mut v = crate::db::card_fees::fees_for(conn, entry_id)?;
            v.extend(crate::db::card_refunds::refunds_for(conn, entry_id)?);
            v
        },
    }))
}

/// `metadata.mobile` plus the SMS of the linked mobile txn, if one was synced.
fn mobile_detail(conn: &Connection, meta: &serde_json::Value) -> Result<Option<crate::models::MobileDetail>> {
    let Some(m) = meta.get("mobile").filter(|m| m.is_object()) else { return Ok(None) };
    let s = |k: &str| m.get(k).and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty()).map(String::from);
    let (sms, mail): (Option<String>, Option<String>) = match s("uuid") {
        Some(uuid) => conn
            .query_row("SELECT sms, json_extract(facts, '$.mail') FROM mobile_txns WHERE uuid = ?1", [uuid], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()?
            .unwrap_or_default(),
        None => (None, None),
    };
    Ok(Some(crate::models::MobileDetail {
        given_name: s("givenName"),
        on_behalf_of: s("onBehalfOf"),
        receipt_type: s("receiptType"),
        settlement_reason: s("settlementReason"),
        sms: sms.and_then(|j| serde_json::from_str(&j).ok()),
        mail: mail.and_then(|j| serde_json::from_str(&j).ok()),
        people: m.get("people").and_then(|p| serde_json::from_value(p.clone()).ok()),
        place: m.get("place").and_then(|p| serde_json::from_value(p.clone()).ok()),
        parts: m.get("parts").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default(),
    }))
}

// --- Day Book query (flat, GitHub-style filtering) -------------------------

use rusqlite::types::Value as SqlValue;

/// Whitelisted top-level filter fields.
const FILTER_FIELDS: &[&str] = &[
    "date", "period", "amount", "direction", "company", "ledger", "type", "status", "statement",
    "expense", "addon", "category",
];
const ENTRY_TYPES: &[&str] = &["normal", "contra", "fundTransfer", "crossPosting"];
const ENTRY_STATUSES: &[&str] = &["valid", "incomplete", "voucher", "overridden", "deleted"];
const STATEMENT_KEYS: &[&str] = &[
    "fileName", "entity", "fromDate", "toDate", "openingBalance", "closingBalance", "importedAt",
    "fileHash", "overrideComment",
];
// `category` is promoted to a top-level field (`category:`); the rest stay under
// `expense.<key>`.
const EXPENSE_KEYS: &[&str] = &["tags", "comment", "source", "fileName", "fileHash"];

/// The primary / add-on card-holder name is a raw statement column whose header
/// contains "addon" (e.g. "Primary / Addon Customer Name"). Its value is stored
/// positionally in `metadata.raw`, paired with `statements.raw_headers` — so it
/// is read by finding that header's index and extracting the matching raw cell.
/// Requires the query to join `statements s`.
const ADDON_PREDICATE: &str = "COALESCE(json_extract(e.metadata, '$.cardHolder'),
       (SELECT TRIM(json_extract(e.metadata, '$.raw[' || h.key || ']')) FROM json_each(s.raw_headers) h
        WHERE LOWER(h.value) LIKE '%addon%' LIMIT 1)) = ?";
/// Distinct add-on card-holder names present, for `addon:` autocomplete.
const ADDON_VALUES_SQL: &str = "SELECT DISTINCT v FROM (
       SELECT json_extract(e.metadata, '$.cardHolder') AS v FROM ledger_entries e
       UNION
       SELECT TRIM(json_extract(e.metadata, '$.raw[' || h.key || ']'))
       FROM ledger_entries e
       JOIN statements s ON s.id = e.statement_id
       JOIN json_each(s.raw_headers) h ON LOWER(h.value) LIKE '%addon%'
       WHERE json_extract(e.metadata, '$.cardHolder') IS NULL)
     WHERE v IS NOT NULL AND TRIM(v) <> '' ORDER BY 1";

/// `statement.<key>` → the (aliased) statements column it addresses.
fn statement_column(key: &str) -> Option<&'static str> {
    Some(match key {
        "fileName" => "s.file_name",
        "fileHash" => "s.file_hash",
        "entity" => "s.entity",
        "fromDate" => "s.from_date",
        "toDate" => "s.to_date",
        "openingBalance" => "s.opening_balance",
        "closingBalance" => "s.closing_balance",
        "importedAt" => "s.imported_at",
        "overrideComment" => "s.override_comment",
        _ => return None,
    })
}

fn cmp_op(op: &str) -> Result<&'static str> {
    Ok(match op {
        "eq" => "=",
        "ne" => "<>",
        "lt" => "<",
        "le" => "<=",
        "gt" => ">",
        "ge" => ">=",
        other => return Err(Error::InvalidInput(format!("unknown operator '{other}'"))),
    })
}

/// Resolve an accountant-friendly named period to an inclusive `[start, end]`
/// date range, relative to `today`. Indian financial year = 1 Apr – 31 Mar.
/// Pure so it can be unit-tested without touching the clock.
fn period_range(period: &str, today: chrono::NaiveDate) -> Option<(chrono::NaiveDate, chrono::NaiveDate)> {
    use chrono::{Datelike, NaiveDate};
    let ymd = |y: i32, m: u32, d: u32| NaiveDate::from_ymd_opt(y, m, d).unwrap();
    // First day of the FY that `year`'s April starts (FY label = starting year).
    let fy = |start_year: i32| (ymd(start_year, 4, 1), ymd(start_year + 1, 3, 31));
    // The FY currently in progress: before April it started last calendar year.
    let cur_fy_start = if today.month() >= 4 { today.year() } else { today.year() - 1 };

    Some(match period {
        "thisFY" | "thisFinancialYear" => fy(cur_fy_start),
        "prevFY" | "previousFinancialYear" | "lastFY" => fy(cur_fy_start - 1),
        "today" => (today, today),
        "thisMonth" => {
            let start = ymd(today.year(), today.month(), 1);
            (start, last_day_of_month(today.year(), today.month()))
        }
        "lastMonth" => {
            let (y, m) = if today.month() == 1 { (today.year() - 1, 12) } else { (today.year(), today.month() - 1) };
            (ymd(y, m, 1), last_day_of_month(y, m))
        }
        _ => return None,
    })
}

fn last_day_of_month(year: i32, month: u32) -> chrono::NaiveDate {
    use chrono::NaiveDate;
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1).unwrap().pred_opt().unwrap()
}

/// Parse a rupee amount ("5,000", "₹5000.50") to integer paise.
fn rupees_to_paise(v: &str) -> Result<i64> {
    let cleaned: String =
        v.chars().filter(|c| !c.is_whitespace() && *c != ',' && *c != '₹').collect();
    let f: f64 = cleaned.parse().map_err(|_| Error::InvalidInput(format!("bad amount '{v}'")))?;
    Ok((f * 100.0).round() as i64)
}

/// SQL predicate (without the negate) + bound params for one clause.
fn clause_predicate(c: &FilterClause) -> Result<(String, Vec<SqlValue>)> {
    let like = |v: &str| SqlValue::Text(format!("%{v}%"));
    let text = |v: &str| SqlValue::Text(v.to_string());
    match c.field.as_str() {
        "date" if c.op == "between" => {
            let (a, b) = c
                .value
                .split_once("..")
                .ok_or_else(|| Error::InvalidInput("date between needs start..end".into()))?;
            Ok(("e.entry_date BETWEEN ? AND ?".into(), vec![text(a.trim()), text(b.trim())]))
        }
        "date" => Ok((format!("e.entry_date {} ?", cmp_op(&c.op)?), vec![text(&c.value)])),
        "period" => {
            let today = chrono::Local::now().date_naive();
            let (start, end) = period_range(&c.value, today)
                .ok_or_else(|| Error::InvalidInput(format!("unknown period '{}'", c.value)))?;
            Ok((
                "e.entry_date BETWEEN ? AND ?".into(),
                vec![SqlValue::Text(start.to_string()), SqlValue::Text(end.to_string())],
            ))
        }
        "amount" => {
            Ok((format!("e.amount {} ?", cmp_op(&c.op)?), vec![SqlValue::Integer(rupees_to_paise(&c.value)?)]))
        }
        "direction" => {
            // Bank side is locked: a deposit (statement Cr) sits on the debit
            // side, a withdrawal (Dr) on the credit side.
            let pred = match c.value.as_str() {
                "cr" | "credit" | "deposit" | "in" => "(e.debit_locked = 1 AND e.credit_locked = 0)",
                "dr" | "debit" | "withdrawal" | "out" => "(e.credit_locked = 1 AND e.debit_locked = 0)",
                other => return Err(Error::InvalidInput(format!("unknown direction '{other}'"))),
            };
            Ok((pred.into(), vec![]))
        }
        // A company GUID (what the UI and saved queries send), or a typed
        // current name resolved through the companies cache.
        "company" => Ok((
            "(s.company = ? OR s.company IN (SELECT guid FROM tally_companies WHERE lower(name) = lower(?)))".into(),
            vec![text(&c.value), text(&c.value)],
        )),
        "ledger" => Ok((
            "(e.debit_ledger_name LIKE ? OR e.credit_ledger_name LIKE ? \
              OR e.debit_ledger_guid = ? OR e.credit_ledger_guid = ? \
              OR EXISTS (SELECT 1 FROM entry_splits sl WHERE sl.entry_id = e.id \
                         AND (sl.ledger_name LIKE ? OR sl.ledger_guid = ?)))"
                .into(),
            vec![like(&c.value), like(&c.value), text(&c.value), text(&c.value), like(&c.value), text(&c.value)],
        )),
        "type" => {
            let pred = match c.value.as_str() {
                "contra" => {
                    "(e.contra_status <> 'none' OR json_extract(e.metadata, '$.transferDetection.kind') = 'contra')"
                }
                "fundTransfer" => {
                    "(e.fund_transfer_status <> 'none' OR json_extract(e.metadata, '$.transferDetection.kind') = 'fundTransfer')"
                }
                "crossPosting" => "(e.cross_post_status <> 'none')",
                "split" => "EXISTS (SELECT 1 FROM entry_splits sl WHERE sl.entry_id = e.id)",
                "normal" => {
                    "(e.contra_status = 'none' AND e.fund_transfer_status = 'none' AND e.cross_post_status = 'none' \
                      AND NOT EXISTS (SELECT 1 FROM entry_splits sl WHERE sl.entry_id = e.id))"
                }
                other => return Err(Error::InvalidInput(format!("unknown type '{other}'"))),
            };
            Ok((pred.into(), vec![]))
        }
        "status" => {
            let pred = match c.value.as_str() {
                "valid" => "e.status = 'valid'",
                "incomplete" => "e.status = 'incomplete'",
                "voucher" => "e.tally_voucher_id IS NOT NULL",
                "overridden" => "e.overridden = 1",
                "deleted" => "e.deleted = 1",
                other => return Err(Error::InvalidInput(format!("unknown status '{other}'"))),
            };
            Ok((pred.into(), vec![]))
        }
        "statement" => {
            let key = c.key.as_deref().ok_or_else(|| Error::InvalidInput("statement.<key> needs a key".into()))?;
            let col = statement_column(key)
                .ok_or_else(|| Error::InvalidInput(format!("unknown statement key '{key}'")))?;
            Ok((format!("{col} LIKE ?"), vec![like(&c.value)]))
        }
        "expense" => {
            let key = c.key.as_deref().ok_or_else(|| Error::InvalidInput("expense.<key> needs a key".into()))?;
            if !EXPENSE_KEYS.contains(&key) {
                return Err(Error::InvalidInput(format!("unknown expense key '{key}'")));
            }
            // key is whitelisted (no quotes/specials), so safe to inline.
            Ok((format!("json_extract(e.metadata, '$.expense.{key}') LIKE ?"), vec![like(&c.value)]))
        }
        // The primary/add-on card-holder name: a raw statement column (header
        // contains "addon"), looked up positionally via the statement's headers.
        "addon" => Ok((ADDON_PREDICATE.into(), vec![text(c.value.trim())])),
        // Expense category, promoted from `expense.category` to a top-level field.
        "category" => {
            Ok(("json_extract(e.metadata, '$.expense.category') LIKE ?".into(), vec![like(&c.value)]))
        }
        other => Err(Error::InvalidInput(format!("unknown filter field '{other}'"))),
    }
}

/// Does a `ledger:` filter value refer to a bank / bank-OD / add-on-card
/// ledger? Used to group ledger clauses (see `build_where`). Matches the value
/// the same way the predicate does — by GUID, or by name (contains).
fn ledger_value_is_bankish(conn: &Connection, value: &str) -> Result<bool> {
    let mut stmt = conn
        .prepare("SELECT is_bank, link_group FROM tally_ledgers WHERE guid = ?1 OR name LIKE ?2")?;
    let rows = stmt.query_map(params![value, format!("%{value}%")], |r| {
        Ok((r.get::<_, i64>(0)? != 0, r.get::<_, Option<String>>(1)?))
    })?;
    for row in rows {
        let (is_bank, link_group) = row?;
        if is_bank || link_group.as_deref() == Some(crate::models::LinkGroupKind::AddonCard.as_str()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Build the WHERE clause: same field's positives OR together, fields AND
/// together, negated clauses become AND-NOT, plus free text and the
/// deleted-visibility guard. `ledger` is special: bank/bank-OD/add-on-card
/// ledgers form one group and all other ledgers another — OR **within** a
/// group, AND **across** the two — so e.g. `(HDFC or ICICI) and Expenses`
/// reads as "this bank side, booked to that head". Returns the SQL and
/// positional params in order.
fn build_where(conn: &Connection, q: &EntryQuery) -> Result<(String, Vec<SqlValue>)> {
    let mut and_parts: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    // Positive clauses grouped by field+key, in first-seen order.
    let mut order: Vec<(String, Option<String>)> = Vec::new();
    let mut groups: HashMap<(String, Option<String>), Vec<&FilterClause>> = HashMap::new();
    for c in q.clauses.iter().filter(|c| !c.negate) {
        let key = (c.field.clone(), c.key.clone());
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(c);
    }
    // Emit one AND part per OR-group; collects (predicate, params) pairs.
    let emit_or = |clauses: &[&FilterClause],
                       and_parts: &mut Vec<String>,
                       params: &mut Vec<SqlValue>|
     -> Result<()> {
        if clauses.is_empty() {
            return Ok(());
        }
        let mut ors: Vec<String> = Vec::new();
        for c in clauses {
            let (sql, ps) = clause_predicate(c)?;
            ors.push(sql);
            params.extend(ps);
        }
        and_parts.push(format!("({})", ors.join(" OR ")));
        Ok(())
    };
    for key in &order {
        let clauses = &groups[key];
        if key.0 == "ledger" {
            // Split into bank-ish vs other; each becomes its own AND part.
            let mut bankish: Vec<&FilterClause> = Vec::new();
            let mut other: Vec<&FilterClause> = Vec::new();
            for c in clauses {
                if ledger_value_is_bankish(conn, &c.value)? {
                    bankish.push(c);
                } else {
                    other.push(c);
                }
            }
            emit_or(&bankish, &mut and_parts, &mut params)?;
            emit_or(&other, &mut and_parts, &mut params)?;
        } else {
            emit_or(clauses, &mut and_parts, &mut params)?;
        }
    }

    // Negated clauses: each an independent AND NOT(...).
    for c in q.clauses.iter().filter(|c| c.negate) {
        let (sql, ps) = clause_predicate(c)?;
        and_parts.push(format!("NOT ({sql})"));
        params.extend(ps);
    }

    // Free text over the (editable) narration and the preserved original
    // statement narration — so a transaction is findable by its statement text
    // even before the user has written a narration of their own.
    if let Some(t) = q.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        and_parts.push(
            "(e.narration LIKE ? OR json_extract(e.metadata, '$.statementNarration') LIKE ?)".into(),
        );
        params.push(SqlValue::Text(format!("%{t}%")));
        params.push(SqlValue::Text(format!("%{t}%")));
    }

    // Soft-deleted rows are hidden unless explicitly included.
    and_parts.push("(? OR e.deleted = 0)".into());
    params.push(SqlValue::Integer(q.include_deleted as i64));

    Ok((and_parts.join(" AND "), params))
}

/// Query ledger entries across all statements with a flat filter, one page at
/// a time. Returns the page rows plus the total match count (for "X of Y").
pub fn query_entries(conn: &Connection, q: &EntryQuery) -> Result<EntryPage> {
    let (where_sql, params) = build_where(conn, q)?;

    let count_sql = format!(
        "SELECT COUNT(*) FROM ledger_entries e
         JOIN statements s ON s.id = e.statement_id
         WHERE {where_sql}"
    );
    let total: i64 =
        conn.query_row(&count_sql, rusqlite::params_from_iter(params.iter()), |r| r.get(0))?;

    // SQLite treats LIMIT -1 as "no limit"; OFFSET still applies.
    let limit = q.limit.unwrap_or(-1);
    let offset = q.offset.unwrap_or(0).max(0);
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM ledger_entries e
         JOIN statements s ON s.id = e.statement_id
         WHERE {where_sql}
         ORDER BY e.entry_date ASC, e.id
         LIMIT ? OFFSET ?"
    );
    let mut page_params = params;
    page_params.push(SqlValue::Integer(limit));
    page_params.push(SqlValue::Integer(offset));

    let mut stmt = conn.prepare(&sql)?;
    let raws = stmt
        .query_map(rusqlite::params_from_iter(page_params.iter()), read_raw_entry)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let rows = raws.into_iter().map(|raw| hydrate_entry(conn, raw)).collect::<Result<Vec<_>>>()?;

    Ok(EntryPage { rows, total, offset, limit: q.limit })
}

/// Read a free-form UI setting (e.g. saved/recent queries). `None` if
/// the key was never written.
pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

/// Upsert a free-form UI setting.
pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO settings(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// The field names available for @mention narration templates: every statement
/// column header (union across statements), distinct expense column keys, and
/// the built-ins (Date / Amount / Narration). Powers the bulk-narration field
/// menu (works even for "all matching", which the frontend can't enumerate).
pub fn narration_field_options(conn: &Connection) -> Result<Vec<String>> {
    use std::collections::BTreeSet;
    let mut set: BTreeSet<String> = BTreeSet::new();

    // Statement headers (each row is a JSON array of strings).
    let mut stmt = conn.prepare("SELECT raw_headers FROM statements WHERE raw_headers IS NOT NULL")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        if let Ok(hs) = serde_json::from_str::<Vec<String>>(&row?) {
            for h in hs {
                if !h.trim().is_empty() {
                    set.insert(h);
                }
            }
        }
    }

    // Distinct expense column keys (json_each over metadata.expense.columns).
    let mut stmt = conn.prepare(
        "SELECT DISTINCT json_extract(c.value, '$.key')
         FROM ledger_entries e, json_each(json_extract(e.metadata, '$.expense.columns')) c
         WHERE json_extract(e.metadata, '$.expense.columns') IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
    for row in rows {
        if let Some(k) = row? {
            if !k.trim().is_empty() {
                set.insert(k);
            }
        }
    }

    // Built-ins go first, then the discovered columns alphabetically.
    let builtins = ["Date", "Amount", "Narration"];
    let mut out: Vec<String> = builtins.iter().map(|s| s.to_string()).collect();
    out.extend(set.into_iter().filter(|s| !builtins.iter().any(|b| b.eq_ignore_ascii_case(s))));
    Ok(out)
}

fn collect_strings(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
    Ok(rows.filter_map(|r| r.ok().flatten()).filter(|s| !s.is_empty()).collect())
}

/// The live data context that powers the query bar's autocomplete.
pub fn entry_filter_context(conn: &Connection) -> Result<EntryFilterContext> {
    // Companies by GUID, labelled with their last known names.
    let companies = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT s.company, COALESCE(c.name, s.company) FROM statements s
             LEFT JOIN tally_companies c ON c.guid = s.company ORDER BY 2",
        )?;
        let rows = stmt.query_map([], |r| Ok(crate::models::TallyCompany { guid: r.get(0)?, name: r.get(1)? }))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut stmt = conn.prepare(
        "SELECT name, guid, company FROM tally_ledgers ORDER BY company, name",
    )?;
    let ledgers = stmt
        .query_map([], |r| {
            Ok(LedgerLite { name: r.get(0)?, guid: r.get(1)?, company: r.get(2)? })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let expense_distinct = |key: &str| -> Result<Vec<String>> {
        collect_strings(
            conn,
            &format!(
                "SELECT DISTINCT json_extract(metadata, '$.expense.{key}') FROM ledger_entries \
                 WHERE json_extract(metadata, '$.expense.{key}') IS NOT NULL ORDER BY 1"
            ),
        )
    };

    Ok(EntryFilterContext {
        fields: FILTER_FIELDS.iter().map(|s| s.to_string()).collect(),
        companies,
        ledgers,
        types: ENTRY_TYPES.iter().map(|s| s.to_string()).collect(),
        statuses: ENTRY_STATUSES.iter().map(|s| s.to_string()).collect(),
        statement_keys: STATEMENT_KEYS.iter().map(|s| s.to_string()).collect(),
        expense_keys: EXPENSE_KEYS.iter().map(|s| s.to_string()).collect(),
        expense_values: ExpenseValues {
            category: expense_distinct("category")?,
            tags: expense_distinct("tags")?,
            source: expense_distinct("source")?,
        },
        addon_values: collect_strings(conn, ADDON_VALUES_SQL)?,
    })
}

fn transfer_detection_from_metadata(metadata: &str) -> Option<crate::models::TransferDetection> {
    let det = serde_json::from_str::<serde_json::Value>(metadata)
        .ok()?
        .get("transferDetection")?
        .clone();
    if !det.is_object() {
        return None;
    }
    Some(crate::models::TransferDetection {
        kind: det.get("kind")?.as_str()?.to_string(),
        counterpart_guid: det.get("counterpartGuid")?.as_str()?.to_string(),
        counterpart_ledger: det.get("counterpartLedger").and_then(|v| v.as_str()).map(String::from),
        counterpart_company: det.get("counterpartCompany").and_then(|v| v.as_str()).map(String::from),
        cleared_by_user: det.get("clearedByUser").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

/// Test helper: the Daybook row's place label for an entry.
#[cfg(test)]
pub(crate) fn expense_for_entry_test(conn: &Connection, id: i64) -> Option<String> {
    let m: String = conn.query_row("SELECT metadata FROM ledger_entries WHERE id = ?1", [id], |r| r.get(0)).unwrap();
    expense_from_metadata(&m).and_then(|e| e.place)
}

fn expense_from_metadata(metadata: &str) -> Option<crate::models::ExpenseEnrichment> {
    let v = serde_json::from_str::<serde_json::Value>(metadata).ok()?;
    let e = v.get("expense")?;
    let s = |k: &str| e.get(k).and_then(|x| x.as_str()).map(String::from);
    let given_name = v
        .pointer("/mobile/givenName")
        .and_then(|x| x.as_str())
        .filter(|x| !x.trim().is_empty())
        .map(String::from);
    let people = v
        .pointer("/mobile/people")
        .and_then(|p| serde_json::from_value::<crate::sync::protocol::People>(p.clone()).ok())
        .map(|p| people_summary(&p));
    let place = v
        .pointer("/mobile/place")
        .and_then(|p| serde_json::from_value::<crate::sync::protocol::Place>(p.clone()).ok())
        .map(|p| p.name);
    Some(crate::models::ExpenseEnrichment {
        category: s("category"),
        tags: s("tags"),
        comment: s("comment"),
        source: s("source"),
        given_name,
        people,
        place,
    })
}

/// The Daybook row's short form of `people`: "Asha, Ravi", or "Just me".
fn people_summary(p: &crate::sync::protocol::People) -> String {
    if p.with.is_empty() {
        return "Just me".into();
    }
    p.with.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", ")
}

/// `(cardHolder, cardHolderCard)` of an entry's metadata.
fn holder_of_metadata(metadata: &str) -> (Option<String>, Option<String>) {
    let v: serde_json::Value = serde_json::from_str(metadata).unwrap_or_default();
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()).map(String::from);
    (s("cardHolder"), s("cardHolderCard"))
}

/// Who used the card (`metadata.cardHolder`, card statements), if recorded.
pub(crate) fn card_holder_from_metadata(metadata: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(metadata)
        .ok()?
        .get("cardHolder")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
}

/// The preserved original statement narration (parser particulars), if any.
fn statement_narration_from_metadata(metadata: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(metadata)
        .ok()?
        .get("statementNarration")?
        .as_str()
        .map(String::from)
}

/// Set the open (counterpart) side of an entry to an external ledger. Refuses
/// to touch a locked side, a still-unresolved potential contra/transfer, or a
/// side governed by a linked pair (transfer / cross-posting source) — those go
/// through the type-conversion / pair flows instead. The cross-posting mirror's
/// external head stays freely editable here.
pub fn set_counterpart(
    conn: &Connection,
    entry_id: i64,
    ledger_guid: &str,
    ledger_name: &str,
) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    ensure_open_settable(&entry_facts(conn, entry_id)?)?;
    set_open_side(conn, entry_id, Some((ledger_guid, ledger_name)))
}

/// Clear the open (counterpart) side back to NULL/incomplete (the inverse of
/// `set_counterpart`), so a classified ledger can be un-set — not only edited.
/// Same guards as `set_counterpart`.
pub fn clear_counterpart(conn: &Connection, entry_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    ensure_open_settable(&entry_facts(conn, entry_id)?)?;
    set_open_side(conn, entry_id, None)
}

/// Guard shared by `set_counterpart` / `clear_counterpart`: the open side may be
/// set only on an entry that has one freely-editable side (not a merged contra,
/// not an unresolved potential, not a pair-governed transfer / cross-posting
/// source). A cross-posting mirror's external head stays editable here.
fn ensure_open_settable(f: &EntryFacts) -> Result<()> {
    if f.split {
        return Err(Error::InvalidInput(
            "this entry is split across several ledgers — edit its split lines".into(),
        ));
    }
    if f.debit_locked && f.credit_locked {
        return Err(Error::InvalidInput(
            "both ledgers are locked (merged contra) — unmerge to edit".into(),
        ));
    }
    if f.contra_status == "potential" || f.fund_transfer_status == "potential" {
        return Err(Error::InvalidInput(
            "link the opposite transaction or convert to regular before classifying".into(),
        ));
    }
    if f.fund_transfer_status == "linked" || (f.cross_post_status == "posted" && !f.is_mirror) {
        return Err(Error::InvalidInput(
            "this side is set by the linked pair — change it via the transfer/cross-posting pair".into(),
        ));
    }
    Ok(())
}

/// Narration is always editable, even on merged/locked entries. On a fund
/// transfer or cross-posting the two entries share one narration, so the
/// partner is updated too.
pub fn set_narration(conn: &Connection, entry_id: i64, narration: &str) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    conn.execute(
        "UPDATE ledger_entries
         SET narration = ?2
         WHERE id = ?1
            OR id = (SELECT COALESCE(fund_transfer_partner_id, cross_post_partner_id)
                     FROM ledger_entries WHERE id = ?1)
            OR id IN (SELECT mirror_entry_id FROM entry_splits WHERE entry_id = ?1 AND note = '')",
        params![entry_id, narration],
    )?;
    Ok(())
}

/// Soft-delete an entry. A comment is mandatory for the audit trail.
pub fn soft_delete(conn: &Connection, entry_id: i64, comment: &str) -> Result<()> {
    conn.execute_batch("SAVEPOINT soft_delete")?;
    let r = soft_delete_inner(conn, entry_id, comment);
    match &r {
        Ok(()) => conn.execute_batch("RELEASE soft_delete")?,
        Err(_) => {
            let _ = conn.execute_batch("ROLLBACK TO soft_delete; RELEASE soft_delete");
        }
    }
    r
}

fn soft_delete_inner(conn: &Connection, entry_id: i64, comment: &str) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    if comment.trim().is_empty() {
        return Err(Error::InvalidInput("a comment is required to delete an entry".into()));
    }
    let n = conn.execute(
        "UPDATE ledger_entries
         SET deleted = 1, deleted_comment = ?2, deleted_at = ?3
         WHERE id = ?1 AND deleted = 0",
        params![entry_id, comment, now()],
    )?;
    if n == 0 {
        return Err(Error::InvalidInput("entry not found or already deleted".into()));
    }
    // A deleted entry can no longer be a transfer counterpart.
    delete_signatures_for_entry(conn, entry_id)?;
    // A mobile txn linked to it goes back to pending.
    crate::db::mobile_match::on_entry_removed(conn, entry_id, "awaitingStatement")?;
    Ok(())
}

/// Restore a soft-deleted entry (the inverse of [`soft_delete`]). A contra
/// **superseded** partner must be revived via `unmerge_contra` instead, and a
/// restore that would re-introduce a duplicate identity is refused (the partial
/// unique index `idx_entries_dedupe_active` would otherwise reject it with an
/// opaque error).
pub fn restore_entry(conn: &Connection, entry_id: i64) -> Result<()> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT deleted, contra_status FROM ledger_entries WHERE id = ?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((deleted, contra_status)) = row else {
        return Err(Error::InvalidInput("entry not found".into()));
    };
    if deleted == 0 {
        return Err(Error::InvalidInput("entry is not deleted".into()));
    }
    if contra_status == "superseded" {
        return Err(Error::InvalidInput(
            "this entry was merged into a contra — unmerge that contra to restore it".into(),
        ));
    }
    let res = conn.execute(
        "UPDATE ledger_entries
         SET deleted = 0, deleted_comment = NULL, deleted_at = NULL
         WHERE id = ?1 AND deleted = 1",
        [entry_id],
    );
    match res {
        Ok(_) => {
            crate::db::mobile_match::on_entry_restored(conn, entry_id);
            Ok(())
        }
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            Err(Error::InvalidInput(
                "can't restore: an active transaction with the same identity already exists".into(),
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// Merge two entries (one from each account's statement) as a confirmed
/// contra: the survivor carries both real ledgers, both locked; the other is
/// marked superseded (soft-deleted, pointing at the survivor).
pub fn merge_contra(conn: &mut Connection, survivor_id: i64, other_id: i64, comment: &str) -> Result<()> {
    ensure_not_pushed(conn, survivor_id)?;
    ensure_not_pushed(conn, other_id)?;
    if survivor_id == other_id {
        return Err(Error::InvalidInput("cannot merge an entry with itself".into()));
    }
    if comment.trim().is_empty() {
        return Err(Error::InvalidInput("a comment is required to merge entries".into()));
    }
    let tx = conn.transaction()?;
    merge_contra_tx(&tx, survivor_id, other_id, comment)?;
    // A manual merge consumes any waiting signatures on either side.
    delete_signatures_for_entry(&tx, survivor_id)?;
    delete_signatures_for_entry(&tx, other_id)?;
    tx.commit()?;
    Ok(())
}

/// The merge itself, runnable inside an existing transaction (used by both the
/// `merge_contra` command and auto-merge during import).
fn merge_contra_tx(conn: &Connection, survivor_id: i64, other_id: i64, comment: &str) -> Result<()> {
    let (other_guid, other_name, other_is_debit): (Option<String>, Option<String>, bool) = conn
        .query_row(
            "SELECT debit_ledger_guid, debit_ledger_name, debit_locked,
                    credit_ledger_guid, credit_ledger_name, credit_locked
             FROM ledger_entries WHERE id = ?1",
            [other_id],
            |r| {
                let d_locked: i64 = r.get(2)?;
                if d_locked != 0 {
                    Ok((r.get(0)?, r.get(1)?, true))
                } else {
                    Ok((r.get(3)?, r.get(4)?, false))
                }
            },
        )?;
    // Put the other account's bank ledger on the survivor's open side and lock
    // both sides.
    let sql = if other_is_debit {
        // other is a deposit (bank on debit); survivor must be the withdrawal,
        // so its open debit side takes the other bank ledger.
        "UPDATE ledger_entries
         SET debit_ledger_guid = ?2, debit_ledger_name = ?3,
             debit_locked = 1, credit_locked = 1, status = 'valid',
             contra_status = 'merged', contra_partner_id = ?4
         WHERE id = ?1"
    } else {
        "UPDATE ledger_entries
         SET credit_ledger_guid = ?2, credit_ledger_name = ?3,
             debit_locked = 1, credit_locked = 1, status = 'valid',
             contra_status = 'merged', contra_partner_id = ?4
         WHERE id = ?1"
    };
    conn.execute(sql, params![survivor_id, other_guid, other_name, other_id])?;

    conn.execute(
        "UPDATE ledger_entries
         SET contra_status = 'superseded', contra_partner_id = ?2,
             deleted = 1, deleted_comment = ?3, deleted_at = ?4
         WHERE id = ?1",
        params![other_id, survivor_id, format!("merged into entry {survivor_id}: {comment}"), now()],
    )?;
    // A mobile txn linked to the superseded side follows to the survivor.
    crate::db::mobile_match::on_entry_superseded(conn, other_id, survivor_id)?;
    Ok(())
}

/// Confirm a pending (potential) cash withdrawal/deposit: shift it from a
/// *potential contra* to a *cash contra* (`contra_status='cash'`). The cash side
/// stays **unlocked** — an inline dropdown of the company's Cash-in-Hand ledgers,
/// auto-selected when there is exactly one and left blank (incomplete) when there
/// are several. The bank side stays locked. There is no opposite statement entry
/// and no partner.
pub fn confirm_cash_contra(conn: &Connection, entry_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    let f = entry_facts(conn, entry_id)?;
    if f.deleted {
        return Err(Error::InvalidInput("entry is deleted".into()));
    }
    if f.contra_status != "potential" {
        return Err(Error::InvalidInput(
            "only a pending (potential) cash transaction can be confirmed".into(),
        ));
    }
    apply_cash_contra_tag(conn, entry_id, &f.company)
}

/// Manually convert a **normal** entry to a cash contra (an undetected cash
/// withdrawal/deposit). Unlike the import-detected path this skips the
/// `potential` stage — the entry goes straight to a `cash` contra, and the cash
/// ledger is then chosen inline (auto-selected if the company has just one).
pub fn convert_to_cash_contra(conn: &Connection, entry_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    let f = entry_facts(conn, entry_id)?;
    ensure_convertible(&f)?;
    apply_cash_contra_tag(conn, entry_id, &f.company)
}

/// Tag an entry as a cash contra: put the company's sole Cash-in-Hand ledger on
/// the open side (or leave it blank/incomplete when there are several), keeping
/// the cash side **unlocked** so it can be re-picked inline. Shared by the
/// detected (confirm) and manual (convert) entry points.
fn apply_cash_contra_tag(conn: &Connection, entry_id: i64, company: &str) -> Result<()> {
    let cash = cash_ledgers_for_company(conn, company)?;
    // One cash ledger → auto-select it; several (or none) → blank/incomplete.
    let assigned = if cash.len() == 1 { cash.first() } else { None };
    match assigned {
        Some((g, n)) => set_open_side(conn, entry_id, Some((g, n)))?,
        None => set_open_side(conn, entry_id, None)?,
    }
    conn.execute(
        "UPDATE ledger_entries SET contra_status = 'cash', contra_partner_id = NULL WHERE id = ?1",
        [entry_id],
    )?;
    // Record the detection (its `kind` drives the "was cash" chip after a revert).
    let counterpart = assigned.or_else(|| cash.first());
    let meta: String =
        conn.query_row("SELECT metadata FROM ledger_entries WHERE id = ?1", [entry_id], |r| r.get(0))?;
    if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&meta) {
        v["transferDetection"] = serde_json::json!({
            "kind": "cashContra",
            "counterpartGuid": counterpart.map(|(g, _)| g.as_str()).unwrap_or(""),
            "counterpartLedger": counterpart.map(|(_, n)| n.as_str()),
            "counterpartCompany": company,
            "clearedByUser": false,
        });
        conn.execute(
            "UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1",
            params![entry_id, v.to_string()],
        )?;
    }
    delete_signatures_for_entry(conn, entry_id)?;
    Ok(())
}

/// Reverse a contra merge: revive the superseded partner and reopen the
/// survivor's formerly-locked counterpart side.
pub fn unmerge_contra(conn: &mut Connection, survivor_id: i64) -> Result<()> {
    ensure_not_pushed(conn, survivor_id)?;
    let tx = conn.transaction()?;
    unmerge_contra_tx(&tx, survivor_id)?;
    tx.commit()?;
    Ok(())
}

/// The unmerge itself, runnable inside an existing transaction.
fn unmerge_contra_tx(tx: &Connection, survivor_id: i64) -> Result<()> {
    let partner: Option<i64> = tx.query_row(
        "SELECT contra_partner_id FROM ledger_entries WHERE id = ?1 AND contra_status = 'merged'",
        [survivor_id],
        |r| r.get(0),
    ).optional()?.flatten();
    let Some(partner_id) = partner else {
        return Err(Error::InvalidInput("entry is not a merged contra".into()));
    };

    // Whichever side was the survivor's own bank stays; the other (the merged
    // partner's ledger) is reopened. The survivor's own bank side is the one
    // that is NOT the partner's — but simplest: clear the non-statement side.
    // We reopen by clearing the side whose guid equals the partner's bank.
    let partner_bank: Option<String> = tx.query_row(
        "SELECT CASE WHEN debit_locked = 1 THEN debit_ledger_guid ELSE credit_ledger_guid END
         FROM ledger_entries WHERE id = ?1",
        [partner_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE ledger_entries SET
            debit_ledger_guid  = CASE WHEN debit_ledger_guid  = ?2 THEN NULL ELSE debit_ledger_guid  END,
            debit_ledger_name  = CASE WHEN debit_ledger_guid  = ?2 THEN NULL ELSE debit_ledger_name  END,
            debit_locked       = CASE WHEN debit_ledger_guid  = ?2 THEN 0   ELSE debit_locked       END,
            credit_ledger_guid = CASE WHEN credit_ledger_guid = ?2 THEN NULL ELSE credit_ledger_guid END,
            credit_ledger_name = CASE WHEN credit_ledger_guid = ?2 THEN NULL ELSE credit_ledger_name END,
            credit_locked      = CASE WHEN credit_ledger_guid = ?2 THEN 0   ELSE credit_locked      END,
            status = 'incomplete', contra_status = 'potential', contra_partner_id = ?3
         WHERE id = ?1",
        params![survivor_id, partner_bank, partner_id],
    )?;
    tx.execute(
        "UPDATE ledger_entries
         SET deleted = 0, deleted_comment = NULL, deleted_at = NULL,
             contra_status = 'potential', contra_partner_id = ?2
         WHERE id = ?1",
        params![partner_id, survivor_id],
    )?;
    // Mobile txns that followed the merge but belong to the revived side go back.
    crate::db::mobile_match::on_entry_unmerged(tx, survivor_id)?;
    Ok(())
}

// --- Manual transaction-type conversion (Day Book) -------------------------

/// Snapshot of an entry needed to validate/convert it.
pub(crate) struct EntryFacts {
    pub(crate) date: String,
    pub(crate) amount: i64,
    pub(crate) debit_locked: bool,
    pub(crate) credit_locked: bool,
    pub(crate) company: String,
    pub(crate) contra_status: String,
    pub(crate) fund_transfer_status: String,
    pub(crate) cross_post_status: String,
    pub(crate) deleted: bool,
    pub(crate) is_mirror: bool,
    /// Booked across split lines (`entry_splits`).
    pub(crate) split: bool,
}

pub(crate) fn entry_facts(conn: &Connection, entry_id: i64) -> Result<EntryFacts> {
    conn.query_row(
        "SELECT e.entry_date, e.amount, e.debit_locked, e.credit_locked, s.company,
                e.contra_status, e.fund_transfer_status, e.cross_post_status, e.deleted,
                e.is_mirror, EXISTS (SELECT 1 FROM entry_splits WHERE entry_id = e.id)
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE e.id = ?1",
        [entry_id],
        |r| {
            Ok(EntryFacts {
                date: r.get(0)?,
                amount: r.get(1)?,
                debit_locked: r.get::<_, i64>(2)? != 0,
                credit_locked: r.get::<_, i64>(3)? != 0,
                company: r.get(4)?,
                contra_status: r.get(5)?,
                fund_transfer_status: r.get(6)?,
                cross_post_status: r.get(7)?,
                deleted: r.get::<_, i64>(8)? != 0,
                is_mirror: r.get::<_, i64>(9)? != 0,
                split: r.get::<_, i64>(10)? != 0,
            })
        },
    )
    .map_err(Into::into)
}

/// An entry is convertible if it is an active, normal (untyped) statement
/// entry — not deleted, not already a contra/transfer/cross-posting, not a
/// generated mirror.
fn ensure_convertible(f: &EntryFacts) -> Result<()> {
    if f.deleted {
        return Err(Error::InvalidInput("entry is deleted".into()));
    }
    if f.is_mirror {
        return Err(Error::InvalidInput("a generated mirror entry cannot be re-typed".into()));
    }
    if f.split {
        return Err(Error::InvalidInput("remove the split before re-typing the entry".into()));
    }
    if f.contra_status != "none" || f.fund_transfer_status != "none" || f.cross_post_status != "none"
    {
        return Err(Error::InvalidInput(
            "convert the entry to a normal transaction before re-typing it".into(),
        ));
    }
    Ok(())
}

/// How far apart (days) the two sides of a transfer linked **by hand** may be
/// dated — a credit-card payment shows up on the card a day or two after it
/// leaves the bank. (The importer's automatic pairing still needs the same date.)
pub const MANUAL_LINK_MAX_DAYS: i64 = 2;

fn days_apart(a: &str, b: &str) -> Result<i64> {
    let d = |s: &str| {
        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| Error::InvalidInput(format!("bad entry date {s:?}")))
    };
    Ok((d(a)? - d(b)?).num_days().abs())
}

/// Candidate opposite entries for a contra/transfer conversion — a perfect
/// opposite: same amount, dated within [`MANUAL_LINK_MAX_DAYS`] (nearest first), opposite locked side, **another** bank
/// account, active, unpushed and either normal or still *waiting* (potential —
/// a side the importer flagged but could not pair). `contra` ⇒ the same
/// company; `fundTransfer` ⇒ a different company.
pub fn transfer_candidates(
    conn: &Connection,
    entry_id: i64,
    kind: &str,
) -> Result<Vec<crate::models::EntryRef>> {
    let f = entry_facts(conn, entry_id)?;
    let opp_locked = if f.debit_locked { "credit_locked" } else { "debit_locked" };
    // The opposite's bank side is its locked side; it must be another account.
    let opp_bank = if f.debit_locked { "credit_ledger_guid" } else { "debit_ledger_guid" };
    let own_bank = bank_guid_of(conn, entry_id)?;
    let same_company = match kind {
        "contra" => true,
        "fundTransfer" => false,
        other => return Err(Error::InvalidInput(format!("unknown transfer kind '{other}'"))),
    };
    let company_pred = if same_company { "s.company = ?4" } else { "s.company <> ?4" };
    let sql = format!(
        "SELECT e.id
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE e.deleted = 0 AND e.id <> ?1 AND e.amount = ?3
           AND ABS(julianday(e.entry_date) - julianday(?2)) <= {MANUAL_LINK_MAX_DAYS}
           AND e.tally_voucher_id IS NULL
           AND e.{opp_locked} = 1 AND e.is_mirror = 0
           AND e.contra_status IN ('none', 'potential')
           AND e.fund_transfer_status IN ('none', 'potential')
           AND e.cross_post_status = 'none'
           AND NOT EXISTS (SELECT 1 FROM entry_splits sp WHERE sp.entry_id = e.id)
           AND e.{opp_bank} IS NOT ?5
           AND {company_pred}
         ORDER BY ABS(julianday(e.entry_date) - julianday(?2)), e.id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let ids = stmt
        .query_map(params![entry_id, f.date, f.amount, f.company, own_bank], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(r) = entry_ref(conn, id)? {
            out.push(r);
        }
    }
    Ok(out)
}

/// The bank account an imported entry belongs to: its locked side's ledger
/// (a merged contra has both locked; the debit side is then reported).
fn bank_guid_of(conn: &Connection, entry_id: i64) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT CASE WHEN debit_locked = 1 THEN debit_ledger_guid ELSE credit_ledger_guid END
         FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| r.get(0),
    )?)
}

/// An opposite may be a normal entry or a *waiting* (potential) one — the side
/// the importer flagged but could not pair; anything already linked, merged,
/// cross-posted, split, deleted or generated is refused.
fn ensure_linkable_opposite(p: &EntryFacts) -> Result<()> {
    let waiting = |s: &str| s == "none" || s == "potential";
    if p.deleted {
        return Err(Error::InvalidInput("the opposite entry is deleted".into()));
    }
    if p.is_mirror {
        return Err(Error::InvalidInput("a generated mirror entry cannot be an opposite".into()));
    }
    if p.split {
        return Err(Error::InvalidInput("the opposite entry is split across ledgers — remove the split first".into()));
    }
    if !waiting(&p.contra_status) || !waiting(&p.fund_transfer_status) || p.cross_post_status != "none" {
        return Err(Error::InvalidInput(
            "the opposite entry is already a contra / transfer / cross-posting — convert it to regular first".into(),
        ));
    }
    Ok(())
}

/// Before linking, turn a waiting (potential) opposite back into a plain entry
/// (its signature dropped), so it never keeps a stale potential tag.
pub(crate) fn release_waiting(conn: &mut Connection, entry_id: i64) -> Result<()> {
    let p = entry_facts(conn, entry_id)?;
    if p.contra_status == "potential" || p.fund_transfer_status == "potential" {
        clear_transfer_tag(conn, entry_id)?;
    }
    Ok(())
}

/// Check, without changing anything, that two existing entries are perfect
/// opposites that can be linked by hand — a contra when they share a company,
/// a fund transfer otherwise. Either side may be normal or waiting.
pub fn check_manual_link(conn: &Connection, a_id: i64, b_id: i64) -> Result<bool> {
    if a_id == b_id {
        return Err(Error::InvalidInput("pick two different entries".into()));
    }
    ensure_not_pushed(conn, a_id)?;
    ensure_not_pushed(conn, b_id)?;
    let a = entry_facts(conn, a_id)?;
    ensure_linkable_opposite(&a)?;
    let b = entry_facts(conn, b_id)?;
    let same_company = a.company == b.company;
    validate_opposite(conn, a_id, &a, b_id, same_company)?;
    Ok(same_company)
}

/// Validate that `partner_id` is a legitimate opposite of `entry_id` for a
/// contra (`same_company`) or fund transfer.
fn validate_opposite(conn: &Connection, entry_id: i64, f: &EntryFacts, partner_id: i64, same_company: bool) -> Result<EntryFacts> {
    let p = entry_facts(conn, partner_id)?;
    ensure_linkable_opposite(&p)?;
    if p.amount != f.amount {
        return Err(Error::InvalidInput("the opposite entry must have the same amount".into()));
    }
    if days_apart(&p.date, &f.date)? > MANUAL_LINK_MAX_DAYS {
        return Err(Error::InvalidInput(format!(
            "the opposite entry must be dated within {MANUAL_LINK_MAX_DAYS} days (a card payment can show up a day later)"
        )));
    }
    // Opposite locked side: one is a deposit (debit-locked), the other a
    // withdrawal (credit-locked).
    let opposite = (f.debit_locked && p.credit_locked) || (f.credit_locked && p.debit_locked);
    if !opposite {
        return Err(Error::InvalidInput("the opposite entry must be on the opposite side (one deposit, one withdrawal)".into()));
    }
    if bank_guid_of(conn, partner_id)? == bank_guid_of(conn, entry_id)? {
        return Err(Error::InvalidInput("the opposite entry must be in another bank account".into()));
    }
    if same_company && p.company != f.company {
        return Err(Error::InvalidInput("a contra must be between accounts of the same company".into()));
    }
    if !same_company && p.company == f.company {
        return Err(Error::InvalidInput("a fund transfer must be between different companies".into()));
    }
    Ok(p)
}

/// True if `guid` names a Family Loans / Add-on Cards (linkable) ledger.
fn ledger_is_linkable(conn: &Connection, guid: &str) -> Result<bool> {
    let lg: Option<Option<String>> = conn
        .query_row("SELECT link_group FROM tally_ledgers WHERE guid = ?1", [guid], |r| r.get(0))
        .optional()?;
    Ok(matches!(lg, Some(Some(_))))
}

/// Which side of an entry carries the linked family-loan/add-on (pair) ledger:
/// `Some(true)` = debit, `Some(false)` = credit, `None` = neither. Used to tell
/// a cross-posting mirror's pair side (locked-equivalent) from its external head
/// now that both of its sides are left unlocked.
fn pair_side_is_debit(conn: &Connection, entry_id: i64) -> Result<Option<bool>> {
    let (dg, cg): (Option<String>, Option<String>) = conn.query_row(
        "SELECT debit_ledger_guid, credit_ledger_guid FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(g) = dg.as_deref() {
        if ledger_is_linkable(conn, g)? {
            return Ok(Some(true));
        }
    }
    if let Some(g) = cg.as_deref() {
        if ledger_is_linkable(conn, g)? {
            return Ok(Some(false));
        }
    }
    Ok(None)
}

/// Set (or clear, with `None`) the open (editable) side's ledger. Low-level —
/// callers enforce their own type rules. Clearing reverts status to incomplete.
/// When exactly one side is locked the open side is the other; when **neither**
/// is locked (a cross-posting mirror: linked-pair side + external head) the open
/// side is the external one — i.e. not the side holding the pair ledger.
fn set_open_side(conn: &Connection, entry_id: i64, ledger: Option<(&str, &str)>) -> Result<()> {
    let (debit_locked, credit_locked): (bool, bool) = conn.query_row(
        "SELECT debit_locked, credit_locked FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)? != 0)),
    )?;
    if debit_locked && credit_locked {
        return Err(Error::InvalidInput("both ledgers are locked — nothing open to set".into()));
    }
    let (guid, name) = match ledger {
        Some((g, n)) => (Some(g), Some(n)),
        None => (None, None),
    };
    let set_debit = if credit_locked {
        true
    } else if debit_locked {
        false
    } else {
        // Both unlocked: the external (open) side is the one NOT holding the pair.
        matches!(pair_side_is_debit(conn, entry_id)?, Some(false))
    };
    // status becomes valid only when both sides carry a ledger.
    let sql = if set_debit {
        "UPDATE ledger_entries SET debit_ledger_guid = ?2, debit_ledger_name = ?3,
             status = CASE WHEN ?2 IS NOT NULL AND credit_ledger_guid IS NOT NULL
                           THEN 'valid' ELSE 'incomplete' END
         WHERE id = ?1"
    } else {
        "UPDATE ledger_entries SET credit_ledger_guid = ?2, credit_ledger_name = ?3,
             status = CASE WHEN ?2 IS NOT NULL AND debit_ledger_guid IS NOT NULL
                           THEN 'valid' ELSE 'incomplete' END
         WHERE id = ?1"
    };
    conn.execute(sql, params![entry_id, guid, name])?;
    Ok(())
}

/// The two ledgers of an intercompany link, as `(company, guid, name)` pairs.
pub(crate) type LinkSide = (String, String, String);
fn intercompany_link_sides(conn: &Connection, link_id: i64) -> Result<(LinkSide, LinkSide)> {
    conn.query_row(
        "SELECT company_a, ledger_a_guid, ledger_a_name,
                company_b, ledger_b_guid, ledger_b_name
         FROM intercompany_links WHERE id = ?1",
        [link_id],
        |r| {
            Ok((
                (r.get(0)?, r.get(1)?, r.get(2)?),
                (r.get(3)?, r.get(4)?, r.get(5)?),
            ))
        },
    )
    .optional()?
    .ok_or_else(|| Error::InvalidInput("intercompany link not found".into()))
}

/// The link half belonging to `company`, and the other half. Errors if the
/// link does not touch `company`.
pub(crate) fn link_half_for(conn: &Connection, link_id: i64, company: &str) -> Result<(LinkSide, LinkSide)> {
    let (a, b) = intercompany_link_sides(conn, link_id)?;
    if a.0 == company {
        Ok((a, b))
    } else if b.0 == company {
        Ok((b, a))
    } else {
        Err(Error::InvalidInput(format!("the chosen linked pair does not include company '{company}'")))
    }
}

/// Set both transfer entries' open sides from an intercompany link (each side's
/// own half). Used on conversion and when the pair is later changed.
fn apply_transfer_pair(conn: &Connection, entry_id: i64, partner_id: i64, link_id: i64) -> Result<()> {
    let e = entry_facts(conn, entry_id)?;
    let p = entry_facts(conn, partner_id)?;
    let (own, _) = link_half_for(conn, link_id, &e.company)?;
    let (p_own, _) = link_half_for(conn, link_id, &p.company)?;
    set_open_side(conn, entry_id, Some((&own.1, &own.2)))?;
    set_open_side(conn, partner_id, Some((&p_own.1, &p_own.2)))?;
    Ok(())
}

/// Convert a normal entry to a **contra** with the chosen same-company opposite.
pub fn convert_to_contra(conn: &mut Connection, entry_id: i64, partner_id: i64, comment: &str) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    ensure_not_pushed(conn, partner_id)?;
    let f = entry_facts(conn, entry_id)?;
    ensure_convertible(&f)?;
    validate_opposite(conn, entry_id, &f, partner_id, true)?;
    release_waiting(conn, partner_id)?;
    // merge_contra locks both sides, supersedes the partner, consumes signatures.
    merge_contra(conn, entry_id, partner_id, comment)
}

/// Convert a normal entry to a **fund transfer** with the chosen other-company
/// opposite, setting each side's open ledger from the linked pair.
pub fn convert_to_transfer(conn: &mut Connection, entry_id: i64, partner_id: i64, link_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    ensure_not_pushed(conn, partner_id)?;
    let f = entry_facts(conn, entry_id)?;
    ensure_convertible(&f)?;
    let p = validate_opposite(conn, entry_id, &f, partner_id, false)?;
    // The link must connect exactly these two companies.
    link_half_for(conn, link_id, &f.company)?;
    link_half_for(conn, link_id, &p.company)?;
    release_waiting(conn, partner_id)?;
    let tx = conn.transaction()?;
    link_fund_transfer_tx(&tx, entry_id, partner_id)?;
    apply_transfer_pair(&tx, entry_id, partner_id, link_id)?;
    delete_signatures_for_entry(&tx, entry_id)?;
    delete_signatures_for_entry(&tx, partner_id)?;
    tx.commit()?;
    Ok(())
}

/// Re-resolve both sides of a linked transfer or cross-posting from a new pair
/// (the "change the linked-side ledger on one entry, it changes on the other"
/// rule). `link_id` must touch the relevant companies.
pub fn set_transfer_pair(conn: &Connection, entry_id: i64, link_id: i64) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    // A savepoint (not a transaction) so this also works inside the caller's
    // transaction — the classifier re-runs it from the mobile matching path.
    conn.execute_batch("SAVEPOINT set_transfer_pair")?;
    let r = set_transfer_pair_inner(conn, entry_id, link_id);
    match &r {
        Ok(()) => conn.execute_batch("RELEASE set_transfer_pair")?,
        Err(_) => {
            let _ = conn.execute_batch("ROLLBACK TO set_transfer_pair; RELEASE set_transfer_pair");
        }
    }
    r
}

fn set_transfer_pair_inner(conn: &Connection, entry_id: i64, link_id: i64) -> Result<()> {
    let f = entry_facts(conn, entry_id)?;
    let partner: Option<i64> = conn.query_row(
        "SELECT COALESCE(fund_transfer_partner_id, cross_post_partner_id)
         FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| r.get(0),
    )?;
    let Some(partner_id) = partner else {
        return Err(Error::InvalidInput("entry is not a linked transfer or cross-posting".into()));
    };
    // For cross-posting the mirror's external head stays as is — re-resolving
    // only touches the family-loan/add-on pair (both sides of the mirror are
    // unlocked, so the pair side is found by its linkable ledger).
    if f.cross_post_status == "posted" {
        let (source_id, mirror_id) = cross_post_pair(conn, entry_id)?;
        let src = entry_facts(conn, source_id)?;
        let (own, other) = link_half_for(conn, link_id, &src.company)?;
        set_open_side(conn, source_id, Some((&own.1, &own.2)))?;
        set_pair_ledger(conn, mirror_id, &other.1, &other.2)?;
        return Ok(());
    }
    apply_transfer_pair(conn, entry_id, partner_id, link_id)
}

/// The (source_id, mirror_id) of a cross-posting, given either side.
fn cross_post_pair(conn: &Connection, entry_id: i64) -> Result<(i64, i64)> {
    let f = entry_facts(conn, entry_id)?;
    let partner: i64 = conn.query_row(
        "SELECT cross_post_partner_id FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| r.get(0),
    )?;
    Ok(if f.is_mirror { (partner, entry_id) } else { (entry_id, partner) })
}

/// Replace an entry's linked family-loan/add-on (pair) side ledger, keeping it
/// on whichever side currently holds the pair (found by linkable group).
fn set_pair_ledger(conn: &Connection, entry_id: i64, guid: &str, name: &str) -> Result<()> {
    let on_debit = pair_side_is_debit(conn, entry_id)?
        .ok_or_else(|| Error::InvalidInput("entry has no linked-pair ledger to change".into()))?;
    let sql = if on_debit {
        "UPDATE ledger_entries SET debit_ledger_guid = ?2, debit_ledger_name = ?3 WHERE id = ?1"
    } else {
        "UPDATE ledger_entries SET credit_ledger_guid = ?2, credit_ledger_name = ?3 WHERE id = ?1"
    };
    conn.execute(sql, params![entry_id, guid, name])?;
    Ok(())
}

/// A synthetic, per-company statement that holds generated (mirror) entries, so
/// they satisfy the `statement_id` FK and carry a company like any other row.
pub(crate) fn get_or_create_generated_statement(conn: &Connection, company: &str) -> Result<i64> {
    let hash = format!("__generated__:{company}");
    if let Some(id) = conn
        .query_row("SELECT id FROM statements WHERE file_hash = ?1", [&hash], |r| r.get::<_, i64>(0))
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid)
         VALUES ('Cross-postings (generated)', ?1, ?2, '')",
        params![hash, company],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Convert a normal entry to a **cross-posting**: book it under another company.
/// The paying entry's open side becomes its half of the linked pair; a generated
/// mirror entry is created in the cross-posted company (locked side = the pair's
/// other half, open side = the chosen external ledger; narration copied).
pub fn convert_to_cross_posting(
    conn: &mut Connection,
    entry_id: i64,
    link_id: i64,
    ext_guid: &str,
    ext_name: &str,
) -> Result<()> {
    ensure_not_pushed(conn, entry_id)?;
    let f = entry_facts(conn, entry_id)?;
    ensure_convertible(&f)?;
    let (own, other) = link_half_for(conn, link_id, &f.company)?;
    let other_company = other.0.clone();
    // The external ledger must belong to the cross-posted company and be a
    // genuine external head (not bank / family-loan / add-on).
    if !ledger_is_external(conn, ext_guid, &other_company)? {
        return Err(Error::InvalidInput(
            "the cross-posting head must be an external ledger in the cross-posted company".into(),
        ));
    }
    let narration: String = conn.query_row(
        "SELECT narration FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| r.get(0),
    )?;
    let tx = conn.transaction()?;
    // Paying side: open side = our half of the pair.
    set_open_side(&tx, entry_id, Some((&own.1, &own.2)))?;
    // Mirror: the family-loan (pair) side sits on the same side as the paying
    // bank (opposite the paying open side); the external head takes the other.
    // **Both sides are left unlocked** so the pair ledger is editable on the
    // mirror too (the pair side is told from the external by its linkable group).
    let stmt_id = get_or_create_generated_statement(&tx, &other_company)?;
    let fam_on_debit = f.debit_locked; // see cross-posting note above
    let (debit_guid, debit_name, credit_guid, credit_name) = if fam_on_debit {
        (other.1.as_str(), other.2.as_str(), ext_guid, ext_name)
    } else {
        (ext_guid, ext_name, other.1.as_str(), other.2.as_str())
    };
    tx.execute(
        "INSERT INTO ledger_entries
             (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
              debit_ledger_name, credit_ledger_name, debit_locked, credit_locked,
              amount, narration, status, dedupe_key, is_mirror, mirror_source_id,
              cross_post_status, cross_post_partner_id, metadata)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7, ?8, 'valid', ?9, 1, ?10,
                 'posted', ?10,
                 -- carry the source's original statement narration (the
                 -- push falls back to it when the narration is blank)
                 json_object('statementNarration',
                     (SELECT json_extract(metadata, '$.statementNarration')
                      FROM ledger_entries WHERE id = ?10)))",
        params![
            stmt_id,
            f.date,
            debit_guid,
            credit_guid,
            debit_name,
            credit_name,
            f.amount,
            narration,
            format!("XPOST|{entry_id}"),
            entry_id,
        ],
    )?;
    let mirror_id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE ledger_entries SET cross_post_status = 'posted', cross_post_partner_id = ?2 WHERE id = ?1",
        params![entry_id, mirror_id],
    )?;
    delete_signatures_for_entry(&tx, entry_id)?;
    tx.commit()?;
    Ok(())
}

/// True if `guid` is a ledger of `company` that is an external head — i.e. not
/// a bank/bank-OD ledger and not a Family Loans / Add-on Cards ledger.
pub(crate) fn ledger_is_external(conn: &Connection, guid: &str, company: &str) -> Result<bool> {
    let row: Option<(bool, Option<String>, bool)> = conn
        .query_row(
            "SELECT is_bank, link_group, is_cash FROM tally_ledgers WHERE guid = ?1 AND company = ?2",
            params![guid, company],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?;
    // External = not bank/bank-OD, not linkable (Family Loans / Add-on Cards),
    // and not cash (cash is a contra counterpart, never an external head).
    Ok(matches!(row, Some((false, None, false))))
}

/// Undo a cross-posting: reopen the source entry's pair side and delete the
/// generated mirror.
fn undo_cross_posting(conn: &mut Connection, entry_id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    undo_cross_posting_tx(&tx, entry_id)?;
    tx.commit()?;
    Ok(())
}

/// The cross-posting undo itself, runnable inside an existing transaction.
fn undo_cross_posting_tx(tx: &Connection, entry_id: i64) -> Result<()> {
    let (source_id, mirror_id) = cross_post_pair(tx, entry_id)?;
    set_open_side(tx, source_id, None)?;
    tx.execute(
        "UPDATE ledger_entries SET cross_post_status = 'none', cross_post_partner_id = NULL,
             status = 'incomplete'
         WHERE id = ?1",
        [source_id],
    )?;
    tx.execute("DELETE FROM ledger_entries WHERE id = ?1 AND is_mirror = 1", [mirror_id])?;
    delete_signatures_for_entry(tx, source_id)?;
    Ok(())
}

// --- Bulk actions (Day Book multi-select) ----------------------------------

/// A row's @mention fields (case-insensitive keys): statement headers -> raw
/// values, expense columns, plus built-ins (`date`, `amount`, `narration` =
/// the original statement narration).
pub(crate) fn narration_fields_for_entry(
    conn: &Connection,
    entry_id: i64,
) -> Result<std::collections::HashMap<String, String>> {
    let (meta_s, date, amount, headers_s): (String, String, i64, Option<String>) = conn.query_row(
        "SELECT e.metadata, e.entry_date, e.amount, s.raw_headers
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id WHERE e.id = ?1",
        [entry_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let meta: serde_json::Value = serde_json::from_str(&meta_s).unwrap_or_else(|_| serde_json::json!({}));
    let headers: Vec<String> =
        headers_s.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    let raw: Vec<String> = meta
        .get("raw")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default();

    let mut map = std::collections::HashMap::new();
    for (i, val) in raw.iter().enumerate() {
        if let Some(h) = headers.get(i) {
            map.insert(h.to_lowercase(), val.clone());
        }
    }
    for f in meta_fields_from_json(meta.get("expense").and_then(|e| e.get("columns"))) {
        map.insert(f.key.to_lowercase(), f.value);
    }
    map.insert("date".into(), date);
    map.insert("amount".into(), format!("{}.{:02}", amount / 100, (amount % 100).abs()));
    if let Some(sn) = meta.get("statementNarration").and_then(|v| v.as_str()) {
        map.insert("narration".into(), sn.to_string());
    }
    Ok(map)
}

// --- Expense report matching & enrichment ----------------------------------

/// Who is asking for candidates: the two matchers have different notions of
/// "free".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchFor {
    /// An expense report: skips any entry that already carries
    /// `metadata.expense` and anything a mobile txn is linked to.
    ExpenseReport,
    /// A mobile txn: skips pushed entries (and those whose transfer partner is
    /// pushed), mirrors, entries owned by an expense report
    /// (`metadata.expense` not written by mobile) and a side already linked
    /// from another mobile txn. A merged contra offers **both** of its bank
    /// sides, so the second SMS of an own-account transfer can link to it.
    Mobile,
}

/// Active statement entries whose locked bank side is one of `ledger_guids` —
/// the candidates an expense row can match (by account + date + amount).
/// Entries another expense report already enriched are left out, and the
/// narration offered for the particulars tie-break falls back to the preserved
/// statement narration (the editable one defaults to blank).
pub fn active_entries_for_match(conn: &Connection, ledger_guids: &[String]) -> Result<Vec<Candidate>> {
    Ok(entries_for_match(conn, ledger_guids, None, MatchFor::ExpenseReport)?
        .into_iter()
        .map(|c| c.entry)
        .collect())
}

/// Free statement entries on the given ledgers, optionally within an inclusive
/// date range, filtered in SQL for the asker (see [`MatchFor`]).
pub fn entries_for_match(
    conn: &Connection,
    ledger_guids: &[String],
    range: Option<(chrono::NaiveDate, chrono::NaiveDate)>,
    for_: MatchFor,
) -> Result<Vec<MatchCandidate>> {
    if ledger_guids.is_empty() {
        return Ok(Vec::new());
    }
    let guids = serde_json::to_string(ledger_guids).unwrap_or_else(|_| "[]".into());
    let (from, to) = match range {
        Some((a, b)) => (Some(a.format("%Y-%m-%d").to_string()), Some(b.format("%Y-%m-%d").to_string())),
        None => (None, None),
    };
    const COLS: &str = "e.id, e.entry_date, e.amount,
                COALESCE(NULLIF(e.narration, ''), json_extract(e.metadata, '$.statementNarration'), ''),
                {GUID}, {DEP}, e.metadata, e.txn_ref";
    const COMMON: &str = "e.deleted = 0 AND ({SIDE})
           AND ({GUID}) IN (SELECT value FROM json_each(?1))
           AND (?2 IS NULL OR e.entry_date BETWEEN ?2 AND ?3)";
    let sql = match for_ {
        MatchFor::ExpenseReport => format!(
            "SELECT {cols} FROM ledger_entries e
             WHERE {common}
               AND json_extract(e.metadata, '$.expense') IS NULL
               AND NOT EXISTS (SELECT 1 FROM mobile_txns m
                                WHERE m.matched_entry_id = e.id AND m.status = 'matched')",
            cols = COLS
                .replace("{GUID}", "CASE WHEN e.debit_locked = 1 THEN e.debit_ledger_guid ELSE e.credit_ledger_guid END")
                .replace("{DEP}", "e.debit_locked"),
            common = COMMON
                .replace("{SIDE}", "e.debit_locked = 1 OR e.credit_locked = 1")
                .replace("{GUID}", "CASE WHEN e.debit_locked = 1 THEN e.debit_ledger_guid ELSE e.credit_ledger_guid END"),
        ),
        MatchFor::Mobile => {
            let side = |guid: &str, dep: &str, locked: &str| {
                format!(
                    "SELECT {cols} FROM ledger_entries e
                     WHERE {common}
                       AND e.is_mirror = 0 AND e.tally_voucher_id IS NULL
                       AND NOT EXISTS (SELECT 1 FROM ledger_entries p WHERE p.tally_voucher_id IS NOT NULL
                                        AND p.id IN (e.contra_partner_id, e.fund_transfer_partner_id,
                                                     e.cross_post_partner_id))
                       AND (json_extract(e.metadata, '$.expense') IS NULL
                            OR json_extract(e.metadata, '$.expense.source') = 'mobile')
                       AND NOT EXISTS (SELECT 1 FROM mobile_txns m
                                        WHERE m.matched_entry_id = e.id AND m.status = 'matched'
                                          AND m.match_ledger_guid = {guid})",
                    cols = COLS.replace("{GUID}", guid).replace("{DEP}", dep),
                    common = COMMON.replace("{SIDE}", locked).replace("{GUID}", guid),
                )
            };
            format!(
                "{} UNION ALL {}",
                side("e.debit_ledger_guid", "1", "e.debit_locked = 1"),
                side("e.credit_ledger_guid", "0", "e.credit_locked = 1"),
            )
        }
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![guids, from, to], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, bool>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, date_s, amount, narration, guid, deposit, metadata, txn_ref) = row?;
        let Some(guid) = guid else { continue };
        let Ok(date) = chrono::NaiveDate::parse_from_str(&date_s, "%Y-%m-%d") else { continue };
        let (card_holder, card_holder_card) = holder_of_metadata(&metadata);
        let statement_narration = serde_json::from_str::<serde_json::Value>(&metadata)
            .ok()
            .and_then(|v| v.get("statementNarration").and_then(|x| x.as_str()).map(String::from))
            .filter(|s| !s.trim().is_empty());
        out.push(MatchCandidate {
            entry: Candidate { id, ledger_guid: guid, date, amount, deposit, narration, card_holder, card_holder_card },
            txn_ref: txn_ref.filter(|s| !s.trim().is_empty()),
            statement_narration,
        });
    }
    Ok(out)
}

/// Whether an expense file (by SHA-256) was already applied.
pub fn expense_import_exists(conn: &Connection, file_hash: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM expense_imports WHERE file_hash = ?1", [file_hash], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Apply a confirmed expense report: link each matched statement entry to its
/// expense row and enrich it with the expense facts (category / tags /
/// comment / columns under `metadata.expense`) — nothing else: the narration
/// and ledgers are decided on Classify Bank, which reads these as inputs.
/// Records the file in `expense_imports` (idempotency guard). Unmatched rows
/// are not sent here, so nothing is created — only existing entries enriched.
pub fn apply_expense_enrichment(
    conn: &mut Connection,
    args: &ConfirmExpenseArgs,
) -> Result<ExpenseApplyResult> {
    if args.file_hash.is_empty() {
        return Err(Error::InvalidInput("missing file hash; re-run the import".into()));
    }
    if expense_import_exists(conn, &args.file_hash)? {
        return Err(Error::InvalidInput(
            "this expense report was already applied (matching file hash)".into(),
        ));
    }

    let tx = conn.transaction()?;
    let mut enriched = 0usize;

    for row in &args.rows {
        // Skip silently if the entry vanished (deleted/merged since preview).
        let existing: Option<(i64, String)> = tx
            .query_row(
                "SELECT deleted, metadata FROM ledger_entries WHERE id = ?1",
                [row.matched_entry_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((deleted, metadata_json)) = existing else { continue };
        if deleted != 0 {
            continue;
        }

        // Merge the expense facts under metadata.expense (display + audit).
        let mut meta: serde_json::Value =
            serde_json::from_str(&metadata_json).unwrap_or_else(|_| serde_json::json!({}));
        if !meta.is_object() {
            meta = serde_json::json!({});
        }
        meta["expense"] = serde_json::json!({
            "category": row.category,
            "tags": row.tags,
            "comment": row.comment,
            "source": "expense-report",
            "fileHash": args.file_hash,
            "fileName": args.file_name,
            // Full original expense row (header -> value), preserved for the
            // expanded detail view and as @mention fields.
            "columns": row.columns,
        });
        tx.execute(
            "UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1",
            params![row.matched_entry_id, meta.to_string()],
        )?;
        enriched += 1;
    }

    tx.execute(
        "INSERT INTO expense_imports (file_name, file_hash, company, matched_count)
         VALUES (?1, ?2, ?3, ?4)",
        params![args.file_name, args.file_hash, args.company, enriched as i64],
    )?;
    tx.commit()?;

    Ok(ExpenseApplyResult { enriched })
}

// --- Push to Tally: status + chronological, resumable voucher creation ------

/// True (as a SQL fragment param) for an entry still tagged a *potential*
/// contra or fund transfer — these block a push until linked or converted.
const POTENTIAL_PREDICATE: &str =
    "(e.contra_status = 'potential' OR e.fund_transfer_status = 'potential')";

/// Format a cutoff date as the comparison string used in the queries below.
/// `None` becomes the empty string, which sorts before any real date so the
/// `?='' OR e.entry_date<=?` guard selects everything.
fn cutoff_param(cutoff: Option<chrono::NaiveDate>) -> String {
    cutoff.map(|d| d.to_string()).unwrap_or_default()
}

/// Whole-book push readiness, per bank account, up to an optional cutoff date.
/// Pure read; the command layer turns this into the home/summary screen and
/// uses `ready_to_push` to gate the Push button.
/// The closing balance printed on an account's latest imported statement:
/// the running balance of its last row in date order. Every row of the
/// statement counts (a skipped duplicate or a contra's superseded side is
/// still a printed row), and a statement listed newest-first is read from its
/// top. `None` when the statement carries no running balances.
pub fn statement_closing(conn: &Connection, bank_guid: &str) -> Result<Option<i64>> {
    let latest: Option<i64> = conn
        .query_row(
            "SELECT id FROM statements
             WHERE bank_ledger_guid = ?1 AND voided = 0
               AND file_hash NOT LIKE '__generated__:%'
             ORDER BY to_date DESC, id DESC LIMIT 1",
            [bank_guid],
            |r| r.get(0),
        )
        .optional()?;
    let Some(stmt_id) = latest else { return Ok(None) };
    let mut q = conn.prepare(
        "SELECT entry_date, running_balance FROM ledger_entries
         WHERE statement_id = ?1 AND is_mirror = 0 ORDER BY id",
    )?;
    let rows: Vec<(chrono::NaiveDate, Option<i64>)> = q
        .query_map([stmt_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else { return Ok(None) };
    let newest_first = first.0 > last.0;
    let last_day = rows.iter().map(|r| r.0).max();
    let on_last_day = rows.iter().filter(|r| Some(r.0) == last_day && r.1.is_some());
    Ok(if newest_first { on_last_day.map(|r| r.1).next() } else { on_last_day.map(|r| r.1).next_back() }.flatten())
}

pub fn push_summary(conn: &Connection, cutoff: Option<chrono::NaiveDate>) -> Result<PushSummary> {
    let cut = cutoff_param(cutoff);

    // Distinct real bank accounts (exclude synthetic cross-posting statements).
    let mut stmt = conn.prepare(
        "SELECT DISTINCT s.bank_ledger_guid, s.company FROM statements s
         WHERE s.file_hash NOT LIKE '__generated__:%' AND s.voided = 0
         ORDER BY s.company",
    )?;
    let accounts: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut out = Vec::with_capacity(accounts.len());
    let mut warnings = Vec::new();
    let (mut total_to_push, mut total_incomplete, mut total_potential) = (0i64, 0i64, 0i64);
    // Complete but not yet reviewed on Classify Bank: held back.
    let unreviewed = unreviewed_in_scope(conn, cutoff)?;
    let total_to_review = unreviewed.len() as i64;

    for (guid, company) in accounts {
        let (name, tally_closing, tally_balance_at) = conn
            .query_row(
                "SELECT name, closing_balance, fetched_at FROM tally_ledgers WHERE guid = ?1",
                [&guid],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<chrono::NaiveDateTime>>(2)?,
                    ))
                },
            )
            .optional()?
            .unwrap_or((guid.clone(), None, None));
        let account_tail = ledger_account_digits(conn, &guid)?
            .map(|d| d[d.len().saturating_sub(4)..].to_string());

        // Coverage: ranges across this account's imported statements.
        let (statement_from, statement_to, coverage_gaps) = account_coverage(conn, &guid)?;
        let confirmed_gaps = confirmed_gaps(conn, &guid)?;

        // Readiness counts over active, non-mirror, in-scope entries.
        let (total, already_pushed, potential, ready, incomplete) = conn.query_row(
            "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN e.tally_voucher_id IS NOT NULL THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN e.tally_voucher_id IS NULL AND P THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN e.tally_voucher_id IS NULL AND NOT P AND e.status = 'valid' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN e.tally_voucher_id IS NULL AND NOT P AND e.status <> 'valid' THEN 1 ELSE 0 END), 0)
             FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
             WHERE s.bank_ledger_guid = ?1 AND e.deleted = 0 AND e.is_mirror = 0
               AND (?2 = '' OR e.entry_date <= ?2)"
                .replace('P', POTENTIAL_PREDICATE)
                .as_str(),
            params![guid, cut],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )?;

        // The balance check: the latest statement's closing vs what Tally will
        // hold once every pending entry is pushed (today's book balance + the
        // net of the unpushed entries). Before a push the two raw balances
        // always differ by exactly the pending net, which is not a problem.
        let computed_closing = statement_closing(conn, &guid)?;
        let pending_net = net_pending(conn, &guid, None)?;
        let tally_balance = tally_closing.map(|b| -b);
        let tally_after_push = tally_balance.map(|b| b + pending_net);

        let covered_to_cutoff = match (cutoff, statement_to) {
            (Some(c), Some(to)) => to >= c,
            (Some(_), None) => false,
            (None, _) => true,
        };

        if !covered_to_cutoff {
            warnings.push(format!(
                "{company} / {name}: statements do not reach the selected date"
            ));
        }
        if !coverage_gaps.is_empty() {
            warnings.push(format!(
                "{company} / {name}: {} gap(s) between imported statements",
                coverage_gaps.len()
            ));
        }

        let to_review = unreviewed.iter().filter(|u| u.2.as_deref() == Some(guid.as_str())).count() as i64;
        let ready = ready - to_review;
        total_to_push += ready;
        total_incomplete += incomplete;
        total_potential += potential;

        out.push(PushAccountStatus {
            company,
            ledger_guid: guid,
            ledger_name: name,
            account_tail,
            statement_from,
            statement_to,
            coverage_gaps,
            confirmed_gaps,
            covered_to_cutoff,
            computed_closing,
            // Negated into the statement's sign convention.
            tally_closing_balance: tally_balance,
            pending_net,
            tally_after_push,
            tally_balance_at,
            total,
            ready,
            incomplete,
            potential,
            already_pushed,
            to_push: ready,
            to_review,
        });
    }

    // Cross-posting mirrors (loan -> external head, no bank side) live on
    // synthetic per-company statements, so they are not part of any bank
    // account above. They push as Journal vouchers; count the ready, unpushed
    // ones and fold them into the push total.
    let cross_posting_journals: i64 = conn.query_row(
        "SELECT COUNT(*) FROM ledger_entries e
         WHERE e.deleted = 0 AND e.is_mirror = 1 AND e.tally_voucher_id IS NULL
           AND e.status = 'valid'
           AND (?1 = '' OR e.entry_date <= ?1)",
        [&cut],
        |r| r.get(0),
    )?;
    let mirrors_to_review = unreviewed.iter().filter(|u| u.2.is_none()).count() as i64;
    let cross_posting_journals = cross_posting_journals - mirrors_to_review;
    total_to_push += cross_posting_journals;
    // A mirror whose external head was cleared can't push — and must block the
    // push, or the source would land in one company while the other company's
    // books silently miss the expense.
    let incomplete_mirrors: i64 = conn.query_row(
        "SELECT COUNT(*) FROM ledger_entries e
         WHERE e.deleted = 0 AND e.is_mirror = 1 AND e.tally_voucher_id IS NULL
           AND e.status <> 'valid'
           AND (?1 = '' OR e.entry_date <= ?1)",
        [&cut],
        |r| r.get(0),
    )?;
    if incomplete_mirrors > 0 {
        warnings.push(format!(
            "{incomplete_mirrors} cross-posting mirror entr(y/ies) have no external head — set it in the Day Book before pushing"
        ));
        total_incomplete += incomplete_mirrors;
    }

    // Per-company readiness: each company's books push on their own, so one
    // company's unresolved entries never hold back another's.
    let companies: Vec<PushCompanyStatus> = {
        let mut st = conn.prepare(
            &"SELECT s.company,
                    COALESCE(SUM(CASE WHEN NOT P AND e.status = 'valid' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN NOT P AND e.status <> 'valid' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN P THEN 1 ELSE 0 END), 0)
             FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
             WHERE e.deleted = 0 AND e.tally_voucher_id IS NULL
               AND (?1 = '' OR e.entry_date <= ?1)
             group by s.company order by s.company" // lowercase: 'P' is the placeholder
                .replace('P', POTENTIAL_PREDICATE),
        )?;
        let rows = st.query_map([&cut], |r| {
            let company: String = r.get(0)?;
            let (to_push, incomplete, potential): (i64, i64, i64) = (r.get(1)?, r.get(2)?, r.get(3)?);
            let to_review = unreviewed.iter().filter(|u| u.1 == company).count() as i64;
            let to_push = to_push - to_review;
            Ok(PushCompanyStatus {
                company,
                to_push,
                incomplete,
                potential,
                to_review,
                ready_to_push: incomplete + potential + to_review == 0 && to_push > 0,
            })
        })?;
        rows.collect::<std::result::Result<_, _>>()?
    };

    if total_to_review > 0 {
        warnings.push(format!(
            "{total_to_review} entr(y/ies) still to review on Classify Bank (Alt+B) — only reviewed entries push"
        ));
    }
    let total_blocked = total_incomplete + total_potential + total_to_review;
    let uncovered = cutoff.map(|c| uncovered_accounts(&out, c)).unwrap_or_default();
    Ok(PushSummary {
        cutoff,
        accounts: out,
        companies,
        total_to_push,
        total_blocked,
        total_incomplete,
        total_potential,
        total_to_review,
        cross_posting_journals,
        ready_to_push: total_blocked == 0 && total_to_push > 0,
        uncovered,
        warnings,
    })
}

/// Days a statement may stop before the cutoff, with nothing left to push in
/// the account, before the account counts as no longer in use (closed) and
/// drops out of the month-close check.
pub const DORMANT_DAYS: i64 = 92;

/// The month-close check (pure): every account whose statements don't cover
/// `cutoff` — they stop before it, or an unconfirmed gap overlaps the
/// cutoff's month (1st..cutoff). An account whose statements stopped more
/// than `DORMANT_DAYS` before, with nothing to push, is taken as closed.
pub fn uncovered_accounts(accounts: &[PushAccountStatus], cutoff: chrono::NaiveDate) -> Vec<UncoveredAccount> {
    use chrono::Datelike;
    let month_start = cutoff.with_day(1).unwrap_or(cutoff);
    let mut out = Vec::new();
    for a in accounts {
        let short = a.statement_to.map_or(true, |to| to < cutoff);
        let dormant = a.total - a.already_pushed <= 0
            && a.statement_to.map_or(true, |to| (cutoff - to).num_days() > DORMANT_DAYS);
        if dormant {
            continue;
        }
        // Missing days are after+1 ..= before-1.
        let gap = a
            .coverage_gaps
            .iter()
            .find(|g| g.after < cutoff && g.before > month_start)
            .cloned();
        if short || gap.is_some() {
            out.push(UncoveredAccount {
                company: a.company.clone(),
                ledger_guid: a.ledger_guid.clone(),
                ledger_name: a.ledger_name.clone(),
                account_tail: a.account_tail.clone(),
                covered_to: a.statement_to,
                gap,
            });
        }
    }
    out
}

/// In-scope entries (active, unpushed, valid, not a potential transfer, on/
/// before the cutoff — cross-posting mirrors included) that are **not fully
/// reviewed** on Classify Bank: `(id, company, bank ledger GUID; None for a
/// mirror)`. The review half of the push gate (`db::daybook::unreviewed`).
pub fn unreviewed_in_scope(
    conn: &Connection,
    cutoff: Option<chrono::NaiveDate>,
) -> Result<Vec<(i64, String, Option<String>)>> {
    let cut = cutoff_param(cutoff);
    let mut stmt = conn.prepare(
        "SELECT e.id, s.company, CASE WHEN e.is_mirror = 1 THEN NULL ELSE s.bank_ledger_guid END
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE e.deleted = 0 AND e.tally_voucher_id IS NULL AND e.status = 'valid'
           AND e.contra_status <> 'potential' AND e.fund_transfer_status <> 'potential'
           AND (?1 = '' OR e.entry_date <= ?1)",
    )?;
    let rows: Vec<(i64, String, Option<String>)> = stmt
        .query_map([&cut], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let pending = crate::db::daybook::unreviewed(conn, &ids)?;
    Ok(rows.into_iter().filter(|r| pending.contains(&r.0)).collect())
}

/// A statement's coverage: (from, to, opening balance, closing balance).
type StatementSpan = (chrono::NaiveDate, chrono::NaiveDate, Option<i64>, Option<i64>);

/// Coverage span + interior gaps for one bank account's imported statements.
/// A span the user confirmed had no transactions
/// (`statement_gap_confirmations`) counts as covered, so it is not a gap; it
/// never widens the span itself (from / to are the statements' own).
fn account_coverage(
    conn: &Connection,
    bank_guid: &str,
) -> Result<(Option<chrono::NaiveDate>, Option<chrono::NaiveDate>, Vec<DateGap>)> {
    use chrono::Duration;
    let mut stmt = conn.prepare(
        "SELECT from_date, to_date, opening_balance, closing_balance FROM statements
         WHERE bank_ledger_guid = ?1 AND file_hash NOT LIKE '__generated__:%' AND voided = 0
           AND from_date IS NOT NULL AND to_date IS NOT NULL
         ORDER BY from_date, to_date",
    )?;
    let statements: Vec<StatementSpan> = stmt
        .query_map([bank_guid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    if statements.is_empty() {
        return Ok((None, None, Vec::new()));
    }

    let from = statements.iter().map(|r| r.0).min();
    let to = statements.iter().map(|r| r.1).max();

    // Confirmed-empty spans: the days strictly between `after` and `before`.
    let confirmed: Vec<(chrono::NaiveDate, chrono::NaiveDate)> = confirmed_gaps(conn, bank_guid)?
        .into_iter()
        .filter_map(|g| {
            let (f, t) = (g.after + Duration::days(1), g.before - Duration::days(1));
            (f <= t).then_some((f, t))
        })
        .collect();

    Ok((from, to, coverage_gaps(&statements, &confirmed)))
}

/// Interior gaps of `statements` (sorted by from date) once the `confirmed`
/// spans count as covered. Pure, for testing.
fn coverage_gaps(
    statements: &[StatementSpan],
    confirmed: &[(chrono::NaiveDate, chrono::NaiveDate)],
) -> Vec<DateGap> {
    // Each span + whether it is a statement (a confirmed span has no balances).
    let mut ranges: Vec<(StatementSpan, bool)> = statements
        .iter()
        .map(|r| (*r, true))
        .chain(confirmed.iter().map(|c| ((c.0, c.1, None, None), false)))
        .collect();
    ranges.sort_by_key(|r| (r.0 .0, r.0 .1));

    // Walk the sorted ranges tracking the furthest covered date; a later
    // range starting more than a day after that leaves a gap. Gaps before the
    // first statement or after the last one aren't interior.
    let first_statement = statements.iter().map(|r| r.0).min();
    let last_statement = statements.iter().map(|r| r.1).max();
    let mut gaps = Vec::new();
    let mut covered_to: Option<chrono::NaiveDate> = None;
    let mut closing: Option<i64> = None;
    for ((f, t, opening, close), is_statement) in ranges {
        if Some(f) > last_statement || Some(t) < first_statement {
            continue;
        }
        if let Some(c) = covered_to {
            if f > c + chrono::Duration::days(1) {
                gaps.push(DateGap {
                    after: c,
                    before: f,
                    closing_before: closing,
                    opening_after: if is_statement { opening } else { None },
                });
            }
        }
        if covered_to.map_or(true, |c| t >= c) {
            covered_to = Some(t);
            closing = if is_statement { close } else { None };
        }
    }
    gaps
}

/// The gaps of one bank account the user confirmed had no transactions.
pub fn confirmed_gaps(conn: &Connection, bank_guid: &str) -> Result<Vec<crate::models::ConfirmedGap>> {
    let mut stmt = conn.prepare(
        "SELECT id, after_date, before_date, comment, confirmed_at FROM statement_gap_confirmations
         WHERE bank_ledger_guid = ?1 ORDER BY after_date",
    )?;
    let rows = stmt
        .query_map([bank_guid], |r| {
            Ok(crate::models::ConfirmedGap {
                id: r.get(0)?,
                after: r.get(1)?,
                before: r.get(2)?,
                comment: r.get(3)?,
                confirmed_at: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Confirm that a current coverage gap of a bank account had no
/// transactions: it then counts as covered. Refused unless `after..before` is
/// exactly one of the account's gaps right now, or when an active entry of the
/// account is dated inside it.
pub fn confirm_statement_gap(
    conn: &Connection,
    bank_guid: &str,
    after: chrono::NaiveDate,
    before: chrono::NaiveDate,
    comment: &str,
) -> Result<i64> {
    let (_, _, gaps) = account_coverage(conn, bank_guid)?;
    if !gaps.iter().any(|g| g.after == after && g.before == before) {
        return Err(Error::InvalidInput(format!(
            "{after} → {before} is not a gap between this account's statements (any more) — reload and try again"
        )));
    }
    let inside: i64 = conn.query_row(
        "SELECT COUNT(*) FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE s.bank_ledger_guid = ?1 AND e.deleted = 0 AND e.is_mirror = 0
           AND e.entry_date > ?2 AND e.entry_date < ?3",
        params![bank_guid, after, before],
        |r| r.get(0),
    )?;
    if inside > 0 {
        return Err(Error::InvalidInput(format!(
            "{inside} entr{} of this account fall inside the gap — it isn't empty",
            if inside == 1 { "y" } else { "ies" }
        )));
    }
    conn.execute(
        "INSERT INTO statement_gap_confirmations (bank_ledger_guid, after_date, before_date, comment)
         VALUES (?1, ?2, ?3, ?4)",
        params![bank_guid, after, before, comment.trim()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Undo a gap confirmation: the span is a gap again (if still uncovered).
pub fn unconfirm_statement_gap(conn: &Connection, id: i64) -> Result<()> {
    let n = conn.execute("DELETE FROM statement_gap_confirmations WHERE id = ?1", [id])?;
    if n == 0 {
        return Err(Error::InvalidInput("That gap confirmation no longer exists".into()));
    }
    Ok(())
}

/// Active, in-scope entries blocking a push (open side unset — cross-posting
/// mirrors included — or still a potential transfer), as `(incomplete,
/// potential)`; the review half is `unreviewed_in_scope`. Defense-in-depth for the command, which refuses a push while
/// either is non-zero. `company` scopes it to one company's books (a mirror
/// belongs to the cross-posted company); `None` = every company.
pub fn push_blockers(
    conn: &Connection,
    cutoff: Option<chrono::NaiveDate>,
    company: Option<&str>,
) -> Result<(i64, i64)> {
    let cut = cutoff_param(cutoff);
    conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN NOT P AND e.status <> 'valid' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN P THEN 1 ELSE 0 END), 0)
         FROM ledger_entries e JOIN statements s ON s.id = e.statement_id
         WHERE e.deleted = 0 AND e.tally_voucher_id IS NULL
           AND (?1 = '' OR e.entry_date <= ?1)
           AND (?2 = '' OR s.company = ?2)"
            .replace('P', POTENTIAL_PREDICATE)
            .as_str(),
        params![cut, company.unwrap_or("")],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )
    .map_err(Into::into)
}

/// The entries to push, **chronologically ordered** (so Tally balances build up
/// in date order): active, not yet pushed, valid, not a potential transfer, on/
/// before the cutoff. Cross-posting mirror entries are included — they push as
/// Journal vouchers (loan vs external head, no bank side).
pub fn entries_to_push(
    conn: &Connection,
    cutoff: Option<chrono::NaiveDate>,
    company: Option<&str>,
) -> Result<Vec<LedgerEntryRow>> {
    let cut = cutoff_param(cutoff);
    let sql = format!(
        "SELECT {ENTRY_COLUMNS} FROM ledger_entries e
         WHERE e.deleted = 0 AND e.tally_voucher_id IS NULL
           AND e.status = 'valid'
           AND e.contra_status <> 'potential' AND e.fund_transfer_status <> 'potential'
           AND (?1 = '' OR e.entry_date <= ?1)
           AND (?2 = '' OR (SELECT company FROM statements WHERE id = e.statement_id) = ?2)
         ORDER BY e.entry_date ASC, e.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let raws = stmt
        .query_map(params![cut, company.unwrap_or("")], read_raw_entry)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // Only fully reviewed entries push (defense-in-depth for the gate).
    let ids: Vec<i64> = raws.iter().map(|r| r.base.id).collect();
    let pending = crate::db::daybook::unreviewed(conn, &ids)?;
    raws.into_iter()
        .filter(|r| !pending.contains(&r.base.id))
        .map(|raw| hydrate_entry(conn, raw))
        .collect()
}

/// Acknowledge a created voucher: stamp the entry so it is read-only and never
/// pushed again. Written immediately after each successful post, so a crash
/// mid-run never re-creates earlier vouchers.
pub fn mark_voucher_pushed(conn: &Connection, entry_id: i64, voucher_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE ledger_entries SET tally_voucher_id = ?2 WHERE id = ?1",
        params![entry_id, voucher_id],
    )?;
    // The phones learn the entry (and its partner) is now locked.
    crate::db::mobile::touch_linked(conn, entry_id)?;
    Ok(())
}

/// Record a voucher push attempt (request + response XML, success flag).
pub fn log_voucher(
    conn: &Connection,
    entry_id: i64,
    request_xml: &str,
    response_xml: Option<&str>,
    ok: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO voucher_log (entry_id, request_xml, response_xml, ok)
         VALUES (?1, ?2, ?3, ?4)",
        params![entry_id, request_xml, response_xml, ok as i64],
    )?;
    Ok(())
}

pub(crate) fn now() -> String {
    chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::models::{ConfirmRow, StatementBalances};
    use chrono::NaiveDate;

    pub(crate) fn row(amount: i64, particulars: &str, dedupe: &str) -> ConfirmRow {
        ConfirmRow {
            txn_date: NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            particulars: particulars.into(),
            amount,
            reference: None,
            running_balance: None,
            raw: vec![],
            card_holder: None,
            card_holder_card: None,
            dedupe_key: dedupe.into(),
            occurrence_index: 0,
            skip: false,
            comment: None,
            override_duplicate: false,
            transfer: None,
        }
    }

    /// A row carrying a contra/fund-transfer decision (counterpart account +
    /// optional already-known partner) for the auto-merge/signature tests.
    fn transfer(
        kind: &str,
        counterpart_guid: &str,
        counterpart_company: &str,
        partner_id: Option<i64>,
    ) -> crate::models::ConfirmTransfer {
        crate::models::ConfirmTransfer {
            kind: kind.into(),
            counterpart_guid: counterpart_guid.into(),
            counterpart_ledger: "Counterpart".into(),
            counterpart_company: counterpart_company.into(),
            partner_id,
            cleared: false,
        }
    }

    fn args(rows: Vec<ConfirmRow>) -> ConfirmImportArgs {
        bank_args("bank-guid-1", "HDFC Bank A/c", "hash-1", rows)
    }

    pub(crate) fn bank_args(guid: &str, name: &str, hash: &str, rows: Vec<ConfirmRow>) -> ConfirmImportArgs {
        ConfirmImportArgs {
            company: "Demo Co".into(),
            bank_ledger_guid: guid.into(),
            bank_ledger_name: name.into(),
            file_name: format!("{hash}.csv"),
            file_hash: hash.into(),
            entity: Some("3582".into()),
            entity_verified: true,
            balances: StatementBalances::default(),
            override_balance: false,
            override_comment: None,
            headers: Vec::new(),
            period_from: None,
            period_to: None,
            suggested_ledger_guid: None,
            sources_doc_id: None,
            rows,
        }
    }

    /// A cached ledger under `parent`; the bank / cash flags follow the parent.
    fn ledger(guid: &str, name: &str, parent: &str) -> crate::models::TallyLedger {
        crate::models::TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: Some(parent.into()),
            is_bank: parent.starts_with("Bank"),
            is_cash: parent == "Cash-in-Hand",
            ..Default::default()
        }
    }

    /// A bank ledger with an account number.
    fn bank(guid: &str, name: &str, acct: &str) -> crate::models::TallyLedger {
        crate::models::TallyLedger { bank_account_no: Some(acct.into()), ..ledger(guid, name, "Bank Accounts") }
    }

    fn cache_two_bank_ledgers(conn: &Connection) {
        crate::db::cache::upsert_ledgers(
            conn,
            "Demo Co",
            &[bank("bank-guid-1", "A Bank", "1000000001111"), bank("bank-guid-2", "B Bank", "2000000002222")],
        )
        .unwrap();
    }

    /// Cache an extra bank ledger in another company (for fund-transfer tests).
    fn cache_other_company_bank(conn: &Connection) {
        let od = crate::models::TallyLedger {
            bank_account_no: Some("9988776655443322".into()),
            ..ledger("co-b-od", "B OD A/c", "Bank OD A/c")
        };
        crate::db::cache::upsert_ledgers(conn, "Company B", &[od]).unwrap();
    }

    fn co_args(company: &str, guid: &str, name: &str, hash: &str, rows: Vec<ConfirmRow>) -> ConfirmImportArgs {
        ConfirmImportArgs { company: company.into(), ..bank_args(guid, name, hash, rows) }
    }

    /// A row carrying a transfer decision.
    fn row_t(amount: i64, particulars: &str, dedupe: &str, t: crate::models::ConfirmTransfer) -> ConfirmRow {
        ConfirmRow { transfer: Some(t), ..row(amount, particulars, dedupe) }
    }

    #[test]
    fn list_statements_counts_entries_and_reads_counterparty() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(
            &mut conn,
            &args(vec![row(-45_000, "UPI/DR/412345678/SWIGGY/YESB/swiggy@yesbank/Payment", "k1"), row(100, "X", "k2")]),
            &[],
        )
        .unwrap();
        conn.execute("UPDATE ledger_entries SET tally_voucher_id = 'V1' WHERE dedupe_key = 'k2'", []).unwrap();
        let list = list_statements(&conn).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].entries, list[0].pushed, list[0].deleted), (2, 1, 0));
        assert!(!list[0].voided);
        let id: i64 = conn.query_row("SELECT id FROM ledger_entries WHERE dedupe_key = 'k1'", [], |r| r.get(0)).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert!(e.counterparty.as_deref().unwrap_or("").to_lowercase().contains("swiggy"));
    }

    #[test]
    fn declared_period_sets_coverage() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let mut apr = args(vec![row(100, "X", "k1")]); // row dated 2026-05-01
        apr.period_from = Some(d(4, 1));
        apr.period_to = Some(d(4, 30));
        save_import(&mut conn, &apr, &[]).unwrap();
        // Widened to the kept row (outside the declared period).
        let (from, to, gaps) = account_coverage(&conn, "bank-guid-1").unwrap();
        assert_eq!((from, to), (Some(d(4, 1)), Some(d(5, 1))));
        assert!(gaps.is_empty());
    }

    #[test]
    fn confirmed_gap_counts_as_covered() {
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let stmts = vec![(d(4, 1), d(4, 30), Some(1_000), Some(5_000)), (d(6, 1), d(6, 30), Some(5_000), Some(9_000))];
        let gaps = coverage_gaps(&stmts, &[]);
        assert_eq!(gaps.len(), 1);
        assert_eq!((gaps[0].after, gaps[0].before), (d(4, 30), d(6, 1)));
        assert_eq!((gaps[0].closing_before, gaps[0].opening_after), (Some(5_000), Some(5_000)));
        // Confirmed May: no gap.
        assert!(coverage_gaps(&stmts, &[(d(5, 1), d(5, 31))]).is_empty());
        // A confirmation covering only part of it leaves the rest a gap.
        let rest = coverage_gaps(&stmts, &[(d(5, 1), d(5, 15))]);
        assert_eq!((rest[0].after, rest[0].before, rest[0].closing_before), (d(5, 15), d(6, 1), None));
        // A confirmation outside the statements doesn't widen anything.
        assert_eq!(coverage_gaps(&stmts, &[(d(8, 1), d(8, 31))]).len(), 1);
    }

    #[test]
    fn confirm_and_undo_a_statement_gap() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        let mut a = args(vec![row(100, "X", "k1")]); // dated 2026-05-01
        a.period_from = Some(d(4, 1));
        a.period_to = Some(d(5, 1));
        save_import(&mut conn, &a, &[]).unwrap();
        let mut b = args(vec![row(200, "Y", "k2")]);
        b.file_hash = "hash-2".into();
        b.period_from = Some(d(7, 1));
        b.period_to = Some(d(7, 31));
        b.rows[0].txn_date = d(7, 3);
        save_import(&mut conn, &b, &[]).unwrap();
        let (_, _, gaps) = account_coverage(&conn, "bank-guid-1").unwrap();
        assert_eq!((gaps[0].after, gaps[0].before), (d(5, 1), d(7, 1)));

        // Not exactly a current gap: refused.
        assert!(confirm_statement_gap(&conn, "bank-guid-1", d(5, 2), d(7, 1), "").is_err());
        let id = confirm_statement_gap(&conn, "bank-guid-1", d(5, 1), d(7, 1), "dormant").unwrap();
        assert!(account_coverage(&conn, "bank-guid-1").unwrap().2.is_empty());
        let summary = push_summary(&conn, None).unwrap();
        assert!(summary.accounts[0].coverage_gaps.is_empty());
        assert_eq!(summary.accounts[0].confirmed_gaps[0].comment, "dormant");
        // Already confirmed: no longer a gap to confirm.
        assert!(confirm_statement_gap(&conn, "bank-guid-1", d(5, 1), d(7, 1), "").is_err());

        unconfirm_statement_gap(&conn, id).unwrap();
        assert_eq!(account_coverage(&conn, "bank-guid-1").unwrap().2.len(), 1);
    }

    #[test]
    fn net_pending_excludes_pushed_entries() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(&mut conn, &args(vec![row(50_000, "DEP", "k1"), row(-20_000, "WD", "k2")]), &[])
            .unwrap();
        assert_eq!(net_pending(&conn, "bank-guid-1", None).unwrap(), 30_000);
        // Once pushed, the deposit is inside Tally's balance — not pending.
        conn.execute(
            "UPDATE ledger_entries SET tally_voucher_id = 'TALLYBRIDGE-1'
             WHERE json_extract(metadata,'$.statementNarration') = 'DEP'",
            [],
        )
        .unwrap();
        assert_eq!(net_pending(&conn, "bank-guid-1", None).unwrap(), -20_000);
        // Dated before a day: the 2026-05-01 entry is not before itself.
        let may1 = NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        assert_eq!(net_pending(&conn, "bank-guid-1", Some(may1)).unwrap(), 0);
        assert_eq!(net_pending(&conn, "bank-guid-1", may1.succ_opt()).unwrap(), -20_000);
    }

    #[test]
    fn bank_side_is_locked_and_the_open_side_is_set_and_cleared() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let r = save_import(
            &mut conn,
            &args(vec![row(50_000, "SALARY", "k1"), row(-20_000, "ATM", "k2")]),
            &[],
        )
        .unwrap();
        assert_eq!(r.saved, 2);

        // Deposit: the bank is the locked debit; the credit is open.
        let salary = get_entry(&conn, id_of(&conn, "SALARY")).unwrap().unwrap();
        assert_eq!(salary.debit_ledger_guid.as_deref(), Some("bank-guid-1"));
        assert!(salary.debit_locked && !salary.credit_locked);
        assert_eq!(salary.credit_ledger_guid, None);
        // Import starts the editable narration blank and keeps the original.
        assert_eq!(salary.narration, "");
        assert_eq!(salary.statement_narration.as_deref(), Some("SALARY"));
        set_counterpart(&conn, salary.id, "led-rev", "Some Income").unwrap();
        let salary = get_entry(&conn, salary.id).unwrap().unwrap();
        assert_eq!((salary.credit_ledger_guid.as_deref(), salary.status.as_str()), (Some("led-rev"), "valid"));

        // Withdrawal: the open side is the debit; clearing it reopens the entry.
        let atm = id_of(&conn, "ATM");
        set_counterpart(&conn, atm, "led-x", "Cash").unwrap();
        assert_eq!(get_entry(&conn, atm).unwrap().unwrap().status, "valid");
        clear_counterpart(&conn, atm).unwrap();
        let e = get_entry(&conn, atm).unwrap().unwrap();
        assert_eq!((e.status.as_str(), e.debit_ledger_guid), ("incomplete", None));
    }

    #[test]
    fn skipped_rows_are_soft_deleted_with_comment() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let mut rows = vec![row(100, "KEEP", "k1"), row(200, "SKIP", "k2")];
        rows[1].skip = true;
        rows[1].comment = Some("duplicate of January import".into());
        let r = save_import(&mut conn, &args(rows), &[]).unwrap();
        assert_eq!(r.saved, 1);
        assert_eq!(r.skipped, 1);
        let (deleted, comment): (i64, Option<String>) = conn
            .query_row(
                "SELECT deleted, deleted_comment FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration')='SKIP'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(comment.as_deref(), Some("duplicate of January import"));
    }

    #[test]
    fn push_balance_check_counts_unpushed_entries() {
        let mut conn = crate::db::open_in_memory().unwrap();
        // Tally holds ₹1,000 in the bank (a debit, so negative) before any push.
        let bank = crate::models::TallyLedger { closing_balance: Some(-100_000), ..ledger("bank-guid-1", "A Bank", "Bank Accounts") };
        crate::db::cache::upsert_ledgers(&conn, "Demo Co", &[bank]).unwrap();
        let with_bal = |amount, p: &str, k: &str, bal| ConfirmRow { running_balance: Some(bal), ..row(amount, p, k) };
        save_import(
            &mut conn,
            &bank_args(
                "bank-guid-1",
                "A Bank",
                "h-bal",
                vec![with_bal(50_000, "SALARY", "k1", 150_000), with_bal(-20_000, "RENT", "k2", 130_000)],
            ),
            &[],
        )
        .unwrap();

        // Before the push the raw balances differ by the pending net, but Tally
        // after the push lands exactly on the statement's closing.
        let a = &push_summary(&conn, None).unwrap().accounts[0];
        assert_eq!(a.computed_closing, Some(130_000));
        assert_eq!(a.tally_closing_balance, Some(100_000));
        assert_eq!(a.pending_net, 30_000);
        assert_eq!(a.tally_after_push, Some(130_000));

        // A cutoff before the last row doesn't move the check.
        let a = &push_summary(&conn, NaiveDate::from_ymd_opt(2026, 4, 30)).unwrap().accounts[0];
        assert_eq!((a.computed_closing, a.tally_after_push), (Some(130_000), Some(130_000)));

        // After the push Tally holds it all and nothing is pending.
        conn.execute("UPDATE ledger_entries SET tally_voucher_id = 'TALLYBRIDGE-' || id", []).unwrap();
        conn.execute("UPDATE tally_ledgers SET closing_balance = -130000 WHERE guid = 'bank-guid-1'", []).unwrap();
        let a = &push_summary(&conn, None).unwrap().accounts[0];
        assert_eq!((a.pending_net, a.tally_after_push), (0, Some(130_000)));
    }

    #[test]
    fn statement_closing_reads_a_newest_first_statement_from_the_top() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let on = |day, amount, p: &str, k: &str, bal| ConfirmRow {
            txn_date: NaiveDate::from_ymd_opt(2026, 5, day).unwrap(),
            running_balance: Some(bal),
            ..row(amount, p, k)
        };
        // Listed newest first: the closing is the top row.
        save_import(
            &mut conn,
            &args(vec![on(3, -20_000, "RENT", "k2", 130_000), on(1, 50_000, "SALARY", "k1", 150_000)]),
            &[],
        )
        .unwrap();
        assert_eq!(statement_closing(&conn, "bank-guid-1").unwrap(), Some(130_000));
        assert_eq!(statement_closing(&conn, "no-such-ledger").unwrap(), None);
    }

    #[test]
    fn month_close_names_accounts_short_of_the_cutoff() {
        use crate::models::DateGap;
        let d = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let acct = |guid: &str, to: Option<&str>, open: i64| PushAccountStatus {
            company: "c1".into(),
            ledger_guid: guid.into(),
            ledger_name: guid.into(),
            statement_to: to.map(d),
            total: open,
            ..Default::default()
        };
        let mut gapped = acct("gapped", Some("2026-11-30"), 0);
        gapped.coverage_gaps = vec![DateGap { after: d("2026-11-05"), before: d("2026-11-12"), closing_before: None, opening_after: None }];
        let mut old_gap = acct("old-gap", Some("2026-11-30"), 0);
        old_gap.coverage_gaps = vec![DateGap { after: d("2026-09-05"), before: d("2026-09-12"), closing_before: None, opening_after: None }];
        let accounts = vec![
            acct("covered", Some("2026-12-02"), 3),
            acct("short", Some("2026-11-17"), 0),
            gapped,
            old_gap,
            // Stopped long ago, nothing to push: a closed account.
            acct("closed", Some("2026-06-30"), 0),
            // Stopped long ago but still has entries to push: still counted.
            acct("stale", Some("2026-06-30"), 2),
        ];
        let out = uncovered_accounts(&accounts, d("2026-11-30"));
        let names: Vec<&str> = out.iter().map(|u| u.ledger_guid.as_str()).collect();
        assert_eq!(names, ["short", "gapped", "stale"]);
        assert_eq!(out[0].covered_to, Some(d("2026-11-17")));
        assert!(out[1].gap.is_some());
    }

    #[test]
    fn push_summary_gates_on_classification_then_lists_ready() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        save_import(
            &mut conn,
            &bank_args(
                "bank-guid-1",
                "A Bank",
                "h-push",
                vec![row(50_000, "SALARY", "k1"), row(-20_000, "RENT", "k2")],
            ),
            &[],
        )
        .unwrap();

        // Both entries are incomplete (open side unset) -> push is blocked.
        let s = push_summary(&conn, None).unwrap();
        assert_eq!(s.accounts.len(), 1);
        let a = &s.accounts[0];
        assert_eq!(a.total, 2);
        assert_eq!(a.incomplete, 2);
        assert_eq!(a.ready, 0);
        assert_eq!(s.total_blocked, 2);
        assert!(!s.ready_to_push);
        assert_eq!(push_blockers(&conn, None, None).unwrap(), (2, 0));
        assert!(entries_to_push(&conn, None, None).unwrap().is_empty());

        // Classify both open sides -> they become valid and ready to push.
        set_counterpart(&conn, id_of(&conn, "SALARY"), "exp-1", "Salary Income").unwrap();
        set_counterpart(&conn, id_of(&conn, "RENT"), "exp-2", "Rent").unwrap();

        // Complete but not reviewed on Classify Bank -> still held back.
        let s = push_summary(&conn, None).unwrap();
        assert_eq!((s.accounts[0].ready, s.accounts[0].to_review, s.total_to_review), (0, 2, 2));
        assert!(!s.ready_to_push);
        assert_eq!(unreviewed_in_scope(&conn, None).unwrap().len(), 2);
        assert!(entries_to_push(&conn, None, None).unwrap().is_empty());
        crate::db::daybook::review_all(&conn, id_of(&conn, "SALARY")).unwrap();
        crate::db::daybook::review_all(&conn, id_of(&conn, "RENT")).unwrap();

        let s = push_summary(&conn, None).unwrap();
        let a = &s.accounts[0];
        assert_eq!(a.ready, 2);
        assert_eq!(a.to_push, 2);
        assert_eq!(s.total_to_push, 2);
        assert!(s.ready_to_push);
        assert_eq!(push_blockers(&conn, None, None).unwrap(), (0, 0));

        // entries_to_push is chronological (RENT shares the date; ids tie-break).
        let to_push = entries_to_push(&conn, None, None).unwrap();
        assert_eq!(to_push.len(), 2);
        assert!(to_push.windows(2).all(|w| w[0].entry_date <= w[1].entry_date));

        // Acknowledge one as pushed -> it drops out and is counted as pushed.
        mark_voucher_pushed(&conn, to_push[0].id, "TALLYBRIDGE-x").unwrap();
        let s = push_summary(&conn, None).unwrap();
        assert_eq!(s.accounts[0].already_pushed, 1);
        assert_eq!(s.total_to_push, 1);
        assert_eq!(entries_to_push(&conn, None, None).unwrap().len(), 1);
    }

    #[test]
    fn override_reasons_surface_on_entry_and_detail() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A kept duplicate-override row, in a statement force-imported past a
        // severe balance mismatch.
        let mut a = bank_args(
            "bank-guid-1",
            "A Bank",
            "h-ovr",
            vec![ConfirmRow {
                override_duplicate: true,
                comment: Some("kept: genuinely a second payment".into()),
                ..row(-2_000, "SWIGGY", "k1")
            }],
        );
        a.override_balance = true;
        a.override_comment = Some("opening fixed in Tally afterwards".into());
        save_import(&mut conn, &a, &[]).unwrap();

        let id = id_of(&conn, "SWIGGY");
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert!(e.overridden, "the kept duplicate is a per-row override");
        assert!(e.statement_overridden, "its statement was balance-overridden");

        let d = entry_detail(&conn, id).unwrap().unwrap();
        assert_eq!(d.override_comment.as_deref(), Some("kept: genuinely a second payment"));
        assert!(d.statement_overridden);
        assert_eq!(d.statement_override_comment.as_deref(), Some("opening fixed in Tally afterwards"));
    }

    #[test]
    fn one_active_copy_per_identity_unless_overridden() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let key = "bank-guid-1|H|dup";
        save_import(&mut conn, &args(vec![row(100, "X", key)]), &[]).unwrap();
        // The preview sees the overlap through the account's active keys.
        assert!(active_dedupe_keys(&conn, "bank-guid-1").unwrap().contains_key(key));
        let mut a = args(vec![row(100, "X", key)]);
        a.file_hash = "hash-2".into();
        // Same active dedupe_key -> unique index violation.
        assert!(save_import(&mut conn, &a, &[]).is_err());
        // A duplicate kept on purpose imports active, without colliding.
        a.rows[0].override_duplicate = true;
        a.rows[0].comment = Some("genuinely a second payment".into());
        assert_eq!(save_import(&mut conn, &a, &[]).unwrap().saved, 1);
    }

    #[test]
    fn contra_partner_matched_across_accounts_on_the_same_amount() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);

        // Account B receives 5,000 from account ...1111 on 1 May.
        let mut b_in = row(50_000, "NEFT FROM A/C XXXX1111", "k-b");
        b_in.txn_date = NaiveDate::from_ymd_opt(2026, 5, 1).unwrap();
        save_import(&mut conn, &bank_args("bank-guid-2", "B Bank", "h-b", vec![b_in]), &[]).unwrap();

        // The opposite side: account A pays 5,000 to ...2222 the same day.
        let partner = find_contra_partner(
            &conn,
            "bank-guid-2",
            NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
            -50_000, // withdrawal from A
        )
        .unwrap();
        assert!(partner.is_some());
        assert_eq!(partner.unwrap().1, "B Bank");
        // A different amount is not the opposite side.
        let none = find_contra_partner(&conn, "bank-guid-2", NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(), -99_999)
            .unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn void_statement_undoes_links_and_releases_the_file() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        let a_out = row(-50_000, "TRANSFER OUT", "k-a");
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "h-a", vec![a_out]), &[]).unwrap();
        let b_in = row(50_000, "TRANSFER IN", "k-b");
        save_import(&mut conn, &bank_args("bank-guid-2", "B Bank", "h-b", vec![b_in]), &[]).unwrap();
        let id_of = |conn: &Connection, n: &str| -> i64 {
            conn.query_row(
                "SELECT id FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration') = ?1",
                [n],
                |r| r.get(0),
            )
            .unwrap()
        };
        let (a_id, b_id) = (id_of(&conn, "TRANSFER OUT"), id_of(&conn, "TRANSFER IN"));
        merge_contra(&mut conn, a_id, b_id, "same transfer").unwrap();
        let b_stmt: i64 =
            conn.query_row("SELECT statement_id FROM ledger_entries WHERE id = ?1", [b_id], |r| r.get(0)).unwrap();

        assert!(void_statement(&mut conn, b_stmt, " ").is_err(), "reason required");
        assert_eq!(void_statement(&mut conn, b_stmt, "wrong account").unwrap(), 1);

        // A's survivor no longer carries B's ledger and is open again.
        let (a_contra, a_status, a_debit): (String, String, Option<String>) = conn
            .query_row(
                "SELECT contra_status, status, debit_ledger_guid FROM ledger_entries WHERE id = ?1",
                [a_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((a_contra.as_str(), a_status.as_str(), a_debit), ("potential", "incomplete", None));
        let (b_deleted, b_comment): (i64, String) = conn
            .query_row("SELECT deleted, deleted_comment FROM ledger_entries WHERE id = ?1", [b_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(b_deleted, 1);
        assert!(b_comment.contains("wrong account"));
        // The same file can be imported again; the voided one drops out of coverage.
        assert_eq!(find_statement_by_hash(&conn, "h-b").unwrap(), None);
        assert_eq!(account_coverage(&conn, "bank-guid-2").unwrap().0, None);
        assert!(void_statement(&mut conn, b_stmt, "again").is_err());
    }

    #[test]
    fn void_statement_refuses_pushed_entries() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(&mut conn, &args(vec![row(100, "X", "k1")]), &[]).unwrap();
        let (id, stmt): (i64, i64) =
            conn.query_row("SELECT id, statement_id FROM ledger_entries", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        mark_voucher_pushed(&conn, id, "TALLYBRIDGE-1").unwrap();
        assert!(void_statement(&mut conn, stmt, "wrong account").is_err());
        let deleted: i64 = conn.query_row("SELECT deleted FROM ledger_entries WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(deleted, 0);
    }

    #[test]
    fn known_external_accounts_excludes_current_company() {
        let conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn); // both in "Demo Co"
        cache_other_company_bank(&conn);

        // From Demo Co's perspective, only Company B's account is external.
        let ext = known_external_accounts(&conn, "Demo Co").unwrap();
        assert_eq!(ext.len(), 1);
        assert_eq!(ext[0].ledger_guid, "co-b-od");
        assert_eq!(ext[0].company, "Company B");
        assert_eq!(ext[0].account_digits, "9988776655443322");

        // The full account number in the narration resolves to that account.
        let hits = crate::ingest::fund_transfer::referenced(
            "RTGS TO COMPANY B A/C 9988776655443322",
            &ext,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].ledger_guid, "co-b-od");
    }

    #[test]
    fn expected_opening_reverses_tally_book_sign() {
        // Tally stores a bank asset holding ₹993.60 as a debit balance: -993.60.
        // The statement shows +993.60 available, so the expected opening must
        // negate the book balance.
        assert_eq!(expected_opening(Some(-99_360), 0), Some(99_360));
        // A bank-OD you owe ₹5,000 is a credit (positive) balance in Tally;
        // the statement shows it as -5,000.
        assert_eq!(expected_opening(Some(500_000), 0), Some(-500_000));
        // Pending (not-yet-pushed) entries adjust it in statement sign.
        assert_eq!(expected_opening(Some(-99_360), 10_000), Some(109_360));
        assert_eq!(expected_opening(None, 5), None);
    }

    #[test]
    fn duplicate_file_hash_rejected() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(&mut conn, &args(vec![row(100, "X", "k1")]), &[]).unwrap();
        let mut a = args(vec![row(100, "X", "k2")]);
        assert!(save_import(&mut conn, &a, &[]).is_err()); // same hash
        a.file_hash = "hash-2".into();
        assert!(save_import(&mut conn, &a, &[]).is_ok());
    }

    fn sig_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM transfer_signatures", [], |r| r.get(0)).unwrap()
    }

    fn status_of(conn: &Connection, narration: &str) -> (String, String, i64) {
        conn.query_row(
            "SELECT contra_status, fund_transfer_status, deleted FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration') = ?1",
            [narration],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    #[test]
    fn signature_auto_merges_when_other_side_imported_later() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A pays B and names B; B not present yet -> a potential contra that
        // leaves a signature.
        let t = transfer("contra", "bank-guid-2", "Demo Co", None);
        let r = save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h-a", vec![row_t(-50_000, "TFR TO B", "k-a", t)]),
            &[],
        )
        .unwrap();
        assert_eq!((r.contra_flagged, r.merged), (1, 0));
        assert_eq!(sig_count(&conn), 1);
        assert_eq!(status_of(&conn, "TFR TO B").0, "potential");
        // B's deposit does NOT name A, yet the signature links them.
        let r = save_import(
            &mut conn,
            &bank_args("bank-guid-2", "B Bank", "h-b", vec![row(50_000, "NEFT CREDIT", "k-b")]),
            &[],
        )
        .unwrap();
        assert_eq!(r.merged, 1);
        // B is the survivor (merged), A is superseded + soft-deleted.
        assert_eq!(status_of(&conn, "NEFT CREDIT").0, "merged");
        let a = status_of(&conn, "TFR TO B");
        assert_eq!(a.0, "superseded");
        assert_eq!(a.2, 1);
        // Signature consumed; B carries the detection in metadata.
        assert_eq!(sig_count(&conn), 0);
        let b_id: i64 =
            conn.query_row("SELECT id FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration')='NEFT CREDIT'", [], |r| r.get(0)).unwrap();
        let det = get_entry(&conn, b_id).unwrap().unwrap().transfer_detection.unwrap();
        assert_eq!(det.kind, "contra");
        assert_eq!(det.counterpart_guid, "bank-guid-1");
    }

    #[test]
    fn narration_primary_avoids_cross_linking_lookalikes() {
        // A's withdrawal names B, but a look-alike (C named A, same date+amount)
        // has left a waiting signature for A. Narration must win: A links to B,
        // NOT to C (which the old signature-first path would have cross-linked).
        let mut conn = crate::db::open_in_memory().unwrap();
        crate::db::cache::upsert_ledgers(
            &conn,
            "Demo Co",
            &[
                bank("bank-guid-1", "A Bank", "1000000001111"),
                bank("bank-guid-2", "B Bank", "2000000002222"),
                bank("bank-guid-3", "C Bank", "3000000003333"),
            ],
        )
        .unwrap();

        // C's deposit names A; A absent → C is potential, leaves a signature.
        save_import(
            &mut conn,
            &bank_args(
                "bank-guid-3",
                "C Bank",
                "h-c",
                vec![row_t(50_000, "C DEP FROM A", "k-c", transfer("contra", "bank-guid-1", "Demo Co", None))],
            ),
            &[],
        )
        .unwrap();
        assert_eq!(status_of(&conn, "C DEP FROM A").0, "potential");

        // B's real deposit (does not name anyone).
        save_import(
            &mut conn,
            &bank_args("bank-guid-2", "B Bank", "h-b", vec![row(50_000, "B DEP", "k-b")]),
            &[],
        )
        .unwrap();

        // A's withdrawal names B → must link to B, not the C look-alike.
        let r = save_import(
            &mut conn,
            &bank_args(
                "bank-guid-1",
                "A Bank",
                "h-a",
                vec![row_t(-50_000, "A TO B", "k-a", transfer("contra", "bank-guid-2", "Demo Co", None))],
            ),
            &[],
        )
        .unwrap();
        assert_eq!(r.merged, 1);

        let a_id = id_of(&conn, "A TO B");
        let b_id = id_of(&conn, "B DEP");
        let c_id = id_of(&conn, "C DEP FROM A");
        let a_partner: Option<i64> = conn
            .query_row("SELECT contra_partner_id FROM ledger_entries WHERE id = ?1", [a_id], |r| r.get(0))
            .unwrap();
        assert_eq!(a_partner, Some(b_id), "A must link to B (named), not the C look-alike");
        assert_ne!(a_partner, Some(c_id));
        assert_eq!(status_of(&conn, "A TO B").0, "merged");
        // C is untouched: still potential, still holding its waiting signature.
        assert_eq!(status_of(&conn, "C DEP FROM A"), ("potential".into(), "none".into(), 0));
        assert_eq!(sig_count(&conn), 1);
    }

    #[test]
    fn preview_surfaces_waiting_signature_for_silent_side() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A names B and is imported first, leaving a signature.
        let t = transfer("contra", "bank-guid-2", "Demo Co", None);
        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h-a", vec![row_t(-50_000, "TFR TO B", "k-a", t)]),
            &[],
        )
        .unwrap();
        // B's deposit names nothing, but the preview lookup still finds A.
        let sp = find_signature_partner(&conn, "bank-guid-2", "2026-05-01", 50_000, "cr").unwrap();
        let sp = sp.expect("signature partner should be found from the silent side");
        assert_eq!(sp.kind, "contra");
        assert_eq!(sp.counterpart_guid, "bank-guid-1");
        assert_eq!(sp.counterpart_ledger, "A Bank");
        assert_eq!(sp.partner.ledger_name, "A Bank");
    }

    #[test]
    fn fund_transfer_links_both_entries_across_companies() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        cache_other_company_bank(&conn);
        // Demo Co's A pays Company B's OD account.
        let t = transfer("fundTransfer", "co-b-od", "Company B", None);
        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h-a", vec![row_t(-70_000, "RTGS TO COB", "k-a", t)]),
            &[],
        )
        .unwrap();
        assert_eq!(sig_count(&conn), 1);
        // Company B's deposit (no narration signal) links via the signature.
        let r = save_import(
            &mut conn,
            &co_args("Company B", "co-b-od", "B OD A/c", "h-b", vec![row(70_000, "FUND RECEIVED", "k-b")]),
            &[],
        )
        .unwrap();
        assert_eq!(r.merged, 1);
        // Both entries remain (different companies), cross-linked, not deleted.
        let a = status_of(&conn, "RTGS TO COB");
        let b = status_of(&conn, "FUND RECEIVED");
        assert_eq!(a.1, "linked");
        assert_eq!(a.2, 0);
        assert_eq!(b.1, "linked");
        assert_eq!(b.2, 0);
        assert_eq!(sig_count(&conn), 0);
    }

    #[test]
    fn clearing_tag_keeps_detection_and_drops_signature() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        let t = transfer("contra", "bank-guid-2", "Demo Co", None);
        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h-a", vec![row_t(-50_000, "TFR TO B", "k-a", t)]),
            &[],
        )
        .unwrap();
        let id: i64 =
            conn.query_row("SELECT id FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration')='TFR TO B'", [], |r| r.get(0)).unwrap();
        clear_transfer_tag(&mut conn, id).unwrap();
        // Tag gone, signature gone, but the detection stays (marked cleared).
        assert_eq!(status_of(&conn, "TFR TO B").0, "none");
        assert_eq!(sig_count(&conn), 0);
        let det = get_entry(&conn, id).unwrap().unwrap().transfer_detection.unwrap();
        assert!(det.cleared_by_user);
        assert_eq!(det.kind, "contra");
    }

    pub(crate) fn id_of(conn: &Connection, narration: &str) -> i64 {
        conn.query_row(
            "SELECT id FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration') = ?1 AND is_mirror = 0",
            [narration],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Seed a bank ledger plus a Cash-in-Hand ledger in one company (upsert
    /// replaces a company's ledgers wholesale).
    fn cache_bank_and_cash(conn: &Connection) {
        crate::db::cache::upsert_ledgers(
            conn,
            "Demo Co",
            &[bank("bank-guid-1", "A Bank", "1000000001111"), ledger("cash-1", "Cash", "Cash-in-Hand")],
        )
        .unwrap();
    }

    /// Seed a bank ledger plus two Cash-in-Hand ledgers in one company.
    fn cache_bank_and_two_cash(conn: &Connection) {
        crate::db::cache::upsert_ledgers(
            conn,
            "Demo Co",
            &[
                bank("bank-guid-1", "A Bank", "1000000001111"),
                ledger("cash-1", "Cash", "Cash-in-Hand"),
                ledger("cash-2", "Petty Cash", "Cash-in-Hand"),
            ],
        )
        .unwrap();
    }

    /// Import one withdrawal detected as a cash contra; returns its entry id.
    fn import_potential_cash(conn: &mut Connection, hash: &str) -> i64 {
        let t = crate::models::ConfirmTransfer {
            kind: "cashContra".into(),
            counterpart_guid: "cash-1".into(),
            counterpart_ledger: "Cash".into(),
            counterpart_company: "Demo Co".into(),
            partner_id: None,
            cleared: false,
        };
        save_import(
            conn,
            &bank_args("bank-guid-1", "A Bank", hash, vec![row_t(-30_000, "ATM WDL", "k-cash", t)]),
            &[],
        )
        .unwrap();
        id_of(conn, "ATM WDL")
    }

    #[test]
    fn cash_contra_confirm_single_ledger_auto_assigns_and_reverts() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_bank_and_cash(&conn);
        let cash = cash_ledgers_for_company(&conn, "Demo Co").unwrap();
        assert_eq!(cash, vec![("cash-1".into(), "Cash".into())]);
        assert_eq!(cash_ledger_for_company(&conn, "Demo Co").unwrap(), Some(("cash-1".into(), "Cash".into())));
        let id = import_potential_cash(&mut conn, "h-cash");

        // Detected → potential contra, no signature (nothing to wait for).
        assert_eq!(status_of(&conn, "ATM WDL").0, "potential");
        assert_eq!(sig_count(&conn), 0);

        // Confirm: shifts to a cash contra. With one cash ledger it auto-fills.
        // A withdrawal puts the bank on the (locked) credit side; the cash ledger
        // sits on the debit side, which stays **unlocked**.
        confirm_cash_contra(&conn, id).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert_eq!(e.contra_status, "cash");
        assert_eq!(e.entry_type, "contra");
        assert!(e.contra_partner.is_none());
        assert_eq!(e.debit_ledger_guid.as_deref(), Some("cash-1"));
        assert!(!e.debit_locked, "cash side must stay unlocked");
        assert!(e.credit_locked, "bank side stays locked");
        assert_eq!(e.status, "valid");

        // The cash side is editable inline (re-pick / clear via set/clear).
        clear_counterpart(&conn, id).unwrap();
        assert_eq!(get_entry(&conn, id).unwrap().unwrap().status, "incomplete");
        set_counterpart(&conn, id, "cash-1", "Cash").unwrap();
        assert_eq!(get_entry(&conn, id).unwrap().unwrap().status, "valid");

        // Revert: cash side cleared, becomes a normal incomplete entry; bank stays.
        clear_transfer_tag(&mut conn, id).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert_eq!(e.contra_status, "none");
        assert_eq!(e.entry_type, "normal");
        assert_eq!(e.debit_ledger_guid, None);
        assert!(!e.debit_locked && e.credit_locked);
        assert_eq!(e.status, "incomplete");
        assert!(get_entry(&conn, id).unwrap().unwrap().transfer_detection.unwrap().cleared_by_user);
    }

    #[test]
    fn cash_contra_confirm_multiple_ledgers_stays_blank() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_bank_and_two_cash(&conn);
        let id = import_potential_cash(&mut conn, "h-cash-multi");

        // Two cash ledgers → confirming leaves the cash side blank (incomplete);
        // the user must pick from the inline dropdown.
        confirm_cash_contra(&conn, id).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert_eq!(e.contra_status, "cash");
        assert_eq!(e.entry_type, "contra");
        assert_eq!(e.debit_ledger_guid, None);
        assert!(!e.debit_locked, "cash side stays unlocked for selection");
        assert_eq!(e.status, "incomplete");

        // Picking one inline completes it.
        set_counterpart(&conn, id, "cash-2", "Petty Cash").unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert_eq!(e.debit_ledger_guid.as_deref(), Some("cash-2"));
        assert_eq!(e.status, "valid");
    }

    #[test]
    fn convert_normal_entry_to_cash_contra() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_bank_and_cash(&conn);
        // A plain withdrawal with no detected transfer (an undetected cash txn).
        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h-norm", vec![row(-30_000, "SELF CASH", "k-norm")]),
            &[],
        )
        .unwrap();
        let id = id_of(&conn, "SELF CASH");
        assert_eq!(status_of(&conn, "SELF CASH").0, "none"); // normal

        // Manual conversion: straight to a cash contra (no potential stage), the
        // sole cash ledger auto-filled, cash side unlocked.
        convert_to_cash_contra(&conn, id).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert_eq!(e.entry_type, "contra");
        assert_eq!(e.contra_status, "cash");
        assert!(e.contra_partner.is_none());
        assert_eq!(e.debit_ledger_guid.as_deref(), Some("cash-1"));
        assert!(!e.debit_locked && e.credit_locked);
        assert_eq!(e.transfer_detection.unwrap().kind, "cashContra");
    }

    /// Two companies, each with a bank ledger + a Family Loans ledger (linked),
    /// plus an external expense ledger in Company B. Returns the link id.
    /// `upsert_ledgers` replaces a company's ledgers wholesale, so every ledger
    /// of a company must be seeded in one call.
    fn seed_intercompany(conn: &Connection) -> i64 {
        use crate::models::{LinkGroupKind, TallyLedger};
        let family = |guid: &str, name: &str| TallyLedger {
            link_group: Some(LinkGroupKind::FamilyLoan),
            ..ledger(guid, name, "Family Loans")
        };
        crate::db::cache::upsert_ledgers(
            conn,
            "Demo Co",
            &[ledger("bank-guid-1", "A Bank", "Bank Accounts"), family("fam-a", "Loan to B")],
        )
        .unwrap();
        crate::db::cache::upsert_ledgers(
            conn,
            "Company B",
            &[
                ledger("co-b-bank", "B Bank", "Bank Accounts"),
                family("fam-b", "Loan from A"),
                ledger("exp-b", "Office Expenses", "Indirect Expenses"),
            ],
        )
        .unwrap();
        crate::db::intercompany::insert(
            conn,
            &crate::models::IntercompanyLinkInput {
                company_a: "Demo Co".into(),
                ledger_a_guid: "fam-a".into(),
                ledger_a_name: "Loan to B".into(),
                company_b: "Company B".into(),
                ledger_b_guid: "fam-b".into(),
                ledger_b_name: "Loan from A".into(),
            },
            LinkGroupKind::FamilyLoan,
            LinkGroupKind::FamilyLoan,
            false,
        )
        .unwrap()
        .id
    }

    #[test]
    fn convert_to_contra_merges_same_company_opposite() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-50_000, "TFR TO B", "ka")]), &[]).unwrap();
        save_import(&mut conn, &bank_args("bank-guid-2", "B Bank", "hb", vec![row(50_000, "TFR FROM A", "kb")]), &[]).unwrap();
        let a = id_of(&conn, "TFR TO B");
        let b = id_of(&conn, "TFR FROM A");
        let cands = transfer_candidates(&conn, a, "contra").unwrap();
        assert_eq!(cands.iter().map(|c| c.id).collect::<Vec<_>>(), vec![b]);
        convert_to_contra(&mut conn, a, b, "same-company transfer").unwrap();
        assert_eq!(status_of(&conn, "TFR TO B").0, "merged");
        assert_eq!(get_entry(&conn, a).unwrap().unwrap().entry_type, "contra");
    }

    #[test]
    fn convert_to_transfer_links_and_sets_pair() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let link = seed_intercompany(&conn);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-50_000, "RTGS TO B", "ka")]), &[]).unwrap();
        save_import(&mut conn, &co_args("Company B", "co-b-bank", "B Bank", "hb", vec![row(50_000, "RTGS FROM A", "kb")]), &[]).unwrap();
        let a = id_of(&conn, "RTGS TO B");
        let b = id_of(&conn, "RTGS FROM A");
        // A same-company opposite must NOT appear for a fund transfer.
        assert_eq!(transfer_candidates(&conn, a, "fundTransfer").unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), vec![b]);
        convert_to_transfer(&mut conn, a, b, link).unwrap();
        let ra = get_entry(&conn, a).unwrap().unwrap();
        let rb = get_entry(&conn, b).unwrap().unwrap();
        assert_eq!(ra.fund_transfer_status, "linked");
        assert_eq!(ra.entry_type, "fundTransfer");
        // A withdrawal puts the bank on credit, so the open side is debit = fam-a.
        assert_eq!(ra.debit_ledger_guid.as_deref(), Some("fam-a"));
        // B deposit: bank on debit, open side credit = fam-b.
        assert_eq!(rb.credit_ledger_guid.as_deref(), Some("fam-b"));
    }

    #[test]
    fn convert_to_cross_posting_creates_mirror() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let link = seed_intercompany(&conn);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-30_000, "VENDOR PMT", "ka")]), &[]).unwrap();
        let a = id_of(&conn, "VENDOR PMT");
        convert_to_cross_posting(&mut conn, a, link, "exp-b", "Office Expenses").unwrap();
        let src = get_entry(&conn, a).unwrap().unwrap();
        assert_eq!(src.entry_type, "crossPosting");
        assert_eq!(src.cross_post_status, "posted");
        assert_eq!(src.debit_ledger_guid.as_deref(), Some("fam-a")); // paying open side
        // The mirror lives under Company B with the external head + fam-b.
        let page = query_entries(&conn, &q(vec![fc("type", "eq", "crossPosting"), fc("company", "eq", "Company B")])).unwrap();
        assert_eq!(page.total, 1);
        let m = &page.rows[0];
        assert!(m.is_mirror);
        // The mirror shares the source's (now-blank-by-default) narration.
        assert_eq!(m.narration, src.narration);
        assert_eq!(m.credit_ledger_guid.as_deref(), Some("fam-b")); // pair half
        assert_eq!(m.debit_ledger_guid.as_deref(), Some("exp-b")); // external head
        // The mirror is left fully unlocked, so its external head is editable
        // inline and its pair half (fam-b) is found by group, not a lock flag.
        assert!(!m.debit_locked && !m.credit_locked);
        let mid = m.id;

        // Editing the mirror's external head targets the external (non-pair)
        // side, leaving the pair half intact.
        set_counterpart(&conn, mid, "exp-b", "Office Expenses").unwrap();
        let m2 = get_entry(&conn, mid).unwrap().unwrap();
        assert_eq!(m2.debit_ledger_guid.as_deref(), Some("exp-b"));
        assert_eq!(m2.credit_ledger_guid.as_deref(), Some("fam-b"));

        // Re-resolving the pair from the mirror side updates the source too.
        set_transfer_pair(&conn, mid, link).unwrap();
        assert_eq!(get_entry(&conn, a).unwrap().unwrap().debit_ledger_guid.as_deref(), Some("fam-a"));
        assert_eq!(get_entry(&conn, mid).unwrap().unwrap().credit_ledger_guid.as_deref(), Some("fam-b"));

        // Convert back to regular drops the mirror and reopens the source.
        clear_transfer_tag(&mut conn, a).unwrap();
        assert_eq!(get_entry(&conn, a).unwrap().unwrap().entry_type, "normal");
        assert_eq!(query_entries(&conn, &q(vec![fc("type", "eq", "crossPosting")])).unwrap().total, 0);
    }

    /// Pocket money: the parent's company books it as an expense, the
    /// child's as income. Linking the two heads makes them a pair, exactly
    /// like a family loan: a fund transfer books through it, a cross-posting
    /// mirrors through it, and neither head is an external head any more.
    #[test]
    fn linked_income_and_expense_heads_book_transfers_and_cross_postings() {
        use crate::models::LinkGroupKind;
        let mut conn = crate::db::open_in_memory().unwrap();
        crate::db::cache::upsert_ledgers(
            &conn,
            "Demo Co",
            &[ledger("bank-guid-1", "A Bank", "Bank Accounts"), ledger("pm-exp", "Pocket Money", "Indirect Expenses")],
        )
        .unwrap();
        crate::db::cache::upsert_ledgers(
            &conn,
            "Company B",
            &[
                ledger("co-b-bank", "B Bank", "Bank Accounts"),
                ledger("pm-inc", "Pocket Money Received", "Indirect Incomes"),
                ledger("phone-b", "Phone", "Indirect Expenses"),
            ],
        )
        .unwrap();
        assert!(ledger_is_external(&conn, "pm-exp", "Demo Co").unwrap());
        let link = crate::db::intercompany::insert(
            &conn,
            &crate::models::IntercompanyLinkInput {
                company_a: "Demo Co".into(),
                ledger_a_guid: "pm-exp".into(),
                ledger_a_name: "Pocket Money".into(),
                company_b: "Company B".into(),
                ledger_b_guid: "pm-inc".into(),
                ledger_b_name: "Pocket Money Received".into(),
            },
            LinkGroupKind::IncomeExpense,
            LinkGroupKind::IncomeExpense,
            false,
        )
        .unwrap()
        .id;
        crate::db::cache::mark_linked_heads(&conn).unwrap();
        fn lg(conn: &Connection, g: &str) -> Option<crate::models::LinkGroupKind> {
            crate::db::cache::ledger_by_guid(conn, g).unwrap().unwrap().link_group
        }
        assert_eq!(lg(&conn, "pm-exp"), Some(LinkGroupKind::IncomeExpense));
        assert_eq!(lg(&conn, "pm-inc"), Some(LinkGroupKind::IncomeExpense));
        assert_eq!(lg(&conn, "phone-b"), None);
        assert!(!ledger_is_external(&conn, "pm-exp", "Demo Co").unwrap());
        // A re-fetch of the ledgers from Tally keeps the mark.
        crate::db::cache::upsert_ledgers(
            &conn,
            "Demo Co",
            &[ledger("bank-guid-1", "A Bank", "Bank Accounts"), ledger("pm-exp", "Pocket Money", "Indirect Expenses")],
        )
        .unwrap();
        assert_eq!(lg(&conn, "pm-exp"), Some(LinkGroupKind::IncomeExpense));

        // The monthly transfer: parent's bank → child's bank.
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-500_000, "NEFT TO CHILD", "ka")]), &[]).unwrap();
        save_import(&mut conn, &co_args("Company B", "co-b-bank", "B Bank", "hb", vec![row(500_000, "NEFT FROM PARENT", "kb")]), &[]).unwrap();
        let a = id_of(&conn, "NEFT TO CHILD");
        let b = id_of(&conn, "NEFT FROM PARENT");
        convert_to_transfer(&mut conn, a, b, link).unwrap();
        assert_eq!(get_entry(&conn, a).unwrap().unwrap().debit_ledger_guid.as_deref(), Some("pm-exp"));
        assert_eq!(get_entry(&conn, b).unwrap().unwrap().credit_ledger_guid.as_deref(), Some("pm-inc"));
        // Unlinking would strand the transfer's pair side.
        assert_eq!(crate::db::intercompany::unpushed_pair_uses(&conn, &["pm-exp", "pm-inc"]).unwrap(), 2);
        clear_transfer_tag(&mut conn, a).unwrap();

        // The parent pays the child's phone bill as pocket money.
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "hc", vec![row(-60_000, "PHONE BILL", "kc")]), &[]).unwrap();
        let c = id_of(&conn, "PHONE BILL");
        convert_to_cross_posting(&mut conn, c, link, "phone-b", "Phone").unwrap();
        assert_eq!(get_entry(&conn, c).unwrap().unwrap().debit_ledger_guid.as_deref(), Some("pm-exp"));
        let mid = get_entry(&conn, c).unwrap().unwrap().cross_post_partner.unwrap().id;
        // The mirror's pair half is found by its link mark: editing the head
        // leaves the income side alone.
        set_counterpart(&conn, mid, "phone-b", "Phone").unwrap();
        let m = get_entry(&conn, mid).unwrap().unwrap();
        assert_eq!((m.debit_ledger_guid.as_deref(), m.credit_ledger_guid.as_deref()), (Some("phone-b"), Some("pm-inc")));
        clear_transfer_tag(&mut conn, c).unwrap();

        // Unlinked, the heads are ordinary heads again.
        crate::db::intercompany::delete(&conn, link).unwrap();
        crate::db::cache::mark_linked_heads(&conn).unwrap();
        assert_eq!(lg(&conn, "pm-exp"), None);
        assert!(ledger_is_external(&conn, "pm-exp", "Demo Co").unwrap());
    }

    #[test]
    fn incomplete_cross_posting_mirror_blocks_the_push() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let link = seed_intercompany(&conn);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-30_000, "VENDOR PMT", "ka")]), &[]).unwrap();
        let a = id_of(&conn, "VENDOR PMT");
        convert_to_cross_posting(&mut conn, a, link, "exp-b", "Office Expenses").unwrap();
        assert_eq!(push_blockers(&conn, None, None).unwrap(), (0, 0));
        let mid = get_entry(&conn, a).unwrap().unwrap().cross_post_partner.unwrap().id;
        clear_counterpart(&conn, mid).unwrap(); // mirror's external head gone
        assert_eq!(push_blockers(&conn, None, None).unwrap(), (1, 0));
        let summary = push_summary(&conn, None).unwrap();
        assert!(!summary.ready_to_push);
        assert!(summary.warnings.iter().any(|w| w.contains("cross-posting mirror")));
        // Completeness is per company: the mirror's missing head is Company
        // B's incomplete entry, not A's.
        assert_eq!(push_blockers(&conn, None, Some("Company B")).unwrap(), (1, 0));
        let a_co = summary.companies.iter().find(|c| c.company != "Company B").unwrap();
        assert_eq!(push_blockers(&conn, None, Some(&a_co.company)).unwrap(), (0, 0));
        // But the head is a row of the *source's* review on Classify Bank, so
        // the paying side waits too until the head is set and reviewed.
        crate::db::daybook::review_all(&conn, a).unwrap();
        let summary = push_summary(&conn, None).unwrap();
        let a_co = summary.companies.iter().find(|c| c.company != "Company B").unwrap();
        assert!(!a_co.ready_to_push);
        assert_eq!(a_co.to_review, 1);
        set_counterpart(&conn, mid, "exp-b", "Office Expenses").unwrap();
        crate::db::daybook::review_all(&conn, a).unwrap();
        let summary = push_summary(&conn, None).unwrap();
        assert!(summary.companies.iter().all(|c| c.ready_to_push), "{:?}", summary.companies);
    }

    #[test]
    fn cross_post_rejects_non_external_head() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let link = seed_intercompany(&conn);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-30_000, "PMT", "ka")]), &[]).unwrap();
        let a = id_of(&conn, "PMT");
        // fam-b is a Family Loans ledger, not an external head.
        assert!(convert_to_cross_posting(&mut conn, a, link, "fam-b", "Loan from A").is_err());
    }

    #[test]
    fn manual_link_takes_a_waiting_opposite() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // The importer misread the narration: A waits for an account that
        // never answers; B came in as a plain deposit.
        let t = transfer("contra", "bank-guid-9", "Demo Co", None);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row_t(-50_000, "TFR T0 B GARBLED", "ka", t)]), &[]).unwrap();
        save_import(&mut conn, &bank_args("bank-guid-2", "B Bank", "hb", vec![row(50_000, "BY TRANSFER", "kb")]), &[]).unwrap();
        let a = id_of(&conn, "TFR T0 B GARBLED");
        let b = id_of(&conn, "BY TRANSFER");
        assert_eq!(status_of(&conn, "TFR T0 B GARBLED").0, "potential");
        assert_eq!(transfer_candidates(&conn, b, "contra").unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), vec![a]);
        assert!(check_manual_link(&conn, b, a).unwrap(), "same company ⇒ contra");
        convert_to_contra(&mut conn, b, a, "linked by hand").unwrap();
        assert_eq!(get_entry(&conn, b).unwrap().unwrap().entry_type, "contra");
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM transfer_signatures WHERE entry_id IN (?1, ?2)", params![a, b], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "the waiting side's signature is consumed");
    }

    #[test]
    fn manual_link_needs_a_perfect_opposite_in_another_account() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A debit and its reversal in the same account are not a transfer.
        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "ha", vec![row(-50_000, "PAYMENT", "k1"), row(50_000, "REVERSAL", "k2")]),
            &[],
        )
        .unwrap();
        let pay = id_of(&conn, "PAYMENT");
        let rev = id_of(&conn, "REVERSAL");
        assert!(transfer_candidates(&conn, pay, "contra").unwrap().is_empty());
        assert!(check_manual_link(&conn, pay, rev).is_err());
        // Another account, but a different amount / 3 days later / same side.
        let on = |d: u32, amt: i64, p: &str, k: &str| ConfirmRow { txn_date: NaiveDate::from_ymd_opt(2026, 5, d).unwrap(), ..row(amt, p, k) };
        save_import(
            &mut conn,
            &bank_args(
                "bank-guid-2",
                "B Bank",
                "hb",
                vec![row(49_900, "SHORT", "k4"), on(4, 50_000, "TOO LATE", "k3"), row(-50_000, "SAME SIDE", "k5"), on(3, 50_000, "CARD CREDIT", "k6")],
            ),
            &[],
        )
        .unwrap();
        for other in ["SHORT", "TOO LATE", "SAME SIDE"] {
            assert!(check_manual_link(&conn, pay, id_of(&conn, other)).is_err(), "{other} must not link");
        }
        // Two days apart is fine (a card payment showing up late).
        let card = id_of(&conn, "CARD CREDIT");
        assert!(check_manual_link(&conn, pay, card).unwrap());
        assert_eq!(transfer_candidates(&conn, pay, "contra").unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), vec![card]);
        convert_to_contra(&mut conn, pay, card, "card payment").unwrap();
        assert_eq!(get_entry(&conn, pay).unwrap().unwrap().entry_type, "contra");
        assert!(check_manual_link(&conn, pay, pay).is_err());
    }

    #[test]
    fn manual_fund_transfer_releases_a_waiting_contra() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let link = seed_intercompany(&conn);
        // A waits as a (wrong) contra; the real opposite is in Company B.
        let t = transfer("contra", "bank-guid-9", "Demo Co", None);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row_t(-50_000, "RTGS GARBLED", "ka", t)]), &[]).unwrap();
        save_import(&mut conn, &co_args("Company B", "co-b-bank", "B Bank", "hb", vec![row(50_000, "RTGS IN", "kb")]), &[]).unwrap();
        let a = id_of(&conn, "RTGS GARBLED");
        let b = id_of(&conn, "RTGS IN");
        assert!(!check_manual_link(&conn, b, a).unwrap(), "different companies ⇒ fund transfer");
        convert_to_transfer(&mut conn, b, a, link).unwrap();
        let ra = get_entry(&conn, a).unwrap().unwrap();
        assert_eq!((ra.fund_transfer_status.as_str(), ra.contra_status.as_str()), ("linked", "none"));
        assert_eq!(ra.entry_type, "fundTransfer");
    }

    #[test]
    fn set_counterpart_blocked_on_potential_transfer() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        let t = transfer("contra", "bank-guid-2", "Demo Co", None);
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "ha", vec![row_t(-50_000, "TFR TO B", "ka", t)]), &[]).unwrap();
        let id = id_of(&conn, "TFR TO B");
        assert!(set_counterpart(&conn, id, "led-x", "Some Ledger").is_err());
    }

    #[test]
    fn entry_detail_zips_headers_with_raw_and_expense() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        let mut a = args(vec![{
            let mut r = row(100, "VENDOR PMT", "k1");
            r.raw = vec!["2026-05-01".into(), "VENDOR PMT".into(), "100.00".into()];
            r
        }]);
        a.headers = vec!["Date".into(), "Particulars".into(), "Amount".into()];
        save_import(&mut conn, &a, &[]).unwrap();
        let id = id_of(&conn, "VENDOR PMT");
        let d = entry_detail(&conn, id).unwrap().unwrap();
        assert_eq!(d.statement_narration.as_deref(), Some("VENDOR PMT"));
        assert_eq!(d.statement_columns.len(), 3);
        assert_eq!(d.statement_columns[1].key, "Particulars");
        assert_eq!(d.statement_columns[1].value, "VENDOR PMT");
    }

    fn fc(field: &str, op: &str, value: &str) -> FilterClause {
        FilterClause { field: field.into(), op: op.into(), key: None, value: value.into(), negate: false }
    }
    fn q(clauses: Vec<FilterClause>) -> EntryQuery {
        EntryQuery { clauses, text: None, include_deleted: false, limit: None, offset: None }
    }

    /// Seed entries across two companies for the query tests.
    fn seed_for_query(conn: &mut Connection) {
        cache_two_bank_ledgers(conn);
        cache_other_company_bank(conn);
        save_import(
            conn,
            &bank_args(
                "bank-guid-1",
                "A Bank",
                "h1",
                vec![row(50_000, "SALARY CREDIT", "k1"), row(-2_000, "SWIGGY ORDER", "k2")],
            ),
            &[],
        )
        .unwrap();
        save_import(
            conn,
            &co_args("Company B", "co-b-od", "B OD A/c", "h2", vec![row(7_000, "FUND IN", "k3")]),
            &[],
        )
        .unwrap();
    }

    #[test]
    fn addon_filter_matches_raw_column_and_autocompletes() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A card statement whose raw columns include the add-on card-holder name.
        let mut r1 = row(-17_800, "SWIGGY", "ka1");
        r1.raw = vec!["Domestic".into(), "ACB ".into(), "Swiggy".into()]; // note trailing space
        let mut r2 = row(-54_300, "ALPHA", "ka2");
        r2.raw = vec!["Domestic".into(), "RBN".into(), "Alpha".into()];
        let mut a = bank_args("bank-guid-1", "A Bank", "h-cc", vec![r1, r2]);
        a.headers = vec![
            "Transaction type".into(),
            "Primary / Addon Customer Name".into(),
            "Description".into(),
        ];
        save_import(&mut conn, &a, &[]).unwrap();

        // addon:ACB matches only the ACB row (trailing space trimmed).
        let acb = query_entries(&conn, &q(vec![fc("addon", "eq", "ACB")])).unwrap();
        assert_eq!(acb.total, 1);
        assert_eq!(acb.rows[0].id, id_of(&conn, "SWIGGY"));

        // Autocomplete surfaces the distinct names, and the field is registered.
        let ctx = entry_filter_context(&conn).unwrap();
        assert!(ctx.addon_values.contains(&"ACB".to_string()));
        assert!(ctx.addon_values.contains(&"RBN".to_string()));
        assert!(ctx.fields.contains(&"addon".to_string()));
    }

    #[test]
    fn query_entries_basic_fields() {
        let mut conn = crate::db::open_in_memory().unwrap();
        seed_for_query(&mut conn);

        // company (single field) and the per-row company is populated.
        let r = query_entries(&conn, &q(vec![fc("company", "eq", "Demo Co")])).unwrap().rows;
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|e| e.company == "Demo Co"));

        // amount > ₹100 → only the ₹500 salary credit.
        let r = query_entries(&conn, &q(vec![fc("amount", "gt", "100")])).unwrap().rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].statement_narration.as_deref(), Some("SALARY CREDIT"));

        // free text over narration.
        let mut text_q = q(vec![]);
        text_q.text = Some("swiggy".into());
        assert_eq!(query_entries(&conn, &text_q).unwrap().rows.len(), 1);

        // statement.<key> (file name of the Demo Co import).
        let r = query_entries(
            &conn,
            &q(vec![FilterClause {
                field: "statement".into(),
                op: "contains".into(),
                key: Some("fileName".into()),
                value: "h1".into(),
                negate: false,
            }]),
        )
        .unwrap()
        .rows;
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn query_entries_and_or_negation() {
        let mut conn = crate::db::open_in_memory().unwrap();
        seed_for_query(&mut conn);

        // Same field OR: both companies → all three.
        let r = query_entries(&conn, &q(vec![fc("company", "eq", "Demo Co"), fc("company", "eq", "Company B")]))
            .unwrap()
            .rows;
        assert_eq!(r.len(), 3);

        // Across fields AND: Demo Co AND amount < ₹100 → only Swiggy.
        let r = query_entries(&conn, &q(vec![fc("company", "eq", "Demo Co"), fc("amount", "lt", "100")]))
            .unwrap()
            .rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].statement_narration.as_deref(), Some("SWIGGY ORDER"));

        // Negation: not Demo Co → only Company B.
        let mut neg = fc("company", "eq", "Demo Co");
        neg.negate = true;
        let r = query_entries(&conn, &q(vec![neg])).unwrap().rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].company, "Company B");
    }

    #[test]
    fn query_entries_type_status_expense() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        // A potential contra (names B) + a plain row.
        save_import(
            &mut conn,
            &bank_args(
                "bank-guid-1",
                "A Bank",
                "h1",
                vec![
                    row_t(-50_000, "TFR TO B", "k1", transfer("contra", "bank-guid-2", "Demo Co", None)),
                    row(-2_000, "SWIGGY ORDER", "k2"),
                ],
            ),
            &[],
        )
        .unwrap();
        // Enrich the plain row with an expense category.
        conn.execute(
            "UPDATE ledger_entries SET metadata = json_set(metadata, '$.expense.category', 'Travel') \
             WHERE json_extract(metadata,'$.statementNarration') = 'SWIGGY ORDER'",
            [],
        )
        .unwrap();

        // type:contra → the tagged row only.
        let r = query_entries(&conn, &q(vec![fc("type", "eq", "contra")])).unwrap().rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].statement_narration.as_deref(), Some("TFR TO B"));

        // type:normal → the other.
        let r = query_entries(&conn, &q(vec![fc("type", "eq", "normal")])).unwrap().rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].statement_narration.as_deref(), Some("SWIGGY ORDER"));

        // status:incomplete → both (no counterpart set).
        assert_eq!(query_entries(&conn, &q(vec![fc("status", "eq", "incomplete")])).unwrap().rows.len(), 2);

        // category contains "trav" (top-level field, promoted from expense.category).
        let r = query_entries(&conn, &q(vec![fc("category", "contains", "trav")])).unwrap().rows;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].expense.as_ref().unwrap().category.as_deref(), Some("Travel"));
    }

    #[test]
    fn query_entries_rejects_unknown_field() {
        let conn = crate::db::open_in_memory().unwrap();
        assert!(query_entries(&conn, &q(vec![fc("bogus", "eq", "x")])).is_err());
        assert!(query_entries(
            &conn,
            &q(vec![FilterClause {
                field: "expense".into(),
                op: "eq".into(),
                key: Some("nope".into()),
                value: "x".into(),
                negate: false,
            }])
        )
        .is_err());
    }

    #[test]
    fn query_entries_direction_cr_dr() {
        let mut conn = crate::db::open_in_memory().unwrap();
        seed_for_query(&mut conn);
        // Deposits (bank debited): SALARY CREDIT + FUND IN.
        let cr = query_entries(&conn, &q(vec![fc("direction", "eq", "cr")])).unwrap();
        assert_eq!(cr.total, 2);
        assert!(cr.rows.iter().all(|e| e.amount > 0));
        // Withdrawals (bank credited): SWIGGY only.
        let dr = query_entries(&conn, &q(vec![fc("direction", "eq", "dr")])).unwrap();
        assert_eq!(dr.total, 1);
        assert_eq!(dr.rows[0].statement_narration.as_deref(), Some("SWIGGY ORDER"));
    }

    #[test]
    fn query_entries_paginates_with_total() {
        let mut conn = crate::db::open_in_memory().unwrap();
        seed_for_query(&mut conn); // three entries across two companies

        let mut page = q(vec![]);
        page.limit = Some(2);
        page.offset = Some(0);
        let first = query_entries(&conn, &page).unwrap();
        assert_eq!(first.total, 3);
        assert_eq!(first.rows.len(), 2);

        page.offset = Some(2);
        let second = query_entries(&conn, &page).unwrap();
        assert_eq!(second.total, 3);
        assert_eq!(second.rows.len(), 1);
    }

    #[test]
    fn period_range_indian_financial_year() {
        use chrono::NaiveDate;
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        // Mid-FY (June 2026 → FY 2026-27).
        let today = d("2026-06-24");
        assert_eq!(period_range("thisFY", today).unwrap(), (d("2026-04-01"), d("2027-03-31")));
        assert_eq!(period_range("prevFY", today).unwrap(), (d("2025-04-01"), d("2026-03-31")));
        // Before April rolls the FY back a calendar year.
        let jan = d("2026-01-10");
        assert_eq!(period_range("thisFY", jan).unwrap(), (d("2025-04-01"), d("2026-03-31")));
        // Month boundaries.
        assert_eq!(period_range("thisMonth", today).unwrap(), (d("2026-06-01"), d("2026-06-30")));
        assert_eq!(period_range("lastMonth", d("2026-03-15")).unwrap(), (d("2026-02-01"), d("2026-02-28")));
        assert_eq!(period_range("today", today).unwrap(), (today, today));
        assert!(period_range("bogus", today).is_none());
    }

    #[test]
    fn settings_get_set_roundtrip() {
        let conn = crate::db::open_in_memory().unwrap();
        assert_eq!(get_setting(&conn, "daybook.recentQueries").unwrap(), None);
        set_setting(&conn, "daybook.recentQueries", "[1,2]").unwrap();
        assert_eq!(get_setting(&conn, "daybook.recentQueries").unwrap().as_deref(), Some("[1,2]"));
        // Upsert overwrites.
        set_setting(&conn, "daybook.recentQueries", "[3]").unwrap();
        assert_eq!(get_setting(&conn, "daybook.recentQueries").unwrap().as_deref(), Some("[3]"));
    }

    #[test]
    fn query_entries_ledger_grouping_bank_vs_other() {
        let mut conn = crate::db::open_in_memory().unwrap();
        // Two bank ledgers + a non-bank counterpart, in one cache (upsert
        // replaces a company's ledgers wholesale).
        crate::db::cache::upsert_ledgers(
            &conn,
            "Demo Co",
            &[
                bank("bank-guid-1", "A Bank", "1000000001111"),
                bank("bank-guid-2", "B Bank", "1000000001111"),
                ledger("exp-1", "Office Expenses", "Indirect Expenses"),
            ],
        )
        .unwrap();

        save_import(
            &mut conn,
            &bank_args("bank-guid-1", "A Bank", "h1", vec![row(-5_000, "RENT", "kr"), row(-3_000, "MISC", "km")]),
            &[],
        )
        .unwrap();
        let rent: i64 =
            conn.query_row("SELECT id FROM ledger_entries WHERE json_extract(metadata,'$.statementNarration')='RENT'", [], |r| r.get(0)).unwrap();
        set_counterpart(&conn, rent, "exp-1", "Office Expenses").unwrap();

        let total = |cs: Vec<FilterClause>| query_entries(&conn, &q(cs)).unwrap().total;
        // Both entries are on A Bank (the bank side).
        assert_eq!(total(vec![fc("ledger", "contains", "A Bank")]), 2);
        // Only RENT is booked to Office Expenses.
        assert_eq!(total(vec![fc("ledger", "contains", "Office Expenses")]), 1);
        // Two bank ledgers OR within the bank group (all on A Bank → still 2).
        assert_eq!(total(vec![fc("ledger", "contains", "A Bank"), fc("ledger", "contains", "B Bank")]), 2);
        // Cross-group AND: (A Bank) AND (Office Expenses) → just RENT.
        let r = query_entries(
            &conn,
            &q(vec![fc("ledger", "contains", "A Bank"), fc("ledger", "contains", "Office Expenses")]),
        )
        .unwrap();
        assert_eq!(r.total, 1);
        assert_eq!(r.rows[0].statement_narration.as_deref(), Some("RENT"));
    }

    #[test]
    fn query_entries_orders_oldest_first() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        let mut older = row(10_000, "JANUARY", "k-jan");
        older.txn_date = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
        let mut newer = row(20_000, "MARCH", "k-mar");
        newer.txn_date = NaiveDate::from_ymd_opt(2026, 3, 9).unwrap();
        save_import(&mut conn, &bank_args("bank-guid-1", "A Bank", "h1", vec![newer, older]), &[])
            .unwrap();

        let rows = query_entries(&conn, &q(vec![])).unwrap().rows;
        assert_eq!(rows.len(), 2);
        // Oldest first regardless of import order.
        assert_eq!(rows[0].statement_narration.as_deref(), Some("JANUARY"));
        assert_eq!(rows[1].statement_narration.as_deref(), Some("MARCH"));
    }

    #[test]
    fn entry_filter_context_reports_companies_and_keys() {
        let mut conn = crate::db::open_in_memory().unwrap();
        seed_for_query(&mut conn);
        let ctx = entry_filter_context(&conn).unwrap();
        assert!(ctx.companies.iter().any(|c| c.guid == "Demo Co"));
        assert!(ctx.companies.iter().any(|c| c.guid == "Company B"));
        assert!(ctx.fields.contains(&"amount".to_string()));
        assert!(ctx.fields.contains(&"category".to_string()));
        assert!(ctx.expense_keys.contains(&"tags".to_string()));
        assert!(ctx.ledgers.iter().any(|l| l.name == "A Bank"));
    }

    /// The id of the first active entry (lowest id).
    fn first_id(conn: &Connection) -> i64 {
        conn.query_row("SELECT MIN(id) FROM ledger_entries", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn daybook_undo_reverts_an_import_and_a_delete() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let count = |c: &Connection, sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        crate::db::undo::record(&mut conn, "Import", |c| {
            save_import(c, &args(vec![row(50_000, "SALARY", "k1"), row(-2_000, "TEA", "k2")]), &[])
        })
        .unwrap();
        let id = first_id(&conn);
        crate::db::undo::record(&mut conn, "Delete entry", |c| soft_delete(c, id, "oops")).unwrap();
        assert!(get_entry(&conn, id).unwrap().unwrap().deleted);

        let r = crate::db::undo::undo_last(&mut conn).unwrap().unwrap();
        assert_eq!(r.label, "Delete entry");
        assert_eq!(r.entry_ids, vec![id]);
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert!(!e.deleted);
        assert_eq!(e.deleted_comment, None);

        assert_eq!(crate::db::undo::undo_last(&mut conn).unwrap().unwrap().label, "Import");
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM ledger_entries"), 0);
        assert_eq!(count(&conn, "SELECT COUNT(*) FROM statements"), 0);
    }

    #[test]
    fn restore_entry_round_trips_and_guards() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(&mut conn, &args(vec![row(50_000, "SALARY", "k1")]), &[]).unwrap();
        let id = first_id(&conn);

        // Restoring an active entry is rejected.
        assert!(restore_entry(&conn, id).is_err());

        assert!(soft_delete(&conn, id, "  ").is_err(), "a deletion needs a reason");
        soft_delete(&conn, id, "oops").unwrap();
        assert!(get_entry(&conn, id).unwrap().unwrap().deleted);
        restore_entry(&conn, id).unwrap();
        let e = get_entry(&conn, id).unwrap().unwrap();
        assert!(!e.deleted);
        assert_eq!(e.deleted_comment, None);

        // A superseded (merged-away) entry can't be restored directly.
        conn.execute(
            "UPDATE ledger_entries SET deleted = 1, contra_status = 'superseded' WHERE id = ?1",
            [id],
        )
        .unwrap();
        let err = restore_entry(&conn, id).unwrap_err().to_string();
        assert!(err.contains("unmerge"), "got: {err}");
    }

    #[test]
    fn pushed_entries_are_read_only_in_the_backend() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_import(&mut conn, &args(vec![row(100, "X", "k1"), row(200, "Y", "k2")]), &[]).unwrap();
        let ids: Vec<i64> = {
            let mut st = conn.prepare("SELECT id FROM ledger_entries ORDER BY id").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        let (pushed, open) = (ids[0], ids[1]);
        mark_voucher_pushed(&conn, pushed, "TALLYBRIDGE-1").unwrap();

        assert!(set_counterpart(&conn, pushed, "led-x", "X").is_err());
        assert!(clear_counterpart(&conn, pushed).is_err());
        assert!(set_narration(&conn, pushed, "edited").is_err());
        assert!(soft_delete(&conn, pushed, "oops").is_err());
        soft_delete(&conn, open, "bulk").unwrap();
        let (narration, deleted): (String, i64) = conn
            .query_row("SELECT narration, deleted FROM ledger_entries WHERE id = ?1", [pushed], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((narration.as_str(), deleted), ("", 0));
    }

    #[test]
    fn pushed_entry_is_never_auto_merged_as_a_contra_partner() {
        let mut conn = crate::db::open_in_memory().unwrap();
        cache_two_bank_ledgers(&conn);
        save_import(&mut conn, &bank_args("bank-guid-2", "B Bank", "h-b", vec![row(50_000, "DEP", "kb")]), &[])
            .unwrap();
        let b_id: i64 = conn.query_row("SELECT id FROM ledger_entries", [], |r| r.get(0)).unwrap();
        mark_voucher_pushed(&conn, b_id, "TALLYBRIDGE-1").unwrap();
        assert!(contra_partner_candidates(&conn, "bank-guid-2", "2026-05-01", 50_000, false)
            .unwrap()
            .is_empty());
        assert!(!entry_is_linkable(&conn, b_id).unwrap());
    }
}
