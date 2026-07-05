-- A rights issue (RIGHT ISSUE corporate action) receives new shares at a
-- subscription price the investor paid — booked as an inventory receipt (the
-- Shares/ETF ledger debited) against a suspense ledger (credited). The report
-- prints the *market* rate, not the subscription cost, so the rate is a
-- review-time input: `right_issue_rate` in 1e-4 rupees (the 4-dp rate
-- convention used by trade_lines). `suspense_ledger_*` is the credited ledger.
ALTER TABLE trade_groups ADD COLUMN right_issue_rate INTEGER;
ALTER TABLE trade_groups ADD COLUMN suspense_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN suspense_ledger_name TEXT;
