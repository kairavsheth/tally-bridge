//! Matching pushed mobile transactions to imported statement entries (DB side
//! of phase 4; the decisions are the pure `mobile::{matching, dedupe, enrich,
//! binding}` and `expense::routing`).
//!
//! [`run_matching`] is the one entry point: it takes a [`Scope`], and for each
//! eligible row (status `unbound` / `pending` / `ambiguous` / `unmatched` /
//! `duplicate`) auto-binds the account if it can, routes add-on cards to their
//! parent ledger, dedupes across devices, loads the free candidates in SQL and
//! applies `match_txn`. A match writes the confirmed input onto the entry's
//! metadata (never narration, ledgers, status or review state). Every changed
//! row gets a fresh `seq`; a call is one savepoint (a transaction when the
//! caller has none).
//!
//! The same module holds the lifecycle hooks `db::store` calls (an entry
//! deleted / voided / superseded by a contra merge / restored), the statement-
//! import trigger, and the desktop work list (ties, unmatched rows: link by
//! hand or dismiss).

use chrono::{Duration, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};

use super::mobile::{binding_of, next_seq};
use super::store::{self, MatchFor};
use crate::error::{Error, Result};
use crate::expense::routing::addon_route;
use crate::mobile::binding::{rank_ledgers, HitBy};
use crate::mobile::dedupe::{find_duplicate_of, DedupeKey};
use crate::mobile::enrich::{plan_enrichment, plan_release, EnrichTxn, EnrichmentPlan, NoOpReason};
use crate::mobile::matching::{match_txn, MatchContext, MatchOutcome, MatchedOn, TxnFacts};
use crate::models::LinkGroupKind;
use crate::sync::protocol::{AccountKind, BindingSource, Facts, Input, ReviewState};

/// Candidates are loaded this many days either side of a txn's date: the
/// matcher itself only accepts the window tier within `DATE_WINDOW_DAYS`, but
/// a reference hit may sit a little further out, and the work list offers the
/// same span for a hand link.
pub const CANDIDATE_DAYS: i64 = 7;

const ELIGIBLE: &str = "('unbound','pending','ambiguous','unmatched','duplicate')";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Run `f` inside a savepoint: nested inside the caller's transaction, or a
/// transaction of its own when there is none. An error undoes `f`'s writes.
fn in_savepoint<T>(conn: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch("SAVEPOINT mobile_match")?;
    match f() {
        Ok(v) => {
            conn.execute_batch("RELEASE mobile_match")?;
            Ok(v)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO mobile_match; RELEASE mobile_match");
            Err(e)
        }
    }
}

// --- scope & report -----------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Scope<'a> {
    /// Specific transactions (the rows a push touched).
    Uuids(&'a [String]),
    /// Rows matched against `ledger_guid` (the parent card for add-ons) dated
    /// within the inclusive range.
    LedgerRange { ledger_guid: &'a str, from: NaiveDate, to: NaiveDate },
    /// Every row of one account binding.
    Account { company: &'a str, institution: &'a str, kind: &'a str, tail: &'a str },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MatchReport {
    /// Rows looked at (eligible when reached).
    pub examined: usize,
    /// Uuids whose desktop-owned state changed (each stamped with a new seq).
    pub changed: Vec<String>,
}

// --- row loading ----------------------------------------------------------------------

struct Row {
    uuid: String,
    device_id: String,
    company: String,
    institution: Option<String>,
    tail: Option<String>,
    kind: String,
    status: String,
    reason: Option<String>,
    ledger_guid: Option<String>,
    match_ledger_guid: Option<String>,
    entry_date: String,
    matched_entry_id: Option<i64>,
    matched_on: Option<String>,
    duplicate_of: Option<String>,
    facts: String,
    deleted: bool,
}

const ROW_COLS: &str = "t.uuid, t.device_id, t.company, t.institution, t.account_tail, t.account_kind,
    t.status, t.status_reason, t.ledger_guid, t.match_ledger_guid, t.entry_date, t.matched_entry_id,
    t.matched_on, t.duplicate_of, t.facts, t.deleted";

fn load_row(conn: &Connection, uuid: &str) -> Result<Option<Row>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {ROW_COLS} FROM mobile_txns t JOIN devices d ON d.id = t.device_id WHERE t.uuid = ?1"
            ),
            [uuid],
            |r| {
                Ok(Row {
                    uuid: r.get(0)?,
                    device_id: r.get(1)?,
                    company: r.get(2)?,
                    institution: r.get(3)?,
                    tail: r.get(4)?,
                    kind: r.get(5)?,
                    status: r.get(6)?,
                    reason: r.get(7)?,
                    ledger_guid: r.get(8)?,
                    match_ledger_guid: r.get(9)?,
                    entry_date: r.get(10)?,
                    matched_entry_id: r.get(11)?,
                    matched_on: r.get(12)?,
                    duplicate_of: r.get(13)?,
                    facts: r.get(14)?,
                    deleted: r.get::<_, i64>(15)? != 0,
                })
            },
        )
        .optional()?)
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

fn uuids_in_scope(conn: &Connection, scope: &Scope) -> Result<Vec<String>> {
    Ok(match scope {
        Scope::Uuids(u) => u.to_vec(),
        Scope::LedgerRange { ledger_guid, from, to } => conn
            .prepare(&format!(
                "SELECT uuid FROM mobile_txns
                  WHERE match_ledger_guid = ?1 AND entry_date BETWEEN ?2 AND ?3
                    AND deleted = 0 AND status IN {ELIGIBLE} ORDER BY rowid"
            ))?
            .query_map(
                params![ledger_guid, from.format("%Y-%m-%d").to_string(), to.format("%Y-%m-%d").to_string()],
                |r| r.get(0),
            )?
            .collect::<std::result::Result<_, _>>()?,
        Scope::Account { company, institution, kind, tail } => conn
            .prepare(&format!(
                "SELECT uuid FROM mobile_txns
                  WHERE company = ?1 AND institution = ?2 AND account_kind = ?3 AND account_tail = ?4
                    AND deleted = 0 AND status IN {ELIGIBLE} ORDER BY rowid"
            ))?
            .query_map(params![company, institution, kind, tail], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?,
    })
}

// --- state writes ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct NewState {
    status: &'static str,
    reason: Option<&'static str>,
    entry: Option<i64>,
    matched_on: Option<&'static str>,
    duplicate_of: Option<String>,
    match_ledger: Option<String>,
}

/// Write `new` when it differs from the row; stamps a seq. A changed link
/// forgets `applied_rev` (the enrichment pass sets it again).
fn apply_state(conn: &Connection, row: &Row, new: &NewState, now: i64) -> Result<bool> {
    let same = row.status == new.status
        && row.reason.as_deref() == new.reason
        && row.matched_entry_id == new.entry
        && row.matched_on.as_deref() == new.matched_on
        && row.duplicate_of == new.duplicate_of
        && row.match_ledger_guid == new.match_ledger;
    if same {
        return Ok(false);
    }
    let seq = next_seq(conn)?;
    conn.execute(
        "UPDATE mobile_txns SET status = ?2, status_reason = ?3, matched_entry_id = ?4, matched_on = ?5,
                duplicate_of = ?6, match_ledger_guid = ?7,
                applied_rev = CASE WHEN matched_entry_id IS ?4 THEN applied_rev ELSE NULL END,
                seq = ?8, updated_at = ?9
          WHERE uuid = ?1",
        params![
            row.uuid, new.status, new.reason, new.entry, new.matched_on, new.duplicate_of, new.match_ledger,
            seq, now
        ],
    )?;
    Ok(true)
}

// --- enrichment ---------------------------------------------------------------------------

/// After the mobile enrichment of an entry's metadata was written or removed,
/// re-decide its unreviewed slots so the phone's category / given name /
/// on-behalf-of reach Classify Bank (values land as `auto`, a type change as a
/// proposal; reviewed slots stay untouched — `classify_entries` never
/// touches them). Never fails what it hangs off: an error is logged and its
/// writes undone. Deliberately teaches the learner nothing (no
/// `db::learn::record`): only the accountant's review does.
///
/// Inside [`run_matching`] the entry is only noted (see `PENDING_RECLASSIFY`)
/// and the whole batch is classified once, with one shared `Cache`, when the
/// run ends.
fn reclassify_after_enrichment(conn: &Connection, entry_id: i64) {
    let deferred = PENDING_RECLASSIFY.with(|p| match p.borrow_mut().as_mut() {
        Some(set) => {
            set.insert(entry_id);
            true
        }
        None => false,
    });
    if !deferred {
        reclassify_entries(conn, &[entry_id]);
    }
}

thread_local! {
    /// Entries whose enrichment changed during the running `run_matching`
    /// (`None` outside one).
    static PENDING_RECLASSIFY: std::cell::RefCell<Option<std::collections::BTreeSet<i64>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static RECLASSIFY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One `classify_entries` call over `ids`, in its own savepoint.
fn reclassify_entries(conn: &Connection, ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    #[cfg(test)]
    RECLASSIFY_CALLS.with(|n| n.set(n.get() + 1));
    let run = || -> Result<()> {
        conn.execute_batch("SAVEPOINT mobile_reclassify")?;
        match crate::db::bank_classify::classify_entries(conn, ids, true) {
            Ok(_) => Ok(conn.execute_batch("RELEASE mobile_reclassify")?),
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK TO mobile_reclassify; RELEASE mobile_reclassify");
                Err(e)
            }
        }
    };
    if let Err(e) = run() {
        eprintln!("re-classifying entries {ids:?} after mobile enrichment failed: {e}");
    }
}

/// Write a plan onto the entry's metadata. Returns whether anything changed.
fn apply_plan(conn: &Connection, entry_id: i64, meta: &serde_json::Value, plan: &EnrichmentPlan) -> Result<bool> {
    if !matches!(plan, EnrichmentPlan::Apply(_)) {
        return Ok(false);
    }
    let mut after = meta.clone();
    plan.apply_to(&mut after);
    store::write_entry_metadata(conn, entry_id, &after)?;
    reclassify_after_enrichment(conn, entry_id);
    Ok(true)
}

/// Remove whatever mobile wrote for `uuid` from the entry (nothing when the
/// entry is pushed or the enrichment belongs to another txn).
fn strip_enrichment(conn: &Connection, uuid: &str, entry_id: i64) -> Result<()> {
    let meta = store::entry_metadata(conn, entry_id)?;
    let pushed = store::entry_push_locked(conn, entry_id)?;
    apply_plan(conn, entry_id, &meta, &plan_release(&meta, uuid, pushed))?;
    Ok(())
}

/// The txn's checked `people`, with a company that isn't one of this PC's
/// Bridge companies cleared (treated as a name only).
fn known_people(conn: &Connection, input: &Input) -> Result<Option<crate::sync::protocol::People>> {
    let Some(mut p) = input.people() else { return Ok(None) };
    for person in &mut p.with {
        if let Some(c) = &person.company {
            if !in_bridge(conn, c)? {
                person.company = None;
            }
        }
    }
    Ok(Some(p))
}

/// Is this one of the companies in Bridge?
fn in_bridge(conn: &Connection, company: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM tally_companies WHERE guid = ?1 AND in_bridge = 1)",
        [company],
        |r| r.get(0),
    )?)
}

