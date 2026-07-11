//! Persistence for trade imports (groups, lines, charges).
//!
//! Idempotency is trade-level: `trade_lines.dedupe_key` =
//! broker|demat|share|date|investor. A key can legitimately repeat *within*
//! one file (partial lots of a corporate action, several orders of the same
//! share in a day), so a clash only counts as a conflict against groups from
//! **other** imports. The user resolves a conflict by keeping one side whole:
//! keepNew soft-deletes the old group(s); keepOld skips the incoming group.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{Error, Result};
use crate::models::{
    ConfirmTradeFile, ConflictGroup, TradeCharge, TradeConflict, TradeGroupRow, TradeLine,
    TradeReviewPatch,
};

/// The import id for a file already saved (whole-file idempotency).
pub fn find_import_by_hash(conn: &Connection, file_hash: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM trade_imports WHERE file_hash = ?1", [file_hash], |r| r.get(0))
        .optional()?)
}

/// Active groups from other imports that share any of the given trade keys.
/// `exclude_import` skips a just-created import (the file being saved).
pub fn find_conflicts(
    conn: &Connection,
    keys: &[String],
    exclude_import: Option<i64>,
) -> Result<Option<TradeConflict>> {
    if keys.is_empty() {
        return Ok(None);
    }
    let key_set: HashSet<&str> = keys.iter().map(String::as_str).collect();
    let placeholders = vec!["?"; keys.len()].join(",");
    let sql = format!(
        "SELECT DISTINCT g.id FROM trade_groups g
         JOIN trade_lines l ON l.group_id = g.id
         WHERE g.deleted = 0 AND l.dedupe_key IN ({placeholders})
           AND (?{} IS NULL OR g.import_id <> ?{})
         ORDER BY g.id",
        keys.len() + 1,
        keys.len() + 1,
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut bound: Vec<&dyn rusqlite::ToSql> = keys.iter().map(|k| k as &dyn rusqlite::ToSql).collect();
    bound.push(&exclude_import);
    let ids: Vec<i64> = stmt
        .query_map(bound.as_slice(), |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if ids.is_empty() {
        return Ok(None);
    }

    let mut existing_groups = Vec::with_capacity(ids.len());
    let mut common_keys: Vec<String> = Vec::new();
    for id in ids {
        let g = group_row(conn, id)?
            .ok_or_else(|| Error::InvalidInput(format!("trade group {id} vanished")))?;
        for t in &g.trades {
            if key_set.contains(t.dedupe_key.as_str()) && !common_keys.contains(&t.dedupe_key) {
                common_keys.push(t.dedupe_key.clone());
            }
        }
        existing_groups.push(ConflictGroup {
            group_id: g.id,
            file_name: g.file_name,
            imported_at: g.imported_at,
            contract_no: g.contract_no,
            trade_date: g.trade_date,
            trades: g.trades,
        });
    }
    Ok(Some(TradeConflict { common_keys, existing_groups }))
}

/// Outcome counts of saving one file.
#[derive(Debug, Default)]
pub struct FileSaveOutcome {
    pub saved_groups: usize,
    pub saved_trades: usize,
    pub skipped_groups: usize,
    pub superseded_groups: usize,
}

/// Persist one reviewed file in a transaction. Conflicts are re-detected
/// server-side; an unresolved one aborts the whole file with a clear error
/// (nothing partial is kept).
pub fn save_file(conn: &mut Connection, file: &ConfirmTradeFile) -> Result<FileSaveOutcome> {
    if find_import_by_hash(conn, &file.file_hash)?.is_some() {
        return Err(Error::InvalidInput(format!(
            "{} was already imported (identical file)",
            file.file_name
        )));
    }

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO trade_imports (file_name, file_hash, broker, group_count)
         VALUES (?1, ?2, ?3, ?4)",
        params![file.file_name, file.file_hash, file.broker, file.groups.len() as i64],
    )?;
    let import_id = tx.last_insert_rowid();

    let mut out = FileSaveOutcome::default();
    for group in &file.groups {
        // Recompute the identity keys — never trust the frontend's.
        let keys: Vec<String> = group
            .trades
            .iter()
            .map(|t| {
                crate::trades::dedupe_key(
                    &file.broker,
                    group.demat.as_deref(),
                    &group.investor,
                    t.isin.as_deref(),
                    &t.symbol,
                    group.trade_date,
                )
            })
            .collect();

        let conflict = find_conflicts(&tx, &keys, Some(import_id))?;
        if let Some(conflict) = conflict {
            match group.resolution.as_deref() {
                Some("keepOld") => {
                    out.skipped_groups += 1;
                    continue;
                }
                Some("keepNew") => {
                    for old in &conflict.existing_groups {
                        tx.execute(
                            "UPDATE trade_groups SET deleted = 1, deleted_comment = ?2
                             WHERE id = ?1 AND deleted = 0",
                            params![
                                old.group_id,
                                format!(
                                    "Superseded by re-import of {} on {}",
                                    file.file_name, group.trade_date
                                ),
                            ],
                        )?;
                        out.superseded_groups += 1;
                    }
                }
                _ => {
                    return Err(Error::InvalidInput(format!(
                        "{}: trades on {} ({}) clash with an earlier import — choose which import to keep",
                        file.file_name,
                        group.trade_date,
                        group
                            .trades
                            .first()
                            .map(|t| t.symbol.as_str())
                            .unwrap_or("?"),
                    )));
                }
            }
        }

        tx.execute(
            "INSERT INTO trade_groups
                (import_id, broker, investor, demat, trade_date, contract_no, source_kind,
                 company, broker_ledger_guid, broker_ledger_name,
                 shares_ledger_guid, shares_ledger_name, etf_ledger_guid, etf_ledger_name,
                 capital_ledger_guid, capital_ledger_name, godown, net_obligation,
                 stcg_ledger_guid, stcg_ledger_name, ltcg_ledger_guid, ltcg_ledger_name)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            params![
                import_id,
                file.broker,
                group.investor,
                group.demat,
                group.trade_date,
                group.contract_no,
                group.source_kind,
                group.company,
                group.broker_ledger_guid,
                group.broker_ledger_name,
                group.shares_ledger_guid,
                group.shares_ledger_name,
                group.etf_ledger_guid,
                group.etf_ledger_name,
                group.capital_ledger_guid,
                group.capital_ledger_name,
                group.godown,
                group.net_obligation,
                group.stcg_ledger_guid,
                group.stcg_ledger_name,
                group.ltcg_ledger_guid,
                group.ltcg_ledger_name,
            ],
        )?;
        let group_id = tx.last_insert_rowid();

        for (t, key) in group.trades.iter().zip(&keys) {
            if t.quantity < 0 || t.amount < 0 {
                return Err(Error::InvalidInput(
                    "trade quantity/amount must be non-negative (direction is the action)".into(),
                ));
            }
            tx.execute(
                "INSERT INTO trade_lines
                    (group_id, isin, symbol, security_name, action, corporate_action,
                     quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    group_id,
                    t.isin,
                    t.symbol,
                    t.security_name,
                    t.action,
                    t.corporate_action,
                    t.quantity,
                    t.rate,
                    t.amount,
                    t.exchange,
                    t.order_no,
                    t.trade_ref,
                    if t.stock_item.trim().is_empty() { &t.symbol } else { &t.stock_item },
                    key,
                ],
            )?;
            out.saved_trades += 1;
        }
        for c in &group.charges {
            // Deductibility and split method are derived from the kind at import
            // (STT non-deductible, brokerage split evenly, else proportional) —
            // never trusted from the frontend, which has no import-time UI for
            // them; the review screen edits them afterwards.
            tx.execute(
                "INSERT INTO trade_charges
                    (group_id, kind, name, amount, ledger_guid, ledger_name,
                     deductible, split_method, split_custom)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL)",
                // Sign preserved: a charge is usually a positive cost, but a
                // rounding/rebate line can be a negative credit.
                params![
                    group_id,
                    c.kind,
                    c.name,
                    c.amount,
                    c.ledger_guid,
                    c.ledger_name,
                    crate::trades::charge_deductible_default(&c.kind) as i64,
                    crate::trades::charge_split_default(&c.kind),
                ],
            )?;
        }
        out.saved_groups += 1;
    }

    tx.commit()?;
    Ok(out)
}

