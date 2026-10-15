-- Corporate actions fetched from the BharatStock market-data API.
--
-- Stocks are correlated by ISIN only: the ISIN comes from a custom field on
-- the Tally stock item (TDL `tdl/TallyBridgeISIN.txt`, UDF `TBISIN`), and is
-- resolved once against the API (`/v1/stocks/{isin}` must echo the same ISIN)
-- before any of its corporate actions are fetched.

-- Per-ISIN API identity + fetch cursor.
CREATE TABLE ca_stocks (
    isin TEXT PRIMARY KEY,
    symbol TEXT,                      -- API symbol (as resolved by ISIN)
    exchange TEXT,                    -- NSE | BSE (disambiguates shared tickers)
    company_name TEXT,                -- API company name, shown next to the Tally name
    resolved_at TEXT,
    -- The user confirmed that this ISIN's Tally stock item(s) and the API
    -- company are the same security despite a weak name match.
    confirmed INTEGER NOT NULL DEFAULT 0,
    last_ex_date TEXT,                -- cursor: newest ex-date fetched so far
    refetch_from TEXT,                -- set by "refetch from …": the next fetch starts here
    last_fetched_at TEXT,
    last_error TEXT
);

-- One corporate action of one security. Shared across every company and
-- godown that held it (the per-holding rows are below).
CREATE TABLE corporate_actions (
    id INTEGER PRIMARY KEY,
    isin TEXT NOT NULL,
    symbol TEXT,
    company_name TEXT,
    action_type TEXT NOT NULL,        -- the API's type (bonus | split | rights | buyback | other)
    kind TEXT NOT NULL,               -- bonus | split | rights | buyback | demerger | merger | other (user-editable)
    subject TEXT NOT NULL,
    ex_date TEXT,
    record_date TEXT,
    ratio_from REAL,
    ratio_to REAL,
    face_value REAL,
    raw TEXT NOT NULL,                -- the API item as received (JSON)
    inputs TEXT NOT NULL DEFAULT '{}',-- action-level inputs (JSON: ratio, cost %, new stock item, rate)
    ignored INTEGER NOT NULL DEFAULT 0,
    ignore_comment TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (isin, action_type, ex_date, subject)
);
CREATE INDEX idx_corporate_actions_ex ON corporate_actions(ex_date);

-- Who held the security when it went ex: one row per (company, stock item,
-- godown) with a positive holding at the close of the day before the ex-date.
CREATE TABLE corporate_action_holdings (
    id INTEGER PRIMARY KEY,
    action_id INTEGER NOT NULL REFERENCES corporate_actions(id),
    company TEXT NOT NULL,
    stock_item TEXT NOT NULL,
    godown TEXT NOT NULL,
    eligible_qty INTEGER NOT NULL,
    warning TEXT,                     -- e.g. the holding moved after the ex-date
    participated INTEGER,             -- rights / buyback: NULL unanswered, 0 no, 1 yes
    inputs TEXT NOT NULL DEFAULT '{}',-- per-holding inputs (JSON: qty, rate, ledger, new stock item)
    group_id INTEGER REFERENCES trade_groups(id), -- the generated voucher group
    UNIQUE (action_id, company, stock_item, godown)
);
CREATE INDEX idx_ca_holdings_action ON corporate_action_holdings(action_id);

-- The stock items held since the last fetch and how each mapped to an ISIN
-- (replaced on every fetch) — powers the Stock mapping list.
CREATE TABLE ca_stock_items (
    company TEXT NOT NULL,
    stock_item TEXT NOT NULL,
    isin TEXT,                        -- the TBISIN field (as typed, upper-cased)
    status TEXT NOT NULL,             -- ok | missing | invalid | duplicate | notFound | mismatch | needsConfirmation | error
    detail TEXT,
    PRIMARY KEY (company, stock_item)
);

-- Daily request count per API key (UTC day). `exhausted` = the API refused
-- the key for the day (quota hit) even if our own count is lower.
CREATE TABLE ca_api_usage (
    key_id TEXT NOT NULL,             -- SHA-256 prefix of the key (never the key)
    day TEXT NOT NULL,                -- YYYY-MM-DD, UTC
    count INTEGER NOT NULL DEFAULT 0,
    exhausted INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (key_id, day)
);
