//! API-key rotation. Several free-tier BharatStock keys are kept (setting
//! `corporateActions.apiKeys`, a JSON array) and cycled: every request goes out
//! on the available key with the most requests left today, so the daily
//! allowances drain evenly. A key is out for the day once our own count
//! reaches the limit, or the API refuses it for quota (`exhausted`); a key the
//! API rejects as invalid is skipped for the rest of the run. Quotas reset per
//! calendar day in UTC. Pure — the command layer persists the counts
//! (`ca_api_usage`) after every request.

use sha2::{Digest, Sha256};

/// Settings key holding the API keys (JSON array of strings).
pub const KEYS_SETTING: &str = "corporateActions.apiKeys";

/// Requests per key per UTC day on the free plan.
pub const DAILY_LIMIT: i64 = 25;

/// A stable, non-secret id for a key (SHA-256 prefix) — what usage rows and
/// the UI refer to; the key itself never leaves the settings table.
pub fn key_id(key: &str) -> String {
    let digest = Sha256::digest(key.trim().as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// A key shown masked: its first 4 and last 4 characters.
pub fn mask(key: &str) -> String {
    let k = key.trim();
    let n = k.chars().count();
    if n <= 8 {
        return "•".repeat(n.max(4));
    }
    let head: String = k.chars().take(4).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{head}…{tail}")
}

#[derive(Debug, Clone)]
pub struct KeyState {
    pub key: String,
    pub id: String,
    /// Requests made on it today (UTC).
    pub used: i64,
    /// The API refused it for quota today.
    pub exhausted: bool,
    /// The API rejected it as invalid/inactive (this run).
    pub invalid: bool,
}

impl KeyState {
    pub fn available(&self) -> bool {
        !self.exhausted && !self.invalid && self.used < DAILY_LIMIT
    }
}

#[derive(Debug, Clone, Default)]
pub struct KeyRing {
    pub keys: Vec<KeyState>,
}

impl KeyRing {
    /// `usage(id) -> (used today, exhausted today)`.
    pub fn new(keys: &[String], usage: impl Fn(&str) -> (i64, bool)) -> Self {
        let mut seen = std::collections::HashSet::new();
        let keys = keys
            .iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty() && seen.insert(k.clone()))
            .map(|key| {
                let id = key_id(&key);
                let (used, exhausted) = usage(&id);
                KeyState { key, id, used, exhausted, invalid: false }
            })
            .collect();
        KeyRing { keys }
    }

    /// The index of the key to use next (most requests left), or `None` when
    /// every key is out for today.
    pub fn next(&self) -> Option<usize> {
        self.keys
            .iter()
            .enumerate()
            .filter(|(_, k)| k.available())
            .min_by_key(|(i, k)| (k.used, *i))
            .map(|(i, _)| i)
    }

    /// Requests left today across every usable key.
    pub fn remaining(&self) -> i64 {
        self.keys.iter().filter(|k| k.available()).map(|k| DAILY_LIMIT - k.used).sum()
    }

    /// The message shown when no key can make another request.
    pub fn exhausted_message(&self) -> String {
        if self.keys.is_empty() {
            return "no BharatStock API key is configured — add one in Settings → Corporate actions".into();
        }
        let invalid = self.keys.iter().filter(|k| k.invalid).count();
        let mut msg = format!(
            "all {} API key{} have used today's {} requests (the free-tier allowance resets at \
             midnight UTC, 5:30 am IST)",
            self.keys.len(),
            if self.keys.len() == 1 { "" } else { "s" },
            DAILY_LIMIT
        );
        if invalid > 0 {
            msg.push_str(&format!(
                "; {invalid} key{} rejected as invalid — check Settings",
                if invalid == 1 { " was" } else { "s were" }
            ));
        }
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_to_the_key_with_most_left_and_stops_when_all_are_out() {
        let keys = vec!["aaaa-1111".to_string(), "bbbb-2222".into(), " aaaa-1111 ".into(), "".into()];
        let a = key_id("aaaa-1111");
        let mut ring = KeyRing::new(&keys, |id| if id == a { (10, false) } else { (3, false) });
        assert_eq!(ring.keys.len(), 2, "blank and duplicate keys dropped");
        assert_eq!(ring.next(), Some(1));
        assert_eq!(ring.remaining(), 15 + 22);
        ring.keys[1].used = 24;
        assert_eq!(ring.next(), Some(0));
        ring.keys[0].exhausted = true;
        assert_eq!(ring.next(), Some(1));
        ring.keys[1].used = DAILY_LIMIT;
        assert_eq!(ring.next(), None);
        assert!(ring.exhausted_message().contains("all 2 API keys"));
    }

    #[test]
    fn keys_are_never_shown_whole() {
        assert_eq!(mask("abcd1234efgh"), "abcd…efgh");
        assert_eq!(key_id("x").len(), 12);
        assert_ne!(key_id("x"), key_id("y"));
    }
}
