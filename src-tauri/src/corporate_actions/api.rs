//! BharatStock market-data API client (`https://bharatstockapi.com`, header
//! `X-API-Key`). Two endpoints are used: `GET /v1/stocks/{ticker}?exchange=` to
//! resolve a ticker to its listing (symbol, exchange, company name, ISIN), and
//! `GET /v1/stocks/{symbol}/corporate-actions`
//! (paginated, newest ex-date first). Errors come back as `{"detail": "…"}`;
//! each response is classified so the key rotation can react (quota → next
//! key, invalid → drop the key, not found → the security has no listing).

use std::time::Duration;

use chrono::NaiveDate;
use serde::Deserialize;

pub const BASE_URL: &str = "https://bharatstockapi.com";

/// One page of corporate actions (the API's maximum page size).
pub const PAGE_SIZE: u32 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// The key has no requests left today (HTTP 429, or a quota message).
    Quota(String),
    /// The key is missing/invalid/inactive (HTTP 401/403).
    InvalidKey(String),
    /// No such listing (HTTP 404).
    NotFound(String),
    /// The API couldn't be reached at all (not counted against the key).
    Network(String),
    /// Anything else: a server error or an unexpected body.
    Other(String),
}

impl ApiError {
    /// Whether the request reached the API and may have been counted against
    /// the key (conservatively: everything but a rejected key, a refused quota
    /// and an unreachable API).
    pub fn counted(&self) -> bool {
        matches!(self, ApiError::NotFound(_) | ApiError::Other(_))
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Quota(m) => write!(f, "daily quota reached ({m})"),
            ApiError::InvalidKey(m) => write!(f, "API key rejected ({m})"),
            ApiError::NotFound(m) => write!(f, "not found ({m})"),
            ApiError::Network(m) | ApiError::Other(m) => write!(f, "{m}"),
        }
    }
}

/// `GET /v1/stocks/{isin}` (the fields used).
#[derive(Debug, Clone, Deserialize)]
pub struct StockDetail {
    pub symbol: String,
    pub isin: String,
    pub company_name: String,
    #[serde(default)]
    pub is_active: bool,
}

/// One corporate action as the API returns it.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
pub struct CorporateActionItem {
    pub action_type: String,
    pub subject: String,
    #[serde(default)]
    pub ex_date: Option<NaiveDate>,
    #[serde(default)]
    pub record_date: Option<NaiveDate>,
    #[serde(default)]
    pub bc_start_date: Option<NaiveDate>,
    #[serde(default)]
    pub bc_end_date: Option<NaiveDate>,
    #[serde(default)]
    pub ratio_from: Option<f64>,
    #[serde(default)]
    pub ratio_to: Option<f64>,
    #[serde(default)]
    pub dividend_per_share: Option<f64>,
    #[serde(default)]
    pub face_value: Option<f64>,
}

