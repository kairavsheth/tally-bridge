# Tasks — Tally Bridge (desktop)

Re-audit of `main` @ `9ef6cb9` (tag **v1.0.0**), 2026-11-22. Open audit
points that need **no** product decision, as engineering tasks. Items waiting
on a decision are in [DECISIONS.md](DECISIONS.md) and are **not** listed here;
when one is decided, its tasks are added under *From decisions* below.

Size: XS < ½ day · S ≈ 1 day · M ≈ 2–4 days · L > 1 week.
Model per project rule: Sonnet = simpler code, Opus = complex / architectural, Haiku = narrow checks.

## Correctness & safety

- [ ] **T-12** · S · Sonnet — **Statement where every row is skipped**: don't save NULL `from_date`/`to_date`; fall back to all parsed rows' dates (or the declared period) so the file stays visible in coverage; add a test. (`03 #25`)
- [ ] **T-13** · XS · Haiku — Confirm phone / expense matching excludes entries already enriched by another source; add a test if missing. (`03 #14`)
- [ ] **T-14** · XS · Sonnet — Call the push guard (`entry_push_locked` / `ensure_not_pushed`-style check, metadata-only allowed) inside `apply_expense_enrichment` itself, not only in callers. (`03 #3`)
- [ ] **T-10** · S · Sonnet — Trade push pre-flight: read `ISBATCHWISEON` / `HASMFGDATE` for the stock items in pending groups; block with a clear reason when off. (`04 §2`)
- [ ] **T-11** · S · Sonnet — Read each company's books-beginning date; refuse to push a voucher dated before it. (`04 §6`)
- [ ] **T-20** · XS · Haiku — Confirm trade and corporate-action pushes resolve names via `live_masters` (as the bank push does); note result. (`07` operational)
- [ ] **T-23** · M · Opus — Security review of the mobile sync daemon (`sync/`: TLS pinning, route auth, spool sealing, allowlist rewrite, pairing token). Not covered by the original audit (new since). (`01` maturity)

## Tally verification (needs Kishan's live Tally)

- [ ] **T-4** · S · Opus (+ Kishan) — Verify live and record fixtures for: stock-item / godown / group collections (`masters_request`, `tally/xml.rs:145-149`), intercompany `LINKEDCOMPANY`/`LINKEDLEDGER` + `PARENTCARDLEDGER` UDFs, `TBNSE`/`TBBSE` ticker UDFs. Update code comments + CLAUDE.md. Make an empty picker show an error, not "no items". (`03 #24`, `01` drift D5)

## Tests & CI

- [ ] **T-1** · S · Sonnet — Add `.github/workflows/ci.yml` on pull requests + `main`: `cargo fmt --check`, `cargo clippy` (fix current warnings, then `-D warnings`), `cargo test`, `npm ci && npm run build`, Vitest (T-2). Windows runner (SQLCipher + vendored OpenSSL). Today `release.yml` only builds installers. (`07` CI)
- [ ] **T-2** · S · Sonnet — Add Vitest + tests for the pure frontend modules: `filterQuery.ts`, `tradeFilter.ts`, `pagination.ts`, `savedQueries.ts`, `parseFlexibleDate`. Zero frontend tests today. (`07` testing, `01`)
- [ ] **T-3** · M · Opus — Transport seam for `TallyClient` (trait or mock HTTP server) and command-layer tests for the bank and trade push loops: success, error body, IGNORED/EXCEPTIONS, timeout, partial CG failure; plus recorded real Tally responses as parser fixtures. (`07` testing)
- [ ] **T-9** · S · Sonnet — Capital-gains classification tests for sells after a bonus, split, demerger and rights issue (assert STCG/LTCG and cost), not just quantities. (`04 §1`)
- [ ] **T-8** · XS · Sonnet — One test that a rendered demerger / split's batch names and quantities equal the replay's; refresh the stale "lockstep" comments in `trades/holdings.rs`. (`07` code health)
- [ ] **T-18** · S · Sonnet — More `daybook/narration.rs` parser tests from real narration shapes (UPI/NEFT/IMPS/ACH/POS/ATM/charges); 4 tests today. (`05` step 1)
- [ ] **T-24** · XS · Haiku — Test that `entries_to_push` scoped to one company excludes the others. (`03 #10`)

## Code health

- [ ] **T-5** · XS · Sonnet — Replace `.replace('P', POTENTIAL_PREDICATE)` SQL templating (3 sites, `db/store.rs:2975`, `:3094`, `:3216`) with a named placeholder. (`07`)
- [ ] **T-6** · S · Sonnet — Stop DB-mutex poisoning from killing the session: one `AppState::db()` helper mapping a poisoned lock to a clear "restart required" error (105 `lock().unwrap()` sites). (`07`)
- [ ] **T-7** · M · Opus — Split `db/store.rs` (4,665 lines) into `store/{import,query,transfer,convert,expense,push}.rs` with re-exports; move the misplaced `void_statement` doc comment. Do after T-1 so CI guards the move. (`07`)
- [ ] **T-19b** · S · Sonnet — Remove the dead expense-import backend (`import_expense_report` / `confirm_expense_import` commands and IPC wrappers) now that the screen is gone; keep `expense/` matching used by phone sync. (CLAUDE.md "until a backend clean-up removes them")

## UX polish

- [ ] **T-15** · S · Sonnet — Settings › Contract-note import: show the fully resolved converter command line and a **Test converter** button (runs it, reports found / version / error). Same for the Claude Code fallback command. (`07` security, `02 §0`)
- [ ] **T-16** · XS · Sonnet — Ctrl+Enter saves a clean statement import from the preview (clean = no flagged rows, no severe mismatch, account matched). (`06 3.6`)
- [ ] **T-17** · S · Sonnet — Bulk **Un-review** for ticked entries on Classify Bank (reverses rewards exactly, like the per-slot ↺). (`05` safety rail 6)

## Docs

- [ ] **T-19** · S · Sonnet — README: accountant-facing quick-start (seed from `audit/02`), remove the stale "suggestions come from rules / auto-apply" text. CLAUDE.md stale bits: "mergers … still refuse to render" (they render), *Current status* still describing the Import Expense screen and old Classify Trades/Bank key names. (`07` docs, `01` drift)

## From decisions

*(empty — tasks are added here as decisions in DECISIONS.md are made)*

## Done since the 2026-09-30 audit (for reference)

Verified fixed at v1.0.0: `03` #1, #2 (narration), #3 (backend lock), #5, #6, #7, #8, #9, #10, #11, #12, #13, #14, #15, #16, #17, #18, #20, #21; encrypted backup/restore; auto-route statements + multi-file drop; statement period from header; as-of opening; expense ±3-day window; trade learner + default ledgers; holdings-report gate; merger / buyback renderers; calendar-month holding period with instrument classes. Details: the *Status at v1.0.0* lines in each report.
