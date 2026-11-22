# Tally Bridge — Project Audit (2026-09-30, re-audited at v1.0.0 on 2026-11-22)

## Re-audit at v1.0.0 (2026-11-22)

Every point in these reports was re-checked against `main` @ `9ef6cb9` (tag
**v1.0.0**, the first release) by reading the code. Each report now opens with
a *Status at v1.0.0* section (03 has a status line per finding). Open items are
split into two checklists:

- **[DECISIONS.md](DECISIONS.md)** — choices Kishan needs to make (scope,
  policy, tax treatment), each with options and a recommendation. Pending
  decisions are *not* in the task list.
- **[TASKS.md](TASKS.md)** — engineering work that needs no decision. When a
  decision is made, its tasks are added there.

**Headline.** All ten "fix first" issues below except #4 (read-back from
Tally) are fixed and re-verified, as are the whole Phase 0 roadmap and most of
Phase 1 and 3. The parked rules engine was removed and replaced by the `learn/`
assignment learner on Classify Bank / Trade review, which never applies a value
without review. What remains is mostly scope: Tally read-back, BRS bank
allocations, period lock, idle lock, and the ITR-side tax features (112A
grandfathering, intraday, AIS). On the engineering side the biggest gaps are
**no CI checks** (the release workflow runs no tests), **no frontend tests**,
and unverified Tally master requests.

| Top-10 issue (2026-09-30) | v1.0.0 |
| --- | --- |
| 1 Opening double-counts pushed entries | Fixed |
| 2 Blank narration | Fixed (bank allocations → D-BRS) |
| 3 Backend doesn't lock pushed entries | Fixed (amend flow → D-AMEND) |
| 4 No read-back from Tally | **Open** → D-READBACK |
| 5 FIFO vs back-dated sells | Fixed (full replay + re-book) |
| 6 No intraday / 112A / 23-Jul-2024 | Holding-period rule fixed; rest → D-INTRADAY, D-GRANDFATHER, D-REGIME |
| 7 Reference dedupe ignores amount | Fixed |
| 8 Wrong-account import can't be undone | Fixed (Void statement) |
| 9 Group detection immediate parent only | Fixed (group roles with ancestry) |
| 10 Optimistic push success | Fixed |

The 2026-09-30 text below is kept as written.

---


Audit of branch `claude/trade-import-contract-notes-85bej5` @ `200aa3b`.
Scope: where the project stands, gaps in the user flow, correctness risks for
book-keeping and ITR filing, and a roadmap toward **minimum-click data entry
with a human in the loop**.

Method: I read the code (Rust backend + Preact frontend) against the claims in
`CLAUDE.md`. Every finding cites `file:line`. Findings are tagged:

- **[Verified]**: confirmed by reading the code path.
- **[Likely]**: strongly suggested by the code, but depends on Tally's runtime
  behaviour. Confirm it against a live Tally.
- **[Design]**: a deliberate choice that still has consequences worth
  revisiting.

## Files

| File | What's in it |
| --- | --- |
| [01-current-state.md](01-current-state.md) | Module-by-module maturity, what works end to end, test coverage, doc drift |
| [02-user-flow-guide.md](02-user-flow-guide.md) | Operator's guide: each flow step by step, with click/keystroke counts and friction points |
| [03-loopholes-and-risks.md](03-loopholes-and-risks.md) | Ranked findings (bugs, integrity holes, silent-failure paths), each with a fix |
| [04-bookkeeping-and-itr-gaps.md](04-bookkeeping-and-itr-gaps.md) | Accounting and Indian income-tax correctness gaps (capital gains, 112A, intraday, BRS, GST/TDS, AIS) |
| [05-auto-classification-revival.md](05-auto-classification-revival.md) | Design for bringing the parked rules/history engine back so it is safe and accurate |
| [06-enhancement-roadmap.md](06-enhancement-roadmap.md) | Prioritised enhancements toward minimum-click entry |
| [07-engineering-notes.md](07-engineering-notes.md) | Code health, testing, CI, security and operational notes |
| [DECISIONS.md](DECISIONS.md) | v1.0.0 re-audit: decisions pending for Kishan |
| [TASKS.md](TASKS.md) | v1.0.0 re-audit: engineering tasks (decided / no decision needed) |

## Executive summary

**Where it stands.** The *ingestion* half is strong. It has bank-agnostic
statement parsing, reconciled previews, dedupe, contra/fund-transfer
detection, an expense-report join, a broker contract-note pipeline that
includes PDFs, and corporate actions (bonus, demerger, split, rights). The
*decision* half, which picks the ledger for each transaction, is fully manual
because the rules engine is parked and inert. The *push* half works but trusts
too much and shares too little with Tally. It never reads back from Tally, it
pushes blank narrations, it references ledgers by a stale name, and it treats
some non-error responses as success.

**Top 10 issues to fix first** (details in `03`):

1. **Opening-balance check double-counts pushed entries.** `net_pending`
   sums *all* active entries, including those already pushed to Tally. After
   the first push and a ledger refresh, every later import can show a false
   "severe" mismatch. That trains users to hit override. [Verified]
2. **Vouchers are pushed with blank narration.** Imported narration defaults to
   `""`. Push sends `entry.narration` as-is, with no fallback to the
   statement's particulars or the UTR/cheque reference. The audit trail in
   Tally is empty. [Verified]
3. **The backend doesn't lock pushed bank entries.** `set_counterpart`,
   `set_narration`, `soft_delete` and expense enrichment all edit rows that
   already have a `tally_voucher_id`. Only the UI hides the controls. The app
   and Tally drift apart silently. [Verified]
4. **There is no read-back from Tally.** If a voucher is deleted or edited in
   Tally, the app never finds out. No reconciliation report exists. [Verified]
5. **Trade FIFO uses today's Tally snapshot for back-dated sells.** It never
   filters by `acquired ≤ sell date`, so out-of-order imports or manual Tally
   entries give non-FIFO allocations and wrong STCG/LTCG. [Verified]
6. **No intraday, grandfathering (112A) or 23-Jul-2024 rate split.** For ITR,
   capital gains are booked to one STCG and one LTCG ledger using a naive
   `> 365 days` test. [Verified]
7. **Reference-based dedupe ignores amount and direction.** A reversal or
   charge that shares the parent's UTR/cheque number is flagged as a
   duplicate and **skipped by default**. [Verified]
8. **A wrong-account import can't be undone cleanly.** The file hash is
   unique and there is no delete-statement command, so the same file can't be
   re-imported against the right ledger. [Verified]
9. **Group detection only reads the immediate parent.** A bank ledger under a
   user sub-group (e.g. `Savings A/cs` under `Bank Accounts`) isn't
   recognised as a bank. That breaks the voucher type, contra detection and
   the ledger pickers. [Verified]
10. **Push success detection is optimistic.** Only `<ERRORS>`/`<LINEERROR>`
    are checked. `EXCEPTIONS`/`IGNORED`, and a non-Tally body with
    `CREATED=0`, would count as success. [Likely]

**Biggest lever for minimum clicks.** Revive classification as a
**company-scoped, multi-signal suggestion engine**: counterparty extraction
from UPI/NEFT narrations, amount/direction/recurrence and learned history.
Use **confidence tiers** (auto-accept, one-key confirm, manual) and a
**review queue** that shows only what needs a human. Design in `05`, roadmap
in `06`.
