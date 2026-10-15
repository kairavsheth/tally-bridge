-- A charge's deductible-from-capital-gains flag follows the per-kind default
-- (setting `trades.deductibleDefaults`) unless the user set it for that charge.
ALTER TABLE trade_charges ADD COLUMN deductible_by_user INTEGER NOT NULL DEFAULT 0;
