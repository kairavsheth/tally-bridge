//! The Sources link (plan step 2): Sources, the family's mail reader, keeps a
//! read-only feed of the statements and contract notes the mail brought
//! (money-agent `docs/formats/bridge.md`). This PC pairs once with a pairing
//! text from `moneyctl pair-bridge`, signs every request with its own Ed25519
//! key (kept only in the encrypted database), and collects the files into
//! `sources_docs`. Nothing is booked here: the Import screens queue them for a
//! person to check, exactly like a file picked by hand.
//!
//! Pure parts (pairing text, signing, the wire types, persistence) are here;
//! the HTTP calls are in `client`, the commands in `commands::sources`.

pub mod client;
pub mod reading;

use base64::Engine;
use ring::signature::{Ed25519KeyPair, KeyPair};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::store;
use crate::error::{Error, Result};

/// Setting holding the link (URL, PC id, private key, cursor).
pub const LINK_KEY: &str = "sources.link";

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// What `moneyctl pair-bridge` prints, pasted into Settings.
#[derive(Debug, Clone, Deserialize)]
pub struct PairingText {
    pub kind: String,
    pub v: u32,
    pub url: String,
    pub code: String,
}

/// Reads and checks a pasted pairing text. Only an https server is accepted.
pub fn parse_pairing(text: &str) -> Result<PairingText> {
    let bad = || Error::InvalidInput("that isn't a Sources pairing text: paste the whole line `moneyctl pair-bridge` printed".into());
    let p: PairingText = serde_json::from_str(text.trim()).map_err(|_| bad())?;
    if p.kind != "sources-bridge" || p.v != 1 || p.code.trim().is_empty() {
        return Err(bad());
    }
    let url = p.url.trim_end_matches('/').to_string();
    let host = url.strip_prefix("https://").ok_or_else(|| Error::InvalidInput("the Sources address must start with https://".into()))?;
    if host.is_empty() || host.contains('/') {
        return Err(bad());
    }
    Ok(PairingText { url, ..p })
}

/// The paired link, stored as JSON in the encrypted settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub url: String,
    pub pc_id: String,
    /// The Ed25519 private key, PKCS#8 (base64). Never leaves this database.
    pub key_pkcs8: String,
    pub label: String,
    pub paired_at: i64,
    /// Where the next read of the feed starts ("" = the beginning).
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub last_sync_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

pub fn read_link(conn: &Connection) -> Result<Option<Link>> {
    match store::get_setting(conn, LINK_KEY)? {
        None => Ok(None),
        Some(v) => Ok(Some(serde_json::from_str(&v).map_err(|e| Error::InvalidInput(format!("stored Sources link: {e}")))?)),
    }
}

pub fn write_link(conn: &Connection, link: &Link) -> Result<()> {
    store::set_setting(conn, LINK_KEY, &serde_json::to_string(link).expect("link serializes"))
}

pub fn clear_link(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [LINK_KEY])?;
    Ok(())
}

/// A new key pair: (PKCS#8 base64, public key base64).
pub fn new_key() -> (String, String) {
    let rng = ring::rand::SystemRandom::new();
    let doc = Ed25519KeyPair::generate_pkcs8(&rng).expect("system randomness");
    let pair = Ed25519KeyPair::from_pkcs8(doc.as_ref()).expect("fresh key");
    (B64.encode(doc.as_ref()), B64.encode(pair.public_key().as_ref()))
}

/// Exactly Sources' (and Kharcha's) signing string:
/// `METHOD\nPATH?QUERY\nUNIX-SECONDS\nhex(sha256(body))`.
pub fn signing_string(method: &str, path_and_query: &str, ts: i64, body: &[u8]) -> String {
    format!("{method}\n{path_and_query}\n{ts}\n{}", hex(&Sha256::digest(body)))
}

