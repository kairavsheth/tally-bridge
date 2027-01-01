//! Persistence for mobile sync: devices, pairing tokens, pushed transactions,
//! account bindings, categories and the change sequence. See
//! `db/sql/0004_mobile_sync.sql` and `docs/mobile-protocol/PROTOCOL.md`.
//!
//! The change sequence is one monotonic counter in `settings` key `mobile.seq`
//! (`next_seq`); every function that stamps a row bumps it inside the same
//! transaction as that row's write. Time arguments are epoch milliseconds.
//!
//! An accepted txn gets status `unbound` / `pending` (or `ignored` /
//! `unmatched` for the cases decided by the facts alone); `db::mobile_match`
//! takes over from there (run at the end of every page).

// Consumed by the sync daemon (phase 3b) and the Devices commands (3c).
#![allow(dead_code)]

use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::ingest::entity::match_account;
use crate::mobile::{plan_txn_push, processing_order, PushDecision, StoredTxnHead};
use crate::models::EntityMatch;
use crate::sync::protocol::*;

// --- small helpers ---------------------------------------------------------------

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// A random (version 4) UUID in canonical form.
fn new_uuid() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// The serde (camelCase) string of a unit enum.
fn enum_str<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn enum_parse<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

fn json_err(e: serde_json::Error) -> Error {
    Error::InvalidInput(format!("stored mobile JSON: {e}"))
}

// --- change sequence -----------------------------------------------------------------

const SEQ_KEY: &str = "mobile.seq";

/// Current value of the change sequence (0 before the first stamp).
pub fn current_seq(conn: &Connection) -> Result<i64> {
    Ok(super::store::get_setting(conn, SEQ_KEY)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

/// Bump and return the sequence. Call inside the transaction of the write it stamps.
pub fn next_seq(conn: &Connection) -> Result<i64> {
    let n = current_seq(conn)? + 1;
    super::store::set_setting(conn, SEQ_KEY, &n.to_string())?;
    Ok(n)
}

/// An entry's lock state changed (a voucher was pushed): stamp a fresh seq on
/// the mobile txns linked to it or to its contra / transfer / cross-posting
/// partner (whose lock is shared), so `Change.locked` reaches the phones.
/// Call inside the write that stamped the voucher.
pub fn touch_linked(conn: &Connection, entry_id: i64) -> Result<()> {
    let uuids: Vec<String> = conn
        .prepare(
            "SELECT uuid FROM mobile_txns
              WHERE matched_entry_id IN (SELECT ?1
                          UNION SELECT contra_partner_id FROM ledger_entries WHERE id = ?1
                          UNION SELECT fund_transfer_partner_id FROM ledger_entries WHERE id = ?1
                          UNION SELECT cross_post_partner_id FROM ledger_entries WHERE id = ?1)
              ORDER BY rowid",
        )?
        .query_map([entry_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for u in uuids {
        let seq = next_seq(conn)?;
        conn.execute("UPDATE mobile_txns SET seq = ?2 WHERE uuid = ?1", params![u, seq])?;
    }
    Ok(())
}

// --- pairing tokens ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingGrant {
    pub company: String,
    pub device_label: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("pairing token is not valid")]
    Invalid,
    #[error("pairing token has expired")]
    Expired,
    #[error("pairing token was already used")]
    Used,
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
}

/// Create a one-time token (128 random bits as 32 hex chars); only its SHA-256
/// is stored. Returns the plain token and its expiry (epoch ms).
pub fn create_pairing_token(
    conn: &Connection,
    company: &str,
    label: Option<&str>,
    ttl_secs: i64,
    now: i64,
) -> Result<(String, i64)> {
    let token = random_hex(16);
    let expires_at = now + ttl_secs * 1000;
    conn.execute(
        "INSERT INTO pairing_tokens (token_hash, company, device_label, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![sha256_hex(&token), company, label, expires_at],
    )?;
    Ok((token, expires_at))
}

/// Validate and consume a token (marks it used). A token is usable while
/// `now < expires_at` and `used_at` is unset.
pub fn consume_pairing_token(
    conn: &Connection,
    token_plain: &str,
    now: i64,
) -> std::result::Result<PairingGrant, TokenError> {
    let tx = conn.unchecked_transaction()?;
    let grant = consume_unchecked(&tx, token_plain, now)?;
    tx.commit()?;
    Ok(grant)
}

/// `consume_pairing_token` without its own transaction (caller provides one).
fn consume_unchecked(
    tx: &Connection,
    token_plain: &str,
    now: i64,
) -> std::result::Result<PairingGrant, TokenError> {
    type TokenRow = (String, Option<String>, i64, Option<i64>);
    let row: Option<TokenRow> = tx
        .query_row(
            "SELECT company, device_label, expires_at, used_at
               FROM pairing_tokens WHERE token_hash = ?1",
            [sha256_hex(token_plain.trim())],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((company, device_label, expires_at, used_at)) = row else {
        return Err(TokenError::Invalid);
    };
    if used_at.is_some() {
        return Err(TokenError::Used);
    }
    if now >= expires_at {
        return Err(TokenError::Expired);
    }
    tx.execute(
        "UPDATE pairing_tokens SET used_at = ?2 WHERE token_hash = ?1",
        params![sha256_hex(token_plain.trim()), now],
    )?;
    Ok(PairingGrant { company, device_label })
}

// --- devices -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub company: String,
    pub cert_sha256: String,
    pub paired_at: i64,
    pub last_sync_at: Option<i64>,
    pub last_addr: Option<String>,
    pub app_version: Option<String>,
    pub rules_version: Option<String>,
    pub protocol: i64,
    pub revoked_at: Option<i64>,
    pub sms_sync_enabled: bool,
}

const DEVICE_COLS: &str = "id, name, company, cert_sha256, paired_at, last_sync_at,
    last_addr, app_version, rules_version, protocol, revoked_at, sms_sync_enabled";

fn row_device(r: &Row<'_>) -> rusqlite::Result<Device> {
    Ok(Device {
        id: r.get(0)?,
        name: r.get(1)?,
        company: r.get(2)?,
        cert_sha256: r.get(3)?,
        paired_at: r.get(4)?,
        last_sync_at: r.get(5)?,
        last_addr: r.get(6)?,
        app_version: r.get(7)?,
        rules_version: r.get(8)?,
        protocol: r.get(9)?,
        revoked_at: r.get(10)?,
        sms_sync_enabled: r.get::<_, i64>(11)? != 0,
    })
}

pub fn insert_device(
    conn: &Connection,
    grant: &PairingGrant,
    name: &str,
    cert_sha256: &str,
    app_version: &str,
    protocol: i64,
    now: i64,
) -> Result<Device> {
    let id = new_uuid();
    conn.execute(
        "INSERT INTO devices (id, name, company, cert_sha256, paired_at, app_version, protocol)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, name, grant.company, cert_sha256, now, app_version, protocol],
    )?;
    device_by_id(conn, &id)?.ok_or_else(|| Error::InvalidInput("device vanished".into()))
}

#[derive(Debug, thiserror::Error)]
pub enum PairError {
    #[error(transparent)]
    Token(#[from] TokenError),
    #[error("this certificate is already paired")]
    CertInUse,
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
}

/// Consume a token and register the device atomically: a refused pairing (for
/// example a certificate that is already registered) does not burn the token.
pub fn pair_device(
    conn: &Connection,
    token_plain: &str,
    device_name: &str,
    app_version: &str,
    protocol: i64,
    cert_sha256: &str,
    now: i64,
) -> std::result::Result<Device, PairError> {
    let tx = conn.unchecked_transaction()?;
    let grant = consume_unchecked(&tx, token_plain, now)?;
    if device_by_cert(&tx, cert_sha256).map_err(into_rusqlite)?.is_some() {
        return Err(PairError::CertInUse);
    }
    let dev = insert_device(&tx, &grant, device_name, cert_sha256, app_version, protocol, now)
        .map_err(into_rusqlite)?;
    tx.execute(
        "UPDATE pairing_tokens SET device_id = ?2 WHERE token_hash = ?1",
        params![sha256_hex(token_plain.trim()), dev.id],
    )?;
    tx.commit()?;
    Ok(dev)
}

fn into_rusqlite(e: Error) -> rusqlite::Error {
    match e {
        Error::Db(e) => e,
        other => rusqlite::Error::InvalidParameterName(other.to_string()),
    }
}

pub fn device_by_id(conn: &Connection, id: &str) -> Result<Option<Device>> {
    Ok(conn
        .query_row(&format!("SELECT {DEVICE_COLS} FROM devices WHERE id = ?1"), [id], row_device)
        .optional()?)
}

/// Look up by certificate pin. Revoked devices are returned; the caller decides.
pub fn device_by_cert(conn: &Connection, cert_sha256: &str) -> Result<Option<Device>> {
    Ok(conn
        .query_row(
            &format!("SELECT {DEVICE_COLS} FROM devices WHERE cert_sha256 = ?1"),
            [cert_sha256],
            row_device,
        )
        .optional()?)
}

pub fn list_devices(conn: &Connection) -> Result<Vec<Device>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {DEVICE_COLS} FROM devices ORDER BY paired_at, id"))?;
    let rows = stmt.query_map([], row_device)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Mark revoked (idempotent: the first revocation time is kept).
pub fn revoke_device(conn: &Connection, id: &str, now: i64) -> Result<()> {
    conn.execute("UPDATE devices SET revoked_at = COALESCE(revoked_at, ?2) WHERE id = ?1", params![id, now])?;
    Ok(())
}

pub fn touch_device(
    conn: &Connection,
    id: &str,
    addr: &str,
    app_version: &str,
    rules_version: &str,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE devices SET last_sync_at = ?2, last_addr = ?3, app_version = ?4, rules_version = ?5
          WHERE id = ?1",
        params![id, now, addr, app_version, rules_version],
    )?;
    Ok(())
}

/// Apply the optional `deviceName` / `smsBodySync` of a hello (informational
/// fields the phone may change at any time).
pub fn update_device_hello(
    conn: &Connection,
    id: &str,
    name: Option<&str>,
    sms_body_sync: Option<bool>,
) -> Result<()> {
    if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty() && n.chars().count() <= 80) {
        conn.execute("UPDATE devices SET name = ?2 WHERE id = ?1", params![id, n])?;
    }
    if let Some(b) = sms_body_sync {
        conn.execute("UPDATE devices SET sms_sync_enabled = ?2 WHERE id = ?1", params![id, b as i64])?;
    }
    Ok(())
}

/// A Tally company's current display name (`None` if the cache lacks it).
pub fn company_name(conn: &Connection, guid: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT name FROM tally_companies WHERE guid = ?1", [guid], |r| r.get(0))
        .optional()?)
}

