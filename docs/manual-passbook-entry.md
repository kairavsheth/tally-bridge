# Manual passbook entry (Bank › Passbook entry)

Status: **built** (2026-11-18), as designed below. Code: `src/features/passbook/`
(`PassbookEntryView.tsx` + pure `passbook.ts`), `src-tauri/src/ingest/passbook.rs`,
`src-tauri/src/commands/passbook.rs` (`passbook_opening`, `preview_passbook`),
`commands::import::preview_parsed` (the statement preview, shared). Differences
from the sketch: the review step is the statement import's own preview grid
(`ImportView` with a `preset`), so skips, override reasons and the balance
override work exactly as for a file; balances are typed in the app's sign
(Cr positive, Dr / OD negative) for regular and OD accounts alike; the
statement's file hash is `passbook:<sha256>`; the draft also remembers the last
account (`passbook.lastLedger`).

## Why

Some accounts (co-operative banks, post-office savings, small rural branches)
never produce a digital statement — only a physical passbook. Today those
accounts can't enter Tally Bridge at all, so their transactions are typed into
Tally by hand and skip the Daybook's review, transfer detection and push.

## What it will do

A statement-shaped entry grid where the accountant copies the passbook **row
by row**. The result is saved exactly like an imported statement, so
everything downstream (Daybook, contra / fund-transfer detection, mobile
matching, coverage, Push to Tally) works unchanged.

1. **Pick the account** — company · bank ledger (the same pickers as Import
   statement), plus the passbook page range being entered (optional, kept as
   the statement's file name, e.g. "Passbook pp. 12–14").
2. **Opening balance** — prefilled with the balance the app expects
   (`expected_opening`: Tally's balance before the first date + unpushed
   entries, the same anchor statement import uses); editable, a difference is
   the usual severe mismatch.
3. **Rows** — Date · Particulars · Chq / Ref · Withdrawal · Deposit · Balance.
   Keyboard-first like a spreadsheet: Enter / Tab move right, Enter on the last
   cell adds a row, ↑/↓ move rows, Ctrl+D copies the date from the row above,
   dates accept `d/m` with the year inferred (`parseFlexibleDate`). Exactly one
   of Withdrawal / Deposit per row.
4. **Live reconciliation** — the running balance is recomputed per row; a
   typed Balance that doesn't agree highlights the row (as statement import
   does). The closing balance must match the last typed balance.
5. **Save** — builds the same `ConfirmImportArgs` as a parsed statement:
   one `statements` row (file hash = SHA-256 of the canonical row list, so the
   same entry can't be saved twice; `raw_headers` = the six column names) and
   one `ledger_entries` row per line, with the same duplicate, contra and
   fund-transfer checks and override-with-reason rules. Then, like statement
   import, it opens the Daybook filtered to what was just entered.

## Design notes

- Reuse `ingest::balance` and `db::store::save_import`; the only new backend
  piece is a command that turns typed rows into a `ParsedStatement` (no file).
- A draft in progress should survive switching screens (kept in the encrypted
  `settings` table under `passbook.draft.<ledger GUID>`), because a passbook
  can be long.
- Duplicate detection matters more here: a passbook is often re-entered from
  the last printed line. Overlapping rows with an earlier entry for the account
  are flagged and skipped by default, exactly like an overlapping export.
