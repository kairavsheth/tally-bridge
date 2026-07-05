-- A demerger (DE-MERGE corporate action) splits the holding of a parent stock
-- into the retained parent plus a new demerged company, apportioning each lot's
-- acquisition cost by a ratio. Two review-time inputs drive the voucher: the
-- parent stock item whose lots are consumed/split, and the cost percentage that
-- moves to the demerged company (in basis points, so 13.51% = 1351).
ALTER TABLE trade_groups ADD COLUMN parent_stock_item TEXT;
ALTER TABLE trade_groups ADD COLUMN demerger_cost_bps INTEGER;
