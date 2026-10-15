//! Auto-classify review for trade groups: run the assignment learner over
//! stored groups, serve the review screen, and turn the user's review actions
//! (accept / chip click / edit) into both the stored values and the learner's
//! rewards. The classifier lives in `crate::learn`, the trade slot adapter in
//! `trades::classify`, persistence in `db::learn` / `db::trades`.

use std::collections::HashMap;

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use tauri::State;

use crate::error::{Error, Result};
use crate::learn::{self, clean, Candidate, Config, Example, DOMAIN_TRADE};
use crate::models::{
    DeductibleDefault, ReviewSlot, RoutineLedger, SlotAssignment, SlotDecision, TradeAdvancedEdit, TradeClassifyResult,
    TradeGroupRow, TradeReviewItem, TradeReviewItems, TradeSourceInfo,
};
use crate::state::AppState;
use crate::trades::classify::{
    is_routine_field, slots, MasterKind, SlotSpec, ROUTINE_FIELDS, ROUTINE_SETTING_KEY,
};
use db::learn::AppliedReward;

/// Routine ledgers per company: `{company: {field: ledger}}`.
type RoutineMap = HashMap<String, HashMap<String, Candidate>>;

fn load_routine(conn: &Connection) -> Result<RoutineMap> {
    Ok(db::store::get_setting(conn, ROUTINE_SETTING_KEY)?
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}
use crate::{db, trades};

/// Candidate masters, per company, from the local Tally cache.
#[derive(Default)]
struct Masters {
    routine: RoutineMap,
    companies: Vec<Candidate>,
    per_company: HashMap<String, CompanyMasters>,
    group_roles: crate::group_roles::GroupRoles,
}

/// A company's masters as learner candidates, each with the group roles it
/// plays (the slot's roles narrow the candidates — see `slot_roles`).
#[derive(Default, Clone)]
struct CompanyMasters {
    ledgers: Vec<(Candidate, Vec<String>)>,
    stock_items: Vec<(Candidate, Vec<String>)>,
    godowns: Vec<(Candidate, Vec<String>)>,
}

impl Masters {
    fn load(conn: &Connection) -> Result<Self> {
        let (companies, _) = db::cache::read_companies(conn)?;
        Ok(Masters {
            routine: load_routine(conn)?,
            group_roles: db::cache::load_group_roles(conn)?,
            companies: companies
                .into_iter()
                .map(|c| Candidate { id: c.guid.unwrap_or_else(|| c.name.clone()), name: c.name })
                .collect(),
            per_company: HashMap::new(),
        })
    }

    fn company(&mut self, conn: &Connection, company: &str) -> Result<&CompanyMasters> {
        if !self.per_company.contains_key(company) {
            let (ledgers, _) = db::cache::read_ledgers(conn, company, false)?;
            let (items, _) = db::cache::read_stock_items(conn, company)?;
            let (godowns, _) = db::cache::read_godowns(conn, company)?;
            let named = |v: Vec<crate::models::TallyMasterRef>| -> Vec<(Candidate, Vec<String>)> {
                v.into_iter()
                    .map(|m| (Candidate { id: m.guid.unwrap_or_else(|| m.name.clone()), name: m.name }, m.roles))
                    .collect()
            };
            self.per_company.insert(
                company.to_string(),
                CompanyMasters {
                    ledgers: ledgers
                        .into_iter()
                        .map(|l| (Candidate { id: l.guid, name: l.name }, l.roles))
                        .collect(),
                    stock_items: named(items),
                    godowns: named(godowns),
                },
            );
        }
        Ok(&self.per_company[company])
    }

    /// The candidates for a slot of a group in `company`.
    fn candidates(&mut self, conn: &Connection, spec: &SlotSpec, company: Option<&str>) -> Result<Vec<Candidate>> {
        if spec.master == MasterKind::Company {
            return Ok(self.companies.clone());
        }
        let Some(company) = company.filter(|c| !c.is_empty()) else {
            return Ok(Vec::new());
        };
        let config = self.group_roles.clone();
        let m = self.company(conn, company)?;
        let all = match spec.master {
            MasterKind::Ledger => &m.ledgers,
            MasterKind::StockItem => &m.stock_items,
            MasterKind::Godown => &m.godowns,
            MasterKind::Company => unreachable!(),
        };
        Ok(crate::group_roles::filter_by_roles(all, &spec.roles, &config, |(_, r)| r.as_slice())
            .into_iter()
            .map(|(c, _)| c.clone())
            .collect())
    }
}

/// Remembered decisions, loaded once per field per call.
#[derive(Default)]
struct History(HashMap<&'static str, Vec<Example>>);

impl History {
    fn field(&mut self, conn: &Connection, field: &'static str) -> Result<&[Example]> {
        if !self.0.contains_key(field) {
            self.0.insert(field, db::learn::examples(conn, DOMAIN_TRADE, field)?);
        }
        Ok(&self.0[field])
    }
}

/// The slot's current value as a candidate: matched by GUID, else by name
/// (case/spacing-insensitive), else kept as-is (not in Tally's cache).
fn resolve_current(spec: &SlotSpec, cands: &[Candidate]) -> Option<Candidate> {
    if let Some(id) = spec.current_id.as_deref().filter(|s| !s.is_empty()) {
        if let Some(c) = cands.iter().find(|c| c.id == id) {
            return Some(c.clone());
        }
    }
    let name = spec.current_name.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let key = clean::compact(name);
    cands
        .iter()
        .find(|c| clean::compact(&c.name) == key)
        .cloned()
        .or_else(|| Some(Candidate { id: spec.current_id.clone().unwrap_or_else(|| name.to_string()), name: name.to_string() }))
}

fn same(a: &Candidate, b: &Candidate) -> bool {
    a.id == b.id || clean::compact(&a.name) == clean::compact(&b.name)
}

fn company_of(g: &TradeGroupRow, spec: &SlotSpec) -> Option<String> {
    if spec.master == MasterKind::Company {
        None
    } else {
        g.company.clone()
    }
}

/// Classify one group. Reviewed slots are never touched; other slots keep
/// their verdict unless `rerun`. Returns per-state counts.
fn classify_group(
    conn: &Connection,
    group_id: i64,
    rerun: bool,
    masters: &mut Masters,
    history: &mut History,
    out: &mut TradeClassifyResult,
) -> Result<()> {
    let Some(mut g) = db::trades::group_row(conn, group_id)? else { return Ok(()) };
    // Corporate-action groups are filled on their own screen, not by the learner.
    if g.deleted || g.tally_voucher_id.is_some() || trades::classify::is_corporate_action_source(&g) {
        return Ok(());
    }
    out.groups += 1;
    db::trades::fill_default_narration(conn, &g)?;
    let cfg = Config::default();

    // Company first: every other slot's candidates depend on it.
    let mut specs = slots(&g);
    if let Some(spec) = specs.iter().find(|s| s.slot == "company") {
        let before = g.company.clone();
        decide(conn, &g, spec, masters, history, &cfg, rerun, out)?;
        let after = db::trades::group_row(conn, group_id)?.and_then(|x| x.company);
        if after != before {
            g = db::trades::group_row(conn, group_id)?.expect("group exists");
            specs = slots(&g);
        }
    }
    for spec in specs.iter().filter(|s| s.slot != "company") {
        decide(conn, &g, spec, masters, history, &cfg, rerun, out)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decide(
    conn: &Connection,
    g: &TradeGroupRow,
    spec: &SlotSpec,
    masters: &mut Masters,
    history: &mut History,
    cfg: &Config,
    rerun: bool,
    out: &mut TradeClassifyResult,
) -> Result<()> {
    let existing = db::learn::assignment(conn, DOMAIN_TRADE, g.id, &spec.slot)?;
    match &existing {
        Some(a) if a.state == "reviewed" => return Ok(()),
        Some(_) if !rerun => return Ok(()),
        _ => {}
    }
    // A routine ledger set for this company wins outright: no review.
    if let Some(std) = g
        .company
        .as_deref()
        .and_then(|c| masters.routine.get(c))
        .and_then(|m| m.get(spec.field))
        .cloned()
    {
        let cands = masters.candidates(conn, spec, g.company.as_deref())?;
        let differs = resolve_current(spec, &cands).map(|c| !same(&c, &std)).unwrap_or(true);
        if differs {
            db::trades::set_slot_value(conn, g.id, &spec.slot, Some((&std.id, &std.name)))?;
        }
        return db::learn::upsert_assignment(
            conn,
            DOMAIN_TRADE,
            &SlotAssignment {
                entity_id: g.id,
                slot: spec.slot.clone(),
                field: spec.field.to_string(),
                label_id: Some(std.id.clone()),
                label_name: Some(std.name.clone()),
                state: "routine".into(),
                confidence: 1.0,
                suggestions: Vec::new(),
                reason: Some("routine ledger for this company".into()),
                updated_at: None,
            },
        );
    }
    let cands = masters.candidates(conn, spec, g.company.as_deref())?;
    let examples = history.field(conn, spec.field)?;
    let mut decision = learn::classify(&spec.query, &cands, examples, cfg);
    if spec.master != MasterKind::Company && g.company.as_deref().unwrap_or("").is_empty() {
        decision.reason = "choose the company first".into();
    }
    let current = resolve_current(spec, &cands);

    let (state, label) = match (&current, &decision.assigned) {
        (None, Some(a)) => {
            db::trades::set_slot_value(conn, g.id, &spec.slot, Some((&a.id, &a.name)))?;
            out.auto_assigned += 1;
            ("auto", Some(a.clone()))
        }
        (None, None) => {
            out.undecided += 1;
            ("suggested", None)
        }
        (Some(c), Some(a)) if same(c, &Candidate { id: a.id.clone(), name: a.name.clone() }) => {
            ("auto", Some(a.clone()))
        }
        (Some(_), Some(a)) => {
            out.conflicts += 1;
            ("conflict", Some(a.clone()))
        }
        (Some(_), None) => {
            out.undecided += 1;
            ("suggested", None)
        }
    };
    db::learn::upsert_assignment(
        conn,
        DOMAIN_TRADE,
        &SlotAssignment {
            entity_id: g.id,
            slot: spec.slot.clone(),
            field: spec.field.to_string(),
            label_id: label.as_ref().map(|l| l.id.clone()),
            label_name: label.as_ref().map(|l| l.name.clone()),
            state: state.into(),
            confidence: decision.confidence,
            suggestions: decision.suggestions,
            reason: Some(decision.reason),
            updated_at: None,
        },
    )
}

/// Run the classifier over stored trade groups (all active, unpushed ones when
/// `group_ids` is omitted). Without `rerun`, only groups never classified are
/// processed; with it, every non-reviewed slot is re-decided. An undecided
/// slot is left as-is (suggestions only); a confident verdict fills an empty
/// slot, and one that disagrees with a stored value is flagged as a conflict
/// rather than overwriting it.
#[tauri::command]
pub async fn classify_trade_groups(
    state: State<'_, AppState>,
    group_ids: Option<Vec<i64>>,
    rerun: bool,
) -> Result<TradeClassifyResult> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let ids: Vec<i64> = match group_ids {
        Some(ids) => ids,
        None => {
            let done: std::collections::HashSet<i64> =
                db::learn::classified_entities(conn, DOMAIN_TRADE)?.into_iter().collect();
            db::trades::list_groups(conn, false)?
                .into_iter()
                .filter(|g| g.tally_voucher_id.is_none())
                .map(|g| g.id)
                .filter(|id| rerun || !done.contains(id))
                .collect()
        }
    };
    let mut masters = Masters::load(conn)?;
    let mut history = History::default();
    let mut out = TradeClassifyResult::default();
    for id in ids {
        classify_group(conn, id, rerun, &mut masters, &mut history, &mut out)?;
    }
    Ok(out)
}

/// Every group's assignment slots with current values and verdicts, for the
/// auto-classify review screen (`group_ids` limits it).
#[tauri::command]
pub async fn trade_review_items(
    state: State<'_, AppState>,
    group_ids: Option<Vec<i64>>,
) -> Result<TradeReviewItems> {
    let guard = state.db.lock().unwrap();
    let Some(conn) = guard.as_ref() else {
        return Ok(TradeReviewItems { items: Vec::new(), learned_decisions: 0 });
    };
    let groups: Vec<TradeGroupRow> = match group_ids {
        Some(ids) => ids
            .into_iter()
            .filter_map(|id| db::trades::group_row(conn, id).transpose())
            .collect::<Result<_>>()?,
        None => db::trades::list_groups(conn, true)?,
    };
    let mut masters = Masters::load(conn)?;
    let mut items = Vec::with_capacity(groups.len());
    for g in &groups {
        items.push(review_item(conn, g, &mut masters)?);
    }
    Ok(TradeReviewItems { items, learned_decisions: db::learn::example_count(conn, DOMAIN_TRADE)? })
}

fn review_item(conn: &Connection, g: &TradeGroupRow, masters: &mut Masters) -> Result<TradeReviewItem> {
    let verdicts: HashMap<String, SlotAssignment> =
        db::learn::assignments(conn, DOMAIN_TRADE, Some(&[g.id]))?
            .into_iter()
            .map(|a| (a.slot.clone(), a))
            .collect();
    let mut out = Vec::new();
    for spec in slots(g) {
        let cands = masters.candidates(conn, &spec, g.company.as_deref())?;
        // Display the master's *current* Tally name (rename-proof by GUID).
        let current = resolve_current(&spec, &cands);
        let v = verdicts.get(&spec.slot);
        // A value changed outside the review flow (e.g. an advanced edit or a
        // stale verdict) no longer matches the auto-assignment: surface the
        // disagreement.
        let mut state = v.map(|v| v.state.clone());
        if let (Some("auto"), Some(v), Some(cur)) = (state.as_deref(), v, current.as_ref()) {
            if let (Some(id), Some(name)) = (&v.label_id, &v.label_name) {
                if !same(cur, &Candidate { id: id.clone(), name: name.clone() }) {
                    state = Some("conflict".into());
                }
            }
        }
        out.push(ReviewSlot {
            slot: spec.slot.clone(),
            field: spec.field.to_string(),
            master: spec.master.as_str().to_string(),
            label: spec.label.clone(),
            required: spec.required,
            current_id: current.as_ref().map(|c| c.id.clone()),
            current_name: current.map(|c| c.name),
            state,
            assigned_id: v.and_then(|v| v.label_id.clone()),
            assigned_name: v.and_then(|v| v.label_name.clone()),
            confidence: v.map(|v| v.confidence).unwrap_or(0.0),
            suggestions: v.map(|v| v.suggestions.clone()).unwrap_or_default(),
            reason: v.and_then(|v| v.reason.clone()),
            roles: spec.roles.iter().map(|r| r.to_string()).collect(),
        });
    }
    Ok(trades::classify::group_status(g, &out, !verdicts.is_empty()))
}

/// Apply the user's review decisions to a group and learn from them:
/// accepting an auto-assignment reinforces it, a chip click or an edit
/// reinforces the chosen master (and penalises an overridden auto-assignment).
/// A company change clears the old company's ledgers and re-classifies.
#[tauri::command]
pub async fn record_trade_decisions(
    state: State<'_, AppState>,
    group_id: i64,
    decisions: Vec<SlotDecision>,
) -> Result<TradeReviewItem> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let tx = conn.transaction()?;
    let mut masters = Masters::load(&tx)?;
    let mut history = History::default();

    let mut decisions = decisions;
    // Company first — the rest are chosen within it.
    decisions.sort_by_key(|d| d.slot != "company");
    let mut company_changed = false;
    let mut needs_classify = false;
    let source_ref = format!("tradeGroup:{group_id}");

    for d in &decisions {
        let g = db::trades::group_row(&tx, group_id)?
            .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
        let spec = slots(&g)
            .into_iter()
            .find(|s| s.slot == d.slot)
            .ok_or_else(|| Error::InvalidInput(format!("no slot {:?} on this group", d.slot)))?;
        let cands = masters.candidates(&tx, &spec, g.company.as_deref())?;
        let existing = db::learn::assignment(&tx, DOMAIN_TRADE, group_id, &spec.slot)?;
        let auto = existing
            .as_ref()
            .filter(|a| matches!(a.state.as_str(), "auto" | "conflict"))
            .and_then(|a| Some(Candidate { id: a.label_id.clone()?, name: a.label_name.clone()? }));
        let chosen = d.label_id.as_deref().filter(|s| !s.is_empty()).map(|id| {
            let name = d
                .label_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .or_else(|| cands.iter().find(|c| c.id == id).map(|c| c.name.clone()))
                .unwrap_or_else(|| id.to_string());
            Candidate { id: id.to_string(), name }
        });

        // Apply the value when it changes.
        let current = resolve_current(&spec, &cands);
        let changed = match (&current, &chosen) {
            (Some(a), Some(b)) => !same(a, b),
            (None, None) => false,
            _ => true,
        };
        if changed {
            db::trades::set_slot_value(
                &tx,
                group_id,
                &spec.slot,
                chosen.as_ref().map(|c| (c.id.as_str(), c.name.as_str())),
            )?;
            if spec.slot == "company" {
                db::trades::clear_company_bound(&tx, group_id)?;
                db::learn::clear_assignments(&tx, DOMAIN_TRADE, group_id)?;
                company_changed = true;
            }
        }

        // Learn.
        let label_company = company_of(&g, &spec);
        let mut applied: Vec<AppliedReward> = Vec::new();
        for (cand, outcome) in learn::rewards_for(auto.as_ref(), chosen.as_ref(), d.via_chip) {
            db::learn::record(
                &tx,
                DOMAIN_TRADE,
                spec.field,
                label_company.as_deref(),
                &spec.query.features,
                cand,
                outcome,
                Some(&source_ref),
            )?;
            applied.push(AppliedReward {
                label_id: cand.id.clone(),
                label_name: cand.name.clone(),
                company: label_company.clone(),
                weight: outcome.reward(),
            });
        }
        if chosen.is_none() {
            // A cleared slot isn't a decision to keep it empty — drop the
            // verdict so the classifier proposes again (now with any penalty).
            db::learn::clear_assignment(&tx, DOMAIN_TRADE, group_id, &spec.slot)?;
            needs_classify = true;
            continue;
        }
        db::learn::upsert_assignment(
            &tx,
            DOMAIN_TRADE,
            &SlotAssignment {
                entity_id: group_id,
                slot: spec.slot.clone(),
                field: spec.field.to_string(),
                label_id: chosen.as_ref().map(|c| c.id.clone()),
                label_name: chosen.as_ref().map(|c| c.name.clone()),
                state: "reviewed".into(),
                confidence: existing.as_ref().map(|a| a.confidence).unwrap_or(1.0),
                suggestions: existing.map(|a| a.suggestions).unwrap_or_default(),
                reason: Some(if d.via_chip { "chosen from suggestions" } else { "decided by you" }.into()),
                updated_at: None,
            },
        )?;
        db::learn::set_slot_rewards(&tx, DOMAIN_TRADE, group_id, &spec.slot, &spec.query.features, &applied)?;
    }

    if company_changed || needs_classify {
        // The new company's slots get fresh verdicts (reviewed ones — e.g.
        // ledgers chosen in this same batch — are kept).
        let mut out = TradeClassifyResult::default();
        classify_group(&tx, group_id, true, &mut masters, &mut history, &mut out)?;
    }
    let g = db::trades::group_row(&tx, group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
    let item = review_item(&tx, &g, &mut masters)?;
    tx.commit()?;
    Ok(item)
}

/// Remove the "reviewed" mark from slots (all reviewed slots of the group when
/// `slots` is empty): the rewards their decisions taught are reversed, the
/// verdicts dropped, and the slots re-classified (stored values are kept, so
/// they come back as auto / disagreement / unverified).
#[tauri::command]
pub async fn unreview_trade_slots(
    state: State<'_, AppState>,
    group_id: i64,
    slots: Vec<String>,
) -> Result<TradeReviewItem> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let tx = conn.transaction()?;
    let g = db::trades::group_row(&tx, group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
    if g.deleted || g.tally_voucher_id.is_some() {
        return Err(Error::InvalidInput("this trade group is read-only".into()));
    }
    unreview(&tx, group_id, &slots)?;
    let mut masters = Masters::load(&tx)?;
    let mut history = History::default();
    let mut out = TradeClassifyResult::default();
    classify_group(&tx, group_id, true, &mut masters, &mut history, &mut out)?;
    let g = db::trades::group_row(&tx, group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))?;
    let item = review_item(&tx, &g, &mut masters)?;
    tx.commit()?;
    Ok(item)
}

/// Reverse and drop the reviewed verdicts of `slots` (all reviewed when empty).
fn unreview(conn: &Connection, group_id: i64, slots: &[String]) -> Result<()> {
    let reviewed: Vec<SlotAssignment> = db::learn::assignments(conn, DOMAIN_TRADE, Some(&[group_id]))?
        .into_iter()
        .filter(|a| a.state == "reviewed" && (slots.is_empty() || slots.contains(&a.slot)))
        .collect();
    for a in reviewed {
        if let Some((ctx, rewards)) = db::learn::slot_rewards(conn, DOMAIN_TRADE, group_id, &a.slot)? {
            for r in rewards {
                db::learn::record_delta(
                    conn,
                    DOMAIN_TRADE,
                    &a.field,
                    r.company.as_deref(),
                    &ctx,
                    &Candidate { id: r.label_id, name: r.label_name },
                    -r.weight,
                    "undone",
                    Some(&format!("tradeGroup:{group_id}")),
                )?;
            }
        }
        db::learn::clear_assignment(conn, DOMAIN_TRADE, group_id, &a.slot)?;
    }
    Ok(())
}

/// A company's routine ledgers (every routine field, set or not).
#[tauri::command]
pub async fn trade_routine_ledgers(
    state: State<'_, AppState>,
    company: String,
) -> Result<Vec<RoutineLedger>> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let routine = load_routine(conn)?;
    let set = routine.get(&company);
    Ok(ROUTINE_FIELDS
        .iter()
        .map(|(field, label)| {
            let l = set.and_then(|m| m.get(*field));
            RoutineLedger {
                field: field.to_string(),
                label: label.to_string(),
                ledger_id: l.map(|c| c.id.clone()),
                ledger_name: l.map(|c| c.name.clone()),
                roles: trades::classify::routine_roles(field).iter().map(|r| r.to_string()).collect(),
            }
        })
        .collect())
}

/// Set (or clear, with `ledger_id: None`) a company's routine ledger for a
/// field and apply it to that company's unpushed groups (reviewed slots are
/// left alone). Clearing returns those slots to normal classification.
/// Returns the number of groups re-evaluated.
#[tauri::command]
pub async fn set_trade_routine_ledger(
    state: State<'_, AppState>,
    company: String,
    field: String,
    ledger_id: Option<String>,
    ledger_name: Option<String>,
) -> Result<usize> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let tx = conn.transaction()?;
    let touched = apply_routine(&tx, &company, &field, ledger_id, ledger_name)?;
    tx.commit()?;
    Ok(touched)
}

