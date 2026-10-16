//! Long- vs short-term holding-period test for capital gains (pure).
//!
//! "Held for more than 12 months" is **calendar** arithmetic, not `> 365 days`
//! (which is off by one across a 29 February): a lot is long-term when
//! `acquired + N months < transfer date`, with `N` taken from a per-class rule
//! table. `checked_add_months` clamps a month-end (29 Feb + 12 months =
//! 28 Feb), so a lot bought on a month-end turns long-term the day after the
//! anniversary's month-end.
//!
//! The instrument class decides `N` (by transfer date, so the 23-Jul-2024
//! Finance (No. 2) Act change applies to sales on or after it):
//!
//! | class | rule |
//! | --- | --- |
//! | `equity` — listed equity shares (`INE…`) | 12 months |
//! | `equityFund` — equity-oriented fund units / equity ETFs | 12 months |
//! | `nonEquityFund` — other listed fund units (gold, silver, international ETFs) | 36 months for transfers before 23-Jul-2024, 12 months on/after |
//! | `specifiedFund` — Sec 50AA "specified mutual fund" units (debt / liquid / gilt) | acquired on/after 1-Apr-2023: **always short-term**; earlier lots follow `nonEquityFund` |
//!
//! The class defaults from the ISIN and security name ([`default_class`]) and
//! can be overridden per stock item (setting `trades.instrumentClasses`,
//! `{stock item GUID: class}`) — the default is a guess for an `INF…` unit,
//! whose fund type the ISIN doesn't encode. Not tax advice: the table is the
//! engineering summary of the audit's suggestion (have a CA confirm it).

use chrono::{Months, NaiveDate};
use serde::{Deserialize, Serialize};

/// Setting key: `{stock item GUID: InstrumentClass}` overrides.
pub const CLASSES_KEY: &str = "trades.instrumentClasses";

/// The tax class of a held instrument — selects its holding-period rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InstrumentClass {
    Equity,
    EquityFund,
    NonEquityFund,
    SpecifiedFund,
}

