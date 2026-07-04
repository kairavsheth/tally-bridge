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
