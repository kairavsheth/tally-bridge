-- Corporate actions correlate by exchange TICKER, not ISIN (an ISIN changes on
-- a split / consolidation / demerger …). A stock item's NSE and BSE tickers
-- live in Tally custom fields (TDL `tdl/TallyBridgeTickers.txt`, UDFs TBNSE /
-- TBBSE); a security is keyed "NSE:SYMBOL" (else "BSE:SYMBOL").
--
-- The ISIN-keyed tables of 0024 are rebuilt (the module had not been used with
-- live data yet — nothing to carry over). API usage is kept.

DROP TABLE IF EXISTS corporate_action_holdings;
DROP TABLE IF EXISTS corporate_actions;
DROP TABLE IF EXISTS ca_stocks;
DROP TABLE IF EXISTS ca_stock_items;

-- Per-security API identity + fetch cursor.
CREATE TABLE ca_stocks (
    security TEXT PRIMARY KEY,        -- "NSE:RELIANCE" / "BSE:XYZ"
    exchange TEXT,                    -- the listing the API answered for (NSE | BSE)
    symbol TEXT,
    company_name TEXT,                -- API company name, shown next to the Tally name
    isin TEXT,                        -- the listing's current ISIN (informational)
    resolved_at TEXT,
    -- The user confirmed that this security's Tally stock item(s) and the API
    -- company are the same despite a weak name match.
    confirmed INTEGER NOT NULL DEFAULT 0,
    last_ex_date TEXT,                -- cursor: newest ex-date fetched so far
    refetch_from TEXT,                -- set by "refetch from …": the next fetch starts here
    last_fetched_at TEXT,
    last_error TEXT
);

CREATE TABLE corporate_actions (
    id INTEGER PRIMARY KEY,
    security TEXT NOT NULL,
    isin TEXT,                        -- current ISIN when known (informational)
    symbol TEXT,
    company_name TEXT,
    action_type TEXT NOT NULL,
    kind TEXT NOT NULL,               -- bonus | split | rights | buyback | demerger | merger | other
    subject TEXT NOT NULL,
    ex_date TEXT,
    record_date TEXT,
    ratio_from REAL,
    ratio_to REAL,
    face_value REAL,
    raw TEXT NOT NULL,
    inputs TEXT NOT NULL DEFAULT '{}',
    ignored INTEGER NOT NULL DEFAULT 0,
    ignore_comment TEXT,
    fetched_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (security, action_type, ex_date, subject)
);
CREATE INDEX idx_corporate_actions_ex ON corporate_actions(ex_date);

CREATE TABLE corporate_action_holdings (
    id INTEGER PRIMARY KEY,
    action_id INTEGER NOT NULL REFERENCES corporate_actions(id),
    company TEXT NOT NULL,
    stock_item TEXT NOT NULL,
    godown TEXT NOT NULL,
    eligible_qty INTEGER NOT NULL,
    warning TEXT,
    participated INTEGER,
    inputs TEXT NOT NULL DEFAULT '{}',
    group_id INTEGER REFERENCES trade_groups(id),
    UNIQUE (action_id, company, stock_item, godown)
);
CREATE INDEX idx_ca_holdings_action ON corporate_action_holdings(action_id);

-- Stock items held since the last fetch and how each mapped (replaced per
-- fetch) — the Stock mapping list.
CREATE TABLE ca_stock_items (
    company TEXT NOT NULL,
    stock_item TEXT NOT NULL,
    nse TEXT,
    bse TEXT,
    security TEXT,
    -- ok | filled | missing | unlisted | duplicate | notFound | mismatch | needsConfirmation | error
    status TEXT NOT NULL,
    detail TEXT,
    suggestions TEXT,                 -- JSON [TickerSuggestion] for a missing / unlisted ticker
    PRIMARY KEY (company, stock_item)
);
