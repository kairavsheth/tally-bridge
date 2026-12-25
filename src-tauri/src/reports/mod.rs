//! **Reports** (pure): Tally's Trial Balance / Group Summary / Ledger Vouchers
//! with the entries Tally Bridge has not pushed yet added in.
//!
//! Every figure is *Tally's figure + the unpushed figure* for the same ledger
//! and dates. Pushed entries are already inside Tally's vouchers, so only
//! entries without a voucher are added (never counted twice). Read-only:
//! nothing here writes to Tally or to an entry.
//!
//! Signs: every amount here is paise, **debit-positive** (Tally's own XML is
//! debit-negative; the command layer converts at the boundary).
//!
//! Tally's side per ledger, for a period `from ..= to`:
//! - **Debit / credit** = the ledger's lines of Tally's vouchers dated in the
//!   period ([`tally_movement`]).
//! - **Opening**: a balance-sheet ledger's balance at the close of `from − 1`
//!   (the as-of ledger read the statement import uses, verified live). An
//!   income / expense head starts at zero each financial year, and an as-of
//!   read of one returns only that day's movement, so its opening is the sum
//!   of its vouchers from the year start to `from − 1`.
//! - **Self-check**: a balance-sheet ledger's as-of balance at `to` must equal
//!   opening + debit − credit; a ledger that doesn't is reported.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate};

use crate::models::{ReportGroup, ReportLedger, ReportSums, ReportVoucherLine, TallyVoucher};

/// The pseudo-ledger holding the open side of unpushed entries that have no
/// counterpart ledger yet, so the report still balances.
pub const UNCLASSIFIED: &str = "__unclassified__";
pub const UNCLASSIFIED_NAME: &str = "Not classified";

/// Tally's primary groups whose ledgers are income / expense heads (the
/// reserved names and Tally's alternative spellings).
const REVENUE_PRIMARY: &[&str] = &[
    "sales accounts",
    "purchase accounts",
    "direct incomes",
    "indirect incomes",
    "direct expenses",
    "indirect expenses",
    "income (direct)",
    "income (indirect)",
    "expenses (direct)",
    "expenses (indirect)",
];

/// One unpushed posting: one side of an unpushed entry on one ledger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Posting {
    pub entry_id: i64,
    pub date: NaiveDate,
    pub ledger_guid: String,
    pub ledger_name: String,
    pub dr: i64,
    pub cr: i64,
    /// The other side(s) of the entry, for the Particulars column.
    pub other: String,
    pub narration: String,
    pub voucher_type: String,
    pub reviewed: bool,
    pub status: String,
}

/// Where income / expense heads start for a period beginning `from`: 1 April
/// of `from`'s financial year, or the books-beginning date when that is later
/// (and not after `from`).
pub fn year_start(from: NaiveDate, books_from: Option<NaiveDate>) -> NaiveDate {
    let y = if from.month() >= 4 { from.year() } else { from.year() - 1 };
    let april = NaiveDate::from_ymd_opt(y, 4, 1).expect("valid date");
    match books_from {
        Some(b) if b > april && b <= from => b,
        _ => april,
    }
}

/// A group or ledger parent as Tally sends it, cleaned: Tally's `&#4;` field
/// markers dropped, and "Primary" read as no parent.
pub fn clean_parent(p: &str) -> String {
    let t: String = p.chars().filter(|c| !c.is_control()).collect();
    let t = t.trim();
    if t.eq_ignore_ascii_case("primary") {
        String::new()
    } else {
        t.to_string()
    }
}

/// The primary group a group sits under (itself when primary). A loop or a
/// missing parent stops the walk.
pub fn primary_of(group: &str, parents: &HashMap<String, String>) -> String {
    let mut cur = group.to_string();
    let mut seen = HashSet::new();
    while let Some(p) = parents.get(&cur) {
        if p.is_empty() || !seen.insert(cur.clone()) {
            break;
        }
        cur = p.clone();
    }
    cur
}