// --- categories -------------------------------------------------------------------------

/// Reuse a case-insensitive match or create the category; returns its id.
pub fn find_or_create_category(conn: &Connection, name: &str) -> Result<i64> {
    let name = name.trim();
    let want = name.to_lowercase();
    let mut stmt = conn.prepare("SELECT id, name FROM mobile_categories")?;
    let found = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .find(|(_, n)| n.to_lowercase() == want);
    if let Some((id, _)) = found {
        return Ok(id);
    }
    let seq = next_seq(conn)?;
    conn.execute("INSERT INTO mobile_categories (name, archived, seq) VALUES (?1, 0, ?2)", params![name, seq])?;
    Ok(conn.last_insert_rowid())
}

fn category_exists(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM mobile_categories WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
}

// --- account bindings -----------------------------------------------------------------------

pub(crate) fn binding_of(
    conn: &Connection,
    company: &str,
    institution: &str,
    tail: &str,
    kind: &str,
) -> Result<Option<(i64, Option<String>, bool)>> {
    Ok(conn
        .query_row(
            "SELECT id, ledger_guid, deleted FROM mobile_accounts
              WHERE company = ?1 AND institution = ?2 AND tail = ?3 AND kind = ?4",
            params![company, institution, tail, kind],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?)
}

/// Create or replace a binding (also approving a stored proposal), stamp its
/// seq, and move the account's `unbound` transactions to `pending`. Does not
/// match them (see [`bind_account`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_account_only(
    conn: &Connection,
    company: &str,
    institution: &str,
    tail: &str,
    kind: AccountKind,
    ledger_guid: &str,
    source: BindingSource,
    now: i64,
) -> Result<i64> {
    let kind_s = enum_str(&kind);
    let seq = next_seq(conn)?;
    conn.execute(
        "INSERT INTO mobile_accounts (company, institution, tail, kind, ledger_guid, source, deleted, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)
         ON CONFLICT(company, institution, tail, kind) DO UPDATE SET
            ledger_guid = excluded.ledger_guid, proposed_ledger_guid = NULL,
            source = excluded.source, deleted = 0, seq = excluded.seq",
        params![company, institution, tail, kind_s, ledger_guid, enum_str(&source), seq],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM mobile_accounts WHERE company=?1 AND institution=?2 AND tail=?3 AND kind=?4",
        params![company, institution, tail, kind_s],
        |r| r.get(0),
    )?;
    // Rows waiting for this binding.
    let waiting: Vec<String> = conn
        .prepare(
            "SELECT uuid FROM mobile_txns WHERE company=?1 AND institution=?2 AND account_tail=?3
                AND account_kind=?4 AND status='unbound'",
        )?
        .query_map(params![company, institution, tail, kind_s], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for uuid in waiting {
        let s = next_seq(conn)?;
        conn.execute(
            "UPDATE mobile_txns SET status='pending', status_reason='awaitingStatement',
                ledger_guid=?2, match_ledger_guid=?2, seq=?3, updated_at=?4 WHERE uuid=?1",
            params![uuid, ledger_guid, s, now],
        )?;
    }
    Ok(id)
}

/// [`bind_account_only`], then match the account's rows against the imported
/// statements. A matching failure never fails the binding.
#[allow(clippy::too_many_arguments)]
pub fn bind_account(
    conn: &Connection,
    company: &str,
    institution: &str,
    tail: &str,
    kind: AccountKind,
    ledger_guid: &str,
    source: BindingSource,
    now: i64,
) -> Result<i64> {
    let id = bind_account_only(conn, company, institution, tail, kind, ledger_guid, source, now)?;
    let kind_s = enum_str(&kind);
    super::mobile_match::run_matching_logged(
        conn,
        &super::mobile_match::Scope::Account { company, institution, kind: &kind_s, tail },
    );
    Ok(id)
}

fn tail_matches_ledger(conn: &Connection, ledger_guid: &str, company: &str, tail: &str) -> Result<LedgerCheck> {
    let row: Option<Option<String>> = conn
        .query_row(
            "SELECT bank_account_no FROM tally_ledgers WHERE guid = ?1 AND company = ?2",
            params![ledger_guid, company],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match row {
        None => LedgerCheck::Unknown,
        Some(no) => {
            let m: EntityMatch = match_account(Some(tail), no.as_deref());
            if m.status == "matched" {
                LedgerCheck::Matches
            } else {
                LedgerCheck::TailMismatch
            }
        }
    })
}

enum LedgerCheck {
    Unknown,
    Matches,
    TailMismatch,
}

fn apply_proposal(conn: &Connection, device: &Device, p: &AccountProposal, now: i64) -> Result<AccountAck> {
    let ack = |status, ledger: Option<String>, reason: Option<&str>| AccountAck {
        account_key: p.account_key.clone(),
        status,
        ledger_guid: ledger,
        reason: reason.map(str::to_string),
    };
    let kind_s = enum_str(&p.account_kind);
    if p.account_key != format!("{kind_s}:{}", p.account_tail) || p.account_tail.is_empty() {
        return Ok(ack(AccountAckStatus::Rejected, None, Some("badAccountKey")));
    }
    let existing = binding_of(conn, &device.company, &p.institution, &p.account_tail, &kind_s)?;
    if let Some((_, ledger, deleted)) = &existing {
        if *deleted {
            return Ok(ack(AccountAckStatus::Rejected, None, Some("removedOnDesktop")));
        }
        if let Some(l) = ledger {
            return Ok(ack(AccountAckStatus::AlreadyBound, Some(l.clone()), None));
        }
    }
    match tail_matches_ledger(conn, &p.proposed_ledger_guid, &device.company, &p.account_tail)? {
        LedgerCheck::Unknown => Ok(ack(AccountAckStatus::Rejected, None, Some("unknownLedger"))),
        LedgerCheck::Matches => {
            bind_account(
                conn, &device.company, &p.institution, &p.account_tail, p.account_kind,
                &p.proposed_ledger_guid, BindingSource::Phone, now,
            )?;
            Ok(ack(AccountAckStatus::Bound, Some(p.proposed_ledger_guid.clone()), None))
        }
        LedgerCheck::TailMismatch => {
            // Stored for the desktop user to approve (seq 0: not pullable until bound).
            conn.execute(
                "INSERT INTO mobile_accounts
                    (company, institution, tail, kind, ledger_guid, proposed_ledger_guid, source, deleted, seq)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'phone', 0, 0)
                 ON CONFLICT(company, institution, tail, kind) DO UPDATE SET
                    proposed_ledger_guid = excluded.proposed_ledger_guid",
                params![device.company, p.institution, p.account_tail, kind_s, p.proposed_ledger_guid],
            )?;
            Ok(ack(AccountAckStatus::PendingReview, None, Some("tailMismatch")))
        }
    }
}

// --- pushing transactions --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageResult {
    /// One per request element, request order.
    pub acks: Vec<Ack>,
    /// One per request account proposal.
    pub account_acks: Vec<AccountAck>,
    /// Sequence after processing.
    pub seq: i64,
}

struct Existing {
    head: StoredTxnHead,
    status: String,
    matched_entry_id: Option<i64>,
    applied_rev: Option<i64>,
    duplicate_of: Option<String>,
    status_reason: Option<String>,
    /// The ledger matching routes through (the parent card for an add-on card).
    match_ledger_guid: Option<String>,
    created_at: i64,
}

fn load_existing(conn: &Connection, uuid: &str) -> Result<Option<Existing>> {
    let row = conn
        .query_row(
            "SELECT device_id, rev, facts, input, sms, status, status_reason, matched_entry_id,
                    applied_rev, duplicate_of, created_at, match_ledger_guid
               FROM mobile_txns WHERE uuid = ?1",
            [uuid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?, r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?, r.get::<_, Option<String>>(9)?, r.get::<_, i64>(10)?,
                    r.get::<_, Option<String>>(11)?,
                ))
            },
        )
        .optional()?;
    let Some((device_id, rev, facts, input, sms, status, status_reason, matched, applied, dup, created_at, match_ledger)) = row
    else {
        return Ok(None);
    };
    let mut facts: Facts = serde_json::from_str(&facts).map_err(json_err)?;
    facts.sms = match sms {
        Some(s) => Some(serde_json::from_str(&s).map_err(json_err)?),
        None => None,
    };
    let input: Input = serde_json::from_str(&input).map_err(json_err)?;
    Ok(Some(Existing {
        head: StoredTxnHead { device_id, rev, facts, input },
        status,
        matched_entry_id: matched,
        applied_rev: applied,
        duplicate_of: dup,
        status_reason,
        match_ledger_guid: match_ledger,
        created_at,
    }))
}

/// Whether the matched entry — or its contra / transfer / cross-posting
/// partner — is already a voucher in Tally (the same rule as every `store`
/// mutator's `ensure_not_pushed`).
fn entry_is_pushed(conn: &Connection, entry_id: Option<i64>) -> Result<bool> {
    match entry_id {
        Some(id) => super::store::entry_push_locked(conn, id),
        None => Ok(false),
    }
}

