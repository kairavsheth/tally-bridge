//! The exchanges' own security lists — the free, key-less source of **ISIN →
//! NSE / BSE ticker**:
//! - NSE: `EQUITY_L.csv` (mainboard) + `SME_EQUITY_L.csv` (Emerge) — symbol,
//!   company name, ISIN of every listed security;
//! - BSE: the daily equity **bhavcopy** (UDiFF CSV) — scrip code, ticker, ISIN,
//!   name of every security traded that day (the scrip-master API is behind a
//!   bot wall). The latest available trading day within a week is used, so a
//!   thinly traded BSE-only scrip can be missing from it.
//!
//! Used to fill a stock item's ticker fields from the ISIN of its trades, to
//! flag tickers no longer listed (renamed / merged away), and to suggest
//! tickers by name. Downloaded once per day per app session (no quota).

use std::collections::HashMap;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, Weekday};

use super::names;

pub const NSE_EQUITY_URL: &str = "https://nsearchives.nseindia.com/content/equities/EQUITY_L.csv";
pub const NSE_SME_URL: &str = "https://nsearchives.nseindia.com/emerge/corporates/content/SME_EQUITY_L.csv";

/// The BSE bhavcopy for a trading day.
pub fn bse_bhavcopy_url(d: NaiveDate) -> String {
    format!(
        "https://www.bseindia.com/download/BhavCopy/Equity/BhavCopy_BSE_CM_0_0_0_{}_F_0000.CSV",
        d.format("%Y%m%d")
    )
}

/// The exchanges reject non-browser clients.
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126 Safari/537.36";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    /// NSE | BSE
    pub exchange: String,
    pub symbol: String,
    pub name: String,
    pub isin: String,
    /// BSE scrip code (e.g. 500325); None on NSE.
    pub code: Option<String>,
    /// An NSE Emerge (SME) listing — its corporate actions are under `index=sme`.
    #[serde(default)]
    pub sme: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ListingIndex {
    nse: HashMap<String, Listing>,
    bse: HashMap<String, Listing>,
    by_isin: HashMap<String, Vec<Listing>>,
}

/// A ticker suggestion for a stock item: its NSE and/or BSE listing.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickerSuggestion {
    pub nse: Option<String>,
    pub bse: Option<String>,
    pub name: String,
    pub isin: String,
    /// Why: "ISIN of its trades" / "name match".
    pub reason: String,
}

fn key(s: &str) -> String {
    s.trim().to_ascii_uppercase()
}

impl ListingIndex {
    pub fn is_empty(&self) -> bool {
        self.nse.is_empty() && self.bse.is_empty()
    }

    pub fn has_nse(&self) -> bool {
        !self.nse.is_empty()
    }

    pub fn has_bse(&self) -> bool {
        !self.bse.is_empty()
    }

    fn add(&mut self, l: Listing) {
        let map = if l.exchange == "NSE" { &mut self.nse } else { &mut self.bse };
        // Keep the first row per symbol (NSE mainboard before SME).
        if map.contains_key(&key(&l.symbol)) {
            return;
        }
        map.insert(key(&l.symbol), l.clone());
        self.by_isin.entry(key(&l.isin)).or_default().push(l);
    }

    pub fn nse(&self, symbol: &str) -> Option<&Listing> {
        self.nse.get(&key(symbol))
    }

    pub fn bse(&self, symbol: &str) -> Option<&Listing> {
        self.bse.get(&key(symbol))
    }

    /// The NSE and BSE tickers currently listed under an ISIN.
    pub fn tickers_for_isin(&self, isin: &str) -> Option<TickerSuggestion> {
        let ls = self.by_isin.get(&key(isin))?;
        let nse = ls.iter().find(|l| l.exchange == "NSE");
        let bse = ls.iter().find(|l| l.exchange == "BSE");
        let any = nse.or(bse)?;
        Some(TickerSuggestion {
            nse: nse.map(|l| l.symbol.clone()),
            bse: bse.map(|l| l.symbol.clone()),
            name: any.name.clone(),
            isin: any.isin.clone(),
            reason: "the ISIN of its trades".into(),
        })
    }

