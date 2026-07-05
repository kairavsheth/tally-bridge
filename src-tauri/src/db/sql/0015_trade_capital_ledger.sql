-- Corporate-action (bonus) vouchers balance a zero-cost stock receipt with a
-- self-cancelling 1-paise movement on the investor's capital ledger. That
-- ledger is per-investor ("Cap - <investor>"), suggested at import and editable
-- on Review Trades, so trade_groups needs to remember it alongside the
-- inventory/broker ledgers.
ALTER TABLE trade_groups ADD COLUMN capital_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN capital_ledger_name TEXT;
