# 01 — Current State

## Status at v1.0.0 (2026-11-22)

Re-checked against `main` @ `9ef6cb9` (tag v1.0.0). Open items map to [DECISIONS.md](DECISIONS.md) (`D-…`) or [TASKS.md](TASKS.md) (`T-…`). The original 2026-09-30 text below is kept for history; its line numbers are stale.

### Module maturity now

| Area | Was | Now | Notes |
| --- | --- | --- | --- |
| Statement parsing (`csv_import/`) | ● | ● | + `period` (declared statement period), workbook input. |
| Import reconciliation (`ingest/`) | ◐ | ● | Pushed entries excluded, as-of-date opening, amount-aware dedupe; + `account` (auto-route), `passbook`. Confirm still trusts frontend rows → D-CONFIRM-TRUST. |
| Contra / fund-transfer / cash-contra | ● | ● | Pushed entries never auto-merge candidates. |
| Classify Bank (was Day Book) | ◐ | ◐ | Learner suggestions, review states, bulk accept; push needs every entry reviewed. Open: D-DECIDEDBY, D-ANOMALY, T-17. |
| Expense import | ◐ | — | Screen removed 2026-11-18; matching (±3 days, direction-aware) reused by phone sync. Dead commands → T-19b. |
| Rules / history | ○ | **Superseded** | `rules/` and `classify/` removed; `learn/` (kNN learner) + `daybook/`. |
| Bank voucher push | ◐ | ◐ | Narration fallback, strict response parsing, live names, per-company gate. Still two-line only and no bank allocations → D-BRS, D-SPLIT, D-BILLWISE. |
| Trade import (`trades/`) | ● | ● | Contract notes only; Claude Code fallback. |
| Corporate actions | ◐ | ● | Own module (NSE feed + BharatStock); bonus / split / demerger / merger / rights / buyback / IPO / gifts render. Missing post-CA CG tests → T-9. |
| Trade push + CG | ◐ | ◐ | Full replay + re-booking, calendar-month holding period. Tax gaps → D-GRANDFATHER, D-REGIME, D-INTRADAY, D-CG-REPORT. |
| Tally client | ◐ | ◐ | TallyPrime/ERP 9 launch, local-only, no timeout re-send. Stock-item/godown/group requests still unverified → T-4. |
| Auth / encryption | ● | ● | + backup / restore / delete-all. No idle lock → D-IDLE. |
| Frontend infra | ◐ | ◐ | Still zero frontend tests → T-2. |
| Mobile sync (`sync/`, `mobile/`) — new | | ◐ | Not security-reviewed yet → T-23. |
| Group roles, intercompany, backup, passbook — new | | ◐/● | Intercompany UDFs unverified live → T-4. |

### Tests & CI now

- **Rust:** ~529 `#[test]`s (was 272); some command-layer tests now exist (`bank_classify`, `trade_vouchers`, `import`), but no push-loop tests with a fake Tally → T-3.
- **Frontend:** still none → T-2.
- **CI:** `.github/workflows/release.yml` builds installers on `main` and publishes releases; it runs no tests, clippy or tsc and has no PR trigger → T-1.

### Documentation drift now

| Claim | Now |
| --- | --- |
| `net_pending` counts pushed entries | **Fixed** (`db/store.rs:196-215`). |
| "Backend re-verifies, doesn't trust the frontend" | **Still overstated** (`commands/import.rs:458-497`) → D-CONFIRM-TRUST. |
| Day Book uses native dialogs | **Obsolete** (none remain; text gone from CLAUDE.md). |
| Pushed rows read-only only in the UI | **Fixed** (`ensure_not_pushed`). |
| Stock-item/godown requests unverified | **Still open** → T-4. |
| *New:* CLAUDE.md says mergers refuse to render; *Current status* still describes the Import Expense screen | Stale → T-19. |

---

## Pipeline at a glance

```
 Paper trail                 Ingest (strong)               Decide (manual)          Push (works, one-way)
 ─────────────               ───────────────               ───────────────          ─────────────────────
 Bank CSV/TXT  ──parse──▶  Import preview ──confirm──▶  Day Book: pick ledger  ──▶  Push to Tally (Alt+P)
 Expense report ─match──▶  enrich entries (narration/category/ledger)          ──▶  (Receipt/Payment/Contra/Journal)
 Contract notes ─parse──▶  Trade import ──save──▶ Review Trades: ledgers/items ──▶  Push Trades (Alt+U)
 (PDF/XML/XLSX)                                                                     (Journal + CG Journal)
 CA reports     ─parse──▶  bonus/demerger/split/rights groups                  ──▶
                                          ▲
                        Rules/History engine (PARKED: inert no-op)
```

## Module maturity

Scale: ● production-grade · ◐ works, has gaps · ○ scaffold/stub