    /// Up to `n` listings whose company name agrees with a Tally stock name,
    /// best first (NSE + BSE of the same ISIN merged).
    pub fn suggest_by_name(&self, stock_item: &str, n: usize) -> Vec<TickerSuggestion> {
        let mut scored: Vec<(f32, &String)> = self
            .by_isin
            .iter()
            .filter_map(|(isin, ls)| {
                let best = ls.iter().map(|l| names::score(stock_item, &l.name, &l.symbol)).fold(0.0f32, f32::max);
                (best >= names::AGREE).then_some((best, isin))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(n)
            .filter_map(|(_, isin)| {
                let mut s = self.tickers_for_isin(isin)?;
                s.reason = "name match".into();
                Some(s)
            })
            .collect()
    }
}

/// One security in the exchanges' lists, NSE and BSE listings of the same ISIN
/// merged — the IPO allotment picker's row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedSecurity {
    pub isin: String,
    /// The listed company name (NSE's spelling when listed there).
    pub name: String,
    pub nse: Option<String>,
    pub bse: Option<String>,
    /// BSE scrip code.
    pub bse_code: Option<String>,
    /// An NSE Emerge (SME) listing.
    pub sme: bool,
}

impl ListingIndex {
    /// Securities matching what the user typed — a ticker, a BSE scrip code, an
    /// ISIN or words of the company name — best first, at most `n`. Ranking:
    /// exact ticker / code / ISIN, then a ticker prefix, then the name starting
    /// with the query, then every query word starting a name word, then a plain
    /// substring of the name.
    pub fn search(&self, query: &str, n: usize) -> Vec<ListedSecurity> {
        let q = key(query);
        if q.is_empty() {
            return Vec::new();
        }
        let words: Vec<&str> = q.split_whitespace().collect();
        let mut scored: Vec<(u8, &String, &Vec<Listing>)> = self
            .by_isin
            .iter()
            .filter_map(|(isin, ls)| {
                let rank = ls
                    .iter()
                    .filter_map(|l| {
                        let sym = key(&l.symbol);
                        let name = key(&l.name);
                        let name_words: Vec<&str> =
                            name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
                        if sym == q || *isin == q || l.code.as_deref() == Some(q.as_str()) {
                            Some(0)
                        } else if sym.starts_with(&q) {
                            Some(1)
                        } else if name.starts_with(&q) {
                            Some(2)
                        } else if words.iter().all(|w| name_words.iter().any(|nw| nw.starts_with(w))) {
                            Some(3)
                        } else if name.contains(&q) {
                            Some(4)
                        } else {
                            None
                        }
                    })
                    .min()?;
                Some((rank, isin, ls))
            })
            .collect();
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2[0].name.cmp(&b.2[0].name)).then(a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(n)
            .map(|(_, isin, ls)| {
                let nse = ls.iter().find(|l| l.exchange == "NSE");
                let bse = ls.iter().find(|l| l.exchange == "BSE");
                ListedSecurity {
                    isin: isin.clone(),
                    name: nse.or(bse).map(|l| l.name.clone()).unwrap_or_default(),
                    nse: nse.map(|l| l.symbol.clone()),
                    bse: bse.map(|l| l.symbol.clone()),
                    bse_code: bse.and_then(|l| l.code.clone()),
                    sme: nse.is_some_and(|l| l.sme),
                }
            })
            .collect()
    }
}

/// Column index by a header predicate (headers trimmed, upper-cased).
fn col(headers: &[String], pred: impl Fn(&str) -> bool) -> Option<usize> {
    headers.iter().position(|h| pred(h))
}

/// Parse an NSE equity list (`EQUITY_L` / `SME_EQUITY_L` — the two spell their
/// headers differently).
pub fn parse_nse(text: &str, idx: &mut ListingIndex, sme: bool) -> usize {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_reader(text.as_bytes());
    let Ok(h) = rdr.headers() else { return 0 };
    let headers: Vec<String> = h.iter().map(|s| s.trim().to_ascii_uppercase()).collect();
    let (Some(sym), Some(name), Some(isin)) = (
        col(&headers, |h| h == "SYMBOL"),
        col(&headers, |h| h.starts_with("NAME")),
        col(&headers, |h| h.starts_with("ISIN")),
    ) else {
        return 0;
    };
    let mut n = 0;
    for r in rdr.records().flatten() {
        let (Some(s), Some(nm), Some(i)) = (r.get(sym), r.get(name), r.get(isin)) else { continue };
        if s.trim().is_empty() || i.trim().len() != 12 {
            continue;
        }
        idx.add(Listing {
            exchange: "NSE".into(),
            symbol: s.trim().to_string(),
            name: nm.trim().to_string(),
            isin: key(i),
            code: None,
            sme,
        });
        n += 1;
    }
    n
}

/// Parse a BSE UDiFF bhavcopy (stocks only).
pub fn parse_bse_bhavcopy(text: &str, idx: &mut ListingIndex) -> usize {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_reader(text.as_bytes());
    let Ok(h) = rdr.headers() else { return 0 };
    let headers: Vec<String> = h.iter().map(|s| s.trim().to_ascii_uppercase()).collect();
    let (Some(code), Some(isin), Some(sym), Some(name)) = (
        col(&headers, |h| h == "FININSTRMID"),
        col(&headers, |h| h == "ISIN"),
        col(&headers, |h| h == "TCKRSYMB"),
        col(&headers, |h| h == "FININSTRMNM"),
    ) else {
        return 0;
    };
    let tp = col(&headers, |h| h == "FININSTRMTP");
    let mut n = 0;
    for r in rdr.records().flatten() {
        if tp.and_then(|t| r.get(t)).is_some_and(|t| t.trim() != "STK") {
            continue;
        }
        let (Some(c), Some(i), Some(s), Some(nm)) = (r.get(code), r.get(isin), r.get(sym), r.get(name)) else {
            continue;
        };
        if s.trim().is_empty() || i.trim().len() != 12 {
            continue;
        }
        idx.add(Listing {
            exchange: "BSE".into(),
            symbol: s.trim().to_string(),
            name: nm.trim().to_string(),
            isin: key(i),
            code: Some(c.trim().to_string()),
            sme: false,
        });
        n += 1;
    }
    n
}

async fn get_text(http: &reqwest::Client, url: &str, referer: &str) -> Result<String, String> {
    let resp = http
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Referer", referer)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Download both exchanges' lists. Never fails as a whole: whatever couldn't
/// be read is reported in the warnings and simply absent from the index.
pub async fn download(today: NaiveDate) -> (ListingIndex, Vec<String>) {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().expect("reqwest client");
    let mut idx = ListingIndex::default();
    let mut warnings = Vec::new();
    for (url, sme) in [(NSE_EQUITY_URL, false), (NSE_SME_URL, true)] {
        match get_text(&http, url, "https://www.nseindia.com/").await {
            Ok(t) if parse_nse(&t, &mut idx, sme) > 0 => {}
            Ok(_) => warnings.push(format!("NSE's security list ({url}) came back in an unexpected format")),
            Err(e) => warnings.push(format!("couldn't download NSE's security list ({e})")),
        }
    }
    // The latest BSE bhavcopy within a week (weekends/holidays have none — BSE
    // answers those with an HTML page).
    let mut got_bse = false;
    for back in 0..8 {
        let d = today - chrono::Duration::days(back);
        if matches!(d.weekday(), Weekday::Sat | Weekday::Sun) {
            continue;
        }
        if let Ok(t) = get_text(&http, &bse_bhavcopy_url(d), "https://www.bseindia.com/").await {
            if parse_bse_bhavcopy(&t, &mut idx) > 0 {
                got_bse = true;
                break;
            }
        }
    }
    if !got_bse {
        warnings.push("couldn't download a BSE bhavcopy from the last week — BSE tickers can't be filled or checked".into());
    }
    (idx, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NSE: &str = "SYMBOL,NAME OF COMPANY, SERIES, DATE OF LISTING, PAID UP VALUE, MARKET LOT, ISIN NUMBER, FACE VALUE\n\
        RELIANCE,Reliance Industries Limited,EQ,29-NOV-1995,10,1,INE002A01018,10\n\
        HDFCBANK,HDFC Bank Limited,EQ,08-NOV-1995,1,1,INE040A01034,1\n";
    const SME: &str = "SYMBOL,NAME_OF_COMPANY,SERIES,DATE_OF_LISTING,PAID_UP_VALUE,ISIN_NUMBER,FACE_VALUE,\n\
        HIMALAYAN,Himalayan Solar Limited,ST,05-Oct-26,10,INE1B7I01014,10,\n";
    const BSE: &str = "TradDt,BizDt,Sgmt,Src,FinInstrmTp,FinInstrmId,ISIN,TckrSymb,SctySrs,XpryDt,FininstrmActlXpryDt,StrkPric,OptnTp,FinInstrmNm,OpnPric\n\
        2026-10-05,2026-10-05,CM,BSE,STK,500325,INE002A01018,RELIANCE,A,,,,,RELIANCE INDUSTRIES LTD.,1172.95\n\
        2026-10-05,2026-10-05,CM,BSE,STK,543320,INE758T01015,ETERNAL,A,,,,,ETERNAL LTD,250\n";

    fn index() -> ListingIndex {
        let mut idx = ListingIndex::default();
        assert_eq!(parse_nse(NSE, &mut idx, false), 2);
        assert_eq!(parse_nse(SME, &mut idx, true), 1);
        assert!(idx.nse("HIMALAYAN").unwrap().sme && !idx.nse("RELIANCE").unwrap().sme);
        assert_eq!(parse_bse_bhavcopy(BSE, &mut idx), 2);
        idx
    }

    #[test]
    fn isin_maps_to_both_tickers() {
        let idx = index();
        let t = idx.tickers_for_isin("ine002a01018").unwrap();
        assert_eq!((t.nse.as_deref(), t.bse.as_deref()), (Some("RELIANCE"), Some("RELIANCE")));
        let t = idx.tickers_for_isin("INE758T01015").unwrap();
        assert_eq!((t.nse, t.bse.as_deref()), (None, Some("ETERNAL")));
        assert_eq!(idx.tickers_for_isin("INE1B7I01014").unwrap().nse.as_deref(), Some("HIMALAYAN"));
        assert!(idx.tickers_for_isin("INE000A01000").is_none());
        assert_eq!(idx.bse("reliance").unwrap().code.as_deref(), Some("500325"));
    }

    #[test]
    fn names_suggest_tickers() {
        let idx = index();
        let s = idx.suggest_by_name("Reliance Inds", 3);
        assert_eq!(s[0].nse.as_deref(), Some("RELIANCE"));
        assert_eq!(s[0].reason, "name match");
        assert!(idx.suggest_by_name("Gold Bars (999)", 3).is_empty());
    }

    #[test]
    fn search_ranks_ticker_then_name() {
        let idx = index();
        let s = idx.search("reliance", 5);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].nse.as_deref(), s[0].bse.as_deref(), s[0].bse_code.as_deref()), (Some("RELIANCE"), Some("RELIANCE"), Some("500325")));
        assert_eq!(s[0].name, "Reliance Industries Limited");
        // By words of the name, by scrip code, by ISIN.
        assert_eq!(idx.search("hdfc bank", 5)[0].nse.as_deref(), Some("HDFCBANK"));
        assert_eq!(idx.search("543320", 5)[0].bse.as_deref(), Some("ETERNAL"));
        assert_eq!(idx.search("ine1b7i01014", 5)[0].nse.as_deref(), Some("HIMALAYAN"));
        assert!(idx.search("ine1b7i01014", 5)[0].sme);
        // "IND" prefixes no ticker; it starts a word of Reliance *Ind*ustries.
        assert_eq!(idx.search("ind", 5).len(), 1);
        assert!(idx.search("  ", 5).is_empty());
        assert!(idx.search("zzz", 5).is_empty());
    }

    #[test]
    fn unexpected_formats_parse_nothing() {
        let mut idx = ListingIndex::default();
        assert_eq!(parse_nse("<!DOCTYPE html><html>", &mut idx, false), 0);
        assert_eq!(parse_bse_bhavcopy("<!DOCTYPE html>", &mut idx), 0);
        assert!(idx.is_empty());
    }

    /// Against the live exchange files when `CA_LISTINGS_LIVE=1`.
    #[test]
    #[ignore = "network: NSE / BSE listings (CA_LISTINGS_LIVE=1)"]
    fn live_listings_when_enabled() {
        if std::env::var("CA_LISTINGS_LIVE").as_deref() != Ok("1") {
            return;
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (idx, warnings) = rt.block_on(download(chrono::Local::now().date_naive()));
        println!("warnings: {warnings:?}; nse={} bse={}", idx.nse.len(), idx.bse.len());
        let t = idx.tickers_for_isin("INE002A01018").unwrap();
        assert_eq!(t.nse.as_deref(), Some("RELIANCE"));
        assert_eq!(t.bse.as_deref(), Some("RELIANCE"));
    }
}
