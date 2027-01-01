//! Wire types of `docs/mobile-protocol/PROTOCOL.md` (version 1). Pure serde;
//! unknown fields are tolerated (no `deny_unknown_fields`). Optional fields the
//! protocol calls "no" (may be absent) skip serialization when `None`; nullable
//! ones serialize as `null`, matching the fixtures byte for byte.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: i64 = 1;

// --- Enums -------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    Cr,
    Dr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewState {
    NeedsDetails,
    AutoFilled,
    Confirmed,
    NotExpense,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Expense,
    Income,
    OwnTransfer,
    CashWithdrawal,
    NotMine,
}

/// How money received (`direction` `cr`) is classified on the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReceiptType {
    Income,
    /// A refund, split, reimbursement or cashback that offsets spending.
    Settlement,
}

impl ReceiptType {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceiptType::Income => "income",
            ReceiptType::Settlement => "settlement",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MatchStatus {
    Unbound,
    Pending,
    Ambiguous,
    Matched,
    Unmatched,
    Duplicate,
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountKind {
    Bank,
    CreditCard,
    DebitCard,
    Prepaid,
    Wallet,
    Upi,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TxnSource {
    Sms,
    Manual,
    /// A bank's payment alert mail, read for the phone (PROTOCOL.md 3.3).
    Mail,
}

impl TxnSource {
    pub const ALL: [TxnSource; 3] = [TxnSource::Sms, TxnSource::Manual, TxnSource::Mail];

    pub fn as_str(self) -> &'static str {
        match self {
            TxnSource::Sms => "sms",
            TxnSource::Manual => "manual",
            TxnSource::Mail => "mail",
        }
    }
}

/// Longest `facts.mail.body` the desktop stores, in characters (the phone
/// truncates to this; a longer body rejects the row).
pub const MAIL_BODY_MAX_CHARS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DirectionSource {
    Table,
    Keyword,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BindingSource {
    Auto,
    Phone,
    Desktop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AckStatus {
    Accepted,
    Stale,
    Locked,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AckReason {
    AlreadyHaveRev,
    VoucherPushed,
    InvalidField,
    UnknownCategory,
    UnknownCompany,
    UnknownLedger,
    UuidConflict,
    DeviceMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MatchReason {
    AwaitingStatement,
    NoCandidate,
    Tie,
    ForeignCurrency,
    NoBankSide,
    AccountUnbound,
    Voided,
    Rejected,
    /// The desktop user dismissed the row from the work list.
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DesktopState {
    Unlocked,
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceStatus {
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountAckStatus {
    Bound,
    PendingReview,
    AlreadyBound,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    Locked,
    SpoolFull,
    UnknownDevice,
    Revoked,
    ProtocolMismatch,
    BadRequest,
    TokenInvalid,
    TokenExpired,
    TokenUsed,
    RateLimited,
    Internal,
}

// --- Shared objects ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyRef {
    pub guid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmsBody {
    pub sender: String,
    pub body: String,
    pub received_at: i64,
}

/// The bank alert mail a `mail` row was read from (`facts.mail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailBody {
    pub sender: String,
    pub subject: String,
    pub received_at: i64,
    /// The mail's `Message-ID`: the same alert copied into two mailboxes has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Plain text, at most [`MAIL_BODY_MAX_CHARS`]; absent when body sync is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// A payment in another currency: the phone's estimate at a reference rate (`facts.fx`). Never the rupees the card
/// was charged; the desktop only looks for the statement line near it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FxEstimate {
    /// Paise: the foreign amount × the reference rate.
    pub inr_paise: i64,
    /// The day the reference rate was published (`YYYY-MM-DD`).
    pub rate_date: String,
}

/// Parsed facts, written only by the phone's parser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Facts {
    pub source: TxnSource,
    pub institution: Option<String>,
    pub account_tail: Option<String>,
    pub account_kind: AccountKind,
    pub amount_paise: i64,
    pub direction: Direction,
    /// ISO 4217; absent means `INR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub txn_date: String,
    pub txn_at: i64,
    pub counterparty_raw: Option<String>,
    pub merchant_key: String,
    pub reference: Option<String>,
    pub ref_type: Option<String>,
    pub balance_paise: Option<i64>,
    pub pattern_uid: Option<String>,
    /// How the direction was derived; absent means `table`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction_source: Option<DirectionSource>,
    pub sms: Option<SmsBody>,
    /// The alert mail; may sit beside `sms` when the phone folded both into one row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailBody>,
    /// Only on a non-INR row, once the phone has a reference rate for its day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx: Option<FxEstimate>,
}

impl Facts {
    pub fn currency_or_default(&self) -> &str {
        self.currency.as_deref().unwrap_or("INR")
    }
}

/// User input, owned by the phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub review_state: ReviewState,
    pub given_name: Option<String>,
    pub category_id: Option<i64>,
    pub proposed_category: Option<String>,
    pub on_behalf_of: Option<String>,
    pub notes: Option<String>,
    pub tags: Vec<String>,
    pub kind: Option<Kind>,
    /// For money received: income or a settlement against expenses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_type: Option<ReceiptType>,
    /// With `receipt_type = settlement`: `refund`, `split`, ... (free text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_reason: Option<String>,
    pub deleted: bool,
    pub deleted_reason: Option<String>,
    /// Who the payment was with or for (PROTOCOL.md section 3.3, People), only from a phone whose
    /// hello listed `people` in `inputFields`. Kept as raw JSON on the wire so
    /// a malformed value never refuses the page: `mobile::clean_people`
    /// checks it, normalises it to [`People`] or drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people: Option<serde_json::Value>,
    /// The family place the payment was for (PROTOCOL.md section 3.3, Place), only from a
    /// phone whose hello listed `place` in `inputFields`. Raw JSON for the
    /// same reason as `people`: `mobile::place::clean_place` checks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<serde_json::Value>,
    /// The payment borne by two sides (PROTOCOL.md section 3.3, Parts), only from a phone
    /// whose hello listed `parts` in `inputFields`. Raw JSON for the same
    /// reason as `people`: `mobile::parts::clean_parts` checks it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<serde_json::Value>,
}

impl Input {
    /// The checked `people` field (`None` when absent or not a [`People`]).
    pub fn people(&self) -> Option<People> {
        self.people.clone().and_then(|v| serde_json::from_value(v).ok())
    }

    /// The checked `place` field (`None` when absent or not a [`Place`]).
    pub fn place(&self) -> Option<Place> {
        self.place.clone().and_then(|v| serde_json::from_value(v).ok())
    }

    /// The checked `parts` field (empty when absent or not a list of [`Part`]).
    pub fn parts(&self) -> Vec<Part> {
        self.parts.clone().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }
}

/// `input.parts` has exactly this many parts.
pub const PARTS_COUNT: usize = 2;
/// A part's category name is at most this many characters.
pub const PART_CATEGORY_MAX_CHARS: usize = 60;

/// One side's share of a payment (`input.parts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub amount_paise: i64,
    /// The category's name, as the phone shows it.
    #[serde(default)]
    pub category: Option<String>,
    /// Who bears this part (a Tally company GUID); `None` = the payer.
    #[serde(default)]
    pub on_behalf_of: Option<String>,
}

/// A place name is at most this many characters.
pub const PLACE_NAME_MAX_CHARS: usize = 60;

/// `input.place`: a family place from Sources' shared list ("Nani's house").
/// Never an address, a route or a location. The PC learns from `id`; `name`
/// is for display, and per id the name with the highest `revision` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub id: String,
    pub revision: i64,
    pub name: String,
    /// The place's "no splits here" switch at that revision.
    #[serde(default)]
    pub no_splits: bool,
}

/// At most this many names in `people.with`.
pub const PEOPLE_MAX: usize = 10;
/// A name in `people.with` is at most this many characters.
pub const PERSON_NAME_MAX_CHARS: usize = 60;

/// `input.people`: who a payment was shared with or made for. Not a split
/// amount and not `onBehalfOf` (PROTOCOL.md section 3.3, People).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct People {
    /// Empty = the person said they were alone ("Just me"). Required: a
    /// value without it is dropped, never read as "Just me".
    pub with: Vec<Person>,
    /// `ride` / `split` / `other` (anything else reads as `other`).
    #[serde(rename = "for", default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub name: String,
    /// A family member's Tally company GUID (from `/v1/reference` companies).
    #[serde(default)]
    pub company: Option<String>,
}

/// The `input` fields beyond the original set that this desktop reads
/// (`HelloResponse.input_fields`).
pub fn accepted_input_fields() -> Vec<String> {
    vec!["people".to_string(), "place".to_string(), "parts".to_string()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Txn {
    pub uuid: String,
    pub rev: i64,
    pub facts: Facts,
    pub input: Input,
}

// --- POST /v1/pair ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRequest {
    pub protocol: i64,
    pub token: String,
    pub device_name: String,
    pub app_version: String,
    pub cert_der_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairResponse {
    pub protocol: i64,
    pub device_id: String,
    pub desktop_name: String,
    pub company: CompanyRef,
    pub min_app_version: String,
    pub server_time: i64,
}

// --- POST /v1/hello --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloRequest {
    pub protocol: i64,
    pub app_version: String,
    pub rules_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sms_body_sync: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloResponse {
    pub protocol: i64,
    pub min_app_version: String,
    pub device_id: String,
    pub desktop_state: DesktopState,
    pub device_status: DeviceStatus,
    pub desktop_name: String,
    /// Absent while locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company: Option<CompanyRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    pub server_time: i64,
    /// The `facts.source` values this desktop accepts. Absent from an older
    /// desktop, which accepts only `sms` and `manual`.
    #[serde(default)]
    pub txn_sources: Vec<String>,
    /// The optional `input` fields this desktop reads (`people`). Absent from
    /// an older desktop, which would drop them: the phone leaves them out.
    #[serde(default)]
    pub input_fields: Vec<String>,
}

/// `HelloResponse.txn_sources` of this build.
pub fn accepted_txn_sources() -> Vec<String> {
    TxnSource::ALL.iter().map(|s| s.as_str().to_string()).collect()
}

// --- POST /v1/txns ---------------------------------------------------------------

/// Phone proposal for an account binding (top-level `accounts` of the push).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountProposal {
    /// `"{accountKind}:{accountTail}"`, e.g. `creditCard:4321`.
    pub account_key: String,
    pub institution: String,
    pub account_kind: AccountKind,
    pub account_tail: String,
    pub proposed_ledger_guid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxnsRequest {
    pub txns: Vec<Txn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<AccountProposal>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub uuid: String,
    pub rev: i64,
    pub status: AckStatus,
    pub reason: Option<AckReason>,
    pub message: Option<String>,
    pub category_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountAck {
    pub account_key: String,
    pub status: AccountAckStatus,
    #[serde(default)]
    pub ledger_guid: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TxnsResponse {
    pub acks: Vec<Ack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_acks: Option<Vec<AccountAck>>,
    pub seq: i64,
    pub server_time: i64,
}

/// 202 body while the desktop is locked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpooledResponse {
    pub status: String,
    pub spooled_count: i64,
}

// --- GET /v1/changes ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryRef {
    pub entry_id: i64,
    pub date: String,
    pub amount_paise: i64,
    pub direction: Direction,
    pub account_tail: Option<String>,
    pub ledger_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub uuid: String,
    pub seq: i64,
    pub match_status: MatchStatus,
    pub match_reason: Option<MatchReason>,
    pub entry_ref: Option<EntryRef>,
    pub locked: bool,
    pub received_rev: i64,
    pub applied_rev: Option<i64>,
    pub ledger_guid: Option<String>,
    pub duplicate_of: Option<String>,
    /// The card fee lines (markup + GST) the desktop linked to the matched
    /// entry (`db::card_fees`), so the phone can show what the payment cost
    /// in all: `entryRef.amountPaise + markupPaise + gstPaise`. Absent when
    /// none are linked. Added 2026-12-30; an older desktop never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_fees: Option<CardFees>,
    /// The card refunds the desktop linked to the matched purchase
    /// (`db::card_refunds`): the refund and the markup / GST credited back
    /// with it. What the payment cost after them = `entryRef.amountPaise +
    /// cardFees − refundPaise − markupPaise − gstPaise`. Absent when none are
    /// linked. Added 2026-12-30; an older desktop never sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_refund: Option<CardRefund>,
}

/// The refund lines linked to a matched purchase (all positive paise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardRefund {
    pub refund_paise: i64,
    pub markup_paise: i64,
    pub gst_paise: i64,
}

/// The fee lines linked to a matched entry (all positive paise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardFees {
    pub markup_paise: i64,
    pub gst_paise: i64,
    /// The markup's rate on the entry, in basis points (175 = 1.75 %).
    pub rate_bps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesResponse {
    pub changes: Vec<Change>,
    pub next_since: i64,
    pub has_more: bool,
    pub server_time: i64,
}

// --- GET /v1/reference -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefAccount {
    pub seq: i64,
    pub id: i64,
    pub institution: String,
    pub tail: String,
    pub kind: AccountKind,
    pub ledger_guid: String,
    pub ledger_name: String,
    pub source: BindingSource,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefCategory {
    pub seq: i64,
    pub id: i64,
    pub name: String,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefCompany {
    pub seq: i64,
    pub guid: String,
    pub name: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefExample {
    pub seq: i64,
    pub merchant_key: String,
    pub given_name: Option<String>,
    pub category_id: Option<i64>,
    pub on_behalf_of: Option<String>,
    pub tags: Vec<String>,
    pub account_tail: Option<String>,
    pub amount_paise: i64,
    pub confirmed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceResponse {
    pub accounts: Vec<RefAccount>,
    pub categories: Vec<RefCategory>,
    pub companies: Vec<RefCompany>,
    pub examples: Vec<RefExample>,
    pub next_since: i64,
    pub has_more: bool,
    pub server_time: i64,
}

// --- Errors ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_protocol: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::Value;

    fn roundtrip<T: DeserializeOwned + Serialize>(name: &str, raw: &str) {
        let original: Value = serde_json::from_str(raw).unwrap();
        let typed: T = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{name}: {e}"));
        let back = serde_json::to_value(&typed).unwrap();
        assert_eq!(back, original, "{name} did not round-trip");
    }

    macro_rules! fixture {
        ($f:literal) => {
            include_str!(concat!("../../../docs/mobile-protocol/fixtures/", $f))
        };
    }

    #[test]
    fn protocol_version_is_one() {
        assert_eq!(PROTOCOL_VERSION, 1);
    }

    #[test]
    fn fixtures_roundtrip() {
        roundtrip::<PairRequest>("pair.request", fixture!("pair.request.json"));
        roundtrip::<PairResponse>("pair.response", fixture!("pair.response.json"));
        roundtrip::<HelloRequest>("hello.request", fixture!("hello.request.json"));
        roundtrip::<HelloResponse>("hello.response", fixture!("hello.response.json"));
        roundtrip::<HelloResponse>("hello.response.locked", fixture!("hello.response.locked.json"));
        roundtrip::<TxnsResponse>("txns.response", fixture!("txns.response.json"));
        roundtrip::<SpooledResponse>("txns.response.spooled", fixture!("txns.response.spooled.json"));
        roundtrip::<ChangesResponse>("changes.response", fixture!("changes.response.json"));
        roundtrip::<ReferenceResponse>("reference.response", fixture!("reference.response.json"));
        roundtrip::<ErrorEnvelope>("error.locked", fixture!("error.locked.json"));
        roundtrip::<ErrorEnvelope>("error.protocolMismatch", fixture!("error.protocolMismatch.json"));
        roundtrip::<ErrorEnvelope>("error.spoolFull", fixture!("error.spoolFull.json"));
    }

    #[test]
    fn txns_request_fixture_roundtrip() {
        roundtrip::<TxnsRequest>("txns.request", fixture!("txns.request.json"));
    }

    #[test]
    fn txns_request_fixture_parses() {
        let r: TxnsRequest = serde_json::from_str(fixture!("txns.request.json")).unwrap();
        assert_eq!(r.txns.len(), 7);
        assert_eq!(r.accounts.as_ref().map(Vec::len), Some(2));
        assert_eq!(r.txns[3].facts.direction_source, Some(DirectionSource::Fallback));
        assert_eq!(r.txns[0].input.receipt_type, None);
        assert_eq!(r.txns[0].input.settlement_reason, None);
        assert_eq!(r.txns[4].facts.direction, Direction::Cr);
        assert_eq!(r.txns[4].input.receipt_type, Some(ReceiptType::Settlement));
        assert_eq!(r.txns[4].input.settlement_reason.as_deref(), Some("refund"));
        // A mail-only row, and an SMS row the phone folded its alert mail into.
        assert_eq!(r.txns[5].facts.source, TxnSource::Mail);
        assert!(r.txns[5].facts.sms.is_none());
        let mail = r.txns[5].facts.mail.as_ref().unwrap();
        assert!(mail.message_id.is_some() && mail.body.is_some());
        assert_eq!(r.txns[6].facts.source, TxnSource::Sms);
        assert!(r.txns[6].facts.sms.is_some() && r.txns[6].facts.mail.is_some());
        // The first payment is shared: its parts pass the desktop's own check.
        let mut shared = r.txns[0].clone();
        assert_eq!(crate::mobile::parts::clean_parts(&mut shared.input, &shared.facts), None);
        assert_eq!(shared.input.parts().len(), PARTS_COUNT);
    }

    #[test]
    fn hello_lists_accepted_sources_and_old_desktops_read_as_none() {
        let h: HelloResponse = serde_json::from_str(fixture!("hello.response.json")).unwrap();
        assert_eq!(h.txn_sources, vec!["sms", "manual", "mail"]);
        assert_eq!(h.txn_sources, accepted_txn_sources());
        assert_eq!(h.input_fields, accepted_input_fields());
        let locked: HelloResponse = serde_json::from_str(fixture!("hello.response.locked.json")).unwrap();
        assert_eq!(locked.txn_sources, accepted_txn_sources(), "locked hellos list them too");
        let old: serde_json::Value = serde_json::from_str(fixture!("hello.response.json")).unwrap();
        let mut old = old.as_object().unwrap().clone();
        old.remove("txnSources");
        let h: HelloResponse = serde_json::from_value(serde_json::Value::Object(old)).unwrap();
        assert!(h.txn_sources.is_empty());
    }

    const INPUT_BASE: &str = r#""reviewState":"confirmed","givenName":null,"categoryId":null,"proposedCategory":null,"onBehalfOf":null,"notes":null,"tags":[],"kind":null,"deleted":false,"deletedReason":null"#;

    #[test]
    fn receipt_fields_roundtrip_with_and_without() {
        // Absent: parses to None and stays absent on the way back.
        let without = format!("{{{INPUT_BASE}}}");
        roundtrip::<Input>("input without receipt", &without);
        let i: Input = serde_json::from_str(&without).unwrap();
        assert_eq!((i.receipt_type, i.settlement_reason), (None, None));

        // Present.
        let with = format!(r#"{{{INPUT_BASE},"receiptType":"settlement","settlementReason":"split"}}"#);
        roundtrip::<Input>("input with receipt", &with);
        let i: Input = serde_json::from_str(&with).unwrap();
        assert_eq!(i.receipt_type, Some(ReceiptType::Settlement));
        assert_eq!(i.settlement_reason.as_deref(), Some("split"));
        let income: Input =
            serde_json::from_str(&format!(r#"{{{INPUT_BASE},"receiptType":"income"}}"#)).unwrap();
        assert_eq!(income.receipt_type, Some(ReceiptType::Income));

        // Explicit nulls (the phone's `explicitNulls = true`) are accepted.
        let nulls = format!(r#"{{{INPUT_BASE},"receiptType":null,"settlementReason":null}}"#);
        let i: Input = serde_json::from_str(&nulls).unwrap();
        assert_eq!((i.receipt_type, i.settlement_reason), (None, None));

        // settlementReason is free text: unknown values are tolerated.
        let odd = format!(r#"{{{INPUT_BASE},"receiptType":"settlement","settlementReason":"gift back"}}"#);
        assert!(serde_json::from_str::<Input>(&odd).is_ok());
    }

    #[test]
    fn unknown_receipt_type_is_rejected() {
        let bad = fixture!("txns.request.json").replace("\"receiptType\": \"settlement\"", "\"receiptType\": \"loan\"");
        assert_ne!(bad, fixture!("txns.request.json"));
        assert!(serde_json::from_str::<TxnsRequest>(&bad).is_err());
    }

    #[test]
    fn new_fields_roundtrip() {
        let raw = r#"{"txns":[],"accounts":[{"accountKey":"creditCard:4321","institution":"HDFC Bank","accountKind":"creditCard","accountTail":"4321","proposedLedgerGuid":"g-1"}]}"#;
        roundtrip::<TxnsRequest>("accounts", raw);
        let resp = r#"{"acks":[],"accountAcks":[{"accountKey":"creditCard:4321","status":"pendingReview","ledgerGuid":null,"reason":"tailMismatch"},{"accountKey":"bank:1","status":"bound","ledgerGuid":"g","reason":null}],"seq":1,"serverTime":2}"#;
        roundtrip::<TxnsResponse>("accountAcks", resp);
    }

    #[test]
    fn unknown_enum_in_request_is_an_error() {
        let bad = fixture!("txns.request.json").replace("\"creditCard\"", "\"zzz\"");
        assert!(serde_json::from_str::<TxnsRequest>(&bad).is_err());
    }
}
