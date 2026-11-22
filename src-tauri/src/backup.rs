//! Whole-app data management: **back up**, **restore with the recovery
//! code**, and **delete all data** (Settings › Data).
//!
//! Everything Tally Bridge keeps lives in the app data dir:
//! the SQLCipher database (`tally-bridge.db` + its WAL/SHM), the key vault
//! (`vault.json`), the INSECURE dev secret (`device.secret`), and the mobile
//! sync files (`sync_identity.json`, `sync_spool.bin`).
//!
//! **Backup file** (`*.tbbackup`): JSON `{ format, version, createdAt,
//! appVersion, vault, databaseBase64 }` — the vault as text and the
//! (still encrypted) database bytes. It is safe to keep anywhere: without the
//! recovery code (or an enrolled authenticator) it opens nothing. Device
//! files are left out on purpose: the sync identity's TLS key is bound to
//! this machine (DPAPI on Windows), and phones pin it.
//!
//! **Restore** proves the recovery code against the backup's vault and opens
//! the backup's database with the unwrapped key *before* any current file is
//! touched; only then are the current files moved aside (into
//! `before-restore-<timestamp>/`, still encrypted) and the backup installed.
//! The caller then re-binds this device's local key (`auth::rebind_local_device`)
//! so the next unlock needs no recovery code.
//!
//! **Delete all** removes every file above (and old `before-restore-*`
//! folders); the app returns to first-run setup. Irreversible — the UI makes
//! the user type [`DELETE_PHRASE`] and the backend checks it again.

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::{auth, db, sync};

pub const DB_FILE: &str = "tally-bridge.db";
pub const BACKUP_FORMAT: &str = "tally-bridge-backup";
pub const BACKUP_VERSION: u32 = 1;
pub const BACKUP_EXTENSION: &str = "tbbackup";
/// What the user must type to delete all data.
pub const DELETE_PHRASE: &str = "DELETE ALL DATA";

const STAGED_DB: &str = "tally-bridge.db.restoring";
const BEFORE_RESTORE_PREFIX: &str = "before-restore-";

/// The SQLite sidecar files of a database path (`-wal`, `-shm`).
fn sidecars(db: &Path) -> [PathBuf; 2] {
    let s = db.as_os_str().to_string_lossy();
    [PathBuf::from(format!("{s}-wal")), PathBuf::from(format!("{s}-shm"))]
}

