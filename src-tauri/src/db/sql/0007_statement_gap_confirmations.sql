-- A gap between two imported statements of a bank account that the user has
-- confirmed had no transactions (e.g. a dormant account, a bank that skips a
-- month with no activity). The confirmed span counts as covered: it no longer
-- shows as a gap on Statements / Home / Push to Tally. Undone by deleting the
-- row. `after` / `before` are the gap as it was confirmed (coverage stopped on
-- `after`, resumed on `before`); the days strictly between them are covered.
CREATE TABLE statement_gap_confirmations (
    id INTEGER PRIMARY KEY,
    bank_ledger_guid TEXT NOT NULL,
    after_date TEXT NOT NULL,
    before_date TEXT NOT NULL,
    comment TEXT NOT NULL DEFAULT '',
    confirmed_at TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (bank_ledger_guid, after_date, before_date)
);