/// The three request headers (device id, timestamp, signature).
pub fn sign(link: &Link, method: &str, path_and_query: &str, ts: i64, body: &[u8]) -> Result<[(&'static str, String); 3]> {
    let der = B64.decode(&link.key_pkcs8).map_err(|_| Error::Auth("the stored Sources key is damaged: pair again".into()))?;
    let pair = Ed25519KeyPair::from_pkcs8(&der).map_err(|_| Error::Auth("the stored Sources key is damaged: pair again".into()))?;
    let sig = pair.sign(signing_string(method, path_and_query, ts, body).as_bytes());
    Ok([("X-Device-Id", link.pc_id.clone()), ("X-Timestamp", ts.to_string()), ("X-Signature", B64.encode(sig.as_ref()))])
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// One feed item (the wire shape).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireDoc {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub file_name: String,
    pub file_sha256: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub subject: String,
    pub mailed_at: String,
    pub member_id: String,
    pub member_name: String,
    #[serde(default)]
    pub problems: Vec<String>,
    #[serde(default)]
    pub reading: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WirePage {
    pub items: Vec<WireDoc>,
    pub cursor: String,
    #[serde(default)]
    pub more: bool,
}

/// Whether the file's bytes are worth fetching: a locked file can't be read
/// here either (it comes again once Sources opens it).
pub fn wants_file(d: &WireDoc) -> bool {
    d.status != "locked"
}

/// What became of a feed item's bytes this round.
pub enum FileState<'a> {
    /// Not fetched: a locked file (it comes again once Sources opens it).
    None,
    Bytes(&'a [u8]),
    /// The fetch failed; the item is stored without (new) bytes and tried again later.
    Failed(&'a str),
}

/// How often one version's bytes are fetched again after a failure, one try a round.
pub const MAX_FILE_TRIES: i64 = 5;

/// Stores a feed item (with its bytes, when fetched). A file already imported or
/// dismissed keeps that decision; its details are refreshed.
pub fn upsert_doc(conn: &Connection, d: &WireDoc, file: FileState, now: i64) -> Result<()> {
    if !matches!(d.kind.as_str(), "statement" | "contractNote") || !matches!(d.status.as_str(), "ready" | "locked" | "unreadable") {
        return Err(Error::InvalidInput(format!("Sources sent an unknown kind or status ({} / {})", d.kind, d.status)));
    }
    let (bytes, error) = match file {
        FileState::None => (None, None),
        FileState::Bytes(b) => (Some(b), None),
        FileState::Failed(e) => (None, Some(e)),
    };
    let file_sha = bytes.map(|b| hex(&Sha256::digest(b)));
    let tries = i64::from(error.is_some());
    conn.execute(
        "INSERT INTO sources_docs (id, kind, status, file_name, mailed_sha256, mail_from, subject, mailed_at,
             member_id, member_name, problems, reading, file, file_sha256, file_error, file_tries, received_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, status = excluded.status, file_name = excluded.file_name,
             mailed_sha256 = excluded.mailed_sha256, mail_from = excluded.mail_from, subject = excluded.subject,
             mailed_at = excluded.mailed_at, member_id = excluded.member_id, member_name = excluded.member_name,
             problems = excluded.problems, reading = excluded.reading,
             file = COALESCE(excluded.file, sources_docs.file), file_sha256 = COALESCE(excluded.file_sha256, sources_docs.file_sha256),
             file_error = excluded.file_error, file_tries = excluded.file_tries,
             received_at = excluded.received_at",
        params![
            d.id,
            d.kind,
            d.status,
            d.file_name,
            d.file_sha256,
            d.from,
            d.subject,
            d.mailed_at,
            d.member_id,
            d.member_name,
            serde_json::to_string(&d.problems).expect("strings"),
            d.reading.as_ref().map(|r| r.to_string()),
            bytes,
            file_sha,
            error,
            tries,
            now
        ],
    )?;
    Ok(())
}

/// Files whose last fetch failed and are due another try: (id, file name).
pub fn refetch_due(conn: &Connection, limit: usize) -> Result<Vec<(String, String)>> {
    let mut st = conn.prepare(
        "SELECT id, file_name FROM sources_docs
         WHERE file_error IS NOT NULL AND file_tries < ?1 AND status != 'locked' AND queue_state = 'new'
         ORDER BY received_at, id LIMIT ?2",
    )?;
    let rows = st.query_map(params![MAX_FILE_TRIES, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Records a later try's result for one file.
pub fn record_refetch(conn: &Connection, id: &str, file: FileState) -> Result<()> {
    match file {
        FileState::Bytes(b) => conn.execute(
            "UPDATE sources_docs SET file = ?2, file_sha256 = ?3, file_error = NULL, file_tries = 0 WHERE id = ?1",
            params![id, b, hex(&Sha256::digest(b))],
        )?,
        FileState::Failed(e) => {
            conn.execute("UPDATE sources_docs SET file_error = ?2, file_tries = file_tries + 1 WHERE id = ?1", params![id, e])?
        }
        FileState::None => 0,
    };
    Ok(())
}

/// Counts for Settings: collected files by kind and queue state.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DocCounts {
    pub statements_new: i64,
    pub contract_notes_new: i64,
    pub locked: i64,
    /// Files whose bytes couldn't be fetched (yet).
    pub unfetched: i64,
    pub total: i64,
}

pub fn counts(conn: &Connection) -> Result<DocCounts> {
    Ok(conn
        .query_row(
            "SELECT
                COALESCE(SUM(kind = 'statement' AND queue_state = 'new' AND status != 'locked'), 0),
                COALESCE(SUM(kind = 'contractNote' AND queue_state = 'new' AND status != 'locked'), 0),
                COALESCE(SUM(queue_state = 'new' AND status = 'locked'), 0),
                COALESCE(SUM(queue_state = 'new' AND file_error IS NOT NULL), 0),
                COUNT(*)
             FROM sources_docs",
            [],
            |r| Ok(DocCounts { statements_new: r.get(0)?, contract_notes_new: r.get(1)?, locked: r.get(2)?, unfetched: r.get(3)?, total: r.get(4)? }),
        )
        .optional()?
        .unwrap_or_default())
}

/// One account of a queued statement.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QueuePart {
    pub part: usize,
    /// The account / card number as printed (may be masked).
    pub entity: Option<String>,
    pub rows: usize,
    pub period_from: Option<String>,
    pub period_to: Option<String>,
    /// Already saved (from this queue or a file picked by hand).
    pub imported: bool,
}

/// A mailed statement waiting on Import statement.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    /// `ready` · `locked` (no password opens it yet) · `unreadable`.
    pub status: String,
    pub file_name: String,
    pub from: String,
    pub subject: String,
    pub mailed_at: String,
    /// Whose mailbox it came to: a hint for the company.
    pub member_name: Option<String>,
    /// What doesn't add up, in Sources' words.
    pub problems: Vec<String>,
    /// Empty when Sources has no reading (locked, or unreadable without one).
    pub parts: Vec<QueuePart>,
    /// Why the reading can't be used here (it didn't parse).
    pub reading_error: Option<String>,
}

/// A queued statement's stored reading and what's needed to save it.
pub struct QueuedReading {
    pub reading: reading::WireReading,
    pub mailed_sha256: String,
    pub file_name: String,
    pub member_name: Option<String>,
}

/// The stored reading of a statement still in the queue.
pub fn queued_reading(conn: &Connection, id: &str) -> Result<QueuedReading> {
    type Row = (String, Option<String>, String, String, Option<String>, String);
    let row: Option<Row> = conn
        .query_row(
            "SELECT kind, reading, mailed_sha256, file_name, member_name, queue_state FROM sources_docs WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (kind, json, mailed_sha256, file_name, member_name, state) =
        row.ok_or_else(|| Error::InvalidInput(format!("mailed statement {id} is no longer here")))?;
    if kind != "statement" {
        return Err(Error::InvalidInput("this mailed file is not a statement".into()));
    }
    if state == "dismissed" {
        return Err(Error::InvalidInput("this mailed statement was dismissed".into()));
    }
    let json = json.ok_or_else(|| Error::InvalidInput("Sources has no reading of this statement (yet)".into()))?;
    Ok(QueuedReading { reading: reading::parse(&json)?, mailed_sha256, file_name, member_name })
}

/// One account's statement, file hash and saved name.
pub fn queued_part(q: &QueuedReading, id: &str, part: usize) -> Result<(crate::models::ParsedStatement, String, String)> {
    let all = reading::accounts(&q.reading);
    let r = all.get(part).ok_or_else(|| Error::InvalidInput(format!("this statement has no account {}", part + 1)))?;
    Ok((reading::to_statement(r)?, reading::file_hash(&q.mailed_sha256, id, part), reading::file_name(&q.file_name, r, all.len())))
}

fn hash_saved(conn: &Connection, hash: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM statements WHERE file_hash = ?1)", [hash], |r| r.get(0))?)
}

/// The statements still to import (newest mail first). A statement whose every
/// account is saved — here or as a file picked by hand — is marked imported
/// and leaves the queue; one whose saved statement was voided since (its hash
/// renamed) comes back.
pub fn statement_queue(conn: &Connection) -> Result<Vec<QueueItem>> {
    type Row = (String, String, String, String, String, String, String, Option<String>, String, Option<String>, String);
    let rows: Vec<Row> = {
        let mut st = conn.prepare(
            "SELECT id, status, file_name, mailed_sha256, mail_from, subject, mailed_at, member_name, problems, reading, queue_state
             FROM sources_docs WHERE kind = 'statement' AND queue_state IN ('new', 'imported')
             ORDER BY mailed_at DESC, received_at DESC",
        )?;
        let it = st.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?))
        })?;
        it.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::new();
    for (id, status, file_name, sha, from, subject, mailed_at, member_name, problems, json, state) in rows {
        let (mut parts, mut reading_error) = (Vec::new(), None);
        if let Some(json) = json.filter(|_| status != "locked") {
            match reading::parse(&json) {
                Ok(r) => {
                    for (i, a) in reading::accounts(&r).into_iter().enumerate() {
                        parts.push(QueuePart {
                            part: i,
                            entity: a.entity.clone().filter(|e| !e.is_empty()),
                            rows: a.rows.len(),
                            period_from: a.period_from.clone(),
                            period_to: a.period_to.clone(),
                            imported: hash_saved(conn, &reading::file_hash(&sha, &id, i))?,
                        });
                    }
                }
                Err(e) => reading_error = Some(e.to_string()),
            }
        }
        let done = !parts.is_empty() && parts.iter().all(|p| p.imported);
        if done != (state == "imported") {
            let to = if done { "imported" } else { "new" };
            conn.execute("UPDATE sources_docs SET queue_state = ?2 WHERE id = ?1", params![&id, to])?;
        }
        if done {
            continue;
        }
        out.push(QueueItem {
            id,
            status,
            file_name,
            from,
            subject,
            mailed_at,
            member_name,
            problems: serde_json::from_str(&problems).unwrap_or_default(),
            parts,
            reading_error,
        });
    }
    Ok(out)
}

