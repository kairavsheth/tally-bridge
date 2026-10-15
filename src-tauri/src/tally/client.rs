use std::sync::RwLock;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::models::{TallyCompany, TallyLedger, TallyMasterRef};

/// True when the error means nothing answered the endpoint (connection
/// refused / DNS / connect timeout) — i.e. Tally isn't running — as opposed
/// to Tally being up but rejecting the request.
fn is_unreachable(err: &Error) -> bool {
    match err {
        Error::Http(e) => e.is_connect() || e.is_timeout(),
        _ => false,
    }
}

pub struct TallyClient {
    http: reqwest::Client,
    endpoint: RwLock<String>,
}

impl TallyClient {
    pub const DEFAULT_ENDPOINT: &'static str = "http://localhost:9000";

    /// Settings keys holding the configurable Tally host and port.
    pub const HOST_SETTING_KEY: &'static str = "tally.host";
    pub const PORT_SETTING_KEY: &'static str = "tally.port";

    /// Defaults applied when the host/port settings are unset or blank —
    /// Tally Prime / ERP 9 listens here out of the box.
    pub const DEFAULT_HOST: &'static str = "localhost";
    pub const DEFAULT_PORT: &'static str = "9000";

    /// Build the HTTP endpoint from a host and port, falling back to the
    /// defaults for either when blank. The port field also accepts a full
    /// `host:port` or URL pasted in for convenience.
    pub fn build_endpoint(host: &str, port: &str) -> String {
        let host = host.trim();
        let host = if host.is_empty() { Self::DEFAULT_HOST } else { host };
        // Strip any scheme the user may have pasted into the host field.
        let host = host.strip_prefix("http://").or_else(|| host.strip_prefix("https://")).unwrap_or(host);
        let host = host.trim_end_matches('/');
        let port = port.trim();
        let port = if port.is_empty() { Self::DEFAULT_PORT } else { port };
        format!("http://{host}:{port}")
    }

    /// Installed Tally executable to launch when the API is unreachable.
    const TALLY_EXE: &'static str = r"C:\Program Files\Tally\Tally.ERP9\tally.exe";

    /// How long to wait for Tally to come up after launching it.
    const LAUNCH_WAIT: Duration = Duration::from_secs(5);

