-- A stock split (SPLIT corporate action) scales the quantity of a holding by a
-- ratio while keeping total value unchanged (per-unit rate scales by the
-- inverse). One review-time input drives it: the old : new quantity ratio,
-- stored as two integers (e.g. a 1-to-5 split is from=1, to=5; a reverse 5-to-1
-- consolidation is from=5, to=1).
ALTER TABLE trade_groups ADD COLUMN split_ratio_from INTEGER;
ALTER TABLE trade_groups ADD COLUMN split_ratio_to INTEGER;
