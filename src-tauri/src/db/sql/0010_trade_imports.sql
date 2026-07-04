-- Trade import: broker contract notes / transaction reports.
--
-- The unit of storage is the *trade group*: trades whose charges are
-- aggregated (one contract note, or one report row with its own charge
-- columns) and which will later become one Tally voucher. Trades are
-- idempotent on broker|demat|share|date|investor (`trade_lines.dedupe_key`);
-- a clash between imports is resolved by the user keeping one side whole —
-- the losing group is soft-deleted (charges are aggregated, so groups never
-- split).

CREATE TABLE trade_imports (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL UNIQUE,   -- whole-file idempotency (SHA-256)
    broker TEXT NOT NULL DEFAULT '',  -- normalized slug (zerodha | nj | groww | …)
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    group_count INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE trade_groups (
    id INTEGER PRIMARY KEY,
    import_id INTEGER NOT NULL REFERENCES trade_imports(id),
    broker TEXT NOT NULL,             -- normalized slug
    investor TEXT NOT NULL,           -- client name as printed
    demat TEXT,                       -- BOID / UCC when the document carries one
    trade_date TEXT NOT NULL,
    contract_no TEXT,
    source_kind TEXT NOT NULL,        -- contractNote | report
    company TEXT,                     -- matched/chosen Tally company
    broker_ledger_guid TEXT,          -- party ledger for the pay-in/pay-out obligation
    broker_ledger_name TEXT,
    shares_ledger_guid TEXT,          -- inventory always books under a Shares ledger
    shares_ledger_name TEXT,
    net_obligation INTEGER,           -- net receivable/(payable) as printed, signed paise
    narration TEXT,
    tally_voucher_id TEXT,            -- set once pushed; the group becomes read-only
    deleted INTEGER NOT NULL DEFAULT 0,
    deleted_comment TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_trade_groups_import ON trade_groups(import_id);
CREATE INDEX idx_trade_groups_date ON trade_groups(trade_date);

CREATE TABLE trade_lines (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    isin TEXT,
    symbol TEXT NOT NULL,
    security_name TEXT,
    action TEXT NOT NULL,             -- buy | sell | corporateAction
    corporate_action TEXT,            -- BONUS | DE-MERGE | SPLIT | … (as printed)
    quantity INTEGER NOT NULL CHECK (quantity >= 0),
    rate INTEGER NOT NULL,            -- per-unit price, 1e-4 rupees (4 dp WAP precision)
    amount INTEGER NOT NULL CHECK (amount >= 0),  -- paise
    exchange TEXT,
    order_no TEXT,
    trade_ref TEXT,
    stock_item TEXT NOT NULL,         -- Tally stock item (defaults to symbol; editable)
    dedupe_key TEXT NOT NULL          -- broker|demat|share|date|investor (normalized)
);
CREATE INDEX idx_trade_lines_group ON trade_lines(group_id);
CREATE INDEX idx_trade_lines_dedupe ON trade_lines(dedupe_key);

CREATE TABLE trade_charges (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    kind TEXT NOT NULL,               -- brokerage | stt | stampDuty | gst* | … | other
    name TEXT NOT NULL,               -- charge label as printed
    amount INTEGER NOT NULL CHECK (amount >= 0),  -- paise
    ledger_guid TEXT,                 -- each charge books to its own expense ledger
    ledger_name TEXT
);
CREATE INDEX idx_trade_charges_group ON trade_charges(group_id);
