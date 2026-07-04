-- A trade charge is normally a cost (positive, debited to its expense
-- ledger), but a rounding/rebate line can print as a credit (e.g. "0.31 CR")
-- that reduces what the client owes rather than adding to it. The original
-- `amount >= 0` CHECK assumed every charge was a cost and forced a credit's
-- sign to positive too, silently rendering it as a debit. Drop that
-- constraint so amount can be negative (SQLite has no ALTER ... DROP
-- CONSTRAINT, so the table is rebuilt).

ALTER TABLE trade_charges RENAME TO trade_charges_old;
DROP INDEX idx_trade_charges_group;

CREATE TABLE trade_charges (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    amount INTEGER NOT NULL,  -- paise; positive = cost (debit), negative = credit
    ledger_guid TEXT,
    ledger_name TEXT
);
CREATE INDEX idx_trade_charges_group ON trade_charges(group_id);

INSERT INTO trade_charges (id, group_id, kind, name, amount, ledger_guid, ledger_name)
SELECT id, group_id, kind, name, amount, ledger_guid, ledger_name FROM trade_charges_old;

DROP TABLE trade_charges_old;
