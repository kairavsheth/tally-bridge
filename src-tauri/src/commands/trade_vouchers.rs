//! Push Trades to Tally: the per-company overview (Stock Summary + Voucher
//! Preview tabs) and the per-company voucher creation.
//!
//! Batch-wise holdings are fetched **live** from Tally on every call and the
//! FIFO allocation is recomputed from them — nothing about batches is stored,
//! because adding a missing earlier trade re-orders the allocation. The push
//! posts one voucher per envelope and stamps `tally_voucher_id` + a
//! `trade_voucher_log` row immediately after each success (durable, resumable),
//! mirroring `commands::vouchers::push_vouchers`.

use tauri::State;

use crate::db::trades as tdb;
use crate::error::{Error, Result};
use crate::models::{
    StockBatchBalance, TradeCompanyPush, TradeGroupRow, TradePushSummary, TradeVoucherResult,
};
use crate::state::AppState;
use crate::trades::holdings::{fifo_allocate, project_holdings, FifoPlan};
use crate::vouchers::trade;

/// Snapshot the pending groups per company under a brief lock (never held
/// across a Tally await).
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

/// Build one company's push status from its pending groups and (optional) live
/// Tally holdings. `tally` is `None` when the holdings fetch failed — sells
/// then look short (blocked); buys still render.
fn company_push(
    company: String,
    groups: &[TradeGroupRow],
    tally: Option<&[StockBatchBalance]>,
) -> TradeCompanyPush {
    let holdings_unavailable = tally.is_none();
    let tally = tally.unwrap_or(&[]);
    let fifo = fifo_allocate(tally, groups);
    let holdings = project_holdings(tally, groups);

    // A group can yield two previews (its trade voucher + a capital-gains
    // voucher); ready/blocked counts are still per *group*.
    let vouchers: Vec<_> = groups.iter().flat_map(|g| trade::previews(g, &fifo, tally)).collect();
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
        let tally = match state.tally.fetch_stock_holdings(&company, today).await {
            Ok(rows) => Some(rows),
            Err(e) => {
                warnings.push(format!(
                    "could not fetch stock holdings for {company} from Tally ({e}); sell vouchers \
                     can't be verified until it's reachable"
                ));
                None
            }
        };
        companies.push(company_push(company, &groups, tally.as_deref()));
    }

    Ok(TradePushSummary { companies, warnings })
}

/// Create the ready trade-group vouchers for one company in Tally,
/// chronologically. Holdings + FIFO are re-fetched and re-rendered here (never
/// trusting a stale preview); blocked groups are skipped. Each success is
/// acknowledged immediately (`tally_voucher_id` + a log row).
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

    // 2. Live holdings -> FIFO (an unreachable Tally means sells are short and
    //    are skipped as blocked; buys still push).
    let today = chrono::Local::now().date_naive();
    let tally = state.tally.fetch_stock_holdings(&company, today).await.unwrap_or_default();
    let fifo: FifoPlan = fifo_allocate(&tally, &groups);

    // 3. Render every ready group (skip blocked ones silently — the overview
    //    already surfaces them). A sell group renders two envelopes (its trade
    //    voucher + a capital-gains voucher), pushed together and marked only
    //    once both succeed, so the group stays pending (and idempotently
    //    re-pushes via its stable REMOTEIDs) if either fails.
    let mut renderable = Vec::new();
    for g in &groups {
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
            let outcome = state.tally.push_voucher(&company, &v.xml).await;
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