fn apply_routine(
    conn: &Connection,
    company: &str,
    field: &str,
    ledger_id: Option<String>,
    ledger_name: Option<String>,
) -> Result<usize> {
    if !is_routine_field(field) {
        return Err(Error::InvalidInput(format!("{field:?} is not a routine ledger field")));
    }
    if company.trim().is_empty() {
        return Err(Error::InvalidInput("choose a company".into()));
    }
    let mut routine = load_routine(conn)?;
    let entry = routine.entry(company.to_string()).or_default();
    match ledger_id.filter(|s| !s.is_empty()) {
        Some(id) => {
            let name = ledger_name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.clone());
            entry.insert(field.to_string(), Candidate { id, name });
        }
        None => {
            entry.remove(field);
        }
    }
    db::store::set_setting(conn, ROUTINE_SETTING_KEY, &serde_json::to_string(&routine).unwrap_or_default())?;

    // Re-evaluate this field on the company's unpushed groups: drop
    // non-reviewed verdicts for it, then classify (routine applies first).
    let mut touched = 0;
    let mut masters = Masters::load(conn)?;
    let mut history = History::default();
    for g in db::trades::list_groups(conn, false)? {
        if g.tally_voucher_id.is_some() || g.company.as_deref() != Some(company) {
            continue;
        }
        // Corporate-action groups skip the learner: write the standard in.
        if trades::classify::is_corporate_action_source(&g) {
            let value = routine.get(company).and_then(|m| m.get(field));
            let mut hit = false;
            for spec in slots(&g).iter().filter(|s| s.field == field) {
                db::trades::set_slot_value(conn, g.id, &spec.slot, value.map(|c| (c.id.as_str(), c.name.as_str())))?;
                hit = true;
            }
            touched += hit as usize;
            continue;
        }
        let mut hit = false;
        for spec in slots(&g).iter().filter(|s| s.field == field) {
            let a = db::learn::assignment(conn, DOMAIN_TRADE, g.id, &spec.slot)?;
            if a.as_ref().is_some_and(|a| a.state == "reviewed") {
                continue;
            }
            db::learn::clear_assignment(conn, DOMAIN_TRADE, g.id, &spec.slot)?;
            hit = true;
        }
        if hit {
            let mut out = TradeClassifyResult::default();
            classify_group(conn, g.id, false, &mut masters, &mut history, &mut out)?;
            touched += 1;
        }
    }
    Ok(touched)
}

