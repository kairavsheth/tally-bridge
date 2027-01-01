//! Bank-domain adapter for the assignment learner (`crate::learn`): turns an
//! imported statement entry into its **assignment slots** — the transaction
//! type, the ledgers that type needs, the narration — each with the context
//! features and name keywords the classifier needs, and derives the entry's
//! review status. Pure: the DB layer (`db::daybook`) gathers the facts and
//! context, the command layer (`commands::bank_classify`) supplies masters
//! and history. Design: `docs/daybook-classifier.md`.
//!
//! Slots per type (the type itself is always a slot):
//!
//! | type          | slots |
//! |---------------|-------|
//! | normal        | `counterLedger` |
//! | cashContra    | `cashLedger` |
//! | contra        | — (both sides are banks) |
//! | fundTransfer  | `transferPair` (our half of the link) |
//! | crossPosting  | `crossPostCompany`, `crossPostPair`, `crossPostHead` |
//!
//! plus `narration` on every entry, and `opposite` while a contra / fund
//! transfer / cash contra is still *potential* (its opposite not linked).

use crate::learn::{clean, Config, Facet, FeatureBag, Query};
use crate::models::{BankReviewItem, ReviewSlot};

use super::narration::{self, Parsed};

/// The learner domain of bank entries.
pub const DOMAIN: &str = "daybook";

/// Transaction types `(id, label)` — the `type` slot's fixed vocabulary.
pub const TYPES: &[(&str, &str)] = &[
    ("normal", "Normal"),
    ("contra", "Contra"),
    ("cashContra", "Cash contra"),
    ("fundTransfer", "Fund transfer"),
    ("crossPosting", "Cross-posting"),
    // Booked across several ledgers (`db::split`). Never learned: entered with
    // the split editor and reviewed by saving it. Proposed only when the phone
    // said two sides share the payment ([`direct_split`]).
    ("split", "Split"),
];

pub fn type_label(t: &str) -> &'static str {
    TYPES.iter().find(|(id, _)| *id == t).map(|(_, l)| *l).unwrap_or("Normal")
}

/// Which master list a slot draws from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Master {
    /// The type vocabulary.
    Type,
    /// A ledger of the entry's own company (external ones / cash ones).
    Ledger,
    /// A ledger of the cross-posted (target) company.
    TargetLedger,
    /// A company linked to the entry's company.
    Company,
    /// An intercompany link, named by our half's ledger GUID.
    Link,
    /// The opposite entry of a potential transfer (not learned).
    Entry,
    /// A narration template.
    Narration,
    /// A split entry's lines (entered with the split editor; not learned).
    Split,
}

impl Master {
    pub fn as_str(self) -> &'static str {
        match self {
            Master::Type => "type",
            Master::Ledger | Master::TargetLedger => "ledger",
            Master::Company => "company",
            Master::Link => "link",
            Master::Entry => "entry",
            Master::Narration => "narration",
            Master::Split => "split",
        }
    }
}

/// The facts about an entry that decide its slots and their current values
/// (cheap: built from the stored row, no context needed — the push gate uses
/// it too).
#[derive(Debug, Clone, Default)]
pub struct EntryFacts {
    pub id: i64,
    pub company: String,
    /// The current type (see [`TYPES`]).
    pub kind: String,
    /// A contra / fund transfer / cash contra whose opposite (or
    /// confirmation) is still pending.
    pub potential: bool,
    /// The open (non-bank) side's ledger: the counterpart of a normal entry,
    /// the cash ledger, or our half of a transfer / cross-posting pair.
    pub open_ledger: Option<(String, String)>,
    /// The user's narration ("" = keep the statement narration).
    pub narration: String,
    /// A cross-posting's mirror: (its company, its external head).
    pub mirror_company: Option<String>,
    pub mirror_head: Option<(String, String)>,
    /// A split entry's lines: (fingerprint, summary) — `db::split`.
    pub split: Option<(String, String)>,
    pub deleted: bool,
    pub pushed: bool,
    pub is_mirror: bool,
}

/// One slot of an entry (before candidates and verdicts are attached).
#[derive(Debug, Clone)]
pub struct SlotDef {
    pub slot: &'static str,
    pub field: &'static str,
    pub master: Master,
    pub label: String,
    pub required: bool,
    /// The current value: (id, display name). For the narration slot the id
    /// is [`narration_value_id`] of the stored narration.
    pub current: Option<(String, String)>,
}

/// The id a narration *value* is compared by (verdict vs stored text):
/// `stmt` for blank (the statement narration), else `n:` + the text.
pub fn narration_value_id(narration: &str) -> String {
    let t = narration.trim();
    if t.is_empty() {
        narration::STATEMENT_TEMPLATE.into()
    } else {
        format!("n:{t}")
    }
}

/// The slots an entry of type `kind` has (`facts` supplies current values;
/// pass a different `kind` to preview the slots a type change would need —
/// they then start empty).
pub fn slots_for(facts: &EntryFacts, kind: &str) -> Vec<SlotDef> {
    let same = kind == facts.kind;
    let cur = |v: &Option<(String, String)>| if same { v.clone() } else { None };
    let mut out = vec![SlotDef {
        slot: "type",
        field: "type",
        master: Master::Type,
        label: "Transaction type".into(),
        required: true,
        current: Some((facts.kind.clone(), type_label(&facts.kind).into())),
    }];
    if same && facts.potential {
        out.push(SlotDef {
            slot: "opposite",
            field: "opposite",
            master: Master::Entry,
            label: if kind == "cashContra" {
                "Confirm cash withdrawal / deposit".into()
            } else {
                "Opposite entry".into()
            },
            required: true,
            current: None,
        });
    } else {
        match kind {
            "normal" => out.push(SlotDef {
                slot: "counterLedger",
                field: "counterLedger",
                master: Master::Ledger,
                label: "Counterpart ledger".into(),
                required: true,
                current: cur(&facts.open_ledger),
            }),
            "cashContra" => out.push(SlotDef {
                slot: "cashLedger",
                field: "cashLedger",
                master: Master::Ledger,
                label: "Cash ledger".into(),
                required: true,
                current: cur(&facts.open_ledger),
            }),
            "split" => out.push(SlotDef {
                slot: "splitLines",
                field: "splitLines",
                master: Master::Split,
                label: "Split across ledgers".into(),
                required: true,
                current: cur(&facts.split),
            }),
            "contra" => {
                if !same {
                    out.push(opposite_slot());
                }
            }
            "fundTransfer" => {
                if !same {
                    out.push(opposite_slot());
                }
                out.push(SlotDef {
                    slot: "transferPair",
                    field: "transferPair",
                    master: Master::Link,
                    label: "Loan / add-on ledger (linked pair)".into(),
                    required: true,
                    current: cur(&facts.open_ledger),
                });
            }
            "crossPosting" => {
                out.push(SlotDef {
                    slot: "crossPostCompany",
                    field: "crossPostCompany",
                    master: Master::Company,
                    label: "Cross-posted to company".into(),
                    required: true,
                    current: if same {
                        facts.mirror_company.clone().map(|c| (c.clone(), c))
                    } else {
                        None
                    },
                });
                out.push(SlotDef {
                    slot: "crossPostPair",
                    field: "crossPostPair",
                    master: Master::Link,
                    label: "Loan / add-on ledger (linked pair)".into(),
                    required: true,
                    current: cur(&facts.open_ledger),
                });
                out.push(SlotDef {
                    slot: "crossPostHead",
                    field: "crossPostHead",
                    master: Master::TargetLedger,
                    label: "Ledger in the cross-posted company".into(),
                    required: true,
                    current: cur(&facts.mirror_head),
                });
            }
            _ => {}
        }
    }
    let n = facts.narration.trim();
    out.push(SlotDef {
        slot: "narration",
        field: "narration",
        master: Master::Narration,
        label: "Narration".into(),
        required: true,
        current: Some((
            narration_value_id(n),
            if n.is_empty() { "(statement narration)".into() } else { n.to_string() },
        )),
    });
    out
}

fn opposite_slot() -> SlotDef {
    SlotDef {
        slot: "opposite",
        field: "opposite",
        master: Master::Entry,
        label: "Opposite entry".into(),
        required: true,
        current: None,
    }
}

/// The entry's slots as it stands.
pub fn slots(facts: &EntryFacts) -> Vec<SlotDef> {
    slots_for(facts, &facts.kind)
}

// --- Review status -----------------------------------------------------------

/// Whether a slot still wants a human decision (mirrors `slotPending` in
/// `components/SlotReview.tsx`).
pub fn slot_pending(s: &ReviewSlot) -> bool {
    match s.state.as_deref() {
        Some("reviewed") => false,
        Some("auto" | "suggested" | "conflict") => true,
        _ => s.required,
    }
}

