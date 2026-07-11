-- Capital-gains booking on share trades.
--
-- A charge on a trade can be **deductible** from capital gains (everything but
-- STT, by default). `deductible` (1/0) toggles this per charge. On a BUY the
-- deductible charges fold into the stock item's cost of acquisition (as
-- additional cost); on a SELL they reduce the computed capital gain, which is
-- booked in a separate capital-gains voucher.
--
-- A group's aggregated charges are split across its scrips (trade lines) by a
-- per-charge method: `split_method` = 'evenly' | 'proportional' | 'custom'
-- (brokerage defaults to evenly, everything else proportionally by value). For
-- 'custom', `split_custom` is a JSON object mapping a trade_line id (as a
-- string) to that scrip's share of the charge in paise.
ALTER TABLE trade_charges ADD COLUMN deductible INTEGER NOT NULL DEFAULT 1;
ALTER TABLE trade_charges ADD COLUMN split_method TEXT NOT NULL DEFAULT 'proportional';
ALTER TABLE trade_charges ADD COLUMN split_custom TEXT;

-- Backfill sensible defaults for charges already imported: STT is not
-- deductible, brokerage splits evenly.
UPDATE trade_charges SET deductible = 0 WHERE kind = 'stt';
UPDATE trade_charges SET split_method = 'evenly' WHERE kind = 'brokerage';

-- The capital-gains voucher credits the short-/long-term capital-gains income
-- ledgers. A group carries both (auto-suggested by name, editable on review);
-- each is required only when the group actually sells.
ALTER TABLE trade_groups ADD COLUMN stcg_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN stcg_ledger_name TEXT;
ALTER TABLE trade_groups ADD COLUMN ltcg_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN ltcg_ledger_name TEXT;
