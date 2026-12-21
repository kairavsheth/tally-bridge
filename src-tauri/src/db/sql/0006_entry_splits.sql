-- Split transactions: one statement entry booked against several counterpart
-- ledgers (e.g. rent + deposit received together). The entry keeps its bank
-- side; its open side is NULL while split and the lines carry the
-- counterparts (Σ amount = the entry's amount). A line may be cross-posted:
-- its ledger is then our half of an intercompany link and a generated mirror
-- entry (is_mirror = 1, mirror_source_id = the entry) books the line's amount
-- against an external head in the other company.
CREATE TABLE entry_splits (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id) ON DELETE CASCADE,
    line_no INTEGER NOT NULL,
    ledger_guid TEXT NOT NULL,
    ledger_name TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount > 0),
    note TEXT NOT NULL DEFAULT '',
    link_id INTEGER REFERENCES intercompany_links(id) ON DELETE SET NULL,
    mirror_entry_id INTEGER REFERENCES ledger_entries(id) ON DELETE SET NULL,
    UNIQUE (entry_id, line_no)
);
CREATE INDEX idx_entry_splits_entry ON entry_splits(entry_id);
CREATE INDEX idx_entry_splits_ledger ON entry_splits(ledger_guid);
