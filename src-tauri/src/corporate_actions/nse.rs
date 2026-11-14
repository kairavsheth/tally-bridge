//! NSE's own corporate-actions feed — the **primary source** for every
//! NSE-listed security (mainboard and SME): public, key-less, no quota.
//! `GET https://www.nseindia.com/api/corporates-corporateActions?index=equities&symbol=RELIANCE`
//! returns the symbol's whole history (newest first; `index=sme` for Emerge
//! symbols). Each record carries `symbol`, `comp`, `isin`, `faceVal`,
//! `subject`, `exDate` / `recDate` (`dd-Mon-yyyy`, `-` when absent). The API
//! types nothing, so the action type is read from the subject (dividends are
//! typed `dividend` and skipped upstream). An unknown symbol answers `[]`.
//!
//! Unofficial (it is what nseindia.com's own pages call), so a browser-like
//! user agent + referer are sent and requests are spaced out.

use std::time::Duration;

use chrono::NaiveDate;
use serde::Deserialize;

use super::api::CorporateActionItem;

pub const URL: &str = "https://www.nseindia.com/api/corporates-corporateActions";

/// Pause between requests to NSE (be a polite client).
pub const SPACING: Duration = Duration::from_millis(350);

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126 Safari/537.36";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NseRecord {
    #[serde(default)]
    comp: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    ex_date: Option<String>,
    #[serde(default)]
    rec_date: Option<String>,
    #[serde(default)]
    bc_start_date: Option<String>,
    #[serde(default)]
    bc_end_date: Option<String>,
    #[serde(default)]
    face_val: Option<String>,
}

/// A symbol's corporate actions from NSE, plus the company name it reports.
#[derive(Debug, Clone, Default)]
pub struct NseActions {
    pub company_name: Option<String>,
    pub items: Vec<CorporateActionItem>,
}

fn date(s: Option<&str>) -> Option<NaiveDate> {
    let t = s?.trim();
    NaiveDate::parse_from_str(t, "%d-%b-%Y").ok()
}

/// The action type an NSE subject describes, in the BharatStock vocabulary
/// (`dividend | bonus | split | rights | buyback | other`) so the shared
/// `subject::kind_of` reads both sources the same way.
pub fn action_type(subject: &str) -> &'static str {
    let s = subject.to_ascii_lowercase();
    let has = |w: &str| s.contains(w);
    if has("bonus") {
        "bonus"
    } else if has("split") || has("sub-division") || has("consolidat") {
        "split"
    } else if has("rights") || s.starts_with("right") {
        "rights"
    } else if has("buy back") || has("buyback") || has("buy-back") {
        "buyback"
    } else if has("demerg") || has("amalgamat") || has("merger") || has("arrangement") {
        "other"
    } else if has("dividend") {
        "dividend"
    } else {
        "other"
    }
}

/// Parse NSE's JSON array into corporate-action items.
pub fn parse(body: &str) -> Result<NseActions, String> {
    let recs: Vec<NseRecord> =
        serde_json::from_str(body).map_err(|e| format!("unexpected NSE corporate-actions response: {e}"))?;
    let mut out = NseActions::default();
    for r in recs {
        let Some(subject) = r.subject.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else { continue };
        if out.company_name.is_none() {
            out.company_name = r.comp.clone().filter(|c| !c.trim().is_empty());
        }
        out.items.push(CorporateActionItem {
            action_type: action_type(&subject).to_string(),
            ex_date: date(r.ex_date.as_deref()),
            record_date: date(r.rec_date.as_deref()),
            bc_start_date: date(r.bc_start_date.as_deref()),
            bc_end_date: date(r.bc_end_date.as_deref()),
            ratio_from: None,
            ratio_to: None,
            dividend_per_share: None,
            face_value: r.face_val.as_deref().and_then(|v| v.trim().parse().ok()),
            subject,
        });
    }
    Ok(out)
}

pub struct NseClient {
    http: reqwest::Client,
}

impl Default for NseClient {
    fn default() -> Self {
        NseClient {
            http: reqwest::Client::builder().timeout(Duration::from_secs(45)).build().expect("reqwest client"),
        }
    }
}

