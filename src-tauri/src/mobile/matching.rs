//! Match one pushed mobile transaction to an imported statement entry (pure).
//!
//! Two tiers, in order:
//!
//! 1. **Reference**: the SMS reference, read as a *digit run*, equals a whole
//!    digit run of a candidate's `txn_ref` or preserved statement narration
//!    (leading zeros ignored, at least [`MIN_REF_DIGITS`] digits). Equality of
//!    whole runs, not substring or suffix: a UTR that merely *ends* in the
//!    reference's digits is a different transaction.
//! 2. **Window**: same account, amount and direction, dated within
//!    [`DATE_WINDOW_DAYS`] (the expense matcher's rule), the add-on holder
//!    check passing. Ranked like `expense::matching::match_rows` (nearest
//!    date, then narration agreeing with the SMS counterparty) but **never
//!    guessed**: the best is accepted only when no other free candidate ties
//!    with it on both date gap and particulars agreement.
//!
//! A payment in **another currency** (a card used abroad) never equals the
//! statement's INR line, so it takes neither tier. Instead, among entries on the
//! same account and side dated [`FX_DAYS_BEFORE`] before to [`FX_DAYS_AFTER`]
//! after it (a card posts days later):
//!
//! 3. **Foreign amount**: a line whose narration prints the currency code and
//!    the foreign amount (`USD 14.99`) is the one, whatever its INR.
//! 4. **Band**: with the phone's reference-rate estimate (`facts.fx`), a line
//!    within [`FX_BAND_LOW_BPS`]..[`FX_BAND_HIGH_BPS`] of it: the card network's
//!    rate and the bank's markup sit a little above the reference rate. The
//!    bank's separate markup and GST lines are far below the band.
//!
//! Both are never guessed either: two fitting lines are `Ambiguous`. Nothing
//! found is `AwaitingStatement` until the statement covers the whole window, then
//! `ForeignCurrency` (the work list, to link by hand).
//!
//! A tie in any tier is `Ambiguous` (the work list). With
//! `direction_fallback` the stated direction is tried first, then the opposite
//! one; the opposite is only reached when the stated one found nothing at all.
//! Candidates must already be *free* (not linked to another mobile txn, not
//! owned by an expense report, not pushed): that filtering is the DB layer's.

use chrono::NaiveDate;

use crate::expense::matching::{particulars_agree, Candidate, HolderCheck, DATE_WINDOW_DAYS};
use crate::ingest::contra::digit_runs;
use crate::sync::protocol::{Direction, Facts};

/// Shorter references are too weak to identify a transaction.
pub const MIN_REF_DIGITS: usize = 6;

/// How far a statement's coverage must extend past a txn's date before
/// "no candidate" means *unmatched* rather than *awaiting statement*.
pub const COVERAGE_GRACE_DAYS: i64 = 3;

/// A foreign payment's statement line is dated from this many days before it …
pub const FX_DAYS_BEFORE: i64 = 1;
/// … to this many days after it.
pub const FX_DAYS_AFTER: i64 = 5;
/// The band around the reference-rate estimate, in basis points of it: −3 % …
pub const FX_BAND_LOW_BPS: i64 = 9_700;
/// … to +6 %.
pub const FX_BAND_HIGH_BPS: i64 = 10_600;

/// A free statement entry, with the fields only the reference tier reads.
#[derive(Debug, Clone)]
pub struct MatchCandidate {
    pub entry: Candidate,
    pub txn_ref: Option<String>,
    /// `metadata.statementNarration` (the preserved original), if any.
    pub statement_narration: Option<String>,
}

/// The matcher's reading of a pushed txn's facts.
#[derive(Debug, Clone)]
pub struct TxnFacts {
    pub amount: i64,
    /// Stated direction: money in.
    pub deposit: bool,
    pub date: NaiveDate,
    pub reference: Option<String>,
    pub counterparty: Option<String>,
    /// `directionSource == fallback`: the direction is a guess.
    pub direction_fallback: bool,
    /// Any currency but INR: [`amount`](Self::amount) is in hundredths of [`currency`](Self::currency).
    pub foreign_currency: bool,
    /// ISO 4217, upper case (`INR` when absent).
    pub currency: String,
    /// A foreign payment: the phone's estimate in paise at a reference rate (`facts.fx`).
    pub fx_estimate: Option<i64>,
}

