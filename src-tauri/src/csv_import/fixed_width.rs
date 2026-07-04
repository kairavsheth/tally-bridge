//! Fixed-width (column-aligned) statement support.
//!
//! Some bank statements are not delimited at all: columns are aligned by
//! character position. The strongest layout signal is a "ruler" row made of
//! runs of `-` (or `=`) separated by spaces, one run per column. Failing
//! that, we infer column gaps shared across the date-led data rows.
//!
//! Tabs are expanded to 8-column tab stops first, so a tab-indented header
//! lines up with the space-padded ruler and data rows. Wrapped narration —
//! a line whose date column is empty because the text overflowed the column
//! width — is folded back into the row above.

use super::table;

const TAB_STOP: usize = 8;

/// Detect fixed-width column boundaries as half-open char ranges. The last
/// column's end is `usize::MAX` (open to end of line).
pub fn detect(lines: &[&str]) -> Option<Vec<(usize, usize)>> {
    let expanded: Vec<Vec<char>> = lines.iter().map(|l| expand_tabs(l)).collect();
    detect_by_ruler(&expanded).or_else(|| detect_by_whitespace(&expanded))
}

/// Slice every line into the detected columns (tabs expanded, trailing
/// empty cells dropped), folding wrapped continuation lines into the row
/// above. The result is index-aligned with `lines` (a folded continuation
/// becomes an empty row).
pub fn grid(lines: &[&str], cols: &[(usize, usize)]) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = lines
        .iter()
        .map(|l| {
            let expanded = expand_tabs(l);
            // A page-continuation marker is dropped (empty row) so it cannot
            // be folded into the previous transaction's narration.
            if is_page_marker(&expanded) {
                Vec::new()
            } else {
                slice(&expanded, cols)
            }
        })
        .collect();
    merge_continuations(&mut rows);
    rows
}

/// A centered page-break marker such as "**Continue**" — asterisks (or
/// dashes) wrapped around the word continue(d).
fn is_page_marker(line: &[char]) -> bool {
    if !line.iter().any(|&c| c == '*' || c == '-') {
        return false;
    }
    let word: String = line.iter().filter(|c| c.is_ascii_alphabetic()).collect::<String>().to_lowercase();
    matches!(word.as_str(), "continue" | "continued" | "contd")
}

