# 03 — Loopholes & Risks

> **Re-audited at v1.0.0 (2026-11-22)** against `main` @ `9ef6cb9`. Each finding carries a *Status at v1.0.0* line; the open ones map to [DECISIONS.md](DECISIONS.md) or [TASKS.md](TASKS.md). Line numbers in the original text are from 2026-09-30 and are stale — the status lines cite current ones.

Ranked by impact on book accuracy × likelihood. Each entry gives the
evidence, a failure scenario, and a suggested fix.

Severity: **S1** corrupts books or tax outcome silently · **S2** wrong result
that a careful user may catch · **S3** friction, or a rare edge case.

---

## S1 — silent integrity risks

### 1. Expected opening double-counts pushed entries [Verified]
- **Status (2026-10-17):** **Fixed** — `net_pending` excludes pushed entries (regression test).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `db/store.rs:196-215` filters `tally_voucher_id IS NULL` (and takes a `before` date for the as-of anchor); test `net_pending_excludes_pushed_entries` (`store.rs:3434`).
- **Where:** `src-tauri/src/db/store.rs:73` (`net_pending`), used by
  `commands/import.rs:343-348`.
- **What:** `net_pending` sums every active entry for the bank ledger. It
  doesn't exclude `tally_voucher_id IS NOT NULL`. Those pushed entries are
  already inside Tally's closing balance, so they get counted twice.
- **Scenario:** Import April → push April → refresh ledgers → import May. May
  shows a "severe" opening mismatch equal to April's net movement. The user
  overrides with a comment. After a few months, overriding is a habit and a
  *real* missing statement goes unnoticed.
- **Fix:** Add `AND tally_voucher_id IS NULL` to both sums, plus a regression
  test that covers push then import.

### 2. Pushed vouchers carry blank narration [Verified]
- **Status (2026-10-17):** **Fixed** — `vouchers::push_narration`: the user's narration, else the preserved statement narration (mirrors carry their source's). Reference in `BANKALLOCATIONS` not done (`04` §3).
- **Status at v1.0.0 (2026-11-22):** **Fixed (core), sub-item open.** `vouchers/mod.rs:37-43` `push_narration`; test `:136`. Still no `BANKALLOCATIONS` / instrument number on the bank line (`tally/xml.rs:1021-1057`) and `reference` is not a narration fallback → decision **D-BRS** in [DECISIONS.md](DECISIONS.md).
- **Where:** `db/store.rs:927` stores `narration = ""`.
  `vouchers/mod.rs:57` and `tally/xml.rs:764` push it unchanged.
- **Scenario:** In Tally, every unedited voucher has an empty narration and no
  UTR/cheque reference. The audit trail for scrutiny or assessment is lost,
  and so is the counterparty name, which is often the only evidence of a
  transaction's nature.
- **Fix:** At render time, use
  `narration || statementNarration || reference`, or a configurable template
  such as `{narration} | {statementNarration} | Ref {reference}`. Also emit
  the reference in `BANKALLOCATIONS` (`04` §3).

### 3. Backend doesn't lock pushed bank entries [Verified]
- **Status (2026-10-17):** **Fixed** — `ensure_not_pushed` in every `store.rs` mutator (entry + partner); bulk actions skip pushed rows; expense enrichment only records `metadata.expense` on pushed entries; pushed entries are never transfer-matching candidates (import auto-merge could supersede a pushed voucher). No "Amend in Tally" flow yet.
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified; sub-item open.** `ensure_not_pushed` (`db/store.rs:680-703`) on ~20 mutators incl. partners; tests `store.rs:4629`, `:4653`. Expense/phone enrichment writes only `metadata.expense` (`store.rs:2849-2908`; no hard guard call there — task T-14). No "Amend in Tally" flow (`voucher_message` is always `ACTION="Create"`) → decision **D-AMEND**.
- **Where:** `set_counterpart` (`store.rs:1849`), `clear_counterpart`
  (`:1862`), `set_narration` (`:1893`), `soft_delete` (`:1906`),
  `apply_expense_enrichment` (`:2801`), and the convert/merge/unmerge
  functions. None check `tally_voucher_id`. The only guards are the UI and the
  bulk-availability SQL (`store.rs:1611-1621`).
