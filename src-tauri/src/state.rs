use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use crate::tally::TallyClient;

/// Shared application state, managed by Tauri and injected into commands
/// via `tauri::State<'_, AppState>`.
pub struct AppState {
    /// Encrypted database connection. `None` until the user authenticates
    /// (the passkey ceremony releases the SQLCipher key and opens the DB).
    pub db: Arc<Mutex<Option<rusqlite::Connection>>>,
    /// Mobile-sync listener (runs locked or unlocked; see `sync`).
    pub sync: crate::sync::SyncHandle,
    /// Unwrapped master key, kept only while unlocked so additional
    /// authenticators can be enrolled (wrapping a new copy needs the
    /// plaintext key). Zeroized when dropped on lock.
    pub master: Mutex<Option<Zeroizing<[u8; 32]>>>,
    pub tally: TallyClient,
    /// The last trade-import preview's parsed files, keyed by file hash —
    /// confirming imports these (never data sent back by the frontend).
    pub pending_trade_files: Mutex<HashMap<String, PendingTradeFile>>,
    /// The corporate-actions market-data API (BharatStock) — BSE-only stocks.
    pub market: crate::corporate_actions::api::MarketClient,
    /// NSE's public corporate-actions feed — every NSE-listed stock.
    pub nse: crate::corporate_actions::nse::NseClient,
    /// A corporate-actions fetch is in progress (one at a time).
    pub ca_fetch_running: AtomicBool,
    /// NSE/BSE security lists (ISIN ↔ tickers), downloaded at most once a day.
    pub listings: Mutex<Option<(chrono::NaiveDate, std::sync::Arc<crate::corporate_actions::listings::ListingIndex>)>>,
}

/// A previewed trade file awaiting confirmation.
pub struct PendingTradeFile {
    pub file: crate::db::trades::NewTradeFile,
    /// Parsed and reconciled — files with an error can't be imported.
    pub importable: bool,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            db: Arc::new(Mutex::new(None)),
            sync: crate::sync::SyncHandle::default(),
            master: Mutex::new(None),
            tally: TallyClient::new(TallyClient::DEFAULT_ENDPOINT),
            pending_trade_files: Mutex::new(HashMap::new()),
            market: crate::corporate_actions::api::MarketClient::default(),
            nse: crate::corporate_actions::nse::NseClient::default(),
            ca_fetch_running: AtomicBool::new(false),
            listings: Mutex::new(None),
        }
    }
}