/// An entry's review status from its (verdict-annotated) slots. The type
/// row is *implicit* while it agrees with the entry (no change proposed): it
/// is hidden and confirmed together with the entry's last row — unless it is
/// the only thing left, then it shows so it can be confirmed.
pub fn entry_status(facts: &EntryFacts, slots: &mut [ReviewSlot], classified: bool) -> BankReviewItem {
    let implicit_type = |s: &ReviewSlot| s.field == "type" && s.state.as_deref() != Some("conflict");
    let others_pending = slots.iter().any(|s| s.field != "type" && slot_pending(s));
    for s in slots.iter_mut() {
        s.hidden = implicit_type(s) && (others_pending || s.state.as_deref() == Some("reviewed"));
    }
    let counted = |s: &&ReviewSlot| slot_pending(s) && !s.hidden;
    let to_assign = slots.iter().filter(counted).filter(|s| s.current_id.is_none()).count();
    let to_review = slots.iter().filter(counted).filter(|s| s.current_id.is_some()).count();
    let status = if facts.deleted {
        "deleted"
    } else if facts.pushed {
        "pushed"
    } else if !classified {
        "unclassified"
    } else if facts.potential {
        "potential"
    } else if to_assign > 0 {
        "toAssign"
    } else if to_review > 0 || slots.iter().any(slot_pending) {
        "toReview"
    } else {
        "reviewed"
    };
    BankReviewItem {
        entry_id: facts.id,
        status: status.into(),
        entry_type: facts.kind.clone(),
        to_review,
        to_assign,
        slots: slots.to_vec(),
    }
}

/// Annotate a slot with its stored verdict, comparing the verdict's value with
/// the slot's current one: a reviewed value that no longer matches (changed
/// in the Day Book after review) is back to review.
pub fn review_slot(def: &SlotDef, verdict: Option<&crate::models::SlotAssignment>) -> ReviewSlot {
    let current_id = def.current.as_ref().map(|c| c.0.clone());
    let mut state = verdict.map(|v| v.state.clone());
    let mut reason = verdict.and_then(|v| v.reason.clone());
    if let Some(v) = verdict {
        let same = v.label_id.is_some() && v.label_id == current_id;
        match v.state.as_str() {
            "reviewed" if !same => {
                state = Some("auto".into());
                reason = Some("changed after review — check it again".into());
            }
            "auto" if !same && def.field != "type" => {
                state = Some(if current_id.is_some() { "conflict" } else { "suggested" }.into());
            }
            _ => {}
        }
    }
    ReviewSlot {
        slot: def.slot.into(),
        field: def.field.into(),
        master: def.master.as_str().into(),
        label: def.label.clone(),
        required: def.required,
        current_id,
        current_name: def.current.as_ref().map(|c| c.1.clone()),
        state,
        assigned_id: verdict.and_then(|v| v.label_id.clone()),
        assigned_name: verdict.and_then(|v| v.label_name.clone()),
        confidence: verdict.map(|v| v.confidence).unwrap_or(0.0),
        suggestions: verdict.map(|v| v.suggestions.clone()).unwrap_or_default(),
        reason,
        roles: Vec::new(),
        hidden: false,
    }
}

// --- Feasibility -------------------------------------------------------------

/// What makes each type possible for an entry (gathered by the DB layer).
#[derive(Debug, Clone, Default)]
pub struct Feasibility {
    /// Same-company opposite candidates exist, or the narration names one of
    /// the company's other accounts.
    pub contra: bool,
    /// The company has a cash ledger.
    pub cash_ledger: bool,
    /// An other-company opposite (or a named account there) exists **and** a
    /// link to that company exists.
    pub fund_transfer: bool,
    /// The company has at least one intercompany link.
    pub links: bool,
}

/// The types an entry may take (its current type always included).
pub fn feasible_types(current: &str, f: &Feasibility) -> Vec<&'static str> {
    TYPES
        .iter()
        .map(|(t, _)| *t)
        .filter(|t| {
            *t == current
                || match *t {
                    "normal" => true,
                    "contra" => f.contra,
                    "cashContra" => f.cash_ledger,
                    "fundTransfer" => f.fund_transfer,
                    "crossPosting" => f.links,
                    // Split is entered with the split editor, never a type change.
                    _ => false,
                }
        })
        .collect()
}

/// The direct cross-posting proposal: the phone said the spend was made on
/// behalf of another company (`ctx.on_behalf_of`), or a card fee line's
/// purchase was cross-posted ([`cross_post_target`]). When the entry is a plain
/// one, cross-posting is feasible and the entry's company is linked to that
/// company, returns it — the `type` slot then proposes "Cross-posting →
/// company" at once, without two consistent past decisions. Only ever a
/// proposal (applied through `convert_bank_entry` on accept).
pub fn direct_cross_post(
    ctx: &Context,
    current: &str,
    feasible: &[&str],
    linked_companies: &[String],
) -> Option<String> {
    let target = cross_post_target(ctx)?;
    (current == "normal"
        && feasible.contains(&"crossPosting")
        && linked_companies.iter().any(|c| c == target))
    .then(|| target.to_string())
}

/// The company an entry should be cross-posted to without history: the one
/// the phone says it was paid on behalf of, else — for a card fee line — the
/// company its purchase was cross-posted to (unless the phone said "for this
/// company").
pub fn cross_post_target(ctx: &Context) -> Option<&str> {
    ctx.on_behalf_of_other().or_else(|| {
        if ctx.on_behalf_of_self() {
            return None;
        }
        ctx.card_fee
            .as_ref()
            .filter(|f| f.purchase_kind == "crossPosting")
            .and_then(|f| f.cross_post_company.as_deref())
            .filter(|c| *c != ctx.company)
    })
}

/// The direct cash-contra proposal: the user marked the transaction a **cash
/// withdrawal** on the phone. When the entry is a plain one and a cash
/// ledger exists, the `type` slot proposes "Cash contra" at once (only ever a
/// proposal, like [`direct_cross_post`]).
pub fn direct_cash_contra(ctx: &Context, current: &str, feasible: &[&str]) -> bool {
    current == "normal"
        && feasible.contains(&"cashContra")
        && ctx.mobile.as_ref().and_then(MobileContext::kind) == Some("cashWithdrawal")
}

/// The company that bears a part, when it isn't the entry's own: the one the
/// phone named, else the payer's (an add-on holder's own share of a line on
/// the primary card belongs in the holder's books).
pub fn part_company<'a>(ctx: &'a Context, part: &'a crate::sync::protocol::Part) -> Option<&'a str> {
    part.on_behalf_of
        .as_deref()
        .or_else(|| ctx.mobile.as_ref().and_then(|m| m.payer.as_deref()))
        .filter(|c| *c != ctx.company)
}

/// The direct split proposal: the phone said two sides share the payment, the
/// parts add up to the entry, and the entry's company is linked to each other
/// company bearing one. Only ever a proposal: saving the split editor applies
/// it. Returns the parts to start the editor with.
pub fn direct_split<'a>(ctx: &'a Context, current: &str, linked_companies: &[String]) -> &'a [crate::sync::protocol::Part] {
    let Some(parts) = ctx.mobile.as_ref().map(|m| m.parts.as_slice()) else { return &[] };
    let fits = current == "normal"
        && parts.len() >= 2
        && ctx.direction == "dr"
        && parts.iter().map(|p| p.amount_paise).sum::<i64>() == ctx.amount
        && parts.iter().filter_map(|p| part_company(ctx, p)).all(|c| linked_companies.iter().any(|l| l == c));
    if fits { parts } else { &[] }
}

/// The type slot decides from history alone, and only proposes a change when
/// clearly sure (a wrong type creates mirrors and links): at least two
/// consistent past decisions in a near-identical context (score ≥ 1.5) and a
/// 75 % share against the runner-up.
pub fn type_config() -> Config {
    Config { name_weight: 0.0, auto_min_score: 1.5, auto_min_share: 0.75, ..Config::default() }
}

// --- Context features -------------------------------------------------------

