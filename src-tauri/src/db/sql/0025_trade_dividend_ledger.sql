-- The dividend income ledger a buyback group books its proceeds to: since
-- 1 Oct 2024 buyback consideration is taxed as a deemed dividend in the
-- shareholder's hands and the cost of the shares becomes a capital loss.
-- Filled from the company's routine "Dividend income ledger".
ALTER TABLE trade_groups ADD COLUMN dividend_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN dividend_ledger_name TEXT;
