-- Mobile sync (txnTracker Android app). See docs/mobile-protocol/PROTOCOL.md.
--
-- Change sequence: ONE monotonic counter, `settings` key `mobile.seq`
-- (db::mobile::next_seq). It is bumped inside the same transaction as the row
-- write it stamps, and stamped on every row the phone can pull (`seq` columns
-- below). Epoch-millisecond integers are used for all time columns here.

-- A paired phone. `cert_sha256` is the SHA-256 of its client certificate (DER),
-- 64 lowercase hex chars.
CREATE TABLE devices (
    id TEXT PRIMARY KEY,                 -- UUID assigned at pairing
    name TEXT NOT NULL,
    company TEXT NOT NULL,               -- company GUID chosen at pairing
    person TEXT NOT NULL,                -- person label (add-on card holder check)
    cert_sha256 TEXT NOT NULL UNIQUE,
    paired_at INTEGER NOT NULL,
    last_sync_at INTEGER,
    last_addr TEXT,
    app_version TEXT,
    rules_version TEXT,
    protocol INTEGER NOT NULL DEFAULT 1,
    revoked_at INTEGER,
    revoked_comment TEXT,                -- the desktop user's required reason
    sms_sync_enabled INTEGER NOT NULL DEFAULT 1
);

-- One row per phone transaction (uuid is phone-generated, owned by the device
-- that first pushed it). `facts`/`input` hold the pushed JSON (facts without the
-- sms object, which has its own column); the rest is desktop-owned match state.
CREATE TABLE mobile_txns (
    uuid TEXT PRIMARY KEY,
    device_id TEXT NOT NULL REFERENCES devices(id),
    rev INTEGER NOT NULL,                -- highest phone rev processed
    company TEXT NOT NULL,               -- the device's company GUID
    ledger_guid TEXT,                    -- bound ledger for the account
    match_ledger_guid TEXT,              -- = ledger_guid, except add-on cards (parent card)
    institution TEXT,
    account_tail TEXT,
    account_kind TEXT NOT NULL,
    entry_date TEXT NOT NULL,            -- facts.txnDate (YYYY-MM-DD, IST)
    txn_at INTEGER NOT NULL,
    amount INTEGER NOT NULL,             -- abs paise
    deposit INTEGER NOT NULL,            -- 1 = cr
    counterparty TEXT,
    merchant_key TEXT NOT NULL,
    reference TEXT,
    ref_type TEXT,
    balance INTEGER,
    currency TEXT NOT NULL DEFAULT 'INR',
    pattern_uid TEXT,
    facts TEXT NOT NULL,                 -- JSON, protocol Facts minus `sms`
    input TEXT NOT NULL,                 -- JSON, protocol Input (category resolved to an id)
    review_state TEXT NOT NULL,
    sms TEXT,                            -- JSON {sender, body, receivedAt} or NULL
    status TEXT NOT NULL,                -- unbound|pending|ambiguous|matched|unmatched|duplicate|ignored|rejected
    status_reason TEXT,
    matched_entry_id INTEGER REFERENCES ledger_entries(id),
    matched_on TEXT,                     -- which rule linked it (reference|rows|manual)
    applied_rev INTEGER,
    duplicate_of TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_comment TEXT,
    dismissed_comment TEXT,              -- the desktop user's reason for dismissing an unmatched row
    seq INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_mobile_txns_seq ON mobile_txns(device_id, seq);
CREATE INDEX idx_mobile_txns_match ON mobile_txns(match_ledger_guid, entry_date, amount);
CREATE INDEX idx_mobile_txns_entry ON mobile_txns(matched_entry_id);

-- Account bindings: (institution, tail, kind) in a company -> a Tally ledger.
-- A row with ledger_guid NULL is not a binding yet (just a stored proposal).
-- `deleted` is a tombstone so the phone can drop the binding locally.
CREATE TABLE mobile_accounts (
    id INTEGER PRIMARY KEY,
    company TEXT NOT NULL,
    institution TEXT NOT NULL,
    tail TEXT NOT NULL,
    kind TEXT NOT NULL,
    ledger_guid TEXT,                    -- NULL while only a phone proposal awaits review
    proposed_ledger_guid TEXT,           -- phone's proposal that failed auto-accept (pending review)
    source TEXT NOT NULL,                -- auto | phone | desktop
    deleted INTEGER NOT NULL DEFAULT 0,
    seq INTEGER NOT NULL,
    UNIQUE(company, institution, tail, kind)
);
CREATE INDEX idx_mobile_accounts_seq ON mobile_accounts(company, seq);

CREATE TABLE mobile_categories (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    seq INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_mobile_categories_name ON mobile_categories(lower(name));
CREATE INDEX idx_mobile_categories_seq ON mobile_categories(seq);

-- One-time pairing tokens, stored as SHA-256 hex (the plain token lives only
-- in the QR code).
CREATE TABLE pairing_tokens (
    token_hash TEXT PRIMARY KEY,
    company TEXT NOT NULL,
    person TEXT NOT NULL,
    device_label TEXT,
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    device_id TEXT REFERENCES devices(id) -- the device registered by this token
);
