//! Card refunds: a card statement credits a refund as a deposit of its own,
//! days or weeks after the purchase, and — on a foreign-currency or DCC
//! purchase — often credits back the markup and the GST on it as two more
//! lines. A refund is linked to its purchase so the Daybook books it to the
//! purchase's ledger (or cross-posting), like the fee lines of
//! `ingest::card_fees`:
//!
//! - a **refund** is a deposit on the card dated up to [`MAX_DAYS`] after a
//!   withdrawal of **at least** its amount whose payee shares a name word
//!   with it ("AMAZON" in both); the purchase of the same amount wins, else
//!   the only one that fits; a tie links nothing. A payee is always needed:
//!   a bill payment of a purchase's amount is not a refund. A deposit that
//!   reads like a bill payment (payment received, NEFT, netbanking, BBPS …)
//!   or a reward (cashback, reward points, waiver …) is never a refund, and
//!   a bank's name is never the shared word ("HDFC LIFE" vs "HDFC
//!   NETBANKING").
//! - each purchase is refunded **once**: a refund paid in two parts links
//!   only the first part; the second is left for the user.
//! - a **markup refund** is a deposit dated up to [`FEE_DAYS`] after the
//!   refund that is the purchase's markup rate of the refund (to within a
//!   paisa), when the purchase has a linked markup; a **GST refund** is 18 %
//!   of that markup refund, a day apart at most.
//!
//! Every line is in at most one link. Pure: `db::card_refunds` gives it the
//! card's lines and stores the links.

use chrono::NaiveDate;

use super::card_fees::GST_BPS;

/// The furthest a refund is credited after its purchase.
pub const MAX_DAYS: i64 = 90;
/// The furthest the markup / GST refund lines come after the refund.
pub const FEE_DAYS: i64 = 10;

/// Words a refund's narration adds that say nothing about the merchant.
const NOISE: &[&str] = &[
    "refund", "refunds", "rfnd", "reversal", "reversed", "rev", "credit", "cr", "dr", "purchase", "pos", "upi", "ecom",
    "online", "txn", "transaction", "payment", "card", "merchant", "markup", "fee", "gst", "igst", "int", "intl",
    "international", "domestic", "dcc", "www", "com", "in", "pvt", "ltd", "india",
    // Banks and card issuers: a bank's name shared by a bill payment and a
    // purchase ("HDFC LIFE") says nothing about the merchant.
    "bank", "hdfc", "hdfcbank", "icici", "sbi", "sbicard", "axis", "kotak", "bob", "bobcard", "baroda", "yes", "idfc",
    "first", "indusind", "rbl", "hsbc", "citi", "amex", "american", "express", "pnb", "canara", "union", "federal",
    "aubank",
];

/// Words that make a deposit a bill payment or a reward, never a refund.
const NOT_REFUND: &[&str] = &[
    "thank", "thanks", "netbanking", "netbank", "neft", "imps", "rtgs", "bbps", "autopay", "autodebit", "billdesk",
    "cashback", "cashbk", "reward", "rewards", "points", "bonus", "waiver", "waived",
];

/// Phrases (lowercase) that make a deposit a bill payment, never a refund.
const NOT_REFUND_PHRASES: &[&str] = &["payment received", "payment recd", "upi collect", "bill payment"];

pub fn not_a_refund(narration: &str) -> bool {
    let low = narration.to_lowercase();
    NOT_REFUND_PHRASES.iter().any(|p| low.contains(p))
        || crate::learn::clean::keywords(narration).iter().any(|w| NOT_REFUND.contains(&w.as_str()))
}

/// One line on the card's ledger.
#[derive(Debug, Clone)]
pub struct Line {
    pub id: i64,
    pub date: NaiveDate,
    /// Paise, positive.
    pub amount: i64,
    /// The payee read from the statement narration (else the narration).
    pub payee: String,
}

/// A withdrawal that a refund may be for, with its markup rate when the
/// purchase has a linked markup line (`card_fee_links`).
#[derive(Debug, Clone)]
pub struct Purchase {
    pub line: Line,
    pub markup_bps: Option<u32>,
}

/// A deposit linked to a purchase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefundLink {
    pub entry: i64,
    pub purchase: i64,
    /// `refund` | `markup` | `gst`.
    pub role: &'static str,
}