/// Does a ledger under `group` hold an income / expense head?
pub fn is_revenue(group: &str, parents: &HashMap<String, String>) -> bool {
    let primary = primary_of(group, parents).to_lowercase();
    REVENUE_PRIMARY.contains(&primary.as_str())
}

/// Tally's movement per ledger name: `(before, dr, cr)` where `before` is the
/// net of vouchers dated `year_start ..< from` (only an income / expense head
/// uses it) and `dr` / `cr` are the period's. Vouchers outside
/// `year_start ..= to` are ignored (Tally may send more than asked).
pub fn tally_movement(
    vouchers: &[TallyVoucher],
    year_start: NaiveDate,
    from: NaiveDate,
    to: NaiveDate,
) -> HashMap<String, (i64, i64, i64)> {
    let mut out: HashMap<String, (i64, i64, i64)> = HashMap::new();
    for v in vouchers {
        if v.date < year_start || v.date > to {
            continue;
        }
        for l in &v.lines {
            // Tally's sign: negative = debit.
            let e = out.entry(l.ledger.clone()).or_default();
            if v.date < from {
                e.0 -= l.amount;
            } else if l.amount < 0 {
                e.1 += -l.amount;
            } else {
                e.2 += l.amount;
            }
        }
    }
    out
}

/// Sum unpushed postings per ledger GUID for `from ..= to`. A posting before
/// the period goes into `before` — for an income / expense head only when it
/// is on or after `year_start`. Postings after `to` are ignored. Returns
/// (every unpushed entry, reviewed entries only).
pub fn unpushed_sums(
    postings: &[Posting],
    from: NaiveDate,
    to: NaiveDate,
    year_start: NaiveDate,
    revenue: impl Fn(&str) -> bool,
) -> (HashMap<String, ReportSums>, HashMap<String, ReportSums>) {
    let mut all: HashMap<String, ReportSums> = HashMap::new();
    let mut rev: HashMap<String, ReportSums> = HashMap::new();
    for p in postings {
        if p.date > to {
            continue;
        }
        let add = |m: &mut HashMap<String, ReportSums>| {
            let s = m.entry(p.ledger_guid.clone()).or_default();
            if p.date < from {
                if !revenue(&p.ledger_guid) || p.date >= year_start {
                    s.before += p.dr - p.cr;
                }
            } else {
                s.dr += p.dr;
                s.cr += p.cr;
                s.count += 1;
            }
        };
        add(&mut all);
        if p.reviewed {
            add(&mut rev);
        }
    }
    (all, rev)
}

/// Tally's side of one ledger, as read by the command layer.
#[derive(Debug, Clone, Default)]
pub struct TallyLedgerFigures {
    pub guid: String,
    pub name: String,
    pub parent: String,
    /// Balance at the close of `from − 1`, debit-positive.
    pub balance_before: i64,
    /// Balance at the close of `to`, debit-positive.
    pub balance_at_end: i64,
}

/// Everything [`build_ledgers`] combines.
pub struct Inputs<'a> {
    pub tally: &'a [TallyLedgerFigures],
    pub parents: &'a HashMap<String, String>,
    pub vouchers: &'a [TallyVoucher],
    pub postings: &'a [Posting],
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub year_start: NaiveDate,
}

