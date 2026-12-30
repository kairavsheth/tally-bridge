//! Mobile sync: the Devices screen's commands (pairing, revoking, the daemon's
//! status, the unbound-account work list). Thin: the daemon is `sync`, storage
//! `db::mobile`, the QR helpers `mobile::pairing`.

use std::collections::HashMap;

use chrono::Utc;
use tauri::{AppHandle, State};

use crate::commands::auth::data_dir;
use crate::db::{cache, mobile as store, mobile_match, store as entries};
use crate::error::{Error, Result};
use crate::mobile::pairing;
use crate::models::{
    EntryRef, LinkGroupKind, MobileDevice, MobileMatchItem, MobilePairStart, MobilePairStatus, MobileSyncStatus, MobileTxnRow, MobileUnboundAccount,
};
use crate::state::AppState;
use crate::sync::{self, identity, protocol::{AccountKind, BindingSource}};

fn locked() -> Error {
    Error::Auth("database is locked".into())
}

fn to_view(d: store::Device, counts: &HashMap<(String, String), i64>) -> MobileDevice {
    let n = |s: &str| counts.get(&(d.id.clone(), s.to_string())).copied().unwrap_or(0);
    MobileDevice {
        pending_count: n("pending"),
        unbound_count: n("unbound"),
        unmatched_count: n("unmatched"),
        ambiguous_count: n("ambiguous"),
        revoked: d.revoked_at.is_some(),
        id: d.id,
        name: d.name,
        company: d.company,
        paired_at: d.paired_at,
        last_sync_at: d.last_sync_at,
        last_addr: d.last_addr,
        app_version: d.app_version,
        rules_version: d.rules_version,
        revoked_at: d.revoked_at,
    }
}

fn count_map(conn: &rusqlite::Connection) -> Result<HashMap<(String, String), i64>> {
    Ok(store::txn_status_counts(conn)?.into_iter().map(|(d, s, n)| ((d, s), n)).collect())
}

#[tauri::command]
pub async fn mobile_devices(state: State<'_, AppState>) -> Result<Vec<MobileDevice>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    let counts = count_map(conn)?;
    Ok(store::list_devices(conn)?.into_iter().map(|d| to_view(d, &counts)).collect())
}

#[tauri::command]
pub async fn mobile_pair_start(
    app: AppHandle,
    state: State<'_, AppState>,
    company: String,
    label: Option<String>,
) -> Result<MobilePairStart> {
    if company.trim().is_empty() {
        return Err(Error::InvalidInput("choose the company this phone belongs to".into()));
    }
    let label = label.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    let dir = data_dir(&app)?;
    // Creates the identity on first use and starts the listener (locks `db` itself).
    let info = sync::ensure_identity(&state.sync, &dir, &state.db)?;
    let addresses = pairing::local_lan_addrs();
    let now = Utc::now().timestamp_millis();
    let (token, expires_at) = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(locked)?;
        store::create_pairing_token(conn, &company, label.as_deref(), pairing::PAIRING_TTL_SECS, now)?
    };
    let qr_payload = pairing::qr_payload(&info.desktop_name, &addresses, info.port, &info.cert_sha256, &token)?;
    let qr_svg = pairing::qr_svg(&qr_payload)?;
    Ok(MobilePairStart {
        pairing_id: store::token_hash(&token),
        qr_payload,
        qr_svg,
        expires_at,
        port: info.port,
        cert_fingerprint: info.cert_sha256,
        addresses,
    })
}