/// Set a group's narration; blank restores the auto-filled one.
#[tauri::command]
pub async fn set_trade_narration(
    state: State<'_, AppState>,
    group_id: i64,
    narration: Option<String>,
) -> Result<TradeGroupRow> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::set_narration(conn, group_id, narration.as_deref())?;
    db::trades::group_row(conn, group_id)?.ok_or_else(|| Error::InvalidInput("trade group not found".into()))
}

/// Set one charge's deductible-from-capital-gains flag explicitly.
#[tauri::command]
pub async fn set_trade_charge_deductible(
    state: State<'_, AppState>,
    group_id: i64,
    charge_id: i64,
    deductible: bool,
) -> Result<TradeGroupRow> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::set_charge_deductible(conn, group_id, charge_id, deductible)?;
    db::trades::group_row(conn, group_id)?.ok_or_else(|| Error::InvalidInput("trade group not found".into()))
}

/// The per-kind deductible defaults (global — a tax rule, not per company).
#[tauri::command]
pub async fn trade_deductible_defaults(state: State<'_, AppState>) -> Result<Vec<DeductibleDefault>> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let overrides = db::trades::deductible_overrides(conn)?;
    Ok(trades::classify::CHARGE_KINDS
        .iter()
        .map(|(kind, label)| {
            let builtin = trades::charge_deductible_default(kind);
            let deductible = overrides.get(*kind).copied().unwrap_or(builtin);
            DeductibleDefault {
                kind: kind.to_string(),
                label: label.to_string(),
                deductible,
                customised: deductible != builtin,
            }
        })
        .collect())
}

