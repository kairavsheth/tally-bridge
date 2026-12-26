use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::models::{TallyCompany, TallyLedger, TallyMasterRef};

/// True when the connection itself failed (refused / DNS / connect timeout) —
/// Tally isn't running and the request **never left**, so re-sending it is
/// safe. A timeout *after* the request was sent is not this: a slow Tally may
/// have imported the voucher, so it must never be re-sent blindly.
fn is_unreachable(err: &Error) -> bool {
    match err {
        Error::Http(e) => e.is_connect(),
        _ => false,
    }
}

/// Whether an endpoint points at this machine — the only case where launching
/// the local Tally can bring it up.
fn is_local_endpoint(endpoint: &str) -> bool {
    let host = endpoint.trim_start_matches("http://").trim_start_matches("https://");
    let host = host.split([':', '/']).next().unwrap_or("");
    matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1")
}

/// What answers on the Tally endpoint right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Tally's HTTP server answered ("TallyPrime Server is Running").
    Tally,
    /// Something answered, but it isn't Tally (wrong port?).
    Foreign,
    /// The connection was accepted but nothing answered in time — Tally is
    /// running but busy (a dialog / long report open), or wedged.
    Busy,
    /// Nothing listens there — Tally isn't running (or its server is off).
    Down,
}

/// How [`TallyClient::ensure_running`] found Tally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// It was already answering.
    Running,
    /// It wasn't running; we launched it and it came up.
    Launched,
    /// Its process was already starting; we waited and it came up.
    Waited,
}

/// Tally's own GET reply is `<RESPONSE>TallyPrime Server is Running</RESPONSE>`
/// (ERP 9: "Tally.ERP 9 Server is Running") — anything else answering on the
/// port is not Tally.
fn looks_like_tally(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    b.contains("server is running") || b.contains("tally")
}

fn foreign_message(endpoint: &str) -> String {
    format!(
        "Something other than Tally is answering at {endpoint}. Check the port in Settings → Tally \
         connection matches Tally's (F1 › Settings › Connectivity)."
    )
}

fn busy_message() -> String {
    "Tally is running but not responding — it may be showing a message or a long report. Switch \
     to Tally, close it, and retry."
        .into()
}

pub struct TallyClient {
    http: reqwest::Client,
    endpoint: RwLock<String>,
    /// Serialises "is Tally up? launch it" so a burst of requests while Tally
    /// is down launches it once and the rest wait for it to come up.
    launch_lock: tokio::sync::Mutex<()>,
    /// The last company list seen (GUID → name), for read-path resolution and
    /// friendly errors. Writes always re-fetch.
    companies: RwLock<CompanyMemo>,
    /// The test build's write guard: `Some(set)` = only these company GUIDs
    /// (marked as test companies in that build) may be written to; every
    /// other write is refused before anything is sent. `None` = no guard (the
    /// real app). Reads are never guarded.
    write_companies: RwLock<Option<std::collections::HashSet<String>>>,
}

#[derive(Default)]
struct CompanyMemo {
    fetched: Option<Instant>,
    names: HashMap<String, String>,
    /// GUIDs loaded in Tally as of `fetched`.
    loaded: HashSet<String>,
}

impl TallyClient {
    pub const DEFAULT_ENDPOINT: &'static str = "http://localhost:9000";

    /// How long a fetched company list resolves GUIDs for *reads*.
    const READ_RESOLVE_TTL: Duration = Duration::from_secs(20);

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