| Area | Maturity | Notes |
| --- | --- | --- |
| Statement parsing (`csv_import/`) | ● | Delimiter + fixed-width, multipage, wrapped narration, Cr/Dr, summaries. Well tested (~40 tests). |
| Import reconciliation (`ingest/`) | ◐ | Continuity/running-balance checks are solid in isolation. The expected opening is wrong once anything has been pushed (see `03` #1), and dedupe by reference is too coarse (`03` #7). |
| Contra / fund-transfer / cash-contra detection | ● | Signature-verified auto-link. Careful "no guess when ambiguous" behaviour. |
| Day Book (`ClassifyView`) | ◐ | Rich query language, bulk actions, keyboard-first. Every ledger is still chosen by hand, and suggestions are never shown (no UI renders `metadata.suggested`). |
| Expense import (`expense/`) | ◐ | Works for exact date+amount. No date tolerance, no direction check, overwrites pushed entries. |
| Rules / history (`rules/`, `classify/`) | ○ | `list_rules` returns `[]`; `save_rule`/`delete_rule` return `NotImplemented` (`commands/rules.rs:4-21`). History lookup is an exact-string placeholder (`classify/mod.rs:48`). Nothing writes `classification_history`. |
| Bank voucher push (`vouchers/`, `commands/vouchers.rs`) | ◐ | Chronological, durable per-entry acknowledgement, stable REMOTEID. Two-line vouchers only. Blank narration, no bank allocations, name-based ledgers, optimistic response parsing. |
| Trade import (`trades/`) | ● | The most engineered area. Format-agnostic contract-note parsing, drift-tolerant order tables, two reconciliation checks, signed charges. |
| Trade corporate actions | ◐ | Bonus/demerger/split/rights render. Mergers, buybacks and others are blocked (by design). A split/demerger ignores lots bought in the same push (`03` #13). |
| Trade push + capital gains | ◐ | FIFO + a separate CG voucher. The snapshot-date issue, the missing tax regimes (`04`), and the 365-day edge. |
| Tally client (`tally/`) | ◐ | Ledger/company/holdings exports verified live. Stock-item/godown master requests are **not yet verified** (`xml.rs:99`). The auto-launch path is hard-coded to ERP 9. |
| Auth / encryption (`auth/`, `db/`) | ● | SQLCipher + FIDO2/passkey-wrapped key + recovery code. No DB backup/export and no idle auto-lock (`07`). |
| Frontend infra | ◐ | Clean IPC layer and modal service. **Zero frontend tests.** |

## What works end to end today

1. Unlock → pick company + bank ledger → import a statement → reconciled
   preview → save.
2. Day Book: classify each entry (external ledger / contra / transfer /
   cross-post), with bulk narration templates and bulk ledger assignment.
3. Optional: apply an expense-tracker report to enrich matched entries.
4. Push to Tally up to a cutoff date: one voucher per entry, chronological.
5. Trades: import contract notes/reports → resolve conflicts → review ledgers,
   stock items and godowns → Stock Summary check → push (trade + CG voucher).

## Test coverage snapshot

- **Rust:** 272 `#[test]`s across 41 files. They concentrate on parsers,
  `store.rs` (52), `vouchers/trade.rs` (24), `contract_md.rs` (16), `xml.rs`
  (15) and `holdings.rs` (13).
- **Untested layers:** every `commands/*.rs` handler, including the push
  loops, error-path logging and lock handling. `commands/rules.rs` and the
  expense command wiring are also untested.
- **Frontend:** no tests at all. That includes pure, easily testable modules:
  `filterQuery.ts`, `tradeFilter.ts`, `pagination.ts`, `savedQueries.ts`, and
  the date inference in `parseFlexibleDate`.
- **No CI config** in the repo (no `.github/`). Nothing enforces
  `cargo test`, `cargo clippy` or `tsc`.

## Documentation drift (CLAUDE.md vs code)

| Claim | Reality |
| --- | --- |
| "`expected_opening` = −tally_closing + net_pending, net of our active **not-yet-pushed** entries" | `net_pending` (`db/store.rs:73`) has no `tally_voucher_id IS NULL` filter. It counts pushed entries too. |
| "The backend **re-verifies** (defense; doesn't trust the frontend)" | Only balances and comments are re-checked. Rows, amounts, dates, dedupe keys and the file hash are taken from the frontend payload as sent (`commands/import.rs:330`). Acceptable for a local app, but the claim overstates it. |
| "the Day Book grid still uses native dialogs pending rework" | No `confirm(`/`prompt(`/`alert(` calls remain under `src/features`. The note is stale. |
| Pushed rows are "read-only" | Only in the UI. The backend mutators don't check `tally_voucher_id` (`03` #3). |
| Stock-item/godown master requests | Still marked "not yet verified against a live Tally" (`tally/xml.rs:99`). The pickers depend on them. |
