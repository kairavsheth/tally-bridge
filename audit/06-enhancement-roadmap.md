# 06 — Enhancement Roadmap (toward minimum-click, human-in-the-loop books)

## Status at v1.0.0 (2026-11-22)

Re-checked against `main` @ `9ef6cb9` (tag v1.0.0). Open items map to [DECISIONS.md](DECISIONS.md) (`D-…`) or [TASKS.md](TASKS.md) (`T-…`). The original 2026-09-30 text below is kept for history; its line numbers are stale.

| Phase | Done | Partial / open |
| --- | --- | --- |
| 0 Hotfixes | **All 8 done** (0.1–0.8) | — |
| 1 Trust & recovery | Void statement, group-tree roles, per-company push, encrypted backup/restore | Read-back → D-READBACK; period lock → D-LOCK; scheduled backup → D-BACKUP; pre-flight → D-PREFLIGHT, T-10, T-11 |
| 2 Minimum-click classification | Counterparty features, history learning, suggest tier, review queue, explainability (learner replaces rules) | `classified_by` → D-DECIDEDBY; auto tier → D-TRUST; bulk undo → T-17; rules → D-PINRULE |
| 3 Fewer steps per import | Auto-route + multi-file drop, period from header, as-of opening, ±3-day expense window | Folder watch → D-INBOX; Ctrl+Enter → T-16 |
| 4 Trade polish | Default ledgers + learner memory, stock-item memory, create stock item, out-of-order re-book, holdings-report diff, merger + buyback; 23-Jul-2024 holding period | Godown create → D-GODOWN; intraday → D-INTRADAY; grandfathering / ledger split → D-GRANDFATHER, D-REGIME |
| 5 ITR pack | — | D-CG-REPORT, D-INCOME, D-AIS, D-YEAREND |
| 6 Nice to have | — | D-SPLIT, D-BRS, D-COSTCENTRE, D-UNDO, D-LLM |

---

Prioritised in phases. Each item notes the **click saving** or **accuracy
gain** and which finding it resolves.

## Phase 0: Correctness hotfixes (do before anything else)

| # | Item | Resolves | Effort |
| --- | --- | --- | --- |
| 0.1 | Exclude pushed entries from `net_pending` + regression test | `03` #1 | XS |
| 0.2 | Narration fallback at render (`narration ∥ statementNarration ∥ ref`) | `03` #2 | XS |
| 0.3 | `ensure_not_pushed` guard in every entry mutator + expense enrichment | `03` #3 | S |
| 0.4 | Strict Tally response parsing (CREATED/ALTERED/EXCEPTIONS) | `03` #6 | S |
| 0.5 | Dedupe key = ref + amount + direction | `03` #7 | S (+ migration to re-key active rows) |
| 0.6 | Block mirrors that are incomplete | `03` #9 | XS |
| 0.7 | Resolve ledger names by GUID at push time | `03` #15 | S |
| 0.8 | Trade FIFO: holdings as of earliest pending sell − 1 day; block lots acquired after the sell date | `03` #5 | M |

## Phase 1: Trust and recovery

- **Void statement** (with comment; cascades; frees the file hash). Fixes the
  wrong-account dead end (`03` #8).
- **Primary-group resolution** from Tally's group tree (`03` #16).
- **Per-company push gate and push button** (`03` #10).
- **Tally read-back reconciliation:** "Verify pushed vouchers" diff panel
  (`03` #4).
- **Period lock** per company (`04` §6).
- **Encrypted backup/export** of the SQLCipher DB, plus scheduled
  auto-backup to a user folder (`07`).
- **Pre-flight on push:** company loaded, ledgers exist, stock items are
  batch-wise with FIFO costing, and the date is within the books period.

## Phase 2: Minimum-click classification (the big lever)

See `05` for the design. Deliverables:
- Counterparty extraction + feature normalisation.
- Company-scoped rules with multi-signal matching; "apply to existing".
- History learning from every manual decision.
- Confidence tiers: auto / suggest (Enter to accept) / manual.
- **Review queue** screen showing only what needs a human.
- "Make rule from this row" with a live match-count preview.
- `classified_by` audit column plus bulk undo.

**Target:** under 1 interaction per bank line per month once history is
warm.

## Phase 3: Fewer steps per import

| Idea | Saving |
| --- | --- |
| **Auto-route statements**: match the file's account number to a ledger across **all** companies and preselect company + ledger (the `entity` extraction already exists). Also drag-and-drop several statements at once. | 3–4 interactions per file; removes the wrong-ledger risk |
| **Folder watch / inbox**: a configured folder where statements, expense reports and contract notes are dropped. The app detects the type (bank / expense / trade) and queues previews. | Removes all file picking |
| **Statement period from header** instead of transaction dates | Removes false gap warnings (`03` #12) |
| **As-of-date opening check** (live Tally balance on the statement's start date) | Removes false severe mismatches (`03` #11) |
| **Expense match window** (±3 days, direction-aware) | More auto-matches, fewer silent drops (`03` #14) |
| **Clean import = one keystroke**: when there are no flags, `Ctrl+Enter` saves directly from the preview | ~2 interactions |

## Phase 4: Trade module polish

| Idea | Saving / gain |
| --- | --- |
| **Group templates**: remember the ledger set per (investor/company, broker): broker, Shares, ETF, capital, STCG/LTCG, godown, charge ledgers. Apply them on import. | 8–15 picks per group → 0 |
| **Stock-item alias memory**: remember `symbol/ISIN → Tally stock item` per company after the first manual pick | 1 pick per new line → 0 |
| **Auto-create missing masters** (stock item with batches + FIFO, godown) via Tally import, with a confirm | Removes a trip to Tally |
| **Intraday detection** → speculative ledger, excluded from FIFO | Correct ITR-3 (`04` §1) |
| **Grandfathering FMV table + 23-Jul-2024 ledger split** | Correct 112A / Schedule CG |
| **Out-of-order warning / recompute**: detect pending groups older than pushed ones for the same stock and offer "re-render and ALTER affected CG vouchers" | Keeps FIFO honest over time |
| **Broker holding statement import** to diff automatically against the Stock Summary (today it's eyeballed) | Removes a manual check |
| **Merger / buyback renderers** | Unblocks the remaining CAs |

## Phase 5: ITR pack (closing the loop)

- **Capital-gains schedule export**: per scrip and batch, with acquisition
  date, cost, grandfathered FMV, sale, STT flag and period (pre/post
  23-Jul-2024), as Schedule-112A-ready CSV plus a summary.
- **Income summary**: interest, dividend, rent, refunds and salary from
  classified ledgers, with TDS.
- **AIS/26AS reconciliation**: import AIS JSON, match to booked entries, and
  flag misses in both directions (`04` §4).
- **Year-end checklist** screen: all statements covered to 31-Mar, zero
  incomplete, BRS clean (with bank allocations pushed), holdings match the
  broker, AIS reconciled, period locked.

## Phase 6: Nice to have

- Split-line entries (salary, EMI, GST/TDS) with a multi-line editor.
- Bank allocations → automatic BRS in Tally (`04` §3). *Arguably Phase 1
  value; it's cheap once the renderer takes extra blocks.*
- Cost centres.
- Undo stack for Day Book edits (a session-level history).
- LLM-assisted counterparty normalisation, **opt-in and local-only**, to
  respect the offline guarantee. Keep the deterministic engine as the primary
  path.

## Suggested sequencing

```
Phase 0 (1–2 wks) ──▶ Phase 1 (2–3 wks) ──▶ Phase 2 (3–4 wks) ──▶ Phase 3 + 4 in parallel ──▶ Phase 5 before ITR season
```
