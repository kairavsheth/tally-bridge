//! DB context for the bank classifier (`crate::daybook`): an entry's facts
//! (type, current values) and full context (account, statement / expense
//! columns, recurrence), its feasibility, the intercompany links it can use,
//! and the review status of many entries at once (also the push gate's).

use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};

use crate::daybook::classify::{self, CardFeeContext, Context, EntryFacts, ExpenseContext, Feasibility, MobileContext, DOMAIN};
use crate::daybook::narration::{self, Fields};
use crate::error::Result;
use crate::models::{BankReviewItem, LedgerEntryRow};

use super::store;

/// Whether a ledger is a Family-Loan / Add-on (pair) ledger.
fn is_linkable(conn: &Connection, guid: &str) -> Result<bool> {
    let lg: Option<Option<String>> = conn
        .query_row("SELECT link_group FROM tally_ledgers WHERE guid = ?1", [guid], |r| r.get(0))
        .optional()?;
    Ok(matches!(lg, Some(Some(_))))
}

/// The current type of a stored entry, and whether it is still potential.
pub fn entry_kind(e: &LedgerEntryRow) -> (String, bool) {
    let cash_detected = e.transfer_detection.as_ref().is_some_and(|d| d.kind == "cashContra");
    if e.split_count > 0 {
        ("split".into(), false)
    } else if e.cross_post_status == "posted" {
        ("crossPosting".into(), false)
    } else if e.contra_status == "cash" {
        ("cashContra".into(), false)
    } else if e.contra_status == "potential" {
        (if cash_detected { "cashContra" } else { "contra" }.into(), true)
    } else if e.contra_status != "none" {
        ("contra".into(), false)
    } else if e.fund_transfer_status == "linked" {
        ("fundTransfer".into(), false)
    } else if e.fund_transfer_status == "potential" {
        ("fundTransfer".into(), true)
    } else {
        ("normal".into(), false)
    }
}

/// The open (non-bank) side of an entry: the side that isn't locked.
fn open_side(e: &LedgerEntryRow) -> Option<(String, String)> {
    let side = match (e.debit_locked, e.credit_locked) {
        (true, false) => (&e.credit_ledger_guid, &e.credit_ledger_name),
        (false, true) => (&e.debit_ledger_guid, &e.debit_ledger_name),
        _ => return None,
    };
    side.0.clone().map(|g| (g.clone(), side.1.clone().unwrap_or(g)))
}

/// The bank (locked) side's ledger GUID; the direction is `cr` when the bank
/// is debited (a deposit).
pub fn bank_side(e: &LedgerEntryRow) -> (Option<String>, &'static str) {
    if e.debit_locked {
        (e.debit_ledger_guid.clone(), "cr")
    } else {
        (e.credit_ledger_guid.clone(), "dr")
    }
}

/// Facts of a stored entry (see `classify::EntryFacts`).
pub fn facts(conn: &Connection, e: &LedgerEntryRow) -> Result<EntryFacts> {
    let (kind, potential) = entry_kind(e);
    let (mut mirror_company, mut mirror_head) = (None, None);
    if kind == "crossPosting" {
        if let Some(m) = e.cross_post_partner.as_ref().and_then(|p| store::get_entry(conn, p.id).transpose()) {
            let m = m?;
            mirror_company = Some(m.company.clone());
            // The mirror's head is whichever side is not the linked pair ledger.
            for (g, n) in [
                (&m.debit_ledger_guid, &m.debit_ledger_name),
                (&m.credit_ledger_guid, &m.credit_ledger_name),
            ] {
                if let Some(g) = g {
                    if !is_linkable(conn, g)? {
                        mirror_head = Some((g.clone(), n.clone().unwrap_or_else(|| g.clone())));
                    }
                }
            }
        }
    }
    let split = if kind == "split" {
        let lines = super::split::split_lines(conn, e.id)?;
        Some((super::split::fingerprint(&lines), super::split::summary(&lines)))
    } else {
        None
    };
    Ok(EntryFacts {
        id: e.id,
        split,
        company: e.company.clone(),
        kind,
        potential,
        open_ledger: open_side(e),
        narration: e.narration.clone(),
        mirror_company,
        mirror_head,
        deleted: e.deleted,
        pushed: e.tally_voucher_id.is_some(),
        is_mirror: e.is_mirror,
    })
}

/// The account kind of a bank-side ledger, as the classifier sees it:
/// bank | bankOd | addonCard | other.
fn account_kind(is_bank: bool, is_od: bool, link_group: Option<&str>) -> &'static str {
    if is_od {
        "bankOd"
    } else if is_bank {
        "bank"
    } else if link_group == Some("addonCard") {
        "addonCard"
    } else {
        "other"
    }
}