#[tauri::command]
pub async fn mobile_pair_status(state: State<'_, AppState>, pairing_id: String) -> Result<MobilePairStatus> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    let Some((expires_at, used_at, device_id)) = store::pairing_token_state(conn, &pairing_id)? else {
        return Ok(MobilePairStatus::Expired);
    };
    if used_at.is_some() {
        let device = match device_id {
            Some(id) => store::device_by_id(conn, &id)?,
            None => None,
        };
        return Ok(match device {
            Some(d) => {
                let counts = count_map(conn)?;
                MobilePairStatus::Paired { device: Box::new(to_view(d, &counts)) }
            }
            None => MobilePairStatus::Expired,
        });
    }
    Ok(if Utc::now().timestamp_millis() >= expires_at {
        MobilePairStatus::Expired
    } else {
        MobilePairStatus::Pending
    })
}

#[tauri::command]
pub async fn mobile_revoke_device(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    comment: String,
) -> Result<()> {
    let comment = comment.trim();
    if comment.is_empty() {
        return Err(Error::InvalidInput("a reason is required to revoke a device".into()));
    }
    let dir = data_dir(&app)?;
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    if store::device_by_id(conn, &id)?.is_none() {
        return Err(Error::InvalidInput("unknown device".into()));
    }
    store::revoke_device_with_comment(conn, &id, comment, Utc::now().timestamp_millis())?;
    state.sync.refresh_devices(&dir, conn)
}

#[tauri::command]
pub async fn mobile_sync_status(app: AppHandle, state: State<'_, AppState>) -> Result<MobileSyncStatus> {
    let dir = data_dir(&app)?;
    let unlocked = state.db.lock().unwrap().is_some();
    let id = identity::load(&dir).ok().flatten();
    let port = state.sync.port().or_else(|| id.as_ref().map(|i| i.port));
    Ok(MobileSyncStatus {
        set_up: id.is_some(),
        listening: state.sync.is_running(),
        port,
        addresses: pairing::local_lan_addrs(),
        cert_fingerprint: id.as_ref().map(|i| i.cert_sha256()),
        desktop_name: id.map(|i| i.desktop_name),
        unlocked,
    })
}

#[tauri::command]
pub async fn mobile_unbound_accounts(state: State<'_, AppState>) -> Result<Vec<MobileUnboundAccount>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    store::unbound_accounts(conn)?
        .into_iter()
        .map(|a| {
            let proposed_ledger_name = match &a.proposed_ledger_guid {
                Some(g) => cache::ledger_name(conn, g)?,
                None => None,
            };
            Ok(MobileUnboundAccount {
                company: a.company,
                institution: a.institution,
                kind: a.kind,
                tail: a.tail,
                proposed_ledger_guid: a.proposed_ledger_guid,
                proposed_ledger_name,
                txn_count: a.txn_count,
            })
        })
        .collect()
}

/// Bind an account (identified by company · institution · kind · tail, which is
/// what the work list rows carry — an unbound tail may have no stored row yet)
/// to a ledger. The ledger must be one of the company's bank / bank-OD /
/// add-on-card ledgers.
#[tauri::command]
pub async fn mobile_bind_account(
    state: State<'_, AppState>,
    company: String,
    institution: String,
    kind: String,
    tail: String,
    ledger_guid: String,
) -> Result<()> {
    let kind: AccountKind = serde_json::from_value(serde_json::Value::String(kind))
        .map_err(|_| Error::InvalidInput("unknown account kind".into()))?;
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    let ledger = cache::ledger_by_guid(conn, &ledger_guid)?
        .ok_or_else(|| Error::InvalidInput("that ledger is not in the cache — refresh the ledgers from Tally".into()))?;
    // Usually the phone's own company; a joint account held by somebody else
    // is a ledger only in its primary holder's company.
    let in_bridge: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM tally_ledgers l JOIN tally_companies c ON c.guid = l.company
            WHERE l.guid = ?1 AND c.in_bridge = 1)",
        [&ledger.guid],
        |r| r.get(0),
    )?;
    if !in_bridge {
        return Err(Error::InvalidInput("that ledger isn't in one of Tally Bridge's companies".into()));
    }
    if !(ledger.is_bank || ledger.link_group == Some(LinkGroupKind::AddonCard)) {
        return Err(Error::InvalidInput("choose a bank, bank-OD or add-on-card ledger".into()));
    }
    store::bind_account(
        conn, &company, &institution, &tail, kind, &ledger_guid, BindingSource::Desktop,
        Utc::now().timestamp_millis(),
    )?;
    Ok(())
}