fn expand_tabs(line: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(line.len());
    for ch in line.chars() {
        if ch == '\t' {
            let next = (out.len() / TAB_STOP + 1) * TAB_STOP;
            out.resize(next, ' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn detect_by_ruler(lines: &[Vec<char>]) -> Option<Vec<(usize, usize)>> {
    lines.iter().find_map(|l| ruler_columns(l))
}

/// A ruler row consists solely of one ruler char (`-` or `=`) and spaces,
/// with at least three runs and a meaningful amount of rule.
fn ruler_columns(line: &[char]) -> Option<Vec<(usize, usize)>> {
    let mut which: Option<char> = None;
    for &c in line {
        if c == '-' || c == '=' {
            match which {
                None => which = Some(c),
                Some(w) if w == c => {}
                _ => return None, // mixed ruler chars: not a ruler
            }
        } else if c != ' ' {
            return None;
        }
    }
    let rc = which?;
    let runs = runs_of(line, rc);
    let total: usize = runs.iter().map(|&(s, e)| e - s).sum();
    if runs.len() < 3 || total < 8 {
        return None;
    }
    Some(ranges_from_runs(&runs))
}

fn runs_of(line: &[char], target: char) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if line[i] == target {
            let s = i;
            while i < line.len() && line[i] == target {
                i += 1;
            }
            runs.push((s, i));
        } else {
            i += 1;
        }
    }
    runs
}

/// Column ranges from runs: cut at the midpoint of each gap so content that
/// slightly over- or under-runs a ruler segment (right-aligned numbers,
/// say) still lands in the right column.
fn ranges_from_runs(runs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut cols = Vec::with_capacity(runs.len());
    for i in 0..runs.len() {
        let start = if i == 0 { 0 } else { (runs[i - 1].1 + runs[i].0) / 2 };
        let end = if i + 1 < runs.len() {
            (runs[i].1 + runs[i + 1].0) / 2
        } else {
            usize::MAX
        };
        cols.push((start, end));
    }
    cols
}

/// Fallback when there is no ruler: column boundaries are the character
/// positions that are blank in *every* date-led data row.
fn detect_by_whitespace(lines: &[Vec<char>]) -> Option<Vec<(usize, usize)>> {
    let data: Vec<&Vec<char>> = lines.iter().filter(|l| starts_with_date(l)).collect();
    if data.len() < 3 {
        return None;
    }
    let width = data.iter().map(|l| l.len()).max().unwrap_or(0);
    if width == 0 {
        return None;
    }
    let mut gap = vec![true; width];
    for l in &data {
        for (i, slot) in gap.iter_mut().enumerate() {
            if !l.get(i).copied().unwrap_or(' ').is_whitespace() {
                *slot = false;
            }
        }
    }
    // Cut at the midpoint of every gap run that is at least two wide.
    let mut cuts = vec![0usize];
    let mut i = 0;
    while i < width {
        if gap[i] {
            let s = i;
            while i < width && gap[i] {
                i += 1;
            }
            if i - s >= 2 {
                cuts.push((s + i) / 2);
            }
        } else {
            i += 1;
        }
    }
    let cols: Vec<(usize, usize)> = (0..cuts.len())
        .map(|k| (cuts[k], cuts.get(k + 1).copied().unwrap_or(usize::MAX)))
        .collect();
    (cols.len() >= 3).then_some(cols)
}

fn starts_with_date(line: &[char]) -> bool {
    let s: String = line.iter().collect();
    let tok = s.split_whitespace().next().unwrap_or("");
    table::date_like(tok)
}

fn slice(line: &[char], cols: &[(usize, usize)]) -> Vec<String> {
    let mut out: Vec<String> = cols
        .iter()
        .map(|&(s, e)| {
            if s >= line.len() {
                return String::new();
            }
            line[s..e.min(line.len())].iter().collect::<String>().trim().to_string()
        })
        .collect();
    while out.last().is_some_and(|c| c.is_empty()) {
        out.pop();
    }
    out
}

/// Fold continuation lines (no date, content present) into the most recent
/// dated row, concatenating cell-wise. Wraps in fixed-width statements
/// break at the column width, not on word boundaries, so the pieces join
/// directly without a separator. A fully blank line resets the anchor.
fn merge_continuations(rows: &mut [Vec<String>]) {
    let mut anchor: Option<usize> = None;
    for i in 0..rows.len() {
        if rows[i].iter().all(|c| c.is_empty()) {
            anchor = None;
        } else if rows[i].iter().any(|c| table::date_like(c)) {
            anchor = Some(i);
        } else if let Some(a) = anchor {
            for j in 0..rows[i].len() {
                if !rows[i][j].is_empty() {
                    let piece = rows[i][j].clone();
                    if j < rows[a].len() {
                        rows[a][j].push_str(&piece);
                    } else {
                        rows[a].push(piece);
                    }
                }
            }
            rows[i].clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruler_defines_columns() {
        let cols = detect(&["----  --------  ------"]).unwrap();
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0].0, 0);
        assert_eq!(cols.last().unwrap().1, usize::MAX);
    }

    #[test]
    fn rejects_short_or_mixed_rulers() {
        assert!(ruler_columns(&"--  --".chars().collect::<Vec<_>>()).is_none()); // <3 runs
        assert!(ruler_columns(&"---  ===  ---".chars().collect::<Vec<_>>()).is_none()); // mixed
        assert!(ruler_columns(&"- - -".chars().collect::<Vec<_>>()).is_none()); // too little rule
    }

    #[test]
    fn slices_and_folds_wrapped_narration() {
        let lines = [
            "--------  ----------------------  ------------",
            "Date      Narration               Amount",
            "01/05/26  PARTIAL NARRATION TE      1,500.00",
            "          XT CONTINUES",
        ];
        let cols = detect(&lines).unwrap();
        let rows = grid(&lines, &cols);
        assert_eq!(rows[2][0], "01/05/26");
        // The continuation folds into the transaction above, no separator.
        assert_eq!(rows[2][1], "PARTIAL NARRATION TEXT CONTINUES");
        assert!(rows[3].iter().all(|c| c.is_empty()));
    }

    #[test]
    fn expands_tabs_to_eight_col_stops() {
        assert_eq!(expand_tabs("a\tb").iter().collect::<String>(), "a       b");
    }

    #[test]
    fn whitespace_fallback_when_no_ruler() {
        let lines = [
            "01/05/26   COFFEE SHOP          500.00",
            "02/05/26   SALARY CREDIT      50000.00",
            "03/05/26   ATM WITHDRAWAL       250.00",
        ];
        let cols = detect(&lines).unwrap();
        assert!(cols.len() >= 3);
        let rows = grid(&lines, &cols);
        assert_eq!(rows[1][0], "02/05/26");
        assert_eq!(rows[1][2], "50000.00");
    }
}