/// Set (or reset, with `None`) a kind's deductible default; applies to every
/// unpushed charge of that kind not set explicitly. Returns charges changed.
#[tauri::command]
pub async fn set_trade_deductible_default(
    state: State<'_, AppState>,
    kind: String,
    deductible: Option<bool>,
) -> Result<usize> {
    if !trades::classify::CHARGE_KINDS.iter().any(|(k, _)| *k == kind) {
        return Err(Error::InvalidInput(format!("unknown charge kind {kind:?}")));
    }
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::set_deductible_default(conn, &kind, deductible)
}

/// Advanced edit (values + lines + charges) after the UI's critical warning.
/// The parsed structure changed, so the group's verdicts are dropped and it is
/// re-classified.
#[tauri::command]
pub async fn save_trade_advanced_edit(
    state: State<'_, AppState>,
    edit: TradeAdvancedEdit,
) -> Result<TradeGroupRow> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::apply_advanced_edit(conn, &edit)?;
    db::learn::clear_assignments(conn, DOMAIN_TRADE, edit.group_id)?;
    let mut masters = Masters::load(conn)?;
    let mut history = History::default();
    let mut out = TradeClassifyResult::default();
    classify_group(conn, edit.group_id, true, &mut masters, &mut history, &mut out)?;
    db::trades::group_row(conn, edit.group_id)?
        .ok_or_else(|| Error::InvalidInput("trade group not found".into()))
}

