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

use crate::daybook::classify::{self as dc, EntryFacts, Master, SlotDef, Under, DOMAIN};
use crate::daybook::narration::{self, Fields};
use crate::daybook::seed;
use crate::db::{self, daybook as dbd, learn::AppliedReward, store};
use crate::error::{Error, Result};
use crate::learn::{self, Candidate, Config, Example, Scored};
use crate::models::{
    BankBulkAction, BankBulkResult, BankBulkSkip, BankEntryReview, BankReviewItem, BankReviewPage,
    BankTypeOptions, EntryQuery, LedgerEntryRow, NarrationSegment, ReviewSlot, SeedImportReport, SeedInfo,
    SimilarDecision, SimilarSource, SlotAssignment, SlotDecision, SlotNeighbours, SlotOptions, StatusCount,
    TradeClassifyResult,
};
use crate::state::AppState;

fn with_db<T>(state: &State<'_, AppState>, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let mut guard = state.db.lock().unwrap();
    let conn = guard
        .as_mut()
        .ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    f(conn)
}

// --- Per-call caches ----------------------------------------------------------

#[derive(Default)]
struct Cache {
    company_names: Option<HashMap<String, String>>,
    /// company → (external ledgers, cash ledgers)
    ledgers: HashMap<String, (Vec<Candidate>, Vec<Candidate>)>,
    history: HashMap<&'static str, Vec<Example>>,
}

impl Cache {
    fn company_name(&mut self, conn: &Connection, guid: &str) -> Result<String> {
        if self.company_names.is_none() {
            let (cs, _) = db::cache::read_companies(conn)?;
            self.company_names = Some(cs.into_iter().map(|c| (c.guid, c.name)).collect());
        }
        Ok(self.company_names.as_ref().unwrap().get(guid).cloned().unwrap_or_else(|| guid.to_string()))
    }

    fn ledgers(&mut self, conn: &Connection, company: &str) -> Result<&(Vec<Candidate>, Vec<Candidate>)> {
        if !self.ledgers.contains_key(company) {
            let (all, _) = db::cache::read_ledgers(conn, company, false)?;
            let cand = |l: &crate::models::TallyLedger| Candidate { id: l.guid.clone(), name: l.name.clone() };
            // External = everything but banks, cash and linkable (loan / add-on)
            // ledgers — the only valid counterpart of a normal entry.
            let external = all.iter().filter(|l| !l.is_bank && !l.is_cash && l.link_group.is_none()).map(cand).collect();
            let cash = all.iter().filter(|l| l.is_cash).map(cand).collect();
            self.ledgers.insert(company.to_string(), (external, cash));
        }
        Ok(&self.ledgers[company])
    }

    fn history(&mut self, conn: &Connection, field: &'static str) -> Result<&[Example]> {
        if !self.history.contains_key(field) {
            self.history.insert(field, db::learn::examples(conn, DOMAIN, field)?);
        }
        Ok(&self.history[field])
    }
}

/// A stored entry with everything the classifier needs.
struct Loaded {
    row: LedgerEntryRow,
    facts: EntryFacts,
    ctx: dc::Context,
    fields: Fields,
}

fn load(conn: &Connection, id: i64) -> Result<Loaded> {
    let row = store::get_entry(conn, id)?.ok_or_else(|| Error::InvalidInput("entry not found".into()))?;
    let facts = dbd::facts(conn, &row)?;
    let ctx = dbd::context(conn, &row)?;
    let fields = dbd::narration_fields(conn, id, &ctx)?;
    Ok(Loaded { row, facts, ctx, fields })
}

fn read_only(l: &Loaded) -> bool {
    l.facts.deleted || l.facts.pushed || l.facts.is_mirror
}

// --- Options ------------------------------------------------------------------

/// What a dependent slot is decided under: the type, the cross-posted
/// company, the opposite entry's company.
#[derive(Clone, Default)]
struct Scope {
    kind: String,
    target_company: Option<String>,
    opposite_company: Option<String>,
}

impl Scope {
    fn of(f: &EntryFacts) -> Self {
        Scope { kind: f.kind.clone(), target_company: f.mirror_company.clone(), opposite_company: None }
    }
    fn under(&self) -> Under<'_> {
        Under { kind: &self.kind, target_company: self.target_company.as_deref() }
    }
}

