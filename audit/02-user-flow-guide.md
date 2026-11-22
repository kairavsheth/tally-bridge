# 02 — User Flow Guide (Operator's View)

## Status at v1.0.0 (2026-11-22)

Re-checked against `main` @ `9ef6cb9` (tag v1.0.0). Open items map to [DECISIONS.md](DECISIONS.md) (`D-…`) or [TASKS.md](TASKS.md) (`T-…`). The original 2026-09-30 text below is kept for history; its line numbers are stale.

| Flow | Friction / risk in 2026-09-30 | v1.0.0 |
| --- | --- | --- |
| 0 First run | No idle auto-lock | Open → D-IDLE |
| 0 | Docling installed separately, no in-app check | Open → T-15 |
| 0 | ERP 9-only launch path, even for remote hosts | **Fixed** (TallyPrime first, local only) |
| 1 Import | Wrong ledger; can't re-import | **Fixed**: auto-route by account number + Void statement (Statements screen) |
| 1 | False severe mismatches (pushed / out of order) | **Fixed** |
| 1 | Reversal/charge sharing a UTR marked duplicate | **Fixed** (amount in key) |
| 1 | Company + ledger picked every import | **Fixed** (auto-route, multi-file drop) |
| 2 Expense report | Exact date, refunds, overwrites pushed | **Superseded**: screen removed; phone sync uses ±3-day, direction-aware matching and never edits pushed entries |
| 3 Classify | ~4 interactions × N entries | **Largely fixed**: learner suggestions, Enter / Shift+Enter accept, bulk actions, "Needs you" tab |
| 3 | Blank narration pushed | **Fixed** |
| 3 / 4 | Potential transfer blocks every company | **Fixed** (per-company gate) |
| 4 Push | Coverage gaps from transaction dates | **Fixed** (declared period) |
| 4 | Incomplete mirror silently skipped | **Fixed** |
| 4 | No app-vs-Tally compare after push | Open → D-READBACK |
| 5 Trades | Suggestions not remembered | **Fixed** (learner + default ledgers) |
| 5 | Import order breaks FIFO | **Fixed** (replay + re-book) |
| 5 | Intraday / grandfathering / 23-Jul-2024 | Holding-period change **fixed**; rest → D-INTRADAY, D-GRANDFATHER, D-REGIME |
| 5 | Stock Summary checked by eye | **Fixed** (holdings-report gate) |
| 6 Year-end | BRS, AIS, CG schedule, period lock | Open → D-BRS, D-AIS, D-CG-REPORT, D-LOCK, D-YEAREND |

Flows today also include **Home** (attention inbox), **Passbook entry**, **Statements**, **Phone transactions** and **Mobile devices**, which this guide doesn't yet walk through (T-19 covers an operator quick-start).

---

A practical walk-through of how an accountant uses the app today. Each step
lists what they do, where friction or error risk sits, and a rough interaction
count so we can measure progress toward "minimum clicks".

> Interaction counts are estimates from the UI code (one pick, keystroke
> chord or confirm = 1). They're for comparing flows, not exact telemetry.

---

## 0. First run / daily start

| Step | Action | Friction / risk |
| --- | --- | --- |
| 0.1 | Launch → passkey / security key unlock | Needs the key every launch. There's no idle auto-lock, so the app stays unlocked while unattended. |
| 0.2 | Settings (Alt+G) → Tally host/port, PDF converter | Defaults are fine for a local Tally. **Docling must be installed separately** for PDF contract notes. There's no in-app check ("converter found? version?"). |
| 0.3 | Tally must be running with the target company **loaded** | If Tally is down, the app tries to start `C:\Program Files\Tally\Tally.ERP9\tally.exe` (`tally/client.rs:49`). That path is wrong for TallyPrime and pointless for a remote host. |

## 1. Bank statement → entries (Alt+S)

| Step | Action | Count |
| --- | --- | --- |
| 1.1 | Pick company (autofocused combobox) | 1–2 |
| 1.2 | Pick bank ledger | 1–2 |
| 1.3 | Choose file | 2 |
| 1.4 | Review preview: entity-match badge, balance band, duplicate/contra flags | 0 (read) |
| 1.5 | For each flagged row: Skip/keep + reason (Space, Enter, type) | ~3 per flagged row |
| 1.6 | If there's a severe mismatch: override + reason | 2 + typing |
| 1.7 | Save | 1 |

**Typical clean import: ~7 interactions.** That's good.

