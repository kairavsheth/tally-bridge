-- Key figures pulled from a statement's summary block at import time.
-- Money is signed integer paise; counts are plain integers. All nullable —
-- a statement may not carry a summary.
ALTER TABLE statements ADD COLUMN opening_balance INTEGER;
ALTER TABLE statements ADD COLUMN closing_balance INTEGER;
ALTER TABLE statements ADD COLUMN total_debits INTEGER;
ALTER TABLE statements ADD COLUMN total_credits INTEGER;
ALTER TABLE statements ADD COLUMN debit_count INTEGER;
ALTER TABLE statements ADD COLUMN credit_count INTEGER;
