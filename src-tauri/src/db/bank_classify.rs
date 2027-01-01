//! The bank classifier's engine over stored entries: per-call caches (masters
//! from the DB cache, learner history), slot options, deciding and applying a
//! slot, and [`classify_entries`]. No Tally I/O, so any DB path (the Classify
//! Bank commands, the mobile enrichment) can run it. Adapter:
//! `daybook::classify`; design: `docs/daybook-classifier.md`.

use std::collections::HashMap;

use rusqlite::Connection;

use crate::daybook::classify::{self as dc, EntryFacts, Master, SlotDef, Under, DOMAIN};
use crate::daybook::narration::{self, Fields};
use crate::db::{self, daybook as dbd, store};
use crate::error::{Error, Result};
use crate::learn::{self, Candidate, Config, Example, Scored};
use crate::models::{LedgerEntryRow, NarrationSegment, SlotAssignment, TradeClassifyResult};

// --- Per-call caches ----------------------------------------------------------

#[derive(Default)]
pub(crate) struct Cache {
    pub(crate) company_names: Option<HashMap<String, String>>,
    /// company → (external ledgers, cash ledgers)
    pub(crate) ledgers: HashMap<String, (Vec<Candidate>, Vec<Candidate>)>,
    pub(crate) history: HashMap<&'static str, Vec<Example>>,
}

impl Cache {
    pub(crate) fn company_name(&mut self, conn: &Connection, guid: &str) -> Result<String> {
        if self.company_names.is_none() {
            let (cs, _) = db::cache::read_companies(conn)?;
            self.company_names = Some(cs.into_iter().map(|c| (c.guid, c.name)).collect());
        }
        Ok(self.company_names.as_ref().unwrap().get(guid).cloned().unwrap_or_else(|| guid.to_string()))
    }

    pub(crate) fn ledgers(&mut self, conn: &Connection, company: &str) -> Result<&(Vec<Candidate>, Vec<Candidate>)> {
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

    pub(crate) fn history(&mut self, conn: &Connection, field: &'static str) -> Result<&[Example]> {
        if !self.history.contains_key(field) {
            self.history.insert(field, db::learn::examples(conn, DOMAIN, field)?);
        }
        Ok(&self.history[field])
    }
}

/// A stored entry with everything the classifier needs.
pub(crate) struct Loaded {
    pub(crate) row: LedgerEntryRow,
    pub(crate) facts: EntryFacts,
    pub(crate) ctx: dc::Context,
    pub(crate) fields: Fields,
}

pub(crate) fn load(conn: &Connection, id: i64) -> Result<Loaded> {
    let row = store::get_entry(conn, id)?.ok_or_else(|| Error::InvalidInput("entry not found".into()))?;
    let facts = dbd::facts(conn, &row)?;
    let ctx = dbd::context(conn, &row)?;
    let fields = dbd::narration_fields(conn, id, &ctx)?;
    Ok(Loaded { row, facts, ctx, fields })
}

pub(crate) fn read_only(l: &Loaded) -> bool {
    l.facts.deleted || l.facts.pushed || l.facts.is_mirror
}

// --- Options ------------------------------------------------------------------

/// What a dependent slot is decided under: the type, the cross-posted
/// company, the opposite entry's company.
#[derive(Clone, Default)]
pub(crate) struct Scope {
    pub(crate) kind: String,
    pub(crate) target_company: Option<String>,
    pub(crate) opposite_company: Option<String>,
}

impl Scope {
    pub(crate) fn of(f: &EntryFacts) -> Self {
        Scope { kind: f.kind.clone(), target_company: f.mirror_company.clone(), opposite_company: None }
    }
    pub(crate) fn under(&self) -> Under<'_> {
        Under { kind: &self.kind, target_company: self.target_company.as_deref() }
    }
}

