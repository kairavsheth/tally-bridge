//! The locked-desktop spool.
//!
//! While the database key is not in memory the daemon cannot write to the
//! database, but it still accepts `POST /v1/txns` (PROTOCOL.md 3.3). The raw
//! request body is sealed to the desktop's spool **public** key (the private
//! half lives only inside the encrypted database) and appended to
//! `sync_spool.bin`; on the next unlock [`drain_spool`] replays every record
//! through the normal processing, then deletes the file.
//!
//! Sealing: a fresh ephemeral X25519 key per record; `X25519(eph, spool_pub)`
//! feeds HKDF-SHA256 (info `tally-bridge spool v1`) to derive an
//! XChaCha20-Poly1305 key; random 24-byte nonce; the device id is the AAD.
//!
//! Record on disk (all integers big-endian):
//! `"TBSP" | version u8 | payload_len u32 | payload` where
//! `payload = device_id_len u8 | device_id | eph_pub[32] | nonce[24] | ciphertext`.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::Connection;
use sha2::Sha256;
use x25519_dalek::{EphemeralSecret, PublicKey, StaticSecret};

use super::protocol::TxnsRequest;
use crate::db::mobile;
use crate::error::{Error, Result};

pub const SPOOL_FILE: &str = "sync_spool.bin";
/// Total spool size cap (PROTOCOL.md 3.3: 64 MB).
pub const DEFAULT_CAP: u64 = 64 * 1024 * 1024;
/// `settings` key holding the spool private key (base64, 32 bytes).
pub const SPOOL_KEY_SETTING: &str = "mobile.spoolKey";

const MAGIC: &[u8; 4] = b"TBSP";
const VERSION: u8 = 1;
const HEADER: usize = 4 + 1 + 4;
const HKDF_INFO: &[u8] = b"tally-bridge spool v1";

// --- sealing -----------------------------------------------------------------------

fn derive_key(shared: &[u8; 32], eph_pub: &[u8; 32], spool_pub: &[u8; 32]) -> [u8; 32] {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(eph_pub);
    salt[32..].copy_from_slice(spool_pub);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut key = [0u8; 32];
    hk.expand(HKDF_INFO, &mut key).expect("32 bytes is a valid HKDF output length");
    key
}

/// Seal `body` for `device_id` into one complete on-disk record.
pub fn seal_record(spool_pub: &[u8; 32], device_id: &str, body: &[u8]) -> Result<Vec<u8>> {
    let id = device_id.as_bytes();
    if id.is_empty() || id.len() > 255 {
        return Err(Error::InvalidInput("spool: bad device id".into()));
    }
    let eph = EphemeralSecret::random_from_rng(OsRng);
    let eph_pub = PublicKey::from(&eph).to_bytes();
    let shared = eph.diffie_hellman(&PublicKey::from(*spool_pub));
    let key = derive_key(shared.as_bytes(), &eph_pub, spool_pub);
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let ct = XChaCha20Poly1305::new((&key).into())
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: body, aad: id })
        .map_err(|_| Error::InvalidInput("spool: sealing failed".into()))?;

    let payload_len = 1 + id.len() + 32 + 24 + ct.len();
    let mut out = Vec::with_capacity(HEADER + payload_len);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&(payload_len as u32).to_be_bytes());
    out.push(id.len() as u8);
    out.extend_from_slice(id);
    out.extend_from_slice(&eph_pub);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// One opened record.
#[derive(Debug, PartialEq, Eq)]
pub struct SpoolRecord {
    pub device_id: String,
    pub body: Vec<u8>,
}