/// Candidate templates for the narration slot: `(template id, segments)`.
fn narration_templates(conn: &Connection, cache: &mut Cache, l: &Loaded) -> Result<Vec<(String, Vec<NarrationSegment>)>> {
    let mut out: Vec<(String, Vec<NarrationSegment>)> = vec![(narration::STATEMENT_TEMPLATE.into(), Vec::new())];
    if l.fields.get("comment").is_some_and(|c| !c.trim().is_empty()) {
        let t = vec![NarrationSegment { text: None, field: Some("comment".into()) }];
        out.push((narration::template_id(&t), t));
    }
    for ex in cache.history(conn, "narration")? {
        if out.iter().any(|(id, _)| *id == ex.label_id) {
            continue;
        }
        if let Ok(t) = serde_json::from_str::<Vec<NarrationSegment>>(&ex.label_name) {
            out.push((ex.label_id.clone(), t));
        }
    }
    Ok(out)
}

/// A link's display: "Loan – B (in A) ↔ Company B".
fn link_name(conn: &Connection, cache: &mut Cache, l: &dbd::LinkOption) -> Result<String> {
    let kind = if l.kind == "addonCard" { "add-on card" } else { "family loan" };
    Ok(format!("{} ↔ {} · {} ({kind})", l.own_name, cache.company_name(conn, &l.other_company)?, l.other_name))
}

fn entry_ref_name(r: &crate::models::EntryRef) -> String {
    let tail = r.account_tail.as_deref().map(|t| format!(" ••{t}")).unwrap_or_default();
    format!(
        "{}{tail} · {} · ₹{}.{:02} {}",
        r.ledger_name,
        r.entry_date.format("%d-%b-%Y"),
        r.amount / 100,
        r.amount % 100,
        if r.direction == "cr" { "Cr" } else { "Dr" }
    )
}

/// The options of one slot (display names; ids as the slot stores them).
fn options(conn: &Connection, cache: &mut Cache, l: &Loaded, def: &SlotDef, scope: &Scope) -> Result<Vec<Candidate>> {
    let company = l.facts.company.clone();
    Ok(match def.master {
        Master::Type => {
            let feas = dbd::feasibility(conn, &l.row)?;
            dc::feasible_types(&l.facts.kind, &feas)
                .into_iter()
                .map(|t| Candidate { id: t.into(), name: dc::type_label(t).into() })
                .collect()
        }
        Master::Ledger => {
            let (ext, cash) = cache.ledgers(conn, &company)?;
            if def.field == "cashLedger" { cash.clone() } else { ext.clone() }
        }
        Master::TargetLedger => match &scope.target_company {
            Some(t) => cache.ledgers(conn, t)?.0.clone(),
            None => Vec::new(),
        },
        Master::Company => {
            let mut seen: Vec<String> = Vec::new();
            for link in dbd::links_for(conn, &company, None)? {
                if !seen.contains(&link.other_company) {
                    seen.push(link.other_company);
                }
            }
            let mut out = Vec::new();
            for c in seen {
                out.push(Candidate { name: cache.company_name(conn, &c)?, id: c });
            }
            out
        }
        Master::Link => {
            let other = if def.field == "transferPair" {
                scope.opposite_company.clone().or_else(|| partner_company(l))
            } else {
                scope.target_company.clone()
            };
            let Some(other) = other else { return Ok(Vec::new()) };
            let mut out = Vec::new();
            for link in dbd::links_for(conn, &company, Some(&other))? {
                out.push(Candidate { name: link_name(conn, cache, &link)?, id: link.own_guid });
            }
            out
        }
        Master::Entry => {
            if scope.kind == "cashContra" {
                vec![Candidate { id: "confirm".into(), name: "Confirm as a cash withdrawal / deposit".into() }]
            } else {
                let kind = if scope.kind == "contra" { "contra" } else { "fundTransfer" };
                // A potential entry is itself not "convertible", so look its
                // candidates up as the normal entry it would be.
                store::transfer_candidates(conn, l.row.id, kind)
                    .unwrap_or_default()
                    .iter()
                    .map(|r| Candidate { id: r.id.to_string(), name: entry_ref_name(r) })
                    .collect()
            }
        }
        Master::Narration => {
            let mut out: Vec<Candidate> = Vec::new();
            for (_, t) in narration_templates(conn, cache, l)? {
                if let Some(text) = narration::render(&t, &l.fields) {
                    let c = narration_candidate(&text, &l.row);
                    if !out.iter().any(|o| o.id == c.id) {
                        out.push(c);
                    }
                }
            }
            out
        }
    })
}