/// Everything known about an entry beyond its facts — the classifier's input
/// (design §3). Built by `db::daybook::context`.
#[derive(Debug, Clone, Default)]
pub struct Context {
    pub company: String,
    pub account: String,
    /// bank | bankOd | addonCard | other
    pub account_kind: String,
    pub account_parent: Option<String>,
    /// cr (deposit) | dr (withdrawal)
    pub direction: String,
    pub amount: i64,
    pub date: chrono::NaiveDate,
    pub parsed: Parsed,
    /// Raw statement columns (header, value).
    pub raw: Vec<(String, String)>,
    /// Who used the card (`metadata.cardHolder`; card statements).
    pub card_holder: Option<String>,
    pub expense: Option<ExpenseContext>,
    /// Import-time transfer detection: (kind, cleared by user).
    pub detection: Option<(String, bool)>,
    /// The same counterparty (± amount) was seen on this account in an
    /// earlier month.
    pub recurring: bool,
    pub recurring_same_amount: bool,
    /// The phone's "given name" for the payee (`metadata.mobile.givenName`).
    pub given_name: Option<String>,
    /// The company the phone says the spend was made on behalf of
    /// (`metadata.mobile.onBehalfOf`, a company GUID) — may be the entry's own.
    pub on_behalf_of: Option<String>,
    /// Everything else the phone (Kharcha) knows about the transaction.
    pub mobile: Option<MobileContext>,
    /// This entry is a card fee line (a markup or its GST) linked to a
    /// purchase (`db::card_fees`): how that purchase is booked.
    pub card_fee: Option<CardFeeContext>,
}

/// A card fee line's purchase, as booked: the fee follows it — the same
/// ledger, the same cross-posting — and its narration names it. Built by
/// `db::daybook::context` from `card_fee_links`.
#[derive(Debug, Clone, Default)]
pub struct CardFeeContext {
    /// `markup` | `gst` (a fee line), `refund` | `refundMarkup` | `refundGst`
    /// (a refund line, `db::card_refunds`).
    pub role: String,
    /// The fee's rate on the purchase, in basis points.
    pub rate_bps: u32,
    pub purchase_date: chrono::NaiveDate,
    pub purchase_amount: i64,
    /// What the purchase is called in a narration: its own narration, else
    /// the payee read from its statement narration, else that narration.
    pub purchase_label: String,
    /// The purchase's type (see [`TYPES`]).
    pub purchase_kind: String,
    /// A normal purchase's ledger.
    pub ledger: Option<(String, String)>,
    /// A cross-posted purchase: its company and the head there.
    pub cross_post_company: Option<String>,
    pub cross_post_head: Option<(String, String)>,
}

impl CardFeeContext {
    /// The narration proposed for the fee line: "Card fee (1.75%) on Store,
    /// ₹4,000.00 on 2 May 2026" / "GST on card fee on …"; for a refund line
    /// "Refund on Store, …" / "Card fee refund on …" / "GST refund on card fee on …". ("Card fee", not
    /// "markup": a fuel surcharge or cash-advance fee links the same way.)
    pub fn narration(&self) -> String {
        let what = match self.role.as_str() {
            "gst" => "GST on card fee".to_string(),
            "refund" => "Refund".to_string(),
            "refundMarkup" => "Card fee refund".to_string(),
            "refundGst" => "GST refund on card fee".to_string(),
            _ => format!("Card fee ({})", percent(self.rate_bps)),
        };
        format!(
            "{what} on {}, {} on {}",
            self.purchase_label.trim(),
            inr(self.purchase_amount),
            self.purchase_date.format("%-d %b %Y")
        )
    }
}

/// "1.75%", "2%".
pub fn percent(bps: u32) -> String {
    let s = format!("{}.{:02}", bps / 100, bps % 100);
    format!("{}%", s.trim_end_matches('0').trim_end_matches('.'))
}

/// "₹1,23,456.78" (Indian grouping).
pub fn inr(paise: i64) -> String {
    let (sign, p) = if paise < 0 { ("−", -paise) } else { ("", paise) };
    let rupees = (p / 100).to_string();
    let mut out = String::new();
    let (head, tail) = if rupees.len() > 3 { rupees.split_at(rupees.len() - 3) } else { ("", rupees.as_str()) };
    let head_chars: Vec<char> = head.chars().collect();
    for (i, c) in head_chars.iter().enumerate() {
        if i > 0 && (head_chars.len() - i) % 2 == 0 {
            out.push(',');
        }
        out.push(*c);
    }
    if !head.is_empty() {
        out.push(',');
    }
    out.push_str(tail);
    format!("{sign}₹{out}.{:02}", p % 100)
}

/// The phone's facts and input beyond the given name / on-behalf-of (which
/// sit on [`Context`]): the SMS parser's payee identity and channel, the
/// user's transaction kind, how money received was classified, and when it
/// happened. Category / tags / notes arrive as `metadata.expense` like an
/// expense report's ([`ExpenseContext`]). Built by `db::daybook::context`
/// from `metadata.mobile` + the linked `mobile_txns` row.
#[derive(Debug, Clone, Default)]
pub struct MobileContext {
    /// The SMS's raw payee / payer text (`facts.counterpartyRaw`).
    pub counterparty: Option<String>,
    /// The phone's normalised merchant identity (`facts.merchantKey`) — the
    /// same payee across UPI handles, card descriptors and spellings.
    pub merchant_key: Option<String>,
    /// The SMS channel (`facts.refType`: upi / imps / neft / card …).
    pub ref_type: Option<String>,
    /// The user's kind (`input.kind`): expense / income / ownTransfer /
    /// cashWithdrawal / notMine.
    pub kind: Option<String>,
    /// Money received: `income` / `settlement`.
    pub receipt_type: Option<String>,
    /// With a settlement: `refund` / `split` / `reimbursement` / …
    pub settlement_reason: Option<String>,
    /// When it happened (`facts.txnAt`, epoch ms), for time-of-day / weekend.
    pub txn_at: Option<i64>,
    /// Who it was with (`input.people`, confirmed): one key per person —
    /// `co:<company GUID>` for family with a company, else `n:<name>` with
    /// case and spacing ignored (`mobile::people::person_key`). A learner
    /// input only: it never raises a proposal and never enters a narration.
    pub people: Vec<String>,
    /// `input.people.for`: ride / split / other.
    pub people_for: Option<String>,
    /// The user said "Just me" (`people.with` empty).
    pub alone: bool,
    /// The family place it was for (`input.place.id`, confirmed). Keyed by id
    /// so a renamed place keeps what was learned; the name is never an input.
    /// A learner input only, like `people`.
    pub place: Option<String>,
    /// That place's "no splits here" switch.
    pub place_no_splits: bool,
    /// The two sides' shares (`input.parts`, confirmed). Not a learner input:
    /// they raise the split proposal ([`direct_split`]) and nothing else.
    pub parts: Vec<crate::sync::protocol::Part>,
    /// The company of the phone that sent it (`mobile_txns.company`): who
    /// paid, by Kharcha's pairing (a person's phone is their company). On an
    /// add-on card it is the add-on holder, while the line is booked on the
    /// primary card in the primary holder's company.
    pub payer: Option<String>,
}

