//! Which build this is: the real app or the side-by-side **test** build
//! (`tauri.test.conf.json`, identifier [`TEST_IDENTIFIER`]). Set once at
//! startup from the app identifier; see `docs/test-builds.md`.

use std::sync::OnceLock;

/// The test build's app identifier.
pub const TEST_IDENTIFIER: &str = "com.tallybridge.test";

static TEST: OnceLock<bool> = OnceLock::new();

/// Record the build from the app identifier. Later calls are ignored.
pub fn init(identifier: &str) {
    let _ = TEST.set(identifier == TEST_IDENTIFIER);
}

/// Is this the test build? `false` until [`init`] runs (tests, real app).
pub fn is_test() -> bool {
    TEST.get().copied().unwrap_or(false)
}
