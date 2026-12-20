//! Statement balance extraction.
//!
//! Bank statements end with a summary block of the form
//!
//! ```text
//! Opening Balance      Debits        Credits      Closing Bal
//!        37.84       751,500.00    751,714.00         251.84
//! ```
//!
//! i.e. a label row immediately followed by a row of aligned values. The
//! same shape appears delimited (`Opening Bal~|~...`) on credit-card
//! statements. We detect such a pair, align labels with values by position,
//! and pull out the figures we recognize. Money is integer paise; counts
//! are plain integers.

use super::amount;
use super::delimiter;
use super::table;
use crate::models::StatementBalances;

/// Scan the whole document for a balance-summary block. `delim` is the
/// detected delimiter when the file is delimited; fixed-width files pass
/// `None` and rows are split on runs of two or more spaces.
pub fn extract(lines: &[&str], delim: Option<&str>) -> StatementBalances {
    let mut b = StatementBalances::default();
    for i in 0..lines.len() {
        let labels = segments(lines[i], delim);
        if !labels.iter().any(|s| is_anchor(s)) {
            continue;
        }
        // Skip blocks like "Reward Points Summary" / "Rewards Program Points
        // Summary" — they reuse "Opening/Closing Balance" labels for a points
        // tally, not the account balance, and would otherwise look identical
        // to the real summary block.
        if (0..i).rev().find(|&k| !lines[k].trim().is_empty()).is_some_and(|k| {
            let h = norm(lines[k]);
            h.contains("reward") || h.contains("points summary")
        }) {
            continue;
        }
        // The values are on the next non-blank line.
        let Some(j) = (i + 1..lines.len()).find(|&j| !lines[j].trim().is_empty()) else {
            continue;
        };
        let values = segments(lines[j], delim);
        if !is_value_row(&values) {
            continue; // not a "<labels> / <numbers>" pair (e.g. the txn header)
        }
        let (labels, values) = if labels.len() == values.len() {
            (labels, values)
        } else {
            // A blank value cell ("Debits" with nothing under it on an
            // all-credit statement) would shift every later value one label
            // left; pair them by position instead.
            align(lines[i], lines[j], delim)
        };
        assign(&mut b, &labels, &values);
    }
    b
}

fn segments(line: &str, delim: Option<&str>) -> Vec<String> {
    match delim {
        Some(d) => delimiter::split_line(line, d)
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => split_on_wide_gaps(line),
    }
    // Card statements print the summary as a sum ("Opening Bal  -  Payment /
    // Credit  +  Purchases  =  Total Dues"); the operators are not labels.
    .into_iter()
    .filter(|s| !is_operator(s))
    .collect()
}

fn is_operator(s: &str) -> bool {
    matches!(s, "-" | "+" | "=" | "−" | "–")
}

/// Pair a label row with its value row by position rather than by order,
/// for rows where some label has no value. Delimited rows pair cell by cell;
/// fixed-width rows pair each value with the label whose span it overlaps
/// most (else the nearest one). Labels left without a value are dropped.
fn align(label_line: &str, value_line: &str, delim: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut out = (Vec::new(), Vec::new());
    match delim {
        Some(d) => {
            let ls = delimiter::split_line(label_line, d);
            let vs = delimiter::split_line(value_line, d);
            for (l, v) in ls.iter().zip(vs.iter()) {
                let (l, v) = (l.trim(), v.trim());
                if l.is_empty() || v.is_empty() || is_operator(l) {
                    continue;
                }
                out.0.push(l.to_string());
                out.1.push(v.to_string());
            }
        }
        None => {
            let ls: Vec<_> = spans(label_line).into_iter().filter(|(_, _, t)| !is_operator(t)).collect();
            let vs: Vec<_> = spans(value_line).into_iter().filter(|(_, _, t)| !is_operator(t)).collect();
            let mut taken = vec![false; ls.len()];
            for (vs_, ve, v) in vs {
                let best = (0..ls.len()).filter(|&k| !taken[k]).max_by_key(|&k| {
                    let (ls_, le, _) = &ls[k];
                    let overlap = ve.min(*le) as i64 - vs_.max(*ls_) as i64;
                    let gap = if overlap > 0 { 0 } else { -overlap };
                    (overlap.max(0), -gap)
                });
                if let Some(k) = best {
                    taken[k] = true;
                    out.0.push(ls[k].2.clone());
                    out.1.push(v);
                }
            }
        }
    }
    out
}