fn non_blank(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

impl MobileContext {
    pub fn counterparty(&self) -> Option<&str> {
        non_blank(&self.counterparty)
    }
    pub fn merchant_key(&self) -> Option<&str> {
        non_blank(&self.merchant_key)
    }
    pub fn kind(&self) -> Option<&str> {
        non_blank(&self.kind)
    }
    pub fn receipt_type(&self) -> Option<&str> {
        non_blank(&self.receipt_type)
    }
    pub fn settlement_reason(&self) -> Option<&str> {
        non_blank(&self.settlement_reason)
    }

    /// (time-of-day bucket, weekend) in IST.
    fn when(&self) -> Option<(&'static str, bool)> {
        use chrono::{Datelike, Timelike};
        let ist = chrono::FixedOffset::east_opt(5 * 3600 + 1800)?;
        let t = chrono::DateTime::from_timestamp_millis(self.txn_at?)?.with_timezone(&ist);
        let bucket = match t.hour() {
            5..=10 => "morning",
            11..=15 => "midday",
            16..=20 => "evening",
            _ => "night",
        };
        Some((bucket, t.weekday().number_from_monday() >= 6))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExpenseContext {
    pub category: Option<String>,
    pub tags: Option<String>,
    pub comment: Option<String>,
    /// Remaining expense-report columns (header, value).
    pub columns: Vec<(String, String)>,
}

impl Context {
    /// The add-on / card-holder name: the stored one, else (older imports) a
    /// raw column whose header names it, without its "[Card No : …]" tail.
    pub fn holder(&self) -> Option<&str> {
        if let Some(h) = self.card_holder.as_deref().filter(|h| !h.trim().is_empty()) {
            return Some(h);
        }
        self.raw
            .iter()
            .find(|(h, v)| {
                let h = h.to_lowercase();
                !v.trim().is_empty() && (h.contains("addon") || h.contains("add-on") || h.contains("holder"))
            })
            .map(|(_, v)| v.split(['[', '(']).next().unwrap_or(v).trim())
    }

    /// The phone's given name, trimmed and non-blank.
    pub fn given_name(&self) -> Option<&str> {
        self.given_name.as_deref().map(str::trim).filter(|g| !g.is_empty())
    }

    /// The company the spend was made on behalf of, when it is *another*
    /// company than the entry's own (on behalf of oneself says nothing).
    pub fn on_behalf_of_other(&self) -> Option<&str> {
        self.on_behalf_of
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty() && *c != self.company)
    }

    /// The paying phone's company, when it is *another* company than the
    /// entry's own: an add-on holder's spend on the primary card, or a backup
    /// copy from another holder's phone. A learner input only (history must
    /// show where such spends go); it never raises a proposal by itself.
    pub fn paid_by_other(&self) -> Option<&str> {
        self.mobile
            .as_ref()
            .and_then(|m| m.payer.as_deref())
            .map(str::trim)
            .filter(|c| !c.is_empty() && !self.company.is_empty() && *c != self.company)
    }

    /// The phone explicitly said the spend was for the entry's **own**
    /// company (Kharcha leaves the field blank unless the user picks one, so
    /// this is a deliberate statement: "not a cross-posting").
    pub fn on_behalf_of_self(&self) -> bool {
        self.on_behalf_of.as_deref().map(str::trim) == Some(self.company.as_str()) && !self.company.is_empty()
    }

    fn category(&self) -> Option<&str> {
        self.expense.as_ref().and_then(|e| non_blank(&e.category))
    }

    fn amount_bucket(&self) -> String {
        // ₹ bands on a log scale: <100, <1k, <10k, <1L, <10L, ≥10L.
        let rupees = self.amount / 100;
        let band = match rupees {
            r if r < 100 => "lt100",
            r if r < 1_000 => "lt1k",
            r if r < 10_000 => "lt10k",
            r if r < 100_000 => "lt1l",
            r if r < 1_000_000 => "lt10l",
            _ => "ge10l",
        };
        band.into()
    }

    fn round_amount(&self) -> bool {
        self.amount > 0 && self.amount % 100_000 == 0
    }
}

/// Extra facts a dependent slot is decided under.
#[derive(Debug, Clone, Default)]
pub struct Under<'a> {
    /// The (current or proposed) type.
    pub kind: &'a str,
    /// The cross-posted company (for the pair / head slots).
    pub target_company: Option<&'a str>,
}

/// The classifier query for a slot (design §5.2).
pub fn query(field: &str, ctx: &Context, under: &Under) -> Query {
    let mut bag = FeatureBag::new();
    // Per-field weights: (counterparty, handles, channel, direction, account,
    // account kind, category, tags, comment, remarks, holder, small facts,
    // type, target company, own company).
    let w: [f32; 15] = match field {
        "counterLedger" | "crossPostHead" | "cashLedger" => {
            [1.0, 0.8, 0.4, 0.5, 0.3, 0.2, 1.0, 0.6, 0.4, 0.4, 0.2, 0.2, 0.5, 0.6, 0.2]
        }
        "type" => [0.6, 0.5, 0.5, 0.4, 0.5, 0.4, 0.6, 0.4, 0.2, 0.3, 0.4, 0.3, 0.0, 0.0, 0.3],
        "crossPostCompany" => [0.6, 0.5, 0.2, 0.2, 0.6, 0.5, 0.8, 0.8, 0.4, 0.2, 0.8, 0.1, 0.0, 0.0, 0.4],
        "transferPair" | "crossPostPair" => {
            [0.3, 0.3, 0.2, 0.3, 0.5, 0.5, 0.2, 0.3, 0.0, 0.0, 0.6, 0.0, 0.5, 0.6, 0.4]
        }
        "narration" => [0.8, 0.6, 0.5, 0.4, 0.3, 0.0, 0.6, 0.3, 0.3, 0.5, 0.0, 0.2, 0.6, 0.0, 0.2],
        _ => [0.0; 15],
    };
    let [w_cp, w_handle, w_chan, w_dir, w_acc, w_acck, w_cat, w_tag, w_cmt, w_rest, w_holder, w_small, w_type, w_tco, w_co] =
        w;
    // The phone's given name weighs like the statement counterparty where
    // that decides the ledger, and in narration candidates; the "on behalf
    // of" company is the user's own statement, an exact feature for the type
    // and the cross-posted company.
    let w_given = match field {
        "counterLedger" | "crossPostHead" | "narration" => w_cp,
        _ => 0.0,
    };
    let w_obo = match field {
        "type" => 0.6,
        "crossPostCompany" => 0.9,
        "transferPair" | "crossPostPair" => 0.5,
        _ => 0.0,
    };
    // Who paid, when it is another company's phone (an add-on holder's spend
    // on the primary card): what history did with that payer's spends.
    let w_payer = match field {
        "type" => 0.5,
        "crossPostCompany" => 0.8,
        "transferPair" | "crossPostPair" => 0.5,
        _ => 0.0,
    };
    // The phone's other inputs, per field: (merchant key, SMS counterparty,
    // user kind, receipt type / settlement reason, time of day).
    let (w_mk, w_smscp, w_kind, w_rt, w_when) = match field {
        "counterLedger" | "crossPostHead" => (w_handle, w_cp * 0.7, 0.5, 0.8, w_small * 0.5),
        "cashLedger" => (0.2, 0.2, 0.3, 0.0, 0.0),
        "type" => (0.5, 0.3, 0.8, 0.4, 0.0),
        "crossPostCompany" => (0.5, 0.3, 0.2, 0.2, 0.0),
        "transferPair" | "crossPostPair" => (0.2, 0.2, 0.3, 0.0, 0.0),
        "narration" => (0.6, w_cp * 0.7, 0.3, 0.5, 0.0),
        _ => (0.0, 0.0, 0.0, 0.0, 0.0),
    };
    // Who it was with: a family member's company says most about where a
    // shared spend goes (the cross-posted company / pair), any person about
    // the ledger and the type; why they were asked (ride / split) too.
    let (w_ppl, w_pfor) = match field {
        "counterLedger" | "crossPostHead" => (0.5, 0.4),
        "type" => (0.5, 0.5),
        "crossPostCompany" => (0.8, 0.3),
        "transferPair" | "crossPostPair" => (0.4, 0.2),
        _ => (0.0, 0.0),
    };
    // Which family place it was for: mostly the ledger (a place's upkeep head)
    // and which company it is booked under.
    let w_plc = match field {
        "counterLedger" | "crossPostHead" => 0.7,
        "crossPostCompany" => 0.7,
        "type" => 0.5,
        "transferPair" | "crossPostPair" => 0.4,
        _ => 0.0,
    };
    let p = &ctx.parsed;
    if let Some(cp) = &p.counterparty {
        bag.text("cp", cp, w_cp);
    }
    if let Some(g) = ctx.given_name() {
        bag.text("given", g, w_given);
    }
    if let Some(c) = ctx.on_behalf_of_other() {
        bag.exact("obo", c, w_obo);
    } else if ctx.on_behalf_of_self() {
        bag.cat("obo", "self", w_obo * 0.7);
    }
    if let Some(c) = ctx.paid_by_other() {
        bag.exact("payer", c, w_payer);
    }
    if let Some(m) = &ctx.mobile {
        if let Some(k) = m.merchant_key() {
            bag.exact("mk", k, w_mk);
        }
        if let Some(c) = m.counterparty() {
            bag.text("smscp", c, w_smscp);
        }
        if let Some(r) = non_blank(&m.ref_type) {
            bag.cat("smsch", r, w_chan * 0.5);
        }
        if let Some(k) = m.kind() {
            bag.cat("mkind", k, w_kind);
        }
        if let Some(r) = m.receipt_type() {
            bag.cat("rt", r, w_rt);
            if let Some(sr) = m.settlement_reason() {
                bag.cat("sr", sr, w_rt * 0.75);
            }
        }
        if let Some((bucket, weekend)) = m.when() {
            bag.cat("tod", bucket, w_when);
            if weekend {
                bag.cat("wkend", "yes", w_when);
            }
        }
        for key in &m.people {
            bag.cat("ppl", key, w_ppl);
        }
        if m.alone {
            bag.cat("ppl", "alone", w_ppl);
        }
        if let Some(r) = non_blank(&m.people_for) {
            bag.cat("pfor", r, w_pfor);
        }
        if let Some(id) = non_blank(&m.place) {
            bag.exact("plc", id, w_plc);
            if m.place_no_splits {
                bag.cat("pns", "yes", w_plc * 0.5);
            }
        }
    }
    if let Some(v) = &p.vpa {
        bag.exact("vpa", v, w_handle);
    }
    if let Some(b) = &p.ifsc_bank {
        bag.cat("ifsc", b, w_handle * 0.5);
    }
    bag.cat("chan", p.channel, w_chan);
    if p.reversal {
        bag.cat("rev", "yes", w_chan);
    }
    bag.cat("dir", &ctx.direction, w_dir)
        .exact("acc", &ctx.account, w_acc)
        .cat("acck", &ctx.account_kind, w_acck);
    if let Some(e) = &ctx.expense {
        bag.text("cat", e.category.as_deref().unwrap_or(""), w_cat);
        for t in split_tags(e.tags.as_deref().unwrap_or("")) {
            bag.text("tag", &t, w_tag);
        }
        bag.text("cmt", e.comment.as_deref().unwrap_or(""), w_cmt);
        bag.cat("enriched", "yes", w_small);
    }
    if !p.rest.is_empty() {
        bag.text("narr", &p.rest.join(" "), w_rest);
    }
    if let Some(h) = ctx.holder() {
        bag.text("holder", h, w_holder);
    }
    if let Some(parent) = &ctx.account_parent {
        bag.cat("accp", parent, w_acck * 0.5);
    }
    // Columns we don't understand still say something, faintly: the bank's
    // own transaction code / remarks, the tracker's payee / mode / notes.
    let known = |h: &str| {
        let h = h.to_lowercase();
        ["date", "balance", "amount", "debit", "credit", "withdrawal", "deposit", "narration", "particular", "description", "ref", "chq", "cheque"]
            .iter()
            .any(|k| h.contains(k))
    };
    for (h, v) in ctx.raw.iter().filter(|(h, _)| !known(h)) {
        bag.text(&format!("raw.{}", clean::compact(h)), v, w_rest * 0.3);
    }
    if let Some(e) = &ctx.expense {
        for (h, v) in e.columns.iter().filter(|(h, _)| !known(h)) {
            let hk = clean::compact(h);
            if !matches!(hk.as_str(), "category" | "tags" | "tag" | "comment" | "account") {
                bag.text(&format!("exp.{hk}"), v, w_rest * 0.3);
            }
        }
    }
    bag.cat("amt", &ctx.amount_bucket(), w_small);
    if ctx.round_amount() {
        bag.cat("round", "yes", w_small);
    }
    if ctx.recurring {
        bag.cat("recur", if ctx.recurring_same_amount { "sameamt" } else { "yes" }, w_small);
    }
    if let Some((kind, cleared)) = &ctx.detection {
        bag.cat("det", &format!("{kind}{}", if *cleared { "-cleared" } else { "" }), w_small.max(0.3));
    }
    if w_type > 0.0 && !under.kind.is_empty() {
        bag.cat("type", under.kind, w_type);
    }
    if let Some(t) = under.target_company {
        bag.exact("tco", t, w_tco);
    }
    bag.exact("co", &ctx.company, w_co);

    // Name keywords, matched against candidate master names.
    let mut keywords: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        for k in clean::keywords(s) {
            if !keywords.contains(&k) {
                keywords.push(k);
            }
        }
    };
    match field {
        "counterLedger" | "crossPostHead" | "cashLedger" => {
            if let Some(cp) = &p.counterparty {
                push(cp);
            }
            if field != "cashLedger" {
                if let Some(g) = ctx.given_name() {
                    push(g);
                }
                if let Some(m) = &ctx.mobile {
                    push(m.merchant_key().unwrap_or(""));
                    push(m.counterparty().unwrap_or(""));
                }
            }
            if let Some(e) = &ctx.expense {
                push(e.category.as_deref().unwrap_or(""));
                push(e.tags.as_deref().unwrap_or(""));
            }
            push(&p.rest.join(" "));
            if field == "cashLedger" {
                push("cash");
            }
        }
        "crossPostCompany" => {
            if let Some(e) = &ctx.expense {
                push(e.tags.as_deref().unwrap_or(""));
                push(e.category.as_deref().unwrap_or(""));
                push(e.comment.as_deref().unwrap_or(""));
            }
            if let Some(h) = ctx.holder() {
                push(h);
            }
        }
        _ => {}
    }
    Query { features: bag.build(), keywords, required: Vec::new(), exact: Vec::new(), facets: facets(field, ctx) }
}

