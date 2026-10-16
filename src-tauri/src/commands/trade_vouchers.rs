//! Push Trades to Tally: the per-company overview (Stock Summary + Voucher
//! Preview tabs) and the per-company voucher creation.
//!
//! Batch-wise holdings are fetched **live** from Tally on every call and the
//! FIFO allocation is recomputed from them — nothing about batches is stored,
//! because adding a missing earlier trade re-orders the allocation. The push
//! posts one voucher per envelope and stamps `tally_voucher_id` + a
//! `trade_voucher_log` row immediately after each success (durable, resumable),
//! mirroring `commands::vouchers::push_vouchers`.
//!
//! Groups store every Tally reference by GUID. Each call re-fetches the
//! company's current masters live (`TallyClient::live_masters`) and works on a
//! **name-resolved copy** of each group ([`resolve_group`]): every ledger /
//! stock item / godown name is the one Tally has *now*, which is also how the
//! live holdings name them — so renames in Tally never break FIFO matching or a
//! voucher. A reference whose GUID is gone from Tally blocks its group.

use std::collections::HashMap;

use tauri::State;

use crate::db::{cache, trades as tdb};
use crate::error::{Error, Result};
use crate::models::{
    StockBatchBalance, TradeCompanyPush, TradeGroupRow, TradePushSummary, TradeVoucherResult,
};
use crate::state::AppState;
use crate::tally::{LiveMasters, MasterSet};
use crate::trades::holdings::{fifo_allocate, project_holdings, FifoPlan};
use crate::vouchers::trade;

/// Snapshot the pending groups per company (GUID) under a brief lock (never
/// held across a Tally await).
fn pending_by_company(state: &AppState) -> Result<Vec<(String, Vec<TradeGroupRow>)>> {
    let guard = state.db.lock().unwrap();
    let conn = guard
        .as_ref()
        .ok_or_else(|| Error::Auth("database is locked; unlock before pushing".into()))?;
    let mut out = Vec::new();
    for company in tdb::companies_with_pending(conn)? {
        let groups = tdb::groups_to_push(conn, &company)?;
        out.push((company, groups));
    }
    Ok(out)
}

/// Fetch a company's current masters live and refresh the cache (and with it
/// every stored display name) from them.
async fn live_masters(state: &AppState, company: &str) -> Result<LiveMasters> {
    let live = state.tally.live_masters(company, MasterSet::ALL).await?;
    let guard = state.db.lock().unwrap();
    if let Some(conn) = guard.as_ref() {
        cache::upsert_companies(
            conn,
            &[crate::models::TallyCompany { guid: live.company.guid.clone(), name: live.company.name.clone() }],
        )?;
        cache::upsert_ledgers(conn, company, &live.ledger_list)?;
        cache::upsert_stock_items(conn, company, &live.stock_item_list)?;
        cache::upsert_godowns(conn, company, &live.godown_list)?;
    }
    Ok(live)
}

