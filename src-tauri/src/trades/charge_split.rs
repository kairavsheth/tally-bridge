//! Splitting a trade group's aggregated charges across its scrips (trade lines).
//!
//! A contract note prints one set of charges for the whole note, but they must
//! be attributed to individual scrips: on a **buy** a deductible charge folds
//! into that scrip's cost of acquisition, and on a **sell** it reduces that
//! scrip's capital gain. Each charge carries its own split method
//! (`evenly` | `proportional` by trade value | `custom` per-scrip amounts).
//!
//! Pure and total-preserving: every split sums back to the charge's own signed
//! paise (largest-remainder rounding), so nothing is lost or invented.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::models::TradeGroupRow;

/// Per-charge allocation of a group's charges across its buy/sell scrips.
pub struct ChargeSplit {
    /// `per_charge[charge_idx][line_id] = signed paise` (the charge's share of
    /// that line). Only buy/sell lines take a share.
    per_charge: Vec<HashMap<i64, i64>>,
}

impl ChargeSplit {
    /// Split every charge of the group across its buy/sell lines by that
    /// charge's method. Errors (blocking the group) on a malformed custom split.
    pub fn compute(group: &TradeGroupRow) -> Result<ChargeSplit> {
        let lines: Vec<&crate::models::TradeLine> = group
            .trades
            .iter()
            .filter(|t| t.action == "buy" || t.action == "sell")
            .collect();

        let mut per_charge = Vec::with_capacity(group.charges.len());
        for c in &group.charges {
            let mut map: HashMap<i64, i64> = HashMap::new();
            if lines.is_empty() {
                per_charge.push(map);
                continue;
            }
            match c.split_method.as_str() {
                "custom" => {
                    let parsed = parse_custom(c.split_custom.as_deref()).ok_or_else(|| {
                        Error::InvalidInput(format!(
                            "enter the custom split for the {} charge before pushing",
                            c.name
                        ))
                    })?;
                    let mut sum = 0i64;
                    for l in &lines {
                        let v = parsed.get(&l.id).copied().unwrap_or(0);
                        sum += v;
                        map.insert(l.id, v);
                    }
                    if sum != c.amount {
                        return Err(Error::InvalidInput(format!(
                            "the custom split for the {} charge sums to {} but the charge is {}",
                            c.name,
                            rupees(sum),
                            rupees(c.amount),
                        )));
                    }
                }
                method => {
                    // "evenly" weights every scrip 1; "proportional" (the
                    // default) weights by trade value. A zero-weight total (all
                    // lines valueless) falls back to an even split.
                    let weights: Vec<i64> = if method == "evenly" {
                        vec![1; lines.len()]
                    } else {
                        let w: Vec<i64> = lines.iter().map(|l| l.amount.abs()).collect();
                        if w.iter().sum::<i64>() == 0 {
                            vec![1; lines.len()]
                        } else {
                            w
                        }
                    };
                    let alloc = split_amount(c.amount, &weights);
                    for (l, a) in lines.iter().zip(alloc) {
                        map.insert(l.id, a);
                    }
                }
            }
            per_charge.push(map);
        }
        Ok(ChargeSplit { per_charge })
    }

    /// The share of charge `charge_idx` that fell on line `line_id`.
    pub fn amount(&self, charge_idx: usize, line_id: i64) -> i64 {
        self.per_charge.get(charge_idx).and_then(|m| m.get(&line_id)).copied().unwrap_or(0)
    }

    /// Total **deductible** charge allocated to one line (buy: added to cost;
    /// sell: reduces the gain).
    pub fn line_deductible_total(&self, group: &TradeGroupRow, line_id: i64) -> i64 {
        group
            .charges
            .iter()
            .enumerate()
            .filter(|(_, c)| c.deductible)
            .map(|(i, _)| self.amount(i, line_id))
            .sum()
    }

    /// The deductible charges allocated to one line, as `(ledger name, paise)`
    /// pairs (nonzero only) — for a buy's `ADDITIONALDETAILS` cost breakdown.
    pub fn line_deductible_details(
        &self,
        group: &TradeGroupRow,
        line_id: i64,
    ) -> Vec<(String, i64)> {
        group
            .charges
            .iter()
            .enumerate()
            .filter(|(_, c)| c.deductible)
            .filter_map(|(i, c)| {
                let a = self.amount(i, line_id);
                if a == 0 {
                    return None;
                }
                Some((c.ledger_name.clone().unwrap_or_default(), a))
            })
            .collect()
    }

    /// The portion of a charge that fell on the group's **sell** lines (the part
    /// still expensed on a sell, vs the buy part folded into cost).
    pub fn charge_sell_share(&self, group: &TradeGroupRow, charge_idx: usize) -> i64 {
        group
            .trades
            .iter()
            .filter(|t| t.action == "sell")
            .map(|t| self.amount(charge_idx, t.id))
            .sum()
    }
}

/// Parse the custom-split JSON (`{"<lineId>": paise, …}`).
fn parse_custom(raw: Option<&str>) -> Option<HashMap<i64, i64>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let map: HashMap<String, i64> = serde_json::from_str(raw).ok()?;
    Some(map.into_iter().filter_map(|(k, v)| k.parse::<i64>().ok().map(|id| (id, v))).collect())
}

/// Sign-aware largest-remainder split of `total` across `weights`, summing to
/// `total` exactly. Public for apportioning a sell line's deductible charges
/// across its FIFO batch draws (by quantity).
pub fn apportion(total: i64, weights: &[i64]) -> Vec<i64> {
    split_amount(total, weights)
}

/// Sign-aware largest-remainder split of `total` across `weights`, summing to
/// `total` exactly.
fn split_amount(total: i64, weights: &[i64]) -> Vec<i64> {
    if weights.is_empty() {
        return Vec::new();
    }
    let sign = if total < 0 { -1 } else { 1 };
    let base = largest_remainder(total.abs(), weights);
    base.into_iter().map(|b| b * sign).collect()
}

/// Whole-unit largest-remainder split of a non-negative `total` across
/// `weights`, summing to `total` exactly.
fn largest_remainder(total: i64, weights: &[i64]) -> Vec<i64> {
    let sum: i64 = weights.iter().sum();
    if sum <= 0 || total <= 0 {
        // Degenerate: put it all on the first line so nothing is lost.
        let mut out = vec![0; weights.len()];
        if let Some(first) = out.first_mut() {
            *first = total.max(0);
        }
        return out;
    }
    let mut base: Vec<i64> = weights.iter().map(|w| total * w / sum).collect();
    let mut assigned: i64 = base.iter().sum();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse((total * weights[i]) % sum));
    let mut oi = 0;
    while assigned < total && !order.is_empty() {
        base[order[oi % order.len()]] += 1;
        assigned += 1;
        oi += 1;
    }
    base
}

/// Paise → Tally decimal string ("-39673.00"), for error messages.
fn rupees(paise: i64) -> String {
    let sign = if paise < 0 { "-" } else { "" };
    let a = paise.abs();
    format!("{sign}{}.{:02}", a / 100, a % 100)
}
