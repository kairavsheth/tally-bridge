//! Statement period: the "from … to …" range a statement declares in its
//! metadata ("Statement Period : 01/04/2026 to 30/04/2026", "Statement From :
//! 01/05/2026  To: 31/05/2026", "for the period 01-Apr-2026 - 30-Apr-2026").
//! Coverage is built from it — a statement for 1–30 Apr whose first
//! transaction is on the 3rd still covers the 1st and 2nd.

use std::sync::OnceLock;

use chrono::NaiveDate;
use regex::Regex;

use super::table;

fn label_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:period|statement\s+from|from\s+date|date\s+from|from)\b").unwrap())
}

fn date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?ix)
            \b\d{4}-\d{2}-\d{2}\b                              # 2026-04-01
            | \b\d{1,2}[-/.]\d{1,2}[-/.]\d{2,4}\b                # 01/04/2026, 1-4-26
            | \b\d{1,2}[-\s/][a-z]{3,9}[-\s/]\d{2,4}\b           # 01-Apr-2026, 1 April 2026
            ",
        )
        .unwrap()
    })
}

/// The first metadata line that labels a period and carries two dates, as
/// `(from, to)` with `from <= to`.
pub fn extract(meta_rows: &[Vec<String>]) -> Option<(NaiveDate, NaiveDate)> {
    meta_rows.iter().find_map(|row| {
        let line = row.join(" ");
        let label = label_re().find(&line)?;
        let mut dates = date_re()
            .find_iter(&line[label.start()..])
            .filter_map(|m| table::parse_date(m.as_str()));
        let (from, to) = (dates.next()?, dates.next()?);
        (from <= to).then_some((from, to))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<Vec<String>> {
        lines.iter().map(|l| vec![l.to_string()]).collect()
    }
    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn reads_common_period_lines() {
        assert_eq!(
            extract(&rows(&["Account No : 123456", "Statement Period : 01/01/2026 to 31/01/2026"])),
            Some((d(2026, 1, 1), d(2026, 1, 31)))
        );
        assert_eq!(
            extract(&rows(&["Statement From : 01/05/2026  To: 02/05/2026"])),
            Some((d(2026, 5, 1), d(2026, 5, 2)))
        );
        assert_eq!(
            extract(&rows(&["Transactions for the period 01-Apr-2026 - 30-Apr-2026"])),
            Some((d(2026, 4, 1), d(2026, 4, 30)))
        );
    }

    #[test]
    fn ignores_lines_without_a_labelled_range() {
        assert_eq!(extract(&rows(&["Generated on 02/05/2026", "Opening balance 01/05/2026"])), None);
        // Reversed dates are not a range.
        assert_eq!(extract(&rows(&["Period: 30/04/2026 to 01/04/2026"])), None);
    }
}