/// A copy of `g` whose every name is the referenced master's **current** Tally
/// name, looked up by GUID in the live snapshot. A reference without a GUID is
/// blanked (the renderer then blocks with "assign …"); one whose GUID is gone
/// from Tally is blanked too and reported in the returned errors.
pub fn resolve_group(g: &TradeGroupRow, live: &LiveMasters) -> (TradeGroupRow, Vec<String>) {
    let mut r = g.clone();
    let mut errors = Vec::new();

    fn resolve(
        guid: &mut Option<String>,
        name: &mut Option<String>,
        lookup: impl Fn(&str) -> Result<String>,
        errors: &mut Vec<String>,
    ) {
        match guid.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            Some(id) => match lookup(id) {
                Ok(current) => *name = Some(current),
                Err(e) => {
                    errors.push(e.to_string());
                    *guid = None;
                    *name = None;
                }
            },
            None => {
                *guid = None;
                *name = None;
            }
        }
    }
    let ledger = |id: &str| live.ledger(id).map(str::to_string);
    let stock_item = |id: &str| live.stock_item(id).map(str::to_string);
    let godown = |id: &str| live.godown(id).map(str::to_string);

    resolve(&mut r.broker_ledger_guid, &mut r.broker_ledger_name, ledger, &mut errors);
    resolve(&mut r.shares_ledger_guid, &mut r.shares_ledger_name, ledger, &mut errors);
    resolve(&mut r.etf_ledger_guid, &mut r.etf_ledger_name, ledger, &mut errors);
    resolve(&mut r.capital_ledger_guid, &mut r.capital_ledger_name, ledger, &mut errors);
    resolve(&mut r.suspense_ledger_guid, &mut r.suspense_ledger_name, ledger, &mut errors);
    resolve(&mut r.stcg_ledger_guid, &mut r.stcg_ledger_name, ledger, &mut errors);
    resolve(&mut r.ltcg_ledger_guid, &mut r.ltcg_ledger_name, ledger, &mut errors);
    resolve(&mut r.dividend_ledger_guid, &mut r.dividend_ledger_name, ledger, &mut errors);
    resolve(&mut r.godown_guid, &mut r.godown, godown, &mut errors);
    resolve(&mut r.parent_stock_item_guid, &mut r.parent_stock_item, stock_item, &mut errors);
    for c in &mut r.charges {
        resolve(&mut c.ledger_guid, &mut c.ledger_name, ledger, &mut errors);
    }
    for t in &mut r.trades {
        let mut name = Some(t.stock_item.clone());
        resolve(&mut t.stock_item_guid, &mut name, stock_item, &mut errors);
        t.stock_item = name.unwrap_or_default();
    }
    (r, errors)
}

/// Resolve every group of a company against the live snapshot: the resolved
/// copies plus, per group id, why it can't push (a reference gone from Tally).
fn resolve_groups(groups: &[TradeGroupRow], live: &LiveMasters) -> (Vec<TradeGroupRow>, HashMap<i64, String>) {
    let mut resolved = Vec::with_capacity(groups.len());
    let mut broken = HashMap::new();
    for g in groups {
        let (r, errors) = resolve_group(g, live);
        if !errors.is_empty() {
            broken.insert(g.id, errors.join("; "));
        }
        resolved.push(r);
    }
    (resolved, broken)
}

/// Build one company's push status from its (name-resolved) pending groups and
/// (optional) live Tally holdings. `tally` is `None` when the holdings fetch
/// failed — sells then look short (blocked); buys still render.
fn company_push(
    company: String,
    groups: &[TradeGroupRow],
    broken: &HashMap<i64, String>,
    tally: Option<&[StockBatchBalance]>,
) -> TradeCompanyPush {
    let holdings_unavailable = tally.is_none();
    let tally = tally.unwrap_or(&[]);
    let fifo = fifo_allocate(tally, groups);
    let holdings = project_holdings(tally, groups);

    // A group can yield two previews (its trade voucher + a capital-gains
    // voucher); ready/blocked counts are still per *group*.
    let mut vouchers: Vec<_> = groups.iter().flat_map(|g| trade::previews(g, &fifo, tally)).collect();
    for v in &mut vouchers {
        if let Some(reason) = broken.get(&v.group_id) {
            v.blocked = true;
            v.block_reason = Some(reason.clone());
        }
    }
    let blocked_ids: std::collections::HashSet<i64> =
        vouchers.iter().filter(|v| v.blocked).map(|v| v.group_id).collect();
    let ready_ids: std::collections::HashSet<i64> = vouchers
        .iter()
        .filter(|v| !v.blocked && !blocked_ids.contains(&v.group_id))
        .map(|v| v.group_id)
        .collect();
    let ready_groups = ready_ids.len() as i64;
    let blocked_groups = blocked_ids.len() as i64;
    let blockers: Vec<String> = vouchers
        .iter()
        .filter(|v| v.blocked)
        .map(|v| {
            format!(
                "{} {}: {}",
                v.investor,
                v.date,
                v.block_reason.as_deref().unwrap_or("blocked")
            )
        })
        .collect();

    TradeCompanyPush {
        company,
        holdings,
        vouchers,
        ready_groups,
        blocked_groups,
        blockers,
        holdings_unavailable,
        ready_to_push: ready_groups > 0,
    }
}

