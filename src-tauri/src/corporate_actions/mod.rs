//! Corporate actions (bonus / split / rights / buyback / demerger / merger)
//! fetched from the BharatStock market-data API for every security held.
//!
//! **Correlation is by ISIN only.** The ISIN comes from a custom field on the
//! Tally stock item (`tdl/TallyBridgeISIN.txt`, UDF `TBISIN`), is checked for
//! shape and check digit (`isin`), and is resolved once against the API
//! (`/v1/stocks/{isin}` must echo the same ISIN); the API company name is then
//! compared with the Tally stock item name (`names`) and a weak match waits
//! for the user's confirmation before any action is fetched. Corporate actions
//! are fetched by the resolved symbol + exchange, so a ticker shared across
//! exchanges can't cross over.
//!
//! An action is shared by every company and godown that held the security at
//! the close of the day before its ex-date (`eligibility`); its variable
//! inputs (ratio, cost %, new stock item, subscription/buyback price, ledgers)
//! are suggested from the API record and the subject text (`subject`) and
//! confirmed by the user. A finished action becomes ordinary trade groups
//! (`source_kind = corporateAction`), so the existing push, FIFO and Stock
//! Summary handle it.
//!
//! Pure except `api` (HTTP); DB/Tally context is wired in
//! `commands::corporate_actions`, persistence in `db::corporate_actions`.

pub mod api;
pub mod eligibility;
pub mod isin;
pub mod keys;
pub mod listings;
pub mod names;
pub mod nse;
pub mod subject;

use serde::{Deserialize, Serialize};

/// The normalized kind of an action (what the app does with it).
pub const KINDS: &[&str] = &["bonus", "split", "rights", "buyback", "demerger", "merger", "other"];

/// Kinds whose holders must say whether they took part (subscribed /
/// tendered) — the others apply to every holding automatically.
pub fn is_optional_kind(kind: &str) -> bool {
    matches!(kind, "rights" | "buyback")
}

/// Kinds that consume and re-create the holding's existing Tally lots — they
/// act on the lots as they stand when pushed, so a holding that moved after
/// the ex-date (or earlier trades still unpushed) matters.
pub fn is_reallocation_kind(kind: &str) -> bool {
    matches!(kind, "split" | "demerger" | "merger")
}

/// Action-level inputs, shared by every company/godown holding the security.
///
/// Ratios read "`ratio_new` for every `ratio_old` held": bonus/rights/demerger
/// = new (bonus, rights-entitled, demerged-company) shares per shares held;
/// split/merger = the holding's quantity becomes `old × new / old`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaActionInputs {
    pub ratio_new: Option<i64>,
    pub ratio_old: Option<i64>,
    /// Demerger: share of the parent's cost moving to the demerged company,
    /// in basis points (13.51 % = 1351).
    pub cost_bps: Option<i64>,
    /// Demerger / merger: the Tally stock item the new shares book to (the
    /// demerged company / the merged-into company). One action spans
    /// companies, so this is a **name** default, matched against each
    /// company's stock items when the vouchers are created (they then store the
    /// item's GUID); a holding may pin its own item by GUID instead.
    pub new_stock_item: Option<String>,
    /// Rights: the subscription price paid; buyback: the buyback price. 1e-4
    /// rupees, like every trade rate. A holding may override it.
    pub rate: Option<i64>,
}

/// Per-holding inputs (one company + stock item + godown).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaHoldingInputs {
    /// Bonus / demerger: overrides the quantity computed from the ratio.
    /// Rights: shares subscribed. Buyback: shares accepted.
    pub qty: Option<i64>,
    /// Overrides the action-level rate (rights / buyback).
    pub rate: Option<i64>,
    /// Bonus: the capital ledger carrying the ±1-paise balancing pair.
    /// Rights: the ledger credited for the subscription (paid from).
    /// Buyback: the ledger debited for the proceeds (received into).
    pub ledger_guid: Option<String>,
    pub ledger_name: Option<String>,
    /// Demerger / merger: overrides the action's new stock item for this
    /// company — by GUID (stock items are per company); the name is a label.
    pub new_stock_item_guid: Option<String>,
    pub new_stock_item: Option<String>,
}

