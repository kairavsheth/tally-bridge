# 07 — Engineering Notes

## Code health

- **Layering is respected.** Parsers and matchers are pure, and DB/Tally
  context is injected by the `commands/` layer, which makes the core
  unit-testable. Keep it this way.
- **`db/store.rs` is a god-module** (~3,150 lines of code + ~1,600 of tests).
  It mixes import save, query building, transfer linking, conversions,
  expense enrichment and push. Split it into `store/{import,query,transfer,
  convert,expense,push}.rs` before the classification work adds more.
- **`vouchers/trade.rs` and `trades/holdings.rs` must stay in lockstep**
  (batch naming, demerge/split math). The comments say so, but no test
  enforces it. Add a property-style test: render a demerger/split, then feed
  the resulting batches to `fifo_allocate`, and assert the names and
  quantities match.
- **SQL built with `.replace('P', POTENTIAL_PREDICATE)`** (`store.rs:2941`,
  `:3091`). It replaces every capital `P` in the SQL string. It works today
  because the queries contain no other `P`, but it breaks the moment one
  does (e.g. a column called `Pushed`). Use a named placeholder such as
  `{POTENTIAL}` with `format!`.
- **The mutex is held by `.lock().unwrap()`** everywhere. A panic while
  holding it poisons the DB for the rest of the session. Consider
  `parking_lot::Mutex`, or map a poison error to a clear "restart required"
  message.

## Testing

| Gap | Recommendation |
| --- | --- |
| No command-layer tests | Test the push loops with a fake `TallyClient` trait: success, error body, timeout, partial CG failure. |
| No push→import integration test | It would have caught `03` #1. |
| No frontend tests | Add Vitest for the pure modules: `filterQuery.ts`, `tradeFilter.ts`, `pagination.ts`, `savedQueries.ts`, `parseFlexibleDate`. |
| Real-world fixtures | Keep anonymised statement, contract-note and docling-markdown samples under `src-tauri/tests/fixtures/` and run snapshot tests. The trade parser's bugs were all found on real samples. |
| Tally contract tests | Record real Tally responses (ledgers, holdings, import results including `EXCEPTIONS`/`IGNORED`) as fixtures and test the parsers against them. |

## CI

There's no CI config. Minimum pipeline (Windows runner, because of SQLCipher
and vendored OpenSSL with Strawberry Perl):
`cargo fmt --check` → `cargo clippy -D warnings` → `cargo test` →
`npm ci && npm run build` (tsc) → Vitest.

## Security & data safety

- **Strong at rest:** SQLCipher, a master key wrapped under
  FIDO2/passkey-derived KEKs, and a recovery code.
- **No backup/export.** One encrypted file on one machine is a single point
  of failure for years of books. Add an encrypted export (`VACUUM INTO` a
  path, with the same key or a passphrase-derived key) and an optional
  scheduled backup. Test restore.
- **No idle auto-lock.** Financial data stays decrypted in memory
  indefinitely. Add a configurable idle timeout that calls `lock_database`.
- **Dev auth fallback** (`TALLY_BRIDGE_INSECURE_DEV_AUTH`) is honoured at
  unlock for legacy vaults. Make sure release builds warn loudly, or refuse.
- **The PDF converter runs a user-configured command** (`trades/convert.rs`).
  It runs without a shell, which is good. Still, show the full resolved
  command in Settings and log each invocation.
- **The Tally endpoint is plain HTTP.** That's fine for localhost. If a
  remote host is configured, warn that voucher data crosses the network
  unencrypted.

## Operational

- **TallyPrime vs ERP 9:** the auto-launch path is ERP 9-only
  (`tally/client.rs:49`). Detect the installation or make the path a setting.
- **Logging:** `voucher_log`/`trade_voucher_log` store the request and
  response XML, which is good. There's no app-level log file for parse
  failures, converter errors or Tally timeouts. Add a rotating log
  (`tracing` + a file appender) with a "copy diagnostics" button.
- **Cache TTL** is 24h for ledgers. Pushes should force-refresh the ledgers
  involved (names, groups) rather than rely on the TTL.

## Documentation

- `CLAUDE.md` is thorough but has drifted in places (see `01`). It now
  doubles as both a spec and a changelog. Consider splitting it:
  `docs/architecture.md` (stable), `docs/flows/*.md` (per module) and a
  shorter `CLAUDE.md` that points to them.
- `README.md` is minimal. Add an accountant-facing quick-start (this audit's
  `02` can seed it).
