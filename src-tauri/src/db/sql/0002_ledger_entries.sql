-- Statement imports now record which company/ledger they were imported
-- into and the entity (account/card no) extracted from the file.
ALTER TABLE statements ADD COLUMN company TEXT;
ALTER TABLE statements ADD COLUMN bank_ledger TEXT;
ALTER TABLE statements ADD COLUMN entity TEXT;

-- The draft `transactions` table is replaced by double-entry style
-- `ledger_entries`. Nothing shipped against the old shape.
DROP TABLE voucher_log;
DROP TABLE transactions;

CREATE TABLE ledger_entries (
    id INTEGER PRIMARY KEY,
    statement_id INTEGER NOT NULL REFERENCES statements(id) ON DELETE CASCADE,
    entry_date TEXT NOT NULL,
    -- Double entry: a bank-statement Cr (deposit) puts the bank ledger on
    -- the debit side and leaves credit_ledger for the source; a Dr
    -- (withdrawal) puts the bank ledger on the credit side. The open side
    -- is blank until classified (or autofilled by an auto-apply rule).
    credit_ledger TEXT,
    debit_ledger TEXT,
    -- Always positive integer paise; direction is carried by the ledgers.
    amount INTEGER NOT NULL CHECK (amount >= 0),
    narration TEXT NOT NULL,
    -- incomplete (default) | valid
    status TEXT NOT NULL DEFAULT 'incomplete',
    -- Voucher id/GUID in Tally once pushed; NULL until then.
    tally_voucher_id TEXT,
    -- JSON: { "raw": [original row fields], "suggested": [{ledger, source, ...}] }
    metadata TEXT NOT NULL DEFAULT '{}'
);

CREATE INDEX idx_ledger_entries_statement ON ledger_entries(statement_id);
CREATE INDEX idx_ledger_entries_status ON ledger_entries(status);

CREATE TABLE voucher_log (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