fn non_blank(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// The quantity a ratio gives a holding: `floor(held × new / old)` (fractional
/// entitlements are not allotted; the company pays cash for them, which is
/// not booked here). `None` until the ratio is entered.
pub fn ratio_qty(held: i64, a: &CaActionInputs) -> Option<i64> {
    let (new, old) = (a.ratio_new.filter(|&n| n > 0)?, a.ratio_old.filter(|&o| o > 0)?);
    Some(held * new / old)
}

/// What a holding still needs before its voucher group can be created, in the
/// user's words (empty = ready). `participated` = the rights/buyback answer.
pub fn missing_inputs(
    kind: &str,
    a: &CaActionInputs,
    h: &CaHoldingInputs,
    eligible: i64,
    participated: Option<bool>,
) -> Vec<String> {
    let mut out = Vec::new();
    let ratio = a.ratio_new.filter(|&n| n > 0).is_some() && a.ratio_old.filter(|&o| o > 0).is_some();
    let ledger = non_blank(h.ledger_name.as_deref()).is_some();
    let new_item = non_blank(h.new_stock_item.as_deref()).or(non_blank(a.new_stock_item.as_deref())).is_some();
    let rate = h.rate.or(a.rate).filter(|&r| r > 0).is_some();
    match kind {
        "bonus" => {
            if !ratio && h.qty.is_none() {
                out.push("the bonus ratio".into());
            }
            if !ledger {
                out.push("the capital ledger".into());
            }
        }
        "split" => {
            if !ratio {
                out.push("the split ratio".into());
            }
        }
        "demerger" => {
            if !ratio && h.qty.is_none() {
                out.push("the demerger ratio".into());
            }
            if a.cost_bps.is_none() {
                out.push("the cost % moving to the demerged company".into());
            }
            if !new_item {
                out.push("the demerged company's stock item".into());
            }
        }
        "merger" => {
            if !ratio {
                out.push("the merger ratio".into());
            }
            if !new_item {
                out.push("the merged-into company's stock item".into());
            }
        }
        "rights" | "buyback" => match participated {
            None => out.push(if kind == "rights" {
                "whether the rights were subscribed".into()
            } else {
                "whether shares were tendered".into()
            }),
            Some(false) => {}
            Some(true) => {
                if h.qty.filter(|&q| q > 0).is_none() {
                    out.push(if kind == "rights" { "the shares subscribed".into() } else { "the shares accepted".into() });
                }
                if kind == "buyback" && h.qty.is_some_and(|q| q > eligible) {
                    out.push(format!("an accepted quantity within the {eligible} held"));
                }
                if !rate {
                    out.push(if kind == "rights" { "the subscription price".into() } else { "the buyback price".into() });
                }
                if !ledger {
                    out.push(if kind == "rights" {
                        "the ledger the subscription was paid from".into()
                    } else {
                        "the ledger the proceeds were received in".into()
                    });
                }
            }
        },
        _ => out.push("what kind of action this is (or ignore it)".into()),
    }
    out
}

/// The quantity a holding's voucher carries: bonus/demerger = the override,
/// else the ratio's; rights/buyback = the entered quantity; split/merger = the
/// new total (informational — their renderers recompute it from the lots).
pub fn holding_qty(kind: &str, a: &CaActionInputs, h: &CaHoldingInputs, eligible: i64) -> Option<i64> {
    match kind {
        "bonus" | "demerger" => h.qty.or_else(|| ratio_qty(eligible, a)),
        "rights" | "buyback" => h.qty,
        "split" | "merger" => {
            let (new, old) = (a.ratio_new.filter(|&n| n > 0)?, a.ratio_old.filter(|&o| o > 0)?);
            Some((eligible * new + old / 2) / old)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(new: i64, old: i64) -> CaActionInputs {
        CaActionInputs { ratio_new: Some(new), ratio_old: Some(old), ..Default::default() }
    }

    #[test]
    fn ratio_quantities_floor_entitlements_and_round_totals() {
        // Bonus 1:2 on 75 shares → 37 (the half share is paid in cash).
        assert_eq!(holding_qty("bonus", &ratio(1, 2), &CaHoldingInputs::default(), 75), Some(37));
        // An override wins.
        let h = CaHoldingInputs { qty: Some(40), ..Default::default() };
        assert_eq!(holding_qty("bonus", &ratio(1, 2), &h, 75), Some(40));
        // Split 1 → 5 on 50 → 250; merger 10:3 on 50 → 15 (rounded total).
        assert_eq!(holding_qty("split", &ratio(5, 1), &CaHoldingInputs::default(), 50), Some(250));
        assert_eq!(holding_qty("merger", &ratio(3, 10), &CaHoldingInputs::default(), 50), Some(15));
    }

    #[test]
    fn missing_inputs_follow_the_kind() {
        let none = CaHoldingInputs::default();
        assert_eq!(missing_inputs("split", &ratio(5, 1), &none, 10, None), Vec::<String>::new());
        assert_eq!(missing_inputs("bonus", &ratio(1, 1), &none, 10, None), vec!["the capital ledger"]);
        // Rights: unanswered → ask; declined → nothing more; subscribed → qty/price/ledger.
        assert_eq!(missing_inputs("rights", &CaActionInputs::default(), &none, 10, None).len(), 1);
        assert!(missing_inputs("rights", &CaActionInputs::default(), &none, 10, Some(false)).is_empty());
        assert_eq!(missing_inputs("rights", &CaActionInputs::default(), &none, 10, Some(true)).len(), 3);
        // A buyback can't accept more than was held.
        let h = CaHoldingInputs {
            qty: Some(20),
            rate: Some(1_000_000),
            ledger_name: Some("Bank".into()),
            ..Default::default()
        };
        assert_eq!(missing_inputs("buyback", &CaActionInputs::default(), &h, 10, Some(true)).len(), 1);
        assert!(!missing_inputs("other", &CaActionInputs::default(), &none, 10, None).is_empty());
    }
}
