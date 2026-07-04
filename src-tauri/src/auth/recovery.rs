//! Recovery code: a printable, offline fallback authenticator.
//!
//! Generated once at setup as 160 bits from the OS RNG, base32-encoded
//! into 8 groups of 4 (`XXXX-XXXX-…`), shown to the user exactly once.
//! Deriving the secret is a plain HMAC — at 160 bits of entropy a
//! stretching KDF would add nothing.

use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

use super::source::{SecretSource, KIND_RECOVERY};
use crate::error::{Error, Result};

/// RFC 4648 base32 alphabet — no 0/1, so codes survive bad handwriting.
const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const GROUPS: usize = 8;
const GROUP_LEN: usize = 4;
const DOMAIN: &[u8] = b"tally-bridge recovery code v1";

pub fn generate_code() -> String {
    let mut bytes = [0u8; GROUPS * GROUP_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes
        .chunks(GROUP_LEN)
        .map(|group| {
            group
                .iter()
                // 256 is a multiple of 32, so the modulo stays uniform.
                .map(|b| ALPHABET[(b % 32) as usize] as char)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

pub struct RecoveryCodeSource {
    normalized: String,
}

impl RecoveryCodeSource {
    /// Accepts the code as the user typed it: any case, with or without
    /// separators, and with the common 0→O / 1→I misreadings corrected.
    pub fn new(code: &str) -> Result<Self> {
        let normalized: String = code
            .to_uppercase()
            .chars()
            .map(|c| match c {
                '0' => 'O',
                '1' => 'I',
                c => c,
            })
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if normalized.len() != GROUPS * GROUP_LEN
            || !normalized.bytes().all(|b| ALPHABET.contains(&b))
        {
            return Err(Error::Auth(
                "that does not look like a recovery code (expected 8 groups of 4 characters)".into(),
            ));
        }
        Ok(Self { normalized })
    }
}

impl SecretSource for RecoveryCodeSource {
    fn label(&self) -> &str {
        "Recovery code"
    }

    fn kind(&self) -> &'static str {
        KIND_RECOVERY
    }

    fn hmac_secret(&self, salt: &[u8; 32]) -> Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN);
        hasher.update(self.normalized.as_bytes());
        let key = hasher.finalize();

        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .expect("HMAC accepts any key length");
        mac.update(salt);
        Ok(mac.finalize().into_bytes().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_code_has_expected_shape() {
        let code = generate_code();
        let groups: Vec<&str> = code.split('-').collect();
        assert_eq!(groups.len(), GROUPS);
        for g in groups {
            assert_eq!(g.len(), GROUP_LEN);
            assert!(g.bytes().all(|b| ALPHABET.contains(&b)));
        }
        assert_ne!(generate_code(), code, "codes must be random");
    }

    #[test]
    fn normalization_is_forgiving() {
        let a = RecoveryCodeSource::new("ABCD-EFGH-IJKL-MNOP-QRST-UVWX-YZ23-4567").unwrap();
        let b = RecoveryCodeSource::new("abcd efgh 1jkl mn0p qrst uvwx yz23 4567").unwrap();
        let salt = [9u8; 32];
        assert_eq!(a.hmac_secret(&salt).unwrap(), b.hmac_secret(&salt).unwrap());
    }

    #[test]
    fn different_codes_release_different_secrets() {
        let a = RecoveryCodeSource::new("ABCD-EFGH-IJKL-MNOP-QRST-UVWX-YZ23-4567").unwrap();
        let b = RecoveryCodeSource::new("ABCD-EFGH-IJKL-MNOP-QRST-UVWX-YZ23-4562").unwrap();
        let salt = [9u8; 32];
        assert_ne!(a.hmac_secret(&salt).unwrap(), b.hmac_secret(&salt).unwrap());
    }

    #[test]
    fn malformed_codes_are_rejected() {
        assert!(RecoveryCodeSource::new("").is_err());
        assert!(RecoveryCodeSource::new("ABCD-EFGH").is_err());
        // Right length, invalid characters (8/9 are not in the alphabet).
        assert!(RecoveryCodeSource::new("ABCD-EFGH-IJKL-MNOP-QRST-UVWX-YZ23-4589").is_err());
    }
}