/// Open a record **payload** (the bytes after the 9-byte header).
pub fn open_payload(secret: &[u8; 32], payload: &[u8]) -> Option<SpoolRecord> {
    let id_len = *payload.first()? as usize;
    let rest = payload.get(1..)?;
    if rest.len() < id_len + 32 + 24 + 16 {
        return None;
    }
    let (id, rest) = rest.split_at(id_len);
    let (eph_pub, rest) = rest.split_at(32);
    let (nonce, ct) = rest.split_at(24);
    let eph_pub: [u8; 32] = eph_pub.try_into().ok()?;
    let sk = StaticSecret::from(*secret);
    let spool_pub = PublicKey::from(&sk).to_bytes();
    let shared = sk.diffie_hellman(&PublicKey::from(eph_pub));
    let key = derive_key(shared.as_bytes(), &eph_pub, &spool_pub);
    let body = XChaCha20Poly1305::new((&key).into())
        .decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: id })
        .ok()?;
    Some(SpoolRecord { device_id: String::from_utf8(id.to_vec()).ok()?, body })
}

/// A new spool key pair: `(private, public)`.
pub fn generate_keypair() -> ([u8; 32], [u8; 32]) {
    let sk = StaticSecret::random_from_rng(OsRng);
    let pk = PublicKey::from(&sk).to_bytes();
    (sk.to_bytes(), pk)
}

pub fn public_of(secret: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

/// Read the spool private key from the (unlocked) database.
pub fn load_secret(conn: &Connection) -> Result<Option<[u8; 32]>> {
    use base64::Engine;
    let Some(v) = crate::db::store::get_setting(conn, SPOOL_KEY_SETTING)? else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(v.trim())
        .map_err(|e| Error::InvalidInput(format!("spool key: {e}")))?;
    Ok(<[u8; 32]>::try_from(bytes.as_slice()).ok())
}

pub fn store_secret(conn: &Connection, secret: &[u8; 32]) -> Result<()> {
    use base64::Engine;
    crate::db::store::set_setting(
        conn,
        SPOOL_KEY_SETTING,
        &base64::engine::general_purpose::STANDARD.encode(secret),
    )
}

// --- the file ----------------------------------------------------------------------

#[derive(Debug)]
pub enum SpoolError {
    /// Appending would exceed the cap; nothing was written.
    Full,
    Io(std::io::Error),
}

impl From<std::io::Error> for SpoolError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub struct Spool {
    pub path: PathBuf,
    pub cap: u64,
}

/// Result of reading the whole file.
pub struct ReadOut {
    /// Record payloads, arrival order.
    pub payloads: Vec<Vec<u8>>,
    /// An incomplete / corrupt tail was ignored (a crash mid-append).
    pub truncated_tail: bool,
}

/// Walk record headers from the start; returns `(complete records' payload
/// ranges, valid length)`. Stops at the first incomplete or malformed header.
fn scan(file: &mut File) -> std::io::Result<(Vec<(u64, usize)>, u64)> {
    let total = file.metadata()?.len();
    let mut pos = 0u64;
    let mut out = Vec::new();
    while pos + HEADER as u64 <= total {
        file.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; HEADER];
        file.read_exact(&mut h)?;
        if &h[..4] != MAGIC || h[4] != VERSION {
            break;
        }
        let len = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) as u64;
        if pos + HEADER as u64 + len > total {
            break;
        }
        out.push((pos + HEADER as u64, len as usize));
        pos += HEADER as u64 + len;
    }
    Ok((out, pos))
}