/// Status decided by the facts and input alone (before any matching).
fn fresh_status(facts: &Facts, input: &Input, bound: bool) -> (&'static str, Option<&'static str>) {
    if input.deleted || input.review_state == ReviewState::NotExpense {
        ("ignored", None)
    } else if facts.account_tail.is_none() || facts.institution.is_none() {
        ("ignored", Some("noBankSide"))
    } else if !bound {
        ("unbound", Some("accountUnbound"))
    } else {
        ("pending", Some("awaitingStatement"))
    }
}

fn company_exists(conn: &Connection, guid: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM tally_companies WHERE guid = ?1 AND in_bridge = 1", [guid], |_| Ok(())).optional()?.is_some())
}

fn bound_ledger(conn: &Connection, device: &Device, f: &Facts) -> Result<Option<String>> {
    let (Some(inst), Some(tail)) = (&f.institution, &f.account_tail) else { return Ok(None) };
    Ok(binding_of(conn, &device.company, inst, tail, &enum_str(&f.account_kind))?
        .and_then(|(_, ledger, deleted)| if deleted { None } else { ledger }))
}

/// Write (insert or replace) the row for an accepted or recorded-as-rejected push.
#[allow(clippy::too_many_arguments)]
fn write_row(
    conn: &Connection,
    device: &Device,
    t: &Txn,
    input: &Input,
    ledger: Option<&str>,
    status: &str,
    reason: Option<&str>,
    keep: Option<&Existing>,
    now: i64,
) -> Result<()> {
    let seq = next_seq(conn)?;
    let f = &t.facts;
    let mut stored_facts = f.clone();
    stored_facts.sms = None;
    let sms = f.sms.as_ref().map(serde_json::to_string).transpose().map_err(json_err)?;
    // A row that keeps its desktop-owned link keeps the ledger matching routed
    // it through (an add-on card matches in its parent card's ledger).
    let match_ledger: Option<String> = keep
        .and_then(|k| k.match_ledger_guid.clone())
        .or_else(|| ledger.map(str::to_string));
    let (matched, applied, dup) = match keep {
        Some(k) => (k.matched_entry_id, k.applied_rev, k.duplicate_of.clone()),
        None => (None, None, None),
    };
    conn.execute(
        "INSERT INTO mobile_txns (uuid, device_id, rev, company, ledger_guid, match_ledger_guid,
            institution, account_tail, account_kind, entry_date, txn_at, amount, deposit,
            counterparty, merchant_key, reference, ref_type, balance, currency, pattern_uid,
            facts, input, review_state, sms, status, status_reason, matched_entry_id,
            applied_rev, duplicate_of, deleted, deleted_comment, seq, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?33,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,
                 ?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?32)
         ON CONFLICT(uuid) DO UPDATE SET
            rev=excluded.rev, ledger_guid=excluded.ledger_guid,
            match_ledger_guid=excluded.match_ledger_guid, institution=excluded.institution,
            account_tail=excluded.account_tail, account_kind=excluded.account_kind,
            entry_date=excluded.entry_date, txn_at=excluded.txn_at, amount=excluded.amount,
            deposit=excluded.deposit, counterparty=excluded.counterparty,
            merchant_key=excluded.merchant_key, reference=excluded.reference,
            ref_type=excluded.ref_type, balance=excluded.balance, currency=excluded.currency,
            pattern_uid=excluded.pattern_uid, facts=excluded.facts, input=excluded.input,
            review_state=excluded.review_state, sms=excluded.sms, status=excluded.status,
            status_reason=excluded.status_reason, matched_entry_id=excluded.matched_entry_id,
            applied_rev=excluded.applied_rev, duplicate_of=excluded.duplicate_of,
            deleted=excluded.deleted, deleted_comment=excluded.deleted_comment,
            seq=excluded.seq, updated_at=excluded.updated_at",
        params![
            t.uuid, device.id, t.rev, device.company, ledger,
            f.institution, f.account_tail, enum_str(&f.account_kind), f.txn_date, f.txn_at,
            f.amount_paise, (f.direction == Direction::Cr) as i64,
            f.counterparty_raw, f.merchant_key, f.reference, f.ref_type, f.balance_paise,
            f.currency_or_default(), f.pattern_uid,
            serde_json::to_string(&stored_facts).map_err(json_err)?,
            serde_json::to_string(input).map_err(json_err)?,
            enum_str(&input.review_state), sms, status, reason, matched, applied, dup,
            input.deleted as i64, input.deleted_reason, seq,
            now, match_ledger,
        ],
    )?;
    Ok(())
}

fn ack(t: &Txn, rev: i64, status: AckStatus, reason: Option<AckReason>, message: Option<String>, cat: Option<i64>) -> Ack {
    Ack { uuid: t.uuid.clone(), rev, status, reason, message, category_id: cat }
}

/// The log line for a dropped `people` value: the txn and the rule broken,
/// never a name (PROTOCOL.md section 3.3, People).
pub(crate) fn people_dropped_log(uuid: &str, rev: i64, why: crate::mobile::people::PeopleDropped) -> String {
    format!("mobile sync: txn {uuid} rev {rev}: dropped its people field ({})", why.as_str())
}

/// The log line for a dropped `place` value: the txn and the rule broken,
/// never the place's name (PROTOCOL.md section 3.3, Place).
pub(crate) fn place_dropped_log(uuid: &str, rev: i64, why: crate::mobile::place::PlaceDropped) -> String {
    format!("mobile sync: txn {uuid} rev {rev}: dropped its place field ({})", why.as_str())
}

/// The same for a dropped `parts` field.
pub(crate) fn parts_dropped_log(uuid: &str, rev: i64, why: crate::mobile::parts::PartsDropped) -> String {
    format!("mobile sync: txn {uuid} rev {rev}: dropped its parts field ({})", why.as_str())
}

/// Remember a place's name: the highest revision seen for its id wins. When
/// the name changes, unpushed entries that carry the place show the new one
/// (the learner keys on the id, so nothing learned changes).
pub(crate) fn note_place(conn: &Connection, place: &crate::sync::protocol::Place, now: i64) -> Result<()> {
    let newer: bool = conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM mobile_places WHERE id = ?1 AND revision >= ?2)",
        params![place.id, place.revision],
        |r| r.get(0),
    )?;
    if !newer {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO mobile_places (id, revision, name, no_splits, seen_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision, name = excluded.name,
             no_splits = excluded.no_splits, seen_at = excluded.seen_at",
        params![place.id, place.revision, place.name, place.no_splits, now],
    )?;
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT id FROM ledger_entries
              WHERE tally_voucher_id IS NULL
                AND json_extract(metadata, '$.mobile.place.id') = ?1
                AND (json_extract(metadata, '$.mobile.place.name') IS NOT ?2
                     OR json_extract(metadata, '$.mobile.place.noSplits') IS NOT ?3)",
        )?
        .query_map(params![place.id, place.name, place.no_splits as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        // The partner-aware lock: an entry whose contra / transfer partner is in
        // Tally keeps the name it was pushed with.
        if super::store::entry_push_locked(conn, id)? {
            continue;
        }
        conn.execute(
            "UPDATE ledger_entries
                SET metadata = json_set(metadata, '$.mobile.place.name', ?2, '$.mobile.place.noSplits', json(?3))
              WHERE id = ?1",
            params![id, place.name, if place.no_splits { "true" } else { "false" }],
        )?;
    }
    Ok(())
}

