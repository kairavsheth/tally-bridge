-- Trade import rebuild (contract notes only).
--
-- `override_comment`: the reason given when this import overwrote earlier,
-- still-active trade groups it duplicated (same file / contract note / trades);
-- the overwritten groups are soft-deleted with the same reason.
-- `ai_corrected`: the parsed figures failed reconciliation and were corrected
-- by the Claude Code fallback (then re-reconciled) before saving.
ALTER TABLE trade_imports ADD COLUMN override_comment TEXT;
ALTER TABLE trade_imports ADD COLUMN ai_corrected INTEGER NOT NULL DEFAULT 0;

-- Duplicate detection by the contract note's own number (per broker).
CREATE INDEX IF NOT EXISTS idx_trade_groups_contract ON trade_groups(broker, contract_no);
