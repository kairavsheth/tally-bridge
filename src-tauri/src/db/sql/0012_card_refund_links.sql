-- Card refunds (ingest::card_refunds): a refund deposit, and the markup / GST
-- credited back with it, linked to the purchase it refunds. One row per
-- refund line; a link whose purchase or refund line is deleted is ignored
-- when read.
CREATE TABLE card_refund_links (
    entry_id INTEGER PRIMARY KEY REFERENCES ledger_entries(id),
    purchase_entry_id INTEGER NOT NULL REFERENCES ledger_entries(id),
    role TEXT NOT NULL CHECK (role IN ('refund', 'markup', 'gst')),
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_card_refund_links_purchase ON card_refund_links(purchase_entry_id);
