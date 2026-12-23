-- A split line may be negative (a deduction netted inside the receipt or
-- payment, e.g. stamp duty withheld from a redemption): it then books on the
-- bank's own side. Only a zero line is meaningless. SQLite can't alter a
-- CHECK, so the table is rebuilt.
CREATE TABLE entry_splits_new (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id) ON DELETE CASCADE,
    line_no INTEGER NOT NULL,
    ledger_guid TEXT NOT NULL,
    ledger_name TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK (amount <> 0),
    note TEXT NOT NULL DEFAULT '',
    link_id INTEGER REFERENCES intercompany_links(id) ON DELETE SET NULL,
    mirror_entry_id INTEGER REFERENCES ledger_entries(id) ON DELETE SET NULL,
    UNIQUE (entry_id, line_no)
);
INSERT INTO entry_splits_new (id, entry_id, line_no, ledger_guid, ledger_name, amount, note, link_id, mirror_entry_id)
    SELECT id, entry_id, line_no, ledger_guid, ledger_name, amount, note, link_id, mirror_entry_id FROM entry_splits;
DROP TABLE entry_splits;
ALTER TABLE entry_splits_new RENAME TO entry_splits;
CREATE INDEX idx_entry_splits_entry ON entry_splits(entry_id);
CREATE INDEX idx_entry_splits_ledger ON entry_splits(ledger_guid);