    pub fn new(endpoint: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("reqwest client"),
            endpoint: RwLock::new(endpoint.to_string()),
        }
    }

    pub fn set_endpoint(&self, endpoint: String) {
        *self.endpoint.write().unwrap() = endpoint;
    }

    fn endpoint(&self) -> String {
        self.endpoint.read().unwrap().clone()
    }

    /// POST a raw XML envelope to Tally and return the response body.
    ///
    /// If the API is unreachable (Tally not running), launch the installed
    /// Tally executable, wait for it to come up, and retry the request once.
    pub async fn post_xml(&self, body: String) -> Result<String> {
        match self.send_xml(&body).await {
            Err(e) if is_unreachable(&e) => {
                Self::launch_tally();
                tokio::time::sleep(Self::LAUNCH_WAIT).await;
                self.send_xml(&body).await
            }
            other => other,
        }
    }

    /// Single POST attempt against the configured endpoint.
    async fn send_xml(&self, body: &str) -> Result<String> {
        let resp = self
            .http
            .post(self.endpoint())
            .header("Content-Type", "text/xml; charset=utf-8")
            .body(body.to_string())
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(Error::Tally(format!("HTTP {}", resp.status())));
        }
        Ok(resp.text().await?)
    }

    /// Spawn the installed Tally executable. Best-effort: failures (already
    /// running, missing install, non-Windows host) are ignored — the retry
    /// will surface a real error if Tally still isn't answering.
    fn launch_tally() {
        let _ = std::process::Command::new(Self::TALLY_EXE).spawn();
    }

    /// True if something Tally-shaped answers on the configured endpoint.
    pub async fn ping(&self) -> bool {
        self.http
            .get(self.endpoint())
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok()
    }

    pub async fn fetch_companies(&self) -> Result<Vec<TallyCompany>> {
        let response = self.post_xml(super::xml::companies_request()).await?;
        super::xml::parse_companies(&response)
    }

    /// All ledgers for a company (caller filters to bank groups as needed).
    pub async fn fetch_ledgers(&self, company: &str) -> Result<Vec<TallyLedger>> {
        let response = self.post_xml(super::xml::ledgers_request(company)).await?;
        super::xml::parse_ledgers(&response)
    }

    /// Stock items of a company (trade import: per-trade stock item picker).
    pub async fn fetch_stock_items(&self, company: &str) -> Result<Vec<TallyMasterRef>> {
        let response = self.post_xml(super::xml::stock_items_request(company)).await?;
        super::xml::parse_masters(&response, "STOCKITEM")
    }

    /// Godowns of a company — they represent the brokers/demat accounts the
    /// holdings sit in (trade import: per-group godown picker).
    pub async fn fetch_godowns(&self, company: &str) -> Result<Vec<TallyMasterRef>> {
        let response = self.post_xml(super::xml::godowns_request(company)).await?;
        super::xml::parse_masters(&response, "GODOWN")
    }

    /// Batch-wise closing stock of every stock item, company-wide, as of
    /// `as_of` (trade push: FIFO source + the Stock Summary baseline). Always
    /// fetched live — never cached.
    pub async fn fetch_stock_holdings(
        &self,
        company: &str,
        as_of: chrono::NaiveDate,
    ) -> Result<Vec<crate::models::StockBatchBalance>> {
        let response =
            self.post_xml(super::xml::stock_holdings_request(company, as_of)).await?;
        super::xml::parse_stock_holdings(&response)
    }

    /// Every stock item of a company with its NSE/BSE ticker fields (the Tally
    /// Bridge TDL's `TBNSE`/`TBBSE`). Always fetched live.
    pub async fn fetch_stock_tickers(&self, company: &str) -> Result<Vec<super::xml::StockTickers>> {
        let response = self.post_xml(super::xml::stock_tickers_request(company)).await?;
        super::xml::parse_stock_tickers(&response)
    }

    /// Stock groups of a company (the new-stock-item group picker).
    pub async fn fetch_stock_groups(&self, company: &str) -> Result<Vec<TallyMasterRef>> {
        let response = self.post_xml(super::xml::stock_groups_request(company)).await?;
        super::xml::parse_masters(&response, "STOCKGROUP")
    }

    /// Account groups of a company with their parents (group roles cover
    /// subgroups through this tree).
    pub async fn fetch_account_groups(&self, company: &str) -> Result<Vec<TallyMasterRef>> {
        let response = self.post_xml(super::xml::account_groups_request(company)).await?;
        super::xml::parse_masters(&response, "GROUP")
    }

    /// Create a stock item (the user's investment-item shape + tickers).
    pub async fn create_stock_item(&self, company: &str, name: &str, group: &str, nse: &str, bse: &str) -> Result<()> {
        let envelope = super::xml::create_stock_item_envelope(company, name, group, nse, bse);
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }

    /// Write a stock item's NSE/BSE ticker fields (blank clears one).
    pub async fn set_stock_tickers(&self, company: &str, stock_item: &str, nse: &str, bse: &str) -> Result<()> {
        let envelope = super::xml::alter_stock_tickers_envelope(company, stock_item, nse, bse);
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }

    /// Post one voucher `<TALLYMESSAGE>` to a company and return the **raw**
    /// response body, so the caller can both log it and parse it for errors.
    /// One voucher per envelope keeps per-entry acknowledgment isolated.
    pub async fn push_voucher(&self, company: &str, tally_message: &str) -> Result<String> {
        let envelope = super::xml::import_vouchers_envelope(company, tally_message);
        self.post_xml(envelope).await
    }

    /// Push LINKEDCOMPANY/LINKEDLEDGER onto a single ledger (set them, or
    /// pass empty strings to clear/unlink). `company` is the ledger's own
    /// company — the request runs with that company set current.
    pub async fn alter_ledger_link(
        &self,
        company: &str,
        ledger_name: &str,
        ledger_guid: &str,
        linked_company: &str,
        linked_ledger: &str,
    ) -> Result<()> {
        let envelope = super::xml::alter_ledger_link_envelope(
            company,
            ledger_name,
            ledger_guid,
            linked_company,
            linked_ledger,
        );
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }
}

#[cfg(test)]
mod tests {
    use super::TallyClient;

    #[test]
    fn build_endpoint_applies_defaults_and_strips_scheme() {
        // Both blank -> the default localhost:9000.
        assert_eq!(TallyClient::build_endpoint("", ""), "http://localhost:9000");
        // A custom host/port is used verbatim.
        assert_eq!(
            TallyClient::build_endpoint("192.168.1.5", "9002"),
            "http://192.168.1.5:9002"
        );
        // Whitespace is trimmed and only one side may fall back.
        assert_eq!(
            TallyClient::build_endpoint("  tally.local ", ""),
            "http://tally.local:9000"
        );
        // A pasted scheme / trailing slash on the host is stripped.
        assert_eq!(
            TallyClient::build_endpoint("http://desktop/", "9000"),
            "http://desktop:9000"
        );
    }
}