/// The company of a linked transfer's partner.
fn partner_company(l: &Loaded) -> Option<String> {
    l.row.fund_transfer_partner.as_ref().map(|p| p.company.clone())
}

/// A narration value as a candidate (id = `daybook::classify::narration_value_id`).
fn narration_candidate(text: &str, row: &LedgerEntryRow) -> Candidate {
    let t = text.trim();
    Candidate {
        id: dc::narration_value_id(t),
        name: if t.is_empty() {
            format!("(statement) {}", row.statement_narration.as_deref().unwrap_or(""))
        } else {
            t.to_string()
        },
    }
}

// --- Deciding a slot ----------------------------------------------------------

struct Verdict {
    assigned: Option<Candidate>,
    suggestions: Vec<Scored>,
    confidence: f32,
    reason: String,
}

fn scored(c: &Candidate, score: f32) -> Scored {
    Scored { id: c.id.clone(), name: c.name.clone(), score, history: 0.0, name_match: 0.0, neighbours: 0 }
}

fn learned_field(field: &str) -> &'static str {
    match field {
        "type" => "type",
        "counterLedger" => "counterLedger",
        "cashLedger" => "cashLedger",
        "transferPair" => "transferPair",
        "crossPostCompany" => "crossPostCompany",
        "crossPostPair" => "crossPostPair",
        "crossPostHead" => "crossPostHead",
        "narration" => "narration",
        _ => "opposite",
    }
}