/// The facets of a slot (see `learn::Facet`): the inputs that, on their own,
/// map to a value often enough to deserve their own vote — weighed by how
/// directly the user states them and how stable the mapping is in practice.
///
/// * Ledger rows: the **category** is the user's own classification and the
///   most stable mapping to a ledger (1.2); the **merchant key** and the
///   phone's **given name** identify the payee (1.0 / 0.9), the UPI handle
///   too (0.8); the statement / SMS counterparty text is noisier (0.6); tags
///   are weak (0.4). Scoped to the **direction**, so a refund of a category
///   never votes with its spends.
/// * Type: **on behalf of** decides cross-posting (1.2 — the user's explicit
///   statement); the phone's kind (ownTransfer / cashWithdrawal …) 0.8; the
///   merchant's habit 0.6.
/// * The **paying phone's company**, when another company's (an add-on
///   holder's spend on the primary card): type 1.0, cross-posted company 1.2,
///   linked pair 0.8. Learned only: with no history it votes nothing.
/// * Cross-posted company: **on behalf of** dominates (1.5); the card holder
///   (add-on spends) 0.6, tags / merchant / category weaker.
/// * Linked pair: on behalf of (0.8) and the holder (0.5).
/// * Narration: the payee and category templates (0.6 / 0.5).
pub fn facets(field: &str, ctx: &Context) -> Vec<Facet> {
    let m = ctx.mobile.as_ref();
    let cat = ctx.category().unwrap_or("");
    let given = ctx.given_name().unwrap_or("");
    let merchant = m.and_then(MobileContext::merchant_key).unwrap_or("");
    let cp = ctx.parsed.counterparty.as_deref().or(m.and_then(MobileContext::counterparty)).unwrap_or("");
    let holder = ctx.holder().unwrap_or("");
    let obo = if ctx.on_behalf_of_other().is_some() { "another company" } else if ctx.on_behalf_of_self() { "own company" } else { "" };
    let dir = ["dir="];
    match field {
        "counterLedger" | "crossPostHead" => vec![
            Facet::new("category", cat, &["cat~"], 1.2).scoped(&dir),
            Facet::new("merchant", merchant, &["mk="], 1.0).scoped(&dir),
            Facet::new("payee", given, &["given~"], 0.9).scoped(&dir),
            Facet::new("UPI handle", ctx.parsed.vpa.as_deref().unwrap_or(""), &["vpa="], 0.8).scoped(&dir),
            Facet::new("counterparty", cp, &["cp~", "smscp~"], 0.6).scoped(&dir),
            Facet::new("tags", "", &["tag~"], 0.4).scoped(&dir),
        ],
        "type" => vec![
            Facet::new("on behalf of", obo, &["obo="], 1.2),
            Facet::new("phone kind", m.and_then(MobileContext::kind).unwrap_or(""), &["mkind="], 0.8),
            Facet::new("paid from another company's phone", "", &["payer="], 1.0),
            Facet::new("merchant", merchant, &["mk="], 0.6).scoped(&dir),
        ],
        "crossPostCompany" => vec![
            Facet::new("on behalf of", "", &["obo="], 1.5),
            Facet::new("paid from another company's phone", "", &["payer="], 1.2),
            Facet::new("card holder", holder, &["holder~"], 0.6),
            Facet::new("tags", "", &["tag~"], 0.5),
            Facet::new("merchant", merchant, &["mk="], 0.4),
            Facet::new("category", cat, &["cat~"], 0.4),
        ],
        "transferPair" | "crossPostPair" => vec![
            Facet::new("on behalf of", "", &["obo="], 0.8),
            Facet::new("paid from another company's phone", "", &["payer="], 0.8),
            Facet::new("card holder", holder, &["holder~"], 0.5),
        ],
        "narration" => vec![
            Facet::new("payee", given, &["given~"], 0.6),
            Facet::new("merchant", merchant, &["mk="], 0.6),
            Facet::new("category", cat, &["cat~"], 0.5).scoped(&dir),
        ],
        _ => Vec::new(),
    }
}

