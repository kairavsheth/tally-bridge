//! Basic name matching between parsed trade groups and Tally masters:
//! investor → company, broker → party (margin) ledger, "Shares" ledger, and
//! charge kind → expense ledger. Suggestions only — everything is editable
//! on the review screen. Pure; callers feed cached masters in.

use chrono::{Datelike, NaiveDate};

use crate::models::TallyLedger;

/// Match an investor name to a Tally company. Company names often carry a
/// financial-year suffix ("Navin Hasmukhlal Desai 2425"); when several years
/// of the same person match, the trade date's FY disambiguates. When several
/// *entities* share the FY (e.g. "… Desai 2425" and "… Desai - HUF 2425"
/// both contain the investor's name), the company whose name minus the FY
/// suffix equals the investor exactly wins.
pub fn match_company(investor: &str, trade_date: NaiveDate, companies: &[String]) -> Option<String> {
    let inv = alnum(investor);
    if inv.is_empty() {
        return None;
    }
    let candidates: Vec<&String> = companies
        .iter()
        .filter(|c| {
            let cn = alnum(c);
            cn.starts_with(&inv) || inv.starts_with(&cn) || cn.contains(&inv)
        })
        .collect();
    if candidates.len() <= 1 {
        return candidates.first().map(|c| (*c).clone());
    }

    // Narrow by the trade date's FY when any candidate names it.
    let fy = fy_tokens(trade_date);
    let in_fy: Vec<&String> = candidates
        .iter()
        .filter(|c| fy.iter().any(|t| c.replace(' ', "").contains(t)))
        .copied()
        .collect();
    let pool = if in_fy.is_empty() { candidates } else { in_fy };
    if pool.len() == 1 {
        return Some(pool[0].clone());
    }

    // Exact-name tie-break: "Navin Hasmukhlal Desai 2425" is the investor
    // "NAVIN HASMUKHLAL DESAI" itself; "… Desai - HUF 2425" is not.
    let mut exact = pool.iter().filter(|c| base_name(c) == inv);
    match (exact.next(), exact.next()) {
        (Some(c), None) => Some((*c).clone()),
        _ => None, // still ambiguous — leave it to the user
    }
}

/// A company name's identity part: alphanumeric-lowercased with the trailing
/// FY digits stripped ("Navin Hasmukhlal Desai - HUF 2425" → "navinhasmukhlaldesaihuf").
fn base_name(company: &str) -> String {
    let a = alnum(company);
    a.trim_end_matches(|c: char| c.is_ascii_digit()).to_string()
}

/// Financial-year name tokens for a date (Indian FY, Apr–Mar):
/// 2024-09-24 → ["2425", "24-25", "2024-25", "2024-2025"].
fn fy_tokens(d: NaiveDate) -> Vec<String> {
    let start = if d.month() >= 4 { d.year() } else { d.year() - 1 };
    let (a, b) = (start % 100, (start + 1) % 100);
    vec![
        format!("{a:02}{b:02}"),
        format!("{a:02}-{b:02}"),
        format!("{start}-{b:02}"),
        format!("{start}-{}", start + 1),
    ]
}

/// The party ledger carrying the broker pay-in/pay-out obligation: a ledger
/// naming the broker (word match for short slugs like "nj"), preferring one
/// that says broker/margin/demat.
pub fn suggest_broker_ledger<'a>(ledgers: &'a [TallyLedger], broker: &str) -> Option<&'a TallyLedger> {
    let slug = norm(broker);
    if slug.is_empty() {
        return None;
    }
    let mut best: Option<(&TallyLedger, i32)> = None;
    for l in ledgers {
        let name = norm(&l.name);
        if !contains_word(&name, &slug) {
            continue;
        }
        let mut score = 1;
        if name.contains("broker") || name.contains("margin") || name.contains("demat") {
            score += 2;
        }
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((l, score));
        }
    }
    best.map(|(l, _)| l)
}

/// The inventory ledger for equity shares — a "Shares" ledger.
pub fn suggest_shares_ledger(ledgers: &[TallyLedger]) -> Option<&TallyLedger> {
    suggest_inventory_ledger(ledgers, "shares")
}

