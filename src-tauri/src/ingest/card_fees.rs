//! Card fee lines: a card statement bills the markup on a foreign-currency or
//! DCC purchase, and the GST on that markup, as two lines of their own, a few
//! days after the purchase. Nothing in their narration names the purchase, and
//! the cardholder or the "Domestic / International" label can differ from the
//! purchase's, so they are found **by arithmetic** alone:
//!
//! - a **GST line** is 18 % of a **markup line** (to within a paisa), dated
//!   the same day or one day apart, with the same reference when both have one;
//! - the markup is a known rate of one earlier **purchase** on the same card
//!   (to within a paisa), dated up to [`MAX_DAYS`] before it.
//!
//! The card's own rates (learned from earlier links) are tried first, then
//! the usual ones ([`USUAL_BPS`]), then the other published ones
//! ([`OTHER_BPS`]). Only listed rates count: any rate at all would let a
//! round fee with its GST (an annual fee) fit some round purchase. The first
//! group of rates that fits picks the purchase; a tie between purchases is
//! left alone. Every line is in at most one link. Pure: the DB layer
//! (`db::card_fees`) gives it a card's withdrawals and stores the links.

use chrono::NaiveDate;

/// The furthest a fee line is billed after its purchase.
pub const MAX_DAYS: i64 = 5;
/// GST on the markup, in basis points (18 %).
pub const GST_BPS: i64 = 1_800;
/// Rates seen on cards before anything is learned: 1.75 % (DCC), 3.5 %
/// (the usual foreign-currency markup).
pub const USUAL_BPS: [u32; 2] = [175, 350];
/// Other markups Indian cards publish.
pub const OTHER_BPS: [u32; 7] = [99, 100, 150, 199, 200, 250, 300];

/// One withdrawal on the card's ledger.
#[derive(Debug, Clone)]
pub struct Line {
    pub id: i64,
    pub date: NaiveDate,
    /// Paise, positive.
    pub amount: i64,
    /// The statement's reference (Ref# / UTR), if any.
    pub reference: Option<String>,
}

/// A purchase with its markup and GST lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeeLink {
    pub purchase: i64,
    pub markup: i64,
    pub gst: i64,
    /// The markup rate that fitted, in basis points.
    pub rate_bps: u32,
}

/// `part` is `bps` of `whole`, to within a paisa either way (banks round or
/// cut off).
fn fits(part: i64, whole: i64, bps: i64) -> bool {
    (part as i128 * 10_000 - whole as i128 * bps as i128).abs() < 10_000
}

fn reference(l: &Line) -> Option<String> {
    l.reference
        .as_deref()
        .map(|r| r.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase())
        .filter(|r| !r.is_empty())
}

/// The (markup, gst) pairs: each line in exactly one candidate pair. A pair
/// whose references agree wins over one where either has none; references
/// that differ never pair.
fn gst_pairs(lines: &[Line]) -> Vec<(usize, usize)> {
    let mut cands = Vec::new();
    for (m, ml) in lines.iter().enumerate() {
        for (g, gl) in lines.iter().enumerate() {
            if m == g || gl.amount >= ml.amount || (gl.date - ml.date).num_days().abs() > 1 {
                continue;
            }
            if !fits(gl.amount, ml.amount, GST_BPS) {
                continue;
            }
            let same_ref = match (reference(ml), reference(gl)) {
                (Some(a), Some(b)) if a != b => continue,
                (Some(_), Some(_)) => true,
                _ => false,
            };
            cands.push((m, g, same_ref));
        }
    }
    let count = |i: usize, set: &[(usize, usize, bool)]| set.iter().filter(|c| c.0 == i || c.1 == i).count();
    // A line with a same-reference pair keeps only that kind.
    let preferred: Vec<_> = cands
        .iter()
        .copied()
        .filter(|&(m, g, same)| {
            same || !cands.iter().any(|&(m2, g2, s2)| s2 && (m2 == m || g2 == g || m2 == g || g2 == m))
        })
        .collect();
    preferred
        .iter()
        .filter(|&&(m, g, _)| count(m, &preferred) == 1 && count(g, &preferred) == 1)
        .map(|&(m, g, _)| (m, g))
        .collect()
}