fn split_tags(tags: &str) -> Vec<String> {
    tags.split([',', ';', '|', '#'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// The derived template fields of an entry (added to its statement / expense
/// columns): counterparty, month, FY, channel, category, tags, comment.
pub fn derived_fields(ctx: &Context) -> Vec<(&'static str, String)> {
    use chrono::Datelike;
    let mut out = Vec::new();
    if let Some(cp) = &ctx.parsed.counterparty {
        out.push(("counterparty", cp.clone()));
    }
    // The payee: the name given on the phone, else the one read from the
    // bank narration (what the Daybook's Payee column shows).
    if let Some(p) = ctx.given_name().map(str::to_string).or_else(|| ctx.parsed.counterparty.clone()) {
        out.push(("payee", p));
    }
    if let Some(m) = &ctx.mobile {
        if let Some(c) = m.counterparty() {
            out.push(("merchant", c.to_string()));
        }
        if let Some(r) = m.receipt_type() {
            let mut t = if r == "settlement" { "Settlement".to_string() } else { "Income".to_string() };
            if let Some(sr) = m.settlement_reason() {
                t = format!("{t} ({sr})");
            }
            out.push(("received", t));
        }
    }
    out.push(("month", ctx.date.format("%B %Y").to_string()));
    let fy_start = if ctx.date.month() >= 4 { ctx.date.year() } else { ctx.date.year() - 1 };
    out.push(("fy", format!("{}-{:02}", fy_start, (fy_start + 1) % 100)));
    out.push(("channel", ctx.parsed.channel.to_uppercase()));
    if let Some(e) = &ctx.expense {
        for (k, v) in [("category", &e.category), ("tags", &e.tags), ("comment", &e.comment)] {
            if let Some(v) = v.as_deref().filter(|v| !v.trim().is_empty()) {
                out.push((k, v.to_string()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::{classify, Candidate, Example};
    use crate::models::SlotAssignment;

    fn facts(kind: &str) -> EntryFacts {
        EntryFacts { id: 7, company: "co-a".into(), kind: kind.into(), ..Default::default() }
    }

    fn names(s: &[SlotDef]) -> Vec<&str> {
        s.iter().map(|d| d.slot).collect()
    }

    #[test]
    fn slots_follow_the_type() {
        assert_eq!(names(&slots(&facts("normal"))), vec!["type", "counterLedger", "narration"]);
        assert_eq!(names(&slots(&facts("cashContra"))), vec!["type", "cashLedger", "narration"]);
        assert_eq!(names(&slots(&facts("contra"))), vec!["type", "narration"]);
        assert_eq!(names(&slots(&facts("fundTransfer"))), vec!["type", "transferPair", "narration"]);
        assert_eq!(
            names(&slots(&facts("crossPosting"))),
            vec!["type", "crossPostCompany", "crossPostPair", "crossPostHead", "narration"]
        );
        let mut p = facts("fundTransfer");
        p.potential = true;
        assert_eq!(names(&slots(&p)), vec!["type", "opposite", "narration"]);
        // Previewing a type change: the new type's slots, empty, plus its opposite.
        let mut n = facts("normal");
        n.open_ledger = Some(("l1".into(), "Rent".into()));
        let alt = slots_for(&n, "fundTransfer");
        assert_eq!(names(&alt), vec!["type", "opposite", "transferPair", "narration"]);
        assert!(alt[2].current.is_none());
    }

    fn verdict(slot: &str, state: &str, label: Option<&str>) -> SlotAssignment {
        SlotAssignment {
            entity_id: 7,
            slot: slot.into(),
            field: slot.into(),
            label_id: label.map(String::from),
            label_name: label.map(String::from),
            state: state.into(),
            confidence: 0.9,
            suggestions: vec![],
            reason: None,
            updated_at: None,
        }
    }

    fn annotated(f: &EntryFacts, v: &[SlotAssignment]) -> Vec<ReviewSlot> {
        slots(f).iter().map(|d| review_slot(d, v.iter().find(|x| x.slot == d.slot))).collect()
    }

    #[test]
    fn status_hides_the_implicit_type_and_gates_on_every_row() {
        let mut f = facts("normal");
        f.open_ledger = Some(("l1".into(), "Rent".into()));
        let v = vec![
            verdict("type", "auto", Some("normal")),
            verdict("counterLedger", "auto", Some("l1")),
            verdict("narration", "auto", Some("stmt")),
        ];
        let mut s = annotated(&f, &v);
        let st = entry_status(&f, &mut s, true);
        assert_eq!(st.status, "toReview");
        assert_eq!(st.to_review, 2); // type hidden, not counted
        assert!(s.iter().find(|x| x.slot == "type").unwrap().hidden);

        // Everything but the type reviewed: the type row shows to be confirmed.
        let v2 = vec![
            verdict("type", "auto", Some("normal")),
            verdict("counterLedger", "reviewed", Some("l1")),
            verdict("narration", "reviewed", Some("stmt")),
        ];
        let mut s = annotated(&f, &v2);
        let st = entry_status(&f, &mut s, true);
        assert_eq!((st.status.as_str(), st.to_review), ("toReview", 1));
        assert!(!s.iter().find(|x| x.slot == "type").unwrap().hidden);

        // All reviewed → pushable.
        let v3 = vec![
            verdict("type", "reviewed", Some("normal")),
            verdict("counterLedger", "reviewed", Some("l1")),
            verdict("narration", "reviewed", Some("stmt")),
        ];
        let mut s = annotated(&f, &v3);
        assert_eq!(entry_status(&f, &mut s, true).status, "reviewed");

        // A reviewed value changed afterwards (Day Book edit) is back to review.
        f.open_ledger = Some(("l2".into(), "Repairs".into()));
        let mut s = annotated(&f, &v3);
        let st = entry_status(&f, &mut s, true);
        assert_eq!(st.status, "toReview");
        assert_eq!(s.iter().find(|x| x.slot == "counterLedger").unwrap().state.as_deref(), Some("auto"));

        // A proposed type change is a visible, pending row.
        let v4 = vec![
            verdict("type", "conflict", Some("crossPosting")),
            verdict("counterLedger", "reviewed", Some("l2")),
            verdict("narration", "reviewed", Some("stmt")),
        ];
        let mut s = annotated(&f, &v4);
        let st = entry_status(&f, &mut s, true);
        assert_eq!(st.status, "toReview");
        assert!(!s.iter().find(|x| x.slot == "type").unwrap().hidden);

        assert_eq!(entry_status(&f, &mut annotated(&f, &[]), false).status, "unclassified");
        let mut missing = facts("normal");
        missing.open_ledger = None;
        let mut s = annotated(&missing, &[verdict("counterLedger", "suggested", None)]);
        assert_eq!(entry_status(&missing, &mut s, true).status, "toAssign");
    }

    #[test]
    fn feasibility_gates_types() {
        let none = Feasibility::default();
        assert_eq!(feasible_types("normal", &none), vec!["normal"]);
        assert_eq!(feasible_types("contra", &none), vec!["normal", "contra"]);
        let all = Feasibility { contra: true, cash_ledger: true, fund_transfer: true, links: true };
        // Every type but split (entered with the split editor, never a change).
        assert_eq!(feasible_types("normal", &all).len(), TYPES.len() - 1);
        assert!(!feasible_types("normal", &all).contains(&"split"));
        assert!(feasible_types("split", &none).contains(&"split") && feasible_types("split", &none).contains(&"normal"));
    }

    fn ctx(particulars: &str, category: Option<&str>) -> Context {
        Context {
            company: "co-a".into(),
            account: "bank-1".into(),
            account_kind: "bank".into(),
            direction: "dr".into(),
            amount: 1_250_000,
            date: chrono::NaiveDate::from_ymd_opt(2026, 5, 3).unwrap(),
            parsed: narration::parse(particulars),
            expense: category.map(|c| ExpenseContext { category: Some(c.into()), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn ledger_slot_name_matches_counterparty_and_category() {
        let c = ctx("UPI/412345678901/SWIGGY/swiggy8@ybl/Payment", Some("Food"));
        let q = query("counterLedger", &c, &Under { kind: "normal", target_company: None });
        let ledgers: Vec<Candidate> = ["Food & Dining Exps", "Rent", "Office Expenses"]
            .iter()
            .map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() })
            .collect();
        let d = classify(&q, &ledgers, &[], &Config::default());
        assert_eq!(d.suggestions[0].name, "Food & Dining Exps");
    }

    #[test]
    fn history_teaches_the_type_and_needs_a_clear_lead() {
        let c = ctx("UPI/412345678901/SWIGGY/swiggy8@ybl/Payment", None);
        let q = query("type", &c, &Under::default());
        let types: Vec<Candidate> =
            TYPES.iter().map(|(t, l)| Candidate { id: t.to_string(), name: l.to_string() }).collect();
        // Cold start: no proposal.
        assert!(classify(&q, &types, &[], &type_config()).assigned.is_none());
        // Repeatedly cross-posted in the same context → proposed.
        let ex: Vec<Example> = (0..3)
            .map(|_| Example {
                features: q.features.clone(),
                label_id: "crossPosting".into(),
                label_name: "Cross-posting".into(),
                weight: 1.0,
            })
            .collect();
        let d = classify(&q, &types, &ex, &type_config());
        assert_eq!(d.assigned.unwrap().id, "crossPosting");
        // One past decision only isn't enough for a type change.
        let d = classify(&q, &types, &ex[..1], &type_config());
        assert!(d.assigned.is_none());
    }

    #[test]
    fn derived_fields_feed_templates() {
        let c = ctx("NEFT CR-SBIN0001234-MEHTA PROPERTIES-RENT", Some("Rent"));
        let f = derived_fields(&c);
        assert!(f.contains(&("counterparty", "Mehta Properties".into())));
        assert!(f.contains(&("month", "May 2026".into())));
        assert!(f.contains(&("fy", "2026-27".into())));
    }

    fn weight_of(q: &Query, prefix: &str) -> f32 {
        q.features.0.iter().filter(|(k, _)| k.starts_with(prefix)).map(|(_, w)| *w).sum()
    }

    #[test]
    fn given_name_is_a_feature_where_it_decides_the_ledger_and_narration() {
        let plain = ctx("POS 411111XXXX1111 BUNDL TECH", None);
        let mut named = plain.clone();
        named.given_name = Some("Swiggy".into());
        let u = Under { kind: "normal", target_company: None };
        for f in ["counterLedger", "crossPostHead", "narration"] {
            let (a, b) = (query(f, &plain, &u), query(f, &named, &u));
            assert_eq!(weight_of(&a, "given"), 0.0, "{f}");
            assert!(weight_of(&b, "given") > 0.0, "{f}");
        }
        // Same weight as the statement counterparty on the ledger rows.
        let mut both = named.clone();
        both.parsed.counterparty = Some("Bundl".into());
        let q = query("counterLedger", &both, &u);
        assert!((weight_of(&q, "given") - weight_of(&q, "cp")).abs() < 1e-6);
        // Name keywords reach the candidate match too.
        assert!(query("counterLedger", &named, &u).keywords.iter().any(|k| k == "swiggy"));
        // Not a feature of the type row.
        assert_eq!(weight_of(&query("type", &named, &Under::default()), "given"), 0.0);
        // @Payee is a template field: the phone's name first, else the
        // payee read from the bank narration, else absent.
        assert!(derived_fields(&named).contains(&("payee", "Swiggy".into())));
        let cp = plain.parsed.counterparty.clone().expect("the narration names a payee");
        assert!(derived_fields(&plain).contains(&("payee", cp)));
        let mut none = plain.clone();
        none.parsed.counterparty = None;
        assert!(!derived_fields(&none).iter().any(|(k, _)| *k == "payee"));
    }

    #[test]
    fn on_behalf_of_is_an_exact_feature_for_type_and_company_only_when_another() {
        let plain = ctx("UPI/1/SWIGGY/x@ybl/p", None);
        let mut other = plain.clone();
        other.on_behalf_of = Some("co-b".into());
        let mut own = plain.clone();
        own.on_behalf_of = Some("co-a".into());
        let u = Under::default();
        for f in ["type", "crossPostCompany"] {
            assert!(weight_of(&query(f, &other, &u), "obo") > 0.0, "{f}");
            assert_eq!(weight_of(&query(f, &plain, &u), "obo"), 0.0, "{f}");
            // On behalf of oneself never names a target company — only the
            // explicit "not a cross-posting" statement `obo=self`.
            let q = query(f, &own, &u);
            assert!(q.features.0.iter().all(|(k, _)| !k.starts_with("obo=") || k == "obo=self"), "{f}");
            assert!(weight_of(&q, "obo=self") > 0.0, "{f}");
        }
        assert_eq!(weight_of(&query("counterLedger", &other, &u), "obo"), 0.0);
        assert_ne!(query("type", &other, &u).features, query("type", &plain, &u).features);
    }

    #[test]
    fn the_paying_phones_company_is_a_feature_only_when_another() {
        let plain = ctx("POS 4321XXXXXXXX1234 CAFE ONE", None);
        let mut own = plain.clone();
        own.mobile = Some(MobileContext { payer: Some("co-a".into()), ..Default::default() });
        let mut other = plain.clone();
        other.mobile = Some(MobileContext { payer: Some("co-b".into()), ..Default::default() });
        assert_eq!((own.paid_by_other(), other.paid_by_other()), (None, Some("co-b")));
        let u = Under::default();
        for f in ["type", "crossPostCompany", "crossPostPair", "transferPair"] {
            assert!(weight_of(&query(f, &other, &u), "payer=") > 0.0, "{f}");
            assert_eq!(weight_of(&query(f, &own, &u), "payer="), 0.0, "{f}");
            assert!(query(f, &other, &u).facets.iter().any(|x| x.keys.iter().any(|k| k == "payer=")), "{f}");
        }
        // Not a ledger or narration input.
        for f in ["counterLedger", "crossPostHead", "narration"] {
            assert_eq!(weight_of(&query(f, &other, &u), "payer="), 0.0, "{f}");
        }
    }

    #[test]
    fn percent_inr_and_the_fee_narration() {
        assert_eq!((percent(175), percent(200), percent(350), percent(99)), ("1.75%".into(), "2%".into(), "3.5%".into(), "0.99%".into()));
        assert_eq!(inr(5), "₹0.05");
        assert_eq!(inr(400_000), "₹4,000.00");
        assert_eq!(inr(1_234_567_89), "₹12,34,567.89");
        let f = CardFeeContext {
            role: "markup".into(),
            rate_bps: 175,
            purchase_date: chrono::NaiveDate::from_ymd_opt(2026, 5, 2).unwrap(),
            purchase_amount: 400_000,
            purchase_label: "Online Store".into(),
            purchase_kind: "normal".into(),
            ..Default::default()
        };
        assert_eq!(f.narration(), "Card fee (1.75%) on Online Store, ₹4,000.00 on 2 May 2026");
        let g = CardFeeContext { role: "gst".into(), ..f };
        assert_eq!(g.narration(), "GST on card fee on Online Store, ₹4,000.00 on 2 May 2026");
    }

    #[test]
    fn a_fee_line_is_cross_posted_where_its_purchase_was_unless_the_phone_says_otherwise() {
        let fee = |kind: &str| CardFeeContext {
            purchase_kind: kind.into(),
            cross_post_company: Some("co-b".into()),
            ..Default::default()
        };
        let mut c = Context { company: "co-a".into(), card_fee: Some(fee("crossPosting")), ..Default::default() };
        assert_eq!(cross_post_target(&c), Some("co-b"));
        c.card_fee = Some(fee("normal"));
        assert_eq!(cross_post_target(&c), None);
        c.card_fee = Some(fee("crossPosting"));
        c.on_behalf_of = Some("co-a".into());
        assert_eq!(cross_post_target(&c), None, "the phone said: for this company");
        c.on_behalf_of = Some("co-c".into());
        assert_eq!(cross_post_target(&c), Some("co-c"), "the phone wins");
    }

    #[test]
    fn direct_cross_posting_proposal_needs_another_linked_company_and_feasibility() {
        let mut c = ctx("UPI/1/SWIGGY/x@ybl/p", None);
        let all = Feasibility { links: true, ..Default::default() };
        let feasible = feasible_types("normal", &all);
        let linked = vec!["co-b".to_string()];
        // No on-behalf-of: nothing.
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &linked), None);
        c.on_behalf_of = Some("co-b".into());
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &linked).as_deref(), Some("co-b"));
        // Cross-posting not feasible, or the company isn't linked: nothing.
        assert_eq!(direct_cross_post(&c, "normal", &feasible_types("normal", &Feasibility::default()), &linked), None);
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &["co-z".to_string()]), None);
        // Already cross-posted / not a plain entry: nothing to propose.
        assert_eq!(direct_cross_post(&c, "crossPosting", &feasible, &linked), None);
        // The entry's own company: nothing.
        c.on_behalf_of = Some("co-a".into());
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &linked), None);
    }

    fn mobile_ctx() -> Context {
        let mut c = ctx("UPI/412345678901/BUNDL TECHNOLOGIES/bundl@ybl/Payment", Some("Staff food"));
        c.given_name = Some("Swiggy".into());
        c.mobile = Some(MobileContext {
            counterparty: Some("BUNDL TECHNOLOGIES PVT".into()),
            merchant_key: Some("swiggy".into()),
            ref_type: Some("upi".into()),
            kind: Some("expense".into()),
            receipt_type: None,
            settlement_reason: None,
            // 2026-05-03 13:10 IST, a Sunday.
            txn_at: Some(1_777_794_000_000),
            ..Default::default()
        });
        c
    }

    #[test]
    fn every_phone_input_is_a_feature_somewhere() {
        let c = mobile_ctx();
        let u = Under { kind: "normal", target_company: None };
        let q = query("counterLedger", &c, &u);
        for p in ["mk=", "smscp~", "smsch=", "mkind=", "tod=", "wkend=", "given~", "cat~"] {
            assert!(weight_of(&q, p) > 0.0, "{p}");
        }
        assert!(q.keywords.iter().any(|k| k == "bundl"), "{:?}", q.keywords);
        // Money received: receipt type + settlement reason.
        let mut r = c.clone();
        r.direction = "cr".into();
        r.mobile.as_mut().unwrap().receipt_type = Some("settlement".into());
        r.mobile.as_mut().unwrap().settlement_reason = Some("refund".into());
        let q = query("counterLedger", &r, &u);
        assert!(weight_of(&q, "rt=") > 0.0 && weight_of(&q, "sr=") > 0.0);
        assert!(derived_fields(&r).contains(&("received", "Settlement (refund)".into())));
        assert!(derived_fields(&r).contains(&("merchant", "BUNDL TECHNOLOGIES PVT".into())));
        // The phone's kind weighs on the type.
        assert!(weight_of(&query("type", &c, &Under::default()), "mkind=") > 0.0);
    }

    #[test]
    fn people_are_learner_inputs_only() {
        let mut c = mobile_ctx();
        let m = c.mobile.as_mut().unwrap();
        m.people = vec!["co:co-b".into(), "n:asha".into()];
        m.people_for = Some("split".into());
        let u = Under { kind: "normal", target_company: None };
        for field in ["counterLedger", "type", "crossPostCompany"] {
            let q = query(field, &c, &u);
            assert!(weight_of(&q, "ppl=co:co-b") > 0.0, "{field}");
            assert!(weight_of(&q, "ppl=n:asha") > 0.0, "{field}");
            assert!(weight_of(&q, "pfor=split") > 0.0, "{field}");
            // Never a name keyword (names don't match ledger names) …
            assert!(!q.keywords.iter().any(|k| k.contains("asha")), "{field}: {:?}", q.keywords);
        }
        // … never a narration input or template field, and no proposal.
        assert_eq!(weight_of(&query("narration", &c, &u), "ppl="), 0.0);
        assert!(!derived_fields(&c).iter().any(|(_, v)| v.to_lowercase().contains("asha")));
        let feasible = feasible_types("normal", &Feasibility { links: true, ..Default::default() });
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &["co-b".to_string()]), None);
        // "Just me" is its own feature.
        let mut alone = mobile_ctx();
        alone.mobile.as_mut().unwrap().alone = true;
        assert!(weight_of(&query("type", &alone, &u), "ppl=alone") > 0.0);
    }

    #[test]
    fn the_payers_own_part_goes_to_the_payers_company() {
        use crate::sync::protocol::Part;
        let part = |amount_paise, co: Option<&str>| Part { amount_paise, category: None, on_behalf_of: co.map(String::from) };
        // An add-on holder (co-kid) paid on the primary card, in co-dad's books.
        let mut ctx = Context {
            company: "co-dad".into(),
            direction: "dr".into(),
            amount: 1_000,
            mobile: Some(MobileContext {
                payer: Some("co-kid".into()),
                parts: vec![part(600, Some("co-dad")), part(400, None)],
                ..Default::default()
            }),
            ..Default::default()
        };
        let linked = vec!["co-kid".to_string()];
        let got: Vec<Option<String>> =
            direct_split(&ctx, "normal", &linked).iter().map(|p| part_company(&ctx, p).map(String::from)).collect();
        assert_eq!(got, vec![None, Some("co-kid".to_string())]);
        assert!(direct_split(&ctx, "normal", &[]).is_empty());
        assert!(direct_split(&ctx, "split", &linked).is_empty());
        ctx.direction = "cr".into();
        assert!(direct_split(&ctx, "normal", &linked).is_empty());
    }

    #[test]
    fn a_place_is_a_learner_input_by_id_only() {
        let mut c = mobile_ctx();
        let m = c.mobile.as_mut().unwrap();
        m.place = Some("pl-7".into());
        m.place_no_splits = true;
        let u = Under { kind: "normal", target_company: None };
        for field in ["counterLedger", "type", "crossPostCompany"] {
            let q = query(field, &c, &u);
            assert!(weight_of(&q, "plc=") > 0.0, "{field}");
            assert!(weight_of(&q, "pns=yes") > 0.0, "{field}");
        }
        // Never a narration input or template field, and no proposal.
        assert_eq!(weight_of(&query("narration", &c, &u), "plc="), 0.0);
        let feasible = feasible_types("normal", &Feasibility { links: true, ..Default::default() });
        assert_eq!(direct_cross_post(&c, "normal", &feasible, &["co-b".to_string()]), None);
    }

    #[test]
    fn category_mapping_decides_the_ledger_through_a_changed_context() {
        // Past: "Staff food" spends from another account / channel went to
        // Staff Welfare three times.
        let ledgers: Vec<Candidate> = ["Staff Welfare", "Food & Dining Exps", "Office Expenses"]
            .iter()
            .map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() })
            .collect();
        let u = Under { kind: "normal", target_company: None };
        let past = |p: &str| {
            let mut c = ctx(p, Some("Staff food"));
            c.account = "card-9".into();
            c.account_kind = "bank".into();
            c.amount = 45_000;
            Example {
                features: query("counterLedger", &c, &u).features,
                label_id: "g-Staff Welfare".into(),
                label_name: "Staff Welfare".into(),
                weight: 1.0,
            }
        };
        let ex = vec![past("POS 4111XXXX1111 DOMINOS PIZZA"), past("POS 4111XXXX1111 CHAAYOS"), past("ACH/ZOMATO")];
        let d = classify(&query("counterLedger", &mobile_ctx(), &u), &ledgers, &ex, &Config::default());
        let a = d.assigned.expect("category mapping assigns");
        assert_eq!(a.name, "Staff Welfare");
        assert!(a.facet > 0.0 && d.reason.contains("category"), "{}", d.reason);
    }

    #[test]
    fn merchant_key_alone_carries_the_payee() {
        let ledgers: Vec<Candidate> =
            ["Rent", "Food & Dining Exps"].iter().map(|n| Candidate { id: format!("g-{n}"), name: n.to_string() }).collect();
        let u = Under { kind: "normal", target_company: None };
        let mut past = ctx("POS 4111XXXX1111 BUNDL TECH", None);
        past.mobile = Some(MobileContext { merchant_key: Some("swiggy".into()), ..Default::default() });
        let ex: Vec<Example> = (0..2)
            .map(|_| Example {
                features: query("counterLedger", &past, &u).features,
                label_id: "g-Food & Dining Exps".into(),
                label_name: "Food & Dining Exps".into(),
                weight: 1.0,
            })
            .collect();
        let mut now = ctx("UPI/1/SWIGGY LIMITED/swiggy.rzp@axis/x", None);
        now.mobile = Some(MobileContext { merchant_key: Some("swiggy".into()), ..Default::default() });
        let d = classify(&query("counterLedger", &now, &u), &ledgers, &ex, &Config::default());
        assert_eq!(d.suggestions[0].name, "Food & Dining Exps");
        assert!(d.suggestions[0].facet > 0.5);
    }

    #[test]
    fn on_behalf_of_drives_the_cross_posted_company_and_self_is_a_statement_too() {
        let mut c = ctx("UPI/1/SWIGGY/x@ybl/p", None);
        c.on_behalf_of = Some("co-b".into());
        let q = query("crossPostCompany", &c, &Under::default());
        assert!(q.facets.iter().any(|f| f.label == "on behalf of" && f.weight >= 1.5));
        // Two past cross-posts on behalf of co-b, otherwise unrelated contexts.
        let companies = vec![
            Candidate { id: "co-b".into(), name: "Company B".into() },
            Candidate { id: "co-c".into(), name: "Company C".into() },
        ];
        let past = |p: &str| {
            let mut x = ctx(p, Some("Travel"));
            x.on_behalf_of = Some("co-b".into());
            x.account = "other-acc".into();
            Example {
                features: query("crossPostCompany", &x, &Under::default()).features,
                label_id: "co-b".into(),
                label_name: "Company B".into(),
                weight: 1.0,
            }
        };
        let ex = vec![past("NEFT/IRCTC"), past("POS MAKEMYTRIP")];
        let d = classify(&q, &companies, &ex, &Config::default());
        assert_eq!(d.assigned.unwrap().id, "co-b");
        // "For my own company" is its own feature for the type row.
        let mut own = ctx("UPI/1/SWIGGY/x@ybl/p", None);
        own.on_behalf_of = Some("co-a".into());
        assert!(own.on_behalf_of_self());
        assert!(query("type", &own, &Under::default()).features.0.iter().any(|(k, _)| k == "obo=self"));
    }

    #[test]
    fn cash_withdrawal_on_the_phone_proposes_cash_contra() {
        let mut c = mobile_ctx();
        let feasible = feasible_types("normal", &Feasibility { cash_ledger: true, ..Default::default() });
        assert!(!direct_cash_contra(&c, "normal", &feasible));
        c.mobile.as_mut().unwrap().kind = Some("cashWithdrawal".into());
        assert!(direct_cash_contra(&c, "normal", &feasible));
        assert!(!direct_cash_contra(&c, "cashContra", &feasible));
        assert!(!direct_cash_contra(&c, "normal", &feasible_types("normal", &Feasibility::default())));
    }
}
