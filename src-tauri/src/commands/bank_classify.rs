//! Classify Bank: run the assignment learner over imported statement entries,
//! serve the review screen, and turn the user's review actions (accept / chip /
//! edit / type change) into both the stored entry (via the Day Book's store
//! mutators — no new write paths) and the learner's rewards. The adapter is
//! `daybook::classify`, the DB context `db::daybook`. Design:
//! `docs/daybook-classifier.md`.
//!
//! Every value the classifier fills stays *to review*; an entry pushes to
//! Tally only once every row is reviewed (`db::daybook::unreviewed`, the push
//! gate). A proposed type change writes nothing until accepted
//! (`convert_bank_entry`).

use std::collections::HashMap;

use rusqlite::Connection;
use tauri::State;

use crate::daybook::classify::{self as dc, Master, SlotDef, Under, DOMAIN};
use crate::daybook::narration::{self};
use crate::daybook::seed;
use crate::db::{self, daybook as dbd, learn::AppliedReward, store};
use crate::error::{Error, Result};
use crate::learn::{self, Candidate, Config, Example};
use crate::models::{
    BankBulkAction, BankBulkResult, BankBulkSkip, BankEntryReview, BankNarrationPreview, NarrationFieldGap, NarrationSample, BankReviewItem, BankReviewPage,
    BankTypeOptions, SplitProposalLine, EntryQuery, LedgerEntryRow, NarrationSegment, ReviewSlot, SeedImportReport, SeedInfo,
    SimilarDecision, SimilarSource, SlotAssignment, SlotDecision, SlotNeighbours, SlotOptions, SplitLineInput, StatusCount,
    TradeClassifyResult,
};
use crate::db::bank_classify::*;
use crate::state::AppState;