/// Like [`split_on_wide_gaps`], with each segment's character span.
fn spans(line: &str) -> Vec<(usize, usize, String)> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut start = 0usize;
    let mut gap = 0usize;
    for (i, ch) in line.chars().map(|c| if c == '\t' { ' ' } else { c }).enumerate() {
        if ch == ' ' {
            gap += 1;
            continue;
        }
        if gap >= 2 && !cur.is_empty() {
            segs.push((start, i - gap, std::mem::take(&mut cur)));
        } else if gap >= 1 && !cur.is_empty() {
            cur.push(' ');
        }
        if cur.is_empty() {
            start = i;
        }
        gap = 0;
        cur.push(ch);
    }
    if !cur.is_empty() {
        let end = start + cur.chars().count();
        segs.push((start, end, cur));
    }
    segs
}

/// Split on runs of two or more spaces (a single space stays inside a
/// field, so multi-word labels like "Opening Balance" survive). Tabs count
/// as gaps.
fn split_on_wide_gaps(line: &str) -> Vec<String> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    let mut gap = 0usize;
    for ch in line.chars() {
        if ch == ' ' || ch == '\t' {
            gap += 1;
        } else {
            if gap >= 2 && !cur.is_empty() {
                segs.push(std::mem::take(&mut cur));
            } else if gap >= 1 && !cur.is_empty() {
                cur.push(' ');
            }
            gap = 0;
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        segs.push(cur);
    }
    segs
}

fn norm(s: &str) -> String {
    s.to_lowercase()
}

/// Only bother with rows naming an opening/closing balance or a count;
/// "debits"/"credits" alone also appear in the transaction header.
fn is_anchor(label: &str) -> bool {
    let n = norm(label);
    n.contains("opening") || n.contains("closing") || n.contains("count")
}

/// A value row has at least one amount, no dates (which would mark it a
/// transaction row), and is numeric-dominant.
fn is_value_row(values: &[String]) -> bool {
    if values.is_empty() {
        return false;
    }
    let amounts = values.iter().filter(|v| table::amount_like(v)).count();
    let dates = values.iter().filter(|v| table::date_like(v)).count();
    amounts >= 1 && dates == 0 && amounts * 2 >= values.len()
}

fn assign(b: &mut StatementBalances, labels: &[String], values: &[String]) {
    let debits_before = b.total_debits;
    // A card summary's "Finance Charges" term: those charges are rows of the
    // transaction table (debits) but sit outside "Purchases / Debits".
    let mut finance: Option<i64> = None;
    for (label, value) in labels.iter().zip(values.iter()) {
        let n = norm(label);
        if n.contains("finance charge") {
            set_if_empty(&mut finance, amount::parse(value).map(|(p, _)| p.abs()));
        } else if n.contains("count") {
            let target = if n.contains("dr") || n.contains("debit") {
                &mut b.debit_count
            } else if n.contains("cr") || n.contains("credit") {
                &mut b.credit_count
            } else {
                continue;
            };
            set_if_empty(target, parse_int(value));
        } else {
            let target = if n.contains("opening") {
                &mut b.opening
            } else if n.contains("closing") || n.contains("total due") {
                &mut b.closing
            } else if n.contains("debit") {
                &mut b.total_debits
            } else if n.contains("credit") {
                &mut b.total_credits
            } else {
                continue;
            };
            set_if_empty(target, amount::parse(value).map(|(p, _)| p));
        }
    }
    if debits_before.is_none() {
        if let (Some(f), Some(d)) = (finance, b.total_debits.as_mut()) {
            *d += f;
        }
    }
}