/// After a save from the queue: the statement leaves it once every account is in.
pub fn mark_imported_if_done(conn: &Connection, id: &str) -> Result<()> {
    let q = match queued_reading(conn, id) {
        Ok(q) => q,
        Err(_) => return Ok(()),
    };
    let n = reading::accounts(&q.reading).len();
    for i in 0..n {
        if !hash_saved(conn, &reading::file_hash(&q.mailed_sha256, id, i))? {
            return Ok(());
        }
    }
    conn.execute("UPDATE sources_docs SET queue_state = 'imported' WHERE id = ?1", [id])?;
    Ok(())
}

/// Takes a mailed file off its queue for good (a reason is required).
pub fn dismiss(conn: &Connection, id: &str, comment: &str) -> Result<()> {
    let comment = comment.trim();
    if comment.is_empty() {
        return Err(Error::InvalidInput("say why this mailed file is dismissed".into()));
    }
    let n = conn.execute(
        "UPDATE sources_docs SET queue_state = 'dismissed', queue_comment = ?2 WHERE id = ?1 AND queue_state = 'new'",
        params![id, comment],
    )?;
    if n == 0 {
        return Err(Error::InvalidInput(format!("mailed file {id} is no longer in the queue")));
    }
    Ok(())
}

/// A mailed contract note waiting on Import trades.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContractQueueItem {
    pub id: String,
    /// `ready` · `locked` (no password opens it yet) · `unreadable`.
    pub status: String,
    pub file_name: String,
    pub from: String,
    pub subject: String,
    pub mailed_at: String,
    /// Whose mailbox it came to.
    pub member_name: Option<String>,
    pub problems: Vec<String>,
    /// The file is here and can be previewed.
    pub has_file: bool,
    /// Why the file couldn't be downloaded yet (tried again later).
    pub file_error: Option<String>,
}

