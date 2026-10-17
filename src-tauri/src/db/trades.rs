//! Persistence for trade imports (groups, lines, charges).
//!
//! **Duplicates** are detected against still-active groups only (a
//! soft-deleted group never blocks a re-import) on three identities: the
//! file's SHA-256, the contract-note number (per broker), and each trade's
//! `dedupe_key` = broker|demat|share|date|investor. A key can legitimately
//! repeat *within* one file (several orders of the same share in a day), so a
//! clash only counts against groups from **other** imports. A duplicate file
//! is refused unless the user **overwrites** it with a reason — the earlier
//! groups are then soft-deleted with that reason (never a group already pushed
//! to Tally).

use std::collections::{BTreeSet, HashSet};

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{Error, Result};
use crate::models::{
    ConflictGroup, TradeAdvancedEdit, TradeCharge, TradeDuplicate, TradeGroupRow, TradeLine,
    TradeSourceInfo,
};
use crate::trades::ParsedTradeGroup;

/// Settings key: per-kind deductible-from-capital-gains defaults, JSON
/// `{kind: bool}`. Kinds absent fall back to the built-in rule
/// (`trades::charge_deductible_default`: everything but STT).
pub const DEDUCTIBLE_SETTING_KEY: &str = "trades.deductibleDefaults";