- **Scenario:** An expense report applied after the push rewrites the ledger
  and narration of already-pushed entries. Or a pushed entry is soft-deleted.
  The app's books now differ from Tally, and nothing re-pushes or warns.
- **Fix:** One `ensure_not_pushed(conn, id)` guard in every mutator
  (including partner rows). For intentional post-push changes, add an
  explicit **"Amend in Tally"** flow that re-pushes with the same REMOTEID
  (ALTER) and logs it.

### 4. No read-back or reconciliation from Tally [Verified]
- **Status (2026-10-17):** **Open** — needs a voucher export verified against a live Tally (Tally exports its own REMOTEID, not ours, so read-back must key on MASTERID). Partly mitigated: the next statement import's as-of opening check (#11) now surfaces a pushed bank voucher deleted/edited in Tally.
- **Status at v1.0.0 (2026-11-22):** **Open.** No voucher export request exists (`tally/xml.rs:51-211`); `tally_voucher_id` is our REMOTEID. Mitigation unchanged (the as-of opening check at the next import). → decision **D-READBACK**.
- **Where:** No command exports vouchers from Tally. `tally_voucher_id` holds
  our own REMOTEID (`commands/vouchers.rs:108`), not Tally's MASTERID/GUID.
- **Scenario:** Someone deletes or edits a pushed voucher in Tally, or the
  import "succeeded" but was ignored (#6). The app still shows the entry as
  pushed. Year-end numbers won't match and nobody knows why.
- **Fix:** A "Verify pushed" job that exports vouchers by REMOTEID and date
  range and diffs amount, ledgers and date. Surface it as a reconciliation
  panel on the Push screen. Store Tally's returned `LASTVCHID`/MASTERID.

### 5. Trade FIFO ignores the sell date against Tally lots [Verified]
- **Status (2026-10-17):** **Resolved by the 2026-10-17 trade-push rework** — snapshot as of the earliest pending date + full replay of every group from there, with re-booking.
- **Status at v1.0.0 (2026-11-22):** **Fixed (redesigned), re-verified.** Replay from the earliest pending date over a snapshot as of that date (`commands/trade_vouchers.rs:233-272`), re-booking changed pushed groups (`:637-730`); tests `trades/holdings.rs:798`, `commands/trade_vouchers.rs:1537`. Stock changed outside the app on/after D is warned, not blocked (`:426-457`) — acceptable.
- **Where:** `commands/trade_vouchers.rs:92,136` fetch holdings as of
  **today**. `trades/holdings.rs:309-324` seeds every Tally lot into the pool
  without checking `acquired <= sell_date`.
- **Scenario A:** Import the Jun-2025 note first and push it. Then import the
  May-2025 note, which has a sell. The May sell draws from what's left after
  June, not from what existed in May.
- **Scenario B:** A buy on 2025-08-01 was entered manually in Tally. A
  back-dated sell on 2025-07-15 can consume that August lot.
- **Impact:** Wrong cost basis, wrong STCG/LTCG split, wrong ITR.
- **Fix:** (a) Refuse or block a sell when a pool lot's `acquired` is after
  the sell date. (b) Fetch holdings **as of the day before the earliest
  pending sell**, not today. (c) Warn when pending groups are older than the
  newest *pushed* group for the same stock and godown ("out-of-order push;
  earlier CG vouchers may need re-computation").

### 6. Push treats non-error responses as success [Likely]
- **Status (2026-10-17):** **Fixed** — `parse_voucher_response` requires `CREATED + ALTERED ≥ 1`, no `EXCEPTIONS`, and recognisable counters.
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `tally/xml.rs:1116-1135` `parse_voucher_response`; test `:1465` covers IGNORED / EXCEPTIONS / HTML / empty.
- **Where:** `tally/xml.rs:616-652` only checks `<ERRORS>` and `<LINEERROR>`.
- **Scenario:** Tally answers with `CREATED 0 / ALTERED 0 / EXCEPTIONS 1` or
  `IGNORED 1`. Another HTTP service on :9000 returns a plain body. In both
  cases `parse_import_response` returns `Ok` and the entry is stamped pushed.
- **Fix:** Require `CREATED + ALTERED >= 1` and `EXCEPTIONS == 0` for a
  voucher import. Treat a response with no recognised counters as failure.

### 7. Reference-keyed dedupe ignores amount, date and direction [Verified]
- **Status (2026-10-17):** **Fixed** — reference keys include the signed amount (`{bank}|R|{ref}|{amount}`). Existing stored keys keep the old shape (pre-release test data).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `ingest/dedupe.rs:32-37` key `{bank}|R|{ref}|{signed amount}`; tests `:115`, `:123`. Date is deliberately not keyed. The "old stored keys" caveat is moot (schema flattened into `0001`).
- **Where:** `ingest/dedupe.rs:29-35`. With a usable reference the key is
  `{bank}|R|{reference}` only. Six characters counts as "usable", so cheque
  numbers qualify.
- **Scenario:** An IMPS charge, a GST-on-charge line or a reversal carries the
  same UTR as the parent transaction. It's flagged `withinFileDuplicate` or
  `duplicateOf` and **defaults to skip**. With any skip present, the
  closing/total checks are disabled (kept-rows-only rule), so one of the main
  safety nets is gone for that import.
- **Fix:** Key on `reference + amount + direction` (and date for cheques).
  Treat same-reference/different-amount as "related", not "duplicate".

### 8. A wrong-ledger import can't be undone [Verified]
- **Status (2026-10-17):** **Fixed** — Day Book ⋮ → *Void whole statement…* (`void_statement`, migration `0002`).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `db/store.rs:77-170` `void_statement` (hash renamed `~voided~{id}`, refuses pushed, coverage excludes voided); UI moved to **Statements** (`StatementsView.tsx:93`); tests `store.rs:3642`, `:3688`. (Its columns now live in `0001_schema.sql`, not a `0002` migration.)
- **Where:** `statements.file_hash UNIQUE` plus `find_statement_by_hash`
  (`store.rs:23`), which ignores whether the statement's entries were deleted.
  No `delete_statement` command exists (see the IPC list in `src/lib/ipc.ts`).
- **Scenario:** Statement saved against the wrong HDFC account. The user
  soft-deletes all its entries, then re-imports against the right ledger:
  rejected as "already imported". Coverage for the *wrong* account still
  includes the statement's dates (`account_coverage`, `store.rs:3041`).
- **Fix:** Add **"Void statement"**: soft-delete the statement row with a
  comment, cascade to its entries and signatures, and exclude voided
  statements from the hash check and coverage. Refuse if any entry is pushed.

### 9. Incomplete cross-posting mirrors are neither blocked nor pushed [Verified]
- **Status (2026-10-17):** **Fixed** — incomplete mirrors count as blockers (in the cross-posted company) and are warned in the summary.
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `db/store.rs:3065-3081`, `push_blockers` `:3202-3222` no longer filters mirrors; test `store.rs:4207`.
- **Where:** `push_blockers` filters `e.is_mirror = 0` (`store.rs:3089`).
  `entries_to_push` requires `status = 'valid'` (`store.rs:3111`). The push
  summary only counts **valid** mirrors (`store.rs:3016-3023`).
- **Scenario:** The source (bank → Family Loan) pushes. Its mirror (Family
  Loan → external head) has no head, so it's skipped silently. Company B's
  books are missing the expense.
- **Fix:** Count incomplete mirrors as blockers, and show them in the summary.

---

## S2 — wrong results a careful user may catch

### 10. Push gate is global across companies [Verified]
- **Status (2026-10-17):** **Fixed** — per-company readiness + push (`push_vouchers(cutoff, company)`).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `commands/vouchers.rs:83-113` `push_vouchers(cutoff, company)`; per-company buttons `VouchersView.tsx:324`.
`push_blockers` (`store.rs:3082`) and `push_vouchers` have no company scope.
One unresolved transfer anywhere blocks every company's push.
**Fix:** A per-company gate and push (the trade push already does this).

### 11. Opening check uses Tally's current closing, not as-of-date [Verified/Design]
- **Status (2026-10-17):** **Fixed** (as-of request verified live on the Dummy company 2026-10-17, balance-sheet ledgers) — expected opening anchored on Tally's balance as of the day before the statement's first date + pending entries before it + leading duplicate rows; falls back to the current balance with a warning.
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `tally/xml.rs:96-148` `ledgers_request_as_of`; `commands/import.rs:554-607` `OpeningAnchor` (preview + confirm), fallback with warning.
`ledgers_request` (`tally/xml.rs:60`) fetches `CLOSINGBALANCE` without
`SVTODATE`. The cached value is up to 24h stale. Importing a gap-filling
earlier statement, or any Tally voucher dated after the statement, gives a
false severe mismatch.
**Fix:** Fetch the ledger balance **as of (first txn date − 1)** at preview
time (a small live call), and exclude pushed entries dated after that.

### 12. Coverage gaps come from transaction dates [Verified]
- **Status (2026-10-17):** **Fixed** — `csv_import::period` parses the declared period; editable on the preview; saved as coverage (widened to the kept rows).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `csv_import/period.rs`; editable on the preview (`ImportView.tsx:1032-1039`); saved widened to kept rows (`store.rs:879-880`).
`save_import` sets `from_date`/`to_date` from the min/max **kept** row
(`store.rs:794-795`). Coverage (`store.rs:3041`) flags any >1-day hole. A
statement for 1–30 Apr whose first transaction is on the 3rd shows a gap.
**Fix:** Parse the statement period from the header metadata ("Statement
from … to …"), fall back to transaction dates, and let the user edit the
period on preview.

### 13. Split/demerger ignores lots bought in the same push [Verified/Design]
- **Status (2026-10-17):** **Resolved by the rework** — corporate actions consume every lot the replay holds, earlier pushed or pending buys included.
- **Status at v1.0.0 (2026-11-22):** **Fixed (superseded by the replay), re-verified.** CAs consume every lot held at the ex-date (`trades/holdings.rs:34`); test `holdings.rs:904`.
`take_opening_lots` (`holdings.rs:587`) only takes `from_tally` lots, by
design, to match the renderer. Economically, shares bought **before the
record date** and pushed in the same batch must also be split or demerged.
The result is wrong quantities for those lots and a wrong cost basis
afterwards.
**Fix:** Block the corporate-action group if a pending, earlier-dated buy of
the same item and godown exists ("push the buy first, then the CA"), or
include those lots in both renderer and pool.

### 14. Expense matching: exact date, no direction [Verified]
- **Status (2026-10-17):** **Fixed** — ±3-day window (nearest wins), direction when the report spells it out, already-enriched entries excluded.
- **Status at v1.0.0 (2026-11-22):** **Fixed.** `expense/matching.rs:32` (±3 days), `:140-167`, tests `:249`, `:262`; reused by phone matching (`mobile/matching.rs`). The "already-enriched entries excluded" part wasn't located in code by this pass → task T-13 (confirm + test). The Import Expense screen itself was removed 2026-11-18.
`expense/matching.rs:63-79` buckets by `(account, date, amount_abs)`. Card
posting lag makes rows "unmatched", and refunds can match debits.
**Fix:** A ±N-day window (default 3, nearest date wins) plus the expected
direction (expense = withdrawal). Also exclude entries already enriched by
another report.

### 15. Ledger names are pushed from a stored snapshot [Verified]
- **Status (2026-10-17):** **Resolved earlier** — every write re-fetches names live by GUID (`live_masters`).
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** `commands/vouchers.rs:123-135` live masters per push.
`render_tally_message` uses `debit_ledger_name`/`credit_ledger_name` stored at
classification time (`vouchers/mod.rs:42-43`). A ledger renamed in Tally
since then makes the push fail ("ledger does not exist"). The same applies to
trade groups.
**Fix:** At render time, resolve the name from the cache by GUID (refresh
first), and block with a clear message if the GUID has vanished.

### 16. Group classification reads only the immediate parent [Verified]
- **Status (2026-10-17):** **Resolved earlier** — configurable group roles with ancestor lineage (`group_roles`).
- **Status at v1.0.0 (2026-11-22):** **Fixed.** `group_roles.rs` (role by parent or any ancestor) + Settings → Group roles.
`is_bank_group`/`is_cash_group`/`is_od_group` (`tally/xml.rs:517-542`) look
at `PARENT` only. Ledgers under user sub-groups aren't recognised. Substring
matching also misfires: any parent containing "bank" (e.g. a custom "Bank
Charges" group) counts as a bank, and "occ" can match unrelated names.
**Fix:** Fetch the group master list with each group's parent, resolve every
ledger's **primary group chain**, and classify by Tally's reserved primary
groups (Bank Accounts, Bank OD A/c, Cash-in-Hand).

### 17. Timeout retry and auto-launch [Verified]
- **Status (2026-10-17):** **Fixed** — retry/launch only on a failed connection to a local endpoint with an installed TallyPrime/ERP 9 found; timeouts are reported, never re-sent. Exe path is detected, not a setting.
- **Status at v1.0.0 (2026-11-22):** **Fixed.** `tally/client.rs:21` `is_local_endpoint`, `:124-127` TallyPrime then ERP 9, `:263-287` launch local only; timeouts not re-sent. Exe path is auto-detected, not a setting (no change proposed).
`post_xml` (`tally/client.rs:76-85`) treats a **timeout** as "unreachable",
spawns Tally and **re-sends the voucher**. A slow Tally that did create the
voucher gets a second create. REMOTEID should make it an alter, but that's
unverified with `ACTION="Create"`. The launch path is ERP 9-only and runs even
for remote hosts.
**Fix:** Only auto-launch on connection-refused to localhost. Don't auto-retry
writes on timeout; re-query by REMOTEID instead. Make the exe path a setting,
with TallyPrime detection.

### 18. `SVCURRENTCOMPANY` must be loaded [Likely]
- **Status (2026-10-17):** **Resolved earlier** — every write resolves the company live and refuses one that isn't open in Tally.
- **Status at v1.0.0 (2026-11-22):** **Fixed, re-verified.** Live company resolution before every write (`commands/vouchers.rs:123-135`).
If the target company isn't open in Tally, behaviour varies by version: an
error, or an import into the *active* company. The push doesn't verify the
company is loaded before posting.
**Fix:** Pre-flight each push by fetching the loaded company list and
confirming the target is present. Consider also sending
`SVCURRENTCOMPANY` with the company GUID/number.

---

## S3 — friction and edge cases

19. **Rules aren't company-scoped** (`rules` table; `store.rs:850`). Once
    revived, a rule's `ledger_guid` from company A would be written into
    company B's entries. Must be fixed before revival (`05`).
    *v1.0.0:* **Superseded** — rules engine removed; the `learn/` learner is company-scoped (`db/learn.rs:57-70`, GUIDs embed the company, cross-company examples transfer by name only).
20. **Expense narration bypasses partner propagation.** `apply_expense_enrichment`
    runs a raw `UPDATE … narration` (`store.rs:2834`) instead of
    `set_narration`, so a transfer or cross-post partner keeps the old text.
    *v1.0.0:* **Obsolete** — enrichment no longer touches narration (`store.rs:2849-2905`).
21. **LTCG test is `> 365 days`** (`vouchers/trade.rs:1155`). The law says "more than
    12 months", which differs around leap years. It also applies to every
    instrument, including ETFs with different thresholds (`04`).
    *v1.0.0:* **Fixed** — calendar-month test with a per-class table (`trades/holding_period.rs:111-116`).
22. **No FY or period lock.** Nothing stops an import, edit or push into a
    period already filed or audited.
    *v1.0.0:* **Open** → decision **D-LOCK**.
23. **No idle auto-lock**, and **no encrypted backup/export** of the DB (`07`).
    *v1.0.0:* **Partial** — encrypted backup / restore / delete-all done (`backup.rs`, Settings › Data). Idle auto-lock still missing → **D-IDLE**; scheduled backup → **D-BACKUP**.
24. **Tally master requests for stock items and godowns aren't verified live**
    (`tally/xml.rs:99`). An empty picker would look like "no stock items".
    *v1.0.0:* **Open** — `masters_request` still "Not yet verified" (`tally/xml.rs:145-149`); stock groups and holdings are verified → task T-4.
25. **Statement save when every row is skipped** writes a statement with
    NULL dates. The coverage query drops it, so the file is "imported" but
    invisible.
    *v1.0.0:* **Partial** — the declared period usually fills the dates now (`store.rs:879-880`), but a file with no period and every row skipped still saves NULL dates → task T-12.
