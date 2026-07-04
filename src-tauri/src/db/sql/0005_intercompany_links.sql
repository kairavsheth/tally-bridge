-- Intercompany / family-loan / add-on-card account linking.
--
-- Two ledgers (one per Tally company) carry each other's identity via the
-- LINKEDCOMPANY/LINKEDLEDGER UDFs (added through TDL). This table is the
-- local cache/source of truth the Settings UI manages; it's kept in sync
-- with Tally on save/delete on a best-effort basis (see
-- commands/intercompany.rs).

ALTER TABLE tally_ledgers ADD COLUMN link_group TEXT;
ALTER TABLE tally_ledgers ADD COLUMN linked_company TEXT;
ALTER TABLE tally_ledgers ADD COLUMN linked_ledger TEXT;

CREATE TABLE intercompany_links (
    id INTEGER PRIMARY KEY,
    company_a TEXT NOT NULL,
    ledger_a_guid TEXT NOT NULL,
    ledger_a_name TEXT NOT NULL,
    group_kind_a TEXT NOT NULL,          -- familyLoan | addonCard
    company_b TEXT NOT NULL,
    ledger_b_guid TEXT NOT NULL,
    ledger_b_name TEXT NOT NULL,
    group_kind_b TEXT NOT NULL,
    -- Whether the last push of both ledgers' UDFs to Tally succeeded.
    synced_to_tally INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (ledger_a_guid),
    UNIQUE (ledger_b_guid)
);
CREATE INDEX idx_intercompany_links_company_a ON intercompany_links(company_a);
CREATE INDEX idx_intercompany_links_company_b ON intercompany_links(company_b);
