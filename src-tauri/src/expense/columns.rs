//! Map an expense-report's columns onto the targets the matcher needs.
//!
//! Targets: **date**, **account** (the tracker's "home account" — which of the
//! user's accounts the money moved through), **amount**, and — optionally —
//! **particulars** (payee/title, used only as a secondary match signal),
//! **category**, **tags** and **comment**. Everything left over is surfaced as
//! generic metadata so nothing in the file is silently dropped.
//!
//! Detection is by header synonym, name-based only (the values in an expense
//! export are far less self-identifying than a bank statement's). Anything we
//! can't place is left `None` for the user to map in the UI.

use crate::csv_import::amount::CrDr;
use crate::csv_import::columns::{indicator_signals, normalize};
use crate::csv_import::table;

/// Resolved (index-based) column assignments for one expense report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpenseColumns {
    pub date: Option<usize>,
    pub account: Option<usize>,
    /// Single signed/unsigned amount column...
    pub amount: Option<usize>,
    /// ...or an expense/income (debit/credit) split.
    pub debit: Option<usize>,
    pub credit: Option<usize>,
    /// A separate Dr/Cr indicator column applying to `amount` (e.g. a "Type"
    /// column reading Dr/Cr/Debit/Credit).
    pub drcr: Option<usize>,
    /// What a blank indicator cell means, when the column only ever spells out
    /// one side (derived from the data, not part of the IPC mapping).
    pub drcr_blank: Option<CrDr>,
    pub particulars: Option<usize>,
    pub category: Option<usize>,
    pub tags: Option<usize>,
    pub comment: Option<usize>,
}

impl ExpenseColumns {
    /// The index-based view for IPC (so the user can see/edit the mapping).
    pub fn to_mapping(&self) -> crate::models::ExpenseColumnMapping {
        crate::models::ExpenseColumnMapping {
            date: self.date,
            account: self.account,
            amount: self.amount,
            debit: self.debit,
            credit: self.credit,
            drcr: self.drcr,
            particulars: self.particulars,
            category: self.category,
            tags: self.tags,
            comment: self.comment,
        }
    }

    /// Build from a user-supplied (possibly partial) IPC mapping.
    pub fn from_mapping(m: &crate::models::ExpenseColumnMapping) -> Self {
        ExpenseColumns {
            date: m.date,
            account: m.account,
            amount: m.amount,
            debit: m.debit,
            credit: m.credit,
            drcr: m.drcr,
            drcr_blank: None,
            particulars: m.particulars,
            category: m.category,
            tags: m.tags,
            comment: m.comment,
        }
    }

    /// Infer what a blank Dr/Cr indicator cell means from the data: if the
    /// column only ever spells out one side, blank means the other. Call after
    /// a user override sets `drcr` (auto-detection already does this).
    pub fn infer_blank(&mut self, body: &[Vec<String>]) {
        self.drcr_blank = None;
        if let Some(t) = self.drcr {
            if let Some((has_cr, has_dr, has_blank)) = indicator_signals(body, t) {
                if has_blank {
                    self.drcr_blank = match (has_cr, has_dr) {
                        (true, false) => Some(CrDr::Dr),
                        (false, true) => Some(CrDr::Cr),
                        _ => None,
                    };
                }
            }
        }
    }

    /// Columns that carry the amount, in any of the supported shapes.
    fn amount_cols(&self) -> impl Iterator<Item = usize> {
        [self.amount, self.debit, self.credit].into_iter().flatten()
    }