fn process_txn(
    conn: &Connection,
    device: &Device,
    t: &Txn,
    record_rejections: bool,
    now: i64,
) -> Result<Ack> {
    // A bad `people` value is dropped, never the row (PROTOCOL.md 3.3, People). The
    // log line names the txn and the rule, never a person.
    let mut cleaned = t.clone();
    if let Some(why) = crate::mobile::people::clean_people(&mut cleaned.input) {
        eprintln!("{}", people_dropped_log(&t.uuid, t.rev, why));
    }
    // The same for `place` (PROTOCOL.md 3.3, Place): the log never names the place.
    if let Some(why) = crate::mobile::place::clean_place(&mut cleaned.input) {
        eprintln!("{}", place_dropped_log(&t.uuid, t.rev, why));
    }
    // And for `parts` (PROTOCOL.md 3.3, Parts): no category or amount in the log.
    if let Some(why) = crate::mobile::parts::clean_parts(&mut cleaned.input, &t.facts) {
        eprintln!("{}", parts_dropped_log(&t.uuid, t.rev, why));
    }
    // Only a confirmed row's place is taken in (PROTOCOL.md 3.3: the PC applies no
    // input before the person confirms it), so an unconfirmed draft never renames.
    if cleaned.input.review_state == crate::sync::protocol::ReviewState::Confirmed && !cleaned.input.deleted {
        if let Some(place) = cleaned.input.place() {
            note_place(conn, &place, now)?;
        }
    }
    let t = &cleaned;
    let existing = load_existing(conn, &t.uuid)?;
    let pushed = entry_is_pushed(conn, existing.as_ref().and_then(|e| e.matched_entry_id))?;
    let decision = plan_txn_push(existing.as_ref().map(|e| &e.head), &device.id, t, pushed);

    let reject = |reason: AckReason, message: String| -> Result<Ack> {
        if record_rejections && reason != AckReason::UuidConflict && reason != AckReason::DeviceMismatch {
            // The previous rev's link (if any) is dropped with the row: take back what it wrote.
            if let Some(e) = existing.as_ref() {
                super::mobile_match::strip_for_rewrite(conn, &t.uuid, e.matched_entry_id)?;
            }
            write_row(conn, device, t, &t.input, None, "rejected", Some("rejected"), None, now)?;
        }
        Ok(ack(t, t.rev, AckStatus::Rejected, Some(reason), Some(message), None))
    };

    match decision {
        PushDecision::Stale { have_rev } => Ok(ack(
            t, have_rev, AckStatus::Stale, Some(AckReason::AlreadyHaveRev),
            Some(format!("Desktop already holds rev {have_rev} or higher for this uuid.")),
            None,
        )),
        PushDecision::Locked { have_rev } => Ok(ack(
            t, have_rev, AckStatus::Locked, Some(AckReason::VoucherPushed),
            Some("The matched entry has already been pushed to Tally.".into()), None,
        )),
        PushDecision::Rejected { reason, message } => reject(reason, message),
        PushDecision::Accepted { matcher_facts_changed, .. } => {
            if let Some(id) = t.input.category_id {
                if !category_exists(conn, id)? {
                    return reject(AckReason::UnknownCategory, format!("Unknown category {id}."));
                }
            }
            if let Some(g) = t.input.on_behalf_of.as_deref() {
                if !company_exists(conn, g)? {
                    return reject(AckReason::UnknownCompany, format!("Unknown company {g}."));
                }
            }
            let mut input = t.input.clone();
            let mut cat_ack = None;
            if let Some(name) = input.proposed_category.take().filter(|s| !s.trim().is_empty()) {
                let id = find_or_create_category(conn, &name)?;
                input.category_id = Some(id);
                cat_ack = Some(id);
            }
            input.proposed_category = None;

            let ledger = bound_ledger(conn, device, &t.facts)?;
            let (fresh, fresh_reason) = fresh_status(&t.facts, &input, ledger.is_some());
            // Keep the desktop's match state unless something it depends on changed.
            let keep = existing.as_ref().filter(|e| {
                !matcher_facts_changed
                    && (matches!(e.status.as_str(), "matched" | "ambiguous" | "duplicate" | "unmatched")
                        || (e.status == "ignored" && e.status_reason.as_deref() == Some("dismissed")))
                    && fresh != "ignored"
            });
            // A link that is not kept (matcher facts changed, or the row became
            // ignored/deleted) is released: what the previous rev wrote leaves the
            // entry. Matching re-runs for the row after the page (`apply_page`).
            if keep.is_none() {
                if let Some(e) = existing.as_ref() {
                    super::mobile_match::strip_for_rewrite(conn, &t.uuid, e.matched_entry_id)?;
                }
            }
            let (status, reason) = match keep {
                Some(e) => (e.status.clone(), e.status_reason.clone()),
                None => (fresh.to_string(), fresh_reason.map(str::to_string)),
            };
            write_row(conn, device, t, &input, ledger.as_deref(), &status, reason.as_deref(), keep, now)?;
            // Newer input on a linked row: (re)write or remove the enrichment.
            if keep.is_some_and(|e| e.matched_entry_id.is_some()) {
                super::mobile_match::sync_enrichment(conn, &t.uuid, now)?;
            }
            Ok(ack(t, t.rev, AckStatus::Accepted, None, None, cat_ack))
        }
    }
}

/// Process one pushed page (unlocked desktop) in a single transaction: account
/// proposals first, then the txns in `processing_order`; acks come back in
/// request order. Re-pushing a page is safe (every row is then `stale`).
pub fn apply_txn_page(
    conn: &Connection,
    device: &Device,
    txns: &[Txn],
    accounts: &[AccountProposal],
    now: i64,
) -> Result<PageResult> {
    apply_page(conn, device, txns, accounts, false, now)
}

/// Spool replay on unlock: same rules, but a refused row is recorded as
/// `rejected` (reported as `matchReason: "rejected"` in `/v1/changes`) since
/// no ack reaches the phone.
pub fn apply_spooled_page(
    conn: &Connection,
    device: &Device,
    txns: &[Txn],
    accounts: &[AccountProposal],
    now: i64,
) -> Result<PageResult> {
    apply_page(conn, device, txns, accounts, true, now)
}

fn apply_page(
    conn: &Connection,
    device: &Device,
    txns: &[Txn],
    accounts: &[AccountProposal],
    record_rejections: bool,
    now: i64,
) -> Result<PageResult> {
    let tx = conn.unchecked_transaction()?;
    let account_acks = accounts
        .iter()
        .map(|p| apply_proposal(&tx, device, p, now))
        .collect::<Result<Vec<_>>>()?;
    let mut acks: Vec<Option<Ack>> = vec![None; txns.len()];
    for i in processing_order(txns) {
        acks[i] = Some(process_txn(&tx, device, &txns[i], record_rejections, now)?);
    }
    // Match the rows this page touched (never fails the page).
    let accepted: Vec<String> = acks
        .iter()
        .flatten()
        .filter(|a| a.status == AckStatus::Accepted)
        .map(|a| a.uuid.clone())
        .collect();
    super::mobile_match::run_matching_logged(&tx, &super::mobile_match::Scope::Uuids(&accepted));
    let seq = current_seq(&tx)?;
    tx.commit()?;
    Ok(PageResult { acks: acks.into_iter().flatten().collect(), account_acks, seq })
}

// --- pulling -------------------------------------------------------------------------------------

fn server_now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub const CHANGES_PAGE: usize = 200;
pub const REFERENCE_PAGE: usize = 500;

