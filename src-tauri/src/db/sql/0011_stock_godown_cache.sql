-- Tally stock-item and godown caches (per company, TTL like the ledger
-- cache), plus the trade group's godown.
--
-- Voucher XML references stock items and godowns by NAME, so the name is
-- the key; the GUID is kept only as cache metadata. Godowns represent the
-- brokers/demat accounts the holdings sit in.

CREATE TABLE tally_stock_items (
    company TEXT NOT NULL,
    name TEXT NOT NULL,
    guid TEXT,
    fetched_at TEXT,
    PRIMARY KEY (company, name)
);

CREATE TABLE tally_godowns (
    company TEXT NOT NULL,
    name TEXT NOT NULL,
    guid TEXT,
    fetched_at TEXT,
    PRIMARY KEY (company, name)
);

-- Which godown (broker/demat) a trade group's holdings sit in — suggested
-- from the broker name at import, editable on the review screen.
ALTER TABLE trade_groups ADD COLUMN godown TEXT;