/// The txn's checked `parts`; none at all when one is borne by a company that
/// isn't in Bridge (half a split would read as the whole story).
fn known_parts(conn: &Connection, input: &Input) -> Result<Vec<crate::sync::protocol::Part>> {
    let parts = input.parts();
    for c in parts.iter().filter_map(|p| p.on_behalf_of.as_deref()) {
        if !in_bridge(conn, c)? {
            return Ok(Vec::new());
        }
    }
    Ok(parts)
}

/// The txn's checked `place`, with the name (and no-splits flag) of the
/// highest revision this PC has seen for its id.
fn current_place(conn: &Connection, input: &Input) -> Result<Option<crate::sync::protocol::Place>> {
    let Some(mut p) = input.place() else { return Ok(None) };
    if let Some((rev, name, no_splits)) = conn
        .query_row(
            "SELECT revision, name, no_splits FROM mobile_places WHERE id = ?1",
            [&p.id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)),
        )
        .optional()?
    {
        if rev > p.revision {
            p.revision = rev;
            p.name = name;
            p.no_splits = no_splits;
        }
    }
    Ok(Some(p))
}

/// (Re)write this txn's enrichment onto its linked entry: confirmed input is
/// written, anything else (needs details / auto-filled) removes what mobile
/// wrote. Records `applied_rev` (the rev whose confirmed input the entry now
/// holds, `NULL` when none). Safe to re-run.
pub fn sync_enrichment(conn: &Connection, uuid: &str, now: i64) -> Result<()> {
    type EnrichRow = (i64, String, String, Option<String>, Option<String>, Option<i64>, Option<i64>);
    let row: Option<EnrichRow> = conn
        .query_row(
            "SELECT t.rev, t.device_id, t.input, t.counterparty, t.reference, t.matched_entry_id, t.applied_rev
               FROM mobile_txns t JOIN devices d ON d.id = t.device_id WHERE t.uuid = ?1",
            [uuid],
            |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            },
        )
        .optional()?;
    let Some((rev, device_id, input, counterparty, reference, Some(entry_id), applied)) = row else {
        return Ok(());
    };
    let input: Input = serde_json::from_str(&input)
        .map_err(|e| Error::InvalidInput(format!("stored mobile input: {e}")))?;
    let category = match input.category_id {
        Some(id) => conn
            .query_row("SELECT name FROM mobile_categories WHERE id = ?1", [id], |r| r.get::<_, String>(0))
            .optional()?,
        None => None,
    };
    let txn = EnrichTxn {
        uuid: uuid.to_string(),
        device_id,
        rev,
        review_state: input.review_state,
        deleted: input.deleted,
        category,
        tags: input.tags.clone(),
        notes: input.notes.clone(),
        given_name: input.given_name.clone(),
        on_behalf_of: input.on_behalf_of.clone(),
        counterparty,
        reference,
        receipt_type: input.receipt_type.map(|r| r.as_str().to_string()),
        settlement_reason: input.settlement_reason.clone(),
        people: known_people(conn, &input)?,
        place: current_place(conn, &input)?,
        parts: known_parts(conn, &input)?,
    };
    let meta = store::entry_metadata(conn, entry_id)?;
    let pushed = store::entry_push_locked(conn, entry_id)?;
    let plan = plan_enrichment(&meta, &txn, pushed);
    apply_plan(conn, entry_id, &meta, &plan)?;
    let new_applied = if pushed {
        applied
    } else if txn.review_state == ReviewState::Confirmed
        && !txn.deleted
        && !matches!(plan, EnrichmentPlan::NoOp { reason: NoOpReason::OwnedByOtherMobileTxn })
    {
        Some(rev)
    } else {
        None
    };
    if new_applied != applied {
        let seq = next_seq(conn)?;
        conn.execute(
            "UPDATE mobile_txns SET applied_rev = ?2, seq = ?3, updated_at = ?4 WHERE uuid = ?1",
            params![uuid, new_applied, seq, now],
        )?;
    }
    Ok(())
}

/// Drop a txn's link: strip what it wrote, set the new state (`pending` with a
/// reason, normally) and stamp a seq. No-op for an unlinked row.
fn release_link(conn: &Connection, uuid: &str, status: &'static str, reason: Option<&'static str>, now: i64) -> Result<()> {
    let Some(row) = load_row(conn, uuid)? else { return Ok(()) };
    let Some(entry_id) = row.matched_entry_id else { return Ok(()) };
    strip_enrichment(conn, uuid, entry_id)?;
    let new = NewState {
        status,
        reason,
        entry: None,
        matched_on: None,
        duplicate_of: None,
        match_ledger: row.match_ledger_guid.clone(),
    };
    apply_state(conn, &row, &new, now)?;
    Ok(())
}

/// Used by `process_txn` when a newer rev must drop the previous rev's link
/// (the row itself is rewritten right after).
pub(crate) fn strip_for_rewrite(conn: &Connection, uuid: &str, entry_id: Option<i64>) -> Result<()> {
    match entry_id {
        Some(id) => strip_enrichment(conn, uuid, id),
        None => Ok(()),
    }
}

// --- matching -----------------------------------------------------------------------------------

fn coverage_end(conn: &Connection, ledger_guid: &str) -> Result<Option<NaiveDate>> {
    let to: Option<String> = conn.query_row(
        "SELECT MAX(to_date) FROM statements WHERE bank_ledger_guid = ?1 AND voided = 0",
        [ledger_guid],
        |r| r.get(0),
    )?;
    Ok(to.as_deref().and_then(parse_date))
}

struct Route {
    match_ledger: String,
    holder: Option<crate::expense::matching::HolderCheck>,
}

fn route_of(conn: &Connection, row: &Row, ledger: &crate::models::TallyLedger) -> Result<Route> {
    // The add-on card's holder is the person of the company its ledger is in,
    // which is the phone's own unless the card was bound across companies.
    let ledger_company: Option<String> = conn
        .query_row("SELECT company FROM tally_ledgers WHERE guid = ?1", [&ledger.guid], |r| r.get(0))
        .optional()?;
    let company = ledger_company.unwrap_or_else(|| row.company.clone());
    let company_name = super::mobile::company_name(conn, &company)?.unwrap_or_default();
    let names = [company_name];
    let parent = if ledger.link_group == Some(LinkGroupKind::AddonCard) {
        super::intercompany::parent_card_of(conn, &ledger.guid)?
    } else {
        None
    };
    Ok(match addon_route(ledger, parent, &names) {
        Some(r) => Route { match_ledger: r.parent_ledger_guid, holder: Some(r.check) },
        None => Route { match_ledger: ledger.guid.clone(), holder: None },
    })
}

/// Sorts after every confirmed copy in [`find_duplicate`]'s order.
const UNCONFIRMED: i64 = 1 << 40;