/// Whether contract-note bytes with this hash are imported and still stand
/// (some group not deleted or overwritten).
fn contract_saved(conn: &Connection, sha: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM trade_imports ti JOIN trade_groups g ON g.import_id = ti.id
                       WHERE ti.file_hash = ?1 AND g.deleted = 0)",
        [sha],
        |r| r.get(0),
    )?)
}

/// The contract notes still to import (newest mail first). One imported —
/// here or picked by hand — leaves the queue; one whose groups were all
/// deleted or overwritten since comes back.
pub fn contract_queue(conn: &Connection) -> Result<Vec<ContractQueueItem>> {
    type Row = (String, String, String, String, String, String, Option<String>, String, Option<String>, Option<String>, String);
    let rows: Vec<Row> = {
        let mut st = conn.prepare(
            "SELECT id, status, file_name, mail_from, subject, mailed_at, member_name, problems, file_sha256, file_error, queue_state
             FROM sources_docs WHERE kind = 'contractNote' AND queue_state IN ('new', 'imported')
             ORDER BY mailed_at DESC, received_at DESC",
        )?;
        let it = st.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?))
        })?;
        it.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::new();
    for (id, status, file_name, from, subject, mailed_at, member_name, problems, sha, file_error, state) in rows {
        let done = match sha.as_deref() {
            Some(sha) => contract_saved(conn, sha)?,
            None => false,
        };
        if done != (state == "imported") {
            let to = if done { "imported" } else { "new" };
            conn.execute("UPDATE sources_docs SET queue_state = ?2 WHERE id = ?1", params![&id, to])?;
        }
        if done {
            continue;
        }
        out.push(ContractQueueItem {
            id,
            has_file: sha.is_some() && status != "locked",
            status,
            file_name,
            from,
            subject,
            mailed_at,
            member_name,
            problems: serde_json::from_str(&problems).unwrap_or_default(),
            file_error,
        });
    }
    Ok(out)
}