/// Every file Tally Bridge keeps in its data dir (some may not exist).
fn data_files(dir: &Path) -> Vec<PathBuf> {
    let db = dir.join(DB_FILE);
    let staged = dir.join(STAGED_DB);
    let mut v = vec![db.clone()];
    v.extend(sidecars(&db));
    v.push(staged.clone());
    v.extend(sidecars(&staged));
    for name in [
        auth::VAULT_FILE,
        "vault.json.tmp",
        auth::DEV_SECRET_FILE,
        sync::identity::IDENTITY_FILE,
        "sync_identity.json.tmp",
        sync::spool::SPOOL_FILE,
    ] {
        v.push(dir.join(name));
    }
    v
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupFile {
    format: String,
    version: u32,
    created_at: String,
    #[serde(default)]
    app_version: String,
    /// `vault.json` as text.
    vault: String,
    /// The SQLCipher database file, still encrypted.
    database_base64: String,
}

/// A parsed backup file.
pub struct Backup {
    pub created_at: String,
    pub vault_json: String,
    pub database: Vec<u8>,
}

/// Write a backup of the open database (`conn`, whose mutex the caller
/// holds — so nothing writes meanwhile) and the vault to `out`. Returns the
/// file size in bytes.
pub fn write_backup(dir: &Path, conn: &Connection, out: &Path) -> Result<u64> {
    // Fold the WAL into the main file so the file alone is the whole database.
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    let database = std::fs::read(dir.join(DB_FILE))?;
    let file = BackupFile {
        format: BACKUP_FORMAT.into(),
        version: BACKUP_VERSION,
        created_at: chrono::Utc::now().to_rfc3339(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        vault: auth::vault_json(dir)?,
        database_base64: B64.encode(&database),
    };
    let raw = serde_json::to_vec(&file).map_err(|e| Error::InvalidInput(format!("backup: {e}")))?;
    let tmp = out.with_extension(format!("{BACKUP_EXTENSION}.tmp"));
    std::fs::write(&tmp, &raw)?;
    std::fs::rename(&tmp, out)?;
    Ok(raw.len() as u64)
}

/// Read and validate a backup file (does not check the recovery code).
pub fn read_backup(path: &Path) -> Result<Backup> {
    let raw = std::fs::read(path)?;
    let f: BackupFile = serde_json::from_slice(&raw)
        .map_err(|_| Error::InvalidInput("that file is not a Tally Bridge backup".into()))?;
    if f.format != BACKUP_FORMAT {
        return Err(Error::InvalidInput("that file is not a Tally Bridge backup".into()));
    }
    if f.version > BACKUP_VERSION {
        return Err(Error::InvalidInput(
            "this backup was made by a newer version of Tally Bridge — update the app first".into(),
        ));
    }
    let database = B64
        .decode(f.database_base64.as_bytes())
        .map_err(|_| Error::InvalidInput("the backup is damaged (database)".into()))?;
    if database.is_empty() {
        return Err(Error::InvalidInput("the backup is damaged (empty database)".into()));
    }
    Ok(Backup { created_at: f.created_at, vault_json: f.vault, database })
}

/// Remove a staged restore and its sidecars (best effort).
fn discard_staged(dir: &Path) {
    let staged = dir.join(STAGED_DB);
    let _ = std::fs::remove_file(&staged);
    for s in sidecars(&staged) {
        let _ = std::fs::remove_file(s);
    }
}

/// Step 1 of a restore — touches no current file: unwrap the backup's master
/// key with the recovery code, write the backup's database next to the
/// current one and prove it opens (migrating it to this app version).
pub fn stage_restore(dir: &Path, backup: &Backup, recovery_code: &str) -> Result<Zeroizing<[u8; 32]>> {
    let master = auth::master_from_vault_json(&backup.vault_json, recovery_code)?;
    discard_staged(dir);
    let staged = dir.join(STAGED_DB);
    std::fs::write(&staged, &backup.database)?;
    let opened = db::open_encrypted(&staged, &master).and_then(|conn| {
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    });
    if let Err(e) = opened {
        discard_staged(dir);
        return Err(Error::InvalidInput(format!(
            "the backup's database could not be opened with that recovery code: {e}"
        )));
    }
    Ok(master)
}

/// Step 2 of a restore: move the current data aside (if any) and install the
/// staged database + the backup's vault. Returns the folder holding the
/// previous data, when there was some. The database must be closed.
pub fn commit_restore(dir: &Path, backup: &Backup) -> Result<Option<PathBuf>> {
    let db_path = dir.join(DB_FILE);
    let mut current: Vec<PathBuf> = vec![db_path.clone()];
    current.extend(sidecars(&db_path));
    current.push(dir.join(auth::VAULT_FILE));
    // Locked-mode pushes are sealed to the *current* database's spool key;
    // they can't be replayed into the restored one.
    current.push(dir.join(sync::spool::SPOOL_FILE));
    let existing: Vec<PathBuf> = current.into_iter().filter(|p| p.exists()).collect();

    let aside = if existing.is_empty() {
        None
    } else {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let folder = dir.join(format!("{BEFORE_RESTORE_PREFIX}{stamp}"));
        std::fs::create_dir_all(&folder)?;
        for p in &existing {
            let name = p.file_name().expect("data file name");
            std::fs::rename(p, folder.join(name))?;
        }
        Some(folder)
    };

    let staged = dir.join(STAGED_DB);
    std::fs::rename(&staged, &db_path)?;
    for (from, to) in sidecars(&staged).into_iter().zip(sidecars(&db_path)) {
        if from.exists() {
            std::fs::rename(from, to)?;
        }
    }
    auth::install_vault_json(dir, &backup.vault_json)?;
    Ok(aside)
}

/// Delete every Tally Bridge data file (and earlier `before-restore-*`
/// folders). The database must be closed and the sync daemon stopped.
/// Returns how many files/folders were removed.
pub fn delete_all(dir: &Path) -> Result<usize> {
    let mut removed = 0;
    for p in data_files(dir) {
        match std::fs::remove_file(&p) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::Io(e)),
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(BEFORE_RESTORE_PREFIX) && entry.path().is_dir() {
                std::fs::remove_dir_all(entry.path())?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// The typed confirmation for [`delete_all`], checked on the backend too.
pub fn check_delete_phrase(typed: &str) -> Result<()> {
    if typed.trim() == DELETE_PHRASE {
        Ok(())
    } else {
        Err(Error::InvalidInput(format!("type {DELETE_PHRASE} to confirm")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data dir with a dev-secret vault and a database holding one setting.
    fn setup(dir: &Path, value: &str) -> String {
        let outcome = auth::test_initialize_dev(dir);
        let conn = db::open_encrypted(&dir.join(DB_FILE), &outcome.master).unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('probe', ?1)", [value]).unwrap();
        outcome.recovery_code
    }

    fn probe(dir: &Path, master: &[u8; 32]) -> String {
        let conn = db::open_encrypted(&dir.join(DB_FILE), master).unwrap();
        conn.query_row("SELECT value FROM settings WHERE key='probe'", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn backup_then_restore_into_another_install() {
        let a = tempfile::tempdir().unwrap();
        let code = setup(a.path(), "from A");
        let master_a = auth::master_from_vault_json(&auth::vault_json(a.path()).unwrap(), &code).unwrap();
        let out = a.path().join("x.tbbackup");
        {
            let conn = db::open_encrypted(&a.path().join(DB_FILE), &master_a).unwrap();
            write_backup(a.path(), &conn, &out).unwrap();
        }

        // B already has its own data: the restore replaces it and keeps a copy.
        let b = tempfile::tempdir().unwrap();
        setup(b.path(), "from B");
        let backup = read_backup(&out).unwrap();
        assert!(stage_restore(b.path(), &backup, "AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AAAA").is_err());
        assert!(b.path().join(DB_FILE).exists(), "a wrong code must not touch the current data");
        let master = stage_restore(b.path(), &backup, &code).unwrap();
        let aside = commit_restore(b.path(), &backup).unwrap().expect("previous data kept");
        assert!(aside.join(DB_FILE).exists() && aside.join(auth::VAULT_FILE).exists());
        assert_eq!(probe(b.path(), &master), "from A");
        // The recovery code from A now unlocks B.
        let opts = auth::UnlockOptions { pin: None, recovery_code: Some(code) };
        assert_eq!(*auth::unlock(b.path(), &opts, None).unwrap(), *master);
    }

    #[test]
    fn restore_onto_a_fresh_install() {
        let a = tempfile::tempdir().unwrap();
        let code = setup(a.path(), "hello");
        let master_a = auth::master_from_vault_json(&auth::vault_json(a.path()).unwrap(), &code).unwrap();
        let out = a.path().join("x.tbbackup");
        {
            let conn = db::open_encrypted(&a.path().join(DB_FILE), &master_a).unwrap();
            write_backup(a.path(), &conn, &out).unwrap();
        }
        let b = tempfile::tempdir().unwrap();
        let backup = read_backup(&out).unwrap();
        let master = stage_restore(b.path(), &backup, &code).unwrap();
        assert!(commit_restore(b.path(), &backup).unwrap().is_none());
        assert_eq!(probe(b.path(), &master), "hello");
    }

    #[test]
    fn rejects_files_that_are_not_backups() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.json");
        std::fs::write(&p, br#"{"hello":1}"#).unwrap();
        assert!(read_backup(&p).is_err());
        std::fs::write(&p, b"not json").unwrap();
        assert!(read_backup(&p).is_err());
    }

    #[test]
    fn delete_all_removes_everything_and_needs_the_phrase() {
        let d = tempfile::tempdir().unwrap();
        setup(d.path(), "x");
        std::fs::write(d.path().join(sync::identity::IDENTITY_FILE), b"{}").unwrap();
        std::fs::create_dir_all(d.path().join("before-restore-20260101-000000")).unwrap();
        std::fs::write(d.path().join("unrelated.txt"), b"keep").unwrap();
        assert!(check_delete_phrase("delete").is_err());
        assert!(check_delete_phrase(" DELETE ALL DATA ").is_ok());
        assert!(delete_all(d.path()).unwrap() >= 3);
        assert!(!auth::is_initialized(d.path()));
        assert!(!d.path().join(DB_FILE).exists());
        assert!(!d.path().join(sync::identity::IDENTITY_FILE).exists());
        assert!(!d.path().join("before-restore-20260101-000000").exists());
        assert!(d.path().join("unrelated.txt").exists(), "only Tally Bridge's own files go");
    }
}