/// The report's ledger rows (Tally's ledgers, plus any ledger only unpushed
/// entries name, plus [`UNCLASSIFIED`] when needed), and the voucher ledger
/// names Tally didn't list.
pub fn build_ledgers(i: &Inputs) -> (Vec<ReportLedger>, Vec<String>) {
    let movement = tally_movement(i.vouchers, i.year_start, i.from, i.to);
    let by_guid: HashMap<&str, &TallyLedgerFigures> = i.tally.iter().map(|l| (l.guid.as_str(), l)).collect();
    let revenue_guid = |g: &str| by_guid.get(g).is_some_and(|l| is_revenue(&l.parent, i.parents));
    let (all, rev) = unpushed_sums(i.postings, i.from, i.to, i.year_start, revenue_guid);

    let mut rows = Vec::new();
    for l in i.tally {
        let revenue = is_revenue(&l.parent, i.parents);
        let (before, dr, cr) = movement.get(&l.name).copied().unwrap_or_default();
        let opening = if revenue { before } else { l.balance_before };
        rows.push(ReportLedger {
            guid: l.guid.clone(),
            name: l.name.clone(),
            parent: l.parent.clone(),
            in_tally: true,
            revenue,
            tally_opening: opening,
            tally_dr: dr,
            tally_cr: cr,
            tally_closing_check: (!revenue).then_some(l.balance_at_end),
            unpushed: all.get(&l.guid).cloned().unwrap_or_default(),
            reviewed: rev.get(&l.guid).cloned().unwrap_or_default(),
        });
    }
    // Ledgers only unpushed entries know (gone from Tally, or Tally not read).
    let mut extra: Vec<&Posting> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for p in i.postings {
        if !by_guid.contains_key(p.ledger_guid.as_str()) && seen.insert(p.ledger_guid.as_str()) {
            extra.push(p);
        }
    }
    for p in extra {
        let sums = all.get(&p.ledger_guid).cloned().unwrap_or_default();
        let reviewed = rev.get(&p.ledger_guid).cloned().unwrap_or_default();
        if sums == ReportSums::default() && p.ledger_guid != UNCLASSIFIED {
            continue; // only dated after the period
        }
        rows.push(ReportLedger {
            guid: p.ledger_guid.clone(),
            name: if p.ledger_guid == UNCLASSIFIED { UNCLASSIFIED_NAME.into() } else { p.ledger_name.clone() },
            parent: String::new(),
            in_tally: false,
            revenue: false,
            unpushed: sums,
            reviewed,
            ..Default::default()
        });
    }
    let listed: HashSet<&str> = i.tally.iter().map(|l| l.name.as_str()).collect();
    let mut unknown: Vec<String> = movement.keys().filter(|n| !listed.contains(n.as_str())).cloned().collect();
    unknown.sort();
    (rows, unknown)
}

/// Ledgers whose Tally balance at the period's end isn't opening + debit −
/// credit (balance-sheet ledgers; names, sorted).
pub fn mismatched(rows: &[ReportLedger]) -> Vec<String> {
    let mut out: Vec<String> = rows
        .iter()
        .filter(|r| r.in_tally)
        .filter(|r| r.tally_closing_check.is_some_and(|c| c != r.tally_opening + r.tally_dr - r.tally_cr))
        .map(|r| r.name.clone())
        .collect();
    out.sort();
    out
}

/// The company's group tree for the report (Tally's groups, cleaned).
pub fn groups_from(parents: &HashMap<String, String>) -> Vec<ReportGroup> {
    let mut g: Vec<ReportGroup> =
        parents.iter().map(|(n, p)| ReportGroup { name: n.clone(), parent: p.clone() }).collect();
    g.sort_by(|a, b| a.name.cmp(&b.name));
    g
}

/// A ledger's lines from Tally's vouchers dated `from ..= to`: one line per
/// voucher (its lines on this ledger netted), the other ledgers as
/// particulars.
pub fn tally_lines(vouchers: &[TallyVoucher], ledger: &str, from: NaiveDate, to: NaiveDate) -> Vec<ReportVoucherLine> {
    let mut out = Vec::new();
    for v in vouchers {
        if v.date < from || v.date > to || !v.lines.iter().any(|l| l.ledger == ledger) {
            continue;
        }
        let net: i64 = -v.lines.iter().filter(|l| l.ledger == ledger).map(|l| l.amount).sum::<i64>();
        let mut others: Vec<&str> = Vec::new();
        for l in v.lines.iter().filter(|l| l.ledger != ledger) {
            if !others.contains(&l.ledger.as_str()) {
                others.push(&l.ledger);
            }
        }
        let particulars = match others.len() {
            0 => ledger.to_string(),
            1 | 2 => others.join(", "),
            n => format!("{}, {} + {} more", others[0], others[1], n - 2),
        };
        out.push(ReportVoucherLine {
            date: Some(v.date),
            source: "tally".into(),
            entry_id: None,
            voucher_type: v.voucher_type.clone(),
            voucher_no: v.number.clone(),
            particulars,
            narration: v.narration.clone(),
            dr: net.max(0),
            cr: (-net).max(0),
            reviewed: true,
            status: String::new(),
        });
    }
    out.sort_by_key(|l| l.date);
    out
}

