//! HTTP calls to Sources' `/bridge/v1` (read-only). Each call is one request;
//! the caller holds no database lock across them.

use std::time::Duration;

use super::{sign, Link, WireDoc, WirePage};
use crate::error::{Error, Result};

/// The most the PC accepts for one file (statements and contract notes are small).
pub const MAX_FILE: usize = 32 << 20;

fn http() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).build().expect("reqwest client")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Turns a failed answer into words the person can act on.
fn refused(status: reqwest::StatusCode, body: &str) -> Error {
    let msg = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect());
    Error::Sources(match status.as_u16() {
        401 => "Sources no longer knows this PC (it was unpaired there): pair again".into(),
        410 => "this pairing text no longer works (it is used, or older than 10 minutes): make a new one".into(),
        429 => "too many tries: wait a few minutes".into(),
        _ => format!("{status}: {msg}"),
    })
}

fn unreachable(e: reqwest::Error) -> Error {
    Error::Sources(format!("couldn't reach Sources: {e}"))
}

/// Pairs this PC: returns the link to store.
pub async fn pair(url: &str, code: &str, label: &str) -> Result<Link> {
    let (key, public) = super::new_key();
    let body = serde_json::json!({"code": code, "publicKey": public, "label": label}).to_string();
    let resp = http()
        .post(format!("{url}/bridge/v1/pair"))
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(unreachable)?;
    let status = resp.status();
    let text = resp.text().await.map_err(unreachable)?;
    if !status.is_success() {
        return Err(refused(status, &text));
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| Error::Sources("Sources sent an answer this PC can't read".into()))?;
    let pc_id = v.get("pcId").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| Error::Sources("Sources sent no PC id".into()))?;
    Ok(Link {
        url: url.to_string(),
        pc_id: pc_id.to_string(),
        key_pkcs8: key,
        label: label.to_string(),
        paired_at: now(),
        cursor: String::new(),
        last_sync_at: None,
        last_error: None,
    })
}

async fn signed(link: &Link, method: reqwest::Method, path: &str) -> Result<reqwest::Response> {
    let headers = sign(link, method.as_str(), path, now(), b"")?;
    let mut req = http().request(method, format!("{}{path}", link.url));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(unreachable)?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(refused(status, &text));
    }
    Ok(resp)
}

/// One page of the feed after `cursor`.
pub async fn docs(link: &Link, cursor: &str) -> Result<WirePage> {
    let mut path = "/bridge/v1/docs".to_string();
    if !cursor.is_empty() {
        path.push_str("?after=");
        path.push_str(&urlencode(cursor));
    }
    let text = signed(link, reqwest::Method::GET, &path).await?.text().await.map_err(unreachable)?;
    serde_json::from_str(&text).map_err(|e| Error::Sources(format!("Sources sent a feed this PC can't read: {e}")))
}

/// A file's bytes.
pub async fn file(link: &Link, doc: &WireDoc) -> Result<Vec<u8>> {
    let path = format!("/bridge/v1/docs/{}/file", urlencode(&doc.id));
    let resp = signed(link, reqwest::Method::GET, &path).await?;
    if resp.content_length().is_some_and(|n| n as usize > MAX_FILE) {
        return Err(Error::Sources(format!("{} is too large", doc.file_name)));
    }
    let bytes = resp.bytes().await.map_err(unreachable)?;
    if bytes.len() > MAX_FILE {
        return Err(Error::Sources(format!("{} is too large", doc.file_name)));
    }
    Ok(bytes.to_vec())
}

/// Unpairs this PC at Sources.
pub async fn unpair(link: &Link) -> Result<()> {
    signed(link, reqwest::Method::DELETE, "/bridge/v1/pc").await.map(|_| ())
}

/// Percent-encodes everything but unreserved characters (ids and cursors are plain, this is defence).
fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query_values() {
        assert_eq!(urlencode("d42"), "d42");
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
    }
}

/// Against a running Sources: SOURCES_TEST_URL (http allowed here) and a fresh
/// SOURCES_TEST_CODE from `moneyctl pair-bridge`. Pairs, reads the whole feed,
/// fetches each readable file, unpairs.
#[cfg(test)]
mod live {
    use super::*;

    #[tokio::test]
    #[ignore = "needs a running Sources: SOURCES_TEST_URL + SOURCES_TEST_CODE"]
    async fn pair_read_unpair() {
        let url = std::env::var("SOURCES_TEST_URL").unwrap();
        let code = std::env::var("SOURCES_TEST_CODE").unwrap();
        let link = pair(&url, &code, "Test PC").await.unwrap();
        let page = docs(&link, "").await.unwrap();
        assert!(!page.items.is_empty(), "the feed has the mailed file");
        for d in &page.items {
            if crate::sources::wants_file(d) {
                assert!(!file(&link, d).await.unwrap().is_empty());
            }
        }
        let again = docs(&link, &page.cursor).await.unwrap();
        assert!(again.items.is_empty());
        unpair(&link).await.unwrap();
        assert!(matches!(docs(&link, "").await, Err(Error::Sources(m)) if m.contains("no longer knows")));
    }
}