impl CorporateActionItem {
    /// The date that decides entitlement: the ex-date, else the record date.
    pub fn effective_date(&self) -> Option<NaiveDate> {
        self.ex_date.or(self.record_date)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Pagination {
    pub page: u32,
    pub total_pages: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActionsPage {
    pub data: Vec<CorporateActionItem>,
    pub pagination: Pagination,
}

pub struct MarketClient {
    http: reqwest::Client,
    base: String,
}

impl Default for MarketClient {
    fn default() -> Self {
        Self::new(BASE_URL)
    }
}

impl MarketClient {
    pub fn new(base: &str) -> Self {
        MarketClient {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("reqwest client"),
            base: base.trim_end_matches('/').to_string(),
        }
    }

    async fn get(&self, key: &str, path: &str, query: &[(&str, String)]) -> Result<String, ApiError> {
        let resp = self
            .http
            .get(format!("{}{}", self.base, path))
            .header("X-API-Key", key.trim())
            .header("Accept", "application/json")
            .query(query)
            .send()
            .await
            .map_err(|e| ApiError::Network(format!("can't reach the market-data API: {e}")))?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        classify(status, &body).map(|_| body)
    }

    /// Resolve a ticker on an exchange (NSE / BSE) to its listing.
    pub async fn stock(&self, key: &str, ticker: &str, exchange: Option<&str>) -> Result<StockDetail, ApiError> {
        let mut q = Vec::new();
        if let Some(x) = exchange.map(str::trim).filter(|x| !x.is_empty()) {
            q.push(("exchange", x.to_string()));
        }
        let body = self.get(key, &format!("/v1/stocks/{}", urlencode(ticker)), &q).await?;
        serde_json::from_str(&body).map_err(|e| ApiError::Other(format!("unexpected stock response: {e}")))
    }

    /// One page of a listing's corporate actions (newest ex-date first).
    pub async fn corporate_actions(
        &self,
        key: &str,
        symbol: &str,
        exchange: Option<&str>,
        page: u32,
    ) -> Result<ActionsPage, ApiError> {
        let mut q = vec![("page", page.to_string()), ("page_size", PAGE_SIZE.to_string())];
        if let Some(x) = exchange.map(str::trim).filter(|x| !x.is_empty()) {
            q.push(("exchange", x.to_string()));
        }
        let body = self.get(key, &format!("/v1/stocks/{}/corporate-actions", urlencode(symbol)), &q).await?;
        serde_json::from_str(&body)
            .map_err(|e| ApiError::Other(format!("unexpected corporate-actions response: {e}")))
    }
}

/// Percent-encode a path segment (symbols like `BAJAJ-AUTO`, `M&M`).
fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The `detail` message of an error body (or the body itself, truncated).
fn detail(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("detail").map(|d| d.as_str().map(str::to_string).unwrap_or_else(|| d.to_string())))
        .unwrap_or_else(|| body.chars().take(200).collect())
}

/// Classify an HTTP status + body.
pub fn classify(status: u16, body: &str) -> Result<(), ApiError> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let msg = detail(body);
    let lower = msg.to_ascii_lowercase();
    let quota = lower.contains("limit") || lower.contains("quota") || lower.contains("exceeded");
    Err(match status {
        429 => ApiError::Quota(msg),
        401 | 403 if quota => ApiError::Quota(msg),
        401 | 403 => ApiError::InvalidKey(msg),
        404 => ApiError::NotFound(msg),
        _ => ApiError::Other(format!("HTTP {status}: {msg}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_are_classified_for_rotation() {
        assert_eq!(classify(200, "{}"), Ok(()));
        assert_eq!(
            classify(401, r#"{"detail":"Invalid or inactive API key."}"#),
            Err(ApiError::InvalidKey("Invalid or inactive API key.".into()))
        );
        assert!(matches!(classify(429, r#"{"detail":"Daily limit reached"}"#), Err(ApiError::Quota(_))));
        assert!(matches!(classify(403, r#"{"detail":"Daily request quota exceeded"}"#), Err(ApiError::Quota(_))));
        assert!(matches!(classify(404, r#"{"detail":"Stock not found"}"#), Err(ApiError::NotFound(_))));
        assert!(matches!(classify(502, "Bad gateway"), Err(ApiError::Other(m)) if m.contains("502")));
    }

    #[test]
    fn pages_parse_with_nullable_fields() {
        let body = r#"{"data":[
            {"action_type":"bonus","subject":"Bonus 1:1","ex_date":"2024-10-28","record_date":"2024-10-28",
             "bc_start_date":null,"bc_end_date":null,"ratio_from":1,"ratio_to":1,"dividend_per_share":null,"face_value":10},
            {"action_type":"other","subject":"Demerger","ex_date":null,"record_date":"2023-07-20"}
        ],"pagination":{"page":1,"page_size":200,"total_items":2,"total_pages":1}}"#;
        let p: ActionsPage = serde_json::from_str(body).unwrap();
        assert_eq!(p.data.len(), 2);
        assert_eq!(p.data[1].effective_date(), Some("2023-07-20".parse().unwrap()));
        assert_eq!(urlencode("M&M"), "M%26M");
    }

    /// Against the live API when `CA_API_LIVE=1`: a bogus key is rejected as
    /// invalid (not a quota hit); with `BHARATSTOCK_API_KEY` set, a ticker
    /// resolves (to Reliance's ISIN) and its corporate actions page.
    #[test]
    #[ignore = "network: the BharatStock API (CA_API_LIVE=1 + a key)"]
    fn live_api_when_enabled() {
        if std::env::var("CA_API_LIVE").as_deref() != Ok("1") {
            return;
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = MarketClient::default();
        let bogus = rt.block_on(client.stock("not-a-real-key-123", "RELIANCE", Some("NSE")));
        assert!(matches!(bogus, Err(ApiError::InvalidKey(_))), "{bogus:?}");
        if let Ok(key) = std::env::var("BHARATSTOCK_API_KEY") {
            let d = rt.block_on(client.stock(&key, "RELIANCE", Some("NSE"))).unwrap();
            assert_eq!(d.isin, "INE002A01018");
            let p = rt.block_on(client.corporate_actions(&key, &d.symbol, Some("NSE"), 1)).unwrap();
            println!("{} NSE: {} actions, {} pages", d.symbol, p.data.len(), p.pagination.total_pages);
            for a in p.data.iter().take(10) {
                println!("  {:?} {} {:?} {:?}:{:?}", a.ex_date, a.action_type, a.subject, a.ratio_from, a.ratio_to);
            }
        }
    }
}