impl TxnFacts {
    /// `None` when `txnDate` is not an ISO date.
    pub fn from_protocol(f: &Facts) -> Option<Self> {
        Some(TxnFacts {
            amount: f.amount_paise,
            deposit: f.direction == Direction::Cr,
            date: NaiveDate::parse_from_str(&f.txn_date, "%Y-%m-%d").ok()?,
            reference: f.reference.clone(),
            counterparty: f.counterparty_raw.clone(),
            direction_fallback: f.direction_source == Some(crate::sync::protocol::DirectionSource::Fallback),
            foreign_currency: !f.currency_or_default().eq_ignore_ascii_case("INR"),
            currency: f.currency_or_default().to_ascii_uppercase(),
            fx_estimate: f.fx.as_ref().map(|x| x.inr_paise).filter(|p| *p > 0),
        })
    }
}

/// Where and against whom to match.
#[derive(Debug, Clone, Default)]
pub struct MatchContext {
    /// The ledger entries are matched in (the parent card for add-on cards).
    pub match_ledger_guid: String,
    /// Add-on routing's holder check (`expense::routing`).
    pub holder: Option<HolderCheck>,
    /// Newest date the account's imported statements cover (`to_date`).
    pub coverage_end: Option<NaiveDate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedOn {
    Reference,
    Window,
    /// A foreign payment: the narration printed its foreign amount.
    ForeignAmount,
    /// A foreign payment: the INR line sat in the band around the estimate.
    FxBand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    Matched {
        entry_id: i64,
        matched_on: MatchedOn,
        /// Window tier only: days between the SMS date and the entry's.
        gap_days: Option<i64>,
        /// Add-on routing found no holder on the entry to verify.
        holder_unverified: bool,
    },
    /// Several candidates tie: the user picks. Sorted entry ids.
    Ambiguous { candidates: Vec<i64> },
    /// Nothing yet, and the statement does not reach far enough to say.
    AwaitingStatement,
    /// Nothing, and the statement covers well past the date.
    NoCandidate,
    /// Not INR, and no line found for it though the statement covers the date.
    ForeignCurrency,
}

/// The digit runs of `s` as comparable references (leading zeros dropped).
fn ref_runs(s: &str) -> Vec<String> {
    digit_runs(s)
        .into_iter()
        .filter(|r| r.len() >= MIN_REF_DIGITS)
        .map(|r| r.trim_start_matches('0').to_string())
        .filter(|r| !r.is_empty())
        .collect()
}

/// The reference as a single comparable digit run, if it has one.
fn sms_ref(reference: &str) -> Option<String> {
    let runs = ref_runs(reference);
    // A reference with several digit runs ("123456 789012") is not a single
    // identifier we can compare; refuse rather than pick one.
    (runs.len() == 1).then(|| runs.into_iter().next().unwrap())
}

fn reference_hit(sms: &str, c: &MatchCandidate) -> bool {
    [c.txn_ref.as_deref(), c.statement_narration.as_deref()]
        .into_iter()
        .flatten()
        .any(|text| ref_runs(text).iter().any(|r| r == sms))
}

fn holder_verdict(ctx: &MatchContext, c: &Candidate) -> Option<bool> {
    ctx.holder.as_ref()?.verdict(c.card_holder.as_deref(), c.card_holder_card.as_deref())
}

enum Tier {
    Matched(MatchOutcome),
    Ambiguous(Vec<i64>),
    None,
}

fn matched(c: &MatchCandidate, on: MatchedOn, gap: Option<i64>, ctx: &MatchContext) -> MatchOutcome {
    MatchOutcome::Matched {
        entry_id: c.entry.id,
        matched_on: on,
        gap_days: gap,
        holder_unverified: ctx.holder.is_some() && holder_verdict(ctx, &c.entry).is_none(),
    }
}

fn run_tiers(t: &TxnFacts, deposit: bool, ctx: &MatchContext, cands: &[MatchCandidate]) -> Tier {
    // Same account, amount, direction, and not someone else's add-on spend.
    let pool: Vec<&MatchCandidate> = cands
        .iter()
        .filter(|c| c.entry.ledger_guid == ctx.match_ledger_guid)
        .filter(|c| c.entry.amount == t.amount && c.entry.deposit == deposit)
        .filter(|c| holder_verdict(ctx, &c.entry) != Some(false))
        .collect();

    // 1. Reference.
    if let Some(sms) = t.reference.as_deref().and_then(sms_ref) {
        let hits: Vec<&&MatchCandidate> = pool.iter().filter(|c| reference_hit(&sms, c)).collect();
        match hits.len() {
            0 => {}
            1 => return Tier::Matched(matched(hits[0], MatchedOn::Reference, None, ctx)),
            _ => {
                let mut ids: Vec<i64> = hits.iter().map(|c| c.entry.id).collect();
                ids.sort_unstable();
                return Tier::Ambiguous(ids);
            }
        }
    }

    // 2. Window. Rank = (date gap, narration disagrees); the best must be alone.
    let particulars = t.counterparty.as_deref().unwrap_or("");
    let rank = |c: &MatchCandidate| {
        let gap = (c.entry.date - t.date).num_days().abs();
        let agrees = !particulars.is_empty() && particulars_agree(particulars, &c.entry.narration);
        (gap, !agrees)
    };
    let mut in_window: Vec<(&MatchCandidate, (i64, bool))> = pool
        .iter()
        .map(|c| (*c, rank(c)))
        .filter(|(_, (gap, _))| *gap <= DATE_WINDOW_DAYS)
        .collect();
    if in_window.is_empty() {
        return Tier::None;
    }
    in_window.sort_by_key(|(c, r)| (*r, c.entry.id));
    let best = in_window[0].1;
    let tied: Vec<i64> = in_window.iter().filter(|(_, r)| *r == best).map(|(c, _)| c.entry.id).collect();
    if tied.len() > 1 {
        let mut ids = tied;
        ids.sort_unstable();
        return Tier::Ambiguous(ids);
    }
    Tier::Matched(matched(in_window[0].0, MatchedOn::Window, Some(best.0), ctx))
}

/// `14.99` for 1499 hundredths: how a statement prints a foreign amount.
fn foreign_amount_text(minor: i64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// The narration prints `code` beside `amount` (`USD 14.99`, `14.99 USD`, `USD14.99`).
fn prints_foreign_amount(text: &str, code: &str, amount: &str) -> bool {
    let up = text.to_ascii_uppercase().replace(',', "");
    let squashed: String = up.split_whitespace().collect();
    let hit = |hay: &str, needle: &str| {
        hay.match_indices(needle).any(|(i, _)| {
            // Whole number: not part of a longer one (114.99, 14.995).
            let before = hay[..i].chars().last();
            let after = hay[i + needle.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit() || c == '.') && !after.is_some_and(|c| c.is_ascii_digit())
        })
    };
    hit(&squashed, &format!("{code}{amount}")) || hit(&squashed, &format!("{amount}{code}"))
}

fn one_or_tie(hits: Vec<(&MatchCandidate, i64)>, on: MatchedOn, ctx: &MatchContext) -> Tier {
    match hits.len() {
        0 => Tier::None,
        1 => Tier::Matched(matched(hits[0].0, on, Some(hits[0].1.abs()), ctx)),
        _ => {
            let mut ids: Vec<i64> = hits.iter().map(|(c, _)| c.entry.id).collect();
            ids.sort_unstable();
            ids.dedup();
            Tier::Ambiguous(ids)
        }
    }
}

fn fx_tiers(t: &TxnFacts, deposit: bool, ctx: &MatchContext, cands: &[MatchCandidate]) -> Tier {
    let pool: Vec<(&MatchCandidate, i64)> = cands
        .iter()
        .filter(|c| c.entry.ledger_guid == ctx.match_ledger_guid && c.entry.deposit == deposit)
        .filter(|c| holder_verdict(ctx, &c.entry) != Some(false))
        .map(|c| (c, (c.entry.date - t.date).num_days()))
        .filter(|(_, gap)| (-FX_DAYS_BEFORE..=FX_DAYS_AFTER).contains(gap))
        .collect();

    // 3. Foreign amount printed in the narration.
    let amount = foreign_amount_text(t.amount);
    let printed: Vec<(&MatchCandidate, i64)> = pool
        .iter()
        .filter(|(c, _)| {
            [Some(c.entry.narration.as_str()), c.statement_narration.as_deref()]
                .into_iter()
                .flatten()
                .any(|n| prints_foreign_amount(n, &t.currency, &amount))
        })
        .copied()
        .collect();
    match one_or_tie(printed, MatchedOn::ForeignAmount, ctx) {
        Tier::None => {}
        found => return found,
    }

    // 4. Band around the estimate.
    let Some(est) = t.fx_estimate else { return Tier::None };
    let (low, high) = (est * FX_BAND_LOW_BPS / 10_000, est * FX_BAND_HIGH_BPS / 10_000);
    let in_band: Vec<(&MatchCandidate, i64)> =
        pool.into_iter().filter(|(c, _)| (low..=high).contains(&c.entry.amount)).collect();
    one_or_tie(in_band, MatchedOn::FxBand, ctx)
}

/// Match one transaction. See the module docs for the rules.
pub fn match_txn(t: &TxnFacts, ctx: &MatchContext, candidates: &[MatchCandidate]) -> MatchOutcome {
    let mut directions = vec![t.deposit];
    if t.direction_fallback {
        directions.push(!t.deposit);
    }
    for deposit in directions {
        let tier = if t.foreign_currency { fx_tiers(t, deposit, ctx, candidates) } else { run_tiers(t, deposit, ctx, candidates) };
        match tier {
            Tier::Matched(o) => return o,
            Tier::Ambiguous(candidates) => return MatchOutcome::Ambiguous { candidates },
            Tier::None => {}
        }
    }
    // A foreign payment's line may post up to FX_DAYS_AFTER later.
    let grace = if t.foreign_currency { COVERAGE_GRACE_DAYS.max(FX_DAYS_AFTER) } else { COVERAGE_GRACE_DAYS };
    let covered = ctx.coverage_end.is_some_and(|end| (end - t.date).num_days() >= grace);
    if covered && t.foreign_currency {
        MatchOutcome::ForeignCurrency
    } else if covered {
        MatchOutcome::NoCandidate
    } else {
        MatchOutcome::AwaitingStatement
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn cand(id: i64, date: &str, amount: i64, deposit: bool, narration: &str) -> MatchCandidate {
        MatchCandidate {
            entry: Candidate {
                id,
                ledger_guid: "L".into(),
                date: d(date),
                amount,
                deposit,
                narration: narration.into(),
                card_holder: None,
                card_holder_card: None,
            },
            txn_ref: None,
            statement_narration: None,
        }
    }

    fn txn(date: &str, amount: i64) -> TxnFacts {
        TxnFacts {
            amount,
            deposit: false,
            date: d(date),
            reference: None,
            counterparty: None,
            direction_fallback: false,
            foreign_currency: false,
            currency: "INR".into(),
            fx_estimate: None,
        }
    }

    fn ctx() -> MatchContext {
        MatchContext { match_ledger_guid: "L".into(), holder: None, coverage_end: None }
    }

    fn id_of(o: &MatchOutcome) -> i64 {
        match o {
            MatchOutcome::Matched { entry_id, .. } => *entry_id,
            other => panic!("not matched: {other:?}"),
        }
    }

    #[test]
    fn unique_window_match_reports_gap() {
        let c = [cand(1, "2026-11-11", 50000, false, "UPI/SWIGGY")];
        match match_txn(&txn("2026-11-10", 50000), &ctx(), &c) {
            MatchOutcome::Matched { entry_id: 1, matched_on: MatchedOn::Window, gap_days: Some(1), .. } => {}
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn window_edges() {
        let c = [cand(1, "2026-11-13", 100, false, "x")];
        assert_eq!(id_of(&match_txn(&txn("2026-11-10", 100), &ctx(), &c)), 1);
        let c = [cand(1, "2026-11-14", 100, false, "x")];
        assert!(!matches!(match_txn(&txn("2026-11-10", 100), &ctx(), &c), MatchOutcome::Matched { .. }));
        let c = [cand(1, "2026-11-07", 100, false, "x")];
        assert_eq!(id_of(&match_txn(&txn("2026-11-10", 100), &ctx(), &c)), 1);
    }

    #[test]
    fn wrong_amount_direction_or_ledger_never_match() {
        let mut other_ledger = cand(3, "2026-11-10", 100, false, "x");
        other_ledger.entry.ledger_guid = "M".into();
        let c = [cand(1, "2026-11-10", 101, false, "x"), cand(2, "2026-11-10", 100, true, "x"), other_ledger];
        assert_eq!(match_txn(&txn("2026-11-10", 100), &ctx(), &c), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn tie_on_gap_and_particulars_is_ambiguous() {
        let c = [cand(2, "2026-11-11", 100, false, "a"), cand(1, "2026-11-09", 100, false, "b")];
        assert_eq!(
            match_txn(&txn("2026-11-10", 100), &ctx(), &c),
            MatchOutcome::Ambiguous { candidates: vec![1, 2] }
        );
        // Same date twice too.
        let c = [cand(1, "2026-11-10", 100, false, "a"), cand(2, "2026-11-10", 100, false, "b")];
        assert!(matches!(match_txn(&txn("2026-11-10", 100), &ctx(), &c), MatchOutcome::Ambiguous { .. }));
    }

    #[test]
    fn nearest_date_breaks_tie() {
        let c = [cand(1, "2026-11-12", 100, false, "a"), cand(2, "2026-11-11", 100, false, "b")];
        assert_eq!(id_of(&match_txn(&txn("2026-11-10", 100), &ctx(), &c)), 2);
    }

    #[test]
    fn particulars_agreement_breaks_same_date_tie() {
        let mut t = txn("2026-11-10", 100);
        t.counterparty = Some("SWIGGY".into());
        let c = [cand(1, "2026-11-10", 100, false, "UPI/ZOMATO"), cand(2, "2026-11-10", 100, false, "UPI/SWIGGY/123")];
        assert_eq!(id_of(&match_txn(&t, &ctx(), &c)), 2);
        // Both agree: still a tie.
        let c = [cand(1, "2026-11-10", 100, false, "SWIGGY A"), cand(2, "2026-11-10", 100, false, "SWIGGY B")];
        assert!(matches!(match_txn(&t, &ctx(), &c), MatchOutcome::Ambiguous { .. }));
    }

    #[test]
    fn agreement_does_not_outrank_a_nearer_date() {
        let mut t = txn("2026-11-10", 100);
        t.counterparty = Some("SWIGGY".into());
        let c = [cand(1, "2026-11-10", 100, false, "UPI/ZOMATO"), cand(2, "2026-11-11", 100, false, "SWIGGY")];
        assert_eq!(id_of(&match_txn(&t, &ctx(), &c)), 1);
    }

    #[test]
    fn reference_matches_beyond_window_and_beats_window_tie() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("412345678901".into());
        let mut a = cand(1, "2026-11-10", 100, false, "x");
        let b = cand(2, "2026-11-10", 100, false, "y");
        a.statement_narration = Some("UPI/412345678901/SWIGGY".into());
        let c = [a.clone(), b];
        match match_txn(&t, &ctx(), &c) {
            MatchOutcome::Matched { entry_id: 1, matched_on: MatchedOn::Reference, .. } => {}
            o => panic!("{o:?}"),
        }
        // Out of the date window: a reference still matches.
        let mut far = cand(5, "2026-12-30", 100, false, "z");
        far.txn_ref = Some("412345678901".into());
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[far])), 5);
    }

    #[test]
    fn reference_must_be_a_whole_digit_run_not_a_suffix() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("345678".into());
        // A UTR that merely ends with the reference's digits is not a hit,
        // so this falls to the window tier (still unique: a window match).
        let mut utr = cand(1, "2026-11-10", 100, false, "x");
        utr.txn_ref = Some("9999345678".into());
        match match_txn(&t, &ctx(), &[utr.clone()]) {
            MatchOutcome::Matched { matched_on: MatchedOn::Window, .. } => {}
            o => panic!("{o:?}"),
        }
        // With a genuine hit alongside, the genuine one wins by reference.
        let mut real = cand(2, "2026-11-12", 100, false, "y");
        real.statement_narration = Some("IMPS/345678/RENT".into());
        match match_txn(&t, &ctx(), &[utr, real]) {
            MatchOutcome::Matched { entry_id: 2, matched_on: MatchedOn::Reference, .. } => {}
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn reference_ignores_leading_zeros_and_short_refs() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("0012345678".into());
        let mut a = cand(1, "2026-11-20", 100, false, "x");
        a.txn_ref = Some("12345678".into());
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[a.clone()])), 1);
        // 5 digits is below the minimum: no reference tier, and out of window.
        t.reference = Some("12345".into());
        a.txn_ref = Some("12345".into());
        assert!(!matches!(match_txn(&t, &ctx(), &[a]), MatchOutcome::Matched { .. }));
    }