/// The inventory ledger for ETF / mutual-fund units — an "ETF" ledger.
pub fn suggest_etf_ledger(ledgers: &[TallyLedger]) -> Option<&TallyLedger> {
    suggest_inventory_ledger(ledgers, "etf")
}

/// The short-term capital-gains income ledger (name contains "STCG", e.g.
/// "STCG on Sale of Shares / MF").
pub fn suggest_stcg_ledger(ledgers: &[TallyLedger]) -> Option<&TallyLedger> {
    suggest_gain_ledger(ledgers, "stcg")
}

/// The long-term capital-gains income ledger (name contains "LTCG").
pub fn suggest_ltcg_ledger(ledgers: &[TallyLedger]) -> Option<&TallyLedger> {
    suggest_gain_ledger(ledgers, "ltcg")
}

/// A capital-gains income ledger whose name contains the `stcg`/`ltcg` word.
/// With exactly one such ledger, use it; when several match, prefer the one
/// that also names "shares" (e.g. "STCG on Sale of Shares / MF" over a generic
/// or property/other-asset STCG ledger), else the first.
fn suggest_gain_ledger<'a>(ledgers: &'a [TallyLedger], needle: &str) -> Option<&'a TallyLedger> {
    let matches: Vec<&TallyLedger> =
        ledgers.iter().filter(|l| contains_word(&norm(&l.name), needle)).collect();
    if matches.len() <= 1 {
        return matches.into_iter().next();
    }
    matches
        .iter()
        .find(|l| contains_word(&norm(&l.name), "shares"))
        .copied()
        .or_else(|| matches.into_iter().next())
}

/// The investor's capital ledger ("Cap - <investor>"), which carries a bonus
/// voucher's self-cancelling 1-paise balancing entry. A capital ("cap"/
/// "capital") ledger naming every word of the investor; the closest match
/// (fewest extra words) wins, so "Cap - Kishan Navin Desai" beats
/// "Cap - Kishan Navin Desai HUF" for investor "Kishan Navin Desai".
pub fn suggest_capital_ledger<'a>(
    ledgers: &'a [TallyLedger],
    investor: &str,
) -> Option<&'a TallyLedger> {
    let inv = norm(investor);
    let inv_words: Vec<&str> = inv.split_whitespace().collect();
    if inv_words.is_empty() {
        return None;
    }
    let mut best: Option<(&TallyLedger, i32)> = None;
    for l in ledgers {
        let name = norm(&l.name);
        if !(contains_word(&name, "cap") || name.contains("capital")) {
            continue;
        }
        if !inv_words.iter().all(|w| contains_word(&name, w)) {
            continue;
        }
        // Prefer the tightest fit: fewest words beyond "cap"/"capital", the
        // separator and the investor's own words.
        let extra = name
            .split_whitespace()
            .filter(|w| !matches!(*w, "cap" | "capital" | "-"))
            .filter(|w| !inv_words.contains(w))
            .count() as i32;
        let score = 100 - extra;
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((l, score));
        }
    }
    best.map(|(l, _)| l)
}

/// Find an inventory ledger by name (exact match preferred, else a prefix).
fn suggest_inventory_ledger<'a>(ledgers: &'a [TallyLedger], name: &str) -> Option<&'a TallyLedger> {
    ledgers
        .iter()
        .find(|l| norm(&l.name) == name)
        .or_else(|| ledgers.iter().find(|l| norm(&l.name).starts_with(name)))
}

/// Whether a trade is an ETF / mutual-fund unit (books under the "ETF" ledger)
/// rather than an equity share (the "Shares" ledger). The ISIN is decisive —
/// its 3rd character is `E` for equity and `F` for mutual-fund units (all
/// Indian ETFs are `INF…`) — falling back to the security name naming an ETF
/// only when no (or an unusual) ISIN is present.
pub fn is_etf(isin: Option<&str>, symbol: &str, security_name: Option<&str>) -> bool {
    if let Some(t) = isin.map(str::trim).filter(|s| s.len() == 12) {
        match t.as_bytes()[2].to_ascii_uppercase() {
            b'F' => return true,  // mutual-fund unit / ETF
            b'E' => return false, // equity share — decisive, ignore the name
            _ => {}               // debt etc.: fall through to the name
        }
    }
    let hay = format!("{} {}", symbol, security_name.unwrap_or("")).to_lowercase();
    hay.contains("etf") || hay.contains("bees")
}

