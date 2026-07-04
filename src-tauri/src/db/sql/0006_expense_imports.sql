-- Expense-report imports. An expense report (from an expense-tracker app)
-- carries the classification metadata a bank statement lacks: category,
-- tags, comments. Importing one matches its rows against already-imported
-- statement entries and enriches them (narration, counterpart suggestion,
-- stored category/tags). Only matched rows are persisted as enrichment;
-- unmatched rows are reported but not stored.
--
-- This table is the audit trail / idempotency guard for those imports: one
-- row per applied expense file (whole-file SHA-256, like statements). The
-- enrichment itself lives on the affected `ledger_entries` (narration,
-- counterpart, and `metadata.expense`).
CREATE TABLE expense_imports (
    id INTEGER PRIMARY KEY,
    file_name TEXT NOT NULL,
    file_hash TEXT NOT NULL UNIQUE,
    company TEXT NOT NULL,
    imported_at TEXT NOT NULL DEFAULT (datetime('now')),
    -- How many statement entries this report enriched.
    matched_count INTEGER NOT NULL DEFAULT 0
);