    #[test]
    fn two_reference_hits_are_ambiguous() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("555666777".into());
        let mut a = cand(1, "2026-11-10", 100, false, "x");
        let mut b = cand(2, "2026-11-11", 100, false, "y");
        a.txn_ref = Some("555666777".into());
        b.txn_ref = Some("555666777".into());
        assert_eq!(match_txn(&t, &ctx(), &[b, a]), MatchOutcome::Ambiguous { candidates: vec![1, 2] });
    }

    #[test]
    fn multi_run_reference_is_not_used() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("123456 789012".into());
        let mut a = cand(1, "2026-11-20", 100, false, "x");
        a.txn_ref = Some("123456".into());
        assert!(!matches!(match_txn(&t, &ctx(), &[a]), MatchOutcome::Matched { .. }));
    }

    fn addon_ctx() -> MatchContext {
        MatchContext {
            match_ledger_guid: "L".into(),
            holder: Some(HolderCheck { names: vec!["Asha Rao".into(), "Asha Addon".into()], card: None }),
            coverage_end: None,
        }
    }

    #[test]
    fn holder_mismatch_excludes_and_unverified_flags() {
        let mut other = cand(1, "2026-11-10", 100, false, "x");
        other.entry.card_holder = Some("Ravi Kumar".into());
        assert_eq!(match_txn(&txn("2026-11-10", 100), &addon_ctx(), &[other.clone()]), MatchOutcome::AwaitingStatement);
        let mut mine = cand(2, "2026-11-10", 100, false, "x");
        mine.entry.card_holder = Some("Asha Rao".into());
        match match_txn(&txn("2026-11-10", 100), &addon_ctx(), &[other.clone(), mine]) {
            MatchOutcome::Matched { entry_id: 2, holder_unverified: false, .. } => {}
            o => panic!("{o:?}"),
        }
        // Wrong holder does not even create a tie; no holder column = unverified.
        let unknown = cand(3, "2026-11-10", 100, false, "x");
        match match_txn(&txn("2026-11-10", 100), &addon_ctx(), &[other, unknown]) {
            MatchOutcome::Matched { entry_id: 3, holder_unverified: true, .. } => {}
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn holder_mismatch_also_blocks_reference_tier() {
        let mut t = txn("2026-11-10", 100);
        t.reference = Some("987654321".into());
        let mut other = cand(1, "2026-11-10", 100, false, "x");
        other.entry.card_holder = Some("Ravi Kumar".into());
        other.txn_ref = Some("987654321".into());
        assert_eq!(match_txn(&t, &addon_ctx(), &[other]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn fallback_direction_tries_stated_then_opposite() {
        let mut t = txn("2026-11-10", 100); // stated: debit
        t.direction_fallback = true;
        let credit = cand(1, "2026-11-10", 100, true, "x");
        assert_eq!(id_of(&match_txn(&t, &ctx(), std::slice::from_ref(&credit))), 1);
        // Stated direction wins when both exist.
        let debit = cand(2, "2026-11-10", 100, false, "x");
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[credit.clone(), debit])), 2);
        // Stated ambiguous: do not fall through to the opposite.
        let d1 = cand(3, "2026-11-10", 100, false, "a");
        let d2 = cand(4, "2026-11-10", 100, false, "b");
        assert!(matches!(match_txn(&t, &ctx(), &[credit.clone(), d1, d2]), MatchOutcome::Ambiguous { .. }));
        // Not a fallback: the opposite is never tried.
        t.direction_fallback = false;
        assert_eq!(match_txn(&t, &ctx(), &[credit]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn coverage_decides_awaiting_vs_no_candidate() {
        let t = txn("2026-11-10", 100);
        let mut c = ctx();
        assert_eq!(match_txn(&t, &c, &[]), MatchOutcome::AwaitingStatement);
        c.coverage_end = Some(d("2026-11-12"));
        assert_eq!(match_txn(&t, &c, &[]), MatchOutcome::AwaitingStatement);
        c.coverage_end = Some(d("2026-11-13"));
        assert_eq!(match_txn(&t, &c, &[]), MatchOutcome::NoCandidate);
        c.coverage_end = Some(d("2026-11-01"));
        assert_eq!(match_txn(&t, &c, &[]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn foreign_currency_waits_then_goes_to_work_list() {
        let mut t = txn("2026-11-10", 100);
        t.foreign_currency = true;
        t.currency = "USD".into();
        let c = [cand(1, "2026-11-10", 100, false, "x")];
        // An INR line of the same number is not it.
        assert_eq!(match_txn(&t, &ctx(), &c), MatchOutcome::AwaitingStatement);
        // Not before the statement covers the five days a card may take.
        let short = MatchContext { coverage_end: Some(d("2026-11-14")), ..ctx() };
        assert_eq!(match_txn(&t, &short, &c), MatchOutcome::AwaitingStatement);
        let covered = MatchContext { coverage_end: Some(d("2026-11-15")), ..ctx() };
        assert_eq!(match_txn(&t, &covered, &c), MatchOutcome::ForeignCurrency);
    }

    /// USD 14.99 estimated at ₹1,200.00 (invented).
    fn usd() -> TxnFacts {
        TxnFacts { foreign_currency: true, currency: "USD".into(), fx_estimate: Some(120_000), ..txn("2026-11-10", 1_499) }
    }

    fn on(o: &MatchOutcome) -> MatchedOn {
        match o {
            MatchOutcome::Matched { matched_on, .. } => *matched_on,
            other => panic!("not matched: {other:?}"),
        }
    }

    #[test]
    fn foreign_payment_matches_the_line_in_the_band() {
        let c = [
            cand(1, "2026-11-12", 123_950, false, "EXAMPLE APP"), // +3.3 %, two days later: the purchase
            cand(2, "2026-11-12", 2_169, false, "MARKUP FEE"),    // the bank's markup, far below
            cand(3, "2026-11-12", 390, false, "IGST"),
        ];
        let o = match_txn(&usd(), &ctx(), &c);
        assert_eq!(id_of(&o), 1);
        assert_eq!(on(&o), MatchedOn::FxBand);
    }

    #[test]
    fn band_edges_days_and_side() {
        let t = usd();
        let low = 120_000 * FX_BAND_LOW_BPS / 10_000;
        let high = 120_000 * FX_BAND_HIGH_BPS / 10_000;
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[cand(1, "2026-11-10", low, false, "x")])), 1);
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[cand(1, "2026-11-10", high, false, "x")])), 1);
        assert_eq!(match_txn(&t, &ctx(), &[cand(1, "2026-11-10", low - 1, false, "x")]), MatchOutcome::AwaitingStatement);
        assert_eq!(match_txn(&t, &ctx(), &[cand(1, "2026-11-10", high + 1, false, "x")]), MatchOutcome::AwaitingStatement);
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[cand(1, "2026-11-09", 121_000, false, "x")])), 1);
        assert_eq!(id_of(&match_txn(&t, &ctx(), &[cand(1, "2026-11-15", 121_000, false, "x")])), 1);
        assert_eq!(match_txn(&t, &ctx(), &[cand(1, "2026-11-08", 121_000, false, "x")]), MatchOutcome::AwaitingStatement);
        assert_eq!(match_txn(&t, &ctx(), &[cand(1, "2026-11-16", 121_000, false, "x")]), MatchOutcome::AwaitingStatement);
        assert_eq!(match_txn(&t, &ctx(), &[cand(1, "2026-11-11", 121_000, true, "x")]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn two_lines_in_the_band_are_never_guessed() {
        let c = [cand(1, "2026-11-11", 121_000, false, "x"), cand(2, "2026-11-12", 124_000, false, "y")];
        assert_eq!(match_txn(&usd(), &ctx(), &c), MatchOutcome::Ambiguous { candidates: vec![1, 2] });
    }

    #[test]
    fn printed_foreign_amount_wins_over_the_band() {
        let c = [
            cand(1, "2026-11-11", 121_000, false, "OTHER SHOP"),
            cand(2, "2026-11-12", 129_000, false, "EXAMPLE APP USD 14.99"),
        ];
        let o = match_txn(&usd(), &ctx(), &c);
        assert_eq!(id_of(&o), 2);
        assert_eq!(on(&o), MatchedOn::ForeignAmount);
        // Without an estimate too; and never a longer number or another currency.
        let bare = TxnFacts { fx_estimate: None, ..usd() };
        assert_eq!(id_of(&match_txn(&bare, &ctx(), &[cand(3, "2026-11-11", 1, false, "14.99USD EXAMPLE")])), 3);
        assert_eq!(match_txn(&bare, &ctx(), &[cand(4, "2026-11-11", 1, false, "USD 114.99")]), MatchOutcome::AwaitingStatement);
        assert_eq!(match_txn(&bare, &ctx(), &[cand(5, "2026-11-11", 1, false, "USD 14.995")]), MatchOutcome::AwaitingStatement);
        assert_eq!(match_txn(&bare, &ctx(), &[cand(6, "2026-11-11", 1, false, "EUR 14.99")]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn no_estimate_and_nothing_printed_waits() {
        let bare = TxnFacts { fx_estimate: None, ..usd() };
        assert_eq!(match_txn(&bare, &ctx(), &[cand(1, "2026-11-11", 121_000, false, "x")]), MatchOutcome::AwaitingStatement);
    }

    #[test]
    fn from_protocol_reads_facts() {
        let f = Facts {
            source: crate::sync::protocol::TxnSource::Sms,
            institution: Some("HDFC".into()),
            account_tail: Some("4321".into()),
            account_kind: crate::sync::protocol::AccountKind::CreditCard,
            amount_paise: 12345,
            direction: Direction::Cr,
            currency: Some("USD".into()),
            txn_date: "2026-11-10".into(),
            txn_at: 0,
            counterparty_raw: Some("X".into()),
            merchant_key: "x".into(),
            reference: Some("R".into()),
            ref_type: None,
            balance_paise: None,
            pattern_uid: None,
            direction_source: Some(crate::sync::protocol::DirectionSource::Fallback),
            sms: None,
            mail: None,
            fx: None,
        };
        let t = TxnFacts::from_protocol(&f).unwrap();
        assert!(t.deposit && t.direction_fallback && t.foreign_currency);
        assert_eq!(t.date, d("2026-11-10"));
        let mut bad = f;
        bad.txn_date = "10/11/2026".into();
        assert!(TxnFacts::from_protocol(&bad).is_none());
    }
}