impl NseClient {
    /// A symbol's whole corporate-action history (`sme` = an Emerge symbol).
    pub async fn actions(&self, symbol: &str, sme: bool) -> Result<NseActions, String> {
        let resp = self
            .http
            .get(URL)
            .query(&[("index", if sme { "sme" } else { "equities" }), ("symbol", symbol.trim())])
            .header("User-Agent", USER_AGENT)
            .header("Referer", "https://www.nseindia.com/companies-listing/corporate-filings-actions")
            .header("Accept", "application/json, text/plain, */*")
            .send()
            .await
            .map_err(|e| format!("can't reach NSE: {e}"))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| format!("NSE response: {e}"))?;
        if !status.is_success() {
            return Err(format!("NSE answered HTTP {status}"));
        }
        parse(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nse_records() {
        let body = r#"[
          {"bcEndDate":"-","bcStartDate":"-","caBroadcastDate":null,"comp":"Reliance Industries Limited","exDate":"28-Oct-2024","faceVal":"10","ind":"-","isin":"INE002A01018","recDate":"28-Oct-2024","series":"EQ","subject":"Bonus 1:1","symbol":"RELIANCE"},
          {"comp":"Reliance Industries Limited","exDate":"20-Jul-2023","faceVal":"10","subject":"Demerger","recDate":"20-Jul-2023","symbol":"RELIANCE"},
          {"comp":"Reliance Industries Limited","exDate":"-","faceVal":"10","subject":"Dividend - Rs 6 Per Share","recDate":"05-Jun-2026","symbol":"RELIANCE"},
          {"comp":"X","exDate":"13-May-2020","faceVal":"10","subject":" Rights 1:15 @ Premium Rs 1247","symbol":"RELIANCE"}
        ]"#;
        let a = parse(body).unwrap();
        assert_eq!(a.company_name.as_deref(), Some("Reliance Industries Limited"));
        assert_eq!(a.items.len(), 4);
        assert_eq!(a.items[0].action_type, "bonus");
        assert_eq!(a.items[0].ex_date, Some("2024-10-28".parse().unwrap()));
        assert_eq!(a.items[0].face_value, Some(10.0));
        assert_eq!(a.items[1].action_type, "other");
        assert_eq!(crate::corporate_actions::subject::kind_of(&a.items[1].action_type, &a.items[1].subject), Some("demerger"));
        assert_eq!(a.items[2].action_type, "dividend");
        assert_eq!((a.items[2].ex_date, a.items[2].effective_date()), (None, Some("2026-06-05".parse().unwrap())));
        assert_eq!(a.items[3].action_type, "rights");
        assert_eq!(a.items[3].subject, "Rights 1:15 @ Premium Rs 1247");
        assert!(parse("[]").unwrap().items.is_empty());
        assert!(parse("<html>").is_err());
    }

    #[test]
    fn subjects_map_to_types() {
        assert_eq!(action_type("Face Value Split (Sub-Division) - From Rs 10/- Per Share To Rs 2/- Per Share"), "split");
        assert_eq!(action_type("Buy Back"), "buyback");
        assert_eq!(action_type("Interim Dividend - Rs 5 Per Share"), "dividend");
        assert_eq!(action_type("Annual General Meeting/Dividend - Rs 10 Per Share"), "dividend");
        assert_eq!(action_type("Scheme Of Arrangement"), "other");
        assert_eq!(action_type("Interest Payment"), "other");
    }

    /// Against nseindia.com when `CA_NSE_LIVE=1`.
    #[test]
    #[ignore = "network: NSE corporate-actions feed (CA_NSE_LIVE=1)"]
    fn live_nse_when_enabled() {
        if std::env::var("CA_NSE_LIVE").as_deref() != Ok("1") {
            return;
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let a = rt.block_on(NseClient::default().actions("RELIANCE", false)).unwrap();
        println!("{:?}: {} actions", a.company_name, a.items.len());
        assert!(a.items.iter().any(|i| i.subject.starts_with("Bonus")));
    }
}