fn entry_refs(conn: &rusqlite::Connection, ids: &[i64]) -> Result<Vec<EntryRef>> {
    let mut out = Vec::new();
    for id in ids {
        if let Some(r) = entries::entry_ref(conn, *id)? {
            out.push(r);
        }
    }
    Ok(out)
}

/// Tied matches and unmatched / foreign-currency transactions to resolve.
#[tauri::command]
pub async fn mobile_match_work_list(state: State<'_, AppState>) -> Result<Vec<MobileMatchItem>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    mobile_match::work_list(conn)?
        .into_iter()
        .map(|w| {
            Ok(MobileMatchItem {
                candidates: entry_refs(conn, &w.candidate_ids)?,
                uuid: w.uuid,
                device_name: w.device_name,
                company: w.company,
                entry_date: w.entry_date,
                amount: w.amount,
                deposit: w.deposit,
                counterparty: w.counterparty,
                reference: w.reference,
                currency: w.currency,
                account_tail: w.account_tail,
                ledger_name: w.ledger_name,
                status: w.status,
                reason: w.reason,
            })
        })
        .collect()
}

/// Every phone transaction (newest first, at most 2,000) for Bank › Phone
/// transactions.
#[tauri::command]
pub async fn mobile_txn_list(state: State<'_, AppState>) -> Result<Vec<MobileTxnRow>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    let str_of = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    store::txn_list(conn, 2000)?
        .into_iter()
        .map(|t| {
            let input: serde_json::Value = serde_json::from_str(&t.input).unwrap_or_default();
            let sms: serde_json::Value = t.sms.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            let ledger_name = match &t.match_ledger_guid {
                Some(g) => cache::ledger_name(conn, g)?,
                None => None,
            };
            let matched_entry = match t.matched_entry_id {
                Some(id) => entries::entry_ref(conn, id)?,
                None => None,
            };
            Ok(MobileTxnRow {
                given_name: str_of(&input, "givenName"),
                notes: str_of(&input, "notes"),
                sms: str_of(&sms, "body"),
                sms_sender: str_of(&sms, "sender"),
                mail: t.mail.as_deref().and_then(|j| serde_json::from_str(j).ok()),
                source: t.source,
                uuid: t.uuid,
                device_name: t.device_name,
                company: t.company,
                entry_date: t.entry_date,
                txn_at: t.txn_at,
                amount: t.amount,
                deposit: t.deposit,
                counterparty: t.counterparty,
                reference: t.reference,
                currency: t.currency,
                institution: t.institution,
                account_tail: t.account_tail,
                ledger_name,
                status: t.status,
                reason: t.reason,
                matched_entry,
                matched_on: t.matched_on,
                dismissed_comment: t.dismissed_comment,
            })
        })
        .collect()
}

/// Free entries a transaction can be linked to by hand (its ledger, +-7 days).
#[tauri::command]
pub async fn mobile_txn_candidates(state: State<'_, AppState>, uuid: String) -> Result<Vec<EntryRef>> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    entry_refs(conn, &mobile_match::free_candidate_ids(conn, &uuid)?)
}

#[tauri::command]
pub async fn mobile_link_manual(state: State<'_, AppState>, uuid: String, entry_id: i64) -> Result<()> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    mobile_match::link_manual(conn, &uuid, entry_id, Utc::now().timestamp_millis())
}

#[tauri::command]
pub async fn mobile_dismiss_txn(state: State<'_, AppState>, uuid: String, comment: String) -> Result<()> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(locked)?;
    mobile_match::dismiss(conn, &uuid, &comment, Utc::now().timestamp_millis())
}