/// An expense ledger for a normalized charge kind (e.g. stt → "Exps -
/// (Trading) STT"). Keyword scored; ledgers naming "trading"/"exps" win ties.
pub fn suggest_charge_ledger<'a>(ledgers: &'a [TallyLedger], kind: &str) -> Option<&'a TallyLedger> {
    let keywords: &[&str] = match kind {
        "brokerage" => &["brokerage"],
        "stt" => &["stt", "securities transaction"],
        "stampDuty" => &["stamp"],
        "gstIgst" => &["igst"],
        "gstCgst" => &["cgst"],
        "gstSgst" => &["sgst"],
        "gstUtgst" => &["utgst"],
        "exchangeTxn" => &["toc", "exchange transaction", "transaction charge", "turnover charge"],
        "sebi" => &["sebi"],
        "ipft" => &["ipf"],
        "clearing" => &["clearing"],
        "demat" => &["demat", "dp charge"],
        _ => return None,
    };
    let mut best: Option<(&TallyLedger, i32)> = None;
    for l in ledgers {
        let name = norm(&l.name);
        if !keywords.iter().any(|k| {
            if k.len() <= 4 {
                contains_word(&name, k)
            } else {
                name.contains(k)
            }
        }) {
            continue;
        }
        let mut score = 1;
        if name.contains("trading") {
            score += 1;
        }
        if name.contains("exps") || name.contains("expense") {
            score += 1;
        }
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((l, score));
        }
    }
    best.map(|(l, _)| l)
}

/// The Tally godown holding this broker/demat's shares, by broker word match
/// ("nj" → "NJ India Invest Pvt Ltd").
pub fn suggest_godown<'a>(godowns: &'a [String], broker: &str) -> Option<&'a String> {
    let slug = norm(broker);
    if slug.is_empty() {
        return None;
    }
    godowns.iter().find(|g| contains_word(&norm(g), &slug))
}

/// The canonical Tally stock item for a traded symbol, when one matches by
/// name (case/whitespace-insensitive). `None` keeps the symbol as typed.
pub fn canonical_stock_item<'a>(items: &'a [String], symbol: &str) -> Option<&'a String> {
    let sym = alnum(symbol);
    if sym.is_empty() {
        return None;
    }
    items.iter().find(|i| alnum(i) == sym)
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Lowercased alphanumeric characters only — punctuation/spacing-insensitive
/// identity comparisons ("Desai - HUF" == "Desai HUF").
fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase()
}

