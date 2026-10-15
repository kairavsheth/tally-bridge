-- User-configured group roles (Settings → Tally groups) replace the
-- hard-coded group-name guesses. The cache keeps each company's group tree
-- (account groups + stock groups, with parents) so a role picked at a group
-- also covers its subgroups, and stores each master's derived roles/flags,
-- recomputed whenever the masters, the groups or the settings change
-- (`db::cache::reclassify`).

CREATE TABLE tally_groups (
    company TEXT NOT NULL,
    -- 'ledger' (account group) | 'stock' (stock group)
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    parent TEXT,
    fetched_at TEXT,
    PRIMARY KEY (company, kind, name)
);

ALTER TABLE tally_ledgers ADD COLUMN is_od INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tally_ledgers ADD COLUMN is_cash INTEGER NOT NULL DEFAULT 0;
-- Comma-separated role keys (`group_roles::ROLES`).
ALTER TABLE tally_ledgers ADD COLUMN roles TEXT NOT NULL DEFAULT '';

ALTER TABLE tally_stock_items ADD COLUMN parent TEXT;
ALTER TABLE tally_stock_items ADD COLUMN roles TEXT NOT NULL DEFAULT '';