/// All stored trade groups, newest trade date first, with lines and charges.
pub fn list_groups(conn: &Connection, include_deleted: bool) -> Result<Vec<TradeGroupRow>> {
    let mut stmt = conn.prepare(
        "SELECT g.id FROM trade_groups g
         WHERE (?1 = 1 OR g.deleted = 0)
         ORDER BY g.trade_date DESC, g.id DESC",
    )?;
    let ids: Vec<i64> = stmt
        .query_map([include_deleted as i64], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    ids.into_iter()
        .map(|id| {
            group_row(conn, id)?.ok_or_else(|| Error::InvalidInput(format!("trade group {id} vanished")))
        })
        .collect()
}

/// One stored group with its lines and charges.
pub fn group_row(conn: &Connection, id: i64) -> Result<Option<TradeGroupRow>> {
    let head = conn
        .query_row(
            "SELECT g.id, g.broker, g.investor, g.demat, g.trade_date, g.contract_no,
                    g.source_kind, g.company, g.broker_ledger_guid, g.broker_ledger_name,
                    g.shares_ledger_guid, g.shares_ledger_name, g.godown, g.net_obligation,
                    g.narration, g.tally_voucher_id, g.deleted, g.deleted_comment,
                    i.file_name, i.imported_at, g.etf_ledger_guid, g.etf_ledger_name,
                    g.capital_ledger_guid, g.capital_ledger_name,
                    g.parent_stock_item, g.demerger_cost_bps,
                    g.split_ratio_from, g.split_ratio_to,
                    g.right_issue_rate, g.suspense_ledger_guid, g.suspense_ledger_name,
                    g.stcg_ledger_guid, g.stcg_ledger_name,
                    g.ltcg_ledger_guid, g.ltcg_ledger_name
             FROM trade_groups g JOIN trade_imports i ON i.id = g.import_id
             WHERE g.id = ?1",
            [id],
            |r| {
                Ok(TradeGroupRow {
                    id: r.get(0)?,
                    broker: r.get(1)?,
                    investor: r.get(2)?,
                    demat: r.get(3)?,
                    trade_date: r.get(4)?,
                    contract_no: r.get(5)?,
                    source_kind: r.get(6)?,
                    company: r.get(7)?,
                    broker_ledger_guid: r.get(8)?,
                    broker_ledger_name: r.get(9)?,
                    shares_ledger_guid: r.get(10)?,
                    shares_ledger_name: r.get(11)?,
                    etf_ledger_guid: r.get(20)?,
                    etf_ledger_name: r.get(21)?,
                    capital_ledger_guid: r.get(22)?,
                    capital_ledger_name: r.get(23)?,
                    parent_stock_item: r.get(24)?,
                    demerger_cost_bps: r.get(25)?,
                    split_ratio_from: r.get(26)?,
                    split_ratio_to: r.get(27)?,
                    right_issue_rate: r.get(28)?,
                    suspense_ledger_guid: r.get(29)?,
                    suspense_ledger_name: r.get(30)?,
                    stcg_ledger_guid: r.get(31)?,
                    stcg_ledger_name: r.get(32)?,
                    ltcg_ledger_guid: r.get(33)?,
                    ltcg_ledger_name: r.get(34)?,
                    godown: r.get(12)?,
                    net_obligation: r.get(13)?,
                    narration: r.get(14)?,
                    tally_voucher_id: r.get(15)?,
                    deleted: r.get::<_, i64>(16)? != 0,
                    deleted_comment: r.get(17)?,
                    file_name: r.get(18)?,
                    imported_at: r.get(19)?,
                    trades: Vec::new(),
                    charges: Vec::new(),
                })
            },
        )
        .optional()?;
    let Some(mut head) = head else { return Ok(None) };

    let mut stmt = conn.prepare(
        "SELECT id, isin, symbol, security_name, action, corporate_action, quantity, rate,
                amount, exchange, order_no, trade_ref, stock_item, dedupe_key
         FROM trade_lines WHERE group_id = ?1 ORDER BY id",
    )?;
    head.trades = stmt
        .query_map([id], |r| {
            Ok(TradeLine {
                id: r.get(0)?,
                isin: r.get(1)?,
                symbol: r.get(2)?,
                security_name: r.get(3)?,
                action: r.get(4)?,
                corporate_action: r.get(5)?,
                quantity: r.get(6)?,
                rate: r.get(7)?,
                amount: r.get(8)?,
                exchange: r.get(9)?,
                order_no: r.get(10)?,
                trade_ref: r.get(11)?,
                stock_item: r.get(12)?,
                dedupe_key: r.get(13)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    let mut stmt = conn.prepare(
        "SELECT id, kind, name, amount, ledger_guid, ledger_name,
                deductible, split_method, split_custom
         FROM trade_charges WHERE group_id = ?1 ORDER BY id",
    )?;
    head.charges = stmt
        .query_map([id], |r| {
            Ok(TradeCharge {
                id: r.get(0)?,
                kind: r.get(1)?,
                name: r.get(2)?,
                amount: r.get(3)?,
                ledger_guid: r.get(4)?,
                ledger_name: r.get(5)?,
                deductible: r.get::<_, i64>(6)? != 0,
                split_method: r.get(7)?,
                split_custom: r.get(8)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;

    Ok(Some(head))
}

/// Apply review-screen edits (company/ledgers/narration + per-charge ledgers
/// + per-line stock items) atomically. Pushed or deleted groups are read-only.
pub fn apply_review_patch(conn: &mut Connection, patch: &TradeReviewPatch) -> Result<()> {
    let tx = conn.transaction()?;
    let (deleted, pushed): (i64, Option<String>) = tx
        .query_row(
            "SELECT deleted, tally_voucher_id FROM trade_groups WHERE id = ?1",
            [patch.group_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
    if deleted != 0 {
        return Err(Error::InvalidInput("this trade group is deleted; restore it first".into()));
    }
    if pushed.is_some() {
        return Err(Error::InvalidInput("this trade group was pushed to Tally and is read-only".into()));
    }

    tx.execute(
        "UPDATE trade_groups SET
            company = ?2, broker_ledger_guid = ?3, broker_ledger_name = ?4,
            shares_ledger_guid = ?5, shares_ledger_name = ?6, godown = ?7, narration = ?8,
            etf_ledger_guid = ?9, etf_ledger_name = ?10,
            capital_ledger_guid = ?11, capital_ledger_name = ?12,
            parent_stock_item = ?13, demerger_cost_bps = ?14,
            split_ratio_from = ?15, split_ratio_to = ?16,
            right_issue_rate = ?17, suspense_ledger_guid = ?18, suspense_ledger_name = ?19,
            stcg_ledger_guid = ?20, stcg_ledger_name = ?21,
            ltcg_ledger_guid = ?22, ltcg_ledger_name = ?23
         WHERE id = ?1",
        params![
            patch.group_id,
            patch.company,
            patch.broker_ledger_guid,
            patch.broker_ledger_name,
            patch.shares_ledger_guid,
            patch.shares_ledger_name,
            patch.godown,
            patch.narration,
            patch.etf_ledger_guid,
            patch.etf_ledger_name,
            patch.capital_ledger_guid,
            patch.capital_ledger_name,
            patch.parent_stock_item.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            patch.demerger_cost_bps,
            patch.split_ratio_from,
            patch.split_ratio_to,
            patch.right_issue_rate,
            patch.suspense_ledger_guid,
            patch.suspense_ledger_name,
            patch.stcg_ledger_guid,
            patch.stcg_ledger_name,
            patch.ltcg_ledger_guid,
            patch.ltcg_ledger_name,
        ],
    )?;
    for c in &patch.charges {
        if !matches!(c.split_method.as_str(), "evenly" | "proportional" | "custom") {
            return Err(Error::InvalidInput(format!(
                "unknown charge split method {:?}",
                c.split_method
            )));
        }
        // Only keep a custom breakdown when the method is custom.
        let custom = if c.split_method == "custom" {
            c.split_custom.as_deref().map(str::trim).filter(|s| !s.is_empty())
        } else {
            None
        };
        let n = tx.execute(
            "UPDATE trade_charges
                SET ledger_guid = ?2, ledger_name = ?3,
                    deductible = ?4, split_method = ?5, split_custom = ?6
             WHERE id = ?1 AND group_id = ?7",
            params![
                c.id,
                c.ledger_guid,
                c.ledger_name,
                c.deductible as i64,
                c.split_method,
                custom,
                patch.group_id,
            ],
        )?;
        if n == 0 {
            return Err(Error::InvalidInput(format!(
                "charge {} does not belong to this trade group",
                c.id
            )));
        }
    }
    for l in &patch.lines {
        if l.stock_item.trim().is_empty() {
            return Err(Error::InvalidInput("stock item cannot be blank".into()));
        }
        let n = tx.execute(
            "UPDATE trade_lines SET stock_item = ?2 WHERE id = ?1 AND group_id = ?3",
            params![l.id, l.stock_item.trim(), patch.group_id],
        )?;
        if n == 0 {
            return Err(Error::InvalidInput(format!(
                "trade line {} does not belong to this trade group",
                l.id
            )));
        }
    }
    tx.commit()?;
    Ok(())
}

/// Soft-delete a group (comment required, matching the app-wide rule).
pub fn delete_group(conn: &Connection, id: i64, comment: &str) -> Result<()> {
    if comment.trim().is_empty() {
        return Err(Error::InvalidInput("a comment is required to delete a trade group".into()));
    }
    let n = conn.execute(
        "UPDATE trade_groups SET deleted = 1, deleted_comment = ?2
         WHERE id = ?1 AND deleted = 0 AND tally_voucher_id IS NULL",
        params![id, comment.trim()],
    )?;
    if n == 0 {
        return Err(Error::InvalidInput(
            "trade group not found, already deleted, or pushed to Tally".into(),
        ));
    }
    Ok(())
}

pub fn restore_group(conn: &Connection, id: i64) -> Result<()> {
    let n = conn.execute(
        "UPDATE trade_groups SET deleted = 0, deleted_comment = NULL WHERE id = ?1 AND deleted = 1",
        [id],
    )?;
    if n == 0 {
        return Err(Error::InvalidInput("trade group not found or not deleted".into()));
    }
    Ok(())
}

// --- Push to Tally ---------------------------------------------------------

/// Distinct companies that have at least one pending (active, unpushed) trade
/// group, ordered by name. Groups with no company assigned are excluded (they
/// can't be pushed).
pub fn companies_with_pending(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT company FROM trade_groups
         WHERE deleted = 0 AND tally_voucher_id IS NULL AND company IS NOT NULL AND company <> ''
         ORDER BY company",
    )?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(names)
}

/// Pending (active, unpushed) groups of a company, chronological, with their
/// lines and charges — the push candidates.
pub fn groups_to_push(conn: &Connection, company: &str) -> Result<Vec<TradeGroupRow>> {
    let mut stmt = conn.prepare(
        "SELECT g.id FROM trade_groups g
         WHERE g.deleted = 0 AND g.tally_voucher_id IS NULL AND g.company = ?1
         ORDER BY g.trade_date, g.id",
    )?;
    let ids: Vec<i64> = stmt
        .query_map([company], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    ids.into_iter()
        .map(|id| {
            group_row(conn, id)?
                .ok_or_else(|| Error::InvalidInput(format!("trade group {id} vanished")))
        })
        .collect()
}

/// Stamp a group as pushed (records the Tally REMOTEID). Idempotent: only an
/// active, not-yet-pushed group is updated.
pub fn mark_group_pushed(conn: &Connection, group_id: i64, remote_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE trade_groups SET tally_voucher_id = ?2
         WHERE id = ?1 AND deleted = 0 AND tally_voucher_id IS NULL",
        params![group_id, remote_id],
    )?;
    Ok(())
}

/// Record a trade-voucher push attempt (request + response XML) for audit.
pub fn log_trade_voucher(
    conn: &Connection,
    group_id: i64,
    request_xml: &str,
    response_xml: Option<&str>,
    ok: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO trade_voucher_log (group_id, request_xml, response_xml, ok)
         VALUES (?1, ?2, ?3, ?4)",
        params![group_id, request_xml, response_xml, ok as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ConfirmTradeGroup;
    use chrono::NaiveDate;

    fn line(symbol: &str, isin: &str, action: &str, qty: i64, amount: i64) -> TradeLine {
        TradeLine {
            id: 0,
            isin: Some(isin.into()),
            symbol: symbol.into(),
            security_name: None,
            action: action.into(),
            corporate_action: None,
            quantity: qty,
            rate: 1_000_000,
            amount,
            exchange: Some("NSE".into()),
            order_no: None,
            trade_ref: None,
            stock_item: symbol.into(),
            dedupe_key: String::new(),
        }
    }

    fn group(investor: &str, date: &str, trades: Vec<TradeLine>) -> ConfirmTradeGroup {
        ConfirmTradeGroup {
            broker: "zerodha".into(),
            investor: investor.into(),
            demat: Some("GX6889".into()),
            trade_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            contract_no: None,
            source_kind: "contractNote".into(),
            trades,
            charges: vec![charge("stt", "STT", 3400)],
            net_obligation: None,
            company: None,
            broker_ledger_guid: None,
            broker_ledger_name: None,
            shares_ledger_guid: None,
            shares_ledger_name: None,
            etf_ledger_guid: None,
            etf_ledger_name: None,
            capital_ledger_guid: None,
            capital_ledger_name: None,
            stcg_ledger_guid: None,
            stcg_ledger_name: None,
            ltcg_ledger_guid: None,
            ltcg_ledger_name: None,
            godown: None,
            resolution: None,
        }
    }

    fn charge(kind: &str, name: &str, amount: i64) -> TradeCharge {
        TradeCharge {
            id: 0,
            kind: kind.into(),
            name: name.into(),
            amount,
            ledger_guid: None,
            ledger_name: None,
            deductible: crate::trades::charge_deductible_default(kind),
            split_method: crate::trades::charge_split_default(kind).into(),
            split_custom: None,
        }
    }

    fn file(name: &str, hash: &str, groups: Vec<ConfirmTradeGroup>) -> ConfirmTradeFile {
        ConfirmTradeFile {
            file_name: name.into(),
            file_hash: hash.into(),
            broker: "zerodha".into(),
            groups,
        }
    }

    #[test]
    fn a_credit_charge_amount_round_trips_negative() {
        // A rounding/rebate charge can be a credit (negative amount) rather
        // than a cost — the trade_charges.amount column must accept it (the
        // original `CHECK (amount >= 0)` would have rejected this insert).
        let mut conn = crate::db::open_in_memory().unwrap();
        let mut g = group("NAVIN", "2024-10-16", vec![
            line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
        ]);
        g.charges.push(charge("other", "Rounding", -24));
        save_file(&mut conn, &file("a.xlsx", "hash-credit", vec![g])).unwrap();

        let saved = &list_groups(&conn, false).unwrap()[0];
        let rounding = saved.charges.iter().find(|c| c.name == "Rounding").unwrap();
        assert_eq!(rounding.amount, -24);
    }

    #[test]
    fn save_list_roundtrip_and_file_idempotency() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let f = file(
            "a.xlsx",
            "hash-a",
            vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
                line("JSWINFRA", "INE880J01026", "buy", 50, 1_618_750),
            ])],
        );
        let out = save_file(&mut conn, &f).unwrap();
        assert_eq!(out.saved_groups, 1);
        assert_eq!(out.saved_trades, 2);

        let groups = list_groups(&conn, false).unwrap();
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(g.file_name, "a.xlsx");
        assert_eq!(g.trades.len(), 2);
        assert_eq!(g.charges.len(), 1);
        assert!(g.trades[0].dedupe_key.starts_with("zerodha|gx6889|ine021a01026|2024-10-16|"));

        // Same file again: rejected on the hash.
        assert!(save_file(&mut conn, &f).is_err());
    }

    #[test]
    fn repeated_keys_within_one_file_are_not_conflicts() {
        let mut conn = crate::db::open_in_memory().unwrap();
        // 3 partial lots of the same corporate action: same identity key.
        let lots = vec![
            group("KISHAN", "2025-10-14", vec![line("TMCV", "INE1TAE01010", "corporateAction", 6, 81_988)]),
            group("KISHAN", "2025-10-14", vec![line("TMCV", "INE1TAE01010", "corporateAction", 50, 441_084)]),
            group("KISHAN", "2025-10-14", vec![line("TMCV", "INE1TAE01010", "corporateAction", 5, 79_791)]),
        ];
        let out = save_file(&mut conn, &file("rpt.xls", "hash-rpt", lots)).unwrap();
        assert_eq!(out.saved_groups, 3);
        assert_eq!(out.skipped_groups, 0);
    }

    #[test]
    fn conflict_flow_keep_old_and_keep_new() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_file(
            &mut conn,
            &file("old.xml", "hash-old", vec![group("NAVIN", "2023-10-10", vec![
                line("JUBLPHARMA", "INE700A01033", "sell", 10, 424_850),
                line("SUMICHEM", "INE258G01013", "sell", 40, 1_705_800),
            ])]),
        )
        .unwrap();

        // The overlapping re-import: one common share + one new share.
        let mut newer = group("NAVIN", "2023-10-10", vec![
            line("JUBLPHARMA", "INE700A01033", "sell", 30, 1_274_350),
            line("HDFCBANK", "INE040A01034", "buy", 10, 1_477_550),
        ]);

        // Unresolved -> the file is rejected whole.
        let err = save_file(&mut conn, &file("new.xlsx", "hash-new1", vec![newer.clone()]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("clash"), "{err}");
        assert!(find_import_by_hash(&conn, "hash-new1").unwrap().is_none(), "rolled back");

        // The conflict itself reports the old group and the common key.
        let keys: Vec<String> = newer
            .trades
            .iter()
            .map(|t| {
                crate::trades::dedupe_key(
                    "zerodha", Some("GX6889"), "NAVIN", t.isin.as_deref(), &t.symbol,
                    newer.trade_date,
                )
            })
            .collect();
        let conflict = find_conflicts(&conn, &keys, None).unwrap().unwrap();
        assert_eq!(conflict.existing_groups.len(), 1);
        assert_eq!(conflict.common_keys.len(), 1);
        assert!(conflict.common_keys[0].contains("ine700a01033"));

        // keepOld: the incoming group is skipped.
        newer.resolution = Some("keepOld".into());
        let out = save_file(&mut conn, &file("new.xlsx", "hash-new2", vec![newer.clone()])).unwrap();
        assert_eq!((out.saved_groups, out.skipped_groups), (0, 1));
        assert_eq!(list_groups(&conn, false).unwrap().len(), 1);

        // keepNew: the old group is superseded (soft-deleted), the new saved.
        newer.resolution = Some("keepNew".into());
        let out = save_file(&mut conn, &file("new3.xlsx", "hash-new3", vec![newer])).unwrap();
        assert_eq!((out.saved_groups, out.superseded_groups), (1, 1));
        let active = list_groups(&conn, false).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].file_name, "new3.xlsx");
        let all = list_groups(&conn, true).unwrap();
        assert_eq!(all.len(), 2);
        let old = all.iter().find(|g| g.file_name == "old.xml").unwrap();
        assert!(old.deleted);
        assert!(old.deleted_comment.as_deref().unwrap().contains("Superseded"));
    }

    #[test]
    fn push_candidates_and_marking() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_file(
            &mut conn,
            &file("a.xlsx", "h", vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
            ])]),
        )
        .unwrap();
        let gid = list_groups(&conn, false).unwrap()[0].id;

        // No company assigned yet -> not a push candidate.
        assert!(companies_with_pending(&conn).unwrap().is_empty());

        // Assign a company via the review patch.
        apply_review_patch(
            &mut conn,
            &TradeReviewPatch {
                group_id: gid,
                company: Some("Navin Hasmukhlal Desai 2425".into()),
                broker_ledger_guid: None,
                broker_ledger_name: None,
                shares_ledger_guid: None,
                shares_ledger_name: None,
                etf_ledger_guid: None,
                etf_ledger_name: None,
                capital_ledger_guid: None,
                capital_ledger_name: None,
                parent_stock_item: None,
                demerger_cost_bps: None,
                split_ratio_from: None,
                split_ratio_to: None,
                right_issue_rate: None,
                suspense_ledger_guid: None,
                suspense_ledger_name: None,
                stcg_ledger_guid: None,
                stcg_ledger_name: None,
                ltcg_ledger_guid: None,
                ltcg_ledger_name: None,
                godown: None,
                narration: None,
                charges: vec![],
                lines: vec![],
            },
        )
        .unwrap();

        assert_eq!(companies_with_pending(&conn).unwrap(), vec!["Navin Hasmukhlal Desai 2425"]);
        let pending = groups_to_push(&conn, "Navin Hasmukhlal Desai 2425").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, gid);

        // Mark pushed + log, then it drops out and becomes review-locked.
        log_trade_voucher(&conn, gid, "<req/>", Some("<resp/>"), true).unwrap();
        mark_group_pushed(&conn, gid, "TALLYBRIDGE-TRADE-1").unwrap();
        assert!(companies_with_pending(&conn).unwrap().is_empty());
        assert!(groups_to_push(&conn, "Navin Hasmukhlal Desai 2425").unwrap().is_empty());
        let g = group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.tally_voucher_id.as_deref(), Some("TALLYBRIDGE-TRADE-1"));

        let logged: i64 = conn
            .query_row("SELECT COUNT(*) FROM trade_voucher_log WHERE group_id = ?1", [gid], |r| r.get(0))
            .unwrap();
        assert_eq!(logged, 1);
    }

    #[test]
    fn review_patch_and_delete_restore() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_file(
            &mut conn,
            &file("a.xlsx", "h", vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
            ])]),
        )
        .unwrap();
        let g = &list_groups(&conn, false).unwrap()[0];
        let (gid, line_id, charge_id) = (g.id, g.trades[0].id, g.charges[0].id);

        apply_review_patch(
            &mut conn,
            &TradeReviewPatch {
                group_id: gid,
                company: Some("Navin Hasmukhlal Desai 2425".into()),
                broker_ledger_guid: Some("bl-guid".into()),
                broker_ledger_name: Some("Broker - Zerodha".into()),
                shares_ledger_guid: Some("sh-guid".into()),
                shares_ledger_name: Some("Shares".into()),
                etf_ledger_guid: None,
                etf_ledger_name: Some("ETF".into()),
                capital_ledger_guid: None,
                capital_ledger_name: None,
                parent_stock_item: None,
                demerger_cost_bps: None,
                split_ratio_from: None,
                split_ratio_to: None,
                right_issue_rate: None,
                suspense_ledger_guid: None,
                suspense_ledger_name: None,
                stcg_ledger_guid: None,
                stcg_ledger_name: None,
                ltcg_ledger_guid: None,
                ltcg_ledger_name: None,
                godown: Some("Zerodha Broking".into()),
                narration: Some("Contract booked".into()),
                charges: vec![crate::models::ChargeLedgerPatch {
                    id: charge_id,
                    ledger_guid: Some("stt-guid".into()),
                    ledger_name: Some("Exps - (Trading) STT".into()),
                    deductible: false,
                    split_method: "proportional".into(),
                    split_custom: None,
                }],
                lines: vec![crate::models::LineStockPatch {
                    id: line_id,
                    stock_item: "ASIAN PAINTS".into(),
                }],
            },
        )
        .unwrap();
        let g = group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.company.as_deref(), Some("Navin Hasmukhlal Desai 2425"));
        assert_eq!(g.trades[0].stock_item, "ASIAN PAINTS");
        assert_eq!(g.charges[0].ledger_name.as_deref(), Some("Exps - (Trading) STT"));

        // A patch aimed at another group's charge id is rejected.
        assert!(apply_review_patch(
            &mut conn,
            &TradeReviewPatch {
                group_id: gid,
                company: None,
                broker_ledger_guid: None,
                broker_ledger_name: None,
                shares_ledger_guid: None,
                shares_ledger_name: None,
                etf_ledger_guid: None,
                etf_ledger_name: None,
                capital_ledger_guid: None,
                capital_ledger_name: None,
                parent_stock_item: None,
                demerger_cost_bps: None,
                split_ratio_from: None,
                split_ratio_to: None,
                right_issue_rate: None,
                suspense_ledger_guid: None,
                suspense_ledger_name: None,
                stcg_ledger_guid: None,
                stcg_ledger_name: None,
                ltcg_ledger_guid: None,
                ltcg_ledger_name: None,
                godown: None,
                narration: None,
                charges: vec![crate::models::ChargeLedgerPatch {
                    id: 999,
                    ledger_guid: None,
                    ledger_name: None,
                    deductible: true,
                    split_method: "proportional".into(),
                    split_custom: None,
                }],
                lines: vec![],
            },
        )
        .is_err());

        assert!(delete_group(&conn, gid, "").is_err(), "comment required");
        delete_group(&conn, gid, "wrong file").unwrap();
        assert!(list_groups(&conn, false).unwrap().is_empty());
        // Deleted groups are read-only until restored.
        assert!(apply_review_patch(
            &mut conn,
            &TradeReviewPatch {
                group_id: gid,
                company: None,
                broker_ledger_guid: None,
                broker_ledger_name: None,
                shares_ledger_guid: None,
                shares_ledger_name: None,
                etf_ledger_guid: None,
                etf_ledger_name: None,
                capital_ledger_guid: None,
                capital_ledger_name: None,
                parent_stock_item: None,
                demerger_cost_bps: None,
                split_ratio_from: None,
                split_ratio_to: None,
                right_issue_rate: None,
                suspense_ledger_guid: None,
                suspense_ledger_name: None,
                stcg_ledger_guid: None,
                stcg_ledger_name: None,
                ltcg_ledger_guid: None,
                ltcg_ledger_name: None,
                godown: None,
                narration: None,
                charges: vec![],
                lines: vec![],
            }
        )
        .is_err());
        restore_group(&conn, gid).unwrap();
        assert_eq!(list_groups(&conn, false).unwrap().len(), 1);
    }
}