fn with_db<T>(state: &State<'_, AppState>, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

/// `with_db` for a Daybook action the user can undo with Ctrl+Z
/// (`db::undo`): everything it writes is one undo step.
fn with_undo<T>(state: &State<'_, AppState>, label: &str, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    with_db(state, |conn| db::undo::record(conn, label, f))
}

// --- Review items ---------------------------------------------------------------

/// The review item of a loaded entry with display names resolved, and every
/// slot's options.
fn item_for(conn: &Connection, cache: &mut Cache, l: &Loaded) -> Result<(BankReviewItem, Vec<SlotOptions>)> {
    let verdicts = db::learn::assignments(conn, DOMAIN, Some(&[l.row.id]))?;
    let scope = Scope::of(&l.facts);
    let mut slots = Vec::new();
    let mut all_opts = Vec::new();
    for def in dc::slots(&l.facts) {
        let opts = if read_only(l) { Vec::new() } else { options(conn, cache, l, &def, &scope)? };
        let mut s = dc::review_slot(&def, verdicts.iter().find(|a| a.slot == def.slot));
        if let Some(id) = &s.current_id {
            if let Some(o) = opts.iter().find(|o| &o.id == id) {
                s.current_name = Some(o.name.clone());
            } else if def.master == Master::Company {
                s.current_name = Some(cache.company_name(conn, id)?);
            }
        }
        if def.master == Master::Type {
            if let Some(a) = s.assigned_id.clone() {
                let mut name = dc::type_label(&a).to_string();
                // A proposed change names where it goes ("Cross-posting →
                // Company B"), decided exactly as the change panel will.
                if s.state.as_deref() == Some("conflict") && !read_only(l) {
                    if let Some(target) = proposed_target(conn, cache, l, &a)? {
                        name = format!("{name} → {target}");
                    }
                }
                s.assigned_name = Some(name);
            }
        }
        all_opts.push(SlotOptions { slot: def.slot.into(), options: opts });
        slots.push(s);
    }
    let classified = !verdicts.is_empty();
    Ok((dc::entry_status(&l.facts, &mut slots, classified), all_opts))
}

/// The company a proposed type change would go to: a cross-posting's
/// company, or a fund transfer's (its single opposite entry's) company.
fn proposed_target(conn: &Connection, cache: &mut Cache, l: &Loaded, target: &str) -> Result<Option<String>> {
    let company = match target {
        "crossPosting" => type_options(conn, cache, l.row.id, target, None, None)?
            .slots
            .into_iter()
            .find(|s| s.slot == "crossPostCompany")
            .and_then(|s| s.assigned_id),
        "fundTransfer" => {
            let opps = store::transfer_candidates(conn, l.row.id, "fundTransfer").unwrap_or_default();
            match opps.as_slice() {
                [only] => Some(only.company.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    company.map(|c| cache.company_name(conn, &c)).transpose()
}

fn entry_review(conn: &Connection, cache: &mut Cache, id: i64) -> Result<BankEntryReview> {
    let l = load(conn, id)?;
    let (item, options) = item_for(conn, cache, &l)?;
    let partner_id = l
        .row
        .fund_transfer_partner
        .as_ref()
        .or(l.row.cross_post_partner.as_ref())
        .or(l.row.contra_partner.as_ref())
        .map(|p| p.id);
    let partner = match partner_id {
        Some(p) => store::get_entry(conn, p)?,
        None => None,
    };
    let feasible = if read_only(&l) {
        vec![l.facts.kind.clone()]
    } else {
        dc::feasible_types(&l.facts.kind, &dbd::feasibility(conn, &l.row)?)
            .into_iter()
            .map(String::from)
            .collect()
    };
    let split_lines = if l.facts.kind == "split" { db::split::split_lines(conn, id)? } else { Vec::new() };
    let mut fee_entry_ids: Vec<i64> = db::card_fees::fees_for(conn, id)?.into_iter().map(|f| f.entry.id).collect();
    fee_entry_ids.extend(db::card_refunds::refunds_for(conn, id)?.into_iter().map(|f| f.entry.id));
    let split_proposal = split_proposal(conn, cache, &l)?;
    Ok(BankEntryReview { entry: l.row, item, options, partner, feasible_types: feasible, split_lines, fee_entry_ids, split_proposal })
}

/// The split the phone's parts ask for ([`dc::direct_split`]), each line's
/// ledger decided as if the part were a payment of its own (its category, its
/// amount). Nothing is written; the split editor starts from it.
fn split_proposal(conn: &Connection, cache: &mut Cache, l: &Loaded) -> Result<Vec<SplitProposalLine>> {
    if read_only(l) {
        return Ok(Vec::new());
    }
    let linked: Vec<String> = dbd::links_for(conn, &l.facts.company, None)?.into_iter().map(|k| k.other_company).collect();
    let mut out = Vec::new();
    for part in dc::direct_split(&l.ctx, &l.facts.kind, &linked) {
        let company = dc::part_company(&l.ctx, part).map(String::from);
        let mut one = load(conn, l.row.id)?;
        one.ctx.amount = part.amount_paise;
        one.ctx.on_behalf_of = company.clone();
        one.ctx.expense.get_or_insert_with(Default::default).category = part.category.clone();
        let scope = Scope {
            kind: if company.is_some() { "crossPosting" } else { "normal" }.into(),
            target_company: company.clone(),
            opposite_company: None,
        };
        let mut line = SplitProposalLine {
            amount: part.amount_paise,
            category: part.category.clone(),
            company,
            ..Default::default()
        };
        for def in dc::slots_for(&one.facts, &scope.kind) {
            let target = match def.field {
                "counterLedger" => &mut line.ledger_guid,
                "crossPostPair" => &mut line.pair_guid,
                "crossPostHead" => &mut line.head_guid,
                _ => continue,
            };
            *target = decide(conn, cache, &one, &def, &scope)?.0.assigned.map(|a| a.id);
        }
        out.push(line);
    }
    Ok(out)
}

// --- Learning -------------------------------------------------------------------

/// The learner label of a slot value (narration values learn as templates).
fn label_of(l: &Loaded, field: &str, c: &Candidate) -> Candidate {
    if field != "narration" {
        return c.clone();
    }
    let text = if c.id == narration::STATEMENT_TEMPLATE { "" } else { c.id.strip_prefix("n:").unwrap_or(&c.id) };
    let t = narration::derive(text, &l.fields);
    Candidate { id: narration::template_id(&t), name: serde_json::to_string(&t).unwrap_or_default() }
}

/// The company a slot's label belongs to (ledgers: theirs; else none).
fn label_company(l: &Loaded, field: &str, scope: &Scope) -> Option<String> {
    match field {
        "counterLedger" | "cashLedger" | "transferPair" | "crossPostPair" => Some(l.facts.company.clone()),
        "crossPostHead" => scope.target_company.clone(),
        _ => None,
    }
}

/// Teach the learner one decision and mark the slot reviewed (storing what it
/// taught, for an exact un-review).
#[allow(clippy::too_many_arguments)]
fn learn_and_mark(
    conn: &Connection,
    l: &Loaded,
    def: &SlotDef,
    scope: &Scope,
    auto: Option<&Candidate>,
    chosen: &Candidate,
    via_chip: bool,
    reason: &str,
) -> Result<()> {
    let field = learned_field(def.field);
    let under = if def.master == Master::Type { Under::default() } else { scope.under() };
    let q = dc::query(field, &l.ctx, &under);
    let company = label_company(l, field, scope);
    let mut applied = Vec::new();
    if def.master != Master::Entry {
        let auto_l = auto.map(|a| label_of(l, field, a));
        let chosen_l = label_of(l, field, chosen);
        for (cand, outcome) in learn::rewards_for(auto_l.as_ref(), Some(&chosen_l), via_chip) {
            db::learn::record(conn, DOMAIN, field, company.as_deref(), &q.features, cand, outcome, Some(&format!("entry:{}", l.row.id)))?;
            applied.push(AppliedReward {
                label_id: cand.id.clone(),
                label_name: cand.name.clone(),
                company: company.clone(),
                weight: outcome.reward(),
            });
        }
    }
    let existing = db::learn::assignment(conn, DOMAIN, l.row.id, def.slot)?;
    db::learn::upsert_assignment(
        conn,
        DOMAIN,
        &SlotAssignment {
            entity_id: l.row.id,
            slot: def.slot.into(),
            field: def.field.into(),
            label_id: Some(chosen.id.clone()),
            label_name: Some(chosen.name.clone()),
            state: "reviewed".into(),
            confidence: existing.as_ref().map(|a| a.confidence).unwrap_or(1.0),
            suggestions: existing.map(|a| a.suggestions).unwrap_or_default(),
            reason: Some(reason.into()),
            updated_at: None,
        },
    )?;
    db::learn::set_slot_rewards(conn, DOMAIN, l.row.id, def.slot, &q.features, &applied)
}

/// Mark a slot reviewed without teaching (the other side of a fund transfer,
/// which shares the decision).
fn mark_reviewed_plain(conn: &Connection, id: i64, def: &SlotDef, reason: &str) -> Result<()> {
    let Some((cid, cname)) = def.current.clone() else { return Ok(()) };
    db::learn::upsert_assignment(
        conn,
        DOMAIN,
        &SlotAssignment {
            entity_id: id,
            slot: def.slot.into(),
            field: def.field.into(),
            label_id: Some(cid),
            label_name: Some(cname),
            state: "reviewed".into(),
            confidence: 1.0,
            suggestions: Vec::new(),
            reason: Some(reason.into()),
            updated_at: None,
        },
    )
}

/// The auto value a decision is judged against (what the classifier had put
/// there, or proposed).
fn auto_of(existing: &Option<SlotAssignment>) -> Option<Candidate> {
    existing
        .as_ref()
        .filter(|a| matches!(a.state.as_str(), "auto" | "conflict"))
        .and_then(|a| Some(Candidate { id: a.label_id.clone()?, name: a.label_name.clone()? }))
}

/// When the type needed no change, it is confirmed with the entry's last row.
fn confirm_implicit_type(conn: &mut Connection, id: i64) -> Result<()> {
    let l = load(conn, id)?;
    let defs = dc::slots(&l.facts);
    let verdicts = db::learn::assignments(conn, DOMAIN, Some(&[id]))?;
    let reviewed = |d: &SlotDef| {
        verdicts
            .iter()
            .find(|a| a.slot == d.slot)
            .is_some_and(|a| a.state == "reviewed" && d.current.as_ref().map(|c| &c.0) == a.label_id.as_ref())
    };
    let Some(tdef) = defs.iter().find(|d| d.master == Master::Type) else { return Ok(()) };
    let tv = verdicts.iter().find(|a| a.slot == "type");
    if tv.is_some_and(|a| a.state == "conflict") || reviewed(tdef) {
        return Ok(());
    }
    if l.facts.potential || !defs.iter().filter(|d| d.master != Master::Type).all(reviewed) {
        return Ok(());
    }
    if l.facts.kind == "split" {
        // A split is never taught as a type (it is entered, not proposed).
        return mark_reviewed_plain(conn, id, tdef, "confirmed with the entry");
    }
    let cur = tdef.current.clone().map(|(id, name)| Candidate { id, name }).expect("type value");
    learn_and_mark(conn, &l, tdef, &Scope::of(&l.facts), Some(&cur), &cur, false, "confirmed with the entry")
}

// --- Commands -------------------------------------------------------------------

/// Run the classifier over entries (all active, unpushed, never-classified
/// imported entries when `entry_ids` is omitted). With `rerun`, every
/// non-reviewed slot is re-decided.
#[tauri::command]
pub async fn classify_bank_entries(
    state: State<'_, AppState>,
    entry_ids: Option<Vec<i64>>,
    rerun: bool,
) -> Result<TradeClassifyResult> {
    // A user's Re-classify can be undone; classifying new entries can't.
    let label = (rerun && entry_ids.is_some()).then_some("Re-classify");
    with_db(&state, |conn| {
        let run = |conn: &mut Connection| -> Result<TradeClassifyResult> {
            let ids: Vec<i64> = match entry_ids {
                Some(ids) => ids,
                None => {
                    let done: std::collections::HashSet<i64> =
                        db::learn::classified_entities(conn, DOMAIN)?.into_iter().collect();
                    let mut stmt = conn.prepare(
                        "SELECT id FROM ledger_entries
                         WHERE deleted = 0 AND is_mirror = 0 AND tally_voucher_id IS NULL ORDER BY entry_date, id",
                    )?;
                    let all: Vec<i64> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    all.into_iter().filter(|id| rerun || !done.contains(id)).collect()
                }
            };
            db::bank_classify::classify_entries(conn, &ids, rerun)
        };
        match label {
            Some(l) => db::undo::record(conn, l, run),
            None => run(conn),
        }
    })
}

/// One page of the Classify Bank list: the Day Book query, then the review
/// status filter (`statuses` = any of; `exclude` = none of), paged.
#[tauri::command]
pub async fn bank_review_list(
    state: State<'_, AppState>,
    query: EntryQuery,
    statuses: Vec<String>,
    exclude: Vec<String>,
) -> Result<BankReviewPage> {
    with_db(&state, |conn| {
        let (offset, limit) = (query.offset.unwrap_or(0).max(0), query.limit.filter(|l| *l > 0));
        let (matching, mut items, counts) = review_matching(conn, &query, &statuses, &exclude)?;
        let total = matching.len() as i64;
        let page: Vec<LedgerEntryRow> = matching
            .into_iter()
            .skip(offset as usize)
            .take(limit.map(|l| l as usize).unwrap_or(usize::MAX))
            .collect();
        let page_items = page.iter().filter_map(|r| items.remove(&r.id)).collect();
        Ok(BankReviewPage {
            rows: page,
            items: page_items,
            total,
            offset,
            counts,
            learned_decisions: db::learn::example_count(conn, DOMAIN)?,
        })
    })
}

/// Every entry id the list's filter matches ("select all N matching").
#[tauri::command]
pub async fn bank_review_ids(
    state: State<'_, AppState>,
    query: EntryQuery,
    statuses: Vec<String>,
    exclude: Vec<String>,
) -> Result<Vec<i64>> {
    with_db(&state, |conn| Ok(review_matching(conn, &query, &statuses, &exclude)?.0.iter().map(|r| r.id).collect()))
}

type Matching = (Vec<LedgerEntryRow>, HashMap<i64, BankReviewItem>, Vec<StatusCount>);

/// The Day Book query (unpaged), then the review status filter (`statuses` =
/// any of; `exclude` = none of): the matching rows, their review items, and
/// the status counts before the status filter.
fn review_matching(conn: &Connection, query: &EntryQuery, statuses: &[String], exclude: &[String]) -> Result<Matching> {
    let mut all = query.clone();
    all.offset = None;
    all.limit = None;
    let rows: Vec<LedgerEntryRow> = store::query_entries(conn, &all)?.rows.into_iter().filter(dbd::is_entity).collect();
    let items = dbd::review_items(conn, &rows)?;
    let mut counts: HashMap<String, i64> = HashMap::new();
    for i in items.values() {
        *counts.entry(i.status.clone()).or_default() += 1;
    }
    let keep = |s: &str| (statuses.is_empty() || statuses.iter().any(|x| x == s)) && !exclude.iter().any(|x| x == s);
    let matching: Vec<LedgerEntryRow> =
        rows.into_iter().filter(|r| items.get(&r.id).is_some_and(|i| keep(&i.status))).collect();
    let mut counts: Vec<StatusCount> = counts.into_iter().map(|(status, count)| StatusCount { status, count }).collect();
    counts.sort_by(|a, b| a.status.cmp(&b.status));
    Ok((matching, items, counts))
}

/// Everything the entry panel needs (slots with names, options, partner).
#[tauri::command]
pub async fn bank_entry_review(state: State<'_, AppState>, entry_id: i64) -> Result<BankEntryReview> {
    with_db(&state, |conn| entry_review(conn, &mut Cache::default(), entry_id))
}

/// Apply review decisions to an entry and learn from them (accept = keep the
/// value; a chip or an edit sets it). A type *change* goes through
/// `convert_bank_entry`; here the type can only be kept.
#[tauri::command]
pub async fn record_bank_decisions(
    state: State<'_, AppState>,
    entry_id: i64,
    decisions: Vec<SlotDecision>,
) -> Result<BankEntryReview> {
    let label = decision_label(&decisions);
    with_undo(&state, &label, |conn| {
        let mut cache = Cache::default();
        let outcome = decision_outcome(conn, entry_id, &decisions);
        record_decisions(conn, &mut cache, entry_id, decisions)?;
        let review = entry_review(conn, &mut cache, entry_id)?;
        Ok((review, outcome))
    })
    .map(|(review, outcome)| {
        crate::telemetry::capture(crate::telemetry::entry_reviewed(entry_kind_label(&review.entry.entry_type), outcome));
        review
    })
}

/// How a review compares with what the classifier proposed, for usage
/// statistics (a fixed word): `accepted` = every value kept the classifier's
/// own proposal (also when picked as its chip), `suggestion` = at least one
/// value is another of its suggestion chips, `changed` = at least one value
/// was picked or typed by hand. A read failure counts as changed.
fn decision_outcome(conn: &Connection, entry_id: i64, decisions: &[SlotDecision]) -> &'static str {
    let mut outcome = "accepted";
    for d in decisions {
        let proposed: Option<Option<String>> = conn
            .query_row(
                "SELECT label_id FROM learn_assignments WHERE domain = 'daybook' AND entity_id = ?1 AND slot = ?2",
                rusqlite::params![entry_id, d.slot],
                |r| r.get(0),
            )
            .ok();
        if matches!(&proposed, Some(Some(p)) if Some(p) == d.label_id.as_ref()) {
            continue;
        }
        if d.via_chip {
            outcome = "suggestion";
        } else {
            return "changed";
        }
    }
    outcome
}

/// The same for a type change: the classifier's proposed type kept, another
/// chip, or picked by hand.
fn type_change_outcome(conn: &Connection, entry_id: i64, target: &str, via_chip: bool) -> &'static str {
    decision_outcome(
        conn,
        entry_id,
        &[SlotDecision { slot: "type".into(), label_id: Some(target.into()), label_name: None, via_chip }],
    )
}

/// The entry's type now, as a fixed-list value.
fn kind_now(conn: &Connection, id: i64) -> &'static str {
    load(conn, id).map(|l| entry_kind_label(&l.facts.kind)).unwrap_or("other")
}

/// An entry type as a fixed-list value for usage statistics.
fn entry_kind_label(t: &str) -> &'static str {
    match t {
        "normal" => "normal",
        "contra" => "contra",
        "cashContra" => "cashContra",
        "fundTransfer" => "fundTransfer",
        "crossPosting" => "crossPosting",
        "split" => "split",
        _ => "other",
    }
}

/// Apply and learn a set of decisions on one entry, then confirm an implicit
/// type and re-classify what they changed.
fn record_decisions(conn: &mut Connection, cache: &mut Cache, entry_id: i64, mut decisions: Vec<SlotDecision>) -> Result<()> {
    // The opposite first (it changes which slots exist), narration last.
    decisions.sort_by_key(|d| match d.slot.as_str() {
        "opposite" => 0,
        "type" => 1,
        "narration" => 3,
        _ => 2,
    });
    for d in &decisions {
        record_one(conn, cache, entry_id, d)?;
    }
    confirm_implicit_type(conn, entry_id)?;
    let mut out = TradeClassifyResult::default();
    classify_entry(conn, cache, entry_id, false, &mut out)?;
    follow_fees(conn, cache, entry_id)
}

/// A purchase's card fee lines follow how it is booked: re-decide their
/// unreviewed slots (a value they already hold that now differs becomes a
/// conflict, never an overwrite).
fn follow_fees(conn: &Connection, cache: &mut Cache, purchase: i64) -> Result<()> {
    let mut out = TradeClassifyResult::default();
    let mut lines = db::card_fees::fees_for(conn, purchase)?;
    lines.extend(db::card_refunds::refunds_for(conn, purchase)?);
    for f in lines {
        classify_entry(conn, cache, f.entry.id, true, &mut out)?;
    }
    Ok(())
}

// --- Bulk ---------------------------------------------------------------------

/// Mirrors the screen's `slotPending` (`components/SlotReview.tsx`).
fn slot_pending(s: &ReviewSlot) -> bool {
    match s.state.as_deref() {
        Some("routine" | "reviewed") => false,
        Some("auto" | "suggested" | "conflict") => true,
        _ => s.required && s.current_name.is_none(),
    }
}

/// What "Accept all" (Shift+Enter) takes on one entry: every visible row with
/// a value and no open disagreement (the type only when it needs no change).
fn acceptable(item: &BankReviewItem) -> Vec<SlotDecision> {
    item.slots
        .iter()
        .filter(|s| !s.hidden && slot_pending(s) && s.state.as_deref() != Some("conflict"))
        .filter(|s| s.field == "type" || s.current_id.is_some())
        .map(|s| SlotDecision { slot: s.slot.clone(), label_id: s.current_id.clone(), label_name: s.current_name.clone(), via_chip: false })
        .collect()
}

/// The decisions a bulk action makes on one entry, or why it doesn't apply.
fn bulk_decisions(conn: &Connection, cache: &mut Cache, id: i64, action: &BankBulkAction) -> std::result::Result<Vec<SlotDecision>, String> {
    let l = load(conn, id).map_err(|e| e.to_string())?;
    if read_only(&l) {
        return Err("pushed or deleted — read-only".into());
    }
    let defs = dc::slots(&l.facts);
    match action {
        BankBulkAction::AcceptAll => {
            let (item, _) = item_for(conn, cache, &l).map_err(|e| e.to_string())?;
            let d = acceptable(&item);
            if d.is_empty() {
                let conflicts = item.slots.iter().any(|s| s.state.as_deref() == Some("conflict"));
                return Err(if conflicts { "a disagreement needs a chip" } else { "nothing to accept" }.into());
            }
            Ok(d)
        }
        BankBulkAction::SetLedger { ledger_id } => {
            let def = defs
                .iter()
                .find(|d| matches!(d.field, "counterLedger" | "cashLedger"))
                .ok_or_else(|| format!("a {} has no counterpart ledger", dc::type_label(&l.facts.kind)))?;
            let (ext, cash) = cache.ledgers(conn, &l.facts.company).map_err(|e| e.to_string())?;
            let pool = if def.field == "cashLedger" { cash } else { ext };
            let c = pool.iter().find(|c| &c.id == ledger_id).ok_or_else(|| {
                if def.field == "cashLedger" { "not a cash ledger of the entry's company" } else { "not an external ledger of the entry's company" }
                    .to_string()
            })?;
            Ok(vec![SlotDecision { slot: def.slot.into(), label_id: Some(c.id.clone()), label_name: Some(c.name.clone()), via_chip: false }])
        }
        BankBulkAction::ConvertRegular
        | BankBulkAction::CrossPost { .. }
        | BankBulkAction::Delete { .. }
        | BankBulkAction::Restore
        | BankBulkAction::Unreview => unreachable!("applied by bulk_change"),
        BankBulkAction::SetNarration { segments, blank_missing } => {
            let def = defs.iter().find(|d| d.master == Master::Narration).ok_or("no narration row")?;
            let text = narration::render_checked(segments, &l.fields, *blank_missing).map_err(|m| missing_reason(&m))?;
            if text.is_empty() {
                return Err("the narration would be empty for this entry".into());
            }
            let c = narration_candidate(&text, &l.row);
            Ok(vec![SlotDecision { slot: def.slot.into(), label_id: Some(c.id), label_name: Some(text), via_chip: false }])
        }
    }
}

/// Why an entry was skipped: the merged fields that are empty for it.
fn missing_reason(fields: &[String]) -> String {
    let names: Vec<String> = fields.iter().map(|f| format!("@{f}")).collect();
    format!("{} {} empty", names.join(", "), if names.len() == 1 { "is" } else { "are" })
}

/// How many samples a narration preview carries.
const PREVIEW_SAMPLES: usize = 5;

/// What a bulk *Set narration* with `segments` would write on each entry —
/// how many get one, which merged fields are empty where, and a few
/// rendered samples — so the screen can say so before anything is applied.
#[tauri::command]
pub async fn bank_narration_preview(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
    segments: Vec<NarrationSegment>,
    blank_missing: bool,
) -> Result<BankNarrationPreview> {
    with_db(&state, |conn| narration_preview(conn, &entry_ids, &segments, blank_missing))
}

fn narration_preview(conn: &Connection, ids: &[i64], segments: &[NarrationSegment], blank_missing: bool) -> Result<BankNarrationPreview> {
    let mut out = BankNarrationPreview { total: ids.len(), ..Default::default() };
    for &id in ids {
        let l = load(conn, id)?;
        if read_only(&l) {
            out.read_only += 1;
            continue;
        }
        let (text, missing) = match narration::render_checked(segments, &l.fields, blank_missing) {
            Ok(t) => {
                // With blank_missing the empty fields are still worth naming.
                let gaps = match narration::render_checked(segments, &l.fields, false) {
                    Err(m) => m,
                    Ok(_) => Vec::new(),
                };
                (Some(t).filter(|t| !t.is_empty()), gaps)
            }
            Err(m) => (None, m),
        };
        if text.is_some() {
            out.ready += 1;
        }
        for f in &missing {
            match out.missing.iter_mut().find(|g| g.field.eq_ignore_ascii_case(f)) {
                Some(g) => g.count += 1,
                None => out.missing.push(NarrationFieldGap { field: f.clone(), count: 1 }),
            }
        }
        if out.samples.len() < PREVIEW_SAMPLES {
            out.samples.push(NarrationSample {
                entry_id: id,
                particulars: l.row.statement_narration.clone().unwrap_or_default(),
                text,
                missing,
            });
        }
    }
    Ok(out)
}

/// Apply one bulk action to many entries; an entry it doesn't fit is skipped
/// with the reason, never failing the rest. Each applied value is a decision
/// the learner learns from, exactly as on the entry panel.
#[tauri::command]
pub async fn bulk_bank_review(state: State<'_, AppState>, entry_ids: Vec<i64>, action: BankBulkAction) -> Result<BankBulkResult> {
    let label = format!("{} on {} entr{}", bulk_label(&action), entry_ids.len(), if entry_ids.len() == 1 { "y" } else { "ies" });
    let mut events = Vec::new();
    let out = with_undo(&state, &label, |conn| bulk_review_collect(conn, &entry_ids, &action, &mut events))?;
    events.into_iter().for_each(crate::telemetry::capture);
    Ok(out)
}

#[cfg(test)]
fn bulk_review(conn: &mut Connection, ids: &[i64], action: &BankBulkAction) -> Result<BankBulkResult> {
    bulk_review_collect(conn, ids, action, &mut Vec::new())
}

/// A bulk action, entry by entry; `events` gets one `bridge_entry_reviewed`
/// per entry it reviewed (sent once the whole action is saved).
fn bulk_review_collect(
    conn: &mut Connection,
    ids: &[i64],
    action: &BankBulkAction,
    events: &mut Vec<crate::telemetry::Event>,
) -> Result<BankBulkResult> {
    let mut cache = Cache::default();
    let mut out = BankBulkResult::default();
    for &id in ids {
        let result = match action {
            BankBulkAction::ConvertRegular
            | BankBulkAction::CrossPost { .. }
            | BankBulkAction::Delete { .. }
            | BankBulkAction::Restore
            | BankBulkAction::Unreview => bulk_change(conn, &mut cache, id, action),
            _ => bulk_decisions(conn, &mut cache, id, action).and_then(|d| {
                let n = d.len();
                let outcome = decision_outcome(conn, id, &d);
                record_decisions(conn, &mut cache, id, d).map(|_| (n, Some(outcome))).map_err(|e| e.to_string())
            }),
        };
        match result {
            Ok((n, outcome)) => {
                out.applied += 1;
                out.decisions += n;
                if let Some(outcome) = outcome {
                    events.push(crate::telemetry::entry_reviewed(kind_now(conn, id), outcome));
                }
            }
            Err(reason) => out.skipped.push(BankBulkSkip { entry_id: id, reason }),
        }
        // Later entries vote with what earlier ones taught.
        cache.history.clear();
    }
    Ok(out)
}

/// The bulk actions that change an entry's type or lifecycle (the Day Book's
/// bulk actions): a type change goes through `convert` — so it is reviewed
/// and taught like the entry panel's — and delete / restore through the
/// store. Returns the decisions recorded.
fn bulk_change(
    conn: &mut Connection,
    cache: &mut Cache,
    id: i64,
    action: &BankBulkAction,
) -> std::result::Result<(usize, Option<&'static str>), String> {
    let s = |e: Error| e.to_string();
    match action {
        BankBulkAction::Delete { reason } => {
            if reason.trim().is_empty() {
                return Err("a reason is required to delete".into());
            }
            let l = load(conn, id).map_err(s)?;
            if l.facts.deleted {
                return Err("already deleted".into());
            }
            store::soft_delete(conn, id, reason.trim()).map_err(s)?;
            Ok((0, None))
        }
        BankBulkAction::Restore => {
            let l = load(conn, id).map_err(s)?;
            if !l.facts.deleted {
                return Err("not deleted".into());
            }
            store::restore_entry(conn, id).map_err(s)?;
            let mut out = TradeClassifyResult::default();
            classify_entry(conn, cache, id, false, &mut out).map_err(s)?;
            Ok((0, None))
        }
        BankBulkAction::Unreview => {
            let l = load(conn, id).map_err(s)?;
            if read_only(&l) {
                return Err("pushed or deleted — read-only".into());
            }
            match unreview_entry(conn, cache, id, &[]).map_err(s)? {
                0 => Err("nothing reviewed".into()),
                n => Ok((n, None)),
            }
        }
        BankBulkAction::ConvertRegular => {
            let l = load(conn, id).map_err(s)?;
            if l.facts.kind == "normal" && !l.facts.potential {
                return Err("already a normal entry".into());
            }
            let outcome = type_change_outcome(conn, id, "normal", false);
            convert(conn, cache, id, "normal", &[], false).map_err(s)?;
            Ok((1, Some(outcome)))
        }
        BankBulkAction::CrossPost { company, pair, head } => {
            let l = load(conn, id).map_err(s)?;
            if l.facts.kind != "normal" || l.facts.potential {
                return Err("only a normal entry can be cross-posted (convert it to regular first)".into());
            }
            if dbd::links_for(conn, &l.facts.company, Some(company)).map_err(s)?.iter().all(|x| &x.own_guid != pair) {
                return Err("the linked pair is not one of this entry's company".into());
            }
            let d = |slot: &str, v: &str| SlotDecision { slot: slot.into(), label_id: Some(v.into()), label_name: None, via_chip: false };
            let decisions = [d("crossPostCompany", company), d("crossPostPair", pair), d("crossPostHead", head)];
            let outcome = type_change_outcome(conn, id, "crossPosting", false);
            convert(conn, cache, id, "crossPosting", &decisions, false).map_err(s)?;
            Ok((4, Some(outcome)))
        }
        _ => unreachable!("decision actions go through bulk_decisions"),
    }
}

// --- Similar past decisions ---------------------------------------------------

/// The remembered decisions nearest to an entry, per slot — the kNN
/// neighbours behind its suggestions, so the user sees why.
#[tauri::command]
pub async fn bank_similar_decisions(state: State<'_, AppState>, entry_id: i64) -> Result<Vec<SlotNeighbours>> {
    with_db(&state, |conn| similar_decisions(conn, &mut Cache::default(), entry_id))
}

fn similar_decisions(conn: &Connection, cache: &mut Cache, id: i64) -> Result<Vec<SlotNeighbours>> {
    let l = load(conn, id)?;
    let scope = Scope::of(&l.facts);
    let mut sources: HashMap<i64, Option<LedgerEntryRow>> = HashMap::new();
    let mut out = Vec::new();
    for def in dc::slots(&l.facts) {
        if def.master == Master::Entry {
            continue;
        }
        let field = learned_field(def.field);
        let (cfg, under) =
            if def.master == Master::Type { (dc::type_config(), Under::default()) } else { (Config::default(), scope.under()) };
        let q = dc::query(field, &l.ctx, &under);
        let stored = db::learn::stored_examples(conn, DOMAIN, field)?;
        let examples: Vec<Example> = stored.iter().map(|s| s.example.clone()).collect();
        // What this entry's slot could take (narration: template ids).
        let opts: Vec<Candidate> = if def.master == Master::Narration {
            narration_templates(conn, cache, &l)?.into_iter().map(|(id, _)| Candidate { id, name: String::new() }).collect()
        } else {
            options(conn, cache, &l, &def, &scope)?
        };
        let mut neighbours = Vec::new();
        for (similarity, i) in learn::nearest(&q.features, &examples, &cfg) {
            let s = &stored[i];
            let e = &s.example;
            let votes = opts.iter().any(|c| {
                c.id == e.label_id
                    || (def.master != Master::Narration && learn::clean::compact(&c.name) == learn::clean::compact(&e.label_name))
            });
            let label_name = match def.master {
                Master::Narration => serde_json::from_str::<Vec<NarrationSegment>>(&e.label_name)
                    .map(|t| narration::template_text(&t))
                    .unwrap_or_else(|_| e.label_name.clone()),
                Master::Type => dc::type_label(&e.label_id).to_string(),
                Master::Company => cache.company_name(conn, &e.label_id)?,
                _ if !s.company.is_empty() && s.company != l.facts.company && def.master == Master::Ledger => {
                    format!("{} (in {})", e.label_name, cache.company_name(conn, &s.company)?)
                }
                _ => e.label_name.clone(),
            };
            let source_id = s.source_ref.as_deref().and_then(|r| r.strip_prefix("entry:")).and_then(|r| r.parse::<i64>().ok());
            let source = match source_id {
                Some(sid) => {
                    let row = match sources.entry(sid) {
                        std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                        std::collections::hash_map::Entry::Vacant(v) => v.insert(store::get_entry(conn, sid)?),
                    };
                    row.as_ref().map(|r| SimilarSource {
                        entry_id: r.id,
                        company: r.company.clone(),
                        entry_date: r.entry_date,
                        amount: r.amount,
                        direction: if r.debit_locked && !r.credit_locked { "cr" } else { "dr" }.into(),
                        particulars: r.statement_narration.clone(),
                        this_entry: r.id == id,
                    })
                }
                None => None,
            };
            neighbours.push(SimilarDecision {
                label_id: e.label_id.clone(),
                label_name,
                similarity,
                weight: e.weight,
                votes,
                origin: if s.origin.starts_with("seed:") { "seed" } else { "user" }.into(),
                uses: s.uses,
                updated_at: s.updated_at.clone(),
                source,
            });
        }
        out.push(SlotNeighbours { slot: def.slot.into(), field: def.field.into(), label: def.label.clone(), neighbours });
    }
    Ok(out)
}

fn record_one(conn: &mut Connection, cache: &mut Cache, id: i64, d: &SlotDecision) -> Result<()> {
    let l = load(conn, id)?;
    if read_only(&l) {
        return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
    }
    let def = dc::slots(&l.facts)
        .into_iter()
        .find(|s| s.slot == d.slot)
        .ok_or_else(|| Error::InvalidInput(format!("no slot {:?} on this entry", d.slot)))?;
    let scope = Scope::of(&l.facts);
    let existing = db::learn::assignment(conn, DOMAIN, id, def.slot)?;
    let opts = options(conn, cache, &l, &def, &scope)?;
    let chosen = d.label_id.as_deref().filter(|s| !s.is_empty()).map(|cid| {
        let name = opts
            .iter()
            .find(|c| c.id == cid)
            .map(|c| c.name.clone())
            .or_else(|| d.label_name.clone().filter(|n| !n.trim().is_empty()))
            .unwrap_or_else(|| cid.to_string());
        Candidate { id: cid.to_string(), name }
    });
    let reason = if d.via_chip { "chosen from suggestions" } else { "decided by you" };

    match def.master {
        Master::Type => {
            let chosen = chosen.ok_or_else(|| Error::InvalidInput("choose a type".into()))?;
            if chosen.id != l.facts.kind {
                return Err(Error::InvalidInput("a type change is applied with Convert (change type)".into()));
            }
            if l.facts.kind == "split" {
                return mark_reviewed_plain(conn, id, &def, "kept");
            }
            learn_and_mark(conn, &l, &def, &scope, auto_of(&existing).as_ref(), &chosen, d.via_chip, "kept")
        }
        Master::Split => {
            if chosen.as_ref().map(|c| &c.id) != def.current.as_ref().map(|c| &c.0) {
                return Err(Error::InvalidInput("change the split lines with Split… (edit split)".into()));
            }
            mark_reviewed_plain(conn, id, &def, "accepted")
        }
        Master::Entry => {
            let chosen = chosen.ok_or_else(|| Error::InvalidInput("choose the opposite entry".into()))?;
            match l.facts.kind.as_str() {
                "cashContra" => store::confirm_cash_contra(conn, id)?,
                kind => {
                    let partner: i64 =
                        chosen.id.parse().map_err(|_| Error::InvalidInput("not an entry id".into()))?;
                    // The opposite may itself be waiting: release its tag first.
                    store::release_waiting(conn, partner)?;
                    if kind == "contra" {
                        store::merge_contra(conn, id, partner, "Linked on Classify Bank")?;
                        db::learn::clear_assignments(conn, DOMAIN, partner)?;
                    } else {
                        store::link_fund_transfer(conn, id, partner)?;
                        // The pair is a learned slot now; the partner's opposite is settled too.
                        db::learn::clear_assignment(conn, DOMAIN, partner, "opposite")?;
                        let mut out = TradeClassifyResult::default();
                        classify_entry(conn, cache, partner, false, &mut out)?;
                    }
                }
            }
            db::learn::clear_assignment(conn, DOMAIN, id, "opposite")
        }
        _ => {
            let Some(chosen) = chosen else {
                // A cleared slot isn't a decision to keep it empty: drop the
                // verdict so the classifier proposes again.
                if matches!(def.field, "counterLedger" | "cashLedger") {
                    apply(conn, &l, &def, None)?;
                }
                return db::learn::clear_assignment(conn, DOMAIN, id, def.slot);
            };
            let changed = def.current.as_ref().map(|c| &c.0) != Some(&chosen.id);
            if changed {
                apply(conn, &l, &def, Some(&chosen))?;
            }
            let l2 = load(conn, id)?;
            learn_and_mark(conn, &l2, &def, &scope, auto_of(&existing).as_ref(), &chosen, d.via_chip, reason)?;
            // A fund transfer's partner shares the pair and the narration.
            if let Some(p) = l2.row.fund_transfer_partner.as_ref().filter(|_| l2.facts.kind == "fundTransfer") {
                if matches!(def.field, "transferPair" | "narration") {
                    let pl = load(conn, p.id)?;
                    if !read_only(&pl) {
                        if let Some(pd) = dc::slots(&pl.facts).into_iter().find(|s| s.slot == def.slot) {
                            mark_reviewed_plain(conn, p.id, &pd, "decided on the other side of the transfer")?;
                            confirm_implicit_type(conn, p.id)?;
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

/// The slots a type change to `target_type` would need, pre-decided (nothing
/// is written). `target_company` / `opposite_id` narrow the dependent slots
/// once the user has picked them.
#[tauri::command]
pub async fn bank_type_options(
    state: State<'_, AppState>,
    entry_id: i64,
    target_type: String,
    target_company: Option<String>,
    opposite_id: Option<i64>,
) -> Result<BankTypeOptions> {
    with_db(&state, |conn| type_options(conn, &mut Cache::default(), entry_id, &target_type, target_company, opposite_id))
}

fn type_options(
    conn: &Connection,
    cache: &mut Cache,
    entry_id: i64,
    target: &str,
    target_company: Option<String>,
    opposite_id: Option<i64>,
) -> Result<BankTypeOptions> {
    let l = load(conn, entry_id)?;
    if !dc::TYPES.iter().any(|(t, _)| *t == target) {
        return Err(Error::InvalidInput(format!("unknown type {target:?}")));
    }
    let mut scope = Scope { kind: target.into(), target_company, opposite_company: None };
    if let Some(o) = opposite_id {
        scope.opposite_company = store::entry_ref(conn, o)?.map(|r| r.company);
    }
    let mut slots = Vec::new();
    let mut all_opts = Vec::new();
    for def in dc::slots_for(&l.facts, target).into_iter().filter(|d| !matches!(d.master, Master::Type | Master::Narration)) {
        let (v, opts) = decide(conn, cache, &l, &def, &scope)?;
        // Later slots depend on earlier choices.
        let pick = match def.master {
            Master::Entry => opposite_id
                .map(|o| o.to_string())
                .or_else(|| (opts.len() == 1).then(|| opts[0].id.clone())),
            Master::Company => scope.target_company.clone().or_else(|| v.assigned.as_ref().map(|a| a.id.clone())),
            _ => None,
        };
        if def.master == Master::Entry && scope.opposite_company.is_none() {
            if let Some(p) = pick.as_deref().and_then(|p| p.parse::<i64>().ok()) {
                scope.opposite_company = store::entry_ref(conn, p)?.map(|r| r.company);
            }
        }
        if def.master == Master::Company && scope.target_company.is_none() {
            scope.target_company = pick.clone();
        }
        let assigned = match def.master {
            Master::Entry | Master::Company => pick.and_then(|p| opts.iter().find(|o| o.id == p).cloned()),
            _ => v.assigned.clone(),
        };
        slots.push(ReviewSlot {
            slot: def.slot.into(),
            field: def.field.into(),
            master: def.master.as_str().into(),
            label: def.label.clone(),
            required: def.required,
            current_id: None,
            current_name: None,
            state: Some(if assigned.is_some() { "auto" } else { "suggested" }.into()),
            assigned_id: assigned.as_ref().map(|a| a.id.clone()),
            assigned_name: assigned.map(|a| a.name),
            confidence: v.confidence,
            suggestions: v.suggestions,
            reason: Some(v.reason),
            roles: Vec::new(),
            hidden: false,
        });
        all_opts.push(SlotOptions { slot: def.slot.into(), options: opts });
    }
    Ok(BankTypeOptions { entry_id, target_type: target.into(), slots, options: all_opts })
}

/// Change an entry's type (accepting a proposed change, or the user's own
/// "Change type…") with the values the new type needs, through the Day Book's
/// conversions; the type and those values are reviewed by this action and
/// taught to the learner.
#[tauri::command]
pub async fn convert_bank_entry(
    state: State<'_, AppState>,
    entry_id: i64,
    target_type: String,
    decisions: Vec<SlotDecision>,
    via_chip: bool,
) -> Result<BankEntryReview> {
    let label = format!("Change to {}", dc::type_label(&target_type));
    with_undo(&state, &label, |conn| {
        let mut cache = Cache::default();
        let outcome = type_change_outcome(conn, entry_id, &target_type, via_chip);
        convert(conn, &mut cache, entry_id, &target_type, &decisions, via_chip)?;
        Ok((entry_review(conn, &mut cache, entry_id)?, outcome))
    })
    .map(|(review, outcome)| {
        crate::telemetry::capture(crate::telemetry::entry_reviewed(entry_kind_label(&review.entry.entry_type), outcome));
        review
    })
}

fn convert(
    conn: &mut Connection,
    cache: &mut Cache,
    id: i64,
    target: &str,
    decisions: &[SlotDecision],
    via_chip: bool,
) -> Result<()> {
    let l = load(conn, id)?;
    if read_only(&l) {
        return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
    }
    if target == l.facts.kind {
        return Err(Error::InvalidInput("the entry already has this type".into()));
    }
    if target == "split" {
        return Err(Error::InvalidInput("split an entry with Split across ledgers…".into()));
    }
    let pick = |slot: &str| decisions.iter().find(|d| d.slot == slot).and_then(|d| d.label_id.clone()).filter(|s| !s.is_empty());
    let target_company = pick("crossPostCompany");
    let opposite: Option<i64> = pick("opposite").and_then(|o| o.parse().ok());
    let opts = type_options(conn, cache, id, target, target_company.clone(), opposite)?;
    let value = |slot: &str| -> Option<Candidate> {
        let cid = pick(slot)?;
        let name = opts
            .options
            .iter()
            .find(|o| o.slot == slot)
            .and_then(|o| o.options.iter().find(|c| c.id == cid))
            .map(|c| c.name.clone())
            .unwrap_or_else(|| cid.clone());
        Some(Candidate { id: cid, name })
    };
    for s in &opts.slots {
        if s.required && s.field != "counterLedger" && s.field != "cashLedger" && pick(&s.slot).is_none() {
            return Err(Error::InvalidInput(format!("choose: {}", s.label)));
        }
    }
    let links = dbd::links_for(conn, &l.facts.company, None)?;
    let link_id = |own: &str| -> Result<i64> {
        links
            .iter()
            .find(|x| x.own_guid == own)
            .map(|x| x.link_id)
            .ok_or_else(|| Error::InvalidInput("that ledger is not on an intercompany link".into()))
    };

    // Old links (and partners' verdicts) go first.
    let old_partner = l.row.fund_transfer_partner.as_ref().or(l.row.contra_partner.as_ref()).map(|p| p.id);
    if l.facts.kind != "normal" || l.facts.potential {
        store::clear_transfer_tag(conn, id)?;
    }
    match target {
        "normal" => {
            if let Some(v) = value("counterLedger") {
                store::set_counterpart(conn, id, &v.id, &v.name)?;
            }
        }
        "contra" => store::convert_to_contra(conn, id, opposite.expect("checked"), "Converted on Classify Bank")?,
        "cashContra" => {
            store::convert_to_cash_contra(conn, id)?;
            if let Some(v) = value("cashLedger") {
                store::set_counterpart(conn, id, &v.id, &v.name)?;
            }
        }
        "fundTransfer" => {
            let pair = value("transferPair").expect("checked");
            store::convert_to_transfer(conn, id, opposite.expect("checked"), link_id(&pair.id)?)?
        }
        "crossPosting" => {
            let pair = value("crossPostPair").expect("checked");
            let head = value("crossPostHead").expect("checked");
            store::convert_to_cross_posting(conn, id, link_id(&pair.id)?, &head.id, &head.name)?
        }
        _ => unreachable!("validated by type_options"),
    }

    // Learn + review: the type, then each value the conversion was given.
    let type_verdict = db::learn::assignment(conn, DOMAIN, id, "type")?;
    let proposed = auto_of(&type_verdict)
        .unwrap_or_else(|| Candidate { id: l.facts.kind.clone(), name: dc::type_label(&l.facts.kind).into() });
    let keep_narration = db::learn::assignment(conn, DOMAIN, id, "narration")?;
    db::learn::clear_assignments(conn, DOMAIN, id)?;
    if let Some(n) = keep_narration.filter(|n| n.state == "reviewed") {
        db::learn::upsert_assignment(conn, DOMAIN, &n)?;
    }
    for p in [old_partner, opposite].into_iter().flatten() {
        db::learn::clear_assignments(conn, DOMAIN, p)?;
    }
    let nl = load(conn, id)?;
    let scope = Scope { kind: target.into(), target_company, opposite_company: None };
    let chosen_type = Candidate { id: target.into(), name: dc::type_label(target).into() };
    let tdef = dc::slots(&nl.facts).into_iter().find(|d| d.master == Master::Type).expect("type slot");
    learn_and_mark(conn, &nl, &tdef, &scope, Some(&proposed), &chosen_type, via_chip, "type changed by you")?;
    for def in dc::slots(&nl.facts).into_iter().filter(|d| !matches!(d.master, Master::Type | Master::Narration | Master::Entry)) {
        let Some(chosen) = def.current.clone().map(|(id, name)| Candidate { id, name }) else { continue };
        let auto = opts
            .slots
            .iter()
            .find(|s| s.slot == def.slot)
            .and_then(|s| Some(Candidate { id: s.assigned_id.clone()?, name: s.assigned_name.clone()? }));
        let chip = decisions.iter().find(|d| d.slot == def.slot).is_some_and(|d| d.via_chip);
        learn_and_mark(conn, &nl, &def, &scope, auto.as_ref(), &chosen, chip, "set with the type change")?;
    }
    // The other side of a new fund transfer: its pair is settled by this one.
    if target == "fundTransfer" {
        if let Some(p) = opposite {
            let mut out = TradeClassifyResult::default();
            classify_entry(conn, cache, p, false, &mut out)?;
            let pl = load(conn, p)?;
            if let Some(pd) = dc::slots(&pl.facts).into_iter().find(|s| s.slot == "transferPair") {
                mark_reviewed_plain(conn, p, &pd, "decided on the other side of the transfer")?;
            }
        }
    }
    let mut out = TradeClassifyResult::default();
    classify_entry(conn, cache, id, false, &mut out)?;
    confirm_implicit_type(conn, id)?;
    follow_fees(conn, cache, id)
}

/// Link two existing entries the importer did not pair (a messy narration) as
/// one transfer: a **contra** when both are in one company, a **fund
/// transfer** across companies. They must be perfect opposites — same date,
/// same amount, one withdrawal and one deposit, two different accounts —
/// and either may be a normal entry or one left waiting. A fund transfer
/// takes its linked pair from `pair_guid` (our half of the intercompany link),
/// or the only link between the two companies. Goes through the same
/// conversion as a type change, so it is reviewed and taught like one.
#[tauri::command]
pub async fn link_bank_entries(
    state: State<'_, AppState>,
    entry_id: i64,
    other_id: i64,
    pair_guid: Option<String>,
) -> Result<BankEntryReview> {
    with_undo(&state, "Link as transfer", |conn| {
        let mut cache = Cache::default();
        link_entries(conn, &mut cache, entry_id, other_id, pair_guid.as_deref())?;
        entry_review(conn, &mut cache, entry_id)
    })
    .inspect(|review| {
        // Linking two entries by hand is the user's own pairing.
        crate::telemetry::capture(crate::telemetry::entry_reviewed(entry_kind_label(&review.entry.entry_type), "changed"));
    })
}

pub(crate) fn link_entries(
    conn: &mut Connection,
    cache: &mut Cache,
    a: i64,
    b: i64,
    pair_guid: Option<&str>,
) -> Result<()> {
    for id in [a, b] {
        if read_only(&load(conn, id)?) {
            return Err(Error::InvalidInput("a pushed or deleted entry can't be linked".into()));
        }
    }
    let same_company = store::check_manual_link(conn, a, b)?;
    // Convert from the withdrawal side: a contra keeps its date (the day the
    // money left), even when the deposit showed up a day or two later.
    let (a, b) = if load(conn, a)?.row.debit_locked { (b, a) } else { (a, b) };
    let target = if same_company { "contra" } else { "fundTransfer" };
    let mut decisions =
        vec![SlotDecision { slot: "opposite".into(), label_id: Some(b.to_string()), label_name: None, via_chip: false }];
    if !same_company {
        let la = load(conn, a)?;
        let lb = load(conn, b)?;
        let links = dbd::links_for(conn, &la.facts.company, Some(&lb.facts.company))?;
        let own = match pair_guid {
            Some(g) => links
                .iter()
                .find(|l| l.own_guid == g)
                .ok_or_else(|| Error::InvalidInput("that ledger is not on a link between these two companies".into()))?,
            None => match links.as_slice() {
                [only] => only,
                [] => {
                    return Err(Error::InvalidInput(
                        "these companies have no intercompany link — add one in Settings › Intercompany accounts".into(),
                    ))
                }
                _ => return Err(Error::InvalidInput("several linked pairs join these companies — choose one".into())),
            },
        };
        decisions.push(SlotDecision {
            slot: "transferPair".into(),
            label_id: Some(own.own_guid.clone()),
            label_name: Some(own.own_name.clone()),
            via_chip: false,
        });
    }
    // A waiting side is released to a plain entry first (its signature
    // dropped); the conversion then pairs the two.
    store::release_waiting(conn, a)?;
    convert(conn, cache, a, target, &decisions, false)
}

/// Split an entry across several counterpart ledgers (replacing any earlier
/// split; a line may be cross-posted). Saving the split is the review: the
/// type and the lines are marked reviewed (nothing is taught — a split is the
/// user's own entry), the narration keeps its own review.
#[tauri::command]
pub async fn set_bank_entry_split(state: State<'_, AppState>, entry_id: i64, lines: Vec<SplitLineInput>) -> Result<BankEntryReview> {
    with_undo(&state, "Split across ledgers", |conn| {
        let mut cache = Cache::default();
        save_split(conn, &mut cache, entry_id, &lines)?;
        entry_review(conn, &mut cache, entry_id)
    })
    .inspect(|_| {
        // Even a split the phone proposed is completed in the editor.
        crate::telemetry::capture(crate::telemetry::entry_reviewed("split", "changed"));
    })
}

fn save_split(conn: &mut Connection, cache: &mut Cache, id: i64, lines: &[SplitLineInput]) -> Result<()> {
    let l = load(conn, id)?;
    if read_only(&l) {
        return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
    }
    db::split::set_split(conn, id, lines)?;
    let keep_narration = db::learn::assignment(conn, DOMAIN, id, "narration")?;
    db::learn::clear_assignments(conn, DOMAIN, id)?;
    if let Some(n) = keep_narration.filter(|n| n.state == "reviewed") {
        db::learn::upsert_assignment(conn, DOMAIN, &n)?;
    }
    let nl = load(conn, id)?;
    for def in dc::slots(&nl.facts).into_iter().filter(|d| matches!(d.master, Master::Type | Master::Split)) {
        mark_reviewed_plain(conn, id, &def, "split by you")?;
    }
    let mut out = TradeClassifyResult::default();
    classify_entry(conn, cache, id, false, &mut out)
}

/// Undo a split: the entry is a normal one again, to classify.
#[tauri::command]
pub async fn clear_bank_entry_split(state: State<'_, AppState>, entry_id: i64) -> Result<BankEntryReview> {
    with_undo(&state, "Remove split", |conn| {
        let mut cache = Cache::default();
        let l = load(conn, entry_id)?;
        if read_only(&l) {
            return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
        }
        db::split::clear_split(conn, entry_id)?;
        let keep_narration = db::learn::assignment(conn, DOMAIN, entry_id, "narration")?;
        db::learn::clear_assignments(conn, DOMAIN, entry_id)?;
        if let Some(n) = keep_narration.filter(|n| n.state == "reviewed") {
            db::learn::upsert_assignment(conn, DOMAIN, &n)?;
        }
        let mut out = TradeClassifyResult::default();
        classify_entry(conn, &mut cache, entry_id, false, &mut out)?;
        entry_review(conn, &mut cache, entry_id)
    })
}

/// Remove the "reviewed" mark from slots (all when `slots` is empty): their
/// rewards are reversed, the verdicts dropped, and the slots re-classified.
#[tauri::command]
pub async fn unreview_bank_slots(
    state: State<'_, AppState>,
    entry_id: i64,
    slots: Vec<String>,
) -> Result<BankEntryReview> {
    with_undo(&state, "Un-review", |conn| {
        let l = load(conn, entry_id)?;
        if read_only(&l) {
            return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
        }
        let mut cache = Cache::default();
        unreview_entry(conn, &mut cache, entry_id, &slots)?;
        entry_review(conn, &mut cache, entry_id)
    })
}

/// Un-review `slots` of one entry (every reviewed slot when empty): the
/// rewards each applied are reversed exactly (`db::learn::record_delta`), the
/// verdicts dropped and the entry re-classified. Returns the slots un-reviewed.
fn unreview_entry(conn: &Connection, cache: &mut Cache, entry_id: i64, slots: &[String]) -> Result<usize> {
    let reviewed: Vec<SlotAssignment> = db::learn::assignments(conn, DOMAIN, Some(&[entry_id]))?
        .into_iter()
        .filter(|a| a.state == "reviewed" && (slots.is_empty() || slots.contains(&a.slot)))
        .collect();
    let n = reviewed.len();
    for a in reviewed {
        if let Some((ctx, rewards)) = db::learn::slot_rewards(conn, DOMAIN, entry_id, &a.slot)? {
            for r in rewards {
                db::learn::record_delta(
                    conn,
                    DOMAIN,
                    &a.field,
                    r.company.as_deref(),
                    &ctx,
                    &Candidate { id: r.label_id, name: r.label_name },
                    -r.weight,
                    "undone",
                    Some(&format!("entry:{entry_id}")),
                )?;
            }
        }
        db::learn::clear_assignment(conn, DOMAIN, entry_id, &a.slot)?;
    }
    let mut out = TradeClassifyResult::default();
    classify_entry(conn, cache, entry_id, false, &mut out)?;
    Ok(n)
}

/// Ctrl+Z: revert the latest Daybook action (see `db::undo`).
#[tauri::command]
pub async fn undo_bank_action(state: State<'_, AppState>) -> Result<Option<db::undo::UndoResult>> {
    let r = with_db(&state, db::undo::undo_last)?;
    if r.is_some() {
        crate::telemetry::capture(crate::telemetry::action_undone());
    }
    Ok(r)
}

/// What Ctrl+Z would undo now, if anything.
#[tauri::command]
pub async fn bank_undo_label(state: State<'_, AppState>) -> Result<Option<String>> {
    with_db(&state, |conn| db::undo::peek(conn))
}

/// A short name for a set of review decisions (the undo label).
fn decision_label(decisions: &[SlotDecision]) -> String {
    let field = |d: &SlotDecision| d.slot.split(':').next().unwrap_or("").to_string();
    match decisions {
        [d] if field(d) == "narration" => "Narration".into(),
        [d] if matches!(field(d).as_str(), "counterLedger" | "cashLedger") => "Ledger".into(),
        [d] if field(d) == "opposite" => "Link the opposite entry".into(),
        _ => "Review".into(),
    }
}

fn bulk_label(a: &BankBulkAction) -> &'static str {
    match a {
        BankBulkAction::AcceptAll => "Accept all",
        BankBulkAction::SetLedger { .. } => "Set ledger",
        BankBulkAction::SetNarration { .. } => "Set narration",
        BankBulkAction::CrossPost { .. } => "Cross-post",
        BankBulkAction::ConvertRegular => "Convert to regular",
        BankBulkAction::Delete { .. } => "Delete",
        BankBulkAction::Restore => "Restore",
        BankBulkAction::Unreview => "Un-review",
    }
}

// --- Seed (starting knowledge) ------------------------------------------------

/// Import a seed file of historical decisions (`docs/daybook-seed.md`): every
/// record is checked against the app's own masters cache (unknown GUIDs are
/// skipped, never guessed) and taught at the seed reward, kept apart from the
/// user's own decisions. Re-importing the same file replaces it.
#[tauri::command]
pub async fn import_daybook_seed(state: State<'_, AppState>, path: String) -> Result<SeedImportReport> {
    let bytes = std::fs::read(&path)?;
    with_db(&state, |conn| import_seed(conn, &bytes))
}

fn import_seed(conn: &mut Connection, bytes: &[u8]) -> Result<SeedImportReport> {
    use sha2::{Digest, Sha256};
    let text = String::from_utf8_lossy(bytes);
    let file = seed::parse(&text).map_err(Error::InvalidInput)?;
    let hash = Sha256::digest(bytes);
    let origin = format!("seed:{}", hash.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
    let ledgers = dbd::known_ledgers(conn)?;
    let (companies, _) = db::cache::read_companies(conn)?;
    let companies: std::collections::BTreeMap<String, String> = companies.into_iter().map(|c| (c.guid, c.name)).collect();
    let known = seed::Known { ledgers: &ledgers, companies: &companies };
    let tx = conn.transaction()?;
    db::learn::remove_seed(&tx, DOMAIN, Some(&origin))?;
    let mut report = SeedImportReport { origin: origin.clone(), records: file.records.len(), ..Default::default() };
    for r in &file.records {
        match seed::examples(r, &known) {
            Ok(examples) => {
                for e in &examples {
                    db::learn::record_seed(&tx, DOMAIN, e.field, e.company.as_deref(), &e.features, &e.label, seed::SEED_REWARD, &origin)?;
                }
                report.imported += 1;
                report.examples += examples.len();
            }
            Err(why) => {
                report.skipped += 1;
                if report.reasons.len() < 50 {
                    report.reasons.push(format!("{}: {why}", r.reference_id));
                }
            }
        }
    }
    tx.commit()?;
    Ok(report)
}

/// The imported seeds.
#[tauri::command]
pub async fn daybook_seeds(state: State<'_, AppState>) -> Result<Vec<SeedInfo>> {
    with_db(&state, |conn| {
        Ok(db::learn::seeds(conn, DOMAIN)?
            .into_iter()
            .map(|(origin, examples, uses, updated_at)| SeedInfo { origin, examples, uses, updated_at })
            .collect())
    })
}

/// Remove a seed (every seed when `origin` is omitted); what the user taught
/// is untouched. Returns the examples removed.
#[tauri::command]
pub async fn remove_daybook_seed(state: State<'_, AppState>, origin: Option<String>) -> Result<usize> {
    with_db(&state, |conn| db::learn::remove_seed(conn, DOMAIN, origin.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::store::tests::{bank_args, id_of, row};
    use crate::models::{LinkGroupKind, TallyLedger};
    use rusqlite::params;

    fn led(guid: &str, name: &str, bank: bool, group: Option<LinkGroupKind>) -> TallyLedger {
        TallyLedger {
            guid: guid.into(),
            name: name.into(),
            // Roles are re-derived from the group (no group roles configured
            // → the built-in name guesses).
            parent: Some(match (bank, &group) {
                (true, _) => "Bank Accounts",
                (_, Some(_)) => "Family Loans",
                _ => "Indirect Expenses",
            }.into()),
            is_bank: bank,
            link_group: group,
            ..Default::default()
        }
    }

    /// Demo Co (bank, family loan to B, two expense heads) and Company B
    /// (bank, family loan from A, an expense head), linked.
    fn setup() -> Connection {
        let conn = crate::db::open_in_memory().unwrap();
        crate::db::cache::upsert_ledgers(
            &conn,
            "Demo Co",
            &[
                led("bank-guid-1", "A Bank", true, None),
                led("fam-a", "Loan to B", false, Some(LinkGroupKind::FamilyLoan)),
                led("food-a", "Food Exps", false, None),
                led("rent-a", "Rent", false, None),
            ],
        )
        .unwrap();
        crate::db::cache::upsert_ledgers(
            &conn,
            "Company B",
            &[
                led("co-b-bank", "B Bank", true, None),
                led("fam-b", "Loan from A", false, Some(LinkGroupKind::FamilyLoan)),
                led("exp-b", "Office Expenses", false, None),
            ],
        )
        .unwrap();
        crate::db::intercompany::insert(
            &conn,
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
        .unwrap();
        conn
    }

    fn import(conn: &mut Connection, hash: &str, rows: &[(&str, i64)]) {
        let rows = rows.iter().enumerate().map(|(i, (p, a))| row(*a, p, &format!("{hash}-{i}"))).collect();
        store::save_import(conn, &bank_args("bank-guid-1", "A Bank", hash, rows), &[]).unwrap();
    }

    fn classify_all(conn: &mut Connection) {
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM ledger_entries WHERE is_mirror = 0")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut cache = Cache::default();
        let mut out = TradeClassifyResult::default();
        for id in ids {
            classify_entry(conn, &mut cache, id, false, &mut out).unwrap();
        }
    }

    /// Put the phone's shared parts on an entry (₹600 for Company B, ₹400 own).
    fn share(conn: &Connection, id: i64, other: &str, total: i64) {
        let meta = serde_json::json!({
            "expense": {"category": "Food", "source": "mobile"},
            "mobile": {"uuid": "u1", "parts": [
                {"amountPaise": total - 40_000, "category": "Groceries", "onBehalfOf": other},
                {"amountPaise": 40_000, "category": "Food", "onBehalfOf": null}
            ]}
        });
        conn.execute("UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1", params![id, meta.to_string()]).unwrap();
    }

    #[test]
    fn a_shared_payment_proposes_a_split_filled_in_from_the_phone() {
        let mut conn = setup();
        import(&mut conn, "ha", &[("UPI/MART/1", -100_000), ("UPI/MART/2", -100_000), ("UPI/MART/3", -100_000)]);
        let a = id_of(&conn, "UPI/MART/1");
        share(&conn, a, "Company B", 100_000);
        // Parts that don't add up to the entry, or a company with no link: nothing.
        let b = id_of(&conn, "UPI/MART/2");
        share(&conn, b, "Company B", 90_000);
        let c = id_of(&conn, "UPI/MART/3");
        share(&conn, c, "Company C", 100_000);
        classify_all(&mut conn);
        let mut cache = Cache::default();
        for id in [b, c] {
            let r = entry_review(&conn, &mut cache, id).unwrap();
            assert!(r.split_proposal.is_empty());
            assert!(r.item.slots.iter().all(|s| s.assigned_id.as_deref() != Some("split")));
        }

        let r = entry_review(&conn, &mut cache, a).unwrap();
        let ty = r.item.slots.iter().find(|s| s.field == "type").unwrap();
        assert_eq!((ty.state.as_deref(), ty.assigned_id.as_deref()), (Some("conflict"), Some("split")));
        assert_eq!(ty.assigned_name.as_deref(), Some("Split"));
        assert!(!ty.hidden);
        assert!(acceptable(&r.item).iter().all(|d| d.slot != "type"), "Accept all never passes it by");
        let p = &r.split_proposal;
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].amount, p[0].company.as_deref(), p[0].category.as_deref()), (60_000, Some("Company B"), Some("Groceries")));
        // One link and one head there: both are the only option.
        assert_eq!((p[0].pair_guid.as_deref(), p[0].head_guid.as_deref()), (Some("fam-a"), Some("exp-b")));
        // Own part: two heads and no history, so it is left to the user.
        assert_eq!((p[1].amount, p[1].company.as_deref(), p[1].ledger_guid.as_deref()), (40_000, None, None));
        // Nothing was written by proposing.
        assert_eq!(r.entry.entry_type, "normal");

        let lines = vec![
            SplitLineInput {
                ledger_guid: None,
                amount: p[0].amount,
                note: String::new(),
                cross_post: Some(crate::models::SplitCrossPost { pair_guid: "fam-a".into(), head_guid: "exp-b".into() }),
            },
            SplitLineInput { ledger_guid: Some("food-a".into()), amount: p[1].amount, note: String::new(), cross_post: None },
        ];
        save_split(&mut conn, &mut cache, a, &lines).unwrap();
        let r = entry_review(&conn, &mut cache, a).unwrap();
        assert_eq!(r.entry.entry_type, "split");
        assert!(r.split_proposal.is_empty());
        assert_eq!(r.item.slots.iter().find(|s| s.field == "type").unwrap().state.as_deref(), Some("reviewed"));
    }

    #[test]
    fn link_two_plain_entries_as_a_fund_transfer() {
        let mut conn = setup();
        import(&mut conn, "ha", &[("NEFT GARBLED NARRATION", -70_000)]);
        let rows = vec![row(70_000, "CREDIT SOMETHING", "hb-0")];
        store::save_import(&mut conn, &crate::models::ConfirmImportArgs {
            company: "Company B".into(),
            ..bank_args("co-b-bank", "B Bank", "hb", rows)
        }, &[]).unwrap();
        let a = id_of(&conn, "NEFT GARBLED NARRATION");
        let b = id_of(&conn, "CREDIT SOMETHING");
        classify_all(&mut conn);
        let mut cache = Cache::default();
        link_entries(&mut conn, &mut cache, a, b, None).unwrap();
        assert_eq!(review(&conn, a).item.entry_type, "fundTransfer");
        assert_eq!(review(&conn, b).item.entry_type, "fundTransfer");
        let (pa, pb) = (store::get_entry(&conn, a).unwrap().unwrap(), store::get_entry(&conn, b).unwrap().unwrap());
        assert!([pa.debit_ledger_guid.as_deref(), pa.credit_ledger_guid.as_deref()].contains(&Some("fam-a")));
        assert!([pb.debit_ledger_guid.as_deref(), pb.credit_ledger_guid.as_deref()].contains(&Some("fam-b")));
        // A second link of the same entries is refused (already linked).
        assert!(link_entries(&mut conn, &mut cache, a, b, None).is_err());
    }

    fn review(conn: &Connection, id: i64) -> BankEntryReview {
        entry_review(conn, &mut Cache::default(), id).unwrap()
    }

    fn slot<'a>(r: &'a BankEntryReview, name: &str) -> &'a ReviewSlot {
        r.item.slots.iter().find(|s| s.slot == name).unwrap_or_else(|| panic!("no slot {name}"))
    }

    fn decide_one(conn: &mut Connection, id: i64, slot: &str, label: &str, chip: bool) {
        let d = SlotDecision { slot: slot.into(), label_id: Some(label.into()), label_name: None, via_chip: chip };
        record_one(conn, &mut Cache::default(), id, &d).unwrap();
        confirm_implicit_type(conn, id).unwrap();
    }

    #[test]
    fn a_split_with_a_cross_posted_line_is_reviewed_by_saving_and_pushes_with_its_mirror() {
        use crate::models::SplitCrossPost;
        let mut conn = setup();
        // A deposit: rent + a share another company owes for.
        import(&mut conn, "h1", &[("NEFT TENANT RENT AND DEPOSIT", 50_000)]);
        classify_all(&mut conn);
        let id = id_of(&conn, "NEFT TENANT RENT AND DEPOSIT");
        let line = |guid: Option<&str>, amount: i64, cp: Option<(&str, &str)>| SplitLineInput {
            ledger_guid: guid.map(String::from),
            amount,
            note: String::new(),
            cross_post: cp.map(|(p, h)| SplitCrossPost { pair_guid: p.into(), head_guid: h.into() }),
        };
        let mut cache = Cache::default();
        // Validation: two lines at least, adding up, own external ledgers.
        assert!(save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 50_000, None)]).is_err());
        assert!(save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 30_000, None), line(Some("food-a"), 10_000, None)]).is_err());
        assert!(save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 30_000, None), line(Some("fam-a"), 20_000, None)]).is_err());
        assert!(save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 30_000, None), line(None, 20_000, Some(("fam-a", "rent-a")))]).is_err());

        save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 30_000, None), line(None, 20_000, Some(("fam-a", "exp-b")))]).unwrap();
        let r = review(&conn, id);
        assert_eq!(r.entry.entry_type, "split");
        assert_eq!(r.entry.status, "valid");
        assert_eq!(r.entry.credit_ledger_guid, None, "the open side is carried by the lines");
        assert_eq!(r.split_lines.len(), 2);
        let cp = &r.split_lines[1];
        assert_eq!((cp.ledger_guid.as_str(), cp.cross_post_company.as_deref(), cp.head_guid.as_deref()), ("fam-a", Some("Company B"), Some("exp-b")));
        // Type and lines are reviewed by the save; only the narration is left.
        assert_eq!(slot(&r, "splitLines").state.as_deref(), Some("reviewed"));
        assert!(!r.item.slots.iter().any(|s| s.field == "counterLedger"));
        assert_ne!(r.item.status, "reviewed");
        let mirror = cp.mirror_entry_id.unwrap();
        let m = store::get_entry(&conn, mirror).unwrap().unwrap();
        assert!(m.is_mirror);
        assert_eq!((m.company.as_str(), m.amount), ("Company B", 20_000));
        // Deposit: the loan from A sits on the bank's (debit) side, the head is credited.
        assert_eq!((m.debit_ledger_guid.as_deref(), m.credit_ledger_guid.as_deref()), (Some("fam-b"), Some("exp-b")));
        assert_eq!(crate::db::intercompany::pending_net(&conn, "fam-a").unwrap(), 20_000);
        // The counterpart can't be set behind the split's back.
        assert!(store::set_counterpart(&conn, id, "food-a", "Food Exps").is_err());

        // Push gate: held back (and its mirror with it) until the narration is accepted.
        assert!(dbd::unreviewed(&conn, &[id, mirror]).unwrap().len() == 2);
        decide_one(&mut conn, id, "narration", "stmt", false);
        assert_eq!(review(&conn, id).item.status, "reviewed");
        assert!(dbd::unreviewed(&conn, &[id, mirror]).unwrap().is_empty());
        // Re-classifying never re-proposes a type for a split.
        classify_entry(&conn, &mut Cache::default(), id, true, &mut TradeClassifyResult::default()).unwrap();
        assert_eq!(review(&conn, id).item.status, "reviewed");

        // Re-splitting replaces the lines and retires the old mirror.
        save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 25_000, None), line(Some("food-a"), 25_000, None)]).unwrap();
        assert!(store::get_entry(&conn, mirror).unwrap().unwrap().deleted);
        assert_eq!(crate::db::intercompany::pending_net(&conn, "fam-a").unwrap(), 0);

        // A negative line is a deduction (e.g. stamp duty withheld): allowed,
        // as long as the lines still add up; a zero line is not.
        assert!(save_split(&mut conn, &mut cache, id, &[line(Some("rent-a"), 50_000, None), line(Some("food-a"), 0, None)]).is_err());
        save_split(
            &mut conn,
            &mut cache,
            id,
            &[line(Some("rent-a"), 51_000, None), line(Some("food-a"), 1_500, None), line(None, -2_500, Some(("fam-a", "exp-b")))],
        )
        .unwrap();
        let r = review(&conn, id);
        assert_eq!(r.split_lines.iter().map(|l| l.amount).collect::<Vec<_>>(), [51_000, 1_500, -2_500]);
        // Its mirror books the other way round: the head debited, the loan credited.
        let m = store::get_entry(&conn, r.split_lines[2].mirror_entry_id.unwrap()).unwrap().unwrap();
        assert_eq!((m.amount, m.debit_ledger_guid.as_deref(), m.credit_ledger_guid.as_deref()), (2_500, Some("exp-b"), Some("fam-b")));
        assert_eq!(crate::db::intercompany::pending_net(&conn, "fam-a").unwrap(), -2_500);

        // Change type → Normal removes the split: a normal entry to classify
        // again (the classifier may propose a counterpart — never reviewed).
        convert(&mut conn, &mut cache, id, "normal", &[], false).unwrap();
        let r = review(&conn, id);
        assert_eq!(r.entry.entry_type, "normal");
        assert!(r.split_lines.is_empty());
        assert_ne!(slot(&r, "counterLedger").state.as_deref(), Some("reviewed"));
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM entry_splits", [], |x| x.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn learns_a_counterpart_and_narration_then_gates_push_on_review() {
        let mut conn = setup();
        import(&mut conn, "h1", &[("UPI/412345678901/SWIGGY/swiggy8@ybl/Payment", -45_000)]);
        classify_all(&mut conn);
        let a = id_of(&conn, "UPI/412345678901/SWIGGY/swiggy8@ybl/Payment");
        let r = review(&conn, a);
        assert_eq!(r.item.status, "toAssign");
        assert!(slot(&r, "type").hidden);
        assert_eq!(slot(&r, "narration").current_id.as_deref(), Some("stmt"));
        assert!(!crate::db::daybook::unreviewed(&conn, &[a]).unwrap().is_empty());

        // The user picks the ledger and writes a narration: fully reviewed.
        decide_one(&mut conn, a, "counterLedger", "food-a", false);
        decide_one(&mut conn, a, "narration", "n:Swiggy order", false);
        let r = review(&conn, a);
        assert_eq!(r.item.status, "reviewed", "{:?}", r.item.slots);
        assert_eq!(r.entry.narration, "Swiggy order");
        assert!(crate::db::daybook::unreviewed(&conn, &[a]).unwrap().is_empty());

        // The next Swiggy payment is filled from that — but stays to review.
        import(&mut conn, "h2", &[("UPI/499999999999/SWIGGY/swiggy8@ybl/Payment", -30_000)]);
        classify_all(&mut conn);
        let b = id_of(&conn, "UPI/499999999999/SWIGGY/swiggy8@ybl/Payment");
        let r = review(&conn, b);
        let cl = slot(&r, "counterLedger");
        assert_eq!((cl.state.as_deref(), cl.current_id.as_deref()), (Some("auto"), Some("food-a")));
        assert_eq!(r.entry.narration, "Swiggy order");
        assert_eq!(r.item.status, "toReview");
        assert!(!crate::db::daybook::unreviewed(&conn, &[b]).unwrap().is_empty());

        // Un-review reverses exactly what the first decision taught.
        let before: f64 = conn
            .query_row("SELECT SUM(weight) FROM learn_examples WHERE domain='daybook' AND field='counterLedger'", [], |r| r.get(0))
            .unwrap();
        assert!(before > 0.0);
        unreview_entry(&conn, &mut Cache::default(), a, &["counterLedger".to_string()]).unwrap();
        let after: f64 = conn
            .query_row("SELECT SUM(weight) FROM learn_examples WHERE domain='daybook' AND field='counterLedger'", [], |r| r.get(0))
            .unwrap();
        assert!(after.abs() < 1e-6, "{after}");
    }

    #[test]
    fn bulk_unreview_reverses_every_reviewed_row_exactly() {
        let mut conn = setup();
        let ps = ["UPI/455555555555/SWIGGY/swiggy8@ybl/Payment", "UPI/466666666666/SWIGGY/swiggy8@ybl/Payment"];
        import(&mut conn, "h1", &[(ps[0], -45_000), (ps[1], -30_000)]);
        classify_all(&mut conn);
        let ids: Vec<i64> = ps.iter().map(|p| id_of(&conn, p)).collect();
        let taught = |conn: &Connection| -> f64 {
            conn.query_row("SELECT COALESCE(SUM(ABS(weight)), 0) FROM learn_examples WHERE domain='daybook'", [], |r| r.get(0)).unwrap()
        };
        assert!(taught(&conn).abs() < 1e-6);
        bulk_review(&mut conn, &ids, &BankBulkAction::SetLedger { ledger_id: "food-a".into() }).unwrap();
        bulk_review(&mut conn, &ids, &BankBulkAction::AcceptAll).unwrap();
        for &id in &ids {
            assert_eq!(review(&conn, id).item.status, "reviewed");
        }
        assert!(taught(&conn) > 0.0);

        let r = bulk_review(&mut conn, &ids, &BankBulkAction::Unreview).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        assert!(r.decisions >= 4, "{}", r.decisions);
        // Everything the reviews taught is gone, and nothing is reviewed.
        assert!(taught(&conn) < 1e-6, "{}", taught(&conn));
        for &id in &ids {
            let rv = review(&conn, id);
            assert_ne!(rv.item.status, "reviewed");
            assert!(rv.item.slots.iter().all(|s| s.state.as_deref() != Some("reviewed")), "{:?}", rv.item.slots);
        }
        assert!(!crate::db::daybook::unreviewed(&conn, &ids).unwrap().is_empty());
        // A second run has nothing left to take back.
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::Unreview).unwrap();
        assert_eq!((r.applied, r.skipped.len()), (0, 2));
        assert_eq!(r.skipped[0].reason, "nothing reviewed");
    }

    #[test]
    fn bulk_narration_names_an_empty_field_and_can_leave_it_blank() {
        let mut conn = setup();
        let ps = ["UPI/411111111111/SWIGGY/swiggy8@ybl/Payment", "NEFT-HDFC0001234-DEMO TRADERS-invoice 12"];
        let mut rows: Vec<_> = ps.iter().enumerate().map(|(i, p)| row(-10_000 * (i as i64 + 1), p, &format!("n-{i}"))).collect();
        // Only the first row carries a value in the "Remarks" column.
        rows[0].raw = vec!["01/05/2026".into(), ps[0].into(), "Lunch".into()];
        rows[1].raw = vec!["01/05/2026".into(), ps[1].into(), "".into()];
        let mut a = bank_args("bank-guid-1", "A Bank", "nb", rows);
        a.headers = vec!["Date".into(), "Narration".into(), "Remarks".into()];
        store::save_import(&mut conn, &a, &[]).unwrap();
        classify_all(&mut conn);
        let ids: Vec<i64> = ps.iter().map(|p| id_of(&conn, p)).collect();

        // A field every entry has, written as the screen offers it (capitalised).
        let month = vec![
            NarrationSegment { text: Some("Paid ".into()), field: None },
            NarrationSegment { text: None, field: Some("Counterparty".into()) },
            NarrationSegment { text: Some(" for ".into()), field: None },
            NarrationSegment { text: None, field: Some("Month".into()) },
        ];
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments: month, blank_missing: false }).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[0]).entry.narration, "Paid Swiggy for May 2026");
        assert_eq!(review(&conn, ids[1]).entry.narration, "Paid Demo Traders for May 2026");

        // A column empty on one entry: the preview says so before applying …
        let remarks = vec![
            NarrationSegment { text: Some("Food ".into()), field: None },
            NarrationSegment { text: None, field: Some("Remarks".into()) },
            NarrationSegment { text: Some(" ".into()), field: None },
            NarrationSegment { text: None, field: Some("Month".into()) },
        ];
        let p = narration_preview(&conn, &ids, &remarks, false).unwrap();
        assert_eq!((p.total, p.ready, p.read_only), (2, 1, 0));
        assert_eq!(p.missing.len(), 1);
        assert_eq!((p.missing[0].field.as_str(), p.missing[0].count), ("Remarks", 1));
        assert_eq!(p.samples[0].text.as_deref(), Some("Food Lunch May 2026"));
        assert_eq!((p.samples[1].text.as_deref(), p.samples[1].missing.clone()), (None, vec!["Remarks".to_string()]));

        // … and the skip names the field.
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments: remarks.clone(), blank_missing: false }).unwrap();
        assert_eq!(r.applied, 1);
        assert_eq!(r.skipped[0].entry_id, ids[1]);
        assert_eq!(r.skipped[0].reason, "@Remarks is empty");
        assert_eq!(review(&conn, ids[1]).entry.narration, "Paid Demo Traders for May 2026");

        // Leaving an empty field blank sets it anyway (no doubled spaces).
        let p = narration_preview(&conn, &ids, &remarks, true).unwrap();
        assert_eq!((p.ready, p.missing[0].count), (2, 1));
        assert_eq!(p.samples[1].text.as_deref(), Some("Food May 2026"));
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments: remarks, blank_missing: true }).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[1]).entry.narration, "Food May 2026");

        // @Payee without phone data is the payee read from the narration.
        let payee = vec![NarrationSegment { text: Some("To ".into()), field: None }, NarrationSegment { text: None, field: Some("Payee".into()) }];
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments: payee, blank_missing: false }).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[0]).entry.narration, "To Swiggy");
        assert_eq!(review(&conn, ids[1]).entry.narration, "To Demo Traders");

        // A template made only of empty fields never writes a blank narration.
        let only = vec![NarrationSegment { text: None, field: Some("Comment".into()) }];
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments: only, blank_missing: true }).unwrap();
        assert_eq!((r.applied, r.skipped.len()), (0, 2));
        assert!(r.skipped[0].reason.contains("empty"), "{:?}", r.skipped);
    }

    #[test]
    fn bulk_actions_decide_many_and_similar_decisions_explain_the_next() {
        let mut conn = setup();
        let ps = [
            "UPI/411111111111/SWIGGY/swiggy8@ybl/Payment",
            "UPI/422222222222/SWIGGY/swiggy8@ybl/Payment",
            "UPI/433333333333/SWIGGY/swiggy8@ybl/Payment",
        ];
        import(&mut conn, "h1", &[(ps[0], -45_000), (ps[1], -30_000), (ps[2], -12_000)]);
        classify_all(&mut conn);
        let ids: Vec<i64> = ps.iter().map(|p| id_of(&conn, p)).collect();

        // Accept all takes only what has a value (keeping the statement
        // narration); the missing ledger is still to assign.
        let mut events = Vec::new();
        let r = bulk_review_collect(&mut conn, &ids, &BankBulkAction::AcceptAll, &mut events).unwrap();
        assert_eq!((r.applied, r.decisions), (3, 3), "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[0]).item.status, "toAssign");
        // One usage event per entry, each "accepted" (kept the proposals).
        let outcome = |e: &crate::telemetry::Event| {
            e.props.iter().find(|(k, _)| *k == "outcome").map(|(_, v)| v.clone())
        };
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|e| e.name == "bridge_entry_reviewed"
            && outcome(e) == Some(crate::telemetry::Value::Kind("accepted"))));
        // Another company's ledger never applies.
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetLedger { ledger_id: "exp-b".into() }).unwrap();
        assert_eq!((r.applied, r.skipped.len()), (0, 3));
        assert!(r.skipped[0].reason.contains("company"), "{:?}", r.skipped);

        let mut events = Vec::new();
        let r = bulk_review_collect(&mut conn, &ids, &BankBulkAction::SetLedger { ledger_id: "food-a".into() }, &mut events)
            .unwrap();
        assert_eq!((r.applied, r.decisions), (3, 3), "{:?}", r.skipped);
        // A ledger the classifier didn't propose: "changed".
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|e| outcome(e) == Some(crate::telemetry::Value::Kind("changed"))));
        let segments = vec![
            NarrationSegment { text: Some("Food – ".into()), field: None },
            NarrationSegment { text: None, field: Some("counterparty".into()) },
        ];
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments, blank_missing: false }).unwrap();
        assert_eq!(r.applied, 3, "{:?}", r.skipped);
        for &id in &ids {
            let rv = review(&conn, id);
            assert_eq!(rv.item.status, "reviewed", "{:?}", rv.item.slots);
            assert_eq!(rv.entry.debit_ledger_guid.as_deref(), Some("food-a"));
            assert!(rv.entry.narration.starts_with("Food – ") && rv.entry.narration.len() > 8, "{}", rv.entry.narration);
        }

        // The next one is proposed from them; bulk accept reviews it.
        let next = "UPI/444444444444/SWIGGY/swiggy8@ybl/Payment";
        import(&mut conn, "h2", &[(next, -20_000)]);
        classify_all(&mut conn);
        let n = id_of(&conn, next);
        assert_eq!(review(&conn, n).item.status, "toReview");

        // Why: the three decisions above are its nearest neighbours.
        let sim = similar_decisions(&conn, &mut Cache::default(), n).unwrap();
        let cl = sim.iter().find(|s| s.slot == "counterLedger").unwrap();
        assert!(!cl.neighbours.is_empty() && cl.neighbours.len() <= 3, "{:?}", cl.neighbours);
        let nb = &cl.neighbours[0];
        assert!(nb.votes && nb.origin == "user" && nb.label_name == "Food Exps", "{nb:?}");
        let src = nb.source.as_ref().unwrap();
        assert!(ids.contains(&src.entry_id) && !src.this_entry && src.particulars.as_deref().unwrap().contains("SWIGGY"));
        let nar = sim.iter().find(|s| s.slot == "narration").unwrap();
        assert!(nar.neighbours.iter().any(|x| x.label_name == "Food – @counterparty"), "{:?}", nar.neighbours);

        let r = bulk_review(&mut conn, &[n], &BankBulkAction::AcceptAll).unwrap();
        assert_eq!(r.applied, 1, "{:?}", r.skipped);
        assert_eq!(review(&conn, n).item.status, "reviewed");
    }

    #[test]
    fn bulk_type_changes_and_lifecycle() {
        let mut conn = setup();
        let ps = ["POS 1111 OFFICE MART", "POS 2222 OFFICE MART"];
        import(&mut conn, "h1", &[(ps[0], -10_000), (ps[1], -20_000)]);
        classify_all(&mut conn);
        let ids: Vec<i64> = ps.iter().map(|p| id_of(&conn, p)).collect();

        let xp = BankBulkAction::CrossPost { company: "Company B".into(), pair: "fam-a".into(), head: "exp-b".into() };
        let r = bulk_review(&mut conn, &ids, &xp).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        for &id in &ids {
            let rv = review(&conn, id);
            assert_eq!(rv.item.entry_type, "crossPosting");
            assert_eq!(slot(&rv, "type").state.as_deref(), Some("reviewed"));
            assert_eq!(slot(&rv, "crossPostHead").current_id.as_deref(), Some("exp-b"));
        }
        // Again: they are no longer normal entries.
        assert_eq!(bulk_review(&mut conn, &ids, &xp).unwrap().skipped.len(), 2);

        let r = bulk_review(&mut conn, &ids, &BankBulkAction::ConvertRegular).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[0]).item.entry_type, "normal");

        assert_eq!(bulk_review(&mut conn, &ids, &BankBulkAction::Delete { reason: " ".into() }).unwrap().applied, 0);
        assert_eq!(bulk_review(&mut conn, &ids, &BankBulkAction::Delete { reason: "duplicate export".into() }).unwrap().applied, 2);
        assert_eq!(review(&conn, ids[0]).item.status, "deleted");
        assert_eq!(bulk_review(&mut conn, &ids, &BankBulkAction::Restore).unwrap().applied, 2);
        assert_ne!(review(&conn, ids[0]).item.status, "deleted");
    }

    /// Ctrl+Z: a bulk cross-posting (mirrors, links, what it taught) and a
    /// single decision revert exactly, one action at a time.
    #[test]
    fn undo_reverts_daybook_actions_exactly() {
        let mut conn = setup();
        let ps = ["POS 1111 OFFICE MART", "POS 2222 OFFICE MART"];
        import(&mut conn, "h1", &[(ps[0], -10_000), (ps[1], -20_000)]);
        classify_all(&mut conn);
        let ids: Vec<i64> = ps.iter().map(|p| id_of(&conn, p)).collect();
        // Everything a Daybook action can touch, as text.
        let snap = |c: &Connection| -> String {
            let mut out = String::new();
            for t in ["ledger_entries", "statements", "learn_examples", "learn_assignments", "transfer_signatures", "entry_splits"] {
                let mut st = c.prepare(&format!("SELECT * FROM {t} ORDER BY rowid")).unwrap();
                let n = st.column_count();
                let rows = st
                    .query_map([], |r| {
                        Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|"))
                    })
                    .unwrap();
                for r in rows {
                    out.push_str(&format!("{t}: {}\n", r.unwrap()));
                }
            }
            out
        };
        let s0 = snap(&conn);

        let xp = BankBulkAction::CrossPost { company: "Company B".into(), pair: "fam-a".into(), head: "exp-b".into() };
        let r = db::undo::record(&mut conn, "Cross-post", |c| bulk_review(c, &ids, &xp)).unwrap();
        assert_eq!(r.applied, 2, "{:?}", r.skipped);
        let s1 = snap(&conn);
        assert_ne!(s1, s0);
        // Reading the review afterwards writes nothing that blocks the undo.
        let _ = review(&conn, ids[0]);

        let d = SlotDecision { slot: "narration".into(), label_id: Some("n:Office supplies".into()), label_name: None, via_chip: false };
        db::undo::record(&mut conn, "Narration", |c| record_decisions(c, &mut Cache::default(), ids[0], vec![d])).unwrap();
        assert_eq!(review(&conn, ids[0]).entry.narration, "Office supplies");

        let u = db::undo::undo_last(&mut conn).unwrap().unwrap();
        assert_eq!((u.label.as_str(), u.remaining), ("Narration", 1));
        assert_eq!(snap(&conn), s1);
        let u = db::undo::undo_last(&mut conn).unwrap().unwrap();
        assert_eq!(u.label, "Cross-post");
        assert!(ids.iter().all(|id| u.entry_ids.contains(id)), "{:?}", u.entry_ids);
        assert_eq!(snap(&conn), s0);
        assert_eq!(review(&conn, ids[0]).item.entry_type, "normal");
        assert!(db::undo::undo_last(&mut conn).unwrap().is_none());
    }

    fn cross_post(conn: &mut Connection, id: i64) {
        let opts = type_options(conn, &mut Cache::default(), id, "crossPosting", None, None).unwrap();
        // One linked company, one link: both proposed outright.
        let co = opts.slots.iter().find(|s| s.slot == "crossPostCompany").unwrap();
        assert_eq!(co.assigned_id.as_deref(), Some("Company B"));
        let pair = opts.slots.iter().find(|s| s.slot == "crossPostPair").unwrap();
        assert_eq!(pair.assigned_id.as_deref(), Some("fam-a"));
        let d = |slot: &str, id: &str| SlotDecision { slot: slot.into(), label_id: Some(id.into()), label_name: None, via_chip: false };
        convert(
            conn,
            &mut Cache::default(),
            id,
            "crossPosting",
            &[d("crossPostCompany", "Company B"), d("crossPostPair", "fam-a"), d("crossPostHead", "exp-b")],
            false,
        )
        .unwrap();
    }

    #[test]
    fn card_fee_lines_follow_their_purchases_ledger_cross_posting_and_name_it() {
        let mut conn = setup();
        // Invented: 4,000.00 abroad, 1.75 % markup 70.00, 18 % GST 12.60.
        import(&mut conn, "h1", &[("POS FOREIGN STORE", -400_000), ("MARKUP FEE", -7_000), ("IGST ON MARKUP", -1_260)]);
        let may = |d: u32| chrono::NaiveDate::from_ymd_opt(2026, 5, d).unwrap();
        db::card_fees::link_range(&conn, "bank-guid-1", may(1), may(31)).unwrap();
        classify_all(&mut conn);
        let (p, m, g) = (id_of(&conn, "POS FOREIGN STORE"), id_of(&conn, "MARKUP FEE"), id_of(&conn, "IGST ON MARKUP"));
        assert_eq!(review(&conn, p).fee_entry_ids, vec![m, g]);
        // Every fee proposes a narration naming the purchase, whatever its ledger.
        let narr = slot(&review(&conn, m), "narration").assigned_name.clone().unwrap();
        assert!(narr.starts_with("Card fee (1.75%) on ") && narr.ends_with(", ₹4,000.00 on 1 May 2026"), "{narr}");
        let narr = slot(&review(&conn, g), "narration").assigned_name.clone().unwrap();
        assert!(narr.starts_with("GST on card fee on "), "{narr}");

        // The purchase is booked to Food: both fee lines are proposed there.
        let mut cache = Cache::default();
        let d = |slot: &str, id: &str| SlotDecision { slot: slot.into(), label_id: Some(id.into()), label_name: None, via_chip: false };
        record_decisions(&mut conn, &mut cache, p, vec![d("counterLedger", "food-a")]).unwrap();
        for fee in [m, g] {
            let r = review(&conn, fee);
            let s = slot(&r, "counterLedger");
            assert_eq!(s.assigned_id.as_deref(), Some("food-a"));
            assert!(s.reason.as_deref().unwrap_or("").contains("its purchase"), "{:?}", s.reason);
            assert_eq!(r.entry.debit_ledger_guid.as_deref(), Some("food-a"));
        }

        // Cross-posted instead: the fees propose the same cross-posting, and
        // its head there.
        cross_post(&mut conn, p);
        let r = review(&conn, m);
        let t = slot(&r, "type");
        assert_eq!((t.state.as_deref(), t.assigned_id.as_deref()), (Some("conflict"), Some("crossPosting")));
        assert_eq!(t.assigned_name.as_deref(), Some("Cross-posting → Company B"));
        let opts = type_options(&mut conn, &mut Cache::default(), m, "crossPosting", None, None).unwrap();
        let head = opts.slots.iter().find(|s| s.slot == "crossPostHead").unwrap();
        assert_eq!(head.assigned_id.as_deref(), Some("exp-b"));
        // A reviewed value is never touched by the purchase changing again.
        decide_one(&mut conn, g, "counterLedger", "rent-a", false);
        record_decisions(&mut conn, &mut cache, p, vec![]).unwrap();
        assert_eq!(slot(&review(&conn, g), "counterLedger").state.as_deref(), Some("reviewed"));
    }

    #[test]
    fn a_card_refund_follows_its_purchases_ledger_and_names_it() {
        let mut conn = setup();
        // Invented: 2,500.00 at a store, refunded in full.
        import(&mut conn, "h1", &[("POS SHOPKART RETAIL", -250_000), ("REFUND SHOPKART RETAIL", 250_000)]);
        let may = |d: u32| chrono::NaiveDate::from_ymd_opt(2026, 5, d).unwrap();
        assert_eq!(db::card_refunds::link_range(&conn, "bank-guid-1", may(1), may(31)).unwrap(), 1);
        classify_all(&mut conn);
        let (p, r) = (id_of(&conn, "POS SHOPKART RETAIL"), id_of(&conn, "REFUND SHOPKART RETAIL"));
        assert_eq!(review(&conn, p).fee_entry_ids, vec![r]);
        let narr = slot(&review(&conn, r), "narration").assigned_name.clone().unwrap();
        assert!(narr.starts_with("Refund on ") && narr.ends_with(", ₹2,500.00 on 1 May 2026"), "{narr}");
        let mut cache = Cache::default();
        let d = |slot: &str, id: &str| SlotDecision { slot: slot.into(), label_id: Some(id.into()), label_name: None, via_chip: false };
        record_decisions(&mut conn, &mut cache, p, vec![d("counterLedger", "food-a")]).unwrap();
        let rv = review(&conn, r);
        let s = slot(&rv, "counterLedger");
        assert_eq!(s.assigned_id.as_deref(), Some("food-a"));
        assert!(s.reason.as_deref().unwrap_or("").contains("refund"), "{:?}", s.reason);
        // A deposit: the purchase's ledger goes on the credit side.
        assert_eq!(rv.entry.credit_ledger_guid.as_deref(), Some("food-a"));
    }

    #[test]
    fn cross_posting_is_learned_and_then_proposed_as_a_type_change() {
        let mut conn = setup();
        import(
            &mut conn,
            "h1",
            &[
                ("POS 4321XXXXXXXX1234 OFFICE MART", -10_000),
                ("POS 4321XXXXXXXX1234 OFFICE MART", -12_000),
                ("POS 4321XXXXXXXX1234 OFFICE MART", -11_000),
            ],
        );
        classify_all(&mut conn);
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM ledger_entries WHERE is_mirror = 0 ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // Nothing learned yet: the type is kept, no change proposed.
        assert_eq!(slot(&review(&conn, ids[2]), "type").state.as_deref(), Some("auto"));

        for id in &ids[..2] {
            cross_post(&mut conn, *id);
            decide_one(&mut conn, *id, "narration", "stmt", true);
            let r = review(&conn, *id);
            assert_eq!(r.item.entry_type, "crossPosting");
            assert_eq!(r.item.status, "reviewed", "{:?}", r.item.slots);
            assert_eq!(slot(&r, "crossPostHead").current_id.as_deref(), Some("exp-b"));
        }

        // The third one: the classifier now proposes the change.
        let mut cache = Cache::default();
        let mut out = TradeClassifyResult::default();
        classify_entry(&conn, &mut cache, ids[2], true, &mut out).unwrap();
        let r = review(&conn, ids[2]);
        let t = slot(&r, "type");
        assert_eq!((t.state.as_deref(), t.assigned_id.as_deref()), (Some("conflict"), Some("crossPosting")));
        // The proposal names the company it would cross-post to.
        assert_eq!(t.assigned_name.as_deref(), Some("Cross-posting → Company B"));
        assert!(!t.hidden);
        // And the head it would use is learned too.
        let opts = type_options(&conn, &mut cache, ids[2], "crossPosting", None, None).unwrap();
        let head = opts.slots.iter().find(|s| s.slot == "crossPostHead").unwrap();
        assert_eq!(head.assigned_id.as_deref(), Some("exp-b"));

        // Keeping the current type instead is a decision too (no change).
        decide_one(&mut conn, ids[2], "type", "normal", true);
        let r = review(&conn, ids[2]);
        assert_eq!(slot(&r, "type").state.as_deref(), Some("reviewed"));
        assert_eq!(r.item.entry_type, "normal");
    }

    /// Ties an entry to a phone transaction from `company`'s phone, the way
    /// matching leaves it (`metadata.mobile.uuid` + the `mobile_txns` row).
    fn from_phone(conn: &Connection, id: i64, company: &str) {
        conn.execute(
            "INSERT OR IGNORE INTO devices (id, name, company, cert_sha256, paired_at) VALUES (?1, 'Phone', ?2, ?1, 0)",
            params![format!("dev-{company}"), company],
        )
        .unwrap();
        let uuid = format!("txn-{id}");
        conn.execute(
            "INSERT INTO mobile_txns (uuid, device_id, rev, company, account_kind, entry_date, txn_at, amount, deposit,
                merchant_key, facts, input, review_state, status, matched_entry_id, seq, created_at, updated_at)
             SELECT ?1, ?2, 1, ?3, 'creditCard', entry_date, 0, amount, 0, 'shop' || ?4, '{}', '{}', 'confirmed',
                'matched', id, 1, 0, 0 FROM ledger_entries WHERE id = ?4",
            params![uuid, format!("dev-{company}"), company, id],
        )
        .unwrap();
        conn.execute(
            "UPDATE ledger_entries SET metadata = json_set(COALESCE(metadata, '{}'), '$.mobile', json_object('uuid', ?2, 'source', 'mobile')) WHERE id = ?1",
            params![id, uuid],
        )
        .unwrap();
    }

    #[test]
    fn an_add_on_holders_spends_are_cross_posted_from_history_of_who_paid() {
        let mut conn = setup();
        import(
            &mut conn,
            "h1",
            &[
                ("POS 4321XXXXXXXX1234 CAFE ONE", -10_000),
                ("POS 4321XXXXXXXX1234 BOOK HOUSE", -12_000),
                ("POS 4321XXXXXXXX1234 SHOE STOP", -11_000),
                ("POS 4321XXXXXXXX1234 FUEL POINT", -11_500),
            ],
        );
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM ledger_entries WHERE is_mirror = 0 ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // Company B's phone paid the first three (an add-on card on this
        // company's card); nobody's phone told us about the fourth.
        for id in &ids[..3] {
            from_phone(&conn, *id, "Company B");
        }
        classify_all(&mut conn);
        // Who paid alone proposes nothing: no history yet.
        assert_eq!(slot(&review(&conn, ids[2]), "type").state.as_deref(), Some("auto"));

        for id in &ids[..2] {
            cross_post(&mut conn, *id);
            decide_one(&mut conn, *id, "narration", "stmt", true);
            assert_eq!(review(&conn, *id).item.entry_type, "crossPosting");
        }

        let mut cache = Cache::default();
        let mut out = TradeClassifyResult::default();
        for id in &ids[2..] {
            classify_entry(&conn, &mut cache, *id, true, &mut out).unwrap();
        }
        // Another payee, but the same payer: the change to Company B is proposed.
        let r2 = review(&conn, ids[2]);
        let t = slot(&r2, "type");
        assert_eq!((t.state.as_deref(), t.assigned_id.as_deref()), (Some("conflict"), Some("crossPosting")), "{t:?}");
        assert_eq!(t.assigned_name.as_deref(), Some("Cross-posting → Company B"));
        // The line no phone paid stays as it is.
        let r3 = review(&conn, ids[3]);
        let t = slot(&r3, "type");
        assert_ne!(t.state.as_deref(), Some("conflict"), "{t:?}");
    }

    #[test]
    fn a_seed_teaches_like_reviews_and_can_be_removed() {
        let mut conn = setup();
        conn.execute_batch(
            "INSERT INTO tally_companies (guid, name) VALUES ('Demo Co', 'Demo Co'), ('Company B', 'Company B');",
        )
        .unwrap();
        let rec = |r: &str, p: &str| {
            serde_json::json!({
                "ref": r, "company": "Demo Co", "account": "bank-guid-1", "date": "2025-05-03",
                "direction": "dr", "amount": 1250000, "particulars": p, "narration": "Rent - Mehta",
                "decision": {"type": "normal", "counterLedger": "rent-a"}
            })
        };
        let file = serde_json::json!({
            "format": "tally-bridge.daybook-seed", "version": 1,
            "records": [
                rec("v1", "NEFT-MEHTA PROPERTIES-RENT"),
                rec("v2", "NEFT-MEHTA PROPERTIES-RENT"),
                {"ref": "v3", "company": "Demo Co", "account": "bank-guid-1", "date": "2025-05-03",
                 "direction": "dr", "amount": 100, "particulars": "x", "narration": "",
                 "decision": {"type": "normal", "counterLedger": "unknown-guid"}}
            ]
        });
        let report = import_seed(&mut conn, file.to_string().as_bytes()).unwrap();
        assert_eq!((report.records, report.imported, report.skipped), (3, 2, 1));
        assert!(report.reasons[0].starts_with("v3:"), "{:?}", report.reasons);

        import(&mut conn, "h1", &[("NEFT-MEHTA PROPERTIES-RENT JUN", -1_250_000)]);
        classify_all(&mut conn);
        let id = id_of(&conn, "NEFT-MEHTA PROPERTIES-RENT JUN");
        let r = review(&conn, id);
        assert_eq!(slot(&r, "counterLedger").current_id.as_deref(), Some("rent-a"));
        assert_eq!(r.entry.narration, "Rent - Mehta");

        // Re-importing the same file replaces it; removing it leaves nothing.
        let again = import_seed(&mut conn, file.to_string().as_bytes()).unwrap();
        assert_eq!(again.origin, report.origin);
        assert_eq!(db::learn::seeds(&conn, DOMAIN).unwrap().len(), 1);
        assert!(db::learn::remove_seed(&conn, DOMAIN, None).unwrap() > 0);
        assert!(db::learn::seeds(&conn, DOMAIN).unwrap().is_empty());
    }
}