fn words(s: &str) -> Vec<String> {
    crate::learn::clean::keywords(s).into_iter().filter(|w| w.len() >= 3 && !NOISE.contains(&w.as_str())).collect()
}

fn same_payee(a: &str, b: &str) -> bool {
    let wa = words(a);
    !wa.is_empty() && words(b).iter().any(|w| wa.contains(w))
}

fn fits(part: i64, whole: i64, bps: i64) -> bool {
    (part as i128 * 10_000 - whole as i128 * bps as i128).abs() < 10_000
}

/// Links refunds (and their markup / GST refund lines) among `deposits` to
/// `purchases`. Both lists may be in any order; ids must be distinct.
pub fn find(deposits: &[Line], purchases: &[Purchase]) -> Vec<RefundLink> {
    let mut deps: Vec<&Line> = deposits.iter().collect();
    deps.sort_by_key(|d| (d.date, d.id));
    let mut out: Vec<RefundLink> = Vec::new();
    let mut used_purchase: Vec<i64> = Vec::new();
    let taken = |out: &Vec<RefundLink>, id: i64| out.iter().any(|l| l.entry == id);
    // Refunds first.
    for d in &deps {
        if not_a_refund(&d.payee) {
            continue;
        }
        let fit: Vec<&Purchase> = purchases
            .iter()
            .filter(|p| {
                let gap = (d.date - p.line.date).num_days();
                (0..=MAX_DAYS).contains(&gap)
                    && p.line.amount >= d.amount
                    && !used_purchase.contains(&p.line.id)
                    && same_payee(&d.payee, &p.line.payee)
            })
            .collect();
        let exact: Vec<&&Purchase> = fit.iter().filter(|p| p.line.amount == d.amount).collect();
        let chosen = match (exact.len(), fit.len()) {
            (1, _) => Some(exact[0].line.id),
            (0, 1) => Some(fit[0].line.id),
            _ => None,
        };
        if let Some(p) = chosen {
            used_purchase.push(p);
            out.push(RefundLink { entry: d.id, purchase: p, role: "refund" });
        }
    }
    // Then the markup and GST refunds of each refunded foreign purchase.
    let refunds: Vec<RefundLink> = out.clone();
    for r in &refunds {
        let Some(p) = purchases.iter().find(|p| p.line.id == r.purchase) else { continue };
        let Some(bps) = p.markup_bps else { continue };
        let Some(refund) = deposits.iter().find(|d| d.id == r.entry) else { continue };
        let near = |d: &Line, from: NaiveDate, days: i64| (0..=days).contains(&(d.date - from).num_days());
        let markups: Vec<&Line> = deps
            .iter()
            .copied()
            .filter(|d| !taken(&out, d.id) && near(d, refund.date, FEE_DAYS) && fits(d.amount, refund.amount, bps as i64))
            .collect();
        let [m] = markups.as_slice() else { continue };
        out.push(RefundLink { entry: m.id, purchase: p.line.id, role: "markup" });
        let gsts: Vec<&Line> = deps
            .iter()
            .copied()
            .filter(|d| {
                !taken(&out, d.id) && (d.date - m.date).num_days().abs() <= 1 && fits(d.amount, m.amount, GST_BPS)
            })
            .collect();
        if let [g] = gsts.as_slice() {
            out.push(RefundLink { entry: g.id, purchase: p.line.id, role: "gst" });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Invented figures only.
    fn line(id: i64, date: &str, amount: i64, payee: &str) -> Line {
        Line { id, date: date.parse().unwrap(), amount, payee: payee.into() }
    }
    fn purchase(id: i64, date: &str, amount: i64, payee: &str, markup: Option<u32>) -> Purchase {
        Purchase { line: line(id, date, amount, payee), markup_bps: markup }
    }

    #[test]
    fn a_full_refund_links_to_the_same_merchants_purchase_of_that_amount() {
        let ps = [
            purchase(1, "2026-05-02", 250_000, "SHOPKART RETAIL", None),
            purchase(2, "2026-05-10", 250_000, "BOOKNOOK", None),
            purchase(3, "2026-05-12", 400_000, "SHOPKART RETAIL", None),
        ];
        let ds = [line(10, "2026-05-20", 250_000, "REFUND SHOPKART")];
        assert_eq!(find(&ds, &ps), vec![RefundLink { entry: 10, purchase: 1, role: "refund" }]);
    }

    #[test]
    fn a_partial_refund_needs_a_single_fitting_purchase_and_ties_link_nothing() {
        let one = [purchase(1, "2026-05-02", 250_000, "SHOPKART", None)];
        assert_eq!(find(&[line(10, "2026-05-20", 90_000, "SHOPKART RFND")], &one).len(), 1);
        let two = [purchase(1, "2026-05-02", 250_000, "SHOPKART", None), purchase(2, "2026-05-05", 300_000, "SHOPKART", None)];
        assert!(find(&[line(10, "2026-05-20", 90_000, "SHOPKART RFND")], &two).is_empty());
    }

    #[test]
    fn no_payee_match_too_late_or_larger_than_the_purchase_links_nothing() {
        let ps = [purchase(1, "2026-01-02", 250_000, "SHOPKART", None)];
        assert!(find(&[line(10, "2026-01-20", 250_000, "PAYMENT RECEIVED THANK YOU")], &ps).is_empty());
        assert!(find(&[line(10, "2026-05-20", 250_000, "SHOPKART")], &ps).is_empty()); // > 90 days
        assert!(find(&[line(10, "2026-01-20", 260_000, "SHOPKART")], &ps).is_empty());
        assert!(find(&[line(10, "2025-12-20", 250_000, "SHOPKART")], &ps).is_empty()); // before it
    }

    #[test]
    fn a_foreign_refund_takes_its_markup_and_gst_refund_lines_with_it() {
        let ps = [purchase(1, "2026-05-02", 120_000, "CLOUDBOX", Some(350))];
        let ds = [
            line(10, "2026-05-20", 120_000, "CLOUDBOX REFUND"),
            line(11, "2026-05-22", 4_200, "MARKUP FEE REVERSAL"),
            line(12, "2026-05-22", 756, "IGST REVERSAL"),
            line(13, "2026-05-22", 4_200, "CLOUDBOX"), // a second fit: the markup refund is ambiguous
        ];
        let got = find(&ds, &ps);
        assert_eq!(got, vec![RefundLink { entry: 10, purchase: 1, role: "refund" }]);
        let ds = &ds[..3];
        let got = find(ds, &ps);
        assert_eq!(
            got.iter().map(|l| (l.entry, l.role)).collect::<Vec<_>>(),
            vec![(10, "refund"), (11, "markup"), (12, "gst")]
        );
    }

    #[test]
    fn a_bill_payment_or_a_reward_is_never_a_refund() {
        let ps = [purchase(1, "2026-05-02", 2_000_000, "HDFC LIFE INSURANCE", None)];
        assert!(find(&[line(10, "2026-05-20", 500_000, "PAYMENT RECEIVED HDFC NETBANKING")], &ps).is_empty());
        assert!(find(&[line(10, "2026-05-20", 500_000, "HDFC BANK")], &ps).is_empty()); // bank name only
        assert!(find(&[line(10, "2026-05-20", 500_000, "NEFT HDFC0001234 INSURANCE")], &ps).len() == 0);
        let shop = [purchase(1, "2026-05-02", 500_000, "SHOPKART", None)];
        assert!(find(&[line(10, "2026-05-20", 500_000, "CASHBACK ON SHOPKART")], &shop).is_empty());
        assert!(find(&[line(10, "2026-05-20", 50_000, "SHOPKART REWARD POINTS")], &shop).is_empty());
        assert_eq!(find(&[line(10, "2026-05-20", 500_000, "SHOPKART REFUND")], &shop).len(), 1);
    }

    #[test]
    fn a_refund_in_two_parts_links_only_the_first() {
        let ps = [purchase(1, "2026-05-02", 500_000, "SHOPKART", None)];
        let ds = [line(10, "2026-05-20", 200_000, "SHOPKART RFND"), line(11, "2026-05-25", 300_000, "SHOPKART RFND")];
        assert_eq!(find(&ds, &ps), vec![RefundLink { entry: 10, purchase: 1, role: "refund" }]);
    }
}