/// Whether the original document behind a group was kept.
#[tauri::command]
pub async fn trade_source_info(state: State<'_, AppState>, group_id: i64) -> Result<TradeSourceInfo> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    db::trades::source_info(conn, group_id)
}

/// The original document's bytes (raw — arrives as an ArrayBuffer).
#[tauri::command]
pub async fn trade_source(state: State<'_, AppState>, group_id: i64) -> Result<tauri::ipc::Response> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    Ok(tauri::ipc::Response::new(db::trades::source_bytes(conn, group_id)?))
}

/// Attach the original document to an import saved before documents were
/// kept. The file must be byte-identical to the one imported (SHA-256).
#[tauri::command]
pub async fn attach_trade_source(
    state: State<'_, AppState>,
    group_id: i64,
    path: String,
) -> Result<TradeSourceInfo> {
    let bytes = std::fs::read(&path)?;
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let (import_id, _, hash) = db::trades::group_import(conn, group_id)?;
    if hex_sha256(&bytes) != hash {
        return Err(Error::InvalidInput(
            "that file is not the one this trade group was imported from (contents differ)".into(),
        ));
    }
    db::trades::store_source(conn, import_id, &ext_of(&path), &bytes)?;
    db::trades::source_info(conn, group_id)
}

fn ext_of(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TallyLedger, TradeCharge, TradeLine};
    use crate::trades::ParsedTradeGroup;

    fn setup() -> Connection {
        let mut conn = crate::db::open_in_memory().unwrap();
        db::cache::upsert_companies(
            &conn,
            &[crate::models::TallyCompany { name: "Navin Hasmukhlal Desai".into(), guid: Some("co1".into()) }],
        )
        .unwrap();
        let led = |guid: &str, name: &str| TallyLedger {
            guid: guid.into(),
            name: name.into(),
            parent: None,
            is_bank: false,
            is_cash: false,
            is_od: false,
            roles: vec![],
            bank_account_no: None,
            opening_balance: None,
            closing_balance: None,
            link_group: None,
            linked_company: None,
            linked_ledger: None,
        };
        db::cache::upsert_ledgers(
            &conn,
            "Navin Hasmukhlal Desai",
            &[
                led("co1-1", "Broker - NJ India Invest"),
                led("co1-2", "Broker - NJ Wealth"),
                led("co1-3", "Shares"),
                led("co1-4", "Exps - (Trading) STT"),
                led("co1-5", "Exps - (Trading) Brokerage"),
            ],
        )
        .unwrap();
        let group = ParsedTradeGroup {
            investor: "Navin Hasmukhlal Desai".into(),
            demat: Some("1208160000123456".into()),
            trade_date: "2024-10-16".parse().unwrap(),
            contract_no: None,
            trades: vec![TradeLine {
                id: 0,
                isin: Some("INE062A01020".into()),
                symbol: "SBIN".into(),
                security_name: None,
                action: "buy".into(),
                corporate_action: None,
                quantity: 1,
                rate: 8_000_000,
                amount: 80_000,
                exchange: None,
                order_no: None,
                trade_ref: None,
                stock_item: "SBIN".into(),
                dedupe_key: String::new(),
            }],
            charges: vec![TradeCharge {
                id: 0,
                kind: "stt".into(),
                name: "STT".into(),
                amount: 80,
                ledger_guid: None,
                ledger_name: None,
                deductible: false,
                split_method: "proportional".into(),
                split_custom: None,
            }],
            net_obligation: None,
            obligation: None,
        };
        for (i, date) in ["2024-10-16", "2024-10-17"].iter().enumerate() {
            let mut g = group.clone();
            g.trade_date = date.parse().unwrap();
            db::trades::save_file(
                &mut conn,
                &db::trades::NewTradeFile {
                    file_name: format!("{i}.pdf"),
                    file_hash: format!("h{i}"),
                    broker: "nj".into(),
                    groups: vec![g],
                    ai_corrected: false,
                    overwrite_reason: None,
                    source: None,
                },
            )
            .unwrap();
        }
        conn
    }

    fn run(conn: &Connection, id: i64, rerun: bool) -> TradeClassifyResult {
        let mut out = TradeClassifyResult::default();
        classify_group(conn, id, rerun, &mut Masters::load(conn).unwrap(), &mut History::default(), &mut out)
            .unwrap();
        out
    }

    #[test]
    fn classify_then_learn_from_a_chip_click() {
        let conn = setup();
        let ids: Vec<i64> = db::trades::list_groups(&conn, false).unwrap().iter().map(|g| g.id).rev().collect();
        let (first, second) = (ids[0], ids[1]);

        run(&conn, first, false);
        let g = db::trades::group_row(&conn, first).unwrap().unwrap();
        // Unambiguous slots were filled…
        assert_eq!(g.company.as_deref(), Some("Navin Hasmukhlal Desai"));
        assert_eq!(g.shares_ledger_guid.as_deref(), Some("co1-3"));
        assert_eq!(g.charges[0].ledger_guid.as_deref(), Some("co1-4"));
        // …but the two overlapping NJ broker ledgers were not guessed.
        assert!(g.broker_ledger_guid.is_none());
        let a = db::learn::assignment(&conn, DOMAIN_TRADE, first, "brokerLedger").unwrap().unwrap();
        assert_eq!(a.state, "suggested");
        assert_eq!(a.suggestions.len(), 2);

        // The user clicks the "NJ Wealth" chip on the first group (via the
        // same code path the command uses).
        let spec = slots(&g).into_iter().find(|s| s.slot == "brokerLedger").unwrap();
        let chosen = Candidate { id: "co1-2".into(), name: "Broker - NJ Wealth".into() };
        db::trades::set_slot_value(&conn, first, "brokerLedger", Some(("co1-2", "Broker - NJ Wealth"))).unwrap();
        for (c, o) in learn::rewards_for(None, Some(&chosen), true) {
            db::learn::record(&conn, DOMAIN_TRADE, spec.field, g.company.as_deref(), &spec.query.features, c, o, None)
                .unwrap();
        }

        // The next contract note from the same demat is now decided.
        run(&conn, second, false);
        let g2 = db::trades::group_row(&conn, second).unwrap().unwrap();
        assert_eq!(g2.broker_ledger_guid.as_deref(), Some("co1-2"));
        assert_eq!(
            db::learn::assignment(&conn, DOMAIN_TRADE, second, "brokerLedger").unwrap().unwrap().state,
            "auto"
        );
    }

    #[test]
    fn routine_ledgers_apply_without_review_and_undo_reverses_learning() {
        let conn = setup();
        let id = db::trades::list_groups(&conn, false).unwrap()[0].id;
        run(&conn, id, false);
        // A routine Shares ledger (here deliberately not the name match).
        apply_routine(&conn, "Navin Hasmukhlal Desai", "sharesLedger", Some("co1-5".into()), Some("Exps - (Trading) Brokerage".into()))
            .unwrap();
        let g = db::trades::group_row(&conn, id).unwrap().unwrap();
        assert_eq!(g.shares_ledger_guid.as_deref(), Some("co1-5"));
        let a = db::learn::assignment(&conn, DOMAIN_TRADE, id, "sharesLedger").unwrap().unwrap();
        assert_eq!(a.state, "routine");
        let item = review_item(&conn, &g, &mut Masters::load(&conn).unwrap()).unwrap();
        assert!(!item.slots.iter().any(|s| s.slot == "sharesLedger" && slotish_pending(s)));
        assert!(item.to_review + item.to_assign > 0, "other slots still pending");
        // Clearing the routine returns it to normal classification.
        apply_routine(&conn, "Navin Hasmukhlal Desai", "sharesLedger", None, None).unwrap();
        let a = db::learn::assignment(&conn, DOMAIN_TRADE, id, "sharesLedger").unwrap().unwrap();
        assert_ne!(a.state, "routine");
        assert!(apply_routine(&conn, "Navin Hasmukhlal Desai", "brokerLedger", None, None).is_err());

        // Review a chip choice with its rewards recorded, then undo it.
        let g = db::trades::group_row(&conn, id).unwrap().unwrap();
        let spec = slots(&g).into_iter().find(|s| s.slot == "brokerLedger").unwrap();
        let chosen = Candidate { id: "co1-2".into(), name: "Broker - NJ Wealth".into() };
        db::learn::record(&conn, DOMAIN_TRADE, spec.field, g.company.as_deref(), &spec.query.features, &chosen, learn::Outcome::Suggestion, None)
            .unwrap();
        db::learn::upsert_assignment(&conn, DOMAIN_TRADE, &SlotAssignment {
            entity_id: id,
            slot: "brokerLedger".into(),
            field: "brokerLedger".into(),
            label_id: Some("co1-2".into()),
            label_name: Some("Broker - NJ Wealth".into()),
            state: "reviewed".into(),
            confidence: 1.0,
            suggestions: vec![],
            reason: None,
            updated_at: None,
        })
        .unwrap();
        db::learn::set_slot_rewards(&conn, DOMAIN_TRADE, id, "brokerLedger", &spec.query.features, &[AppliedReward {
            label_id: "co1-2".into(),
            label_name: "Broker - NJ Wealth".into(),
            company: g.company.clone(),
            weight: 1.0,
        }])
        .unwrap();
        assert_eq!(db::learn::examples(&conn, DOMAIN_TRADE, "brokerLedger").unwrap().len(), 1);
        unreview(&conn, id, &[]).unwrap();
        assert!(db::learn::examples(&conn, DOMAIN_TRADE, "brokerLedger").unwrap().is_empty(), "reward reversed");
        assert!(db::learn::assignment(&conn, DOMAIN_TRADE, id, "brokerLedger").unwrap().is_none());
    }

    fn slotish_pending(s: &crate::models::ReviewSlot) -> bool {
        matches!(s.state.as_deref(), Some("auto" | "suggested" | "conflict"))
    }

    #[test]
    fn a_disagreeing_stored_value_is_flagged_not_overwritten() {
        let conn = setup();
        let id = db::trades::list_groups(&conn, false).unwrap()[0].id;
        db::trades::set_slot_value(&conn, id, "company", Some(("co1", "Navin Hasmukhlal Desai"))).unwrap();
        db::trades::set_slot_value(&conn, id, "sharesLedger", Some(("co1-5", "Exps - (Trading) Brokerage")))
            .unwrap();
        run(&conn, id, false);
        let g = db::trades::group_row(&conn, id).unwrap().unwrap();
        assert_eq!(g.shares_ledger_guid.as_deref(), Some("co1-5"), "kept");
        let a = db::learn::assignment(&conn, DOMAIN_TRADE, id, "sharesLedger").unwrap().unwrap();
        assert_eq!(a.state, "conflict");
        assert_eq!(a.label_id.as_deref(), Some("co1-3"));

        // Reviewed slots survive a rerun.
        db::learn::mark_reviewed(&conn, DOMAIN_TRADE, id, "sharesLedger").unwrap();
        run(&conn, id, true);
        assert_eq!(
            db::learn::assignment(&conn, DOMAIN_TRADE, id, "sharesLedger").unwrap().unwrap().state,
            "reviewed"
        );
    }
}