/// The file name and bytes of a contract note still in the queue.
pub fn queued_contract(conn: &Connection, id: &str) -> Result<(String, Vec<u8>)> {
    type Row = (String, String, String, Option<Vec<u8>>, String);
    let row: Option<Row> = conn
        .query_row(
            "SELECT kind, status, file_name, file, queue_state FROM sources_docs WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (kind, status, file_name, file, state) =
        row.ok_or_else(|| Error::InvalidInput(format!("mailed contract note {id} is no longer here")))?;
    if kind != "contractNote" {
        return Err(Error::InvalidInput("this mailed file is not a contract note".into()));
    }
    if state == "dismissed" {
        return Err(Error::InvalidInput(format!("mailed contract note {file_name} was dismissed")));
    }
    if status == "locked" {
        return Err(Error::InvalidInput(format!("{file_name} is waiting for its password")));
    }
    let bytes = file.ok_or_else(|| Error::InvalidInput(format!("{file_name} hasn't been downloaded yet")))?;
    Ok((file_name, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, ED25519};

    fn conn() -> Connection {
        crate::db::open_in_memory().unwrap()
    }

    fn link() -> Link {
        let (key, _) = new_key();
        Link { url: "https://sources.example".into(), pc_id: "5f0c".into(), key_pkcs8: key, label: "Office PC".into(), paired_at: 1, cursor: String::new(), last_sync_at: None, last_error: None }
    }

    #[test]
    fn pairing_text() {
        let p = parse_pairing(r#" {"kind":"sources-bridge","v":1,"url":"https://sources.example/","code":"abc"} "#).unwrap();
        assert_eq!((p.url.as_str(), p.code.as_str()), ("https://sources.example", "abc"));
        for bad in [
            r#"{"kind":"sources","v":1,"url":"https://s.example","code":"abc"}"#,
            r#"{"kind":"sources-bridge","v":2,"url":"https://s.example","code":"abc"}"#,
            r#"{"kind":"sources-bridge","v":1,"url":"http://s.example","code":"abc"}"#,
            r#"{"kind":"sources-bridge","v":1,"url":"https://s.example/x","code":"abc"}"#,
            r#"{"kind":"sources-bridge","v":1,"url":"https://s.example","code":" "}"#,
            "abc",
        ] {
            assert!(parse_pairing(bad).is_err(), "{bad}");
        }
    }

    // The same signing string as Sources' auth.SigningString (Go), checked by value.
    #[test]
    fn signing_string_matches_sources() {
        assert_eq!(
            signing_string("GET", "/bridge/v1/docs?after=d3", 1700000000, b""),
            "GET\n/bridge/v1/docs?after=d3\n1700000000\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn signature_verifies_with_the_public_key() {
        let (key, public) = new_key();
        let l = Link { key_pkcs8: key, ..link() };
        let h = sign(&l, "GET", "/bridge/v1/docs", 42, b"").unwrap();
        assert_eq!(h[0], ("X-Device-Id", "5f0c".to_string()));
        let sig = B64.decode(&h[2].1).unwrap();
        let pk = B64.decode(public).unwrap();
        assert_eq!(pk.len(), 32);
        UnparsedPublicKey::new(&ED25519, pk).verify(signing_string("GET", "/bridge/v1/docs", 42, b"").as_bytes(), &sig).unwrap();
        assert!(sign(&Link { key_pkcs8: "!!".into(), ..link() }, "GET", "/", 1, b"").is_err());
    }

    #[test]
    fn link_round_trip() {
        let c = conn();
        assert!(read_link(&c).unwrap().is_none());
        let l = link();
        write_link(&c, &l).unwrap();
        assert_eq!(read_link(&c).unwrap(), Some(l));
        clear_link(&c).unwrap();
        assert!(read_link(&c).unwrap().is_none());
    }

    fn page() -> WirePage {
        serde_json::from_str(
            r#"{"items":[{"id":"7","kind":"statement","status":"locked","fileName":"stmt.pdf","fileSha256":"ab","from":"alerts@bank.example",
                "subject":"Your statement","mailedAt":"2026-12-01T09:15:00Z","memberId":"3","memberName":"Rita","problems":[]}],
                "cursor":"d9","more":false}"#,
        )
        .unwrap()
    }

    // A locked statement arrives without bytes; once Sources opens it, it comes again with its
    // reading and file. A decision already taken on it stays.
    #[test]
    fn docs_are_replaced_and_keep_the_decision() {
        let c = conn();
        let mut d = page().items.remove(0);
        assert!(!wants_file(&d));
        upsert_doc(&c, &d, FileState::None, 10).unwrap();
        assert_eq!(counts(&c).unwrap(), DocCounts { locked: 1, total: 1, ..Default::default() });
        c.execute("UPDATE sources_docs SET queue_state = 'dismissed'", []).unwrap();
        d.status = "ready".into();
        d.reading = Some(serde_json::json!({"rows": []}));
        upsert_doc(&c, &d, FileState::Bytes(b"%PDF-1.4"), 20).unwrap();
        let (state, sha, reading): (String, String, String) =
            c.query_row("SELECT queue_state, file_sha256, reading FROM sources_docs", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(state, "dismissed");
        assert_eq!(sha, hex(&Sha256::digest(b"%PDF-1.4")));
        assert_eq!(reading, r#"{"rows":[]}"#);
        d.kind = "other".into();
        assert!(upsert_doc(&c, &d, FileState::None, 30).is_err());
    }

    // A file Sources won't serve is stored without bytes, tried again a few rounds,
    // and given up on after MAX_FILE_TRIES; a later success clears the error.
    #[test]
    fn a_failed_file_is_retried_a_few_times() {
        let c = conn();
        let mut d = page().items.remove(0);
        d.status = "ready".into();
        upsert_doc(&c, &d, FileState::Failed("500"), 10).unwrap();
        assert_eq!(counts(&c).unwrap().unfetched, 1);
        assert_eq!(refetch_due(&c, 20).unwrap(), vec![("7".to_string(), "stmt.pdf".to_string())]);
        for _ in 1..MAX_FILE_TRIES {
            record_refetch(&c, "7", FileState::Failed("500")).unwrap();
        }
        assert!(refetch_due(&c, 20).unwrap().is_empty());
        // A new version from Sources starts the tries again.
        upsert_doc(&c, &d, FileState::Failed("500"), 20).unwrap();
        assert_eq!(refetch_due(&c, 20).unwrap().len(), 1);
        record_refetch(&c, "7", FileState::Bytes(b"%PDF")).unwrap();
        assert!(refetch_due(&c, 20).unwrap().is_empty());
        assert_eq!(counts(&c).unwrap().unfetched, 0);
        let has: bool = c.query_row("SELECT file IS NOT NULL FROM sources_docs", [], |r| r.get(0)).unwrap();
        assert!(has);
    }

    // A combined statement lists each account; one saved (here or by hand) is marked,
    // all saved takes it off the queue. Locked statements wait, a dismissal needs a reason.
    #[test]
    fn the_statement_queue() {
        let c = conn();
        let mut d = page().items.remove(0);
        upsert_doc(&c, &d, FileState::None, 10).unwrap();
        let q = statement_queue(&c).unwrap();
        assert_eq!((q.len(), q[0].status.as_str(), q[0].parts.len()), (1, "locked", 0));
        d.status = "ready".into();
        d.reading = Some(serde_json::json!({"entity": "XX1111", "rows": [{"date": "2026-11-02", "particulars": "A", "paise": 100}],
            "parts": [{"entity": "XX2222", "rows": [{"date": "2026-11-04", "particulars": "B", "paise": -200}]}]}));
        upsert_doc(&c, &d, FileState::Bytes(b"%PDF"), 20).unwrap();
        let q = statement_queue(&c).unwrap();
        assert_eq!(q[0].parts.iter().map(|p| (p.entity.clone().unwrap(), p.imported)).collect::<Vec<_>>(),
            vec![("XX1111".to_string(), false), ("XX2222".to_string(), false)]);
        let r = queued_reading(&c, "7").unwrap();
        let (st, hash, name) = queued_part(&r, "7", 1).unwrap();
        assert_eq!((st.transactions[0].amount, hash.as_str(), name.as_str()), (-200, "ab#part1", "stmt.pdf · ····2222"));
        assert!(queued_part(&r, "7", 2).is_err());
        let save = |hash: &str| {
            c.execute("INSERT INTO statements (file_name, file_hash, company, bank_ledger_guid) VALUES ('x', ?1, 'co', 'l')", [hash]).unwrap();
        };
        save("ab");
        mark_imported_if_done(&c, "7").unwrap();
        let q = statement_queue(&c).unwrap();
        assert_eq!(q[0].parts.iter().map(|p| p.imported).collect::<Vec<_>>(), vec![true, false]);
        save("ab#part1");
        assert!(statement_queue(&c).unwrap().is_empty());
        let state: String = c.query_row("SELECT queue_state FROM sources_docs", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "imported");
        assert!(dismiss(&c, "7", "wrong").is_err(), "no longer in the queue");
        // Voiding a saved account (its hash renamed) brings the statement back.
        c.execute("UPDATE statements SET file_hash = file_hash || '~voided~1' WHERE file_hash = 'ab'", []).unwrap();
        let q = statement_queue(&c).unwrap();
        assert_eq!(q[0].parts.iter().map(|p| p.imported).collect::<Vec<_>>(), vec![false, true]);
        let state: String = c.query_row("SELECT queue_state FROM sources_docs", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "new");
        save("ab");
        assert!(statement_queue(&c).unwrap().is_empty());

        d.id = "8".into();
        d.file_sha256 = "cd".into();
        upsert_doc(&c, &d, FileState::None, 30).unwrap();
        assert!(dismiss(&c, "8", "  ").is_err());
        dismiss(&c, "8", "a sample mail").unwrap();
        assert!(statement_queue(&c).unwrap().is_empty());
        assert!(queued_reading(&c, "8").is_err());
    }
    // A contract note waits until downloaded, leaves the queue once imported (here or by
    // hand), and comes back when its groups are deleted.
    #[test]
    fn the_contract_note_queue() {
        let c = conn();
        let mut d = page().items.remove(0);
        d.kind = "contractNote".into();
        d.file_name = "note.pdf".into();
        upsert_doc(&c, &d, FileState::None, 10).unwrap();
        let q = contract_queue(&c).unwrap();
        assert_eq!((q.len(), q[0].has_file), (1, false));
        assert!(queued_contract(&c, "7").is_err(), "locked");
        d.status = "ready".into();
        upsert_doc(&c, &d, FileState::Bytes(b"%PDF-note"), 20).unwrap();
        assert!(contract_queue(&c).unwrap()[0].has_file);
        let (name, bytes) = queued_contract(&c, "7").unwrap();
        assert_eq!((name.as_str(), bytes.as_slice()), ("note.pdf", &b"%PDF-note"[..]));

        let sha = hex(&Sha256::digest(b"%PDF-note"));
        c.execute("INSERT INTO trade_imports (id, file_name, file_hash) VALUES (1, 'note.pdf', ?1)", [&sha]).unwrap();
        c.execute("INSERT INTO trade_groups (import_id, broker, investor, trade_date, source_kind) VALUES (1, 'b', 'Navin Desai', '2026-12-01', 'contractNote')", []).unwrap();
        assert!(contract_queue(&c).unwrap().is_empty(), "imported by hand");
        let state: String = c.query_row("SELECT queue_state FROM sources_docs", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "imported");
        c.execute("UPDATE trade_groups SET deleted = 1, deleted_comment = 'wrong'", []).unwrap();
        assert_eq!(contract_queue(&c).unwrap().len(), 1, "back once deleted");
        dismiss(&c, "7", "sample").unwrap();
        assert!(contract_queue(&c).unwrap().is_empty());
        assert!(queued_contract(&c, "7").is_err());
    }

}