fn open_rw(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

impl Spool {
    pub fn new(path: PathBuf, cap: u64) -> Self {
        Self { path, cap }
    }

    /// Append one sealed record durably (fsync). A torn tail left by an
    /// earlier crash is cut off first so new records stay readable. Callers
    /// serialise appends (the daemon does so under the database mutex).
    pub fn append(&self, record: &[u8]) -> std::result::Result<(), SpoolError> {
        let mut f = open_rw(&self.path)?;
        let (_, valid) = scan(&mut f)?;
        if valid != f.metadata()?.len() {
            eprintln!("sync spool: dropping a torn tail record ({} bytes)", f.metadata()?.len() - valid);
            f.set_len(valid)?;
        }
        if valid + record.len() as u64 > self.cap {
            return Err(SpoolError::Full);
        }
        f.seek(SeekFrom::Start(valid))?;
        f.write_all(record)?;
        f.sync_all()?;
        Ok(())
    }

    pub fn size(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    /// All complete records; an incomplete tail is ignored (and reported).
    pub fn read_all(&self) -> std::io::Result<ReadOut> {
        if !self.path.exists() {
            return Ok(ReadOut { payloads: vec![], truncated_tail: false });
        }
        let mut f = File::open(&self.path)?;
        let total = f.metadata()?.len();
        let (ranges, valid) = scan(&mut f)?;
        let mut payloads = Vec::with_capacity(ranges.len());
        for (off, len) in ranges {
            f.seek(SeekFrom::Start(off))?;
            let mut buf = vec![0u8; len];
            f.read_exact(&mut buf)?;
            payloads.push(buf);
        }
        Ok(ReadOut { payloads, truncated_tail: valid != total })
    }
}

// --- drain -------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Records replayed through `apply_spooled_page`.
    pub applied: usize,
    /// Records for a device that is gone or revoked.
    pub skipped: usize,
    /// Records that could not be opened or parsed (the file is set aside).
    pub unreadable: usize,
    pub truncated_tail: bool,
}

/// Replay the spool in arrival order (idempotent by uuid + rev), then delete
/// the file. A database error aborts the drain and leaves the file intact for
/// the next unlock. Unreadable records (wrong key, corruption) are never
/// silently destroyed: the file is renamed to `sync_spool.unreadable-<ms>.bin`.
///
/// TODO(phase 4): trigger matching of the newly applied rows here (the same
/// entry point the unlocked `/v1/txns` path will call after `apply_txn_page`).
pub fn drain_spool(conn: &Connection, path: &Path, secret: &[u8; 32]) -> Result<DrainReport> {
    let spool = Spool::new(path.to_path_buf(), DEFAULT_CAP);
    let read = spool.read_all()?;
    let mut rep = DrainReport { truncated_tail: read.truncated_tail, ..Default::default() };
    if read.truncated_tail {
        eprintln!("sync spool: ignoring an incomplete record at the end of the file");
    }
    let now = chrono::Utc::now().timestamp_millis();
    for payload in &read.payloads {
        let Some(rec) = open_payload(secret, payload) else {
            rep.unreadable += 1;
            continue;
        };
        let Ok(req) = serde_json::from_slice::<TxnsRequest>(&rec.body) else {
            rep.unreadable += 1;
            continue;
        };
        match mobile::device_by_id(conn, &rec.device_id)? {
            Some(dev) if dev.revoked_at.is_none() => {
                mobile::apply_spooled_page(
                    conn,
                    &dev,
                    &req.txns,
                    req.accounts.as_deref().unwrap_or(&[]),
                    now,
                )?;
                rep.applied += 1;
            }
            _ => rep.skipped += 1,
        }
    }
    if rep.unreadable > 0 {
        let aside = path.with_file_name(format!("sync_spool.unreadable-{now}.bin"));
        eprintln!("sync spool: {} unreadable record(s); keeping the file as {}", rep.unreadable, aside.display());
        std::fs::rename(path, aside)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn payload_of(record: &[u8]) -> &[u8] {
        &record[HEADER..]
    }

    #[test]
    fn seal_open_roundtrip() {
        let (sk, pk) = generate_keypair();
        let body = br#"{"txns":[{"uuid":"x"}]}"#;
        let rec = seal_record(&pk, "dev-1", body).unwrap();
        assert_eq!(&rec[..4], MAGIC);
        let opened = open_payload(&sk, payload_of(&rec)).unwrap();
        assert_eq!(opened, SpoolRecord { device_id: "dev-1".into(), body: body.to_vec() });
        // Plaintext is not visible on disk.
        assert!(!rec.windows(4).any(|w| w == b"txns"));
    }

    #[test]
    fn wrong_key_and_tampering_fail() {
        let (_, pk) = generate_keypair();
        let (other_sk, _) = generate_keypair();
        let rec = seal_record(&pk, "dev-1", b"hello").unwrap();
        assert!(open_payload(&other_sk, payload_of(&rec)).is_none());

        let (sk, pk) = generate_keypair();
        let mut rec = seal_record(&pk, "dev-1", b"hello").unwrap();
        let last = rec.len() - 1;
        rec[last] ^= 1;
        assert!(open_payload(&sk, payload_of(&rec)).is_none());
        // The device id is authenticated: swapping it breaks the tag.
        let mut rec = seal_record(&pk, "dev-1", b"hello").unwrap();
        rec[HEADER + 1 + 4] = b'2';
        assert!(open_payload(&sk, payload_of(&rec)).is_none());
    }

    #[test]
    fn each_record_uses_a_fresh_key_and_nonce() {
        let (_, pk) = generate_keypair();
        let a = seal_record(&pk, "d", b"same").unwrap();
        let b = seal_record(&pk, "d", b"same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn truncated_tail_is_tolerated_and_repaired_on_append() {
        let d = tmp();
        let (sk, pk) = generate_keypair();
        let sp = Spool::new(d.path().join(SPOOL_FILE), DEFAULT_CAP);
        let r1 = seal_record(&pk, "d", b"one").unwrap();
        let r2 = seal_record(&pk, "d", b"two").unwrap();
        sp.append(&r1).unwrap();
        sp.append(&r2).unwrap();
        let full = std::fs::metadata(&sp.path).unwrap().len();
        // Crash mid-append: lose the last 7 bytes of the second record.
        std::fs::OpenOptions::new().write(true).open(&sp.path).unwrap().set_len(full - 7).unwrap();

        let out = sp.read_all().unwrap();
        assert!(out.truncated_tail);
        assert_eq!(out.payloads.len(), 1);
        assert_eq!(open_payload(&sk, &out.payloads[0]).unwrap().body, b"one");

        // Appending afterwards cuts the torn tail off first, so it is readable.
        let r3 = seal_record(&pk, "d", b"three").unwrap();
        sp.append(&r3).unwrap();
        let out = sp.read_all().unwrap();
        assert!(!out.truncated_tail);
        let bodies: Vec<_> = out.payloads.iter().map(|p| open_payload(&sk, p).unwrap().body).collect();
        assert_eq!(bodies, vec![b"one".to_vec(), b"three".to_vec()]);

        // A header cut in half is also just a torn tail.
        let len = std::fs::metadata(&sp.path).unwrap().len();
        let mut f = OpenOptions::new().append(true).open(&sp.path).unwrap();
        f.write_all(&MAGIC[..3]).unwrap();
        drop(f);
        assert_eq!(std::fs::metadata(&sp.path).unwrap().len(), len + 3);
        let out = sp.read_all().unwrap();
        assert!(out.truncated_tail);
        assert_eq!(out.payloads.len(), 2);
    }

    #[test]
    fn cap_is_enforced_and_leaves_the_file_untouched() {
        let d = tmp();
        let (_, pk) = generate_keypair();
        let rec = seal_record(&pk, "d", &[7u8; 100]).unwrap();
        let small = seal_record(&pk, "d", b"x").unwrap();
        assert!(small.len() < rec.len());
        let sp = Spool::new(d.path().join(SPOOL_FILE), (rec.len() * 2 + small.len()) as u64);
        sp.append(&rec).unwrap();
        sp.append(&rec).unwrap();
        let before = std::fs::read(&sp.path).unwrap();
        assert!(matches!(sp.append(&rec), Err(SpoolError::Full)));
        assert_eq!(std::fs::read(&sp.path).unwrap(), before);
        // A smaller record that still fits is accepted.
        sp.append(&small).unwrap();
        assert!(matches!(sp.append(&small), Err(SpoolError::Full)));
    }

    #[test]
    fn empty_or_missing_spool_reads_empty() {
        let d = tmp();
        let sp = Spool::new(d.path().join(SPOOL_FILE), DEFAULT_CAP);
        let out = sp.read_all().unwrap();
        assert!(out.payloads.is_empty() && !out.truncated_tail);
    }

    #[test]
    fn secret_storage_roundtrip() {
        let conn = crate::db::open_in_memory().unwrap();
        assert!(load_secret(&conn).unwrap().is_none());
        let (sk, _) = generate_keypair();
        store_secret(&conn, &sk).unwrap();
        assert_eq!(load_secret(&conn).unwrap(), Some(sk));
    }
}