/// Whether `row` is a copy of another phone's (or the same phone's mail /
/// SMS) report of the same payment, and which standing copies are copies of
/// `row`. The original is the earliest arrival, except that a copy whose
/// details were confirmed on the phone comes before every unconfirmed one: a
/// joint account's manager answers before sending, so another holder's quiet
/// backup arrives first but the manager's answered copy keeps the payment.
/// A displaced copy is folded into `row` by the caller ([`fold_into`]).
fn find_duplicate(conn: &Connection, row: &Row, facts: &Facts, match_ledger: &str) -> Result<(Option<String>, Vec<String>)> {
    let (rowid, confirmed): (i64, bool) = conn.query_row(
        &format!("SELECT rowid, {CONFIRMED} FROM mobile_txns WHERE uuid = ?1"),
        [&row.uuid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let rank = |rowid: i64, confirmed: bool| if confirmed { rowid } else { rowid + UNCONFIRMED };
    let rowid = rank(rowid, confirmed);
    let key = |uuid: &str,
               device: &str,
               rowid: i64,
               reference: &Option<String>,
               at: i64,
               active: bool,
               dup: &Option<String>,
               source: crate::sync::protocol::TxnSource| DedupeKey {
        uuid: uuid.to_string(),
        device_id: device.to_string(),
        seq: rowid, // arrival order (the rowid is stable, `seq` is restamped on every change), confirmed first
        match_ledger_guid: match_ledger.to_string(),
        amount: facts.amount_paise,
        deposit: facts.direction == crate::sync::protocol::Direction::Cr,
        reference: reference.clone(),
        txn_at: at,
        active,
        duplicate_of: dup.clone(),
        source,
    };
    let this = key(&row.uuid, &row.device_id, rowid, &facts.reference, facts.txn_at, true, &None, facts.source);
    let others: Vec<DedupeKey> = conn
        .prepare(
            &format!(
                "SELECT uuid, device_id, rowid, reference, txn_at, deleted, status, duplicate_of,
                        json_extract(facts, '$.source'), {CONFIRMED} FROM mobile_txns
                  WHERE match_ledger_guid = ?1 AND amount = ?2 AND deposit = ?3 AND uuid != ?4"
            ),
        )?
        .query_map(params![match_ledger, this.amount, this.deposit as i64, row.uuid], |r| {
            let deleted = r.get::<_, i64>(5)? != 0;
            let status: String = r.get(6)?;
            let reference: Option<String> = r.get(3)?;
            let dup: Option<String> = r.get(7)?;
            let source = match r.get::<_, Option<String>>(8)?.as_deref() {
                Some("mail") => crate::sync::protocol::TxnSource::Mail,
                Some("manual") => crate::sync::protocol::TxnSource::Manual,
                _ => crate::sync::protocol::TxnSource::Sms,
            };
            Ok(key(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                rank(r.get(2)?, r.get(9)?),
                &reference,
                r.get(4)?,
                !deleted && status != "ignored" && status != "rejected",
                &dup,
                source,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let original = find_duplicate_of(&this, &others);
    if original.is_some() {
        return Ok((original, Vec::new()));
    }
    // Standing originals that now come after `row`.
    let mut displaced = Vec::new();
    for o in others.iter().filter(|o| o.active && o.duplicate_of.is_none() && o.seq > this.seq) {
        let mut pool: Vec<DedupeKey> = others.iter().filter(|x| x.uuid != o.uuid).cloned().collect();
        pool.push(this.clone());
        if find_duplicate_of(o, &pool).as_deref() == Some(this.uuid.as_str()) {
            if linked_to_pushed(conn, &o.uuid)? {
                // Already in Tally: it keeps the payment, `row` folds into it.
                return Ok((Some(o.uuid.clone()), Vec::new()));
            }
            displaced.push(o.uuid.clone());
        }
    }
    Ok((None, displaced))
}

/// Whether the row is linked to an entry already pushed to Tally. Such a copy
/// stays the keeper: a pushed entry is never a match candidate, so a later
/// copy could not take the payment over.
fn linked_to_pushed(conn: &Connection, uuid: &str) -> Result<bool> {
    let entry: Option<i64> =
        conn.query_row("SELECT matched_entry_id FROM mobile_txns WHERE uuid = ?1", [uuid], |r| r.get(0))?;
    match entry {
        Some(id) => super::store::entry_push_locked(conn, id),
        None => Ok(false),
    }
}

/// SQL: the row's phone input is confirmed and not deleted.
const CONFIRMED: &str = "(COALESCE(json_extract(input, '$.reviewState') = 'confirmed', 0)
    AND COALESCE(json_extract(input, '$.deleted'), 0) = 0)";

/// Make `keeper` the copy that stands for the payment `old` stood for: `old`
/// lets go of its entry (its enrichment stripped) and, with every copy that
/// pointed at it, becomes a duplicate of `keeper`.
fn fold_into(conn: &Connection, old: &str, keeper: &str, now: i64) -> Result<()> {
    release_link(conn, old, "pending", Some("awaitingStatement"), now)?;
    let followers: Vec<String> = conn
        .prepare("SELECT uuid FROM mobile_txns WHERE duplicate_of = ?1 AND uuid != ?2")?
        .query_map(params![old, keeper], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for uuid in std::iter::once(old.to_string()).chain(followers) {
        let Some(r) = load_row(conn, &uuid)? else { continue };
        let new = NewState {
            status: "duplicate",
            reason: None,
            entry: None,
            matched_on: None,
            duplicate_of: Some(keeper.to_string()),
            match_ledger: r.match_ledger_guid.clone(),
        };
        apply_state(conn, &r, &new, now)?;
    }
    Ok(())
}

fn matched_on_str(m: MatchedOn) -> &'static str {
    match m {
        MatchedOn::Reference => "reference",
        MatchedOn::Window => "rows",
        MatchedOn::ForeignAmount => "foreignAmount",
        MatchedOn::FxBand => "fxBand",
    }
}

/// The one ledger a phone's account tail fits: in the phone's own company,
/// else, when none of its ledgers fits at all, in exactly one other company.
/// A joint account is a ledger only in its primary holder's company, so
/// another holder's phone (a quiet backup, or the manager's own questions)
/// binds there and its copy folds into the same entry.
fn auto_ledger(conn: &Connection, company: &str, institution: &str, tail: &str) -> Result<Option<String>> {
    let (ledgers, _) = super::cache::read_ledgers(conn, company, false)?;
    let own = rank_ledgers(tail, &ledgers);
    if !own.hits.is_empty() {
        return Ok(own.auto);
    }
    // Another company's ledger is taken only on a strong signal: its account
    // number ends in the tail and its name carries the bank's name. A
    // name-only hit ("HDFC CC 4321") could be a relative's card with the same
    // last four; that row stays unbound for the Devices work list, which
    // offers every company's ledgers.
    let bank = institution.split_whitespace().next().unwrap_or("").to_lowercase();
    let mut hits = Vec::new();
    for c in super::cache::read_companies(conn)?.0 {
        if c.guid == company {
            continue;
        }
        let (ledgers, _) = super::cache::read_ledgers(conn, &c.guid, false)?;
        for h in rank_ledgers(tail, &ledgers).hits {
            if h.by == HitBy::Name || bank.is_empty() {
                continue;
            }
            let named = ledgers.iter().any(|l| l.guid == h.guid && l.name.to_lowercase().contains(&bank));
            if named {
                hits.push(h);
            }
        }
    }
    Ok(match hits.as_slice() {
        [one] => Some(one.guid.clone()),
        _ => None,
    })
}

/// Bind an unbound row's account when exactly one ledger fits it
/// ([`auto_ledger`]). Never over a removed binding or a phone proposal
/// awaiting review.
fn try_auto_bind(conn: &Connection, row: &Row, now: i64) -> Result<Option<(String, AccountKind)>> {
    let (Some(inst), Some(tail)) = (row.institution.as_deref(), row.tail.as_deref()) else { return Ok(None) };
    if binding_of(conn, &row.company, inst, tail, &row.kind)?.is_some() {
        return Ok(None);
    }
    let Some(guid) = auto_ledger(conn, &row.company, inst, tail)? else { return Ok(None) };
    let kind: AccountKind =
        serde_json::from_value(serde_json::Value::String(row.kind.clone())).unwrap_or(AccountKind::Unknown);
    super::mobile::bind_account_only(conn, &row.company, inst, tail, kind, &guid, BindingSource::Auto, now)?;
    Ok(Some((guid, kind)))
}

/// Match one row. Returns whether its state changed.
fn process_row(conn: &Connection, uuid: &str, now: i64, rebound: &mut Vec<(String, String, String, String)>) -> Result<Option<bool>> {
    let Some(mut row) = load_row(conn, uuid)? else { return Ok(None) };
    if row.deleted || !["unbound", "pending", "ambiguous", "unmatched", "duplicate"].contains(&row.status.as_str()) {
        return Ok(None);
    }
    let mut changed = false;
    if row.status == "unbound" {
        if try_auto_bind(conn, &row, now)?.is_none() {
            return Ok(Some(false));
        }
        if let (Some(i), Some(t)) = (&row.institution, &row.tail) {
            rebound.push((row.company.clone(), i.clone(), row.kind.clone(), t.clone()));
        }
        row = load_row(conn, uuid)?.ok_or_else(|| Error::InvalidInput("mobile txn vanished".into()))?;
        changed = true;
        if row.status != "pending" {
            return Ok(Some(changed));
        }
    }
    let Some(ledger_guid) = row.ledger_guid.clone() else { return Ok(Some(changed)) };
    let Some(ledger) = super::cache::ledger_by_guid(conn, &ledger_guid)? else { return Ok(Some(changed)) };
    let facts: Facts = serde_json::from_str(&row.facts)
        .map_err(|e| Error::InvalidInput(format!("stored mobile facts: {e}")))?;
    let Some(txn) = TxnFacts::from_protocol(&facts) else { return Ok(Some(changed)) };
    let route = route_of(conn, &row, &ledger)?;
    let ml = Some(route.match_ledger.clone());

    // Another device already reported this spend: stop before competing.
    if !txn.foreign_currency {
        let (original, displaced) = find_duplicate(conn, &row, &facts, &route.match_ledger)?;
        if let Some(original) = original {
            let new = NewState {
                status: "duplicate",
                reason: None,
                entry: None,
                matched_on: None,
                duplicate_of: Some(original),
                match_ledger: ml,
            };
            return Ok(Some(apply_state(conn, &row, &new, now)? || changed));
        }
        for old in displaced {
            fold_into(conn, &old, &row.uuid, now)?;
            changed = true;
        }
    }

    let range = (txn.date - Duration::days(CANDIDATE_DAYS), txn.date + Duration::days(CANDIDATE_DAYS));
    let cands = store::entries_for_match(conn, std::slice::from_ref(&route.match_ledger), Some(range), MatchFor::Mobile)?;
    let ctx = MatchContext {
        match_ledger_guid: route.match_ledger.clone(),
        holder: route.holder.clone(),
        coverage_end: coverage_end(conn, &route.match_ledger)?,
    };
    let new = match match_txn(&txn, &ctx, &cands) {
        MatchOutcome::Matched { entry_id, matched_on, .. } => NewState {
            status: "matched",
            reason: None,
            entry: Some(entry_id),
            matched_on: Some(matched_on_str(matched_on)),
            duplicate_of: None,
            match_ledger: ml,
        },
        MatchOutcome::Ambiguous { .. } => NewState {
            status: "ambiguous",
            reason: Some("tie"),
            entry: None,
            matched_on: None,
            duplicate_of: None,
            match_ledger: ml,
        },
        MatchOutcome::AwaitingStatement => NewState {
            status: "pending",
            reason: Some("awaitingStatement"),
            entry: None,
            matched_on: None,
            duplicate_of: None,
            match_ledger: ml,
        },
        MatchOutcome::NoCandidate => NewState {
            status: "unmatched",
            reason: Some("noCandidate"),
            entry: None,
            matched_on: None,
            duplicate_of: None,
            match_ledger: ml,
        },
        MatchOutcome::ForeignCurrency => NewState {
            status: "unmatched",
            reason: Some("foreignCurrency"),
            entry: None,
            matched_on: None,
            duplicate_of: None,
            match_ledger: ml,
        },
    };
    let wrote = apply_state(conn, &row, &new, now)?;
    if new.status == "matched" {
        sync_enrichment(conn, uuid, now)?;
    }
    Ok(Some(wrote || changed))
}

/// Match every eligible row in `scope`. See the module docs.
pub fn run_matching(conn: &Connection, scope: &Scope, now: i64) -> Result<MatchReport> {
    // The outermost run collects the entries it enriched and classifies them once.
    let outermost = PENDING_RECLASSIFY.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_none() {
            *p = Some(Default::default());
            true
        } else {
            false
        }
    });
    let result = run_matching_inner(conn, scope, now);
    if outermost {
        let ids: Vec<i64> = PENDING_RECLASSIFY
            .with(|p| p.borrow_mut().take())
            .map(|s| s.into_iter().collect())
            .unwrap_or_default();
        if result.is_ok() {
            reclassify_entries(conn, &ids);
        }
    }
    result
}

fn run_matching_inner(conn: &Connection, scope: &Scope, now: i64) -> Result<MatchReport> {
    in_savepoint(conn, || {
        let mut report = MatchReport::default();
        let mut rebound = Vec::new();
        for uuid in uuids_in_scope(conn, scope)? {
            match process_row(conn, &uuid, now, &mut rebound)? {
                None => {}
                Some(changed) => {
                    report.examined += 1;
                    if changed {
                        report.changed.push(uuid);
                    }
                }
            }
        }
        // Rows of an account that was just auto-bound but were not in scope.
        rebound.sort();
        rebound.dedup();
        for (company, institution, kind, tail) in rebound {
            let sub = run_matching(
                conn,
                &Scope::Account { company: &company, institution: &institution, kind: &kind, tail: &tail },
                now,
            )?;
            for u in sub.changed {
                if !report.changed.contains(&u) {
                    report.changed.push(u);
                }
            }
        }
        Ok(report)
    })
}

/// [`run_matching`] for the places that must never fail what they hang off (a
/// page of pushed txns, a saved import, an entry deleted): a matching error is
/// logged and its writes undone.
pub fn run_matching_logged(conn: &Connection, scope: &Scope) -> MatchReport {
    match run_matching(conn, scope, now_ms()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mobile matching failed: {e}");
            MatchReport::default()
        }
    }
}

// --- triggers & lifecycle hooks ------------------------------------------------------------------------

/// The end of `confirm_import`: pending / unmatched rows of the statement's
/// ledger dated within its period plus the matching window. Never fails.
pub fn after_statement_import(conn: &Connection, statement_id: i64) {
    let row: rusqlite::Result<(String, Option<String>, Option<String>)> = conn.query_row(
        "SELECT bank_ledger_guid, from_date, to_date FROM statements WHERE id = ?1",
        [statement_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    );
    let Ok((ledger, from, to)) = row else { return };
    let (Some(from), Some(to)) = (from.as_deref().and_then(parse_date), to.as_deref().and_then(parse_date)) else {
        return;
    };
    let pad = Duration::days(CANDIDATE_DAYS);
    run_matching_logged(conn, &Scope::LedgerRange { ledger_guid: &ledger, from: from - pad, to: to + pad });
}

/// An entry was soft-deleted or voided: mobile txns linked to it go back to
/// `pending` (its enrichment removed). Called inside the delete's transaction.
pub(crate) fn on_entry_removed(conn: &Connection, entry_id: i64, reason: &'static str) -> Result<()> {
    let now = now_ms();
    for uuid in linked_uuids(conn, entry_id)? {
        release_link(conn, &uuid, "pending", Some(reason), now)?;
    }
    super::card_fees::touch_purchase_of(conn, entry_id)
}

/// `from` was superseded by a contra merge into `to`: links move to the
/// survivor. The enrichment follows unless the survivor already carries
/// another txn's (then the moved txn stays linked, unenriched).
pub(crate) fn on_entry_superseded(conn: &Connection, from: i64, to: i64) -> Result<()> {
    let now = now_ms();
    for uuid in linked_uuids(conn, from)? {
        strip_enrichment(conn, &uuid, from)?;
        let seq = next_seq(conn)?;
        conn.execute(
            "UPDATE mobile_txns SET matched_entry_id = ?2, applied_rev = NULL, seq = ?3, updated_at = ?4
              WHERE uuid = ?1",
            params![uuid, to, seq, now],
        )?;
        sync_enrichment(conn, &uuid, now)?;
    }
    Ok(())
}

/// A contra merge was undone: `survivor` is a plain statement entry again and
/// `revived` its old partner is back. Txns that [`on_entry_superseded`] moved
/// onto the survivor but that were matched through the *revived* entry's
/// ledger are released (their enrichment leaves the survivor) and matched
/// again, so they re-link to the revived entry. Called after the revive.
pub(crate) fn on_entry_unmerged(conn: &Connection, survivor: i64) -> Result<()> {
    let now = now_ms();
    let banks: Vec<String> = {
        let (d, dl, c, cl): (Option<String>, i64, Option<String>, i64) = conn.query_row(
            "SELECT debit_ledger_guid, debit_locked, credit_ledger_guid, credit_locked
               FROM ledger_entries WHERE id = ?1",
            [survivor],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        [d.filter(|_| dl != 0), c.filter(|_| cl != 0)].into_iter().flatten().collect()
    };
    let mut released = Vec::new();
    for uuid in linked_uuids(conn, survivor)? {
        let Some(row) = load_row(conn, &uuid)? else { continue };
        if row.match_ledger_guid.as_ref().is_some_and(|g| banks.contains(g)) {
            continue;
        }
        release_link(conn, &uuid, "pending", Some("awaitingStatement"), now)?;
        released.push(uuid);
    }
    if !released.is_empty() {
        run_matching(conn, &Scope::Uuids(&released), now)?;
    }
    Ok(())
}

/// A deleted entry came back: rows released from it (and any other waiting
/// row of its ledger / date) are matched again. Never fails the restore.
pub(crate) fn on_entry_restored(conn: &Connection, entry_id: i64) {
    type Sides = (String, Option<String>, i64, Option<String>, i64);
    let sides: rusqlite::Result<Sides> = conn.query_row(
        "SELECT entry_date, debit_ledger_guid, debit_locked, credit_ledger_guid, credit_locked
           FROM ledger_entries WHERE id = ?1",
        [entry_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    );
    let Ok((date, debit, dl, credit, cl)) = sides else { return };
    if let Err(e) = super::card_fees::touch_purchase_of(conn, entry_id) {
        eprintln!("card fee touch on restore failed: {e}");
    }
    let Some(date) = parse_date(&date) else { return };
    let pad = Duration::days(CANDIDATE_DAYS);
    for g in [debit.filter(|_| dl != 0), credit.filter(|_| cl != 0)].into_iter().flatten() {
        run_matching_logged(conn, &Scope::LedgerRange { ledger_guid: &g, from: date - pad, to: date + pad });
    }
}

fn linked_uuids(conn: &Connection, entry_id: i64) -> Result<Vec<String>> {
    Ok(conn
        .prepare("SELECT uuid FROM mobile_txns WHERE matched_entry_id = ?1 AND status = 'matched' ORDER BY rowid")?
        .query_map([entry_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?)
}

// --- the Devices work list ----------------------------------------------------------------------------------

/// A transaction the desktop user has to decide on.
#[derive(Debug, Clone)]
pub struct WorkItem {
    pub uuid: String,
    pub device_name: String,
    pub company: String,
    pub entry_date: String,
    pub amount: i64,
    pub deposit: bool,
    pub counterparty: Option<String>,
    pub reference: Option<String>,
    pub currency: String,
    pub account_tail: Option<String>,
    pub ledger_name: Option<String>,
    /// `ambiguous` or `unmatched`.
    pub status: String,
    pub reason: Option<String>,
    /// Tied candidates (ambiguous rows only).
    pub candidate_ids: Vec<i64>,
}

/// Tied matches and unmatched / foreign-currency rows, oldest first.
pub fn work_list(conn: &Connection) -> Result<Vec<WorkItem>> {
    let uuids: Vec<(String, String, String)> = conn
        .prepare(
            "SELECT t.uuid, d.name, t.status FROM mobile_txns t JOIN devices d ON d.id = t.device_id
              WHERE t.deleted = 0 AND t.status IN ('ambiguous', 'unmatched')
              ORDER BY t.entry_date, t.rowid",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for (uuid, device_name, status) in uuids {
        let Some(row) = load_row(conn, &uuid)? else { continue };
        let facts: Facts = serde_json::from_str(&row.facts)
            .map_err(|e| Error::InvalidInput(format!("stored mobile facts: {e}")))?;
        let candidate_ids = if status == "ambiguous" { tied_candidates(conn, &row, &facts)? } else { vec![] };
        let ledger_name = match &row.match_ledger_guid {
            Some(g) => super::cache::ledger_name(conn, g)?,
            None => None,
        };
        out.push(WorkItem {
            uuid,
            device_name,
            company: row.company.clone(),
            entry_date: row.entry_date.clone(),
            amount: facts.amount_paise,
            deposit: facts.direction == crate::sync::protocol::Direction::Cr,
            counterparty: facts.counterparty_raw.clone(),
            reference: facts.reference.clone(),
            currency: facts.currency_or_default().to_string(),
            account_tail: row.tail.clone(),
            ledger_name,
            status,
            reason: row.reason.clone(),
            candidate_ids,
        });
    }
    Ok(out)
}

fn tied_candidates(conn: &Connection, row: &Row, facts: &Facts) -> Result<Vec<i64>> {
    let (Some(ledger), Some(txn)) = (&row.ledger_guid, TxnFacts::from_protocol(facts)) else { return Ok(vec![]) };
    let Some(l) = super::cache::ledger_by_guid(conn, ledger)? else { return Ok(vec![]) };
    let route = route_of(conn, row, &l)?;
    let range = (txn.date - Duration::days(CANDIDATE_DAYS), txn.date + Duration::days(CANDIDATE_DAYS));
    let cands = store::entries_for_match(conn, std::slice::from_ref(&route.match_ledger), Some(range), MatchFor::Mobile)?;
    let ctx = MatchContext { match_ledger_guid: route.match_ledger, holder: route.holder, coverage_end: None };
    Ok(match match_txn(&txn, &ctx, &cands) {
        MatchOutcome::Ambiguous { candidates } => candidates,
        _ => vec![],
    })
}

const WORKABLE: [&str; 3] = ["pending", "ambiguous", "unmatched"];

/// Free entries a txn could be linked to by hand: any amount (a foreign-currency
/// charge never equals the statement's), on its match ledger, within
/// [`CANDIDATE_DAYS`] of its date.
pub fn free_candidate_ids(conn: &Connection, uuid: &str) -> Result<Vec<i64>> {
    let row = load_row(conn, uuid)?.ok_or_else(|| Error::InvalidInput("unknown transaction".into()))?;
    let (Some(ledger), Some(date)) = (row.match_ledger_guid.clone(), parse_date(&row.entry_date)) else {
        return Ok(vec![]);
    };
    let range = (date - Duration::days(CANDIDATE_DAYS), date + Duration::days(CANDIDATE_DAYS));
    let mut c = store::entries_for_match(conn, &[ledger], Some(range), MatchFor::Mobile)?;
    c.sort_by_key(|c| ((c.entry.date - date).num_days().abs(), c.entry.id));
    let mut ids: Vec<i64> = Vec::new();
    for c in c {
        if !ids.contains(&c.entry.id) {
            ids.push(c.entry.id);
        }
    }
    Ok(ids)
}

/// Link a waiting transaction to an entry the user picked. The entry must be a
/// free candidate for it (same ledger, near its date, not linked, not pushed,
/// not an expense report's). Applies the enrichment like an automatic match.
pub fn link_manual(conn: &Connection, uuid: &str, entry_id: i64, now: i64) -> Result<()> {
    in_savepoint(conn, || {
        let row = load_row(conn, uuid)?.ok_or_else(|| Error::InvalidInput("unknown transaction".into()))?;
        if row.deleted || !WORKABLE.contains(&row.status.as_str()) {
            return Err(Error::InvalidInput("this transaction is not waiting for a match".into()));
        }
        if !free_candidate_ids(conn, uuid)?.contains(&entry_id) {
            return Err(Error::InvalidInput(
                "that entry is not free for this transaction (already linked, pushed, or outside its account and dates)"
                    .into(),
            ));
        }
        let new = NewState {
            status: "matched",
            reason: None,
            entry: Some(entry_id),
            matched_on: Some("manual"),
            duplicate_of: None,
            match_ledger: row.match_ledger_guid.clone(),
        };
        apply_state(conn, &row, &new, now)?;
        sync_enrichment(conn, uuid, now)
    })
}

/// Dismiss a waiting transaction from the work list: `ignored`, reason
/// `dismissed`, with the user's comment.
pub fn dismiss(conn: &Connection, uuid: &str, comment: &str, now: i64) -> Result<()> {
    let comment = comment.trim();
    if comment.is_empty() {
        return Err(Error::InvalidInput("a comment is required to dismiss a transaction".into()));
    }
    in_savepoint(conn, || {
        let row = load_row(conn, uuid)?.ok_or_else(|| Error::InvalidInput("unknown transaction".into()))?;
        if row.deleted || !WORKABLE.contains(&row.status.as_str()) {
            return Err(Error::InvalidInput("this transaction is not waiting for a match".into()));
        }
        let new = NewState {
            status: "ignored",
            reason: Some("dismissed"),
            entry: None,
            matched_on: None,
            duplicate_of: None,
            match_ledger: row.match_ledger_guid.clone(),
        };
        apply_state(conn, &row, &new, now)?;
        conn.execute("UPDATE mobile_txns SET dismissed_comment = ?2 WHERE uuid = ?1", params![uuid, comment])?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::mobile::{self, apply_txn_page, create_pairing_token, pair_device, Device};
    use crate::mobile::tests::{facts, input, txn};
    use crate::sync::protocol::{AckStatus, Direction, Txn};
    use serde_json::json;

    const CO: &str = "co-1";
    const LED: &str = "co-1-card";
    const LED2: &str = "co-1-bank2";
    const NOW: i64 = 1_794_470_400_000;

    fn db() -> Connection {
        let c = crate::db::open_in_memory().unwrap();
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-1', 'Family')", []).unwrap();
        for (g, n, no) in [(LED, "HDFC CC 4321", "XXXX4321"), (LED2, "ICICI 8890", "000018890")] {
            c.execute(
                "INSERT INTO tally_ledgers (guid, company, name, bank_account_no, is_bank) VALUES (?1, ?2, ?3, ?4, 1)",
                params![g, CO, n, no],
            )
            .unwrap();
        }
        c.execute("INSERT INTO mobile_categories (id, name, archived, seq) VALUES (1, 'Food', 0, 1)", []).unwrap();
        c
    }

    fn pair(c: &Connection, n: u8) -> Device {
        let (tok, _) = create_pairing_token(c, CO, None, 300, NOW).unwrap();
        pair_device(c, &tok, &format!("Phone {n}"), "0.1.0", 1, &format!("{n:064x}"), NOW).unwrap()
    }

    fn stmt(c: &Connection, ledger: &str, from: &str, to: &str) -> i64 {
        c.execute(
            "INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid, from_date, to_date)
             VALUES ('s.csv', ?1, ?2, ?3, ?4, ?5)",
            params![format!("h{ledger}{from}{to}"), CO, ledger, from, to],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// A statement entry on `ledger`: a withdrawal (credit side locked) unless `deposit`.
    fn entry(c: &Connection, st: i64, ledger: &str, date: &str, amount: i64, deposit: bool, narr: &str) -> i64 {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0)).unwrap();
        let (d, cr) = if deposit { (Some(ledger), None) } else { (None, Some(ledger)) };
        c.execute(
            "INSERT INTO ledger_entries (statement_id, entry_date, debit_ledger_guid, credit_ledger_guid,
                debit_locked, credit_locked, amount, narration, dedupe_key, metadata)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, ?9)",
            params![
                st, date, d, cr, deposit as i64, !deposit as i64, amount, format!("k{n}"),
                json!({"statementNarration": narr}).to_string()
            ],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn t(uuid: &str, rev: i64) -> Txn {
        let mut x = txn(rev);
        x.uuid = uuid.into();
        x.input.category_id = Some(1);
        x
    }

    fn push(c: &Connection, d: &Device, x: Txn) -> AckStatus {
        apply_txn_page(c, d, &[x], &[], NOW).unwrap().acks[0].status
    }

    fn state(c: &Connection, uuid: &str) -> (String, Option<String>, Option<i64>, Option<i64>) {
        c.query_row(
            "SELECT status, status_reason, matched_entry_id, applied_rev FROM mobile_txns WHERE uuid=?1",
            [uuid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
    }

    fn meta(c: &Connection, id: i64) -> serde_json::Value {
        store::entry_metadata(c, id).unwrap()
    }

    const U1: &str = "00000000-0000-4000-8000-000000000001";
    const U2: &str = "00000000-0000-4000-8000-000000000002";
    const U3: &str = "00000000-0000-4000-8000-000000000003";

    #[test]
    fn push_matches_and_enriches_with_auto_bind() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        assert_eq!(push(&c, &d, t(U1, 1)), AckStatus::Accepted);
        let (status, reason, entry_id, applied) = state(&c, U1);
        assert_eq!((status.as_str(), reason, entry_id, applied), ("matched", None, Some(e), Some(1)));
        let m = meta(&c, e);
        assert_eq!(m["expense"]["category"], "Food");
        assert_eq!(m["expense"]["source"], "mobile");
        assert_eq!(m["mobile"]["uuid"], U1);
        let binding: String = c.query_row("SELECT source FROM mobile_accounts", [], |r| r.get(0)).unwrap();
        assert_eq!(binding, "auto");
    }

    #[test]
    fn confirmed_people_reach_the_entry_and_the_learner_only() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        x.input.people = Some(json!({"with": [
            {"name": "  Asha  ", "company": null},
            {"name": "Ravi", "company": CO},
            {"name": "Meera", "company": "not-one-of-ours"}
        ], "for": "Ride"}));
        assert_eq!(push(&c, &d, x.clone()), AckStatus::Accepted);
        let m = meta(&c, e);
        // Trimmed, `for` lowercased, an unknown company kept as a name only.
        assert_eq!(m["mobile"]["people"], json!({"with": [
            {"name": "Asha", "company": null},
            {"name": "Ravi", "company": CO},
            {"name": "Meera", "company": null}
        ], "for": "ride"}));
        let row = store::get_entry(&c, e).unwrap().unwrap();
        let ctx = crate::db::daybook::context(&c, &row).unwrap();
        let mc = ctx.mobile.unwrap();
        assert_eq!(mc.people, vec!["n:asha".to_string(), format!("co:{CO}"), "n:meera".into()]);
        assert_eq!(mc.people_for.as_deref(), Some("ride"));
        // Un-confirming takes it off the entry with the rest.
        let mut y = x;
        y.rev = 2;
        y.input.review_state = crate::sync::protocol::ReviewState::AutoFilled;
        push(&c, &d, y);
        assert!(meta(&c, e).pointer("/mobile/people").is_none());
    }

    #[test]
    fn a_confirmed_place_reaches_the_entry_and_its_newest_name_wins() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        x.input.place = Some(json!({"id": "pl-1", "revision": 2, "name": " Nani's house ", "noSplits": true}));
        assert_eq!(push(&c, &d, x.clone()), AckStatus::Accepted);
        assert_eq!(
            meta(&c, e)["mobile"]["place"],
            json!({"id": "pl-1", "revision": 2, "name": "Nani's house", "noSplits": true})
        );
        let row = store::get_entry(&c, e).unwrap().unwrap();
        let mc = crate::db::daybook::context(&c, &row).unwrap().mobile.unwrap();
        assert_eq!((mc.place.as_deref(), mc.place_no_splits), (Some("pl-1"), true));
        let detail = store::expense_for_entry_test(&c, e);
        assert_eq!(detail.as_deref(), Some("Nani's house"));
        // An older revision of the place never takes the name back …
        let mut y = t(U2, 1);
        y.input.place = Some(json!({"id": "pl-1", "revision": 1, "name": "Old name"}));
        push(&c, &d, y);
        assert_eq!(meta(&c, e)["mobile"]["place"]["name"], "Nani's house");
        // … a newer one renames it on the entry too.
        let mut z = t(U2, 2);
        z.input.place = Some(json!({"id": "pl-1", "revision": 3, "name": "Nani's flat"}));
        push(&c, &d, z);
        assert_eq!(meta(&c, e)["mobile"]["place"]["name"], "Nani's flat");
        assert_eq!(meta(&c, e)["mobile"]["place"]["noSplits"], false);
        // Un-confirming takes it off with the rest.
        let mut w = x;
        w.rev = 2;
        w.input.review_state = crate::sync::protocol::ReviewState::AutoFilled;
        push(&c, &d, w);
        assert!(meta(&c, e).pointer("/mobile/place").is_none());
    }

    #[test]
    fn shared_parts_reach_the_entry_only_confirmed_and_with_known_companies() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        c.execute("INSERT INTO tally_companies (guid, name, in_bridge, fetched_at) VALUES ('co-dad', 'Navin Desai', 1, 0)", []).unwrap();
        let parts = |co: &str| json!([
            {"amountPaise": 30000, "category": "Groceries", "onBehalfOf": co},
            {"amountPaise": 24900, "category": "Food", "onBehalfOf": null}
        ]);
        let mut x = t(U1, 1);
        x.input.parts = Some(parts("co-dad"));
        push(&c, &d, x.clone());
        assert_eq!(meta(&c, e)["mobile"]["parts"], parts("co-dad"));
        let row = store::get_entry(&c, e).unwrap().unwrap();
        assert_eq!(crate::db::daybook::context(&c, &row).unwrap().mobile.unwrap().parts.len(), 2);
        // A company that isn't in Bridge takes all the parts off.
        x.rev = 2;
        x.input.parts = Some(parts("co-unknown"));
        push(&c, &d, x.clone());
        assert!(meta(&c, e).pointer("/mobile/parts").is_none());
        // A sum that differs drops the field and keeps the row.
        x.rev = 3;
        x.input.parts = Some(json!([{"amountPaise": 1}, {"amountPaise": 2}]));
        assert_eq!(push(&c, &d, x.clone()), AckStatus::Accepted);
        assert!(meta(&c, e).pointer("/mobile/parts").is_none());
        // Un-confirming takes them off with the rest.
        x.rev = 4;
        x.input.parts = Some(parts("co-dad"));
        push(&c, &d, x.clone());
        assert!(meta(&c, e).pointer("/mobile/parts").is_some());
        x.rev = 5;
        x.input.review_state = crate::sync::protocol::ReviewState::AutoFilled;
        push(&c, &d, x);
        assert!(meta(&c, e).pointer("/mobile/parts").is_none());
    }

    #[test]
    fn only_a_confirmed_row_names_a_place_and_a_pushed_partner_keeps_its_name() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        x.input.place = Some(json!({"id": "pl-1", "revision": 1, "name": "Test place"}));
        push(&c, &d, x.clone());
        assert_eq!(meta(&c, e)["mobile"]["place"]["name"], "Test place");
        // An unconfirmed draft carrying a newer revision renames nothing.
        let mut y = t(U2, 1);
        y.input.review_state = crate::sync::protocol::ReviewState::AutoFilled;
        y.input.place = Some(json!({"id": "pl-1", "revision": 2, "name": "Draft name"}));
        push(&c, &d, y);
        let rev: i64 = c.query_row("SELECT revision FROM mobile_places WHERE id = 'pl-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(rev, 1);
        assert_eq!(meta(&c, e)["mobile"]["place"]["name"], "Test place");
        // An entry whose transfer partner is already in Tally keeps the name it went with.
        let other = entry(&c, st, LED, "2026-11-12", 54900, true, "TRANSFER");
        c.execute("UPDATE ledger_entries SET tally_voucher_id = 'V1' WHERE id = ?1", [other]).unwrap();
        c.execute("UPDATE ledger_entries SET fund_transfer_partner_id = ?2 WHERE id = ?1", [e, other]).unwrap();
        let mut z = t(U3, 1);
        z.input.place = Some(json!({"id": "pl-1", "revision": 3, "name": "New name"}));
        push(&c, &d, z);
        let name: String = c.query_row("SELECT name FROM mobile_places WHERE id = 'pl-1'", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "New name");
        assert_eq!(meta(&c, e)["mobile"]["place"]["name"], "Test place");
    }

    #[test]
    fn a_bad_place_value_is_dropped_without_its_name_anywhere() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        x.input.place = Some(json!({"id": "pl-1", "revision": 1, "name": format!("Zebulon {}", "x".repeat(60))}));
        let page = apply_txn_page(&c, &d, std::slice::from_ref(&x), &[], NOW).unwrap();
        assert_eq!(page.acks[0].status, AckStatus::Accepted);
        let m = meta(&c, e);
        assert_eq!(m["expense"]["category"], "Food");
        assert!(m.pointer("/mobile/place").is_none());
        let stored: String = c.query_row("SELECT input FROM mobile_txns WHERE uuid=?1", [U1], |r| r.get(0)).unwrap();
        assert!(!stored.contains("Zebulon"), "{stored}");
        let places: i64 = c.query_row("SELECT COUNT(*) FROM mobile_places", [], |r| r.get(0)).unwrap();
        assert_eq!(places, 0);
        assert!(!serde_json::to_string(&page.acks).unwrap().contains("Zebulon"));
        let why = crate::mobile::place::clean_place(&mut x.input.clone()).unwrap();
        let line = mobile::place_dropped_log(U1, 1, why);
        assert!(!line.contains("Zebulon") && line.contains(U1), "{line}");
        let events = format!("{:?}", crate::telemetry::rows_collected_for_page(&[x.clone()], &page.acks));
        assert!(!events.contains("Zebulon"), "{events}");
        // A good place never reaches the statistics either.
        let mut ok = x;
        ok.input.place = Some(json!({"id": "pl-1", "revision": 1, "name": "Zebulon Villa"}));
        let page = apply_txn_page(&c, &d, std::slice::from_ref(&ok), &[], NOW).unwrap();
        let events = format!("{:?}", crate::telemetry::rows_collected_for_page(&[ok], &page.acks));
        assert!(!events.contains("Zebulon") && !serde_json::to_string(&page.acks).unwrap().contains("Zebulon"));
    }

    #[test]
    fn a_bad_people_value_is_dropped_without_a_name_anywhere() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        // A name over 60 characters breaks the rule; the payment still lands.
        let long = format!("Zebulon {}", "x".repeat(60));
        x.input.people = Some(json!({"with": [{"name": "Zebulon"}, {"name": long}], "for": "split"}));
        let page = apply_txn_page(&c, &d, std::slice::from_ref(&x), &[], NOW).unwrap();
        assert_eq!(page.acks[0].status, AckStatus::Accepted);
        assert_eq!(state(&c, U1).2, Some(e));
        let m = meta(&c, e);
        assert_eq!(m["expense"]["category"], "Food");
        assert!(m.pointer("/mobile/people").is_none());
        // Not stored on the phone row either.
        let stored: String = c.query_row("SELECT input FROM mobile_txns WHERE uuid=?1", [U1], |r| r.get(0)).unwrap();
        assert!(!stored.contains("Zebulon"), "{stored}");
        // The ack, the log line and the usage statistics carry no name.
        let ack = serde_json::to_string(&page.acks).unwrap();
        assert!(!ack.contains("Zebulon"), "{ack}");
        let why = crate::mobile::people::clean_people(&mut x.input.clone()).unwrap();
        let line = mobile::people_dropped_log(U1, 1, why);
        assert!(!line.contains("Zebulon") && line.contains(U1), "{line}");
        let events = format!("{:?}", crate::telemetry::rows_collected_for_page(&[x.clone()], &page.acks));
        assert!(!events.contains("Zebulon"), "{events}");
        // A good value never reaches the statistics either.
        let mut ok = x;
        ok.input.people = Some(json!({"with": [{"name": "Zebulon"}]}));
        let page = apply_txn_page(&c, &d, std::slice::from_ref(&ok), &[], NOW).unwrap();
        let events = format!("{:?}", crate::telemetry::rows_collected_for_page(&[ok], &page.acks));
        assert!(!events.contains("Zebulon") && !serde_json::to_string(&page.acks).unwrap().contains("Zebulon"));
    }

    #[test]
    fn settlement_receipt_type_is_written_to_metadata_mobile() {
        use crate::sync::protocol::{Direction, ReceiptType};
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, true, "REFUND BUNDL TECH");
        let mut x = t(U1, 1);
        x.facts.direction = Direction::Cr;
        x.input.kind = None;
        x.input.receipt_type = Some(ReceiptType::Settlement);
        x.input.settlement_reason = Some("refund".into());
        assert_eq!(push(&c, &d, x), AckStatus::Accepted);
        assert_eq!(state(&c, U1).2, Some(e));
        let m = meta(&c, e);
        assert_eq!(m["mobile"]["receiptType"], "settlement");
        assert_eq!(m["mobile"]["settlementReason"], "refund");
        assert_eq!(m["expense"]["category"], "Food");
    }

    #[test]
    fn without_receipt_type_metadata_carries_nulls() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        assert_eq!(push(&c, &d, t(U1, 1)), AckStatus::Accepted);
        let m = meta(&c, e);
        assert!(m["mobile"]["receiptType"].is_null());
        assert!(m["mobile"]["settlementReason"].is_null());
    }

    #[test]
    fn tie_is_ambiguous_and_manual_link_resolves_it() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e1 = entry(&c, st, LED, "2026-11-10", 54900, false, "POS 1111");
        let e2 = entry(&c, st, LED, "2026-11-10", 54900, false, "POS 2222");
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).0, "ambiguous");
        let w = work_list(&c).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].candidate_ids, vec![e1, e2]);
        // An entry outside the account is refused; a tied one links and enriches.
        let other = stmt(&c, LED2, "2026-11-01", "2026-11-30");
        let foreign = entry(&c, other, LED2, "2026-11-10", 54900, false, "C");
        assert!(link_manual(&c, U1, foreign, NOW).is_err());
        link_manual(&c, U1, e2, NOW).unwrap();
        let (status, _, entry_id, applied) = state(&c, U1);
        assert_eq!((status.as_str(), entry_id, applied), ("matched", Some(e2), Some(1)));
        assert_eq!(meta(&c, e2)["mobile"]["uuid"], U1);
        let on: String = c.query_row("SELECT matched_on FROM mobile_txns", [], |r| r.get(0)).unwrap();
        assert_eq!(on, "manual");
        // Linked: no longer free for another row.
        assert!(free_candidate_ids(&c, U1).unwrap().contains(&e1));
        assert!(!free_candidate_ids(&c, U1).unwrap().contains(&e2));
    }

    #[test]
    fn second_phone_is_a_duplicate() {
        let c = db();
        let d1 = pair(&c, 1);
        let d2 = pair(&c, 2);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d1, t(U1, 1));
        let mut second = t(U2, 1);
        second.facts.txn_at += 30_000;
        push(&c, &d2, second);
        let dup: Option<String> = c.query_row("SELECT duplicate_of FROM mobile_txns WHERE uuid=?1", [U2], |r| r.get(0)).unwrap();
        assert_eq!(state(&c, U2).0, "duplicate");
        assert_eq!(dup.as_deref(), Some(U1));
        assert_eq!(state(&c, U1).2, Some(e));
        assert_eq!(meta(&c, e)["mobile"]["uuid"], U1);
    }

    /// A second company with no bank ledger of its own, and a phone paired to it.
    fn other_company_phone(c: &Connection) -> Device {
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-2', 'Rita Desai')", []).unwrap();
        let (tok, _) = create_pairing_token(c, "co-2", None, 300, NOW).unwrap();
        pair_device(c, &tok, "Phone 9", "0.1.0", 1, &format!("{:064x}", 9), NOW).unwrap()
    }

    fn quiet(uuid: &str) -> Txn {
        let mut x = t(uuid, 1);
        x.input.review_state = ReviewState::NeedsDetails;
        x.input.category_id = None;
        x
    }

    fn dup_of(c: &Connection, uuid: &str) -> Option<String> {
        c.query_row("SELECT duplicate_of FROM mobile_txns WHERE uuid=?1", [uuid], |r| r.get(0)).unwrap()
    }

    #[test]
    fn a_joint_account_binds_in_the_primary_holders_company() {
        let c = db();
        let d = other_company_phone(&c);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).2, Some(e));
        let (company, ledger): (String, String) =
            c.query_row("SELECT company, ledger_guid FROM mobile_accounts", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((company.as_str(), ledger.as_str()), ("co-2", LED));
        // Two other companies' ledgers fit: nothing is guessed.
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-3', 'Navin Desai')", []).unwrap();
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no, is_bank) VALUES ('co-3-b', 'co-3', 'SBI 8890', '8890', 1)",
            [],
        )
        .unwrap();
        let mut other = t(U2, 1);
        other.facts.account_tail = Some("8890".into());
        push(&c, &d, other);
        assert_eq!(state(&c, U2).0, "unbound");
    }

    #[test]
    fn the_managers_answered_copy_keeps_the_payment_over_a_quiet_backup() {
        let c = db();
        let manager = pair(&c, 1);
        let holder = other_company_phone(&c);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        // The other holder's phone doesn't wait, so its quiet copy is first.
        push(&c, &holder, quiet(U1));
        assert_eq!(state(&c, U1).2, Some(e));
        let mut answered = t(U2, 1);
        answered.facts.txn_at += 30_000;
        push(&c, &manager, answered);
        assert_eq!(state(&c, U2).2, Some(e));
        assert_eq!(meta(&c, e)["mobile"]["uuid"], U2);
        assert_eq!(meta(&c, e)["expense"]["category"], "Food");
        assert_eq!((state(&c, U1).0.as_str(), dup_of(&c, U1).as_deref()), ("duplicate", Some(U2)));
        // A third copy that came after points at the keeper too, and a rerun changes nothing.
        let mut third = quiet(U3);
        third.facts.txn_at += 60_000;
        push(&c, &pair(&c, 3), third);
        assert_eq!(dup_of(&c, U3).as_deref(), Some(U2));
        let r = run_matching(&c, &Scope::Account { company: CO, institution: "HDFC Bank", kind: "creditCard", tail: "4321" }, NOW)
            .unwrap();
        assert!(r.changed.is_empty(), "{r:?}");
        let r = run_matching(&c, &Scope::Uuids(&[U1.to_string(), U2.to_string(), U3.to_string()]), NOW).unwrap();
        assert!(r.changed.is_empty(), "{r:?}");
        assert_eq!(state(&c, U2).2, Some(e));
    }

    #[test]
    fn a_confirmed_copy_first_keeps_the_payment() {
        let c = db();
        let manager = pair(&c, 1);
        let holder = other_company_phone(&c);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &manager, t(U1, 1));
        let mut backup = quiet(U2);
        backup.facts.txn_at += 30_000;
        push(&c, &holder, backup);
        assert_eq!(dup_of(&c, U2).as_deref(), Some(U1));
        assert_eq!(meta(&c, e)["mobile"]["uuid"], U1);
    }

    #[test]
    fn another_companys_ledger_needs_its_number_and_bank_name() {
        let c = db();
        let d = other_company_phone(&c);
        // Same last four only in a ledger's name: maybe a relative's card.
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no, is_bank) VALUES ('co-1-n', 'co-1', 'HDFC CC 5555', NULL, 1)",
            [],
        )
        .unwrap();
        let mut by_name = t(U1, 1);
        by_name.facts.account_tail = Some("5555".into());
        push(&c, &d, by_name);
        assert_eq!(state(&c, U1).0, "unbound");
        // The number fits but the ledger names another bank.
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no, is_bank) VALUES ('co-1-s', 'co-1', 'SBI Savings', '00007777', 1)",
            [],
        )
        .unwrap();
        let mut other_bank = t(U2, 1);
        other_bank.facts.account_tail = Some("7777".into());
        push(&c, &d, other_bank);
        assert_eq!(state(&c, U2).0, "unbound");
        let bound: i64 = c.query_row("SELECT COUNT(*) FROM mobile_accounts", [], |r| r.get(0)).unwrap();
        assert_eq!(bound, 0);
    }

    #[test]
    fn a_copy_linked_to_a_pushed_entry_stays_the_keeper() {
        let c = db();
        let manager = pair(&c, 1);
        let holder = other_company_phone(&c);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &holder, quiet(U1));
        assert_eq!(state(&c, U1).2, Some(e));
        c.execute("UPDATE ledger_entries SET tally_voucher_id = 'V1' WHERE id = ?1", [e]).unwrap();
        let mut answered = t(U2, 1);
        answered.facts.txn_at += 30_000;
        push(&c, &manager, answered);
        assert_eq!(state(&c, U1).2, Some(e));
        assert_eq!(dup_of(&c, U2).as_deref(), Some(U1));
    }

    fn mail_txn(uuid: &str, rev: i64) -> Txn {
        use crate::sync::protocol::{MailBody, TxnSource};
        let mut x = t(uuid, rev);
        x.facts.source = TxnSource::Mail;
        x.facts.sms = None;
        x.facts.mail = Some(MailBody {
            sender: "alerts@bank.example".into(),
            subject: "Card transaction alert".into(),
            received_at: x.facts.txn_at + 20_000,
            message_id: Some("<m1@bank.example>".into()),
            body: Some("Rs.549.00 spent on card 4321".into()),
        });
        x
    }

    #[test]
    fn mail_row_waits_for_the_statement_then_matches_like_an_sms() {
        let c = db();
        let d = pair(&c, 1);
        assert_eq!(push(&c, &d, mail_txn(U1, 1)), AckStatus::Accepted);
        // No statement yet: it waits, and nothing is created in the Daybook.
        assert_eq!(state(&c, U1).0, "pending");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "BUNDL TECH");
        after_statement_import(&c, st);
        assert_eq!(state(&c, U1).2, Some(e));
        assert_eq!(meta(&c, e)["mobile"]["uuid"], U1);
        // The mail is kept with the stored facts.
        let src: String = c
            .query_row("SELECT json_extract(facts, '$.mail.subject') FROM mobile_txns WHERE uuid=?1", [U1], |r| r.get(0))
            .unwrap();
        assert_eq!(src, "Card transaction alert");
    }

    #[test]
    fn same_phone_sms_and_mail_for_one_payment_link_once() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        push(&c, &d, mail_txn(U2, 1));
        assert_eq!(state(&c, U1).2, Some(e));
        assert_eq!(state(&c, U2).0, "duplicate");
        let dup: Option<String> = c.query_row("SELECT duplicate_of FROM mobile_txns WHERE uuid=?1", [U2], |r| r.get(0)).unwrap();
        assert_eq!(dup.as_deref(), Some(U1));
    }

    #[test]
    fn folding_mail_into_sms_on_a_later_rev_rematches() {
        use crate::sync::protocol::{SmsBody, TxnSource};
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, mail_txn(U1, 1));
        assert_eq!(state(&c, U1).2, Some(e));
        let mut folded = mail_txn(U1, 2);
        folded.facts.source = TxnSource::Sms;
        folded.facts.sms = Some(SmsBody { sender: "AX-BANK".into(), body: "Spent".into(), received_at: 1 });
        assert_eq!(push(&c, &d, folded), AckStatus::Accepted);
        let (status, _, entry_id, applied) = state(&c, U1);
        assert_eq!((status.as_str(), entry_id, applied), ("matched", Some(e), Some(2)));
        let src: String =
            c.query_row("SELECT json_extract(facts, '$.source') FROM mobile_txns WHERE uuid=?1", [U1], |r| r.get(0)).unwrap();
        assert_eq!(src, "sms");
    }

    #[test]
    fn later_statement_triggers_match_and_coverage_decides_unmatched() {
        let c = db();
        let d = pair(&c, 1);
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).0, "pending");
        // A statement that reaches only to the txn date: still waiting.
        let st = stmt(&c, LED, "2026-11-01", "2026-11-11");
        let r = run_matching(&c, &Scope::Uuids(&[U1.to_string()]), NOW).unwrap();
        assert!(r.changed.is_empty());
        assert_eq!(state(&c, U1).0, "pending");
        // The import brings the entry: the confirm_import hook matches it.
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        after_statement_import(&c, st);
        assert_eq!(state(&c, U1).2, Some(e));
        // Another row with nothing to match and coverage well past: unmatched.
        let mut x = t(U2, 1);
        x.facts.amount_paise = 11100;
        x.facts.txn_at += 10 * 60_000;
        c.execute("UPDATE statements SET to_date='2026-11-30' WHERE id=?1", [st]).unwrap();
        push(&c, &d, x);
        assert_eq!(state(&c, U2), ("unmatched".into(), Some("noCandidate".into()), None, None));
        // Dismiss needs a comment.
        assert!(dismiss(&c, U2, "  ", NOW).is_err());
        dismiss(&c, U2, "cash refund", NOW).unwrap();
        assert_eq!(state(&c, U2).0, "ignored");
        assert_eq!(state(&c, U2).1.as_deref(), Some("dismissed"));
        // A newer rev with the same facts keeps the dismissal.
        push(&c, &d, { let mut y = t(U2, 2); y.facts.amount_paise = 11100; y.facts.txn_at += 10 * 60_000; y });
        assert_eq!(state(&c, U2).0, "ignored");
    }

    /// USD 14.99 (invented), the phone's estimate arriving on rev 2.
    fn usd(uuid: &str, rev: i64, est: Option<i64>) -> Txn {
        let mut x = t(uuid, rev);
        x.facts.currency = Some("USD".into());
        x.facts.amount_paise = 1_499;
        x.facts.fx = est.map(|inr_paise| crate::sync::protocol::FxEstimate { inr_paise, rate_date: "2026-11-09".into() });
        x
    }

    #[test]
    fn foreign_payment_waits_for_its_estimate_then_matches_the_band() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-11");
        let purchase = entry(&c, st, LED, "2026-11-11", 123_950, false, "EXAMPLE APP");
        entry(&c, st, LED, "2026-11-11", 2_169, false, "MARKUP FEE");
        // No estimate, nothing printed, statement not past the window: waiting.
        push(&c, &d, usd(U1, 1, None));
        assert_eq!(state(&c, U1), ("pending".into(), Some("awaitingStatement".into()), None, None));
        // The estimate arrives: the purchase line, not the fee.
        push(&c, &d, usd(U1, 2, Some(120_000)));
        assert_eq!(state(&c, U1).2, Some(purchase));
        let on: String = c.query_row("SELECT matched_on FROM mobile_txns", [], |r| r.get(0)).unwrap();
        assert_eq!(on, "fxBand");
        // A later estimate outside the band releases the link (a matcher-facts change).
        push(&c, &d, usd(U1, 3, Some(200_000)));
        assert_eq!(state(&c, U1).2, None);
    }

    #[test]
    fn a_matched_payment_reports_its_card_fees_to_the_phone() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-13");
        let purchase = entry(&c, st, LED, "2026-11-11", 123_950, false, "EXAMPLE APP");
        push(&c, &d, usd(U1, 1, Some(120_000)));
        assert_eq!(state(&c, U1).2, Some(purchase));
        let before = crate::db::mobile::changes_since(&c, &d, 0, 200).unwrap();
        assert_eq!(before.changes[0].card_fees, None);
        // The fee lines arrive later (1.75 % = 21.69, 18 % GST = 3.90; invented).
        let markup = entry(&c, st, LED, "2026-11-13", 2_169, false, "MARKUP FEE");
        entry(&c, st, LED, "2026-11-13", 390, false, "IGST ON MARKUP");
        crate::db::card_fees::link_range(&c, LED, "2026-11-01".parse().unwrap(), "2026-11-13".parse().unwrap()).unwrap();
        let ch = crate::db::mobile::changes_since(&c, &d, before.next_since, 200).unwrap();
        assert_eq!(ch.changes.len(), 1, "linking re-stamps the phone's row");
        let fees = ch.changes[0].card_fees.clone().unwrap();
        assert_eq!((fees.markup_paise, fees.gst_paise, fees.rate_bps), (2_169, 390, 175));
        // The markup line is deleted: the row is re-stamped and the fees are gone.
        crate::db::store::soft_delete(&c, markup, "wrong line").unwrap();
        let after = crate::db::mobile::changes_since(&c, &d, ch.next_since, 200).unwrap();
        assert_eq!(after.changes.len(), 1);
        assert_eq!(after.changes[0].card_fees, None);
    }

    #[test]
    fn a_matched_payment_reports_its_card_refund_to_the_phone() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let purchase = entry(&c, st, LED, "2026-11-11", 54900, false, "EXAMPLE STORE");
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).2, Some(purchase));
        let before = crate::db::mobile::changes_since(&c, &d, 0, 200).unwrap();
        assert_eq!(before.changes[0].card_refund, None);
        // A part refund two weeks later (invented figures); a bill payment never links.
        let refund = entry(&c, st, LED, "2026-11-25", 20_000, true, "REFUND EXAMPLE STORE");
        entry(&c, st, LED, "2026-11-26", 54900, true, "PAYMENT RECEIVED EXAMPLE STORE");
        crate::db::card_refunds::link_range(&c, LED, "2026-11-01".parse().unwrap(), "2026-11-30".parse().unwrap()).unwrap();
        let ch = crate::db::mobile::changes_since(&c, &d, before.next_since, 200).unwrap();
        assert_eq!(ch.changes.len(), 1, "linking re-stamps the phone's row");
        let r = ch.changes[0].card_refund.clone().unwrap();
        assert_eq!((r.refund_paise, r.markup_paise, r.gst_paise), (20_000, 0, 0));
        // The refund line is deleted: re-stamped, the refund is gone.
        crate::db::store::soft_delete(&c, refund, "wrong line").unwrap();
        let after = crate::db::mobile::changes_since(&c, &d, ch.next_since, 200).unwrap();
        assert_eq!(after.changes.len(), 1);
        assert_eq!(after.changes[0].card_refund, None);
    }

    #[test]
    fn foreign_payment_unmatched_once_the_statement_is_past() {
        let c = db();
        let d = pair(&c, 1);
        stmt(&c, LED, "2026-11-01", "2026-11-30");
        push(&c, &d, usd(U1, 1, Some(120_000)));
        assert_eq!(state(&c, U1), ("unmatched".into(), Some("foreignCurrency".into()), None, None));
    }

    #[test]
    fn fact_change_releases_and_rematches() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e1 = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        let e2 = entry(&c, st, LED, "2026-11-10", 70000, false, "B");
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).2, Some(e1));
        let mut x = t(U1, 2);
        x.facts.amount_paise = 70000;
        push(&c, &d, x);
        assert_eq!(state(&c, U1).2, Some(e2));
        assert!(meta(&c, e1).get("mobile").is_none() && meta(&c, e1).get("expense").is_none());
        assert_eq!(meta(&c, e2)["mobile"]["rev"], 2);
        // A change that matches nothing leaves the row waiting with no link.
        let mut y = t(U1, 3);
        y.facts.amount_paise = 12300;
        push(&c, &d, y);
        assert_eq!(state(&c, U1).2, None);
        assert!(meta(&c, e2).get("mobile").is_none());
    }

    #[test]
    fn unconfirming_removes_enrichment_but_keeps_link_and_notexpense_releases() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        let mut x = t(U1, 2);
        x.input.review_state = ReviewState::NeedsDetails;
        push(&c, &d, x);
        assert_eq!(state(&c, U1), ("matched".into(), None, Some(e), None));
        assert!(meta(&c, e).get("expense").is_none() && meta(&c, e).get("mobile").is_none());
        push(&c, &d, t(U1, 3));
        assert_eq!(state(&c, U1).3, Some(3));
        assert_eq!(meta(&c, e)["expense"]["category"], "Food");
        let mut n = t(U1, 4);
        n.input.review_state = ReviewState::NotExpense;
        push(&c, &d, n);
        assert_eq!(state(&c, U1).0, "ignored");
        assert_eq!(state(&c, U1).2, None);
        assert!(meta(&c, e).get("mobile").is_none());
    }

    #[test]
    fn soft_delete_releases_and_restore_rematches() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        store::soft_delete(&c, e, "oops").unwrap();
        assert_eq!(state(&c, U1), ("pending".into(), Some("awaitingStatement".into()), None, None));
        assert!(meta(&c, e).get("mobile").is_none());
        store::restore_entry(&c, e).unwrap();
        assert_eq!(state(&c, U1).2, Some(e));
        assert_eq!(meta(&c, e)["mobile"]["uuid"], U1);
    }

    #[test]
    fn void_statement_releases_with_voided_reason() {
        let mut c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        store::void_statement(&mut c, st, "wrong file").unwrap();
        assert_eq!(state(&c, U1), ("pending".into(), Some("voided".into()), None, None));
    }

    #[test]
    fn contra_merge_moves_the_link_without_overwriting() {
        let mut c = db();
        let d = pair(&c, 1);
        let s1 = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let s2 = stmt(&c, LED2, "2026-11-01", "2026-11-30");
        let x = entry(&c, s1, LED, "2026-11-10", 54900, false, "to icici");
        let y = entry(&c, s2, LED2, "2026-11-10", 54900, true, "from hdfc");
        push(&c, &d, t(U1, 1));
        let mut b = t(U2, 1);
        b.facts.institution = Some("ICICI Bank".into());
        b.facts.account_tail = Some("8890".into());
        b.facts.account_kind = crate::sync::protocol::AccountKind::Bank;
        b.facts.direction = Direction::Cr;
        b.facts.txn_at += 3_600_000;
        mobile::bind_account(
            &c, CO, "ICICI Bank", "8890", crate::sync::protocol::AccountKind::Bank, LED2,
            crate::sync::protocol::BindingSource::Desktop, NOW,
        )
        .unwrap();
        push(&c, &d, b);
        assert_eq!((state(&c, U1).2, state(&c, U2).2), (Some(x), Some(y)));
        store::merge_contra(&mut c, x, y, "own transfer").unwrap();
        // B follows to the survivor but does not displace A's enrichment.
        assert_eq!(state(&c, U2), ("matched".into(), None, Some(x), None));
        assert_eq!(meta(&c, x)["mobile"]["uuid"], U1);
        assert!(meta(&c, y).get("mobile").is_none());
        // Unmerge sends B back to the revived entry, taking its enrichment along.
        store::unmerge_contra(&mut c, x).unwrap();
        assert_eq!(state(&c, U2).0, "matched");
        assert_eq!(state(&c, U2).2, Some(y));
        assert_eq!(meta(&c, y)["mobile"]["uuid"], U2);
        // A stays on its own entry, enrichment intact.
        assert_eq!(state(&c, U1).2, Some(x));
        assert_eq!(meta(&c, x)["mobile"]["uuid"], U1);
    }

    #[test]
    fn new_rev_keeps_the_routed_match_ledger() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).0, "matched");
        // Simulate an add-on card routed through its parent card's ledger.
        c.execute("UPDATE mobile_txns SET match_ledger_guid = ?2 WHERE uuid = ?1", params![U1, LED]).unwrap();
        c.execute("UPDATE mobile_txns SET match_ledger_guid = 'parent-card' WHERE uuid = ?1", [U1]).unwrap();
        let mut r2 = t(U1, 2);
        r2.input.notes = Some("lunch".into());
        assert_eq!(push(&c, &d, r2), AckStatus::Accepted);
        let ml: Option<String> =
            c.query_row("SELECT match_ledger_guid FROM mobile_txns WHERE uuid=?1", [U1], |r| r.get(0)).unwrap();
        assert_eq!(ml.as_deref(), Some("parent-card"));
        assert_eq!(state(&c, U1).0, "matched");
    }

    #[test]
    fn matching_classifies_enriched_entries_once() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        entry(&c, st, LED, "2026-11-12", 11100, false, "B");
        let mut b = t(U2, 1);
        b.facts.amount_paise = 11100;
        b.facts.txn_date = "2026-11-12".into();
        b.facts.txn_at += 2 * 86_400_000;
        RECLASSIFY_CALLS.with(|n| n.set(0));
        apply_txn_page(&c, &d, &[t(U1, 1), b], &[], NOW).unwrap();
        assert_eq!(state(&c, U1).0, "matched");
        assert_eq!(state(&c, U2).0, "matched");
        assert_eq!(RECLASSIFY_CALLS.with(|n| n.get()), 1, "one classify_entries call for the whole run");
    }

    #[test]
    fn statement_import_rescan_reaches_the_candidate_window() {
        let c = db();
        let d = pair(&c, 1);
        let mut x = t(U1, 1);
        x.facts.reference = Some("558812340011".into());
        x.facts.ref_type = Some("utr".into());
        push(&c, &d, x);
        assert_eq!(state(&c, U1).0, "pending");
        // The statement starts 5 days after the txn: beyond the 3-day date window
        // but inside the 7-day candidate window the reference tier accepts.
        let st = stmt(&c, LED, "2026-11-15", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-15", 54900, false, "UPI 558812340011 BUNDL");
        after_statement_import(&c, st);
        assert_eq!(state(&c, U1).2, Some(e));
    }

    #[test]
    fn pushed_entries_are_untouched_and_not_candidates() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        push(&c, &d, t(U1, 1));
        c.execute("UPDATE ledger_entries SET tally_voucher_id = 'V1' WHERE id = ?1", [e]).unwrap();
        let before = meta(&c, e);
        assert_eq!(push(&c, &d, t(U1, 2)), AckStatus::Locked);
        assert_eq!(meta(&c, e), before);
        // A new row cannot claim the pushed entry.
        let mut x = t(U2, 1);
        x.facts.txn_at += 3_600_000;
        push(&c, &d, x);
        assert_eq!(state(&c, U2).2, None);
    }

    #[test]
    fn expense_report_metadata_is_never_overwritten() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let owned = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        store::write_entry_metadata(&c, owned, &json!({"expense": {"category": "Travel", "source": "report"}})).unwrap();
        // Not a candidate while a report owns it.
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).2, None);
        // A report landing on an already linked entry: mobile writes only metadata.mobile.
        let e2 = entry(&c, st, LED, "2026-11-12", 88800, false, "B");
        let mut x = t(U2, 1);
        x.facts.amount_paise = 88800;
        x.facts.txn_date = "2026-11-12".into();
        x.facts.txn_at += 86_400_000;
        x.input.review_state = ReviewState::NeedsDetails;
        push(&c, &d, x.clone());
        assert_eq!(state(&c, U2).2, Some(e2));
        store::write_entry_metadata(&c, e2, &json!({"statementNarration": "B", "expense": {"category": "Rent", "source": "report"}})).unwrap();
        x.rev = 2;
        x.input.review_state = ReviewState::Confirmed;
        push(&c, &d, x);
        let m = meta(&c, e2);
        assert_eq!(m["expense"]["category"], "Rent");
        assert_eq!(m["mobile"]["uuid"], U2);
    }

    #[test]
    fn expense_import_candidates_skip_mobile_links() {
        let c = db();
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-10", 54900, false, "A");
        assert_eq!(store::active_entries_for_match(&c, &[LED.to_string()]).unwrap().len(), 1);
        push(&c, &d, t(U1, 1));
        assert_eq!(state(&c, U1).2, Some(e));
        assert!(store::active_entries_for_match(&c, &[LED.to_string()]).unwrap().is_empty());
        let _ = facts();
        let _ = input();
    }

    // --- re-classification after enrichment -----------------------------------------

    fn slot_state(c: &Connection, entry: i64, slot: &str) -> Option<(String, Option<String>)> {
        crate::db::learn::assignment(c, "daybook", entry, slot).unwrap().map(|a| (a.state, a.label_id))
    }

    /// Company B, linked to the card's company by a family-loan pair, and an
    /// expense head named like the phone's category.
    fn with_link_and_head(c: &Connection) {
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-2', 'Trust')", []).unwrap();
        for (g, co, n, lg) in [
            ("co-1-fam", CO, "Loan to Trust", Some("familyLoan")),
            ("co-2-fam", "co-2", "Loan from Family", Some("familyLoan")),
            ("co-1-food", CO, "Food", None),
        ] {
            c.execute(
                "INSERT INTO tally_ledgers (guid, company, name, link_group) VALUES (?1, ?2, ?3, ?4)",
                params![g, co, n, lg],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO intercompany_links (company_a, ledger_a_guid, ledger_a_name, group_kind_a,
                company_b, ledger_b_guid, ledger_b_name, group_kind_b)
             VALUES ('co-1', 'co-1-fam', 'Loan to Trust', 'familyLoan', 'co-2', 'co-2-fam', 'Loan from Family', 'familyLoan')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn enrichment_reclassifies_unreviewed_slots_only() {
        let c = db();
        with_link_and_head(&c);
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        // The accountant already reviewed the narration (keep the statement's).
        crate::db::learn::upsert_assignment(
            &c,
            "daybook",
            &crate::models::SlotAssignment {
                entity_id: e,
                slot: "narration".into(),
                field: "narration".into(),
                label_id: Some("stmt".into()),
                label_name: Some("(statement narration)".into()),
                state: "reviewed".into(),
                confidence: 1.0,
                suggestions: vec![],
                reason: None,
                updated_at: None,
            },
        )
        .unwrap();
        let before: i64 = c.query_row("SELECT COUNT(*) FROM learn_examples", [], |r| r.get(0)).unwrap();

        let mut x = t(U1, 1);
        x.input.on_behalf_of = Some("co-2".into());
        assert_eq!(push(&c, &d, x), AckStatus::Accepted);
        assert_eq!(state(&c, U1).2, Some(e));

        // Re-classified on enrichment: the unreviewed rows now have verdicts…
        assert!(slot_state(&c, e, "counterLedger").is_some());
        // …and the direct proposal is waiting on the type row, never applied.
        let ty = slot_state(&c, e, "type").unwrap();
        assert_eq!(ty, ("conflict".into(), Some("crossPosting".into())));
        assert_eq!(store::get_entry(&c, e).unwrap().unwrap().entry_type, "normal");
        // The reviewed narration is untouched, and nothing was taught.
        assert_eq!(slot_state(&c, e, "narration").unwrap().0, "reviewed");
        let after: i64 = c.query_row("SELECT COUNT(*) FROM learn_examples", [], |r| r.get(0)).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn on_behalf_of_own_company_proposes_nothing() {
        let c = db();
        with_link_and_head(&c);
        let d = pair(&c, 1);
        let st = stmt(&c, LED, "2026-11-01", "2026-11-30");
        let e = entry(&c, st, LED, "2026-11-11", 54900, false, "BUNDL TECH");
        let mut x = t(U1, 1);
        x.input.on_behalf_of = Some(CO.into());
        push(&c, &d, x);
        assert_eq!(slot_state(&c, e, "type").unwrap().0, "auto");
    }
}