Friction and risks:
- **Wrong bank ledger chosen** (e.g. two HDFC accounts). The entity check
  only warns, and if the ledger has no `BANKDETAILS` the status is `unknown`.
  Once saved, the file can't be re-imported against the correct ledger
  (`03` #8).
- **False "severe" mismatches** after anything has been pushed (`03` #1),
  and when you import statements **out of chronological order**, because the
  expected opening is built from Tally's *current* closing balance, not the
  balance on the statement's start date (`03` #11). Users learn to override,
  so the check stops protecting them.
- **Reversal or charge rows sharing a UTR** are pre-marked as duplicates and
  skipped (`03` #7). The user has to spot this in the grid.
- Company and ledger must be picked on every import, even though the statement's
  account number already identifies the ledger (see `06` → auto-route).

## 2. Expense report enrichment (Alt+E), optional

| Step | Action | Count |
| --- | --- | --- |
| 2.1 | Company + file | 3 |
| 2.2 | Check the column mapping; remap if needed | 0–4 |
| 2.3 | Bind each home account to a ledger (auto-suggested) | 0–N |
| 2.4 | Pick a counterpart ledger per category (**no suggestions, because rules are parked**) | ~2 per distinct category/row |
| 2.5 | Confirm | 1 |

Risks:
- Matching needs the **exact same date**. Card and UPI posting dates often
  lag the spend by 1–3 days, so those rows show as "unmatched" and silently
  drop (`03` #14).
- Matching uses `amount.abs()`, so a refund can pair with an expense.
- Confirm overwrites narration and ledger even on **already-pushed** entries
  (`03` #3).

## 3. Classification in the Day Book (Alt+D): the bottleneck

For each of the N entries in the period:

| Step | Action | Count |
| --- | --- | --- |
| 3.1 | Navigate to the row (↓) | 1 |
| 3.2 | Open the ledger combobox, type part of the name, Enter | ~3 |
| 3.3 | Type a narration (blank by default) or accept the empty value | 0–1 + typing |
| 3.4 | Contra/transfer rows: ⋮ → convert → pick opposite/pair → confirm | ~4–5 |

**Typical cost: ~4 interactions × N entries.** A 400-row month is about
1,600 interactions. Bulk ledger assignment (filter → select all → Bulk actions
→ set ledger) helps with recurring payees, but the user has to write the
filter each time. **This flow is the main target for automation** (see `05`).

Risks:
- If narration is left blank, the **Tally voucher has no narration**, because
  push doesn't fall back to the bank's particulars (`03` #2).
- A "potential" contra/transfer blocks the **whole push, for every company**,
  until resolved (`03` #10).

## 4. Push bank vouchers (Alt+P)

| Step | Action | Count |
| --- | --- | --- |
| 4.1 | Set cutoff date | 1–2 |
| 4.2 | Review per-account coverage, gaps, closing vs Tally | 0 (read) |
| 4.3 | Push → confirm (danger dialog) | 2 |

Risks:
- The gate is **global**. One incomplete entry in company B blocks company
  A's push.
- **Coverage "gaps" are computed from first/last transaction dates**, not the
  statement period, so quiet days at month edges look like gaps. That breeds
  warning fatigue (`03` #12).
- An incomplete **cross-posting mirror** is neither counted as a blocker nor
  pushed. The bank side goes to Tally and the mirror journal silently doesn't
  (`03` #9).
- After push there's no "compare app vs Tally" step. Closing balances are
  shown side by side for **manual** matching only.

## 5. Trades (Alt+T → Alt+W → Alt+U)

| Step | Action | Count |
| --- | --- | --- |
| 5.1 | Import: multi-select files | 2 |
| 5.2 | Fill blank broker/investor/demat where unresolvable | 0–3 per file |
| 5.3 | Resolve conflicts (keep new/old) | 1 per conflict set |
| 5.4 | Save | 1 |
| 5.5 | Review: per group, confirm company, broker, Shares/ETF, capital, STCG/LTCG, godown, per-charge ledgers, stock items | **8–15 per new investor/broker combo**, ~1–3 once suggestions stick |
| 5.6 | Corporate actions: parent item + cost % / ratio / rate + suspense | 2–4 each |
| 5.7 | Push Trades: check Stock Summary against the broker holding statement, then confirm per company | 2 per company |

Friction and risks:
- Ledger suggestions are **recomputed per group, not remembered**. Nothing
  learns that "Investor X + Zerodha ⇒ these 8 ledgers" (see `06`,
  "group templates").
- **Import order matters.** FIFO seeds from Tally's *today* snapshot, so
  importing June notes before May notes, or pushing a later sell first, locks
  in a non-FIFO allocation (`03` #5).
- Intraday trades are treated as delivery. Capital gains ignore
  grandfathering and the 23-Jul-2024 regime change (`04`).

## 6. Month-end / year-end (not supported in-app)

Today the accountant has to do these steps manually in Tally or Excel:
- Bank reconciliation (BRS). The pushed vouchers carry no bank allocation or
  instrument date (`04` §3).
- Match 26AS/AIS/TIS against booked income and TDS.
- Build a capital-gains schedule (Schedule CG / 112A) from the booked ledgers.
- Close the FY and carry forward (the app has no concept of a locked period).
