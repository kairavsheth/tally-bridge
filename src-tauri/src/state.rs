use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::tally::TallyClient;

/// Shared application state, managed by Tauri and injected into commands
/// via `tauri::State<'_, AppState>`.
pub struct AppState {
    /// Encrypted database connection. `None` until the user authenticates
    /// (the passkey ceremony releases the SQLCipher key and opens the DB).
    pub db: Mutex<Option<rusqlite::Connection>>,
    /// Unwrapped master key, kept only while unlocked so additional
    /// authenticators can be enrolled (wrapping a new copy needs the
    /// plaintext key). Zeroized when dropped on lock.
    pub master: Mutex<Option<Zeroizing<[u8; 32]>>>,
    pub tally: TallyClient,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            db: Mutex::new(None),
            master: Mutex::new(None),
            tally: TallyClient::new(TallyClient::DEFAULT_ENDPOINT),
        }
    }
}
