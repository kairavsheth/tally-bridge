# Mobile sync protocol, v1

These files are the source of truth for the txnTracker (Android) <-> Tally
Bridge (desktop) sync contract:

- `PROTOCOL.md` - normative wire contract
- `fixtures/*.json` - one example per request and response, and error envelopes
- `merchant_key_cases.json` - reference vectors for the phone-side merchant key
- `direction_table.json` - engine `transactionType` (+ income flag) -> `cr`/`dr`/`notTransaction`, plus the keyword lists and `directionSource` rules for a null/unknown type

They are mirrored into the txnTracker repo's `protocol/` directory. Change them
here first and copy them across; the two copies must stay byte-identical.

Both sides must have tests that load the fixtures: the desktop's
`src-tauri/tests/mobile_protocol_fixtures.rs` checks structure today and will
replay them against the sync handlers; the Android side loads the same files
against its Kotlin client and its merchant-key and direction functions.
