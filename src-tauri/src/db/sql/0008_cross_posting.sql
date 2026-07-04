-- Cross-posting: a company's transaction booked under another company.
--
-- Like a fund transfer, a cross-posting is two cross-referenced entries — but
-- the cross-posted company has no statement of its own, so the second entry is
-- a generated **mirror** (reuses the schema-only is_mirror / mirror_source_id
-- columns from 0004) attached to a synthetic per-company statement. The paying
-- entry's open side is a Family Loans / Add-on Cards ledger (one half of an
-- intercompany link); the mirror's open side is an external ledger in the
-- cross-posted company.

ALTER TABLE ledger_entries ADD COLUMN cross_post_status TEXT NOT NULL DEFAULT 'none'; -- none | posted
ALTER TABLE ledger_entries ADD COLUMN cross_post_partner_id INTEGER REFERENCES ledger_entries(id);
CREATE INDEX idx_entries_cross_post ON ledger_entries(cross_post_status);