/// Every cached ledger: `guid → (company, name, account kind)` (for checking
/// seed records against the app's own masters).
pub fn known_ledgers(conn: &Connection) -> Result<crate::daybook::seed::KnownLedgers> {
    let mut stmt = conn.prepare("SELECT guid, company, name, is_bank, is_od, link_group FROM tally_ledgers")?;
    let rows = stmt.query_map([], |r| {
        let lg: Option<String> = r.get(5)?;
        Ok((
            r.get::<_, String>(0)?,
            (r.get(1)?, r.get(2)?, account_kind(r.get(3)?, r.get(4)?, lg.as_deref()).to_string()),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The full classifier context of a stored entry.
pub fn context(conn: &Connection, e: &LedgerEntryRow) -> Result<Context> {
    let (account, direction) = bank_side(e);
    let account = account.unwrap_or_default();
    let (account_kind, account_parent) = conn
        .query_row(
            "SELECT is_bank, is_od, link_group, parent FROM tally_ledgers WHERE guid = ?1",
            [&account],
            |r| {
                let (bank, od, lg, parent): (bool, bool, Option<String>, Option<String>) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                Ok((account_kind(bank, od, lg.as_deref()).to_string(), parent))
            },
        )
        .optional()?
        .unwrap_or_else(|| ("other".into(), None));
    let detail = store::entry_detail(conn, e.id)?.unwrap_or_default();
    let particulars = e.statement_narration.clone().unwrap_or_default();
    let parsed = narration::parse(&particulars);
    let expense = e.expense.as_ref().map(|x| ExpenseContext {
        category: x.category.clone(),
        tags: x.tags.clone(),
        comment: x.comment.clone(),
        columns: detail.expense_columns.iter().map(|f| (f.key.clone(), f.value.clone())).collect(),
    });
    let (recurring, recurring_same_amount) = recurrence(conn, e, &account, parsed.counterparty.as_deref())?;
    let (given_name, on_behalf_of, mobile) = mobile_inputs(conn, e.id)?;
    Ok(Context {
        company: e.company.clone(),
        account,
        account_kind,
        account_parent,
        direction: direction.into(),
        amount: e.amount,
        date: e.entry_date,
        parsed,
        raw: detail.statement_columns.iter().map(|f| (f.key.clone(), f.value.clone())).collect(),
        card_holder: e.card_holder.clone(),
        expense,
        detection: e.transfer_detection.as_ref().map(|d| (d.kind.clone(), d.cleared_by_user)),
        recurring,
        recurring_same_amount,
        given_name,
        on_behalf_of,
        mobile,
        card_fee: card_fee(conn, e.id)?,
    })
}

/// A card fee or refund line's purchase as it is booked now (`db::card_fees`,
/// `db::card_refunds`).
fn card_fee(conn: &Connection, entry_id: i64) -> Result<Option<CardFeeContext>> {
    let of = match super::card_fees::fee_of(conn, entry_id)? {
        Some(of) => of,
        None => match super::card_refunds::refund_of(conn, entry_id)? {
            Some(of) => of,
            None => return Ok(None),
        },
    };
    let Some(p) = store::get_entry(conn, of.purchase.id)? else { return Ok(None) };
    let f = facts(conn, &p)?;
    let statement = p.statement_narration.clone().unwrap_or_default();
    let label = [Some(p.narration.trim().to_string()), narration::parse(&statement).counterparty, Some(statement.trim().to_string())]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    Ok(Some(CardFeeContext {
        role: of.role,
        rate_bps: of.rate_bps,
        purchase_date: p.entry_date,
        purchase_amount: p.amount,
        purchase_label: label,
        ledger: (f.kind == "normal").then(|| f.open_ledger.clone()).flatten(),
        cross_post_company: f.mirror_company.clone(),
        cross_post_head: f.mirror_head.clone(),
        purchase_kind: f.kind,
    }))
}

/// What the phone said about an entry: `metadata.mobile.givenName` and
/// `.onBehalfOf` (a company GUID), blank ones as `None`, and the rest of the
/// phone's facts / input ([`MobileContext`]): `receiptType` /
/// `settlementReason` from `metadata.mobile`, the SMS parser's payee identity,
/// channel and time and the user's kind from the linked `mobile_txns` row
/// (found by `metadata.mobile.uuid`, so only confirmed, enriched input counts).
fn mobile_inputs(
    conn: &Connection,
    entry_id: i64,
) -> Result<(Option<String>, Option<String>, Option<MobileContext>)> {
    let meta = store::entry_metadata(conn, entry_id)?;
    let get = |k: &str| {
        meta.pointer(&format!("/mobile/{k}"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
    };
    let Some(uuid) = get("uuid") else {
        return Ok((get("givenName"), get("onBehalfOf"), None));
    };
    type Row = (Option<String>, String, Option<String>, i64, String, String);
    let row: Option<Row> = conn
        .query_row(
            "SELECT counterparty, merchant_key, ref_type, txn_at, input, company FROM mobile_txns WHERE uuid = ?1",
            [&uuid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let mut m = MobileContext {
        counterparty: get("counterparty"),
        receipt_type: get("receiptType"),
        settlement_reason: get("settlementReason"),
        ..Default::default()
    };
    if let Some(people) = meta
        .pointer("/mobile/people")
        .and_then(|v| serde_json::from_value::<crate::sync::protocol::People>(v.clone()).ok())
    {
        m.people = people.with.iter().map(crate::mobile::people::person_key).collect();
        m.alone = people.with.is_empty();
        m.people_for = people.reason;
    }
    if let Some(place) = meta
        .pointer("/mobile/place")
        .and_then(|v| serde_json::from_value::<crate::sync::protocol::Place>(v.clone()).ok())
    {
        m.place = Some(place.id);
        m.place_no_splits = place.no_splits;
    }
    m.parts = meta
        .pointer("/mobile/parts")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    if let Some((cp, mk, ref_type, txn_at, input, payer)) = row {
        m.payer = Some(payer);
        m.counterparty = m.counterparty.or(cp);
        m.merchant_key = Some(mk);
        m.ref_type = ref_type;
        m.txn_at = Some(txn_at);
        m.kind = serde_json::from_str::<serde_json::Value>(&input)
            .ok()
            .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(String::from));
    }
    Ok((get("givenName"), get("onBehalfOf"), Some(m)))
}

/// Was the same counterparty seen on this account at least ~3 weeks earlier
/// (and with the same amount)?
fn recurrence(conn: &Connection, e: &LedgerEntryRow, account: &str, cp: Option<&str>) -> Result<(bool, bool)> {
    let Some(cp) = cp.filter(|c| c.len() >= 3) else { return Ok((false, false)) };
    let before = (e.entry_date - chrono::Duration::days(20)).to_string();
    let after = (e.entry_date - chrono::Duration::days(400)).to_string();
    let (n, same): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN e.amount = ?5 THEN 1 ELSE 0 END), 0)
         FROM ledger_entries e
         WHERE e.deleted = 0 AND e.is_mirror = 0 AND e.id <> ?1
           AND (e.debit_ledger_guid = ?2 AND e.debit_locked = 1
                OR e.credit_ledger_guid = ?2 AND e.credit_locked = 1)
           AND e.entry_date <= ?3 AND e.entry_date >= ?4
           AND json_extract(e.metadata, '$.statementNarration') LIKE ?6",
        params![e.id, account, before, after, e.amount, format!("%{cp}%")],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((n > 0, same > 0))
}

/// The template fields of an entry: its statement / expense columns (as the
/// Day Book's @mention templates resolve them) plus the derived ones.
pub fn narration_fields(conn: &Connection, entry_id: i64, ctx: &Context) -> Result<Fields> {
    let mut f: Fields = store::narration_fields_for_entry(conn, entry_id)?.into_iter().collect();
    for (k, v) in classify::derived_fields(ctx) {
        f.insert(k.to_string(), v);
    }
    Ok(f)
}

/// An intercompany link usable by an entry of `company`: our half and theirs.
#[derive(Debug, Clone)]
pub struct LinkOption {
    pub link_id: i64,
    pub own_guid: String,
    pub own_name: String,
    pub other_company: String,
    pub other_name: String,
    /// familyLoan | addonCard (our half's group)
    pub kind: String,
}

/// Every link touching `company` (optionally only those to `other`).
pub fn links_for(conn: &Connection, company: &str, other: Option<&str>) -> Result<Vec<LinkOption>> {
    let mut stmt = conn.prepare(
        "SELECT id, company_a, ledger_a_guid, ledger_a_name, group_kind_a,
                company_b, ledger_b_guid, ledger_b_name, group_kind_b
         FROM intercompany_links WHERE company_a = ?1 OR company_b = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([company], |r| {
        let a: (String, String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let b: (String, String, String, String) = (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?);
        let (own, oth) = if a.0 == company { (a, b) } else { (b, a) };
        Ok(LinkOption {
            link_id: r.get(0)?,
            own_guid: own.1,
            own_name: own.2,
            kind: own.3,
            other_company: oth.0,
            other_name: oth.2,
        })
    })?;
    let mut out: Vec<LinkOption> = rows.collect::<rusqlite::Result<_>>()?;
    if let Some(o) = other {
        out.retain(|l| l.other_company == o);
    }
    Ok(out)
}

/// What each type needs, for this entry (see `classify::feasible_types`).
pub fn feasibility(conn: &Connection, e: &LedgerEntryRow) -> Result<Feasibility> {
    let company = &e.company;
    let links = links_for(conn, company, None)?;
    let linked: HashSet<&str> = links.iter().map(|l| l.other_company.as_str()).collect();
    let det = e.transfer_detection.as_ref().filter(|d| !d.cleared_by_user);
    let contra = det.is_some_and(|d| d.kind == "contra")
        || !store::transfer_candidates(conn, e.id, "contra").unwrap_or_default().is_empty();
    let other_opps = store::transfer_candidates(conn, e.id, "fundTransfer").unwrap_or_default();
    let fund_transfer = other_opps.iter().any(|o| linked.contains(o.company.as_str()))
        || det.is_some_and(|d| {
            d.kind == "fundTransfer" && d.counterpart_company.as_deref().is_some_and(|c| linked.contains(c))
        });
    Ok(Feasibility {
        contra,
        cash_ledger: !store::cash_ledgers_for_company(conn, company)?.is_empty(),
        fund_transfer,
        links: !links.is_empty(),
    })
}

/// The entries the bank classifier works on: imported (not generated
/// mirrors), so the active / pushed / deleted filter is the caller's.
pub fn is_entity(e: &LedgerEntryRow) -> bool {
    !e.is_mirror
}

/// The review status of many stored entries (no candidates needed: names
/// come from the stored rows). Mirrors are skipped.
pub fn review_items(conn: &Connection, rows: &[LedgerEntryRow]) -> Result<HashMap<i64, BankReviewItem>> {
    let ids: Vec<i64> = rows.iter().filter(|e| is_entity(e)).map(|e| e.id).collect();
    let mut verdicts: HashMap<i64, Vec<crate::models::SlotAssignment>> = HashMap::new();
    for a in crate::db::learn::assignments(conn, DOMAIN, Some(&ids))? {
        verdicts.entry(a.entity_id).or_default().push(a);
    }
    let mut out = HashMap::with_capacity(ids.len());
    for e in rows.iter().filter(|e| is_entity(e)) {
        let f = facts(conn, e)?;
        let v = verdicts.remove(&e.id).unwrap_or_default();
        let mut slots: Vec<_> = classify::slots(&f)
            .iter()
            .map(|d| classify::review_slot(d, v.iter().find(|a| a.slot == d.slot)))
            .collect();
        out.insert(e.id, classify::entry_status(&f, &mut slots, !v.is_empty()));
    }
    Ok(out)
}

/// Active, unpushed entries that are **not fully reviewed**, among `ids`
/// (cross-posting mirrors follow their source). The push gate.
pub fn unreviewed(conn: &Connection, ids: &[i64]) -> Result<HashSet<i64>> {
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(e) = store::get_entry(conn, *id)? {
            rows.push(e);
        }
    }
    // A mirror is judged by its source.
    let mut source_of: HashMap<i64, i64> = HashMap::new();
    for e in rows.iter().filter(|e| e.is_mirror) {
        if let Some(src) = e.cross_post_partner.as_ref() {
            source_of.insert(e.id, src.id);
        }
    }
    for src in source_of.values() {
        if !rows.iter().any(|r| r.id == *src) {
            if let Some(s) = store::get_entry(conn, *src)? {
                rows.push(s);
            }
        }
    }
    let items = review_items(conn, &rows)?;
    let reviewed = |id: i64| items.get(&id).is_some_and(|i| i.status == "reviewed" || i.status == "pushed");
    Ok(ids
        .iter()
        .copied()
        .filter(|id| match source_of.get(id) {
            Some(src) => !reviewed(*src),
            None => !reviewed(*id),
        })
        .collect())
}

/// Test helper: mark every slot of an entry reviewed at its current value
/// (what a full Classify Bank review leaves behind).
#[cfg(test)]
pub fn review_all(conn: &Connection, id: i64) -> Result<()> {
    let e = store::get_entry(conn, id)?.expect("entry");
    let f = facts(conn, &e)?;
    for d in classify::slots(&f) {
        let Some((cid, cname)) = d.current else { continue };
        crate::db::learn::upsert_assignment(
            conn,
            DOMAIN,
            &crate::models::SlotAssignment {
                entity_id: id,
                slot: d.slot.into(),
                field: d.field.into(),
                label_id: Some(cid),
                label_name: Some(cname),
                state: "reviewed".into(),
                confidence: 1.0,
                suggestions: Vec::new(),
                reason: None,
                updated_at: None,
            },
        )?;
    }
    Ok(())
}