/// The rate groups in the order they are tried.
fn rate_tiers(learned: &[u32]) -> Vec<Vec<u32>> {
    let mut seen: Vec<u32> = Vec::new();
    let mut tiers = Vec::new();
    for group in [
        learned.to_vec(),
        USUAL_BPS.to_vec(),
        OTHER_BPS.to_vec(),
    ] {
        let fresh: Vec<u32> = group.into_iter().filter(|r| *r > 0 && !seen.contains(r)).collect();
        seen.extend(&fresh);
        if !fresh.is_empty() {
            tiers.push(fresh);
        }
    }
    tiers
}

/// Finds the fee links among one card's withdrawals. `learned` = the card's
/// rates from earlier links, most trusted first.
pub fn find(lines: &[Line], learned: &[u32]) -> Vec<FeeLink> {
    let mut pairs = gst_pairs(lines);
    pairs.sort_by_key(|&(m, _)| (lines[m].date, lines[m].id));
    let fee_lines: Vec<usize> = pairs.iter().flat_map(|&(m, g)| [m, g]).collect();
    let tiers = rate_tiers(learned);
    let mut used: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    for (m, g) in pairs {
        let fee = &lines[m];
        let eligible: Vec<usize> = (0..lines.len())
            .filter(|&p| {
                let gap = (fee.date - lines[p].date).num_days();
                !fee_lines.contains(&p)
                    && !used.contains(&p)
                    && (0..=MAX_DAYS).contains(&gap)
                    && lines[p].amount > fee.amount
            })
            .collect();
        for tier in &tiers {
            let fit: Vec<(usize, u32)> = eligible
                .iter()
                .flat_map(|&p| tier.iter().filter(move |&&r| fits(fee.amount, lines[p].amount, r as i64)).map(move |&r| (p, r)))
                .collect();
            if fit.is_empty() {
                continue;
            }
            // One purchase, else the nearest one when it alone is nearest.
            let mut purchases: Vec<usize> = fit.iter().map(|f| f.0).collect();
            purchases.dedup();
            let chosen = if purchases.len() == 1 {
                Some(fit[0])
            } else {
                let gap = |p: usize| (fee.date - lines[p].date).num_days();
                let best = purchases.iter().map(|&p| gap(p)).min().unwrap_or(0);
                let nearest: Vec<&(usize, u32)> = fit.iter().filter(|f| gap(f.0) == best).collect();
                (nearest.iter().map(|f| f.0).collect::<std::collections::BTreeSet<_>>().len() == 1)
                    .then(|| *nearest[0])
            };
            if let Some((p, rate)) = chosen {
                used.push(p);
                out.push(FeeLink { purchase: lines[p].id, markup: fee.id, gst: lines[g].id, rate_bps: rate });
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }
    fn l(id: i64, date: &str, amount: i64, reference: Option<&str>) -> Line {
        Line { id, date: d(date), amount, reference: reference.map(str::to_string) }
    }

    #[test]
    fn a_markup_and_its_gst_find_their_purchase_by_arithmetic() {
        // 2.5 % of 2,480.00 = 62.00; 18 % of that = 11.16.
        let lines = vec![
            l(1, "2026-05-02", 248_000, None),
            l(2, "2026-05-02", 51_000, None),
            l(3, "2026-05-04", 6_200, Some("FX 77")),
            l(4, "2026-05-04", 1_116, Some("FX 77")),
        ];
        assert_eq!(find(&lines, &[]), vec![FeeLink { purchase: 1, markup: 3, gst: 4, rate_bps: 250 }]);
    }

    #[test]
    fn rounding_either_way_by_a_paisa_still_fits() {
        // 1.75 % of 1,234.57 = 21.604975 → 21.60 (cut off) or 21.61 (rounded up).
        for markup in [2_160, 2_161] {
            let gst = (markup * 18 + 50) / 100;
            let lines = vec![l(1, "2026-05-01", 123_457, None), l(2, "2026-05-03", markup, None), l(3, "2026-05-03", gst, None)];
            assert_eq!(find(&lines, &[]).len(), 1, "markup {markup}");
        }
    }

    #[test]
    fn a_round_fee_fitting_no_listed_rate_stays_alone() {
        // An annual fee of 500.00 + 90.00 GST is 0.5 % of a 1,00,000.00 purchase.
        let lines = vec![l(1, "2026-05-01", 10_000_000, None), l(2, "2026-05-02", 50_000, None), l(3, "2026-05-02", 9_000, None)];
        assert!(find(&lines, &[]).is_empty());
    }

    #[test]
    fn no_gst_line_means_no_link() {
        let lines = vec![l(1, "2026-05-01", 248_000, None), l(2, "2026-05-03", 6_200, None)];
        assert!(find(&lines, &[]).is_empty());
    }

    #[test]
    fn too_late_after_the_purchase_or_before_it_is_not_its_fee() {
        let late = vec![l(1, "2026-05-01", 248_000, None), l(2, "2026-05-07", 6_200, None), l(3, "2026-05-07", 1_116, None)];
        assert!(find(&late, &[]).is_empty());
        let early = vec![l(1, "2026-05-05", 248_000, None), l(2, "2026-05-03", 6_200, None), l(3, "2026-05-03", 1_116, None)];
        assert!(find(&early, &[]).is_empty());
    }

    #[test]
    fn different_references_never_pair_and_same_ones_win() {
        let differ = vec![
            l(1, "2026-05-01", 248_000, None),
            l(2, "2026-05-02", 6_200, Some("A1")),
            l(3, "2026-05-02", 1_116, Some("B2")),
        ];
        assert!(find(&differ, &[]).is_empty());
        // Two GST-sized lines; the one sharing the markup's reference is its GST.
        let two = vec![
            l(1, "2026-05-01", 248_000, None),
            l(2, "2026-05-02", 6_200, Some("A1")),
            l(3, "2026-05-02", 1_116, None),
            l(4, "2026-05-02", 1_116, Some("A1")),
        ];
        assert_eq!(find(&two, &[]), vec![FeeLink { purchase: 1, markup: 2, gst: 4, rate_bps: 250 }]);
    }

    #[test]
    fn the_cards_learned_rate_decides_between_two_purchases() {
        // 62.00 is 2.5 % of 2,480.00 and 2 % of 3,100.00.
        let lines = vec![
            l(1, "2026-05-01", 248_000, None),
            l(2, "2026-05-01", 310_000, None),
            l(3, "2026-05-03", 6_200, None),
            l(4, "2026-05-03", 1_116, None),
        ];
        // Unlearned: the same day, two fits at listed rates → a tie, left alone.
        assert!(find(&lines, &[]).is_empty());
        assert_eq!(find(&lines, &[200]), vec![FeeLink { purchase: 2, markup: 3, gst: 4, rate_bps: 200 }]);
        // A learned rate that's no listed one counts too.
        let odd = vec![l(1, "2026-05-01", 496_000, None), l(3, "2026-05-03", 6_200, None), l(4, "2026-05-03", 1_116, None)];
        assert!(find(&odd, &[]).is_empty());
        assert_eq!(find(&odd, &[125])[0].rate_bps, 125);
    }

    #[test]
    fn a_usual_rate_wins_over_an_odd_one_and_the_nearer_purchase_breaks_a_tie() {
        // 70.00 = 1.75 % of 4,000.00, also 2 % of 3,500.00 (odd rate: loses).
        let usual = vec![
            l(1, "2026-05-01", 350_000, None),
            l(2, "2026-05-01", 400_000, None),
            l(3, "2026-05-03", 7_000, None),
            l(4, "2026-05-03", 1_260, None),
        ];
        assert_eq!(find(&usual, &[]), vec![FeeLink { purchase: 2, markup: 3, gst: 4, rate_bps: 175 }]);
        // Two purchases of the same amount: the nearer one.
        let near = vec![
            l(1, "2026-04-29", 400_000, None),
            l(2, "2026-05-02", 400_000, None),
            l(3, "2026-05-03", 7_000, None),
            l(4, "2026-05-03", 1_260, None),
        ];
        assert_eq!(find(&near, &[])[0].purchase, 2);
    }

    #[test]
    fn each_purchase_takes_one_pair() {
        let lines = vec![
            l(1, "2026-05-01", 400_000, None),
            l(2, "2026-05-02", 7_000, Some("R1")),
            l(3, "2026-05-02", 1_260, Some("R1")),
            l(4, "2026-05-03", 7_000, Some("R2")),
            l(5, "2026-05-03", 1_260, Some("R2")),
        ];
        let links = find(&lines, &[]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].markup, 2);
    }
}
