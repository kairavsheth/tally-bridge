-- Contra / fund-transfer signature lookup + fund-transfer linking.
--
-- A transfer between two of our accounts shows on both statements, but often
-- only one side's narration names the other account, and the two statements
-- are imported at different times. When a potential contra/fund-transfer row
-- is imported and its opposite side is not yet present, it leaves a
-- *signature* here. A later import looks itself up — by its own account, the
-- inverted direction, the same date and amount — to discover the waiting
-- partner even when its own narration says nothing.
--
--   originating entry A (mentions B):  counterpart_guid = B, direction = A's
--   importing  entry B (own = B):      match counterpart_guid = B AND
--                                       direction = invert(B's direction)
-- Since A and B are opposite sides, invert(B's direction) == A's direction.

CREATE TABLE transfer_signatures (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    company TEXT NOT NULL,              -- originating entry's company
    own_guid TEXT NOT NULL,            -- originating entry's bank ledger
    counterpart_guid TEXT NOT NULL,    -- the account named in the narration
    counterpart_company TEXT NOT NULL, -- company that account belongs to
    entry_date TEXT NOT NULL,
    amount INTEGER NOT NULL,           -- abs paise
    direction TEXT NOT NULL,           -- 'cr' (deposit) | 'dr' (withdrawal)
    kind TEXT NOT NULL,                -- 'contra' | 'fundTransfer'
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_transfer_sig_lookup
    ON transfer_signatures(counterpart_guid, entry_date, amount, direction);
CREATE INDEX idx_transfer_sig_entry ON transfer_signatures(entry_id);

-- Fund transfers cross company boundaries, so (unlike a contra) the two sides
-- cannot collapse into one voucher — both entries stay, cross-referenced.
ALTER TABLE ledger_entries ADD COLUMN fund_transfer_status TEXT NOT NULL DEFAULT 'none';
    -- none | potential | linked
ALTER TABLE ledger_entries ADD COLUMN fund_transfer_partner_id INTEGER REFERENCES ledger_entries(id);