/// A ledger's unpushed lines dated `from ..= to`.
pub fn unpushed_lines(postings: &[Posting], ledger_guid: &str, from: NaiveDate, to: NaiveDate) -> Vec<ReportVoucherLine> {
    let mut out: Vec<ReportVoucherLine> = postings
        .iter()
        .filter(|p| p.ledger_guid == ledger_guid && p.date >= from && p.date <= to)
        .map(|p| ReportVoucherLine {
            date: Some(p.date),
            source: "unpushed".into(),
            entry_id: Some(p.entry_id),
            voucher_type: p.voucher_type.clone(),
            voucher_no: String::new(),
            particulars: p.other.clone(),
            narration: p.narration.clone(),
            dr: p.dr,
            cr: p.cr,
            reviewed: p.reviewed,
            status: p.status.clone(),
        })
        .collect();
    out.sort_by_key(|l| (l.date, l.entry_id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TallyVoucherLine;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn v(date: NaiveDate, lines: &[(&str, i64)]) -> TallyVoucher {
        TallyVoucher {
            guid: format!("v{date}"),
            date,
            voucher_type: "Payment".into(),
            number: "1".into(),
            narration: String::new(),
            lines: lines.iter().map(|(l, a)| TallyVoucherLine { ledger: l.to_string(), amount: *a }).collect(),
        }
    }

    fn post(id: i64, date: NaiveDate, guid: &str, dr: i64, cr: i64, reviewed: bool) -> Posting {
        Posting { entry_id: id, date, ledger_guid: guid.into(), ledger_name: guid.into(), dr, cr, reviewed, ..Default::default() }
    }

    fn parents() -> HashMap<String, String> {
        [
            ("Current Assets", ""),
            ("Bank Accounts", "Current Assets"),
            ("Indirect Expenses", ""),
            ("Household", "Indirect Expenses"),
            ("Capital Account", ""),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
    }

    #[test]
    fn year_start_is_april_or_later_books() {
        assert_eq!(year_start(d(2026, 12, 1), None), d(2026, 4, 1));
        assert_eq!(year_start(d(2027, 2, 1), None), d(2026, 4, 1));
        assert_eq!(year_start(d(2026, 4, 1), None), d(2026, 4, 1));
        assert_eq!(year_start(d(2026, 12, 1), Some(d(2026, 6, 15))), d(2026, 6, 15));
        // Books beginning after the period's start don't move it.
        assert_eq!(year_start(d(2026, 5, 1), Some(d(2026, 6, 15))), d(2026, 4, 1));
    }

    #[test]
    fn revenue_follows_the_primary_group() {
        let p = parents();
        assert!(is_revenue("Household", &p));
        assert!(is_revenue("Indirect Expenses", &p));
        assert!(!is_revenue("Bank Accounts", &p));
        assert!(!is_revenue("Unknown Group", &p));
        assert_eq!(primary_of("Bank Accounts", &p), "Current Assets");
        // A loop doesn't hang.
        let mut l = HashMap::new();
        l.insert("A".to_string(), "B".to_string());
        l.insert("B".to_string(), "A".to_string());
        let _ = primary_of("A", &l);
    }

    #[test]
    fn clean_parent_drops_markers_and_primary() {
        assert_eq!(clean_parent("\u{4} Primary"), "");
        assert_eq!(clean_parent("Primary"), "");
        assert_eq!(clean_parent(" Bank Accounts "), "Bank Accounts");
    }

    #[test]
    fn movement_splits_before_and_period_and_ignores_outside() {
        let vs = vec![
            v(d(2026, 3, 31), &[("Food", -900), ("Bank", 900)]), // before the year
            v(d(2026, 5, 1), &[("Food", -100), ("Bank", 100)]),  // before the period
            v(d(2026, 12, 2), &[("Food", -250), ("Bank", 250)]),
            v(d(2026, 12, 3), &[("Bank", -40), ("Food", 40)]), // a refund
            v(d(2027, 1, 1), &[("Food", -5), ("Bank", 5)]),    // after the period
        ];
        let m = tally_movement(&vs, d(2026, 4, 1), d(2026, 12, 1), d(2026, 12, 31));
        assert_eq!(m["Food"], (100, 250, 40));
        assert_eq!(m["Bank"], (-100, 40, 250));
    }

    #[test]
    fn unpushed_before_period_counts_for_balance_sheet_only_this_year_for_revenue() {
        let ps = vec![
            post(1, d(2026, 3, 1), "food", 70, 0, true), // last year, revenue: dropped
            post(1, d(2026, 3, 1), "bank", 0, 70, true), // last year, balance sheet: kept
            post(2, d(2026, 11, 1), "food", 30, 0, false),
            post(3, d(2026, 12, 5), "food", 10, 0, true),
            post(3, d(2026, 12, 5), "bank", 0, 10, true),
            post(4, d(2027, 1, 5), "food", 99, 0, true), // after the period
        ];
        let (all, rev) = unpushed_sums(&ps, d(2026, 12, 1), d(2026, 12, 31), d(2026, 4, 1), |g| g == "food");
        assert_eq!(all["food"], ReportSums { before: 30, dr: 10, cr: 0, count: 1 });
        assert_eq!(all["bank"], ReportSums { before: -70, dr: 0, cr: 10, count: 1 });
        assert_eq!(rev["food"], ReportSums { before: 0, dr: 10, cr: 0, count: 1 });
    }

    fn tl(guid: &str, name: &str, parent: &str, before: i64, end: i64) -> TallyLedgerFigures {
        TallyLedgerFigures { guid: guid.into(), name: name.into(), parent: parent.into(), balance_before: before, balance_at_end: end }
    }

    #[test]
    fn build_combines_tally_and_unpushed_and_balances() {
        let p = parents();
        let tally = vec![
            tl("g-bank", "HDFC Bank", "Bank Accounts", 1000, 750),
            tl("g-food", "Food", "Household", 999_999, 0), // as-of of a revenue head is ignored
            tl("g-cap", "Capital", "Capital Account", -1000, -1000),
        ];
        let vs = vec![
            v(d(2026, 6, 1), &[("Food", -50), ("HDFC Bank", 50)]),
            v(d(2026, 12, 2), &[("Food", -200), ("HDFC Bank", 200)]),
        ];
        let ps = vec![
            post(9, d(2026, 12, 10), "g-food", 30, 0, true),
            post(9, d(2026, 12, 10), "g-bank", 0, 30, true),
            post(10, d(2026, 12, 11), UNCLASSIFIED, 15, 0, false),
            post(10, d(2026, 12, 11), "g-bank", 0, 15, false),
        ];
        let i = Inputs { tally: &tally, parents: &p, vouchers: &vs, postings: &ps, from: d(2026, 12, 1), to: d(2026, 12, 31), year_start: d(2026, 4, 1) };
        let (rows, unknown) = build_ledgers(&i);
        assert!(unknown.is_empty());
        let r = |g: &str| rows.iter().find(|x| x.guid == g).unwrap().clone();
        let bank = r("g-bank");
        assert_eq!((bank.tally_opening, bank.tally_dr, bank.tally_cr), (1000, 0, 200));
        assert_eq!(bank.tally_closing_check, Some(750));
        assert_eq!(bank.unpushed, ReportSums { before: 0, dr: 0, cr: 45, count: 2 });
        assert_eq!(bank.reviewed, ReportSums { before: 0, dr: 0, cr: 30, count: 1 });
        let food = r("g-food");
        assert!(food.revenue);
        assert_eq!((food.tally_opening, food.tally_dr, food.tally_cr), (50, 200, 0));
        assert_eq!(food.tally_closing_check, None);
        let un = r(UNCLASSIFIED);
        assert_eq!(un.name, UNCLASSIFIED_NAME);
        assert!(!un.in_tally);
        assert_eq!(un.unpushed.dr, 15);
        // The bank's Tally closing check fails: 1000 - 200 = 800, Tally says 750.
        assert_eq!(mismatched(&rows), vec!["HDFC Bank".to_string()]);
        // Debits equal credits, both for Tally's movement and the unpushed side
        // (here Tally's capital/bank opening balance out).
        let tdr: i64 = rows.iter().map(|x| x.tally_dr).sum();
        let tcr: i64 = rows.iter().map(|x| x.tally_cr).sum();
        assert_eq!(tdr, tcr);
        let udr: i64 = rows.iter().map(|x| x.unpushed.dr).sum();
        let ucr: i64 = rows.iter().map(|x| x.unpushed.cr).sum();
        assert_eq!(udr, ucr);
    }

    #[test]
    fn build_reports_voucher_ledgers_tally_did_not_list() {
        let p = parents();
        let tally = vec![tl("g-bank", "HDFC Bank", "Bank Accounts", 0, 0)];
        let vs = vec![v(d(2026, 12, 2), &[("Ghost", -200), ("HDFC Bank", 200)])];
        let i = Inputs { tally: &tally, parents: &p, vouchers: &vs, postings: &[], from: d(2026, 12, 1), to: d(2026, 12, 31), year_start: d(2026, 4, 1) };
        let (_, unknown) = build_ledgers(&i);
        assert_eq!(unknown, vec!["Ghost".to_string()]);
    }

    #[test]
    fn ledger_only_unpushed_entries_name_is_listed_once() {
        let p = parents();
        let ps = vec![post(1, d(2026, 12, 5), "g-gone", 10, 0, false), post(2, d(2026, 12, 6), "g-gone", 5, 0, false)];
        let i = Inputs { tally: &[], parents: &p, vouchers: &[], postings: &ps, from: d(2026, 12, 1), to: d(2026, 12, 31), year_start: d(2026, 4, 1) };
        let (rows, _) = build_ledgers(&i);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].in_tally);
        assert_eq!(rows[0].unpushed.dr, 15);
    }

    #[test]
    fn tally_lines_net_per_voucher_and_name_the_other_side() {
        let vs = vec![
            v(d(2026, 12, 2), &[("Food", -200), ("HDFC Bank", 200)]),
            v(d(2026, 12, 3), &[("HDFC Bank", -500), ("Rent", 300), ("Deposit", 100), ("Fees", 100)]),
            v(d(2026, 11, 3), &[("HDFC Bank", -1), ("Rent", 1)]),
        ];
        let l = tally_lines(&vs, "HDFC Bank", d(2026, 12, 1), d(2026, 12, 31));
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].dr, l[0].cr, l[0].particulars.as_str()), (0, 200, "Food"));
        assert_eq!((l[1].dr, l[1].cr), (500, 0));
        assert_eq!(l[1].particulars, "Rent, Deposit + 1 more");
    }

    #[test]
    fn unpushed_lines_filter_by_ledger_and_period() {
        let ps = vec![
            post(1, d(2026, 12, 5), "g-bank", 0, 10, true),
            post(1, d(2026, 12, 5), "g-food", 10, 0, true),
            post(2, d(2026, 11, 5), "g-bank", 0, 10, true),
        ];
        let l = unpushed_lines(&ps, "g-bank", d(2026, 12, 1), d(2026, 12, 31));
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].entry_id, Some(1));
        assert_eq!(l[0].source, "unpushed");
    }
}