fn decide(conn: &Connection, cache: &mut Cache, l: &Loaded, def: &SlotDef, scope: &Scope) -> Result<(Verdict, Vec<Candidate>)> {
    let opts = options(conn, cache, l, def, scope)?;
    let field = learned_field(def.field);
    let v = match def.master {
        Master::Entry => Verdict {
            assigned: None,
            suggestions: opts.iter().map(|c| scored(c, 1.0)).collect(),
            confidence: if opts.len() == 1 { 1.0 } else { 0.0 },
            reason: match opts.len() {
                0 => "no opposite entry yet — import the other statement, or convert to regular".into(),
                1 => "one matching opposite entry (same date and amount)".into(),
                n => format!("{n} possible opposite entries — choose one"),
            },
        },
        Master::Narration => {
            // Templates are the labels; each renders to a value for this entry.
            let templates = narration_templates(conn, cache, l)?;
            let cands: Vec<Candidate> = templates
                .iter()
                .map(|(id, t)| Candidate { id: id.clone(), name: serde_json::to_string(t).unwrap_or_default() })
                .collect();
            let q = dc::query(field, &l.ctx, &scope.under());
            let examples = cache.history(conn, field)?.to_vec();
            let d = learn::classify(&q, &cands, &examples, &Config { name_weight: 0.0, ..Config::default() });
            let value_of = |tid: &str| -> Option<Candidate> {
                let (_, t) = templates.iter().find(|(id, _)| id == tid)?;
                narration::render(t, &l.fields).map(|text| narration_candidate(&text, &l.row))
            };
            let mut suggestions: Vec<Scored> = Vec::new();
            for s in &d.suggestions {
                if let Some(c) = value_of(&s.id) {
                    if !suggestions.iter().any(|x| x.id == c.id) {
                        suggestions.push(Scored { id: c.id, name: c.name, ..s.clone() });
                    }
                }
            }
            // The baseline choices are always offered.
            for c in &opts {
                if suggestions.len() >= 5 {
                    break;
                }
                if !suggestions.iter().any(|x| x.id == c.id) && (c.id == narration::STATEMENT_TEMPLATE || c.name.trim().len() < 120) {
                    suggestions.push(scored(c, 0.0));
                }
            }
            Verdict {
                assigned: d.assigned.as_ref().and_then(|a| value_of(&a.id)),
                suggestions,
                confidence: d.confidence,
                reason: d.reason,
            }
        }
        _ => {
            let cfg = if def.master == Master::Type { dc::type_config() } else { Config::default() };
            let under = if def.master == Master::Type { Under::default() } else { scope.under() };
            let q = dc::query(field, &l.ctx, &under);
            let examples = cache.history(conn, field)?.to_vec();
            let mut d = learn::classify(&q, &opts, &examples, &cfg);
            // The phone said this was paid on behalf of another company: the
            // user's own statement, so cross-posting is proposed at once
            // (still only applied through `convert_bank_entry` on accept).
            if def.master == Master::Type {
                let feas = dbd::feasibility(conn, &l.row)?;
                let feasible = dc::feasible_types(&l.facts.kind, &feas);
                let linked: Vec<String> =
                    dbd::links_for(conn, &l.facts.company, None)?.into_iter().map(|k| k.other_company).collect();
                if let Some(target) = dc::direct_cross_post(&l.ctx, &l.facts.kind, &feasible, &linked) {
                    let name = cache.company_name(conn, &target)?;
                    let pick = opts.iter().find(|o| o.id == "crossPosting").cloned();
                    if let Some(c) = pick {
                        let top = scored(&c, 1.0);
                        d.suggestions.retain(|s| s.id != c.id);
                        d.suggestions.insert(0, top.clone());
                        d.assigned = Some(top);
                        d.confidence = 0.9;
                        d.reason = format!("the phone says this was paid on behalf of {name}");
                    }
                }
            } else if def.field == "crossPostCompany" {
                if let Some(target) = l.ctx.on_behalf_of_other() {
                    if let Some(c) = opts.iter().find(|o| o.id == target) {
                        let top = scored(c, 1.0);
                        d.suggestions.retain(|s| s.id != c.id);
                        d.suggestions.insert(0, top.clone());
                        d.assigned = Some(top);
                        d.confidence = 0.9;
                        d.reason = "the phone says this was paid on behalf of this company".into();
                    }
                }
            }
            // A slot with a single possible value (one linked pair, one cash
            // ledger) proposes it — still to be accepted.
            if d.assigned.is_none() && opts.len() == 1 && def.master != Master::Type {
                let only = scored(&opts[0], 1.0);
                if d.suggestions.is_empty() {
                    d.suggestions.push(only.clone());
                }
                d.assigned = Some(only);
                d.confidence = 1.0;
                d.reason = "the only option".into();
            }
            Verdict {
                assigned: d.assigned.map(|a| Candidate { id: a.id, name: a.name }),
                suggestions: d.suggestions,
                confidence: d.confidence,
                reason: d.reason,
            }
        }
    };
    Ok((v, opts))
}

/// Write a slot's value into the entry through the Day Book's store mutators.
fn apply(conn: &Connection, l: &Loaded, def: &SlotDef, value: Option<&Candidate>) -> Result<()> {
    let id = l.row.id;
    match def.field {
        "counterLedger" | "cashLedger" => match value {
            Some(v) => store::set_counterpart(conn, id, &v.id, &v.name),
            None => store::clear_counterpart(conn, id),
        },
        "transferPair" | "crossPostPair" => {
            let v = value.ok_or_else(|| Error::InvalidInput("a linked pair is required".into()))?;
            let link = dbd::links_for(conn, &l.facts.company, None)?
                .into_iter()
                .find(|x| x.own_guid == v.id)
                .ok_or_else(|| Error::InvalidInput("that ledger is not on an intercompany link".into()))?;
            store::set_transfer_pair(conn, id, link.link_id)
        }
        "crossPostHead" => {
            let v = value.ok_or_else(|| Error::InvalidInput("a ledger is required".into()))?;
            let mirror = l
                .row
                .cross_post_partner
                .as_ref()
                .ok_or_else(|| Error::InvalidInput("the cross-posting has no mirror entry".into()))?;
            store::set_counterpart(conn, mirror.id, &v.id, &v.name)
        }
        "narration" => {
            let text = match value.map(|v| v.id.as_str()) {
                None | Some(narration::STATEMENT_TEMPLATE) => String::new(),
                Some(id) => id.strip_prefix("n:").unwrap_or(id).to_string(),
            };
            store::set_narration(conn, id, &text)
        }
        "crossPostCompany" => Err(Error::InvalidInput(
            "to cross-post to another company, change the type (Change type…)".into(),
        )),
        other => Err(Error::InvalidInput(format!("slot {other:?} can't be set directly"))),
    }
}