    /// Where an installed Tally executable is looked for (TallyPrime first,
    /// then ERP 9) when the API is unreachable on a local endpoint.
    const TALLY_EXES: &'static [&'static str] = &[
        r"C:\Program Files\TallyPrime\tally.exe",
        r"C:\Program Files (x86)\TallyPrime\tally.exe",
        r"C:\Program Files\Tally\Tally.ERP9\tally.exe",
        r"C:\Tally.ERP9\tally.exe",
    ];

    /// How long to wait for a freshly launched Tally to start answering
    /// (a cold TallyPrime start loading companies can take a while).
    const LAUNCH_WAIT: Duration = Duration::from_secs(60);
    /// How long to wait when Tally's process is already running but not yet
    /// answering (it was just started, by us or by hand).
    const STARTING_WAIT: Duration = Duration::from_secs(20);
    /// Poll interval while waiting for Tally to come up.
    const POLL: Duration = Duration::from_millis(1000);
    /// Timeout of one liveness probe.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

    pub fn new(endpoint: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("reqwest client"),
            endpoint: RwLock::new(endpoint.to_string()),
            launch_lock: tokio::sync::Mutex::new(()),
            companies: RwLock::new(CompanyMemo::default()),
            write_companies: RwLock::new(None),
        }
    }

    /// Set (or, with `None`, lift) the test build's write guard.
    pub fn set_write_guard(&self, companies: Option<std::collections::HashSet<String>>) {
        *self.write_companies.write().unwrap_or_else(|e| e.into_inner()) = companies;
    }

    /// Refuse a write to `company_guid` the guard doesn't allow.
    pub fn check_write(&self, company_guid: &str) -> Result<()> {
        match &*self.write_companies.read().unwrap_or_else(|e| e.into_inner()) {
            Some(allowed) if !allowed.contains(company_guid) => Err(Error::Tally(
                "This is the test build: it only writes to Tally companies marked as test companies \
                 (Settings › Companies). Nothing was sent."
                    .into(),
            )),
            _ => Ok(()),
        }
    }

    pub fn set_endpoint(&self, endpoint: String) {
        *self.endpoint.write().unwrap() = endpoint;
    }

    pub fn endpoint(&self) -> String {
        self.endpoint.read().unwrap().clone()
    }

    /// POST a raw XML envelope to Tally and return the response body.
    ///
    /// If nothing answers (Tally not running — the request never left),
    /// [`ensure_running`](Self::ensure_running) launches the installed Tally on
    /// a local endpoint and waits until it really answers, then the request is
    /// retried once. A timeout after sending is reported, never retried: a
    /// write may have landed, and a re-push is the safe recovery (stable
    /// REMOTEIDs make it an ALTER, not a duplicate).
    pub async fn post_xml(&self, body: String) -> Result<String> {
        match self.send_xml(&body).await {
            Err(e) if is_unreachable(&e) => match self.ensure_running().await {
                Ok(_) => self.send_xml(&body).await,
                Err(why) => Err(Error::Tally(why)),
            },
            Err(Error::Http(e)) if e.is_timeout() => Err(Error::Tally(
                "Tally didn't answer in time. A write may still have gone through — check Tally, or \
                 simply push again (re-pushing alters the same voucher, it never duplicates)."
                    .into(),
            )),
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

    /// The installed Tally executable, if one is found (TallyPrime first).
    fn installed_tally() -> Option<&'static str> {
        Self::TALLY_EXES.iter().copied().find(|p| std::path::Path::new(p).exists())
    }

    /// Spawn the installed Tally executable, if one is found. Returns whether
    /// it was launched (no install found = nothing to wait for or retry).
    fn launch_tally() -> bool {
        let Some(exe) = Self::installed_tally() else {
            return false;
        };
        std::process::Command::new(exe).spawn().is_ok()
    }

    /// Whether a Tally process is running on this machine. `None` where we
    /// can't tell (non-Windows); used so a Tally that is still starting up
    /// (port not open yet) is waited for, never launched a second time.
    async fn tally_process_running() -> Option<bool> {
        #[cfg(windows)]
        {
            tokio::task::spawn_blocking(|| {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let out = std::process::Command::new("tasklist")
                    .args(["/FI", "IMAGENAME eq tally.exe", "/FO", "CSV", "/NH"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .ok()?;
                Some(String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("\"tally.exe\""))
            })
            .await
            .ok()
            .flatten()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// One liveness probe: a GET that must come back with Tally's own
    /// "Server is Running" reply (any HTTP answer used to count, so another
    /// program on the port looked like Tally).
    pub async fn probe(&self) -> Probe {
        match self.http.get(self.endpoint()).timeout(Self::PROBE_TIMEOUT).send().await {
            Ok(resp) => {
                let body = resp.text().await.unwrap_or_default();
                if looks_like_tally(&body) {
                    Probe::Tally
                } else {
                    Probe::Foreign
                }
            }
            Err(e) if e.is_timeout() => Probe::Busy,
            Err(_) => Probe::Down,
        }
    }

    /// True if Tally itself answers on the configured endpoint.
    pub async fn ping(&self) -> bool {
        self.probe().await == Probe::Tally
    }

    /// Make sure Tally is up, launching it if it isn't (local endpoint only,
    /// with the same installed-Tally lookup as always) and waiting until it
    /// actually answers. A Tally process that is already starting is waited
    /// for, not launched again. The error is a message for the user saying
    /// what is wrong and what to do.
    pub async fn ensure_running(&self) -> std::result::Result<Startup, String> {
        let _one_at_a_time = self.launch_lock.lock().await;
        let endpoint = self.endpoint();
        let port = endpoint.rsplit(':').next().unwrap_or("9000").trim_end_matches('/').to_string();
        match self.probe().await {
            Probe::Tally => return Ok(Startup::Running),
            Probe::Foreign => return Err(foreign_message(&endpoint)),
            Probe::Busy => return Err(busy_message()),
            Probe::Down => {}
        }
        if !is_local_endpoint(&endpoint) {
            return Err(format!(
                "Tally isn't answering at {endpoint}. Start Tally on that computer (with its \
                 connectivity set to act as a server on port {port}), or fix the address in \
                 Settings → Tally connection."
            ));
        }
        let (startup, wait) = if Self::tally_process_running().await == Some(true) {
            (Startup::Waited, Self::STARTING_WAIT)
        } else if Self::launch_tally() {
            (Startup::Launched, Self::LAUNCH_WAIT)
        } else {
            return Err(format!(
                "Tally isn't running and no installed Tally was found to start ({}). Open Tally, \
                 then retry.",
                Self::TALLY_EXES.join(", ")
            ));
        };
        let deadline = Instant::now() + wait;
        loop {
            tokio::time::sleep(Self::POLL).await;
            match self.probe().await {
                Probe::Tally => return Ok(startup),
                Probe::Foreign => return Err(foreign_message(&endpoint)),
                Probe::Busy | Probe::Down if Instant::now() < deadline => continue,
                Probe::Busy => return Err(busy_message()),
                Probe::Down => {
                    return Err(match startup {
                        Startup::Launched => format!(
                            "Tally was started but hasn't begun answering on port {port}. If it is \
                             waiting on a screen (licence, company selection), finish there. If it \
                             keeps happening, check F1 › Settings › Connectivity: Tally must act as a \
                             server (or both) on port {port}."
                        ),
                        _ => format!(
                            "Tally is running but not answering on port {port}. In Tally, check \
                             F1 › Settings › Connectivity: it must act as a server (or both) on port \
                             {port} — or set the right port in Settings → Tally connection."
                        ),
                    })
                }
            }
        }
    }

    // --- company resolution -------------------------------------------------

    /// The companies loaded in Tally (GUID + current name).
    pub async fn fetch_companies(&self) -> Result<Vec<TallyCompany>> {
        Ok(self.fetch_companies_with_books().await?.into_iter().map(|(c, _)| c).collect())
    }

    /// [`Self::fetch_companies`] with each company's books-beginning date.
    async fn fetch_companies_with_books(&self) -> Result<Vec<(TallyCompany, Option<chrono::NaiveDate>)>> {
        let response = self.post_xml(super::xml::companies_request()).await?;
        let companies = super::xml::parse_companies_with_books(&response)?;
        let plain: Vec<TallyCompany> = companies.iter().map(|(c, _)| c.clone()).collect();
        self.remember_companies(&plain);
        Ok(companies)
    }

    /// The companies loaded in Tally, without ever launching it (background
    /// status checks must not keep reopening a Tally the user closed).
    pub async fn fetch_companies_no_launch(&self) -> Result<Vec<TallyCompany>> {
        let response = self.send_xml(&super::xml::companies_request()).await?;
        let companies = super::xml::parse_companies(&response)?;
        self.remember_companies(&companies);
        Ok(companies)
    }

    fn remember_companies(&self, companies: &[TallyCompany]) {
        let mut memo = self.companies.write().unwrap();
        memo.fetched = Some(Instant::now());
        for c in companies {
            memo.names.insert(c.guid.clone(), c.name.clone());
        }
        memo.loaded = companies.iter().map(|c| c.guid.clone()).collect();
    }

    /// Seed the friendly-name memo from the DB cache (names of companies not
    /// currently loaded), so errors can name them. Never used for writes.
    pub fn seed_company_names(&self, companies: &[TallyCompany]) {
        let mut memo = self.companies.write().unwrap();
        for c in companies {
            memo.names.entry(c.guid.clone()).or_insert_with(|| c.name.clone());
        }
    }

    /// Resolve a company GUID to its **current** name, fetched live from Tally
    /// (the name is what `SVCURRENTCOMPANY` needs). Used before every write so
    /// a renamed company is still addressed correctly.
    pub async fn resolve_company(&self, guid: &str) -> Result<LiveCompany> {
        let companies = self.fetch_companies_with_books().await?;
        match companies.into_iter().find(|(c, _)| c.guid == guid) {
            Some((c, books_from)) => Ok(LiveCompany { guid: c.guid, name: c.name, books_from }),
            None => Err(self.company_not_loaded(guid)),
        }
    }

    /// Resolve a company GUID for a *read*: reuses a company list fetched in
    /// the last few seconds (a burst of reads shouldn't re-list companies every
    /// time), else fetches it live.
    async fn company_name_for_read(&self, guid: &str) -> Result<String> {
        {
            let memo = self.companies.read().unwrap();
            let fresh = memo.fetched.is_some_and(|t| t.elapsed() < Self::READ_RESOLVE_TTL);
            if fresh && memo.loaded.contains(guid) {
                if let Some(name) = memo.names.get(guid) {
                    return Ok(name.clone());
                }
            }
        }
        Ok(self.resolve_company(guid).await?.name)
    }

    fn company_not_loaded(&self, guid: &str) -> Error {
        let known = self.companies.read().unwrap().names.get(guid).cloned();
        Error::Tally(match known {
            Some(name) => format!("company \"{name}\" is not open in Tally — open it and retry"),
            None => format!("company {guid} is not open in Tally — open it and retry"),
        })
    }

    /// Live snapshot of a company's current master names keyed by GUID, fetched
    /// right before a write so every name in the request is current.
    pub async fn live_masters(&self, company_guid: &str, want: MasterSet) -> Result<LiveMasters> {
        let company = self.resolve_company(company_guid).await?;
        let ledger_list = if want.ledgers {
            self.fetch_ledgers_named(&company.name).await?
        } else {
            Vec::new()
        };
        let stock_item_list = if want.stock_items {
            self.fetch_masters_named(&company.name, MasterKind::StockItem).await?
        } else {
            Vec::new()
        };
        let godown_list = if want.godowns {
            self.fetch_masters_named(&company.name, MasterKind::Godown).await?
        } else {
            Vec::new()
        };
        Ok(LiveMasters::from_lists(company, ledger_list, stock_item_list, godown_list))
    }

    // --- reads ----------------------------------------------------------------

    async fn fetch_ledgers_named(&self, company: &str) -> Result<Vec<TallyLedger>> {
        let response = self.post_xml(super::xml::ledgers_request(company)).await?;
        super::xml::parse_ledgers(&response)
    }

    async fn fetch_masters_named(&self, company: &str, kind: MasterKind) -> Result<Vec<TallyMasterRef>> {
        let (request, tag, label) = match kind {
            MasterKind::StockItem => (super::xml::stock_items_request(company), "STOCKITEM", "stock item"),
            MasterKind::Godown => (super::xml::godowns_request(company), "GODOWN", "godown"),
            MasterKind::StockGroup => (super::xml::stock_groups_request(company), "STOCKGROUP", "stock group"),
            MasterKind::AccountGroup => (super::xml::account_groups_request(company), "GROUP", "group"),
        };
        let response = self.post_xml(request).await?;
        let items = super::xml::parse_masters(&response, tag)?;
        if items.is_empty() {
            // An empty list that is really a refusal is an error, not "none".
            if let Some(why) = super::xml::masters_reply_error(&response) {
                return Err(Error::Tally(format!("Tally sent back no {label} list for {company}: {why}")));
            }
        }
        Ok(items)
    }

    /// All ledgers for a company (caller filters to bank groups as needed).
    pub async fn fetch_ledgers(&self, company_guid: &str) -> Result<Vec<TallyLedger>> {
        let company = self.company_name_for_read(company_guid).await?;
        self.fetch_ledgers_named(&company).await
    }

    /// One ledger's closing balance at the close of `as_of` (Tally's sign:
    /// negative = debit). `None` when Tally has no such ledger / balance.
    pub async fn ledger_closing_as_of(
        &self,
        company_guid: &str,
        ledger_guid: &str,
        as_of: chrono::NaiveDate,
    ) -> Result<Option<i64>> {
        let company = self.company_name_for_read(company_guid).await?;
        let response = self.post_xml(super::xml::ledgers_request_as_of(&company, as_of)).await?;
        Ok(super::xml::parse_ledgers(&response)?
            .into_iter()
            .find(|l| l.guid == ledger_guid)
            .and_then(|l| l.closing_balance))
    }

    /// Every ledger of a company with its balance at the close of `as_of`
    /// (Tally's sign: negative = debit). Valid for balance-sheet ledgers; an
    /// income / expense head reports only that day's movement.
    pub async fn ledgers_as_of(&self, company_guid: &str, as_of: chrono::NaiveDate) -> Result<Vec<TallyLedger>> {
        let company = self.company_name_for_read(company_guid).await?;
        let response = self.post_xml(super::xml::ledgers_request_as_of(&company, as_of)).await?;
        let ledgers = super::xml::parse_ledgers(&response)?;
        // A company always has ledgers (Cash, Profit & Loss A/c): an empty
        // list is a refusal or a reply that isn't Tally's.
        if ledgers.is_empty() {
            let why = super::xml::masters_reply_error(&response).unwrap_or_else(|| "it sent no ledgers".into());
            return Err(Error::Tally(format!("the ledger list for {company} as of {}: {why}", as_of.format("%d %b %Y"))));
        }
        Ok(ledgers)
    }

    /// Account groups with Tally's IsRevenue (the reports). An empty list is
    /// an error: every company has Tally's reserved groups.
    pub async fn fetch_group_natures(&self, company_guid: &str) -> Result<Vec<super::xml::GroupNature>> {
        let company = self.company_name_for_read(company_guid).await?;
        let response = self.post_xml(super::xml::group_natures_request(&company)).await?;
        let groups = super::xml::parse_group_natures(&response)?;
        if groups.is_empty() {
            let why = super::xml::masters_reply_error(&response).unwrap_or_else(|| "it sent no groups".into());
            return Err(Error::Tally(format!("the group list for {company}: {why}")));
        }
        Ok(groups)
    }

    /// A company's vouchers dated `from ..= to` with their ledger lines (the
    /// reports). Tally may send vouchers outside the period: callers filter by
    /// date. An empty list that is really a refusal is an error.
    pub async fn fetch_vouchers(
        &self,
        company_guid: &str,
        from: chrono::NaiveDate,
        to: chrono::NaiveDate,
    ) -> Result<Vec<crate::models::TallyVoucher>> {
        let company = self.company_name_for_read(company_guid).await?;
        let response = self.post_xml(super::xml::vouchers_request(&company, from, to)).await?;
        let vouchers = super::xml::parse_vouchers(&response)?;
        if vouchers.is_empty() {
            if let Some(why) = super::xml::masters_reply_error(&response) {
                return Err(Error::Tally(format!("the voucher list for {company}: {why}")));
            }
        }
        Ok(vouchers)
    }

    /// Stock items of a company (trade import: per-trade stock item picker).
    pub async fn fetch_stock_items(&self, company_guid: &str) -> Result<Vec<TallyMasterRef>> {
        let company = self.company_name_for_read(company_guid).await?;
        self.fetch_masters_named(&company, MasterKind::StockItem).await
    }

    /// Every stock item of the live company with its batch settings
    /// (`ISBATCHWISEON` / `HASMFGDATE`) — the trade push's pre-flight.
    pub async fn fetch_stock_batch_settings(&self, company: &LiveCompany) -> Result<Vec<super::xml::StockBatchSettings>> {
        let response = self.post_xml(super::xml::stock_batch_settings_request(&company.name)).await?;
        let settings = super::xml::parse_stock_batch_settings(&response)?;
        if settings.is_empty() {
            // A refusal read as "no stock items" would silently skip the check.
            if let Some(why) = super::xml::masters_reply_error(&response) {
                return Err(Error::Tally(format!("Tally sent back no stock item batch settings for {}: {why}", company.name)));
            }
        }
        Ok(settings)
    }

    /// Godowns of a company — they represent the brokers/demat accounts the
    /// holdings sit in (trade import: per-group godown picker).
    pub async fn fetch_godowns(&self, company_guid: &str) -> Result<Vec<TallyMasterRef>> {
        let company = self.company_name_for_read(company_guid).await?;
        self.fetch_masters_named(&company, MasterKind::Godown).await
    }

    /// Batch-wise holding of every stock item of the company, per godown, as
    /// of `as_of` — the quantity / cost carried into that day, i.e. every
    /// voucher dated before it (trade push: the replay snapshot + "Tally now";
    /// corporate actions: the holding at an ex-date). The stock items come from
    /// the live masters (one `Batch` collection per item, sent in chunks).
    /// Always fetched live — never cached; names are Tally's current ones.
    pub async fn fetch_stock_holdings_live(
        &self,
        live: &LiveMasters,
        as_of: chrono::NaiveDate,
    ) -> Result<Vec<crate::models::StockBatchBalance>> {
        let items: Vec<String> = live.stock_item_list.iter().map(|m| m.name.clone()).collect();
        let mut rows = Vec::new();
        for chunk in items.chunks(200) {
            let response =
                self.post_xml(super::xml::stock_holdings_request(&live.company.name, chunk, as_of)?).await?;
            rows.extend(super::xml::parse_stock_holdings(&response)?);
        }
        Ok(rows)
    }

    /// Every stock item of a company with its NSE/BSE ticker fields (the Tally
    /// Bridge TDL's `TBNSE`/`TBBSE`). Always fetched live.
    pub async fn fetch_stock_tickers(&self, company_guid: &str) -> Result<Vec<super::xml::StockTickers>> {
        let company = self.company_name_for_read(company_guid).await?;
        let response = self.post_xml(super::xml::stock_tickers_request(&company)).await?;
        super::xml::parse_stock_tickers(&response)
    }

    /// Stock groups of a company (the new-stock-item group picker).
    pub async fn fetch_stock_groups(&self, company_guid: &str) -> Result<Vec<TallyMasterRef>> {
        let company = self.company_name_for_read(company_guid).await?;
        self.fetch_masters_named(&company, MasterKind::StockGroup).await
    }

    /// Account groups of a company with their parents (group roles cover
    /// subgroups through this tree).
    pub async fn fetch_account_groups(&self, company_guid: &str) -> Result<Vec<TallyMasterRef>> {
        let company = self.company_name_for_read(company_guid).await?;
        self.fetch_masters_named(&company, MasterKind::AccountGroup).await
    }

    // --- writes (names always resolved live) --------------------------------

    /// Create a stock item (the user's investment-item shape + tickers). The
    /// company is resolved live; `group` is a stock-group name the user just
    /// picked from a live list, and `name` is the new item's own name.
    pub async fn create_stock_item(&self, company_guid: &str, name: &str, group: &str, nse: &str, bse: &str) -> Result<()> {
        self.check_write(company_guid)?;
        let company = self.resolve_company(company_guid).await?;
        let envelope = super::xml::create_stock_item_envelope(&company.name, name, group, nse, bse);
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }

    /// Write a stock item's NSE/BSE ticker fields (blank clears one). The
    /// company and stock item names are re-fetched live by GUID first.
    pub async fn set_stock_tickers(&self, company_guid: &str, stock_item_guid: &str, nse: &str, bse: &str) -> Result<()> {
        self.check_write(company_guid)?;
        let live = self.live_masters(company_guid, MasterSet::STOCK_ITEMS).await?;
        let stock_item = live.stock_item(stock_item_guid)?;
        let envelope = super::xml::alter_stock_tickers_envelope(&live.company.name, stock_item, nse, bse);
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }

    /// Post one voucher `<TALLYMESSAGE>` to a live-resolved company and return
    /// the **raw** response body, so the caller can both log it and parse it
    /// for errors. The message must have been rendered with names from a
    /// [`LiveMasters`] snapshot. One voucher per envelope keeps per-entry
    /// acknowledgment isolated.
    pub async fn push_voucher(&self, company: &LiveCompany, tally_message: &str) -> Result<String> {
        self.check_write(&company.guid)?;
        let envelope = super::xml::import_vouchers_envelope(&company.name, tally_message);
        self.post_xml(envelope).await
    }

    /// Set (or, with `None`, clear) an add-on card ledger's PARENTCARDLEDGER
    /// UDF to the parent card ledger's **GUID**. The ledger's company and
    /// current name are re-fetched live first.
    pub async fn alter_ledger_parent_card(&self, company_guid: &str, ledger_guid: &str, parent: Option<&str>) -> Result<()> {
        self.check_write(company_guid)?;
        let live = self.live_masters(company_guid, MasterSet::LEDGERS).await?;
        let ledger_name = live.ledger(ledger_guid)?;
        let envelope = super::xml::alter_ledger_parent_card_envelope(
            &live.company.name,
            ledger_name,
            ledger_guid,
            parent.unwrap_or(""),
        );
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }

    /// Set (or, with `None`, clear) a ledger's LINKEDCOMPANY/LINKEDLEDGER UDFs
    /// to the linked company's and ledger's **GUIDs** (rename-proof). The
    /// ledger's own company and current name are re-fetched live first.
    pub async fn alter_ledger_link(
        &self,
        company_guid: &str,
        ledger_guid: &str,
        linked: Option<(&str, &str)>,
    ) -> Result<()> {
        self.check_write(company_guid)?;
        let live = self.live_masters(company_guid, MasterSet::LEDGERS).await?;
        let ledger_name = live.ledger(ledger_guid)?;
        let (linked_company_guid, linked_ledger_guid) = linked.unwrap_or(("", ""));
        let envelope = super::xml::alter_ledger_link_envelope(
            &live.company.name,
            ledger_name,
            ledger_guid,
            linked_company_guid,
            linked_ledger_guid,
        );
        let response = self.post_xml(envelope).await?;
        super::xml::parse_import_response(&response)
    }
}

#[derive(Clone, Copy)]
enum MasterKind {
    StockItem,
    Godown,
    StockGroup,
    AccountGroup,
}

/// Which master lists [`TallyClient::live_masters`] fetches.
#[derive(Debug, Clone, Copy, Default)]
pub struct MasterSet {
    pub ledgers: bool,
    pub stock_items: bool,
    pub godowns: bool,
}

impl MasterSet {
    pub const LEDGERS: MasterSet = MasterSet { ledgers: true, stock_items: false, godowns: false };
    pub const STOCK_ITEMS: MasterSet = MasterSet { ledgers: false, stock_items: true, godowns: false };
    pub const ALL: MasterSet = MasterSet { ledgers: true, stock_items: true, godowns: true };
}

/// A company as Tally names it right now.
#[derive(Debug, Clone, Default)]
pub struct LiveCompany {
    pub guid: String,
    pub name: String,
    /// The company's books-beginning date: Tally refuses a voucher dated
    /// before it, so every push checks its dates against this first. `None`
    /// when Tally didn't report it (then nothing is checked).
    pub books_from: Option<chrono::NaiveDate>,
}

impl LiveCompany {
    /// Why a voucher dated `date` can't go into this company, if it can't:
    /// it's dated before the books begin.
    pub fn date_problem(&self, date: chrono::NaiveDate) -> Option<String> {
        let from = self.books_from?;
        (date < from).then(|| {
            format!(
                "dated {}, before the books of \"{}\" begin in Tally ({}) — Tally won't accept it; \
                 change the books-beginning date in Tally or leave this voucher out",
                date.format("%-d %b %Y"),
                self.name,
                from.format("%-d %b %Y")
            )
        })
    }
}

/// Current names of a company's masters, fetched live — the only source of
/// names for anything written to Tally.
#[derive(Debug, Clone, Default)]
pub struct LiveMasters {
    pub company: LiveCompany,
    pub ledger_list: Vec<TallyLedger>,
    pub stock_item_list: Vec<TallyMasterRef>,
    pub godown_list: Vec<TallyMasterRef>,
    ledgers: HashMap<String, String>,
    stock_items: HashMap<String, String>,
    godowns: HashMap<String, String>,
}

impl LiveMasters {
    /// Build from already-fetched lists.
    pub fn from_lists(
        company: LiveCompany,
        ledger_list: Vec<TallyLedger>,
        stock_item_list: Vec<TallyMasterRef>,
        godown_list: Vec<TallyMasterRef>,
    ) -> Self {
        let ledgers = ledger_list.iter().map(|l| (l.guid.clone(), l.name.clone())).collect();
        let stock_items = stock_item_list.iter().map(|m| (m.guid.clone(), m.name.clone())).collect();
        let godowns = godown_list.iter().map(|m| (m.guid.clone(), m.name.clone())).collect();
        LiveMasters { company, ledger_list, stock_item_list, godown_list, ledgers, stock_items, godowns }
    }

    fn missing(&self, what: &str, guid: &str) -> Error {
        Error::Tally(format!(
            "a {what} ({guid}) no longer exists in \"{}\" in Tally — it was deleted or re-created; reassign it",
            self.company.name
        ))
    }

    /// Current name of a ledger by GUID (error if it is gone from Tally).
    pub fn ledger(&self, guid: &str) -> Result<&str> {
        self.ledgers.get(guid).map(String::as_str).ok_or_else(|| self.missing("ledger", guid))
    }

    /// Current name of a stock item by GUID.
    pub fn stock_item(&self, guid: &str) -> Result<&str> {
        self.stock_items.get(guid).map(String::as_str).ok_or_else(|| self.missing("stock item", guid))
    }

    /// Current name of a godown by GUID.
    pub fn godown(&self, guid: &str) -> Result<&str> {
        self.godowns.get(guid).map(String::as_str).ok_or_else(|| self.missing("godown", guid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_write_guard_allows_only_test_companies() {
        let c = TallyClient::new("http://127.0.0.1:9");
        // No guard (the real app): every company may be written.
        assert!(c.check_write("A").is_ok());
        c.set_write_guard(Some(["T".to_string()].into_iter().collect()));
        assert!(c.check_write("T").is_ok());
        assert!(c.check_write("A").unwrap_err().to_string().contains("test build"));
        // An empty set (nothing marked yet) refuses every write.
        c.set_write_guard(Some(Default::default()));
        assert!(c.check_write("T").is_err());
    }

    /// Every write method refuses a non-test company before anything is sent
    /// (the endpoint here answers nothing; a sent request would be a network
    /// error, not the guard's message).
    #[tokio::test]
    async fn guarded_writes_send_nothing() {
        let c = TallyClient::new("http://127.0.0.1:9");
        c.set_write_guard(Some(Default::default()));
        let live = LiveCompany { guid: "A".into(), name: "A".into(), books_from: None };
        let errs = [
            c.push_voucher(&live, "<TALLYMESSAGE/>").await.unwrap_err(),
            c.create_stock_item("A", "X", "Shares", "X", "").await.unwrap_err(),
            c.set_stock_tickers("A", "S", "X", "").await.unwrap_err(),
            c.alter_ledger_parent_card("A", "L", None).await.unwrap_err(),
            c.alter_ledger_link("A", "L", None).await.unwrap_err(),
        ];
        for e in errs {
            assert!(e.to_string().contains("test build"), "{e}");
        }
    }

    /// Live check of `ledger_closing_as_of` against a running Tally, when
    /// TALLY_LIVE_TRUTH names a JSON of hand-computed balances (opening + every
    /// voucher line dated on/before the day, per ledger) and TALLY_LIVE_COMPANY
    /// the company GUID. Every calendar day across the ledger's activity (and a
    /// few either side) must match to the paisa. Balance-sheet ledgers only
    /// (`TALLY_LIVE_LEDGER`, default a Bank-OD card ledger of the Dummy company):
    /// an income/expense ledger reports just the day's movement.
    #[tokio::test]
    #[ignore = "live Tally (TALLY_LIVE_TRUTH + TALLY_LIVE_COMPANY)"]
    async fn live_ledger_closing_as_of() {
        let (Ok(truth), Ok(company)) = (std::env::var("TALLY_LIVE_TRUTH"), std::env::var("TALLY_LIVE_COMPANY")) else {
            return;
        };
        let ledger = std::env::var("TALLY_LIVE_LEDGER").unwrap_or_else(|_| "CC - Rupay Card (4250)".into());
        let truth: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(truth).unwrap()).unwrap();
        let t = &truth[&ledger];
        let guid = t["guid"].as_str().unwrap();
        let paise = |s: &str| crate::tally::xml::parse_amount(s).unwrap();
        let opening = paise(t["opening"].as_str().unwrap());
        let by_day: Vec<(chrono::NaiveDate, i64)> = t["by_day"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(d, v)| (chrono::NaiveDate::parse_from_str(d, "%Y%m%d").unwrap(), paise(v.as_str().unwrap())))
            .collect();
        let first = by_day.iter().map(|x| x.0).min().unwrap();
        let last = by_day.iter().map(|x| x.0).max().unwrap();
        let client = TallyClient::new(TallyClient::DEFAULT_ENDPOINT);
        let (mut day, end) = (first - chrono::Duration::days(3), last + chrono::Duration::days(5));
        let (mut checked, mut bad) = (0, Vec::new());
        while day <= end {
            // Expected = balance after the latest activity day on/before `day`.
            let expected = by_day.iter().filter(|x| x.0 <= day).max_by_key(|x| x.0).map_or(opening, |x| x.1);
            let got = client.ledger_closing_as_of(&company, guid, day).await.unwrap();
            checked += 1;
            if got != Some(expected) {
                bad.push(format!("{day}: Tally {got:?}, expected {expected}"));
            }
            day = day.succ_opt().unwrap();
        }
        println!("{ledger}: checked {checked} days ({first} .. {last} ± margin), {} mismatches", bad.len());
        assert!(bad.is_empty(), "{}", bad.join("
"));
    }

    #[test]
    fn recognises_tallys_own_reply() {
        assert!(looks_like_tally("<RESPONSE>TallyPrime Server is Running</RESPONSE>"));
        assert!(looks_like_tally("<RESPONSE>Tally.ERP 9 Server is Running</RESPONSE>"));
        assert!(!looks_like_tally("<html><body>It works!</body></html>"));
        assert!(!looks_like_tally(""));
    }

    /// Serve one canned HTTP body on a free local port; returns the endpoint.
    async fn serve(body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    /// A refused batch-settings request is an error (the push then warns),
    /// never an empty list that would silently skip the check.
    #[tokio::test]
    async fn a_refused_batch_settings_request_is_an_error() {
        let co = LiveCompany { guid: "c1".into(), name: "Demo Rita Desai".into(), ..Default::default() };
        let refused = TallyClient::new(&serve("<RESPONSE>Unknown Request, cannot be processed</RESPONSE>").await);
        let e = refused.fetch_stock_batch_settings(&co).await.unwrap_err().to_string();
        assert!(e.contains("Unknown Request"), "{e}");
        let empty = TallyClient::new(&serve("<ENVELOPE><BODY><DATA><COLLECTION></COLLECTION></DATA></BODY></ENVELOPE>").await);
        assert!(empty.fetch_stock_batch_settings(&co).await.unwrap().is_empty());
    }

    /// A probe tells Tally from another program on the port and from nothing.
    #[tokio::test]
    async fn probe_tells_tally_from_anything_else() {
        let tally = TallyClient::new(&serve("<RESPONSE>TallyPrime Server is Running</RESPONSE>").await);
        assert_eq!(tally.probe().await, Probe::Tally);
        assert_eq!(tally.ensure_running().await, Ok(Startup::Running));

        let other = TallyClient::new(&serve("<html>It works!</html>").await);
        assert_eq!(other.probe().await, Probe::Foreign);
        assert!(other.ensure_running().await.unwrap_err().contains("other than Tally"));

        // A port nobody listens on (bind, read the port, drop the listener).
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let down = TallyClient::new(&format!("http://127.0.0.1:{port}"));
        assert_eq!(down.probe().await, Probe::Down);
    }

    #[test]
    fn a_voucher_before_the_books_begin_is_refused() {
        let d = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let c = LiveCompany { guid: "c1".into(), name: "Demo Rita Desai".into(), books_from: Some(d("2024-04-01")) };
        let why = c.date_problem(d("2024-03-31")).unwrap();
        assert!(why.contains("dated 31 Mar 2024, before the books of \"Demo Rita Desai\" begin in Tally (1 Apr 2024)"), "{why}");
        assert_eq!(c.date_problem(d("2024-04-01")), None);
        assert_eq!(LiveCompany { books_from: None, ..c }.date_problem(d("2000-01-01")), None);
    }

    #[test]
    fn only_local_endpoints_auto_launch() {
        assert!(is_local_endpoint("http://localhost:9000"));
        assert!(is_local_endpoint("http://127.0.0.1:9000"));
        assert!(!is_local_endpoint("http://192.168.1.20:9000"));
        assert!(!is_local_endpoint("http://tally-server:9000"));
    }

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

    #[test]
    fn live_masters_resolve_current_names_by_guid() {
        let live = LiveMasters::from_lists(
            LiveCompany { guid: "c1".into(), name: "Acme (renamed)".into(), ..Default::default() },
            vec![TallyLedger { guid: "c1-1".into(), name: "HDFC Bank (new)".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c1-2".into(), name: "SBI Ltd.".into(), ..Default::default() }],
            vec![TallyMasterRef { guid: "c1-3".into(), name: "Zerodha".into(), ..Default::default() }],
        );
        assert_eq!(live.ledger("c1-1").unwrap(), "HDFC Bank (new)");
        assert_eq!(live.stock_item("c1-2").unwrap(), "SBI Ltd.");
        assert_eq!(live.godown("c1-3").unwrap(), "Zerodha");
        let err = live.ledger("gone").unwrap_err().to_string();
        assert!(err.contains("Acme (renamed)"), "{err}");
    }
}