/// Overview for the Push Trades to Tally screen: per company with pending
/// (active, unpushed) groups, the projected holdings and voucher previews.
#[tauri::command]
pub async fn trade_push_overview(state: State<'_, AppState>) -> Result<TradePushSummary> {
    let pending = pending_by_company(&state)?;
    let today = chrono::Local::now().date_naive();

    let mut companies = Vec::with_capacity(pending.len());
    let mut warnings = Vec::new();
    for (company, groups) in pending {
        let label = {
            let guard = state.db.lock().unwrap();
            guard.as_ref().map(|c| cache::company_label(c, &company)).unwrap_or_else(|| company.clone())
        };
        let live = match live_masters(&state, &company).await {
            Ok(live) => live,
            Err(e) => {
                warnings.push(format!(
                    "could not read {label} from Tally ({e}); its vouchers can't be previewed until it's reachable"
                ));
                continue;
            }
        };
        let (resolved, broken) = resolve_groups(&groups, &live);
        let tally = match state.tally.fetch_stock_holdings_live(&live.company, today).await {
            Ok(rows) => Some(rows),
            Err(e) => {
                warnings.push(format!(
                    "could not fetch stock holdings for {label} from Tally ({e}); sell vouchers \
                     can't be verified until it's reachable"
                ));
                None
            }
        };
        companies.push(company_push(company, &resolved, &broken, tally.as_deref()));
    }

    Ok(TradePushSummary { companies, warnings })
}

