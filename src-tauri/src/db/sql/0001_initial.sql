-- Draft schema. Column details will firm up once CSV formats and voucher
-- rules are specified; treat this as the structural starting point.

CREATE TABLE statements (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    -- SHA-256 of file contents, used to refuse duplicate imports.
    file_hash TEXT NOT NULL UNIQUE,
    bank_format TEXT,
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    from_date TEXT,
    to_date TEXT
);

CREATE TABLE transactions (
    id INTEGER PRIMARY KEY,
    statement_id INTEGER NOT NULL REFERENCES statements(id) ON DELETE CASCADE,
    txn_date TEXT NOT NULL,
    narration TEXT NOT NULL,
    reference TEXT,
    -- Integer paise; positive = credit, negative = debit.
    amount INTEGER NOT NULL,
    balance INTEGER,
    -- unclassified | suggested | classified | voucherCreated | error
    status TEXT NOT NULL DEFAULT 'unclassified',
    ledger_name TEXT,
    -- rule | history | manual
    suggestion_source TEXT,
    voucher_type TEXT
);

CREATE INDEX idx_transactions_statement ON transactions(statement_id);
CREATE INDEX idx_transactions_status ON transactions(status);

CREATE TABLE rules (
    id INTEGER PRIMARY KEY,
    pattern TEXT NOT NULL,
    -- contains | exact | regex
    match_kind TEXT NOT NULL DEFAULT 'contains',
    ledger_name TEXT NOT NULL,
    voucher_type TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    -- 1 = classify without per-transaction review
    auto_apply INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Past narration -> ledger choices, feeding the suggestion engine.
CREATE TABLE classification_history (
    id INTEGER PRIMARY KEY,
    narration_key TEXT NOT NULL,
    ledger_name TEXT NOT NULL,
    use_count INTEGER NOT NULL DEFAULT 1,
    last_used_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (narration_key, ledger_name)
);

-- Cached masters fetched from Tally (companies, ledgers, voucher types...).
CREATE TABLE tally_masters (
    id INTEGER PRIMARY KEY,
    company TEXT NOT NULL,
    -- company | ledger | voucher_type | ...
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    parent TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (company, kind, name)
);

-- Audit trail of every push to Tally.
CREATE TABLE voucher_log (
    id INTEGER PRIMARY KEY,
    transaction_id INTEGER NOT NULL REFERENCES transactions(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
