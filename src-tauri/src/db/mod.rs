//! Encrypted local storage.
//!
//! SQLite via SQLCipher (the `bundled-sqlcipher` rusqlite feature compiles
//! it in, so there is no system dependency). The database file is useless
//! without the key, which will be derived from the user's passkey — see
//! `crate::auth`.

pub mod cache;
pub mod card_fees;
pub mod card_refunds;
pub mod corporate_actions;
pub mod bank_classify;
pub mod daybook;
pub mod intercompany;
pub mod ipo;
pub mod offmarket;
pub mod learn;
pub mod mobile;
pub mod mobile_match;
pub mod reports;
mod migrations;
pub mod split;
pub mod splitwise;
pub mod store;
pub mod trades;
pub mod undo;

use std::path::Path;

use rusqlite::Connection;

use crate::error::Result;

/// Open (or create) the encrypted database and bring the schema up to date.
///
/// `key` is the raw 32-byte SQLCipher key derived by `crate::auth`. It is
/// passed as a hex key so SQLCipher skips its own KDF (we already did one).
pub fn open_encrypted(path: &Path, key: &[u8; 32]) -> Result<Connection> {
    let conn = Connection::open(path)?;

    let hex_key: String = key.iter().map(|b| format!("{b:02x}")).collect();
    conn.pragma_update(None, "key", format!("x'{hex_key}'"))?;

    // Sensible defaults for a local single-user desktop app.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;

    migrations::apply(&conn)?;
    // Derive every cached master's roles/flags from the current group-role
    // settings (cheap).
    cache::reclassify(&conn, None)?;
    // The Daybook's Ctrl+Z journal (TEMP, per connection).
    undo::install(&conn)?;
    Ok(conn)
}

/// Open an unencrypted in-memory database (tests only).
#[cfg(test)]
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    migrations::apply(&conn)?;
    undo::install(&conn)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_roundtrip_and_wrong_key_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let key = [42u8; 32];
        {
            let conn = open_encrypted(&path, &key).unwrap();
            conn.execute("INSERT INTO settings (key, value) VALUES ('a','b')", []).unwrap();
        }
        let conn = open_encrypted(&path, &key).unwrap();
        let v: String = conn
            .query_row("SELECT value FROM settings WHERE key='a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, "b");
        drop(conn);

        assert!(open_encrypted(&path, &[7u8; 32]).is_err(), "wrong key must not open the db");
    }
}