fn set_if_empty(slot: &mut Option<i64>, value: Option<i64>) {
    if slot.is_none() {
        if let Some(v) = value {
            *slot = Some(v);
        }
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_width_summary_block() {
        let lines = [
            "         STATEMENT SUMMARY  :- ",
            "           Opening Balance              Debits          Credits        Closing Bal ",
            "                 37.84              751,500.00       751,714.00            251.84 ",
            "",
            "                                          Dr Count         Cr Count ",
            "                                                 4                8 ",
        ];
        let b = extract(&lines, None);
        assert_eq!(b.opening, Some(3784));
        assert_eq!(b.closing, Some(25184));
        assert_eq!(b.total_debits, Some(75_150_000));
        assert_eq!(b.total_credits, Some(75_171_400));
        assert_eq!(b.debit_count, Some(4));
        assert_eq!(b.credit_count, Some(8));
    }

    #[test]
    fn delimited_summary_with_filler_segments() {
        let lines = [
            "Account Summary ",
            "Opening Bal~|~-~|~Payment / Credit~|~+~|~Purchases / Debits~|~=~|~Total Dues",
            "48,043.87~|~-~|~80,958.13~|~+~|~1,43,814.58~|~=~|~1,10,900.00",
        ];
        let b = extract(&lines, Some("~|~"));
        assert_eq!(b.opening, Some(4_804_387));
        assert_eq!(b.total_credits, Some(8_095_813));
        assert_eq!(b.total_debits, Some(14_381_458));
    }

    #[test]
    fn blank_debits_value_does_not_shift_later_values_delimited() {
        // An all-credit month: the Debits cell is empty, not 0.00.
        let lines = [
            "Opening Balance,Debits,Credits,Closing Balance",
            "1000.00,,500.00,1500.00",
        ];
        let b = extract(&lines, Some(","));
        assert_eq!(b.opening, Some(100_000));
        assert_eq!(b.total_debits, None);
        assert_eq!(b.total_credits, Some(50_000));
        assert_eq!(b.closing, Some(150_000));
    }

    #[test]
    fn blank_debits_value_does_not_shift_later_values_fixed_width() {
        let lines = [
            "           Opening Balance              Debits          Credits        Closing Bal ",
            "                 37.84                                751,714.00     751,751.84 ",
            "",
            "                                          Dr Count         Cr Count ",
            "                                                                  8 ",
        ];
        let b = extract(&lines, None);
        assert_eq!(b.opening, Some(3784));
        assert_eq!(b.total_debits, None);
        assert_eq!(b.total_credits, Some(75_171_400));
        assert_eq!(b.closing, Some(75_175_184));
        assert_eq!(b.debit_count, None);
        assert_eq!(b.credit_count, Some(8));
    }

    #[test]
    fn ignores_transaction_header_with_closing_balance() {
        // "Closing Balance" in the column header must not be mistaken for a
        // summary: the following row is a transaction, not pure numbers.
        let lines = [
            "Date      Narration        Withdrawal     Deposit     Closing Balance",
            "01/05/26  ATM WITHDRAWAL      500.00                       -1,462.16",
        ];
        let b = extract(&lines, None);
        assert_eq!(b, StatementBalances::default());
    }

    #[test]
    fn credit_card_summary_uses_total_dues_not_reward_points_closing() {
        let lines = [
            "Account Summary",
            "Opening Bal~|~-~|~Payment / Credit~|~+~|~Purchases / Debits~|~+~|~Finance Charges~|~=~|~Total Dues",
            "8,397.41~|~-~|~8,601.01~|~+~|~26,347.72~|~+~|~0.00~|~=~|~26,144.00",
            "",
            "Reward Points Summary",
            "Opening Balance~|~Earned~|~Disbursed~|~Adjusted/Lapsed~|~Closing Balance~|~Points expiring in next 30 days~|~Points expiring in next 60 days",
            "646~|~335~|~0~|~0~|~981~|~0~|~0",
        ];
        let b = extract(&lines, Some("~|~"));
        assert_eq!(b.opening, Some(839_741));
        assert_eq!(b.closing, Some(2_614_400));
    }

    #[test]
    fn handles_negative_opening_balance() {
        let lines = ["Opening Balance     Closing Bal", "-1,462.16            251.84"];
        let b = extract(&lines, None);
        assert_eq!(b.opening, Some(-146216));
        assert_eq!(b.closing, Some(25184));
    }
}