    /// Every index this map has claimed for a known target.
    fn claimed(&self) -> Vec<usize> {
        let mut v: Vec<usize> = [
            self.date,
            self.account,
            self.amount,
            self.debit,
            self.credit,
            self.drcr,
            self.particulars,
            self.category,
            self.tags,
            self.comment,
        ]
        .into_iter()
        .flatten()
        .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Leftover column indices (everything not claimed), to show as metadata.
    pub fn metadata(&self, width: usize) -> Vec<usize> {
        let claimed = self.claimed();
        (0..width).filter(|i| !claimed.contains(i)).collect()
    }

    /// Date + account + some amount column are the minimum to match a row.
    pub fn is_complete(&self) -> bool {
        self.date.is_some() && self.account.is_some() && self.amount_cols().next().is_some()
    }
}

/// First unclaimed header (by index) containing any synonym, so one header is
/// never assigned to two targets.
fn find(h: &[String], used: &[Option<usize>], synonyms: &[&str]) -> Option<usize> {
    for syn in synonyms {
        if let Some(i) = (0..h.len())
            .find(|&i| !used.contains(&Some(i)) && h[i].contains(syn))
        {
            return Some(i);
        }
    }
    None
}

/// First unclaimed header equal (normalized) to any synonym.
fn find_equals(h: &[String], used: &[Option<usize>], synonyms: &[&str]) -> Option<usize> {
    for syn in synonyms {
        if let Some(i) = (0..h.len()).find(|&i| !used.contains(&Some(i)) && h[i] == *syn) {
            return Some(i);
        }
    }
    None
}

fn mostly_amounts(body: &[Vec<String>], i: usize) -> bool {
    let mut non_empty = 0usize;
    let mut amounts = 0usize;
    for r in body {
        if let Some(v) = r.get(i) {
            let v = v.trim();
            if !v.is_empty() {
                non_empty += 1;
                if table::amount_like(v) {
                    amounts += 1;
                }
            }
        }
    }
    non_empty > 0 && amounts * 10 >= non_empty * 9
}

/// Auto-detect the column roles from the header names (with a data-based
/// fallback for the amount), leaving anything ambiguous `None`.
pub fn auto_map(headers: &[String], body: &[Vec<String>]) -> ExpenseColumns {
    let h: Vec<String> = headers.iter().map(|s| normalize(s)).collect();
    let mut m = ExpenseColumns::default();
    // `used` is the running list of claimed indices, so a single header is
    // never assigned to two targets.
    let mut used: Vec<Option<usize>> = Vec::new();
    let claim = |idx: Option<usize>, used: &mut Vec<Option<usize>>| {
        if let Some(i) = idx {
            used.push(Some(i));
        }
        idx
    };

    m.date = claim(find(&h, &used, &["date"]), &mut used);
    m.account = claim(
        find(
            &h,
            &used,
            &["account", "wallet", "paid through", "paid by", "paid using", "source", "from account"],
        ),
        &mut used,
    );
    m.category = claim(find(&h, &used, &["category", "head"]), &mut used);
    m.tags = claim(find(&h, &used, &["tag", "label"]), &mut used);
    m.comment = claim(find(&h, &used, &["note", "comment", "remark", "memo"]), &mut used);
    m.particulars = claim(
        find(
            &h,
            &used,
            &["payee", "merchant", "place", "title", "description", "particular", "detail", "item", "subject", "name"],
        ),
        &mut used,
    );

    // A separate Dr/Cr indicator column ("Dr/Cr", "Type", ...) — only when it
    // genuinely holds indicator words, never a free-form "type" of something.
    let drcr_cand = find(&h, &used, &["dr cr", "cr dr"])
        .or_else(|| find_equals(&h, &used, &["type", "txn type", "transaction type"]));
    if let Some(i) = drcr_cand {
        if indicator_signals(body, i).is_some() {
            m.drcr = claim(Some(i), &mut used);
        }
    }

    // Amount: a single column first, then an expense/income split, then a
    // data-based guess on a remaining numeric column.
    m.amount = claim(find(&h, &used, &["amount", "amt"]), &mut used);
    if m.amount.is_none() {
        let debit = find(&h, &used, &["expense", "debit", "outflow", "spent", "withdrawal", "paid"]);
        let credit = find(&h, &used, &["income", "credit", "inflow", "received", "deposit"]);
        if debit.is_some() && credit.is_some() && debit != credit {
            m.debit = claim(debit, &mut used);
            m.credit = claim(credit, &mut used);
        }
    }
    if m.amount_cols().next().is_none() {
        // Last resort: the leftover column whose values look most like amounts.
        if let Some(i) = (0..headers.len())
            .filter(|i| !used.contains(&Some(*i)) && Some(*i) != m.date)
            .find(|&i| mostly_amounts(body, i))
        {
            m.amount = Some(i);
        }
    }
    m.infer_blank(body);
    m
}