/// The user's per-kind deductible overrides.
pub fn deductible_overrides(conn: &Connection) -> Result<std::collections::HashMap<String, bool>> {
    Ok(crate::db::store::get_setting(conn, DEDUCTIBLE_SETTING_KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

/// The deductible default for a charge kind (override, else built-in).
pub fn deductible_default(conn: &Connection, kind: &str) -> Result<bool> {
    Ok(deductible_overrides(conn)?
        .get(kind)
        .copied()
        .unwrap_or_else(|| crate::trades::charge_deductible_default(kind)))
}

/// The import id for a file already saved (whole-file idempotency).
#[cfg(test)]
pub fn find_import_by_hash(conn: &Connection, file_hash: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM trade_imports WHERE file_hash = ?1", [file_hash], |r| r.get(0))
        .optional()?)
}

/// Active groups from other imports that share any of the given trade keys.
/// `exclude_import` skips one import (the group's own, on an edit).
pub fn clashing_groups(
    conn: &Connection,
    keys: &[String],
    exclude_import: Option<i64>,
) -> Result<Vec<(i64, String)>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; keys.len()].join(",");
    let sql = format!(
        "SELECT DISTINCT g.id, l.dedupe_key FROM trade_groups g
         JOIN trade_lines l ON l.group_id = g.id
         WHERE g.deleted = 0 AND l.dedupe_key IN ({placeholders})
           AND (?{n} IS NULL OR g.import_id <> ?{n})
         ORDER BY g.id",
        n = keys.len() + 1,
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut bound: Vec<&dyn rusqlite::ToSql> = keys.iter().map(|k| k as &dyn rusqlite::ToSql).collect();
    bound.push(&exclude_import);
    let rows = stmt
        .query_map(bound.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Whitespace-free lowercase contract number (the duplicate identity).
pub fn norm_contract_no(s: &str) -> String {
    s.split_whitespace().collect::<String>().to_lowercase()
}

/// The identity keys of a parsed group's trades under a broker slug.
pub fn group_keys(broker: &str, g: &ParsedTradeGroup) -> Vec<String> {
    g.trades
        .iter()
        .map(|t| {
            crate::trades::dedupe_key(broker, g.demat.as_deref(), &g.investor, t.isin.as_deref(), &t.symbol, g.trade_date)
        })
        .collect()
}

/// How a file to import duplicates still-active earlier imports (None =
/// not a duplicate). Soft-deleted groups are ignored throughout.
pub fn find_duplicates(
    conn: &Connection,
    broker: &str,
    file_hash: &str,
    groups: &[ParsedTradeGroup],
) -> Result<Option<TradeDuplicate>> {
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    let mut dup = TradeDuplicate::default();

    let mut stmt = conn.prepare(
        "SELECT g.id FROM trade_groups g JOIN trade_imports i ON i.id = g.import_id
         WHERE i.file_hash = ?1 AND g.deleted = 0",
    )?;
    let same: Vec<i64> = stmt.query_map([file_hash], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    dup.same_file = !same.is_empty();
    ids.extend(same);

    let mut stmt = conn.prepare(
        "SELECT id FROM trade_groups
         WHERE deleted = 0 AND broker = ?1 AND contract_no IS NOT NULL
           AND lower(replace(replace(contract_no, ' ', ''), char(9), '')) = ?2",
    )?;
    for g in groups {
        let Some(no) = g.contract_no.as_deref().map(norm_contract_no).filter(|n| !n.is_empty()) else {
            continue;
        };
        let hits: Vec<i64> = stmt.query_map(params![broker, no], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        if !hits.is_empty() && !dup.contract_nos.contains(g.contract_no.as_ref().unwrap()) {
            dup.contract_nos.push(g.contract_no.clone().unwrap_or_default());
        }
        ids.extend(hits);
    }

    let keys: Vec<String> = groups.iter().flat_map(|g| group_keys(broker, g)).collect();
    let clashes = clashing_groups(conn, &keys, None)?;
    let clashing_keys: HashSet<&str> = clashes.iter().map(|(_, k)| k.as_str()).collect();
    dup.common_trades = keys.iter().filter(|k| clashing_keys.contains(k.as_str())).count();
    ids.extend(clashes.iter().map(|(id, _)| *id));

    if ids.is_empty() {
        return Ok(None);
    }
    for id in ids {
        let g = group_row(conn, id)?.ok_or_else(|| Error::InvalidInput(format!("trade group {id} vanished")))?;
        dup.pushed |= g.tally_voucher_id.is_some();
        dup.existing_groups.push(ConflictGroup {
            group_id: g.id,
            file_name: g.file_name,
            imported_at: g.imported_at,
            contract_no: g.contract_no,
            trade_date: g.trade_date,
            investor: g.investor,
            pushed: g.tally_voucher_id.is_some(),
            trades: g.trades,
        });
    }
    Ok(Some(dup))
}

/// A parsed, reconciled contract-note file to persist.
#[derive(Debug, Clone)]
pub struct NewTradeFile {
    pub file_name: String,
    pub file_hash: String,
    /// Broker slug (part of every trade's identity).
    pub broker: String,
    pub groups: Vec<ParsedTradeGroup>,
    /// The figures came from the Claude Code fallback (re-reconciled).
    pub ai_corrected: bool,
    /// Required when the file duplicates active earlier imports.
    pub overwrite_reason: Option<String>,
    /// The original document (extension, bytes), kept for the review screen.
    pub source: Option<(String, Vec<u8>)>,
}

/// Outcome of saving one file.
#[derive(Debug, Default)]
pub struct FileSaveOutcome {
    pub import_id: i64,
    pub saved_groups: usize,
    pub saved_trades: usize,
    pub superseded_groups: usize,
}

/// Persist one file in a transaction. Duplicates are re-detected here (the
/// preview is never trusted): a duplicate needs an overwrite reason, and a
/// duplicate of a group already pushed to Tally is refused outright. Only
/// plain buy/sell lines are accepted — corporate actions, IPO and off-market
/// transfers are parked. Nothing is assigned (company, ledgers, …) — that is
/// Classify Trades' job.
pub fn save_file(conn: &mut Connection, file: &NewTradeFile) -> Result<FileSaveOutcome> {
    if file.broker.trim().is_empty() {
        return Err(Error::InvalidInput(format!("{}: the broker is not identified", file.file_name)));
    }
    if file.groups.is_empty() {
        return Err(Error::InvalidInput(format!("{}: no contract notes to import", file.file_name)));
    }
    for g in &file.groups {
        if g.investor.trim().is_empty() {
            return Err(Error::InvalidInput(format!("{}: a contract note has no investor", file.file_name)));
        }
        if g.trades.is_empty() {
            return Err(Error::InvalidInput(format!("{}: a contract note has no trades", file.file_name)));
        }
        for t in &g.trades {
            if t.action != "buy" && t.action != "sell" {
                return Err(Error::InvalidInput(format!(
                    "{}: {} is not a plain buy/sell — corporate actions, IPO and off-market \
                     transfers are not imported",
                    file.file_name, t.symbol
                )));
            }
            if t.quantity <= 0 || t.amount <= 0 {
                return Err(Error::InvalidInput(
                    "trade quantity/amount must be positive (direction is the action)".into(),
                ));
            }
        }
    }
    let reason = file.overwrite_reason.as_deref().map(str::trim).filter(|r| !r.is_empty());

    let tx = conn.transaction()?;
    let mut out = FileSaveOutcome::default();

    if let Some(dup) = find_duplicates(&tx, &file.broker, &file.file_hash, &file.groups)? {
        if dup.pushed {
            return Err(Error::InvalidInput(format!(
                "{}: it duplicates trades already pushed to Tally — it can't be overwritten",
                file.file_name
            )));
        }
        let Some(reason) = reason else {
            return Err(Error::InvalidInput(format!(
                "{}: already imported — remove it, or overwrite the earlier import with a reason",
                file.file_name
            )));
        };
        for old in &dup.existing_groups {
            out.superseded_groups += tx.execute(
                "UPDATE trade_groups SET deleted = 1, deleted_comment = ?2
                 WHERE id = ?1 AND deleted = 0 AND tally_voucher_id IS NULL",
                params![old.group_id, format!("Overwritten by re-import of {}: {reason}", file.file_name)],
            )?;
        }
    }

    // An earlier import of the identical file (its groups all deleted or just
    // overwritten) keeps its row for the audit trail, but releases the hash.
    tx.execute(
        "UPDATE trade_imports SET file_hash = file_hash || '~superseded~' || id WHERE file_hash = ?1",
        [&file.file_hash],
    )?;
    tx.execute(
        "INSERT INTO trade_imports (file_name, file_hash, broker, group_count, override_comment, ai_corrected)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            file.file_name,
            file.file_hash,
            file.broker,
            file.groups.len() as i64,
            reason,
            file.ai_corrected as i64
        ],
    )?;
    let import_id = tx.last_insert_rowid();
    out.import_id = import_id;

    for group in &file.groups {
        let keys = group_keys(&file.broker, group);
        tx.execute(
            "INSERT INTO trade_groups
                (import_id, broker, investor, demat, trade_date, contract_no, source_kind, net_obligation)
             VALUES (?1,?2,?3,?4,?5,?6,'contractNote',?7)",
            params![
                import_id,
                file.broker,
                group.investor.trim(),
                group.demat.as_deref().map(str::trim).filter(|d| !d.is_empty()),
                group.trade_date,
                group.contract_no.as_deref().map(str::trim).filter(|c| !c.is_empty()),
                group.net_obligation,
            ],
        )?;
        let group_id = tx.last_insert_rowid();

        for (t, key) in group.trades.iter().zip(&keys) {
            tx.execute(
                "INSERT INTO trade_lines
                    (group_id, isin, symbol, security_name, action, corporate_action,
                     quantity, rate, amount, exchange, order_no, trade_ref, stock_item, dedupe_key,
                     stock_item_guid)
                 VALUES (?1,?2,?3,?4,?5,NULL,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    group_id,
                    t.isin,
                    t.symbol,
                    t.security_name,
                    t.action,
                    t.quantity,
                    t.rate,
                    t.amount,
                    t.exchange,
                    t.order_no,
                    t.trade_ref,
                    if t.stock_item.trim().is_empty() { &t.symbol } else { &t.stock_item },
                    key,
                    t.stock_item_guid,
                ],
            )?;
            out.saved_trades += 1;
        }
        for c in &group.charges {
            // Deductibility and split method are derived from the kind (STT
            // non-deductible, brokerage split evenly, else proportional); the
            // review screen edits them afterwards. Sign preserved: a charge is
            // usually a positive cost, but a rounding/rebate line can be a
            // negative credit.
            tx.execute(
                "INSERT INTO trade_charges
                    (group_id, kind, name, amount, ledger_guid, ledger_name,
                     deductible, split_method, split_custom)
                 VALUES (?1,?2,?3,?4,NULL,NULL,?5,?6,NULL)",
                params![
                    group_id,
                    c.kind,
                    c.name,
                    c.amount,
                    deductible_default(&tx, &c.kind)? as i64,
                    crate::trades::charge_split_default(&c.kind),
                ],
            )?;
        }
        out.saved_groups += 1;
    }

    if let Some((ext, bytes)) = &file.source {
        store_source(&tx, import_id, ext, bytes)?;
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
                    g.ltcg_ledger_guid, g.ltcg_ledger_name, g.import_id,
                    g.dividend_ledger_guid, g.dividend_ledger_name,
                    g.godown_guid, g.parent_stock_item_guid, g.push_override_comment
             FROM trade_groups g JOIN trade_imports i ON i.id = g.import_id
             WHERE g.id = ?1",
            [id],
            |r| {
                Ok(TradeGroupRow {
                    id: r.get(0)?,
                    import_id: r.get(35)?,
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
                    parent_stock_item_guid: r.get(39)?,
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
                    dividend_ledger_guid: r.get(36)?,
                    dividend_ledger_name: r.get(37)?,
                    godown_guid: r.get(38)?,
                    godown: r.get(12)?,
                    net_obligation: r.get(13)?,
                    narration: r.get(14)?,
                    tally_voucher_id: r.get(15)?,
                    push_override_comment: r.get(40)?,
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
                amount, exchange, order_no, trade_ref, stock_item, dedupe_key, stock_item_guid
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
                stock_item_guid: r.get(14)?,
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

// --- Auto-classify review ---------------------------------------------------

/// Fail unless the group is active and not yet pushed (editable).
fn ensure_editable(conn: &Connection, group_id: i64) -> Result<()> {
    let (deleted, pushed): (i64, Option<String>) = conn
        .query_row(
            "SELECT deleted, tally_voucher_id FROM trade_groups WHERE id = ?1",
            [group_id],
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
    Ok(())
}

/// Write one assignment slot's value (see `trades::classify::slots` for the
/// slot names). Ledger slots store GUID + name; company, godown and stock
/// items are referenced by name in this schema (the learner remembers their
/// GUIDs separately). `None` clears the slot (a stock item falls back to the
/// line's symbol, since it can't be blank).
pub fn set_slot_value(
    conn: &Connection,
    group_id: i64,
    slot: &str,
    value: Option<(&str, &str)>,
) -> Result<()> {
    ensure_editable(conn, group_id)?;
    let (guid, name) = match value {
        Some((g, n)) => (Some(g), Some(n)),
        None => (None, None),
    };
    let ledger_cols = match slot {
        "brokerLedger" => Some(("broker_ledger_guid", "broker_ledger_name")),
        "sharesLedger" => Some(("shares_ledger_guid", "shares_ledger_name")),
        "etfLedger" => Some(("etf_ledger_guid", "etf_ledger_name")),
        "capitalLedger" => Some(("capital_ledger_guid", "capital_ledger_name")),
        "stcgLedger" => Some(("stcg_ledger_guid", "stcg_ledger_name")),
        "ltcgLedger" => Some(("ltcg_ledger_guid", "ltcg_ledger_name")),
        "dividendLedger" => Some(("dividend_ledger_guid", "dividend_ledger_name")),
        "suspenseLedger" => Some(("suspense_ledger_guid", "suspense_ledger_name")),
        _ => None,
    };
    if let Some((gc, nc)) = ledger_cols {
        conn.execute(
            &format!("UPDATE trade_groups SET {gc} = ?2, {nc} = ?3 WHERE id = ?1"),
            params![group_id, guid, name],
        )?;
        return Ok(());
    }
    match slot {
        // The company is stored by GUID (its name is looked up for display).
        "company" => {
            conn.execute("UPDATE trade_groups SET company = ?2 WHERE id = ?1", params![group_id, guid])?;
        }
        "godown" => {
            conn.execute(
                "UPDATE trade_groups SET godown_guid = ?2, godown = ?3 WHERE id = ?1",
                params![group_id, guid, name],
            )?;
        }
        _ => {
            if let Some(id) = slot.strip_prefix("chargeLedger:").and_then(|s| s.parse::<i64>().ok()) {
                let n = conn.execute(
                    "UPDATE trade_charges SET ledger_guid = ?2, ledger_name = ?3
                     WHERE id = ?1 AND group_id = ?4",
                    params![id, guid, name, group_id],
                )?;
                if n == 0 {
                    return Err(Error::InvalidInput(format!("charge {id} is not in this group")));
                }
            } else if let Some(id) = slot.strip_prefix("stockItem:").and_then(|s| s.parse::<i64>().ok()) {
                let n = conn.execute(
                    "UPDATE trade_lines SET stock_item_guid = ?2,
                            stock_item = COALESCE(NULLIF(TRIM(?3), ''), symbol)
                     WHERE id = ?1 AND group_id = ?4",
                    params![id, guid, name, group_id],
                )?;
                if n == 0 {
                    return Err(Error::InvalidInput(format!("trade line {id} is not in this group")));
                }
            } else {
                return Err(Error::InvalidInput(format!("unknown assignment slot {slot:?}")));
            }
        }
    }
    Ok(())
}

/// Clear everything that belongs to a specific company's masters (ledgers +
/// godown) — after the group's company changes, those GUIDs point into the
/// wrong books.
pub fn clear_company_bound(conn: &Connection, group_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE trade_groups SET
            broker_ledger_guid = NULL, broker_ledger_name = NULL,
            shares_ledger_guid = NULL, shares_ledger_name = NULL,
            etf_ledger_guid = NULL, etf_ledger_name = NULL,
            capital_ledger_guid = NULL, capital_ledger_name = NULL,
            stcg_ledger_guid = NULL, stcg_ledger_name = NULL,
            ltcg_ledger_guid = NULL, ltcg_ledger_name = NULL,
            dividend_ledger_guid = NULL, dividend_ledger_name = NULL,
            suspense_ledger_guid = NULL, suspense_ledger_name = NULL,
            godown_guid = NULL, godown = NULL,
            parent_stock_item_guid = NULL, parent_stock_item = NULL
         WHERE id = ?1",
        [group_id],
    )?;
    conn.execute(
        "UPDATE trade_charges SET ledger_guid = NULL, ledger_name = NULL WHERE group_id = ?1",
        [group_id],
    )?;
    // Stock items belong to a company too (their GUIDs are company-scoped).
    conn.execute(
        "UPDATE trade_lines SET stock_item_guid = NULL, stock_item = symbol WHERE group_id = ?1",
        [group_id],
    )?;
    Ok(())
}

/// Keep the original imported document (first copy wins).
pub fn store_source(conn: &Connection, import_id: i64, file_ext: &str, content: &[u8]) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO trade_import_sources (import_id, file_ext, content) VALUES (?1, ?2, ?3)",
        params![import_id, file_ext.to_ascii_lowercase(), content],
    )?;
    Ok(())
}

/// The import a group came from: (import id, file name, file hash).
pub fn group_import(conn: &Connection, group_id: i64) -> Result<(i64, String, String)> {
    conn.query_row(
        "SELECT i.id, i.file_name, i.file_hash FROM trade_groups g
         JOIN trade_imports i ON i.id = g.import_id WHERE g.id = ?1",
        [group_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?
    .ok_or_else(|| Error::InvalidInput("trade group not found".into()))
}

pub fn source_info(conn: &Connection, group_id: i64) -> Result<TradeSourceInfo> {
    let (import_id, file_name, _) = group_import(conn, group_id)?;
    let stored: Option<(String, i64)> = conn
        .query_row(
            "SELECT file_ext, length(content) FROM trade_import_sources WHERE import_id = ?1",
            [import_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let ext_of_name = std::path::Path::new(&file_name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    Ok(match stored {
        Some((file_ext, size)) => TradeSourceInfo { import_id, file_name, file_ext, available: true, size },
        None => TradeSourceInfo { import_id, file_name, file_ext: ext_of_name, available: false, size: 0 },
    })
}

pub fn source_bytes(conn: &Connection, group_id: i64) -> Result<Vec<u8>> {
    let (import_id, _, _) = group_import(conn, group_id)?;
    conn.query_row(
        "SELECT content FROM trade_import_sources WHERE import_id = ?1",
        [import_id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::InvalidInput("the original document was not kept for this import".into()))
}

fn opt_trim(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

/// Apply an advanced edit (values + lines + charges) atomically, re-deriving
/// every identity key and refusing a clash with another import. The before/
/// after state is written to `trade_edit_log` with the user's reason.
pub fn apply_advanced_edit(conn: &mut Connection, edit: &TradeAdvancedEdit) -> Result<()> {
    if edit.comment.trim().is_empty() {
        return Err(Error::InvalidInput("a reason is required for an advanced edit".into()));
    }
    if edit.investor.trim().is_empty() {
        return Err(Error::InvalidInput("investor cannot be blank".into()));
    }
    if edit.lines.is_empty() {
        return Err(Error::InvalidInput("a trade group needs at least one trade line".into()));
    }
    for l in &edit.lines {
        if !matches!(l.action.as_str(), "buy" | "sell" | "corporateAction") {
            return Err(Error::InvalidInput(format!("unknown trade action {:?}", l.action)));
        }
        if l.symbol.trim().is_empty() {
            return Err(Error::InvalidInput("every trade line needs a symbol".into()));
        }
        if l.quantity < 0 || l.amount < 0 || l.rate < 0 {
            return Err(Error::InvalidInput(
                "quantity, rate and amount must be non-negative (direction is the action)".into(),
            ));
        }
    }
    for c in &edit.charges {
        if c.name.trim().is_empty() || c.kind.trim().is_empty() {
            return Err(Error::InvalidInput("every charge needs a kind and a label".into()));
        }
    }

    let before = group_row(conn, edit.group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
    let tx = conn.transaction()?;
    ensure_editable(&tx, edit.group_id)?;
    let (import_id, _, _) = group_import(&tx, edit.group_id)?;

    let keys: Vec<String> = edit
        .lines
        .iter()
        .map(|l| {
            crate::trades::dedupe_key(
                &before.broker,
                edit.demat.as_deref(),
                edit.investor.trim(),
                l.isin.as_deref(),
                l.symbol.trim(),
                edit.trade_date,
            )
        })
        .collect();
    let clashes = clashing_groups(&tx, &keys, Some(import_id))?;
    if !clashes.is_empty() {
        let ids: Vec<String> = clashes
            .iter()
            .map(|(id, _)| format!("#{id}"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        return Err(Error::InvalidInput(format!(
            "the edited trades would clash with another import (group {}) — resolve that first",
            ids.join(", ")
        )));
    }

    tx.execute(
        "UPDATE trade_groups SET trade_date = ?2, investor = ?3, demat = ?4, contract_no = ?5,
                net_obligation = ?6 WHERE id = ?1",
        params![
            edit.group_id,
            edit.trade_date,
            edit.investor.trim(),
            opt_trim(&edit.demat),
            opt_trim(&edit.contract_no),
            edit.net_obligation,
        ],
    )?;

    // Lines: delete the dropped ones, update kept, insert new.
    let kept: HashSet<i64> = edit.lines.iter().filter_map(|l| l.id).collect();
    for t in &before.trades {
        if !kept.contains(&t.id) {
            tx.execute(
                "DELETE FROM trade_lines WHERE id = ?1 AND group_id = ?2",
                params![t.id, edit.group_id],
            )?;
        }
    }
    for (l, key) in edit.lines.iter().zip(&keys) {
        let stock = if l.stock_item.trim().is_empty() { l.symbol.trim() } else { l.stock_item.trim() };
        match l.id {
            Some(id) => {
                let n = tx.execute(
                    "UPDATE trade_lines SET isin = ?3, symbol = ?4, security_name = ?5, action = ?6,
                            corporate_action = ?7, quantity = ?8, rate = ?9, amount = ?10,
                            exchange = ?11, stock_item = ?12, dedupe_key = ?13,
                            stock_item_guid = ?14
                     WHERE id = ?1 AND group_id = ?2",
                    params![
                        id,
                        edit.group_id,
                        opt_trim(&l.isin),
                        l.symbol.trim(),
                        opt_trim(&l.security_name),
                        l.action,
                        opt_trim(&l.corporate_action),
                        l.quantity,
                        l.rate,
                        l.amount,
                        opt_trim(&l.exchange),
                        stock,
                        key,
                        l.stock_item_guid,
                    ],
                )?;
                if n == 0 {
                    return Err(Error::InvalidInput(format!("trade line {id} is not in this group")));
                }
            }
            None => {
                tx.execute(
                    "INSERT INTO trade_lines
                        (group_id, isin, symbol, security_name, action, corporate_action,
                         quantity, rate, amount, exchange, stock_item, dedupe_key, stock_item_guid)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    params![
                        edit.group_id,
                        opt_trim(&l.isin),
                        l.symbol.trim(),
                        opt_trim(&l.security_name),
                        l.action,
                        opt_trim(&l.corporate_action),
                        l.quantity,
                        l.rate,
                        l.amount,
                        opt_trim(&l.exchange),
                        stock,
                        key,
                        l.stock_item_guid,
                    ],
                )?;
            }
        }
    }

    // Charges: same treatment; a new charge gets the kind's defaults.
    let kept: HashSet<i64> = edit.charges.iter().filter_map(|c| c.id).collect();
    for c in &before.charges {
        if !kept.contains(&c.id) {
            tx.execute(
                "DELETE FROM trade_charges WHERE id = ?1 AND group_id = ?2",
                params![c.id, edit.group_id],
            )?;
        }
    }
    for c in &edit.charges {
        match c.id {
            Some(id) => {
                let n = tx.execute(
                    "UPDATE trade_charges SET kind = ?3, name = ?4, amount = ?5
                     WHERE id = ?1 AND group_id = ?2",
                    params![id, edit.group_id, c.kind.trim(), c.name.trim(), c.amount],
                )?;
                if n == 0 {
                    return Err(Error::InvalidInput(format!("charge {id} is not in this group")));
                }
            }
            None => {
                tx.execute(
                    "INSERT INTO trade_charges (group_id, kind, name, amount, deductible, split_method)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        edit.group_id,
                        c.kind.trim(),
                        c.name.trim(),
                        c.amount,
                        deductible_default(&tx, c.kind.trim())? as i64,
                        crate::trades::charge_split_default(c.kind.trim()),
                    ],
                )?;
            }
        }
    }
    // A custom split may reference lines that no longer exist — fall back.
    tx.execute(
        "UPDATE trade_charges SET split_method = 'proportional', split_custom = NULL
         WHERE group_id = ?1 AND split_method = 'custom'",
        [edit.group_id],
    )?;

    // An auto-filled narration follows the edited trades.
    let was_auto = before.narration.as_deref().map(str::trim).unwrap_or("").is_empty()
        || before.narration.as_deref() == Some(crate::trades::classify::default_narration(&before).as_str());
    if was_auto {
        let edited = group_row(&tx, edit.group_id)?
            .ok_or_else(|| Error::InvalidInput("trade group vanished".into()))?;
        tx.execute(
            "UPDATE trade_groups SET narration = ?2 WHERE id = ?1",
            params![edit.group_id, crate::trades::classify::default_narration(&edited)],
        )?;
    }

    let after = group_row(&tx, edit.group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group vanished".into()))?;
    tx.execute(
        "INSERT INTO trade_edit_log (group_id, comment, before_json, after_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            edit.group_id,
            edit.comment.trim(),
            serde_json::to_string(&before).unwrap_or_default(),
            serde_json::to_string(&after).unwrap_or_default(),
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Set a group's narration; blank restores the auto-filled one (contract no +
/// trade summary).
pub fn set_narration(conn: &Connection, group_id: i64, narration: Option<&str>) -> Result<()> {
    ensure_editable(conn, group_id)?;
    let text = match narration.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => t.to_string(),
        None => {
            let g = group_row(conn, group_id)?
                .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
            crate::trades::classify::default_narration(&g)
        }
    };
    conn.execute("UPDATE trade_groups SET narration = ?2 WHERE id = ?1", params![group_id, text])?;
    Ok(())
}

/// Fill the auto narration where a group has none yet.
pub fn fill_default_narration(conn: &Connection, g: &TradeGroupRow) -> Result<()> {
    if g.narration.as_deref().map(str::trim).unwrap_or("").is_empty()
        && !g.deleted
        && g.tally_voucher_id.is_none()
    {
        conn.execute(
            "UPDATE trade_groups SET narration = ?2 WHERE id = ?1",
            params![g.id, crate::trades::classify::default_narration(g)],
        )?;
    }
    Ok(())
}

/// Set one charge's deductible flag explicitly (it then ignores later changes
/// to the kind's default).
pub fn set_charge_deductible(conn: &Connection, group_id: i64, charge_id: i64, deductible: bool) -> Result<()> {
    ensure_editable(conn, group_id)?;
    let n = conn.execute(
        "UPDATE trade_charges SET deductible = ?3, deductible_by_user = 1 WHERE id = ?1 AND group_id = ?2",
        params![charge_id, group_id, deductible as i64],
    )?;
    if n == 0 {
        return Err(Error::InvalidInput(format!("charge {charge_id} is not in this group")));
    }
    Ok(())
}

/// Set (or reset to built-in, with `None`) a kind's deductible default and
/// apply it to every unpushed, active charge of that kind the user hasn't set
/// explicitly. Returns the number of charges changed.
pub fn set_deductible_default(conn: &Connection, kind: &str, deductible: Option<bool>) -> Result<usize> {
    let mut map = deductible_overrides(conn)?;
    match deductible {
        Some(d) => {
            map.insert(kind.to_string(), d);
        }
        None => {
            map.remove(kind);
        }
    }
    crate::db::store::set_setting(conn, DEDUCTIBLE_SETTING_KEY, &serde_json::to_string(&map).unwrap_or_default())?;
    let value = deductible_default(conn, kind)?;
    Ok(conn.execute(
        "UPDATE trade_charges SET deductible = ?2
         WHERE kind = ?1 AND deductible_by_user = 0 AND deductible <> ?2
           AND group_id IN (SELECT id FROM trade_groups WHERE deleted = 0 AND tally_voucher_id IS NULL)",
        params![kind, value as i64],
    )?)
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

/// Every active group (pushed or pending) of a company dated on/after `from`,
/// chronological — the FIFO replay window of the trade push.
pub fn groups_for_replay(conn: &Connection, company: &str, from: chrono::NaiveDate) -> Result<Vec<TradeGroupRow>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM trade_groups
         WHERE deleted = 0 AND company = ?1 AND trade_date >= ?2
         ORDER BY trade_date, id",
    )?;
    let ids: Vec<i64> = stmt
        .query_map(params![company, from], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    ids.into_iter()
        .map(|id| group_row(conn, id)?.ok_or_else(|| Error::InvalidInput(format!("trade group {id} vanished"))))
        .collect()
}

/// The vouchers booked in Tally for a pushed group: `(remote_id, fingerprint)`.
pub fn booked_vouchers(conn: &Connection, group_id: i64) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT remote_id, fingerprint FROM trade_booked_vouchers WHERE group_id = ?1 ORDER BY remote_id",
    )?;
    let rows = stmt
        .query_map([group_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// For a group pushed before booked vouchers were recorded: the XML of its
/// last successful push carrying `remote_id`, from the push log.
pub fn last_pushed_xml(conn: &Connection, group_id: i64, remote_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT request_xml FROM trade_voucher_log
             WHERE group_id = ?1 AND ok = 1 AND instr(request_xml, ?2) > 0
             ORDER BY id DESC LIMIT 1",
            params![group_id, format!("REMOTEID=\"{remote_id}\"")],
            |r| r.get(0),
        )
        .optional()?)
}

/// Record (or replace) the voucher now booked in Tally under `remote_id`.
pub fn record_booked_voucher(
    conn: &Connection,
    group_id: i64,
    remote_id: &str,
    fingerprint: &str,
    xml: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO trade_booked_vouchers (group_id, remote_id, fingerprint, xml)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (group_id, remote_id) DO UPDATE SET
             fingerprint = excluded.fingerprint, xml = excluded.xml, booked_at = datetime('now')",
        params![group_id, remote_id, fingerprint, xml],
    )?;
    Ok(())
}

/// Append a holdings-override reason to a group's push override comment.
pub fn append_push_override(conn: &Connection, group_id: i64, comment: &str) -> Result<()> {
    conn.execute(
        "UPDATE trade_groups SET push_override_comment =
             CASE WHEN push_override_comment IS NULL OR push_override_comment = '' THEN ?2
                  ELSE push_override_comment || char(10) || ?2 END
         WHERE id = ?1",
        params![group_id, comment],
    )?;
    Ok(())
}

fn json_err(e: serde_json::Error) -> Error {
    Error::InvalidInput(format!("stored holdings report is malformed: {e}"))
}

/// A stored holdings report file.
#[derive(Debug, Clone)]
pub struct StoredHoldingReport {
    pub id: i64,
    pub file_name: String,
    pub as_of: chrono::NaiveDate,
    /// file | assumed | user
    pub as_of_source: String,
    pub report: crate::trades::holding_report::ParsedHoldingReport,
    pub qty_column: usize,
    /// row index -> (stock item GUID, name), mapped by the user.
    pub mappings: std::collections::HashMap<usize, (String, String)>,
    pub uploaded_at: String,
    /// section index -> the user's decision.
    pub decisions: std::collections::HashMap<usize, SectionDecision>,
}

/// The user's decision for one report section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionDecision {
    Assigned { company: String, godown_guid: String, godown: String },
    Ignored,
}

/// Store a holdings report file. An active report with the same file hash is
/// retired (a re-upload replaces it, keeping its section decisions).
pub fn save_holding_report(
    conn: &Connection,
    file_name: &str,
    file_hash: &str,
    as_of: chrono::NaiveDate,
    as_of_source: &str,
    report: &crate::trades::holding_report::ParsedHoldingReport,
) -> Result<i64> {
    let previous: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, mappings FROM trade_holding_reports WHERE file_hash = ?1 AND active = 1 ORDER BY id DESC LIMIT 1",
            [file_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    conn.execute(
        "INSERT INTO trade_holding_reports (file_name, file_hash, as_of, as_of_source, report, qty_column, mappings)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            file_name,
            file_hash,
            as_of,
            as_of_source,
            serde_json::to_string(report).map_err(json_err)?,
            report.qty_col as i64,
            previous.as_ref().map(|p| p.1.as_str()).unwrap_or("{}")
        ],
    )?;
    let id = conn.last_insert_rowid();
    if let Some((old, _)) = previous {
        conn.execute(
            "INSERT INTO trade_holding_report_sections (report_id, section, company, godown_guid, godown, ignored)
             SELECT ?2, section, company, godown_guid, godown, ignored FROM trade_holding_report_sections WHERE report_id = ?1",
            params![old, id],
        )?;
        conn.execute("UPDATE trade_holding_reports SET active = 0 WHERE id = ?1", [old])?;
    }
    Ok(id)
}

/// Every active holdings report file, newest first.
pub fn holding_reports(conn: &Connection) -> Result<Vec<StoredHoldingReport>> {
    let mut stmt = conn.prepare(
        "SELECT id, file_name, as_of, as_of_source, report, qty_column, mappings, uploaded_at
         FROM trade_holding_reports WHERE active = 1 ORDER BY as_of DESC, id DESC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, chrono::NaiveDate>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut dstmt = conn.prepare(
        "SELECT section, company, godown_guid, godown, ignored FROM trade_holding_report_sections WHERE report_id = ?1",
    )?;
    rows.into_iter()
        .map(|(id, file_name, as_of, as_of_source, report, qty, mappings, uploaded_at)| {
            let mappings: std::collections::HashMap<String, (String, String)> =
                serde_json::from_str(&mappings).unwrap_or_default();
            let decisions = dstmt
                .query_map([id], |r| {
                    let section: i64 = r.get(0)?;
                    let ignored: i64 = r.get(4)?;
                    let d = match (ignored, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?) {
                        (0, Some(company), Some(godown_guid)) => Some(SectionDecision::Assigned {
                            company,
                            godown_guid,
                            godown: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        }),
                        (0, _, _) => None,
                        _ => Some(SectionDecision::Ignored),
                    };
                    Ok((section as usize, d))
                })?
                .filter_map(|x| match x {
                    Ok((s, Some(d))) => Some(Ok((s, d))),
                    Ok((_, None)) => None,
                    Err(e) => Some(Err(e)),
                })
                .collect::<std::result::Result<_, _>>()?;
            Ok(StoredHoldingReport {
                id,
                file_name,
                as_of,
                as_of_source,
                report: serde_json::from_str(&report).map_err(json_err)?,
                qty_column: qty as usize,
                mappings: mappings.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
                uploaded_at,
                decisions,
            })
        })
        .collect()
}

/// Change an active report's quantity column / as-of date / one row mapping
/// (`map_row = (row, None)` clears the user's mapping of that row).
pub fn update_holding_report(
    conn: &Connection,
    id: i64,
    qty_column: Option<usize>,
    as_of: Option<chrono::NaiveDate>,
    map_row: Option<(usize, Option<(String, String)>)>,
) -> Result<()> {
    let (report, mappings): (String, String) = conn
        .query_row(
            "SELECT report, mappings FROM trade_holding_reports WHERE id = ?1 AND active = 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::InvalidInput(format!("holdings report {id} not found")))?;
    if let Some(col) = qty_column {
        let report: crate::trades::holding_report::ParsedHoldingReport =
            serde_json::from_str(&report).map_err(json_err)?;
        if !report.qty_columns.contains(&col) {
            return Err(Error::InvalidInput("that column is not a quantity column of the report".into()));
        }
        conn.execute("UPDATE trade_holding_reports SET qty_column = ?2 WHERE id = ?1", params![id, col as i64])?;
    }
    if let Some(d) = as_of {
        conn.execute(
            "UPDATE trade_holding_reports SET as_of = ?2, as_of_source = 'user' WHERE id = ?1",
            params![id, d],
        )?;
    }
    if let Some((row, target)) = map_row {
        let mut m: std::collections::HashMap<String, (String, String)> =
            serde_json::from_str(&mappings).unwrap_or_default();
        match target {
            Some(t) => m.insert(row.to_string(), t),
            None => m.remove(&row.to_string()),
        };
        conn.execute(
            "UPDATE trade_holding_reports SET mappings = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&m).map_err(json_err)?],
        )?;
    }
    Ok(())
}

/// Record the user's decision for a report section (`None` = back to the
/// automatic match).
pub fn set_section_decision(conn: &Connection, id: i64, section: usize, decision: Option<&SectionDecision>) -> Result<()> {
    let report: String = conn
        .query_row("SELECT report FROM trade_holding_reports WHERE id = ?1 AND active = 1", [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::InvalidInput(format!("holdings report {id} not found")))?;
    let report: crate::trades::holding_report::ParsedHoldingReport = serde_json::from_str(&report).map_err(json_err)?;
    if section >= report.sections().len() {
        return Err(Error::InvalidInput("that section is not in the report".into()));
    }
    conn.execute(
        "DELETE FROM trade_holding_report_sections WHERE report_id = ?1 AND section = ?2",
        params![id, section as i64],
    )?;
    match decision {
        None => {}
        Some(SectionDecision::Ignored) => {
            conn.execute(
                "INSERT INTO trade_holding_report_sections (report_id, section, ignored) VALUES (?1, ?2, 1)",
                params![id, section as i64],
            )?;
        }
        Some(SectionDecision::Assigned { company, godown_guid, godown }) => {
            conn.execute(
                "INSERT INTO trade_holding_report_sections (report_id, section, company, godown_guid, godown, ignored)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0)",
                params![id, section as i64, company, godown_guid, godown],
            )?;
        }
    }
    Ok(())
}

/// Retire an active holdings report (kept for audit).
pub fn remove_holding_report(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("UPDATE trade_holding_reports SET active = 0 WHERE id = ?1", [id])?;
    Ok(())
}

/// What the books know about each godown of a company: per godown GUID, the
/// investor names and demat / client codes on its trade groups (all active
/// groups, pushed or not) — the identity a holdings-report section is
/// matched on.
/// Godown GUID -> (investor names, demat / client codes).
pub type GodownIdentities = std::collections::HashMap<String, (Vec<String>, Vec<String>)>;

pub fn godown_identities(conn: &Connection, company: &str) -> Result<GodownIdentities> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT godown_guid, investor, demat FROM trade_groups
         WHERE company = ?1 AND deleted = 0 AND godown_guid IS NOT NULL AND godown_guid <> ''",
    )?;
    let mut out = GodownIdentities::new();
    for row in stmt.query_map([company], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
    })? {
        let (godown, investor, demat) = row?;
        let e = out.entry(godown).or_default();
        if !investor.trim().is_empty() && !e.0.contains(&investor) {
            e.0.push(investor);
        }
        if let Some(d) = demat.filter(|d| !d.trim().is_empty()) {
            if !e.1.contains(&d) {
                e.1.push(d);
            }
        }
    }
    Ok(out)
}

/// Symbol → stock item GUID for a company, from the trade lines already
/// assigned to its stock items (the most-used assignment wins) — maps a
/// symbol-only holdings report (Zerodha's CSV).
pub fn symbol_stock_items(conn: &Connection, company: &str) -> Result<std::collections::HashMap<String, String>> {
    let mut stmt = conn.prepare(
        "SELECT upper(l.symbol), l.stock_item_guid, count(*) AS n
         FROM trade_lines l JOIN trade_groups g ON g.id = l.group_id
         WHERE g.company = ?1 AND g.deleted = 0 AND l.symbol <> ''
           AND l.stock_item_guid IS NOT NULL AND l.stock_item_guid <> ''
         GROUP BY upper(l.symbol), l.stock_item_guid
         ORDER BY n DESC",
    )?;
    let mut out = std::collections::HashMap::new();
    for row in stmt.query_map([company], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (sym, guid) = row?;
        out.entry(sym).or_insert(guid);
    }
    Ok(out)
}

/// ISIN → stock item GUID for a company, from the trade lines already
/// assigned to its stock items (the most-used assignment wins).
pub fn isin_stock_items(conn: &Connection, company: &str) -> Result<std::collections::HashMap<String, String>> {
    let mut stmt = conn.prepare(
        "SELECT upper(l.isin), l.stock_item_guid, count(*) AS n
         FROM trade_lines l JOIN trade_groups g ON g.id = l.group_id
         WHERE g.company = ?1 AND g.deleted = 0 AND l.isin IS NOT NULL AND l.isin <> ''
           AND l.stock_item_guid IS NOT NULL AND l.stock_item_guid <> ''
         GROUP BY upper(l.isin), l.stock_item_guid
         ORDER BY n DESC",
    )?;
    let mut out = std::collections::HashMap::new();
    for row in stmt.query_map([company], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (isin, guid) = row?;
        out.entry(isin).or_insert(guid);
    }
    Ok(out)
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
            stock_item_guid: None,
            stock_item: symbol.into(),
            dedupe_key: String::new(),
        }
    }

    fn group(investor: &str, date: &str, trades: Vec<TradeLine>) -> ParsedTradeGroup {
        ParsedTradeGroup {
            investor: investor.into(),
            demat: Some("GX6889".into()),
            trade_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            contract_no: None,
            trades,
            charges: vec![charge("stt", "STT", 3400)],
            net_obligation: None,
            obligation: None,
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

    fn file(name: &str, hash: &str, groups: Vec<ParsedTradeGroup>) -> NewTradeFile {
        NewTradeFile {
            file_name: name.into(),
            file_hash: hash.into(),
            broker: "zerodha".into(),
            groups,
            ai_corrected: false,
            overwrite_reason: None,
            source: None,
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
        let mut f = file(
            "a.xlsx",
            "hash-a",
            vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
                line("JSWINFRA", "INE880J01026", "buy", 50, 1_618_750),
            ])],
        );
        f.source = Some(("xlsx".into(), b"doc".to_vec()));
        let out = save_file(&mut conn, &f).unwrap();
        assert_eq!(out.saved_groups, 1);
        assert_eq!(out.saved_trades, 2);

        let groups = list_groups(&conn, false).unwrap();
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(g.file_name, "a.xlsx");
        assert_eq!(g.import_id, out.import_id);
        assert_eq!(g.trades.len(), 2);
        assert_eq!(g.charges.len(), 1);
        assert!(g.trades[0].dedupe_key.starts_with("zerodha|gx6889|ine021a01026|2024-10-16|"));
        assert_eq!(source_bytes(&conn, g.id).unwrap(), b"doc", "source kept at save");

        // Same file again: a duplicate (same file + same trades).
        let dup = find_duplicates(&conn, "zerodha", "hash-a", &f.groups).unwrap().unwrap();
        assert!(dup.same_file);
        assert_eq!(dup.common_trades, 2);
        assert!(save_file(&mut conn, &f).is_err());

        // Once the earlier group is deleted, it no longer blocks a re-import —
        // even of the byte-identical file.
        delete_group(&conn, g.id, "wrong investor").unwrap();
        assert!(find_duplicates(&conn, "zerodha", "hash-a", &f.groups).unwrap().is_none());
        let again = save_file(&mut conn, &f).unwrap();
        assert_eq!(find_import_by_hash(&conn, "hash-a").unwrap(), Some(again.import_id));
        assert_eq!(list_groups(&conn, false).unwrap().len(), 1);
    }

    #[test]
    fn corporate_actions_are_refused() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let mut g = group("KISHAN", "2025-10-14", vec![line("TMCV", "INE1TAE01010", "buy", 6, 81_988)]);
        g.trades[0].action = "corporateAction".into();
        assert!(save_file(&mut conn, &file("rpt.xls", "hash-rpt", vec![g])).is_err());
    }

    #[test]
    fn repeated_keys_within_one_file_are_not_duplicates() {
        let mut conn = crate::db::open_in_memory().unwrap();
        // Several same-day orders of one share: same identity key.
        let g = group("KISHAN", "2025-10-14", vec![
            line("TMCV", "INE1TAE01010", "buy", 6, 81_988),
            line("TMCV", "INE1TAE01010", "buy", 50, 441_084),
        ]);
        let out = save_file(&mut conn, &file("cn.xlsx", "hash-cn", vec![g])).unwrap();
        assert_eq!((out.saved_groups, out.saved_trades), (1, 2));
    }

    #[test]
    fn duplicates_by_contract_number_and_overwrite() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let mut old = group("NAVIN", "2023-10-10", vec![
            line("JUBLPHARMA", "INE700A01033", "sell", 10, 424_850),
            line("SUMICHEM", "INE258G01013", "sell", 40, 1_705_800),
        ]);
        old.contract_no = Some("CNT-23/24-130875557".into());
        save_file(&mut conn, &file("old.xml", "hash-old", vec![old])).unwrap();

        // A different file (e.g. the PDF of the same note): the contract
        // number matches even though the trades were parsed differently.
        let mut newer = group("NAVIN", "2023-10-10", vec![
            line("HDFCBANK", "INE040A01034", "buy", 10, 1_477_550),
        ]);
        newer.contract_no = Some("cnt-23/24-130875557 ".into());
        let dup = find_duplicates(&conn, "zerodha", "hash-new", std::slice::from_ref(&newer))
            .unwrap()
            .unwrap();
        assert!(!dup.same_file);
        assert_eq!(dup.contract_nos.len(), 1);
        assert_eq!(dup.common_trades, 0);
        assert_eq!(dup.existing_groups.len(), 1);
        // Another broker's note with the same number is not a duplicate.
        assert!(find_duplicates(&conn, "nj", "hash-new", std::slice::from_ref(&newer)).unwrap().is_none());

        // Without a reason: refused, nothing written.
        let mut f = file("new.pdf", "hash-new", vec![newer]);
        let err = save_file(&mut conn, &f).unwrap_err().to_string();
        assert!(err.contains("already imported"), "{err}");
        assert!(find_import_by_hash(&conn, "hash-new").unwrap().is_none(), "rolled back");

        // Overwrite with a reason: the earlier group is soft-deleted with it.
        f.overwrite_reason = Some("XML had the wrong investor".into());
        let out = save_file(&mut conn, &f).unwrap();
        assert_eq!((out.saved_groups, out.superseded_groups), (1, 1));
        let all = list_groups(&conn, true).unwrap();
        let old = all.iter().find(|g| g.file_name == "old.xml").unwrap();
        assert!(old.deleted);
        assert!(old.deleted_comment.as_deref().unwrap().contains("XML had the wrong investor"));
        let reason: Option<String> = conn
            .query_row("SELECT override_comment FROM trade_imports WHERE id = ?1", [out.import_id], |r| r.get(0))
            .unwrap();
        assert_eq!(reason.as_deref(), Some("XML had the wrong investor"));
    }

    #[test]
    fn a_pushed_duplicate_cannot_be_overwritten() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let g = group("NAVIN", "2024-10-16", vec![line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450)]);
        save_file(&mut conn, &file("a.xlsx", "h1", vec![g.clone()])).unwrap();
        let gid = list_groups(&conn, false).unwrap()[0].id;
        mark_group_pushed(&conn, gid, "TALLYBRIDGE-TRADE-1").unwrap();

        let mut f = file("b.xlsx", "h2", vec![g]);
        f.overwrite_reason = Some("re-import".into());
        let dup = find_duplicates(&conn, "zerodha", "h2", &f.groups).unwrap().unwrap();
        assert!(dup.pushed);
        assert!(save_file(&mut conn, &f).unwrap_err().to_string().contains("pushed"));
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

        // Assign a company.
        set_slot_value(&conn, gid, "company", Some(("co", "Navin Hasmukhlal Desai 2425"))).unwrap();

        // Keyed by the company's GUID, never its name.
        assert_eq!(companies_with_pending(&conn).unwrap(), vec!["co"]);
        let pending = groups_to_push(&conn, "co").unwrap();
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
    fn slot_values_and_advanced_edit() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_file(
            &mut conn,
            &file("a.xlsx", "h", vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
            ])]),
        )
        .unwrap();
        let g = &list_groups(&conn, false).unwrap()[0];
        let (gid, lid, cid) = (g.id, g.trades[0].id, g.charges[0].id);

        set_slot_value(&conn, gid, "company", Some(("co", "Navin 2425"))).unwrap();
        set_slot_value(&conn, gid, "brokerLedger", Some(("bl", "Broker - Zerodha"))).unwrap();
        set_slot_value(&conn, gid, &format!("chargeLedger:{cid}"), Some(("stt", "Exps STT"))).unwrap();
        set_slot_value(&conn, gid, &format!("stockItem:{lid}"), Some(("si", "Asian Paints Ltd."))).unwrap();
        assert!(set_slot_value(&conn, gid, "chargeLedger:999", None).is_err());
        assert!(set_slot_value(&conn, gid, "bogus", None).is_err());
        let g = group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.company.as_deref(), Some("co"));
        assert_eq!(g.broker_ledger_guid.as_deref(), Some("bl"));
        assert_eq!(g.charges[0].ledger_name.as_deref(), Some("Exps STT"));
        assert_eq!(g.trades[0].stock_item, "Asian Paints Ltd.");
        // Clearing a stock item falls back to the symbol.
        set_slot_value(&conn, gid, &format!("stockItem:{lid}"), None).unwrap();
        assert_eq!(group_row(&conn, gid).unwrap().unwrap().trades[0].stock_item, "ASIANPAINT");
        clear_company_bound(&conn, gid).unwrap();
        let g = group_row(&conn, gid).unwrap().unwrap();
        assert!(g.broker_ledger_guid.is_none() && g.charges[0].ledger_guid.is_none());

        // Advanced edit: change qty, add a line, drop the charge, add another.
        let edit = TradeAdvancedEdit {
            group_id: gid,
            comment: "docling dropped a digit".into(),
            trade_date: g.trade_date,
            investor: g.investor.clone(),
            demat: g.demat.clone(),
            contract_no: Some("CN-1".into()),
            net_obligation: Some(100),
            lines: vec![
                crate::models::AdvancedLine {
                    id: Some(lid),
                    isin: Some("INE021A01026".into()),
                    symbol: "ASIANPAINT".into(),
                    security_name: None,
                    action: "sell".into(),
                    corporate_action: None,
                    quantity: 50,
                    rate: 30_769_000,
                    amount: 15_384_500,
                    exchange: None,
                    stock_item_guid: None,
                    stock_item: "ASIANPAINT".into(),
                },
                crate::models::AdvancedLine {
                    id: None,
                    isin: None,
                    symbol: "ITC".into(),
                    security_name: None,
                    action: "buy".into(),
                    corporate_action: None,
                    quantity: 1,
                    rate: 4_000_000,
                    amount: 40_000,
                    exchange: None,
                    stock_item_guid: None,
                    stock_item: "".into(),
                },
            ],
            charges: vec![crate::models::AdvancedCharge {
                id: None,
                kind: "brokerage".into(),
                name: "Brokerage".into(),
                amount: 2000,
            }],
        };
        let mut bad = edit.clone();
        bad.comment = " ".into();
        assert!(apply_advanced_edit(&mut conn, &bad).is_err());
        apply_advanced_edit(&mut conn, &edit).unwrap();
        let g = group_row(&conn, gid).unwrap().unwrap();
        assert_eq!(g.trades.len(), 2);
        assert_eq!(g.trades[0].quantity, 50);
        assert_eq!(g.trades[1].stock_item, "ITC");
        assert!(g.trades[1].dedupe_key.contains("|itc|"));
        assert_eq!(g.charges.len(), 1);
        assert_eq!(g.charges[0].split_method, "evenly");
        assert_eq!(g.contract_no.as_deref(), Some("CN-1"));
        let logged: i64 = conn
            .query_row("SELECT COUNT(*) FROM trade_edit_log WHERE group_id = ?1", [gid], |r| r.get(0))
            .unwrap();
        assert_eq!(logged, 1);

        // Source documents.
        let info = source_info(&conn, gid).unwrap();
        assert!(!info.available);
        assert_eq!(info.file_ext, "xlsx");
        store_source(&conn, info.import_id, "XLSX", b"bytes").unwrap();
        assert!(source_info(&conn, gid).unwrap().available);
        assert_eq!(source_bytes(&conn, gid).unwrap(), b"bytes");
    }

    #[test]
    fn deductible_defaults_narration_and_delete_restore() {
        let mut conn = crate::db::open_in_memory().unwrap();
        save_file(
            &mut conn,
            &file("a.xlsx", "h", vec![group("NAVIN", "2024-10-16", vec![
                line("ASIANPAINT", "INE021A01026", "sell", 5, 1_538_450),
            ])]),
        )
        .unwrap();
        let g = &list_groups(&conn, false).unwrap()[0];
        let (gid, cid) = (g.id, g.charges[0].id);
        assert!(!g.charges[0].deductible, "STT is non-deductible by default");

        // A kind default applies to untouched charges…
        assert_eq!(set_deductible_default(&conn, "stt", Some(true)).unwrap(), 1);
        assert!(group_row(&conn, gid).unwrap().unwrap().charges[0].deductible);
        // …but not to one the user set explicitly.
        set_charge_deductible(&conn, gid, cid, false).unwrap();
        assert_eq!(set_deductible_default(&conn, "stt", Some(true)).unwrap(), 0);
        assert!(!group_row(&conn, gid).unwrap().unwrap().charges[0].deductible);
        set_deductible_default(&conn, "stt", None).unwrap();
        assert!(!deductible_default(&conn, "stt").unwrap());

        // Narration: auto-filled, editable, blank restores the auto text.
        let g = group_row(&conn, gid).unwrap().unwrap();
        fill_default_narration(&conn, &g).unwrap();
        let auto = group_row(&conn, gid).unwrap().unwrap().narration.unwrap();
        assert!(auto.contains("Sell 5 ASIANPAINT"), "{auto}");
        set_narration(&conn, gid, Some("Custom")).unwrap();
        assert_eq!(group_row(&conn, gid).unwrap().unwrap().narration.as_deref(), Some("Custom"));
        set_narration(&conn, gid, Some("  ")).unwrap();
        assert_eq!(group_row(&conn, gid).unwrap().unwrap().narration.unwrap(), auto);

        assert!(delete_group(&conn, gid, "").is_err(), "comment required");
        delete_group(&conn, gid, "wrong file").unwrap();
        assert!(list_groups(&conn, false).unwrap().is_empty());
        // Deleted groups are read-only until restored.
        assert!(set_narration(&conn, gid, Some("x")).is_err());
        assert!(set_charge_deductible(&conn, gid, cid, true).is_err());
        restore_group(&conn, gid).unwrap();
        assert_eq!(list_groups(&conn, false).unwrap().len(), 1);
    }
}