/// Candidate templates for the narration slot: `(template id, segments)`.
pub(crate) fn narration_templates(conn: &Connection, cache: &mut Cache, l: &Loaded) -> Result<Vec<(String, Vec<NarrationSegment>)>> {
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
pub(crate) fn link_name(conn: &Connection, cache: &mut Cache, l: &dbd::LinkOption) -> Result<String> {
    let kind = match l.kind.as_str() {
        "addonCard" => "add-on card",
        "incomeExpense" => "income / expense",
        _ => "family loan",
    };
    Ok(format!("{} ↔ {} · {} ({kind})", l.own_name, cache.company_name(conn, &l.other_company)?, l.other_name))
}

pub(crate) fn entry_ref_name(r: &crate::models::EntryRef) -> String {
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
pub(crate) fn options(conn: &Connection, cache: &mut Cache, l: &Loaded, def: &SlotDef, scope: &Scope) -> Result<Vec<Candidate>> {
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
        Master::Split => l
            .facts
            .split
            .iter()
            .map(|(id, name)| Candidate { id: id.clone(), name: name.clone() })
            .collect(),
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
pub(crate) fn partner_company(l: &Loaded) -> Option<String> {
    l.row.fund_transfer_partner.as_ref().map(|p| p.company.clone())
}

/// A narration value as a candidate (id = `daybook::classify::narration_value_id`).
pub(crate) fn narration_candidate(text: &str, row: &LedgerEntryRow) -> Candidate {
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

pub(crate) struct Verdict {
    pub(crate) assigned: Option<Candidate>,
    pub(crate) suggestions: Vec<Scored>,
    pub(crate) confidence: f32,
    pub(crate) reason: String,
}

pub(crate) fn scored(c: &Candidate, score: f32) -> Scored {
    Scored { id: c.id.clone(), name: c.name.clone(), score, history: 0.0, name_match: 0.0, neighbours: 0, facet: 0.0, facet_basis: None }
}

pub(crate) fn learned_field(field: &str) -> &'static str {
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

/// A card fee line follows its purchase only when that purchase is a plain
/// expense or a cross-posting (a cash withdrawal's or a transfer's fee is
/// not booked like the withdrawal).
fn fee_follows(ctx: &dc::Context) -> bool {
    ctx.card_fee.as_ref().is_some_and(|f| matches!(f.purchase_kind.as_str(), "normal" | "crossPosting"))
}

/// "a card fee (1.75%) on a purchase" / "the GST on a card fee".
fn fee_what(ctx: &dc::Context) -> String {
    match ctx.card_fee.as_ref() {
        Some(f) if f.role == "gst" => "the GST on a card fee".into(),
        Some(f) if f.role == "refund" => "a refund of a purchase".into(),
        Some(f) if f.role == "refundMarkup" => "a card fee refunded on a purchase".into(),
        Some(f) if f.role == "refundGst" => "the GST refunded on a card fee".into(),
        Some(f) => format!("a card fee ({}) on a purchase", dc::percent(f.rate_bps)),
        None => String::new(),
    }
}

/// Put the option `id` first and assign it (a proposal, still to review).
/// Nothing when it is not an option.
fn propose(d: &mut learn::knn::Decision, opts: &[Candidate], id: &str, reason: String) {
    if let Some(c) = opts.iter().find(|o| o.id == id) {
        let top = scored(c, 1.0);
        d.suggestions.retain(|s| s.id != c.id);
        d.suggestions.insert(0, top.clone());
        d.assigned = Some(top);
        d.confidence = 0.9;
        d.reason = reason;
    }
}

pub(crate) fn decide(conn: &Connection, cache: &mut Cache, l: &Loaded, def: &SlotDef, scope: &Scope) -> Result<(Verdict, Vec<Candidate>)> {
    let opts = options(conn, cache, l, def, scope)?;
    let field = learned_field(def.field);
    let v = match def.master {
        // A split's lines are the user's own entry; its type is never re-proposed.
        Master::Split => Verdict {
            assigned: opts.first().cloned(),
            suggestions: opts.iter().map(|c| scored(c, 1.0)).collect(),
            confidence: 1.0,
            reason: "entered with the split editor".into(),
        },
        Master::Type if l.facts.kind == "split" => Verdict {
            assigned: def.current.clone().map(|(id, name)| Candidate { id, name }),
            suggestions: Vec::new(),
            confidence: 1.0,
            reason: "split across ledgers by you".into(),
        },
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
            let mut assigned = d.assigned.as_ref().and_then(|a| value_of(&a.id));
            let (mut confidence, mut reason) = (d.confidence, d.reason);
            // A card fee line names its purchase — unless past decisions
            // already settled on a narration for it.
            if let Some(f) = l.ctx.card_fee.as_ref().filter(|_| fee_follows(&l.ctx)) {
                let c = narration_candidate(&f.narration(), &l.row);
                suggestions.retain(|s| s.id != c.id);
                suggestions.insert(0, scored(&c, 1.0));
                suggestions.truncate(5);
                if assigned.is_none() {
                    assigned = Some(c);
                    confidence = 0.9;
                    reason = format!("{} — names its purchase", fee_what(&l.ctx));
                }
            }
            Verdict { assigned, suggestions, confidence, reason }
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
                // Phone said "for my own company": a history-based
                // cross-posting proposal is overruled (kept as a chip).
                if l.ctx.on_behalf_of_self() && d.assigned.as_ref().is_some_and(|a| a.id == "crossPosting") {
                    d.assigned = None;
                    d.reason = "the phone says this was for this company — not proposing cross-posting".into();
                }
                if dc::direct_cash_contra(&l.ctx, &l.facts.kind, &feasible) {
                    propose(&mut d, &opts, "cashContra", "marked as a cash withdrawal on the phone".into());
                }
                if let Some(target) = dc::direct_cross_post(&l.ctx, &l.facts.kind, &feasible, &linked) {
                    let name = cache.company_name(conn, &target)?;
                    let reason = if l.ctx.on_behalf_of_other().is_some() {
                        format!("the phone says this was paid on behalf of {name}")
                    } else {
                        format!("{} — its purchase was cross-posted to {name}", fee_what(&l.ctx))
                    };
                    propose(&mut d, &opts, "crossPosting", reason);
                } else if fee_follows(&l.ctx) && l.facts.kind == "normal" {
                    // A fee on a plain purchase stays plain.
                    propose(&mut d, &opts, "normal", format!("{} — booked like its purchase", fee_what(&l.ctx)));
                }
                // Two sides share it, in the user's own words: that outranks
                // any single-type guess. Split is never a plain type option.
                if !dc::direct_split(&l.ctx, &l.facts.kind, &linked).is_empty() {
                    let split = Candidate { id: "split".into(), name: dc::type_label("split").into() };
                    propose(&mut d, &[split], "split", "the phone says this payment is shared".into());
                }
            } else if def.field == "crossPostCompany" {
                if let Some(target) = dc::cross_post_target(&l.ctx) {
                    let reason = if l.ctx.on_behalf_of_other().is_some() {
                        "the phone says this was paid on behalf of this company".to_string()
                    } else {
                        format!("{} — its purchase was cross-posted here", fee_what(&l.ctx))
                    };
                    propose(&mut d, &opts, target, reason);
                }
            } else if let Some(f) = l.ctx.card_fee.as_ref().filter(|_| fee_follows(&l.ctx)) {
                // A card fee line is booked to its purchase's ledger
                // (Kairav: "the same ledger as the expense").
                let follow = match def.field {
                    "counterLedger" => f.ledger.as_ref(),
                    "crossPostHead" if scope.target_company.is_some() && scope.target_company == f.cross_post_company => {
                        f.cross_post_head.as_ref()
                    }
                    _ => None,
                };
                if let Some((guid, _)) = follow {
                    propose(&mut d, &opts, guid, format!("{} — booked to its purchase's ledger", fee_what(&l.ctx)));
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
pub(crate) fn apply(conn: &Connection, l: &Loaded, def: &SlotDef, value: Option<&Candidate>) -> Result<()> {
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

pub(crate) fn upsert(conn: &Connection, id: i64, def: &SlotDef, state: &str, label: Option<&Candidate>, v: &Verdict) -> Result<()> {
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
pub(crate) fn classify_entry(conn: &Connection, cache: &mut Cache, id: i64, rerun: bool, out: &mut TradeClassifyResult) -> Result<()> {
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