/// Create the ready trade-group vouchers for one company (GUID) in Tally,
/// chronologically. Masters, holdings and FIFO are re-fetched and re-rendered
/// here (never trusting a stale preview); blocked groups are skipped. Each
/// success is acknowledged immediately (`tally_voucher_id` + a log row).
#[tauri::command]
pub async fn push_trade_vouchers(
    state: State<'_, AppState>,
    company: String,
) -> Result<Vec<TradeVoucherResult>> {
    // 1. Snapshot this company's pending groups.
    let groups = {
        let guard = state.db.lock().unwrap();
        let conn = guard
            .as_ref()
            .ok_or_else(|| Error::Auth("database is locked; unlock before pushing".into()))?;
        tdb::groups_to_push(conn, &company)?
    };
    if groups.is_empty() {
        return Ok(Vec::new());
    }

    // 2. Current names from Tally by GUID, then live holdings -> FIFO (an
    //    unreachable holdings report means sells are short and are skipped as
    //    blocked; buys still push).
    let live = live_masters(&state, &company).await?;
    let (groups, broken) = resolve_groups(&groups, &live);
    let today = chrono::Local::now().date_naive();
    let tally = state.tally.fetch_stock_holdings_live(&live.company, today).await.unwrap_or_default();
    let fifo: FifoPlan = fifo_allocate(&tally, &groups);

    // 3. Render every ready group (skip blocked ones silently — the overview
    //    already surfaces them). A sell group renders two envelopes (its trade
    //    voucher + a capital-gains voucher), pushed together and marked only
    //    once both succeed, so the group stays pending (and idempotently
    //    re-pushes via its stable REMOTEIDs) if either fails.
    let mut renderable = Vec::new();
    for g in groups.iter().filter(|g| !broken.contains_key(&g.id)) {
        if let Ok(vouchers) = trade::render_messages(g, &fifo, &tally) {
            renderable.push((g.id, vouchers));
        }
    }
    if renderable.is_empty() {
        return Err(Error::InvalidInput(
            "no trade group is ready to push for this company — resolve the blockers first".into(),
        ));
    }

    // 4. Post per group, acknowledging immediately (durable). The trade
    //    voucher's REMOTEID is stamped on the group once all its envelopes land.
    let mut results = Vec::with_capacity(renderable.len());
    for (group_id, vouchers) in renderable {
        // The trade voucher is always first; its REMOTEID is what stamps the group.
        let trade_remote_id = vouchers[0].remote_id.clone();
        let mut group_ok = true;
        let mut last_response = None;
        let mut error = None;
        for v in &vouchers {
            let outcome = state.tally.push_voucher(&live.company, &v.xml).await;
            let guard = state.db.lock().unwrap();
            let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
            match outcome {
                Ok(body) => {
                    let parsed = crate::tally::xml::parse_voucher_response(&body);
                    let ok = parsed.is_ok();
                    tdb::log_trade_voucher(conn, group_id, &v.xml, Some(&body), ok)?;
                    last_response = Some(body);
                    if let Err(e) = parsed {
                        group_ok = false;
                        error = Some(e.to_string());
                        break;
                    }
                }
                Err(e) => {
                    tdb::log_trade_voucher(conn, group_id, &v.xml, None, false)?;
                    group_ok = false;
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        if group_ok {
            let guard = state.db.lock().unwrap();
            let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
            tdb::mark_group_pushed(conn, group_id, &trade_remote_id)?;
        }
        results.push(TradeVoucherResult {
            group_id,
            ok: group_ok,
            tally_response: last_response,
            error,
        });
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{TallyLedger, TallyMasterRef, TradeCharge, TradeLine};
    use crate::tally::LiveCompany;

    fn group() -> TradeGroupRow {
        serde_json::from_value(serde_json::json!({
            "id": 1, "importId": 1, "broker": "nj", "investor": "X", "demat": null,
            "tradeDate": "2026-04-01", "contractNo": null, "sourceKind": "contractNote",
            "company": "c1",
            "brokerLedgerGuid": "c1-l1", "brokerLedgerName": "NJ (old name)",
            "sharesLedgerGuid": "c1-gone", "sharesLedgerName": "Shares",
            "etfLedgerGuid": null, "etfLedgerName": null,
            "capitalLedgerGuid": null, "capitalLedgerName": null,
            "parentStockItemGuid": null, "parentStockItem": null, "demergerCostBps": null,
            "splitRatioFrom": null, "splitRatioTo": null, "rightIssueRate": null,
            "suspenseLedgerGuid": null, "suspenseLedgerName": null,
            "stcgLedgerGuid": null, "stcgLedgerName": null, "ltcgLedgerGuid": null, "ltcgLedgerName": null,
            "godownGuid": "c1-g1", "godown": "Old godown",
            "netObligation": null, "narration": null, "tallyVoucherId": null,
            "deleted": false, "deletedComment": null, "fileName": "f", "importedAt": "2026-04-01T00:00:00",
            "trades": [], "charges": []
        }))
        .unwrap()
    }

    #[test]
    fn resolve_group_uses_current_names_and_flags_missing_guids() {
        let live = LiveMasters::from_lists(
            LiveCompany { guid: "c1".into(), name: "Acme".into() },
            vec![
                TallyLedger { guid: "c1-l1".into(), name: "NJ India Invest".into(), ..Default::default() },
                TallyLedger { guid: "c1-l2".into(), name: "Brokerage".into(), ..Default::default() },
            ],
            vec![TallyMasterRef { guid: "c1-s1".into(), name: "State Bank of India".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c1-g1".into(), name: "NJ Demat".into(), ..Default::default() }],
        );
        let mut g = group();
        g.trades.push(TradeLine {
            id: 1,
            isin: None,
            symbol: "SBIN".into(),
            security_name: None,
            action: "buy".into(),
            corporate_action: None,
            quantity: 1,
            rate: 1,
            amount: 1,
            exchange: None,
            order_no: None,
            trade_ref: None,
            stock_item_guid: Some("c1-s1".into()),
            stock_item: "SBI (old)".into(),
            dedupe_key: String::new(),
        });
        g.charges.push(TradeCharge {
            id: 1,
            kind: "brokerage".into(),
            name: "Brokerage".into(),
            amount: 100,
            ledger_guid: Some("c1-l2".into()),
            ledger_name: Some("old".into()),
            ..serde_json::from_value(serde_json::json!({"id":0,"kind":"","name":"","amount":0})).unwrap()
        });

        let (r, errors) = resolve_group(&g, &live);
        assert_eq!(r.broker_ledger_name.as_deref(), Some("NJ India Invest"));
        assert_eq!(r.godown.as_deref(), Some("NJ Demat"));
        assert_eq!(r.trades[0].stock_item, "State Bank of India");
        assert_eq!(r.charges[0].ledger_name.as_deref(), Some("Brokerage"));
        // The Shares ledger was deleted in Tally: blanked + reported.
        assert!(r.shares_ledger_name.is_none());
        assert_eq!(errors.len(), 1, "{errors:?}");
    }
}
