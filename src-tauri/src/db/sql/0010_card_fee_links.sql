-- Card fee lines (ingest::card_fees): a markup line and the GST on it, linked
-- by arithmetic to the purchase they were billed for. One row per fee line;
-- a link whose purchase or fee line is deleted is ignored when read.
CREATE TABLE card_fee_links (
    entry_id INTEGER PRIMARY KEY REFERENCES ledger_entries(id),
    purchase_entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    role TEXT NOT NULL CHECK (role IN ('markup', 'gst')),
    rate_bps INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_card_fee_links_purchase ON card_fee_links(purchase_entry_id);