fn upsert(conn: &Connection, id: i64, def: &SlotDef, state: &str, label: Option<&Candidate>, v: &Verdict) -> Result<()> {
    db::learn::upsert_assignment(
        conn,
        DOMAIN,
        &SlotAssignment {
            entity_id: id,
            slot: def.slot.into(),
            field: def.field.into(),
            label_id: label.map(|c| c.id.clone()),
            label_name: label.map(|c| c.name.clone()),
            state: state.into(),
            confidence: v.confidence,
            suggestions: v.suggestions.clone(),
            reason: Some(v.reason.clone()),
            updated_at: None,
        },
    )
}

/// Classify one entry. Reviewed slots are never touched; others keep their
/// verdict unless `rerun`. A confident verdict fills an empty slot (to
/// review); one that disagrees with a stored value is a conflict, never an
/// overwrite. The type is only ever *proposed*.
fn classify_entry(conn: &Connection, cache: &mut Cache, id: i64, rerun: bool, out: &mut TradeClassifyResult) -> Result<()> {
    let mut l = load(conn, id)?;
    if read_only(&l) {
        return Ok(());
    }
    out.groups += 1;
    for slot in dc::slots(&l.facts).into_iter().map(|d| d.slot) {
        // Reload: an earlier slot's value may have changed the entry.
        let Some(def) = dc::slots(&l.facts).into_iter().find(|d| d.slot == slot) else { continue };
        let existing = db::learn::assignment(conn, DOMAIN, id, def.slot)?;
        match &existing {
            Some(a) if a.state == "reviewed" => continue,
            Some(_) if !rerun => continue,
            _ => {}
        }
        let scope = Scope::of(&l.facts);
        let (v, _) = decide(conn, cache, &l, &def, &scope)?;
        let current = def.current.clone().map(|(id, name)| Candidate { id, name });
        match def.master {
            Master::Type => {
                let cur = current.expect("type always has a value");
                match &v.assigned {
                    Some(a) if a.id != cur.id => {
                        out.conflicts += 1;
                        upsert(conn, id, &def, "conflict", Some(a), &v)?;
                    }
                    _ => upsert(conn, id, &def, "auto", Some(&cur), &v)?,
                }
            }
            Master::Entry => {
                out.undecided += 1;
                upsert(conn, id, &def, "suggested", None, &v)?;
            }
            _ => {
                // A blank narration is "nothing chosen yet".
                let current = current.filter(|c| !(def.master == Master::Narration && c.id == narration::STATEMENT_TEMPLATE));
                match (&current, &v.assigned) {
                    (None, Some(a)) => {
                        if apply(conn, &l, &def, Some(a)).is_ok() {
                            out.auto_assigned += 1;
                            upsert(conn, id, &def, "auto", Some(a), &v)?;
                            l = load(conn, id)?;
                        } else {
                            out.undecided += 1;
                            upsert(conn, id, &def, "suggested", None, &v)?;
                        }
                    }
                    (Some(c), Some(a)) if c.id == a.id => upsert(conn, id, &def, "auto", Some(a), &v)?,
                    (Some(_), Some(a)) => {
                        out.conflicts += 1;
                        upsert(conn, id, &def, "conflict", Some(a), &v)?;
                    }
                    (_, None) => {
                        out.undecided += 1;
                        // An unset narration counts as "keep the statement
                        // narration" (acceptable as is).
                        let keep = (def.master == Master::Narration).then(|| def.current.clone()).flatten();
                        let keep = keep.map(|(id, name)| Candidate { id, name });
                        upsert(conn, id, &def, "suggested", keep.as_ref(), &v)?;
                    }
                }
            }
        }
    }
    Ok(())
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
    Ok(BankEntryReview { entry: l.row, item, options, partner, feasible_types: feasible })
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
    with_db(&state, |conn| {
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
        classify_entries(conn, &ids, rerun)
    })
}

