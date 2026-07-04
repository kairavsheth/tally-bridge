-- A separate inventory ledger for ETF / mutual-fund units. Equity shares book
-- under the group's `shares_ledger`; ETFs book under this `etf_ledger`. Each
-- trade line is routed to one or the other at push time by its ISIN (INE… =
-- equity → shares, INF… = mutual-fund unit → ETF), so one voucher can carry
-- both when a contract note mixes them.

ALTER TABLE trade_groups ADD COLUMN etf_ledger_guid TEXT;
ALTER TABLE trade_groups ADD COLUMN etf_ledger_name TEXT;
