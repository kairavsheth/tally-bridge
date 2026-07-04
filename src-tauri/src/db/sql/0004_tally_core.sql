-- Core redesign for Tally integration, idempotent imports, soft deletes,
-- contra detection, and (schema-only) cross-company mirrors.
--
-- Nothing is shipped in production yet, so the draft `statements` /
-- `ledger_entries` / `voucher_log` / `tally_masters` tables are rebuilt
-- rather than patched piecemeal.

DROP TABLE IF EXISTS voucher_log;
DROP TABLE IF EXISTS ledger_entries;
DROP TABLE IF EXISTS statements;
DROP TABLE IF EXISTS tally_masters;

-- Cached Tally companies. Refreshed on demand; staleness (TTL) is judged in
-- the app against `fetched_at`, and a stale cache is still usable when Tally
-- is unreachable (with a warning).
CREATE TABLE tally_companies (
    name TEXT PRIMARY KEY,
    guid TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Cached Tally ledgers. The GUID is the canonical reference used everywhere
-- else; name/parent/balances are cache and may be refreshed on demand.
CREATE TABLE tally_ledgers (
    guid TEXT PRIMARY KEY,
    company TEXT NOT NULL,
    name TEXT NOT NULL,
    parent TEXT,                         -- account group, e.g. "Bank Accounts"
    is_bank INTEGER NOT NULL DEFAULT 0,  -- in a Bank or Bank OD group
    bank_account_no TEXT,                -- from <BANKDETAILS>, may be masked
    opening_balance INTEGER,             -- paise, Tally book balance
    closing_balance INTEGER,             -- paise
    fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (company, name)
);
CREATE INDEX idx_tally_ledgers_company ON tally_ledgers(company);

CREATE TABLE statements (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    -- SHA-256 of file contents; refuses exact duplicate files.
    file_hash TEXT NOT NULL UNIQUE,
    company TEXT NOT NULL,
    -- The imported account's ledger, referenced by GUID.
    bank_ledger_guid TEXT NOT NULL,
    -- Account/card number extracted from the file, and whether it was
    -- confirmed against the ledger's <BANKDETAILS>.
    entity TEXT,
    entity_verified INTEGER NOT NULL DEFAULT 0,
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    from_date TEXT,
    to_date TEXT,
    -- Figures pulled from the statement summary (signed paise; counts plain).
    opening_balance INTEGER,
    closing_balance INTEGER,
    total_debits INTEGER,
    total_credits INTEGER,
    debit_count INTEGER,
    credit_count INTEGER,
    -- Import allowed despite a failed balance/entity check.
    overridden INTEGER NOT NULL DEFAULT 0,
    override_comment TEXT
);

CREATE TABLE ledger_entries (
    id INTEGER PRIMARY KEY,
    statement_id INTEGER NOT NULL REFERENCES statements(id) ON DELETE CASCADE,
    entry_date TEXT NOT NULL,

    -- Double entry by GUID; names cached for display only (GUID is truth).
    -- A bank-statement Cr (deposit) puts the bank ledger on the debit side;
    -- a Dr (withdrawal) puts it on the credit side. The open (counterpart)
    -- side stays NULL until classified.
    debit_ledger_guid TEXT,
    credit_ledger_guid TEXT,
    debit_ledger_name TEXT,
    credit_ledger_name TEXT,
    -- The side representing the imported account is locked from edits. For a
    -- merged contra both sides are locked (narration stays editable).
    debit_locked INTEGER NOT NULL DEFAULT 0,
    credit_locked INTEGER NOT NULL DEFAULT 0,

    amount INTEGER NOT NULL CHECK (amount >= 0), -- positive paise; side carries direction
    narration TEXT NOT NULL,
    running_balance INTEGER,                     -- statement running balance, if present

    -- incomplete (counterpart unset) | valid (both sides set)
    status TEXT NOT NULL DEFAULT 'incomplete',

    -- Idempotency. txn_ref is the statement's unique transaction number when
    -- usable; occurrence_index is the n-th of identical (date, particulars,
    -- amount) within the file when there is no usable ref. dedupe_key is the
    -- canonical per-account identity used to catch overlaps across statements.
    txn_ref TEXT,
    occurrence_index INTEGER NOT NULL DEFAULT 0,
    dedupe_key TEXT NOT NULL,

    -- Soft delete. Skipping a transaction from a statement is a deletion.
    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_comment TEXT,
    deleted_at TEXT,

    -- Override (e.g. imported despite a duplicate/contra flag).
    overridden INTEGER NOT NULL DEFAULT 0,
    override_comment TEXT,

    -- Contra: none | potential | merged | superseded. partner points at the
    -- counterpart entry (the other account's matching side).
    contra_status TEXT NOT NULL DEFAULT 'none',
    contra_partner_id INTEGER REFERENCES ledger_entries(id),

    -- Cross-company mirror (schema only for now): a mirror copies a source
    -- entry into another company's books.
    is_mirror INTEGER NOT NULL DEFAULT 0,
    mirror_source_id INTEGER REFERENCES ledger_entries(id),

    tally_voucher_id TEXT,                       -- set once pushed (future)
    -- JSON: { "raw": [...], "suggested": [{ledger, source, ...}], ... }
    metadata TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_entries_statement ON ledger_entries(statement_id);
CREATE INDEX idx_entries_status ON ledger_entries(status);
CREATE INDEX idx_entries_contra ON ledger_entries(contra_status);
CREATE INDEX idx_entries_dedupe ON ledger_entries(dedupe_key);
-- Idempotency guarantee: an account holds a given transaction identity at
-- most once while active. Soft-deleted/skipped rows are exempt, so the same
-- identity can exist as a deleted "skipped" record plus one active record.
CREATE UNIQUE INDEX idx_entries_dedupe_active
    ON ledger_entries(dedupe_key) WHERE deleted = 0;

CREATE TABLE voucher_log (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Rules now reference their counterpart ledger by GUID (name stays cached).
ALTER TABLE rules ADD COLUMN ledger_guid TEXT;
