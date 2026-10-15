# Corporate actions — history of the first implementation

> **Superseded (2026-10-06).** Corporate actions are now fetched from the
> BharatStock market-data API and entered on the **Corporate Actions** screen
> (Alt+A) — see *Corporate actions module* in `CLAUDE.md`. That module creates
> trade groups that reuse the renderers and FIFO paths described below (bonus,
> split, demerger, rights), adds **merger** (`build_merger` / `merge_lots`) and
> books a **buyback** as a plain sell. The "dormant code" below is live again
> for those groups; what follows is kept as the record of the report-based
> first implementation (2026-10-03).

Corporate actions were being redesigned from scratch ("a completely different
and new story"). This file keeps everything the first implementation knew.
**The review inputs were removed from the app** on 2026-10-03 together with the
old *Review Trades* screen.

## Where corporate actions come from

- Only **tabular transaction reports** (`trades/report.rs`) carry them. A report
  that has any normal buy/sell is rejected outright, because reports don't
  print the charge breakdown regular trades need.
- Each line keeps its printed kind in `trade_lines.corporate_action` (BONUS /
  DE-MERGE / SPLIT / RIGHT ISSUE / Off market / MERGER …), with
  `action = 'corporateAction'`. Dividends are skipped (`skipped_dividends`).
- **Grouping:** bonus and de-merge rows aggregate into one group per
  investor + scrip + date, with quantities summed.
- **Line predicates** (all in `trades/mod.rs`): `is_bonus_line`,
  `is_demerger_line` (prefix "demerg"), `is_split_line` ("split" /
  "consolidat" / "subdiv") and `is_right_issue_line` ("right"). Labels are
  normalised to lowercase alphanumerics first.

## The removed review inputs (what the user had to supply)

All of them were entered on the old Review Trades screen. They are stored on
`trade_groups`; the columns remain because migrations are never edited.

| Kind | Input | Column (migration) | Notes |
| --- | --- | --- | --- |
| Demerger | Parent stock item: the Tally stock whose lots are split | `parent_stock_item` (0016) | Name-keyed dropdown fed from Tally's stock items |
| Demerger | Cost % moving to the demerged company | `demerger_cost_bps` (0016) | Basis points, typed as a % (e.g. 13.51 → 1351) |
| Split | Old : new ratio | `split_ratio_from` / `split_ratio_to` (0017) | Typed as "1:5" or "1/5"; a reverse split is "5:1" |
| Rights issue | Subscription rate (₹ per share, the price paid) | `right_issue_rate` (0018) | 1e-4 rupees. The report prints the *market* rate, never the cost |
| Rights issue | Suspense ledger (credited) | `suspense_ledger_guid` / `_name` (0018) | Ledger picker |
| Bonus | Capital ledger (±1-paise balancing pair) | `capital_ledger_*` (0015) | **Still live.** Bonus is a normal learner slot (`capitalLedger`) |

The old status treated a missing input as blocking; for a while the new
status listed missing inputs under "to assign". Both are gone. Every
corporate action except a bonus now shows **CA — pending** and can't be
pushed.

## How each one rendered (verified against Tally at the time)

- **Bonus** (`render_bonus_message`, *still live*)
  - The voucher is a zero-cost receipt of the summed quantity into a
    `"{YYYYMMDD} Bonus"` batch, with no ledger amount and no inventory rate or
    amount.
  - There is no party ledger. A self-cancelling ±1-paise pair on the capital
    ledger (Dr 0.01 / Cr 0.01) makes Tally keep the otherwise-zero voucher.
  - It uses the corporate-action trade date.
- **Demerger** (`build_demerger(group, tally)` → `render_demerger_message` /
  `render_reallocation`)
  - It needs the live Tally batch lots of the parent, and acts only on the
    group's godown (demat).
  - For each parent lot (cost = `OPENINGVALUE`), three things happen. The lot
    is consumed at full cost (Cr). The retained parent portion is re-received
    at the same quantity and `cost − demerged` (Dr). The demerged-company
    portion is received (Dr): quantity = the report total split across lots
    by `largest_remainder`, cost = `cost × bps`.
  - Both new receipts go into a `"{original batch} Demerged {parent}
    {YYYYMMDD}"` batch with mfdon = the demerge date. The original-date prefix
    keeps FIFO order.
  - Zero-cost lots stay zero-cost. A wholly zero-cost holding gets the
    ±1-paise pair on the inventory ledger.
  - Both stocks book under the group's Shares/ETF ledger (routed by ISIN), so
    the voucher nets to zero.
- **Split** (`build_split(group, tally)`, reusing `render_reallocation`)
  - The new total is `round(total × to / from)` over the **whole godown
    holding**, then distributed across lots by largest remainder. It is never
    rounded per lot (50 shares at 10 : 1 → 5, not 4).
  - Each lot is consumed at full cost and re-received into `"{original batch}
    Split {YYYYMMDD}"` (mfdon = the split date), with unchanged value. A lot
    whose share rounds to zero is absorbed into the largest lot.
  - It runs on the group line's own stock item. A wholly zero-value holding
    blocks.
- **Rights issue** (`build_right_issue(group)` → `render_right_issue_message`)
  - A plain inventory receipt of the summed quantity into a `"{YYYYMMDD} Right
    Issue"` batch (mfdon = the corporate-action date).
  - Shares/ETF Dr `qty × rate`, suspense ledger Cr. No Tally lots needed.
- **Other** (merger / off-market / …): never rendered ("pending review").

## Interaction with FIFO and the Stock Summary (`trades/holdings.rs`)

- `fifo_allocate` processes units by date, then by phase receipt →
  corporate action → sell.
  - A pending demerger or split in the same push transforms the pool:
    `demerge_lots` / `split_lots` mirror the renderer's maths, and batch names
    must stay in lockstep.
  - Only **opening** (Tally) lots are consumed (`Lot.from_tally`). A buy made
    earlier in the same push survives.
- Bonus and rights receipts create batches that a same-push sell can draw
  from.
- `project_holdings` (Stock Summary) folds every corporate action in:
  - bonus and rights receipts add quantity;
  - a demerger adds the demerged company's shares, apportioned across the
    parent's godowns;
  - a split rescales the quantity.
- **Batch-name tiebreak:** FIFO sorts by acquisition date, then batch name.
  After a demerger or split every new batch has the corporate-action date as
  mfdon, so the name's original-date prefix restores procurement order.

## Dormant code (still in the tree, unreachable from the UI)

- **Renderers:** `vouchers/trade.rs` — `build_demerger`, `build_split`,
  `build_right_issue`, `render_reallocation` and their previews, plus tests.
- **FIFO and projection:** `trades/holdings.rs` — the demerger / split / rights
  branches of `fifo_allocate` and `project_holdings`, plus tests.
- **Model fields:** `models::TradeGroupRow` keeps the input fields so those
  paths still compile.
- **Learner slot:** the `suspenseLedger` slot was removed from
  `trades::classify::slots`, but `db::trades::set_slot_value` still maps the
  column.

Decide during the rework: reuse these, or delete them together with the
fields.

## Open questions noted for the rework

- Where should corporate-action inputs be entered, given the new review flow
  (Classify Trades)? Could the learner suggest them, e.g. a demerger cost %
  from past ones for the same scrip?
- Mergers, off-market transfers and buybacks have no voucher format yet.
- A corporate action reported for one demat must never touch another demat's
  holding of the same stock (godown-scoped), and the rework must keep that.