/// Run the classifier over `ids` — the body of [`classify_bank_entries`], with
/// no Tally I/O (ledgers / companies come from the masters cache), callable
/// from any DB path (the mobile enrichment re-runs it). Reviewed slots are
/// never touched; with `rerun` every other slot is re-decided.
pub fn classify_entries(conn: &Connection, ids: &[i64], rerun: bool) -> Result<TradeClassifyResult> {
    let mut cache = Cache::default();
    let mut out = TradeClassifyResult::default();
    for &id in ids {
        classify_entry(conn, &mut cache, id, rerun, &mut out)?;
    }
    Ok(out)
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
    with_db(&state, |conn| {
        let mut cache = Cache::default();
        record_decisions(conn, &mut cache, entry_id, decisions)?;
        entry_review(conn, &mut cache, entry_id)
    })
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
    classify_entry(conn, cache, entry_id, false, &mut out)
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
        | BankBulkAction::Restore => unreachable!("applied by bulk_change"),
        BankBulkAction::SetNarration { segments } => {
            let def = defs.iter().find(|d| d.master == Master::Narration).ok_or("no narration row")?;
            let text = narration::render(segments, &l.fields).ok_or("a merged field is empty for this entry")?;
            let c = narration_candidate(&text, &l.row);
            Ok(vec![SlotDecision { slot: def.slot.into(), label_id: Some(c.id), label_name: Some(text), via_chip: false }])
        }
    }
}

/// Apply one bulk action to many entries; an entry it doesn't fit is skipped
/// with the reason, never failing the rest. Each applied value is a decision
/// the learner learns from, exactly as on the entry panel.
#[tauri::command]
pub async fn bulk_bank_review(state: State<'_, AppState>, entry_ids: Vec<i64>, action: BankBulkAction) -> Result<BankBulkResult> {
    with_db(&state, |conn| bulk_review(conn, &entry_ids, &action))
}

