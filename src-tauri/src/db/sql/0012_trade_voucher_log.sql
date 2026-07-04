-- Audit log for trade-group vouchers pushed to Tally, the trade analogue of
-- `voucher_log` (which is keyed to `ledger_entries` and can't be reused). One
-- row per push attempt of a trade group, keeping the request/response XML.
--
-- Batch/holding data is deliberately NOT stored: FIFO allocations are computed
-- live from Tally on every push and would go stale as earlier trades are added.

CREATE TABLE trade_voucher_log (
    id INTEGER PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES trade_groups(id),
    request_xml TEXT NOT NULL,
    response_xml TEXT,
    ok INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX idx_trade_voucher_log_group ON trade_voucher_log(group_id);