impl InstrumentClass {
    pub const ALL: [InstrumentClass; 4] = [
        InstrumentClass::Equity,
        InstrumentClass::EquityFund,
        InstrumentClass::NonEquityFund,
        InstrumentClass::SpecifiedFund,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            InstrumentClass::Equity => "equity",
            InstrumentClass::EquityFund => "equityFund",
            InstrumentClass::NonEquityFund => "nonEquityFund",
            InstrumentClass::SpecifiedFund => "specifiedFund",
        }
    }

    pub fn parse(s: &str) -> Option<InstrumentClass> {
        InstrumentClass::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

/// Transfers on or after this date use the post-Finance (No. 2) Act 2024
/// periods (listed non-equity units: 12 months instead of 36).
fn regime_cutover() -> NaiveDate {
    NaiveDate::from_ymd_opt(2024, 7, 23).unwrap()
}

/// Sec 50AA applies to specified-fund units acquired on or after this date.
fn sec_50aa_from() -> NaiveDate {
    NaiveDate::from_ymd_opt(2023, 4, 1).unwrap()
}

/// The class an instrument defaults to from its ISIN / name: `INE…` is an
/// equity share; an `INF…` fund unit is an equity fund unless its name says
/// debt/liquid/gilt (a specified fund) or gold/silver/international (another
/// non-equity fund). No ISIN: a name with "etf"/"bees" is a fund, else equity.
pub fn default_class(isin: Option<&str>, symbol: &str, security_name: Option<&str>) -> InstrumentClass {
    let isin = isin.map(|s| s.trim().to_ascii_uppercase()).unwrap_or_default();
    let name = format!("{} {}", symbol, security_name.unwrap_or("")).to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let is_fund = isin.starts_with("INF")
        || (!isin.starts_with("INE") && crate::trades::matching::is_etf(None, symbol, security_name));
    if !is_fund {
        return InstrumentClass::Equity;
    }
    if has(&["liquid", "gilt", "bond", "debt", "g-sec", "gsec", "sdl", "money market", "overnight", "bharat bond"]) {
        InstrumentClass::SpecifiedFund
    } else if has(&["gold", "silver", "nasdaq", "hang seng", "s&p", "international", "global", "us equity", "msci"]) {
        InstrumentClass::NonEquityFund
    } else {
        InstrumentClass::EquityFund
    }
}

/// Months a lot must be held *beyond* to be long-term, or `None` when it is
/// always short-term (a Sec 50AA unit acquired on/after 1-Apr-2023).
pub fn months_required(class: InstrumentClass, acquired: NaiveDate, sold: NaiveDate) -> Option<u32> {
    match class {
        InstrumentClass::Equity | InstrumentClass::EquityFund => Some(12),
        InstrumentClass::NonEquityFund => Some(if sold >= regime_cutover() { 12 } else { 36 }),
        InstrumentClass::SpecifiedFund if acquired >= sec_50aa_from() => None,
        InstrumentClass::SpecifiedFund => months_required(InstrumentClass::NonEquityFund, acquired, sold),
    }
}

/// Whether a lot acquired on `acquired` and transferred on `sold` is a
/// long-term capital asset: held for **more than** the class's months —
/// `acquired + N months < sold` (calendar months, month-end clamped).
pub fn is_long_term(class: InstrumentClass, acquired: NaiveDate, sold: NaiveDate) -> bool {
    match months_required(class, acquired, sold) {
        None => false,
        Some(n) => acquired.checked_add_months(Months::new(n)).is_some_and(|anniversary| anniversary < sold),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn twelve_calendar_months_not_365_days() {
        let eq = InstrumentClass::Equity;
        // Exactly 12 months is not *more than* 12 months.
        assert!(!is_long_term(eq, d("2024-01-15"), d("2025-01-15")));
        assert!(is_long_term(eq, d("2024-01-15"), d("2025-01-16")));
        // Across a leap day: 2023-03-01 → 2024-03-01 spans 366 days, so the
        // old `> 365 days` test called it long-term — but it is exactly 12
        // months, i.e. not *more than* 12: short-term.
        assert!(!is_long_term(eq, d("2023-03-01"), d("2024-03-01")));
        assert!(is_long_term(eq, d("2023-03-01"), d("2024-03-02")));
        // Bought on 29 Feb: the anniversary clamps to 28 Feb.
        assert!(!is_long_term(eq, d("2024-02-29"), d("2025-02-28")));
        assert!(is_long_term(eq, d("2024-02-29"), d("2025-03-01")));
    }

    #[test]
    fn non_equity_funds_follow_the_regime_by_transfer_date() {
        let gold = InstrumentClass::NonEquityFund;
        // Sold before 23-Jul-2024: 36 months needed.
        assert!(!is_long_term(gold, d("2022-01-10"), d("2024-07-22")));
        assert!(is_long_term(gold, d("2021-01-10"), d("2024-07-22")));
        // Sold on/after the cutover: 12 months.
        assert!(is_long_term(gold, d("2023-01-10"), d("2024-07-23")));
    }

    #[test]
    fn specified_funds_after_april_2023_are_always_short_term() {
        let debt = InstrumentClass::SpecifiedFund;
        assert!(!is_long_term(debt, d("2023-04-01"), d("2026-10-01")));
        // Acquired earlier: treated as a non-equity fund.
        assert!(is_long_term(debt, d("2020-01-01"), d("2024-01-01")));
    }

    #[test]
    fn default_class_from_isin_and_name() {
        assert_eq!(default_class(Some("INE062A01020"), "SBIN", None), InstrumentClass::Equity);
        assert_eq!(default_class(Some("INF204KB14I2"), "NIFTYBEES", None), InstrumentClass::EquityFund);
        assert_eq!(default_class(Some("INF204KB17I5"), "GOLDBEES", None), InstrumentClass::NonEquityFund);
        assert_eq!(default_class(Some("INF732E01037"), "LIQUIDBEES", None), InstrumentClass::SpecifiedFund);
        assert_eq!(default_class(None, "MON100", Some("Motilal Nasdaq 100 ETF")), InstrumentClass::NonEquityFund);
        assert_eq!(default_class(None, "ITC", None), InstrumentClass::Equity);
    }
}