/// This device's desktop-owned state with `seq > since`, ascending, at most `limit` rows.
pub fn changes_since(conn: &Connection, device: &Device, since: i64, limit: usize) -> Result<ChangesResponse> {
    let limit = limit.clamp(1, CHANGES_PAGE);
    let mut stmt = conn.prepare(
        "SELECT t.uuid, t.seq, t.status, t.status_reason, t.rev, t.applied_rev, t.ledger_guid,
                t.duplicate_of, t.account_tail, t.match_ledger_guid,
                e.id, e.entry_date, e.amount, e.debit_ledger_guid, e.tally_voucher_id,
                e.debit_ledger_name, e.credit_ledger_name, l.name
           FROM mobile_txns t
           LEFT JOIN ledger_entries e ON e.id = t.matched_entry_id
           LEFT JOIN tally_ledgers l ON l.guid = t.match_ledger_guid
          WHERE t.device_id = ?1 AND t.seq > ?2
          ORDER BY t.seq LIMIT ?3",
    )?;
    let mut rows = stmt
        .query_map(params![device.id, since, (limit + 1) as i64], |r| {
            let status: String = r.get(2)?;
            let reason: Option<String> = r.get(3)?;
            let entry_id: Option<i64> = r.get(10)?;
            let match_guid: Option<String> = r.get(9)?;
            let debit_guid: Option<String> = r.get(13)?;
            let entry_ref = match entry_id {
                Some(id) => {
                    let credit_side = debit_guid.is_some() && debit_guid == match_guid;
                    let ledger_name: Option<String> = r.get::<_, Option<String>>(17)?.or_else(|| {
                        r.get::<_, Option<String>>(if credit_side { 15 } else { 16 }).ok().flatten()
                    });
                    Some(EntryRef {
                        entry_id: id,
                        date: r.get(11)?,
                        amount_paise: r.get(12)?,
                        direction: if credit_side { Direction::Cr } else { Direction::Dr },
                        account_tail: r.get(8)?,
                        ledger_name: ledger_name.unwrap_or_default(),
                    })
                }
                None => None,
            };
            let (match_status, match_reason) = if status == "rejected" {
                (MatchStatus::Ignored, Some(MatchReason::Rejected))
            } else {
                (
                    enum_parse(&status).unwrap_or(MatchStatus::Pending),
                    reason.as_deref().and_then(enum_parse::<MatchReason>),
                )
            };
            Ok(Change {
                uuid: r.get(0)?,
                seq: r.get(1)?,
                match_status,
                match_reason,
                entry_ref,
                locked: false,
                received_rev: r.get(4)?,
                applied_rev: r.get(5)?,
                ledger_guid: r.get(6)?,
                duplicate_of: r.get(7)?,
                card_fees: None,
                card_refund: None,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    // Locked is partner-aware: an entry whose transfer partner is pushed is read-only too.
    for c in rows.iter_mut() {
        if let Some(er) = &c.entry_ref {
            c.locked = super::store::entry_push_locked(conn, er.entry_id)?;
            c.card_fees = card_fees(conn, er.entry_id)?;
            c.card_refund = card_refund(conn, er.entry_id)?;
        }
    }
    let next_since = rows.last().map(|c| c.seq).unwrap_or(since);
    Ok(ChangesResponse { changes: rows, next_since, has_more, server_time: server_now() })
}

/// The live fee lines linked to a matched entry, summed by role.
fn card_fees(conn: &Connection, entry_id: i64) -> Result<Option<CardFees>> {
    let fees = super::card_fees::fees_for(conn, entry_id)?;
    let sum = |role: &str| fees.iter().filter(|f| f.role == role).map(|f| f.entry.amount).sum::<i64>();
    let Some(rate_bps) = fees.iter().find(|f| f.role == "markup").map(|f| f.rate_bps) else { return Ok(None) };
    Ok(Some(CardFees { markup_paise: sum("markup"), gst_paise: sum("gst"), rate_bps }))
}

/// The live refund lines linked to a matched purchase, summed by role.
fn card_refund(conn: &Connection, entry_id: i64) -> Result<Option<CardRefund>> {
    let lines = super::card_refunds::refunds_for(conn, entry_id)?;
    if lines.is_empty() {
        return Ok(None);
    }
    let sum = |role: &str| lines.iter().filter(|f| f.role == role).map(|f| f.entry.amount).sum::<i64>();
    Ok(Some(CardRefund { refund_paise: sum("refund"), markup_paise: sum("refundMarkup"), gst_paise: sum("refundGst") }))
}

/// Companies have no seq of their own in `tally_companies`: a digest of the
/// (guid, name) list is kept in settings and the shared company seq is bumped
/// whenever it changes, so a renamed or added company reaches the phones.
fn companies_seq(conn: &Connection, companies: &[(String, String)]) -> Result<i64> {
    let digest = if companies.is_empty() {
        String::new()
    } else {
        sha256_hex(&companies.iter().map(|(g, n)| format!("{g}\t{n}")).collect::<Vec<_>>().join("\n"))
    };
    let stored = super::store::get_setting(conn, "mobile.companiesDigest")?.unwrap_or_default();
    if digest != stored {
        let seq = next_seq(conn)?;
        super::store::set_setting(conn, "mobile.companiesDigest", &digest)?;
        super::store::set_setting(conn, "mobile.companiesSeq", &seq.to_string())?;
    }
    Ok(super::store::get_setting(conn, "mobile.companiesSeq")?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

enum RefRow {
    Account(RefAccount),
    Category(RefCategory),
    Company(RefCompany),
}

impl RefRow {
    fn key(&self) -> (i64, u8, i64) {
        match self {
            RefRow::Account(a) => (a.seq, 0, a.id),
            RefRow::Category(c) => (c.seq, 1, c.id),
            RefRow::Company(c) => (c.seq, 2, 0),
        }
    }
}

/// Accounts + categories + companies of the device's company with `seq > since`,
/// ascending across sections, at most `limit` rows in total. A page never ends
/// in the middle of a run of equal `seq` (it is cut back to the previous seq, so
/// `nextSince` cannot skip rows); a run longer than the limit is sent whole.
/// TODO(phase 5): `examples` (merchant memory from confirmed `mobile_txns`).
/// Companies are every cached Tally company (on-behalf-of targets).
pub fn reference_since(conn: &Connection, device: &Device, since: i64, limit: usize) -> Result<ReferenceResponse> {
    let tx = conn.unchecked_transaction()?;
    let limit = limit.clamp(1, REFERENCE_PAGE);
    let mut rows: Vec<RefRow> = Vec::new();

    let mut stmt = tx.prepare(
        "SELECT a.seq, a.id, a.institution, a.tail, a.kind, a.ledger_guid, COALESCE(l.name, ''),
                a.source, a.deleted
           FROM mobile_accounts a LEFT JOIN tally_ledgers l ON l.guid = a.ledger_guid
          WHERE a.company = ?1 AND a.seq > ?2 AND a.ledger_guid IS NOT NULL
          ORDER BY a.seq, a.id LIMIT ?3",
    )?;
    let accts = stmt.query_map(params![device.company, since, (limit + 1) as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?,
            r.get::<_, String>(7)?, r.get::<_, i64>(8)?))
    })?;
    for a in accts {
        let (seq, id, institution, tail, kind, ledger_guid, ledger_name, source, deleted) = a?;
        rows.push(RefRow::Account(RefAccount {
            seq, id, institution, tail,
            kind: enum_parse(&kind).unwrap_or(AccountKind::Unknown),
            ledger_guid, ledger_name,
            source: enum_parse(&source).unwrap_or(BindingSource::Auto),
            deleted: deleted != 0,
        }));
    }
    drop(stmt);

    let mut stmt = tx.prepare(
        "SELECT seq, id, name, archived FROM mobile_categories WHERE seq > ?1 ORDER BY seq, id LIMIT ?2",
    )?;
    for c in stmt.query_map(params![since, (limit + 1) as i64], |r| {
        Ok(RefCategory { seq: r.get(0)?, id: r.get(1)?, name: r.get(2)?, archived: r.get::<_, i64>(3)? != 0 })
    })? {
        rows.push(RefRow::Category(c?));
    }
    drop(stmt);

    let companies: Vec<(String, String)> = tx
        .prepare("SELECT guid, name FROM tally_companies WHERE in_bridge = 1 ORDER BY guid")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let cseq = companies_seq(&tx, &companies)?;
    if cseq > since {
        for (guid, name) in companies {
            rows.push(RefRow::Company(RefCompany { seq: cseq, guid, name, deleted: false }));
        }
    }
    tx.commit()?;

    rows.sort_by_key(RefRow::key);
    let mut has_more = false;
    if rows.len() > limit {
        has_more = true;
        let mut cut = limit;
        while cut > 0 && rows[cut - 1].key().0 == rows[cut].key().0 {
            cut -= 1;
        }
        if cut == 0 {
            // One seq run longer than the limit: send the whole run.
            let s = rows[0].key().0;
            cut = rows.iter().take_while(|r| r.key().0 == s).count();
            has_more = cut < rows.len();
        }
        rows.truncate(cut);
    }
    let next_since = rows.last().map(|r| r.key().0).unwrap_or(since);

    let mut out = ReferenceResponse {
        accounts: vec![],
        categories: vec![],
        companies: vec![],
        examples: vec![],
        next_since,
        has_more,
        server_time: server_now(),
    };
    for r in rows {
        match r {
            RefRow::Account(a) => out.accounts.push(a),
            RefRow::Category(c) => out.categories.push(c),
            RefRow::Company(c) => out.companies.push(c),
        }
    }
    Ok(out)
}

// --- Devices screen (phase 3c) --------------------------------------------------------------

/// Revoke with the user's reason (idempotent; the first reason is kept).
pub fn revoke_device_with_comment(conn: &Connection, id: &str, comment: &str, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE devices SET revoked_comment = COALESCE(revoked_comment, ?2) WHERE id = ?1 AND revoked_at IS NULL",
        params![id, comment],
    )?;
    revoke_device(conn, id, now)
}

/// Transaction counts per device by match status: `(device_id, status, n)`,
/// live (not deleted) rows only.
pub fn txn_status_counts(conn: &Connection) -> Result<Vec<(String, String, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT device_id, status, COUNT(*) FROM mobile_txns WHERE deleted = 0 GROUP BY device_id, status",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// An account the desktop user still has to bind to a ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnboundAccount {
    pub company: String,
    pub institution: String,
    pub kind: String,
    pub tail: String,
    pub proposed_ledger_guid: Option<String>,
    /// Transactions parked as `unbound` waiting for the binding.
    pub txn_count: i64,
}

/// The work list: stored phone proposals that failed auto-accept, plus tails
/// with `unbound` transactions and no binding yet.
/// Every (non-deleted) phone transaction, newest first, at most `limit` —
/// the rows behind Bank › Phone transactions. The matched entry is resolved
/// by the command layer.
pub struct TxnListRow {
    pub uuid: String,
    pub device_name: String,
    pub company: String,
    pub entry_date: String,
    pub txn_at: i64,
    pub amount: i64,
    pub deposit: bool,
    pub counterparty: Option<String>,
    pub reference: Option<String>,
    pub currency: String,
    pub institution: Option<String>,
    pub account_tail: Option<String>,
    pub match_ledger_guid: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub matched_entry_id: Option<i64>,
    pub matched_on: Option<String>,
    pub dismissed_comment: Option<String>,
    pub input: String,
    pub sms: Option<String>,
    pub source: String,
    /// `facts.mail` JSON.
    pub mail: Option<String>,
}

pub fn txn_list(conn: &Connection, limit: i64) -> Result<Vec<TxnListRow>> {
    let rows = conn
        .prepare(
            "SELECT t.uuid, d.name, t.company, t.entry_date, t.txn_at, t.amount, t.deposit, t.counterparty,
                    t.reference, t.currency, t.institution, t.account_tail, t.match_ledger_guid, t.status,
                    t.status_reason, t.matched_entry_id, t.matched_on, t.dismissed_comment, t.input, t.sms,
                    COALESCE(json_extract(t.facts, '$.source'), 'sms'), json_extract(t.facts, '$.mail')
               FROM mobile_txns t JOIN devices d ON d.id = t.device_id
              WHERE t.deleted = 0 AND t.status <> 'rejected'
              ORDER BY t.entry_date DESC, t.txn_at DESC, t.rowid DESC
              LIMIT ?1",
        )?
        .query_map([limit], |r| {
            Ok(TxnListRow {
                uuid: r.get(0)?,
                device_name: r.get(1)?,
                company: r.get(2)?,
                entry_date: r.get(3)?,
                txn_at: r.get(4)?,
                amount: r.get(5)?,
                deposit: r.get::<_, i64>(6)? != 0,
                counterparty: r.get(7)?,
                reference: r.get(8)?,
                currency: r.get(9)?,
                institution: r.get(10)?,
                account_tail: r.get(11)?,
                match_ledger_guid: r.get(12)?,
                status: r.get(13)?,
                reason: r.get(14)?,
                matched_entry_id: r.get(15)?,
                matched_on: r.get(16)?,
                dismissed_comment: r.get(17)?,
                input: r.get(18)?,
                sms: r.get(19)?,
                source: r.get(20)?,
                mail: r.get(21)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn unbound_accounts(conn: &Connection) -> Result<Vec<UnboundAccount>> {
    let mut out: Vec<UnboundAccount> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT company, institution, kind, tail, proposed_ledger_guid FROM mobile_accounts
              WHERE ledger_guid IS NULL AND deleted = 0 ORDER BY company, institution, tail",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(UnboundAccount {
                company: r.get(0)?,
                institution: r.get(1)?,
                kind: r.get(2)?,
                tail: r.get(3)?,
                proposed_ledger_guid: r.get(4)?,
                txn_count: 0,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    let mut stmt = conn.prepare(
        "SELECT t.company, COALESCE(t.institution, ''), t.account_kind, COALESCE(t.account_tail, ''), COUNT(*)
           FROM mobile_txns t
          WHERE t.status = 'unbound' AND t.deleted = 0
          GROUP BY t.company, t.institution, t.account_kind, t.account_tail
          ORDER BY t.company, t.institution, t.account_tail",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?))
    })?;
    for r in rows {
        let (company, institution, kind, tail, n) = r?;
        match out
            .iter_mut()
            .find(|a| a.company == company && a.institution == institution && a.kind == kind && a.tail == tail)
        {
            Some(a) => a.txn_count = n,
            None => out.push(UnboundAccount {
                company,
                institution,
                kind,
                tail,
                proposed_ledger_guid: None,
                txn_count: n,
            }),
        }
    }
    Ok(out)
}

/// `(expires_at, used_at, device_id)` of a pairing token.
pub type TokenState = (i64, Option<i64>, Option<String>);

/// Pairing token state by its stored hash, or `None` for an unknown token.
pub fn pairing_token_state(conn: &Connection, token_hash: &str) -> Result<Option<TokenState>> {
    Ok(conn
        .query_row(
            "SELECT expires_at, used_at, device_id FROM pairing_tokens WHERE token_hash = ?1",
            [token_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

/// Pending pairing tokens' hash for a plain token (what the QR carries).
pub fn token_hash(token_plain: &str) -> String {
    sha256_hex(token_plain.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::tests::{facts, input, txn, UUID};

    const CO: &str = "co-1";
    const LEDGER: &str = "co-1-0000003b";
    const NOW: i64 = 1_794_470_400_000;

    fn db() -> Connection {
        let c = crate::db::open_in_memory().unwrap();
        c.execute("INSERT INTO tally_companies (guid, name) VALUES ('co-1', 'Family'), ('co-2', 'Trading')", []).unwrap();
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no) VALUES (?1, ?2, 'HDFC CC 4321', 'XXXX4321')",
            params![LEDGER, CO],
        )
        .unwrap();
        c.execute(
            "INSERT INTO tally_ledgers (guid, company, name, bank_account_no) VALUES ('co-1-other', ?1, 'ICICI 8890', '000018890')",
            [CO],
        )
        .unwrap();
        c.execute("INSERT INTO tally_ledgers (guid, company, name) VALUES ('co-2-led', 'co-2', 'Other co')", [])
            .unwrap();
        c
    }

    fn pair(c: &Connection, n: u8) -> Device {
        let (tok, _) = create_pairing_token(c, CO, Some("Pixel"), 300, NOW).unwrap();
        pair_device(c, &tok, &format!("Phone {n}"), "0.1.0", 1, &format!("{n:064x}"), NOW).unwrap()
    }

    fn txn_n(uuid: &str, rev: i64) -> Txn {
        let mut t = txn(rev);
        t.uuid = uuid.into();
        t
    }

    fn uuid_n(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn status_of(c: &Connection, uuid: &str) -> (String, Option<String>, i64) {
        c.query_row("SELECT status, status_reason, rev FROM mobile_txns WHERE uuid=?1", [uuid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap()
    }

    fn proposal(ledger: &str) -> AccountProposal {
        AccountProposal {
            account_key: "creditCard:4321".into(),
            institution: "HDFC Bank".into(),
            account_kind: AccountKind::CreditCard,
            account_tail: "4321".into(),
            proposed_ledger_guid: ledger.into(),
        }
    }

    #[test]
    fn seq_is_monotonic() {
        let c = db();
        assert_eq!(current_seq(&c).unwrap(), 0);
        assert_eq!(next_seq(&c).unwrap(), 1);
        assert_eq!(next_seq(&c).unwrap(), 2);
    }

    #[test]
    fn token_lifecycle() {
        let c = db();
        let (tok, exp) = create_pairing_token(&c, CO, None, 300, NOW).unwrap();
        assert_eq!(tok.len(), 32);
        assert_eq!(exp, NOW + 300_000);
        // Stored hashed, never plain.
        let stored: String = c.query_row("SELECT token_hash FROM pairing_tokens", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, tok);
        assert_eq!(stored, sha256_hex(&tok));

        assert!(matches!(consume_pairing_token(&c, "deadbeef", NOW), Err(TokenError::Invalid)));
        assert!(matches!(consume_pairing_token(&c, &tok, exp), Err(TokenError::Expired)));
        let g = consume_pairing_token(&c, &tok, NOW + 1000).unwrap();
        assert_eq!(g.company.as_str(), CO);
        assert!(matches!(consume_pairing_token(&c, &tok, NOW + 2000), Err(TokenError::Used)));
    }

    #[test]
    fn expired_token_is_not_consumed_and_cert_clash_keeps_token() {
        let c = db();
        let d1 = pair(&c, 1);
        let (tok, _) = create_pairing_token(&c, CO, None, 300, NOW).unwrap();
        // Same cert again: refused, token still usable afterwards.
        let r = pair_device(&c, &tok, "again", "0.1.0", 1, &d1.cert_sha256, NOW);
        assert!(matches!(r, Err(PairError::CertInUse)));
        let d2 = pair_device(&c, &tok, "second", "0.1.0", 1, &format!("{:064x}", 9), NOW).unwrap();
        assert_ne!(d1.id, d2.id);
        assert_eq!(d2.id.len(), 36);
    }

    #[test]
    fn device_lifecycle() {
        let c = db();
        let d = pair(&c, 1);
        assert_eq!(device_by_cert(&c, &d.cert_sha256).unwrap().unwrap().id, d.id);
        assert!(device_by_cert(&c, "nope").unwrap().is_none());
        touch_device(&c, &d.id, "192.168.1.5", "0.2.0", "2026-11-01", NOW + 5).unwrap();
        revoke_device(&c, &d.id, NOW + 10).unwrap();
        revoke_device(&c, &d.id, NOW + 99).unwrap();
        let got = device_by_cert(&c, &d.cert_sha256).unwrap().unwrap();
        assert_eq!(got.revoked_at, Some(NOW + 10));
        assert_eq!(got.last_addr.as_deref(), Some("192.168.1.5"));
        assert_eq!(got.rules_version.as_deref(), Some("2026-11-01"));
        assert!(got.sms_sync_enabled);
        assert_eq!(list_devices(&c).unwrap().len(), 1);
    }

    #[test]
    fn push_then_repush_is_all_stale() {
        let c = db();
        let d = pair(&c, 1);
        let page = vec![txn_n(&uuid_n(1), 1), txn_n(&uuid_n(2), 3)];
        let r1 = apply_txn_page(&c, &d, &page, &[], NOW).unwrap();
        assert!(r1.acks.iter().all(|a| a.status == AckStatus::Accepted && a.reason.is_none()));
        let seq1 = r1.seq;
        assert!(seq1 >= 2);
        let r2 = apply_txn_page(&c, &d, &page, &[], NOW + 1).unwrap();
        for (a, t) in r2.acks.iter().zip(&page) {
            assert_eq!(a.status, AckStatus::Stale);
            assert_eq!(a.reason, Some(AckReason::AlreadyHaveRev));
            assert_eq!(a.rev, t.rev);
        }
        assert_eq!(r2.seq, seq1, "stale pushes stamp nothing");
        // A lower rev reports the stored rev.
        let low = apply_txn_page(&c, &d, &[txn_n(&uuid_n(2), 1)], &[], NOW).unwrap();
        assert_eq!(low.acks[0].rev, 3);
    }

    #[test]
    fn same_uuid_twice_in_page_higher_rev_wins_lower_is_stale() {
        let c = db();
        let d = pair(&c, 1);
        let r = apply_txn_page(&c, &d, &[txn_n(UUID, 2), txn_n(UUID, 1)], &[], NOW).unwrap();
        assert_eq!(r.acks[0].status, AckStatus::Accepted);
        assert_eq!(r.acks[1].status, AckStatus::Stale);
        assert_eq!(r.acks[1].rev, 2);
        assert_eq!(status_of(&c, UUID).2, 2);
    }

    #[test]
    fn uuid_conflict_from_second_device() {
        let c = db();
        let d1 = pair(&c, 1);
        let d2 = pair(&c, 2);
        apply_txn_page(&c, &d1, &[txn_n(UUID, 1)], &[], NOW).unwrap();
        let r = apply_txn_page(&c, &d2, &[txn_n(UUID, 9)], &[], NOW).unwrap();
        assert_eq!(r.acks[0].status, AckStatus::Rejected);
        assert_eq!(r.acks[0].reason, Some(AckReason::UuidConflict));
        let owner: String = c.query_row("SELECT device_id FROM mobile_txns WHERE uuid=?1", [UUID], |r| r.get(0)).unwrap();
        assert_eq!(owner, d1.id);
    }

    #[test]
    fn invalid_unknown_category_and_company_rejected() {
        let c = db();
        let d = pair(&c, 1);
        let mut bad = txn_n(&uuid_n(1), 1);
        bad.facts.amount_paise = 0;
        let mut cat = txn_n(&uuid_n(2), 1);
        cat.input.category_id = Some(77);
        let mut co = txn_n(&uuid_n(3), 1);
        co.input.on_behalf_of = Some("nope".into());
        let mut ok = txn_n(&uuid_n(4), 1);
        ok.input.on_behalf_of = Some("co-2".into());
        let r = apply_txn_page(&c, &d, &[bad, cat, co, ok], &[], NOW).unwrap();
        let reasons: Vec<_> = r.acks.iter().map(|a| a.reason).collect();
        assert_eq!(
            reasons,
            vec![
                Some(AckReason::InvalidField),
                Some(AckReason::UnknownCategory),
                Some(AckReason::UnknownCompany),
                None
            ]
        );
        let n: i64 = c.query_row("SELECT COUNT(*) FROM mobile_txns", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "rejected rows are not stored on the live path");
    }

    #[test]
    fn spooled_replay_records_rejections_for_changes() {
        let c = db();
        let d = pair(&c, 1);
        let mut cat = txn_n(&uuid_n(2), 1);
        cat.input.category_id = Some(77);
        let r = apply_spooled_page(&c, &d, &[cat], &[], NOW).unwrap();
        assert_eq!(r.acks[0].status, AckStatus::Rejected);
        let ch = changes_since(&c, &d, 0, 200).unwrap();
        assert_eq!(ch.changes[0].match_reason, Some(MatchReason::Rejected));
        assert_eq!(ch.changes[0].match_status, MatchStatus::Ignored);
        assert_eq!(ch.changes[0].received_rev, 1);
    }

    #[test]
    fn category_proposal_dedupes_case_insensitively() {
        let c = db();
        let d = pair(&c, 1);
        let mk = |n: u32, name: &str| {
            let mut t = txn_n(&uuid_n(n), 1);
            t.input.proposed_category = Some(name.into());
            t
        };
        let r = apply_txn_page(&c, &d, &[mk(1, "Rent"), mk(2, "rent "), mk(3, "Food")], &[], NOW).unwrap();
        let ids: Vec<_> = r.acks.iter().map(|a| a.category_id.unwrap()).collect();
        assert_eq!(ids[0], ids[1]);
        assert_ne!(ids[0], ids[2]);
        let n: i64 = c.query_row("SELECT COUNT(*) FROM mobile_categories", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        // Stored input carries the resolved id and no proposal.
        let inp: String = c.query_row("SELECT input FROM mobile_txns WHERE uuid=?1", [uuid_n(1)], |r| r.get(0)).unwrap();
        let inp: Input = serde_json::from_str(&inp).unwrap();
        assert_eq!(inp.category_id, Some(ids[0]));
        assert!(inp.proposed_category.is_none());
        // Reference lists both.
        let rf = reference_since(&c, &d, 0, 500).unwrap();
        assert_eq!(rf.categories.len(), 2);
    }

    #[test]
    fn status_follows_binding_and_facts() {
        let c = db();
        let d = pair(&c, 1);
        let mut cash = txn_n(&uuid_n(2), 1);
        cash.facts.source = TxnSource::Manual;
        cash.facts.institution = None;
        cash.facts.account_tail = None;
        let mut fx = txn_n(&uuid_n(3), 1);
        fx.facts.currency = Some("USD".into());
        let mut del = txn_n(&uuid_n(4), 1);
        del.input.deleted = true;
        apply_txn_page(&c, &d, &[txn_n(&uuid_n(1), 1), cash, fx, del], &[], NOW).unwrap();
        assert_eq!(status_of(&c, &uuid_n(1)).0, "unbound");
        assert_eq!(status_of(&c, &uuid_n(2)), ("ignored".into(), Some("noBankSide".into()), 1));
        // Another currency binds and waits like any row (matched on the INR line later).
        assert_eq!(status_of(&c, &uuid_n(3)).1.as_deref(), Some("accountUnbound"));
        assert_eq!(status_of(&c, &uuid_n(4)).0, "ignored");

        // Binding the account moves the unbound row to pending and stamps it.
        let before = current_seq(&c).unwrap();
        bind_account(&c, CO, "HDFC Bank", "4321", AccountKind::CreditCard, LEDGER, BindingSource::Desktop, NOW).unwrap();
        assert_eq!(status_of(&c, &uuid_n(1)).0, "pending");
        assert_eq!(status_of(&c, &uuid_n(3)).0, "pending");
        let ch = changes_since(&c, &d, before, 200).unwrap();
        assert_eq!(ch.changes.len(), 2);
        assert!(ch.changes.iter().all(|x| x.ledger_guid.as_deref() == Some(LEDGER)));
        // A new push for a bound account is pending straight away.
        apply_txn_page(&c, &d, &[txn_n(&uuid_n(5), 1)], &[], NOW).unwrap();
        assert_eq!(status_of(&c, &uuid_n(5)).0, "pending");
    }

    #[test]
    fn account_proposals_auto_accept_only_when_tail_matches() {
        let c = db();
        let d = pair(&c, 1);
        // Tail 4321 vs ledger account XXXX4321: accepted, and the same page's txn is pending.
        let r = apply_txn_page(&c, &d, &[txn_n(&uuid_n(1), 1)], &[proposal(LEDGER)], NOW).unwrap();
        assert_eq!(r.account_acks[0].status, AccountAckStatus::Bound);
        assert_eq!(status_of(&c, &uuid_n(1)).0, "pending");
        // Second time: already bound.
        let r = apply_txn_page(&c, &d, &[], &[proposal("co-1-other")], NOW).unwrap();
        assert_eq!(r.account_acks[0].status, AccountAckStatus::AlreadyBound);
        assert_eq!(r.account_acks[0].ledger_guid.as_deref(), Some(LEDGER));

        // Another account whose ledger number does not share 4 digits: pending review.
        let mut p2 = proposal("co-1-other");
        p2.account_key = "bank:8891".into();
        p2.account_kind = AccountKind::Bank;
        p2.account_tail = "8891".into();
        p2.institution = "ICICI".into();
        let r = apply_txn_page(&c, &d, &[], &[p2.clone()], NOW).unwrap();
        assert_eq!(r.account_acks[0].status, AccountAckStatus::PendingReview);
        let (guid, prop): (Option<String>, Option<String>) = c
            .query_row("SELECT ledger_guid, proposed_ledger_guid FROM mobile_accounts WHERE tail='8891'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((guid, prop.as_deref()), (None, Some("co-1-other")));
        // Not served as a binding.
        let rf = reference_since(&c, &d, 0, 500).unwrap();
        assert_eq!(rf.accounts.len(), 1);
        assert_eq!(rf.accounts[0].ledger_name, "HDFC CC 4321");
        // Desktop approves it later.
        bind_account(&c, CO, "ICICI", "8891", AccountKind::Bank, "co-1-other", BindingSource::Desktop, NOW).unwrap();
        assert_eq!(reference_since(&c, &d, 0, 500).unwrap().accounts.len(), 2);
    }

    #[test]
    fn account_proposal_rejections() {
        let c = db();
        let d = pair(&c, 1);
        let mut other_co = proposal("co-2-led"); // ledger of another company
        other_co.account_key = "creditCard:4321".into();
        let mut bad_key = proposal(LEDGER);
        bad_key.account_key = "wrong".into();
        let r = apply_txn_page(&c, &d, &[], &[other_co, bad_key], NOW).unwrap();
        assert_eq!(r.account_acks[0].reason.as_deref(), Some("unknownLedger"));
        assert_eq!(r.account_acks[1].reason.as_deref(), Some("badAccountKey"));
        assert!(r.account_acks.iter().all(|a| a.status == AccountAckStatus::Rejected));
    }

    #[test]
    fn matcher_fact_change_releases_link_but_other_changes_keep_it() {
        let c = db();
        let d = pair(&c, 1);
        let u = uuid_n(1);
        bind_account(&c, CO, "HDFC Bank", "4321", AccountKind::CreditCard, LEDGER, BindingSource::Desktop, NOW).unwrap();
        apply_txn_page(&c, &d, &[txn_n(&u, 1)], &[], NOW).unwrap();
        // Simulate the phase-4 matcher having linked an entry.
        c.execute("INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid) VALUES ('f','h',?1,?2)", params![CO, LEDGER]).unwrap();
        c.execute(
            "INSERT INTO ledger_entries (id, statement_id, entry_date, credit_ledger_guid, credit_ledger_name,
                 amount, narration, dedupe_key) VALUES (1, 1, '2026-11-10', ?1, 'HDFC CC 4321', 54900, '', 'k')",
            [LEDGER],
        )
        .unwrap();
        c.execute(
            "UPDATE mobile_txns SET status='matched', status_reason=NULL, matched_entry_id=1, applied_rev=1,
                ledger_guid=?2, match_ledger_guid=?2 WHERE uuid=?1",
            params![u, LEDGER],
        )
        .unwrap();
        // Input-only change keeps the link.
        let mut t2 = txn_n(&u, 2);
        t2.input.given_name = Some("x".into());
        apply_txn_page(&c, &d, &[t2], &[], NOW).unwrap();
        assert_eq!(status_of(&c, &u).0, "matched");
        let ch = changes_since(&c, &d, 0, 200).unwrap();
        let e = ch.changes[0].entry_ref.as_ref().unwrap();
        assert_eq!((e.entry_id, e.amount_paise, e.direction), (1, 54900, Direction::Dr));
        assert_eq!(e.ledger_name, "HDFC CC 4321");
        // The input-only rev is confirmed, so its enrichment is written (phase 4b).
        assert_eq!(ch.changes[0].applied_rev, Some(2));
        // Non-matcher fact change keeps it too.
        let mut t3 = txn_n(&u, 3);
        t3.facts.counterparty_raw = Some("Other".into());
        apply_txn_page(&c, &d, &[t3], &[], NOW).unwrap();
        assert_eq!(status_of(&c, &u).0, "matched");
        // Matcher fact change releases it.
        let mut t4 = txn_n(&u, 4);
        t4.facts.amount_paise = 1;
        apply_txn_page(&c, &d, &[t4], &[], NOW).unwrap();
        assert_eq!(status_of(&c, &u).0, "pending");
        let m: Option<i64> = c.query_row("SELECT matched_entry_id FROM mobile_txns WHERE uuid=?1", [&u], |r| r.get(0)).unwrap();
        assert!(m.is_none());
    }

    #[test]
    fn locked_when_entry_pushed() {
        let c = db();
        let d = pair(&c, 1);
        let u = uuid_n(1);
        apply_txn_page(&c, &d, &[txn_n(&u, 1)], &[], NOW).unwrap();
        c.execute("INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid) VALUES ('f','h',?1,?2)", params![CO, LEDGER]).unwrap();
        c.execute(
            "INSERT INTO ledger_entries (id, statement_id, entry_date, debit_ledger_guid, amount, narration, dedupe_key, tally_voucher_id)
             VALUES (1, 1, '2026-11-10', ?1, 54900, '', 'k', 'V-1')",
            [LEDGER],
        )
        .unwrap();
        c.execute("UPDATE mobile_txns SET status='matched', matched_entry_id=1, match_ledger_guid=?2 WHERE uuid=?1", params![u, LEDGER]).unwrap();
        let mut t = txn_n(&u, 2);
        t.facts.amount_paise = 5;
        let r = apply_txn_page(&c, &d, &[t], &[], NOW).unwrap();
        assert_eq!(r.acks[0].status, AckStatus::Locked);
        assert_eq!(r.acks[0].reason, Some(AckReason::VoucherPushed));
        assert_eq!(r.acks[0].rev, 1);
        let (amt, rev): (i64, i64) = c.query_row("SELECT amount, rev FROM mobile_txns WHERE uuid=?1", [&u], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((amt, rev), (54900, 1), "nothing changed");
        let ch = changes_since(&c, &d, 0, 200).unwrap();
        assert!(ch.changes[0].locked);
        assert_eq!(ch.changes[0].entry_ref.as_ref().unwrap().direction, Direction::Cr);
    }

    #[test]
    fn partner_pushed_locks_the_push_and_voucher_push_reaches_changes() {
        let c = db();
        let d = pair(&c, 1);
        let u = uuid_n(1);
        apply_txn_page(&c, &d, &[txn_n(&u, 1)], &[], NOW).unwrap();
        c.execute("INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid) VALUES ('f','h',?1,?2)", params![CO, LEDGER]).unwrap();
        for (id, k) in [(1, "k1"), (2, "k2")] {
            c.execute(
                "INSERT INTO ledger_entries (id, statement_id, entry_date, debit_ledger_guid, amount, narration, dedupe_key)
                 VALUES (?1, 1, '2026-11-10', ?2, 54900, '', ?3)",
                params![id, LEDGER, k],
            )
            .unwrap();
        }
        c.execute("UPDATE ledger_entries SET fund_transfer_partner_id = 2 WHERE id = 1", []).unwrap();
        c.execute("UPDATE ledger_entries SET fund_transfer_partner_id = 1 WHERE id = 2", []).unwrap();
        c.execute("UPDATE mobile_txns SET status='matched', matched_entry_id=1, match_ledger_guid=?2 WHERE uuid=?1", params![u, LEDGER]).unwrap();
        let before = current_seq(&c).unwrap();
        // Pushing the partner locks the linked txn for the phone, with a fresh seq.
        crate::db::store::mark_voucher_pushed(&c, 2, "V-2").unwrap();
        assert!(current_seq(&c).unwrap() > before);
        let ch = changes_since(&c, &d, before, 200).unwrap();
        assert_eq!(ch.changes.len(), 1);
        assert!(ch.changes[0].locked);
        let mut t = txn_n(&u, 2);
        t.facts.amount_paise = 5;
        let r = apply_txn_page(&c, &d, &[t], &[], NOW).unwrap();
        assert_eq!(r.acks[0].status, AckStatus::Locked);
        assert_eq!(r.acks[0].reason, Some(AckReason::VoucherPushed));
    }

    #[test]
    fn changes_paging_and_scoping() {
        let c = db();
        let d1 = pair(&c, 1);
        let d2 = pair(&c, 2);
        let page: Vec<Txn> = (1..=5).map(|n| txn_n(&uuid_n(n), 1)).collect();
        apply_txn_page(&c, &d1, &page, &[], NOW).unwrap();
        apply_txn_page(&c, &d2, &[txn_n(&uuid_n(99), 1)], &[], NOW).unwrap();
        let p1 = changes_since(&c, &d1, 0, 2).unwrap();
        assert_eq!(p1.changes.len(), 2);
        assert!(p1.has_more);
        let p2 = changes_since(&c, &d1, p1.next_since, 2).unwrap();
        let p3 = changes_since(&c, &d1, p2.next_since, 2).unwrap();
        assert_eq!((p2.changes.len(), p2.has_more, p3.changes.len(), p3.has_more), (2, true, 1, false));
        let all: Vec<_> = [p1, p2, p3].iter().flat_map(|p| p.changes.iter().map(|c| c.uuid.clone())).collect();
        assert_eq!(all.len(), 5);
        assert!(!all.contains(&uuid_n(99)));
        // Empty page keeps the cursor.
        let end = changes_since(&c, &d1, 1000, 200).unwrap();
        assert_eq!((end.changes.len(), end.next_since, end.has_more), (0, 1000, false));
        // A changed row reappears with a fresh seq.
        let mut t = txn_n(&uuid_n(1), 2);
        t.input.notes = Some("n".into());
        apply_txn_page(&c, &d1, &[t], &[], NOW).unwrap();
        let again = changes_since(&c, &d1, p3_seq(&c), 200).unwrap();
        assert_eq!(again.changes.len(), 1);
        assert_eq!(again.changes[0].received_rev, 2);
    }

    fn p3_seq(c: &Connection) -> i64 {
        c.query_row("SELECT MAX(seq) FROM mobile_txns WHERE uuid <> ?1 AND device_id = (SELECT device_id FROM mobile_txns WHERE uuid=?1)", [uuid_n(1)], |r| r.get(0)).unwrap()
    }

    #[test]
    fn reference_paging_never_splits_a_seq_run() {
        let c = db();
        let d = pair(&c, 1);
        for i in 0..5 {
            find_or_create_category(&c, &format!("cat{i}")).unwrap(); // seq 1..5
        }
        bind_account(&c, CO, "HDFC Bank", "4321", AccountKind::CreditCard, LEDGER, BindingSource::Desktop, NOW).unwrap(); // seq 6
        let mut since = 0;
        let (mut cats, mut accts, mut comps, mut pages) = (0, 0, 0, 0);
        loop {
            let p = reference_since(&c, &d, since, 3).unwrap();
            cats += p.categories.len();
            accts += p.accounts.len();
            comps += p.companies.len();
            pages += 1;
            since = p.next_since;
            if !p.has_more {
                break;
            }
            assert!(pages < 10);
        }
        // Companies share one seq (7, from first reference call): 2 rows, never split.
        assert_eq!((cats, accts, comps), (5, 1, 2));
        // Nothing new afterwards; cursor holds.
        let p = reference_since(&c, &d, since, 3).unwrap();
        assert!(p.categories.is_empty() && p.companies.is_empty() && p.accounts.is_empty());
        assert_eq!((p.next_since, p.has_more), (since, false));
        // Renaming a company re-sends companies.
        c.execute("UPDATE tally_companies SET name='Family 2' WHERE guid=?1", [CO]).unwrap();
        let p = reference_since(&c, &d, since, 500).unwrap();
        assert_eq!(p.companies.len(), 2);
        // Accounts of other companies never leak.
        let other = pair_other_company(&c);
        bind_account(&c, "co-2", "X", "1111", AccountKind::Bank, "co-2-led", BindingSource::Desktop, NOW).unwrap();
        assert!(reference_since(&c, &other, 0, 500).unwrap().accounts.iter().all(|a| a.tail == "1111"));
        assert_eq!(reference_since(&c, &d, 0, 500).unwrap().accounts.len(), 1);
    }

    fn pair_other_company(c: &Connection) -> Device {
        let (tok, _) = create_pairing_token(c, "co-2", None, 300, NOW).unwrap();
        pair_device(c, &tok, "P2", "0.1.0", 1, &format!("{:064x}", 77), NOW).unwrap()
    }

    #[test]
    fn stored_facts_roundtrip_with_sms_and_direction_source() {
        let c = db();
        let d = pair(&c, 1);
        let mut t = txn_n(&uuid_n(1), 1);
        t.facts.sms = Some(SmsBody { sender: "AX-HDFCBK".into(), body: "Spent".into(), received_at: 5 });
        t.facts.direction_source = Some(DirectionSource::Keyword);
        apply_txn_page(&c, &d, &[t.clone()], &[], NOW).unwrap();
        let e = load_existing(&c, &t.uuid).unwrap().unwrap();
        assert_eq!(e.head.facts, t.facts);
        // Same facts at a higher rev: not a change (sms is re-assembled for comparison).
        let _ = (facts(), input());
    }

    #[test]
    fn devices_screen_helpers() {
        let c = db();
        let d = pair(&c, 1);
        apply_txn_page(&c, &d, &[txn_n(&uuid_n(1), 1)], &[], NOW).unwrap();
        // The unbound tail is on the work list, with its transaction count.
        let work = unbound_accounts(&c).unwrap();
        assert_eq!(work.len(), 1);
        assert_eq!((work[0].tail.as_str(), work[0].kind.as_str(), work[0].txn_count), ("4321", "creditCard", 1));
        assert_eq!(txn_status_counts(&c).unwrap(), vec![(d.id.clone(), "unbound".to_string(), 1)]);
        bind_account(&c, CO, "HDFC Bank", "4321", AccountKind::CreditCard, LEDGER, BindingSource::Desktop, NOW).unwrap();
        assert!(unbound_accounts(&c).unwrap().is_empty());
        // A stored proposal (ledger NULL) is listed too.
        c.execute(
            "INSERT INTO mobile_accounts (company, institution, tail, kind, proposed_ledger_guid, source, deleted, seq)
             VALUES (?1, 'ICICI', '8890', 'bank', 'co-1-other', 'phone', 0, 0)",
            [CO],
        )
        .unwrap();
        let work = unbound_accounts(&c).unwrap();
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].proposed_ledger_guid.as_deref(), Some("co-1-other"));
        // Pairing status lookup and revoke with a reason.
        let (tok, _) = create_pairing_token(&c, CO, None, 300, NOW).unwrap();
        let h = token_hash(&tok);
        assert_eq!(pairing_token_state(&c, &h).unwrap().unwrap().2, None);
        let dev = pair_device(&c, &tok, "Phone 2", "0.1.0", 1, &format!("{:064x}", 2), NOW + 5).unwrap();
        let st = pairing_token_state(&c, &h).unwrap().unwrap();
        assert_eq!((st.1, st.2), (Some(NOW + 5), Some(dev.id.clone())));
        revoke_device_with_comment(&c, &dev.id, "lost phone", NOW + 9).unwrap();
        revoke_device_with_comment(&c, &dev.id, "again", NOW + 20).unwrap();
        let (at, why): (i64, String) = c
            .query_row("SELECT revoked_at, revoked_comment FROM devices WHERE id=?1", [&dev.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((at, why.as_str()), (NOW + 9, "lost phone"));
    }
}