fn bulk_review(conn: &mut Connection, ids: &[i64], action: &BankBulkAction) -> Result<BankBulkResult> {
    let mut cache = Cache::default();
    let mut out = BankBulkResult::default();
    for &id in ids {
        let result = match action {
            BankBulkAction::ConvertRegular
            | BankBulkAction::CrossPost { .. }
            | BankBulkAction::Delete { .. }
            | BankBulkAction::Restore => bulk_change(conn, &mut cache, id, action),
            _ => bulk_decisions(conn, &mut cache, id, action).and_then(|d| {
                let n = d.len();
                record_decisions(conn, &mut cache, id, d).map(|_| n).map_err(|e| e.to_string())
            }),
        };
        match result {
            Ok(n) => {
                out.applied += 1;
                out.decisions += n;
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
fn bulk_change(conn: &mut Connection, cache: &mut Cache, id: i64, action: &BankBulkAction) -> std::result::Result<usize, String> {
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
            Ok(0)
        }
        BankBulkAction::Restore => {
            let l = load(conn, id).map_err(s)?;
            if !l.facts.deleted {
                return Err("not deleted".into());
            }
            store::restore_entry(conn, id).map_err(s)?;
            let mut out = TradeClassifyResult::default();
            classify_entry(conn, cache, id, false, &mut out).map_err(s)?;
            Ok(0)
        }
        BankBulkAction::ConvertRegular => {
            let l = load(conn, id).map_err(s)?;
            if l.facts.kind == "normal" && !l.facts.potential {
                return Err("already a normal entry".into());
            }
            convert(conn, cache, id, "normal", &[], false).map_err(s)?;
            Ok(1)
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
            convert(conn, cache, id, "crossPosting", &decisions, false).map_err(s)?;
            Ok(4)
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
            learn_and_mark(conn, &l, &def, &scope, auto_of(&existing).as_ref(), &chosen, d.via_chip, "kept")
        }
        Master::Entry => {
            let chosen = chosen.ok_or_else(|| Error::InvalidInput("choose the opposite entry".into()))?;
            match l.facts.kind.as_str() {
                "cashContra" => store::confirm_cash_contra(conn, id)?,
                kind => {
                    let partner: i64 =
                        chosen.id.parse().map_err(|_| Error::InvalidInput("not an entry id".into()))?;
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
    with_db(&state, |conn| {
        let mut cache = Cache::default();
        convert(conn, &mut cache, entry_id, &target_type, &decisions, via_chip)?;
        entry_review(conn, &mut cache, entry_id)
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
    confirm_implicit_type(conn, id)
}

/// Remove the "reviewed" mark from slots (all when `slots` is empty): their
/// rewards are reversed, the verdicts dropped, and the slots re-classified.
#[tauri::command]
pub async fn unreview_bank_slots(
    state: State<'_, AppState>,
    entry_id: i64,
    slots: Vec<String>,
) -> Result<BankEntryReview> {
    with_db(&state, |conn| {
        let l = load(conn, entry_id)?;
        if read_only(&l) {
            return Err(Error::InvalidInput("this entry is read-only (pushed or deleted)".into()));
        }
        let reviewed: Vec<SlotAssignment> = db::learn::assignments(conn, DOMAIN, Some(&[entry_id]))?
            .into_iter()
            .filter(|a| a.state == "reviewed" && (slots.is_empty() || slots.contains(&a.slot)))
            .collect();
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
        let mut cache = Cache::default();
        let mut out = TradeClassifyResult::default();
        classify_entry(conn, &mut cache, entry_id, false, &mut out)?;
        entry_review(conn, &mut cache, entry_id)
    })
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
            is_cash: false,
            is_od: false,
            roles: vec![],
            bank_account_no: None,
            opening_balance: None,
            closing_balance: None,
            link_group: group,
            linked_company_guid: None,
            linked_ledger_guid: None,
            parent_card_ledger_guid: None,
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
        tauri_free_unreview(&mut conn, a, &["counterLedger"]);
        let after: f64 = conn
            .query_row("SELECT SUM(weight) FROM learn_examples WHERE domain='daybook' AND field='counterLedger'", [], |r| r.get(0))
            .unwrap();
        assert!(after.abs() < 1e-6, "{after}");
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
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::AcceptAll).unwrap();
        assert_eq!((r.applied, r.decisions), (3, 3), "{:?}", r.skipped);
        assert_eq!(review(&conn, ids[0]).item.status, "toAssign");
        // Another company's ledger never applies.
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetLedger { ledger_id: "exp-b".into() }).unwrap();
        assert_eq!((r.applied, r.skipped.len()), (0, 3));
        assert!(r.skipped[0].reason.contains("company"), "{:?}", r.skipped);

        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetLedger { ledger_id: "food-a".into() }).unwrap();
        assert_eq!((r.applied, r.decisions), (3, 3), "{:?}", r.skipped);
        let segments = vec![
            NarrationSegment { text: Some("Food – ".into()), field: None },
            NarrationSegment { text: None, field: Some("counterparty".into()) },
        ];
        let r = bulk_review(&mut conn, &ids, &BankBulkAction::SetNarration { segments }).unwrap();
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

    /// `unreview_bank_slots` minus the Tauri state.
    fn tauri_free_unreview(conn: &mut Connection, id: i64, slots: &[&str]) {
        for a in db::learn::assignments(conn, DOMAIN, Some(&[id])).unwrap() {
            if a.state != "reviewed" || !slots.contains(&a.slot.as_str()) {
                continue;
            }
            let (ctx, rewards) = db::learn::slot_rewards(conn, DOMAIN, id, &a.slot).unwrap().unwrap();
            for r in rewards {
                db::learn::record_delta(conn, DOMAIN, &a.field, r.company.as_deref(), &ctx, &Candidate { id: r.label_id, name: r.label_name }, -r.weight, "undone", None).unwrap();
            }
            db::learn::clear_assignment(conn, DOMAIN, id, &a.slot).unwrap();
        }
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