/// Substring match on word boundaries — "nj" must not match "ranjit".
fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let i = start + pos;
        let before_ok = i == 0 || !haystack.as_bytes()[i - 1].is_ascii_alphanumeric();
        let after = i + needle.len();
        let after_ok =
            after >= haystack.len() || !haystack.as_bytes()[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = i + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(name: &str) -> TallyLedger {
        TallyLedger {
            guid: format!("guid-{name}"),
            name: name.into(),
            parent: None,
            is_bank: false,
            is_cash: false,
            bank_account_no: None,
            opening_balance: None,
            closing_balance: None,
            link_group: None,
            linked_company: None,
            linked_ledger: None,
        }
    }

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn capital_ledger_matches_investor_and_prefers_tightest() {
        let ledgers = vec![
            ledger("Cap - Kishan Navin Desai"),
            ledger("Cap - Kishan Navin Desai - HUF"),
            ledger("Cap - Navin Hasmukhlal Desai"),
            ledger("Shares"),
        ];
        assert_eq!(
            suggest_capital_ledger(&ledgers, "KISHAN NAVIN DESAI").map(|l| l.name.as_str()),
            Some("Cap - Kishan Navin Desai")
        );
        assert_eq!(
            suggest_capital_ledger(&ledgers, "Navin Hasmukhlal Desai").map(|l| l.name.as_str()),
            Some("Cap - Navin Hasmukhlal Desai")
        );
        // No capital ledger for the investor -> None (never guesses "Shares").
        assert!(suggest_capital_ledger(&ledgers, "Anjali Navin Desai").is_none());
        assert!(suggest_capital_ledger(&ledgers, "").is_none());
    }

    #[test]
    fn company_matching_uses_fy_to_disambiguate() {
        let companies = vec![
            "Navin Hasmukhlal Desai 2425".to_string(),
            "Navin Hasmukhlal Desai 2324".to_string(),
            "Anjali Navin Desai 2425".to_string(),
        ];
        assert_eq!(
            match_company("NAVIN HASMUKHLAL DESAI", d("2024-09-24"), &companies),
            Some("Navin Hasmukhlal Desai 2425".into())
        );
        assert_eq!(
            match_company("NAVIN HASMUKHLAL DESAI", d("2024-02-14"), &companies),
            Some("Navin Hasmukhlal Desai 2324".into())
        );
        assert_eq!(
            match_company("Anjali Navin Desai", d("2024-09-24"), &companies),
            Some("Anjali Navin Desai 2425".into())
        );
        // No FY match to break the tie, both bases equal the investor ->
        // ambiguous -> none.
        assert_eq!(match_company("NAVIN HASMUKHLAL DESAI", d("2020-05-05"), &companies), None);
        assert_eq!(match_company("Unknown Person", d("2024-09-24"), &companies), None);
    }

    #[test]
    fn company_matching_prefers_the_exact_name_over_a_variant() {
        // Both companies contain the investor's name and share the FY; the
        // one that IS the investor (name minus FY suffix) must win.
        let companies = vec![
            "Navin Hasmukhlal Desai 2425".to_string(),
            "Navin Hasmukhlal Desai - HUF 2425".to_string(),
        ];
        assert_eq!(
            match_company("Navin Hasmukhlal Desai", d("2024-10-16"), &companies),
            Some("Navin Hasmukhlal Desai 2425".into())
        );
        // And the HUF's own documents (naming the HUF) match the HUF company.
        assert_eq!(
            match_company("Navin Hasmukhlal Desai HUF", d("2024-10-16"), &companies),
            Some("Navin Hasmukhlal Desai - HUF 2425".into())
        );
    }

    #[test]
    fn godown_and_stock_item_suggestions() {
        let godowns = vec![
            "Main Location".to_string(),
            "NJ India Invest Pvt Ltd".to_string(),
            "Zerodha Broking".to_string(),
        ];
        assert_eq!(suggest_godown(&godowns, "nj").unwrap(), "NJ India Invest Pvt Ltd");
        assert_eq!(suggest_godown(&godowns, "zerodha").unwrap(), "Zerodha Broking");
        assert!(suggest_godown(&godowns, "groww").is_none());
        assert!(suggest_godown(&godowns, "").is_none());

        let items = vec!["SBIN".to_string(), "Gold ETF".to_string(), "ITC".to_string()];
        assert_eq!(canonical_stock_item(&items, "sbin").unwrap(), "SBIN");
        assert_eq!(canonical_stock_item(&items, "GOLDETF").unwrap(), "Gold ETF");
        assert!(canonical_stock_item(&items, "RELIANCE").is_none());
    }

    #[test]
    fn broker_ledger_word_match() {
        let ledgers = vec![
            ledger("Ranjit & Co"),
            ledger("Broker - NJ India Invest Pvt Ltd (Margin)"),
            ledger("Broker - Zerodha"),
        ];
        assert_eq!(
            suggest_broker_ledger(&ledgers, "nj").unwrap().name,
            "Broker - NJ India Invest Pvt Ltd (Margin)"
        );
        assert_eq!(suggest_broker_ledger(&ledgers, "zerodha").unwrap().name, "Broker - Zerodha");
        assert!(suggest_broker_ledger(&ledgers, "groww").is_none());
        assert!(suggest_broker_ledger(&ledgers, "").is_none());
    }

    #[test]
    fn shares_and_charge_ledgers() {
        let ledgers = vec![
            ledger("Shares"),
            ledger("Exps - (Trading) Brokerage"),
            ledger("Exps - (Trading) STT"),
            ledger("Exps - (Trading) GST - IGST"),
            ledger("Exps - (Trading) TOC NSE"),
            ledger("Exps - (Trading) TOC IPF"),
            ledger("Exps - (Trading) Demat Charges"),
            ledger("Stamp Collection"),
        ];
        assert_eq!(suggest_shares_ledger(&ledgers).unwrap().name, "Shares");
        assert_eq!(suggest_charge_ledger(&ledgers, "brokerage").unwrap().name, "Exps - (Trading) Brokerage");
        assert_eq!(suggest_charge_ledger(&ledgers, "stt").unwrap().name, "Exps - (Trading) STT");
        assert_eq!(suggest_charge_ledger(&ledgers, "gstIgst").unwrap().name, "Exps - (Trading) GST - IGST");
        // "TOC NSE" precedes "TOC IPF", so exchangeTxn keeps the first "toc" match.
        assert_eq!(suggest_charge_ledger(&ledgers, "exchangeTxn").unwrap().name, "Exps - (Trading) TOC NSE");
        // ipft keys on "ipf", which only "TOC IPF" carries.
        assert_eq!(suggest_charge_ledger(&ledgers, "ipft").unwrap().name, "Exps - (Trading) TOC IPF");
        assert_eq!(suggest_charge_ledger(&ledgers, "demat").unwrap().name, "Exps - (Trading) Demat Charges");
        // "Stamp Collection" matches the keyword but an Exps/Trading ledger
        // would beat it; with no better candidate it is still suggested.
        assert_eq!(suggest_charge_ledger(&ledgers, "stampDuty").unwrap().name, "Stamp Collection");
        assert!(suggest_charge_ledger(&ledgers, "other").is_none());
    }

    #[test]
    fn capital_gains_ledgers_prefer_the_shares_one_when_several_match() {
        // A single STCG/LTCG ledger is used as-is.
        let one = vec![ledger("STCG on Sale of Shares / MF"), ledger("Shares")];
        assert_eq!(suggest_stcg_ledger(&one).unwrap().name, "STCG on Sale of Shares / MF");
        assert!(suggest_ltcg_ledger(&one).is_none());

        // With several, the one that also names "shares" wins over an
        // other-asset gains ledger (e.g. property).
        let many = vec![
            ledger("LTCG on Property"),
            ledger("LTCG on Sale of Shares / MF"),
            ledger("STCG on Sale of Shares / MF"),
            ledger("STCG on Land"),
        ];
        assert_eq!(suggest_ltcg_ledger(&many).unwrap().name, "LTCG on Sale of Shares / MF");
        assert_eq!(suggest_stcg_ledger(&many).unwrap().name, "STCG on Sale of Shares / MF");
    }

    #[test]
    fn etf_detection_keys_on_isin_then_name() {
        // ISIN is decisive: INF… = mutual-fund unit / ETF, INE… = equity.
        assert!(is_etf(Some("INF769K01JP9"), "GOLDETF", Some("Mirae Asset Mutual Fund")));
        assert!(!is_etf(Some("INE377Y01014"), "BAJAJHFL", Some("Bajaj Housing Finance")));
        // An INE equity is a share even if its name coincidentally says "ETF".
        assert!(!is_etf(Some("INE000A01001"), "ETFISH LTD", None));
        // No ISIN → fall back to the name (ETF / BeES).
        assert!(is_etf(None, "GOLDBEES", None));
        assert!(is_etf(None, "NIFTYETF", None));
        assert!(!is_etf(None, "HDFCBANK", Some("HDFC Bank Ltd")));
    }

    #[test]
    fn suggests_shares_and_etf_ledgers_separately() {
        let ledgers = vec![ledger("Shares"), ledger("ETF"), ledger("Cash")];
        assert_eq!(suggest_shares_ledger(&ledgers).unwrap().name, "Shares");
        assert_eq!(suggest_etf_ledger(&ledgers).unwrap().name, "ETF");
        // No ETF ledger in the book → None (the group is then blocked at push
        // with a clear message if it has ETF trades).
        let no_etf = vec![ledger("Shares")];
        assert!(suggest_etf_ledger(&no_etf).is_none());
    }
}
