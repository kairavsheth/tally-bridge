# Decisions pending — Tally Bridge (desktop)

Re-audit of `main` @ `9ef6cb9` (tag **v1.0.0**), 2026-11-22. Every open audit
point that needs a product, scope or policy call from Kishan is listed here,
once, with the audit findings it covers. Engineering work that needs no
decision is in [TASKS.md](TASKS.md).

**How this works.** Tick a decision and write the chosen option next to it
(or tell Claude in the project thread). The tasks that choice creates are then
added to [TASKS.md](TASKS.md) and the decision moves to *Decided* at the
bottom. **Nothing listed here appears in TASKS.md until it is decided.**
"Recommended" is Claude's suggestion, not a decision.

Source keys: `03 #4` = finding 4 in `03-loopholes-and-risks.md`; `04 §3` =
section 3 of `04-bookkeeping-and-itr-gaps.md`; `06 1.4` = roadmap item; etc.

---

## A. Books integrity & Tally sync

- [ ] **D-READBACK — Check pushed vouchers against Tally?** (`03 #4`, `06 1.4`, `02 §4`)
  Today nothing notices a pushed voucher that was later deleted or edited in
  Tally, except the next statement import's as-of opening check.
  - A. Defer; rely on the as-of opening check.
  - B. Full read-back: export vouchers per company/date range, diff amount / ledgers / date against pushed entries, panel on Push to Tally (large; envelope must be verified on a live Tally; key on Tally's MASTERID, not our REMOTEID).
  - C. Cheap interim: per bank ledger, Tally's balance as of the cutoff vs our opening + pushed sum, shown on Push to Tally (reuses `ledgers_request_as_of`).
  - *Recommended:* C now, B later.

- [ ] **D-BRS — Make pushed bank vouchers reconcile in Tally's BRS?** (`03 #2` sub-item, `04 §3`, `06 6.2`, `02 §6`)
  Vouchers carry no `BANKALLOCATIONS` (instrument no., bank date), so every
  entry is reconciled by hand in Tally.
  - A. No; the UTR already sits in the narration.
  - B. Yes: emit `BANKALLOCATIONS` on the bank line (bankers' date = statement date, instrument no. = reference); needs a live-Tally check.
  - C. Middle: append `Ref <reference>` to the narration when it isn't already in it.
  - *Recommended:* B (books reconciled on push), only if you reconcile in Tally's BRS; else C.

- [ ] **D-AMEND — Can a pushed bank entry be changed from the app?** (`03 #3` sub-item)
  Pushed entries are read-only in the backend; there is no re-push path for bank vouchers.
  - A. Pushed is final; fix it in Tally (current).
  - B. "Amend in Tally": an explicit action that re-renders and re-posts with the same REMOTEID (ALTER) and logs it.
  - C. "Mark as edited in Tally" note only, no re-push.
  - *Recommended:* A for now; revisit with D-READBACK B.

- [ ] **D-LOCK — Lock filed / audited periods?** (`03 #22`, `04 §6`, `06 1.5`, `05` safety rail 4, `02 §6`)
  - A. Per-company "locked through" date: refuse import, edit, classification and push on or before it, banner on screens.
  - B. Soft lock: allow with a required reason.
  - C. None; rely on Tally's own period lock and pushed-is-read-only.
  - *Recommended:* A.

- [ ] **D-CONFIRM-TRUST — Should statement confirm stop trusting the frontend's rows?** (`01` doc drift D2)
  `confirm_import` re-checks balances, comments and the opening, but takes rows, dedupe keys, file hash and period from the frontend payload. CLAUDE.md claims it "doesn't trust the frontend".
  - A. Fix the wording only.
  - B. Keep the parsed preview server-side by file hash (as trade import already does) and accept only decisions from the frontend.
  - *Recommended:* B.

- [ ] **D-PREFLIGHT — Up-front push pre-flight panel?** (`06 1.7`)
  Live masters are resolved per push and failures are per entry; there is no single "will this push work" list.
  - A. Leave failures to per-entry results.
  - B. Read-only pre-flight on Push to Tally: company open, every ledger GUID present, dates inside the books period (see task T-11), stock items batch-wise (task T-10).
  - *Recommended:* B (small, builds on T-10/T-11).

## B. Security & operations

- [ ] **D-IDLE — Idle auto-lock?** (`03 #23`, `07` security, `02 §0`)
  - A. Off by default, configurable.
  - B. On by default (15 min), configurable.
  - C. None.
  - *Recommended:* B.

- [ ] **D-BACKUP — Automatic backups?** (`06 1.6`, `07`)
  Manual encrypted backup / restore exists (Settings › Data).
  - A. Manual only (current).
  - B. Opt-in automatic backup to a chosen folder on lock / exit, keeping the last N.
  - C. Timed (daily) to a chosen folder.
  - *Recommended:* B.

- [ ] **D-DEVAUTH — Insecure dev unlock in release builds?** (`07` security)
  `TALLY_BRIDGE_INSECURE_DEV_AUTH` is honoured in release builds, and a vault holding a dev-secret key still unlocks (`auth/mod.rs:55-56`, `:404-408`).
  - A. Compile it out of release builds (a dev-key vault then needs the recovery code / passkey).
  - B. Keep it, with a persistent red banner + "re-protect with a key".
  - C. Leave as is.
  - *Recommended:* A — but tell us first if any real install uses dev mode.

- [ ] **D-REMOTE — Remote Tally host over plain HTTP?** (`07` security)
  - A. Warning in Settings and on Push when the host isn't local.
  - B. Require a one-time acknowledgement.
  - C. Block unless an "allow remote Tally" setting is on.
  - *Recommended:* A.

- [ ] **D-LOG — App log file: what may it contain?** (`07` operational)
  No log file exists for parse / converter / Tally errors.
  - A. Errors and timings only, no amounts / narrations / names; 7-day rotation; "Copy diagnostics" button.
  - B. Full detail (incl. financial data, stays on disk unencrypted).
  - C. No log file.
  - *Recommended:* A.

## C. Classifier (Classify Bank / Trades learner)

- [ ] **D-TRUST — Ever auto-accept without review?** (`05` tier "Auto", `05` safety rails)
  Everything the learner fills stays "to review"; push needs every entry reviewed.
  - A. Never (current, safest).
  - B. Opt-in per counterparty after N consecutive accepts: treated as reviewed, listed in an audit view, never above an amount limit.
  - *Recommended:* A until the learner has a season of history; then revisit B.

- [ ] **D-DECIDEDBY — Show who decided each value?** (`05` flaw 6, impl 1/5)
  - A. No; reviewed + un-review history is enough.
  - B. "Decided by" badge + filter (accepted suggestion / typed / seed / bulk).
  - *Recommended:* B (cheap; the data mostly exists in `learn_assignments`).

- [ ] **D-ANOMALY — Flag new payees and unusual amounts in review?** (`05` review queue, safety rail 1)
  - A. No.
  - B. Advisory badges: "first time this counterparty", "amount > 3× its median", "above company limit".
  - *Recommended:* B.

- [ ] **D-STARTER — Ship starter knowledge for common narrations?** (`05` heuristics, `04 §4`)
  Bank charges, interest, GST-on-charges, tax payments (CBDT/GSTN), card bill payments are learned from scratch today.
  - A. Pure learning + your own Tally seed file (current).
  - B. Ship a built-in starter seed (keywords → ledger *roles*, mapped per company).
  - *Recommended:* B, small.

- [ ] **D-PINRULE — Deterministic "always map this payee to X" rules?** (`05` explicit rules; design decision D3 removed rules)
  - A. No, learn only (current design).
  - B. Thin "pin" layer on top of the learner.
  - *Recommended:* A.

- [ ] **D-COUNTERPARTY-FILTER — Store the parsed counterparty and allow `counterparty:` filtering?** (`05` step 1)
  - A. No.
  - B. Yes (persist at import / re-parse, add query field).
  - *Recommended:* B.

## D. Tax / ITR scope (needs a CA's view where noted)

- [ ] **D-GRANDFATHER — Section 112A grandfathering (pre-1-Feb-2018 cost = FMV rule)?** (`04 §1`, `06 4.5`) — CA
  - A. Out of scope; books at actual cost, CA adjusts in the ITR.
  - B. Manual FMV per scrip.
  - C. Import the exchange's 31-Jan-2018 price file once.
- [ ] **D-REGIME — Separate STCG/LTCG ledgers before / from 23-Jul-2024?** (`04 §1`, `06 4.5`) — CA
  Holding-period rules already honour the date; gains still go to one STCG and one LTCG ledger.
  - A. Separate ledgers chosen by trade date (cut-over as a setting).
  - B. One ledger; split by date in a report.
  - C. Neither.
- [ ] **D-INTRADAY — Intraday (speculative) trades?** (`04 §1`, `06 4.4`) — CA
  - A. Route same-day square-offs to a Speculative P&L ledger, outside FIFO.
  - B. Detect and warn only.
  - C. Document as a limitation.
- [ ] **D-FNO — F&O?** (`04 §1`)
  - A. Never (document + warn when a note contains F&O).
  - B. P&L-only journal per settlement.
  - C. With turnover / audit-threshold report.
- [ ] **D-BUYBACK-OLD — Buybacks before 1-Oct-2024?** (`04 §1`)
  They are currently always booked the post-Oct-2024 way (deemed dividend).
  - A. Block with a message.
  - B. Render as an ordinary sale (capital gain) by date.
- [ ] **D-CG-REPORT — Year-wise capital-gains / loss summary and Schedule 112A export?** (`04 §1`, `06 5.1`)
  - A. Leave to Tally reports and the CA.
  - B. Read-only summary screen + CSV export.
- [ ] **D-INCOME — Recognise income for ITR (interest, FD + TDS, dividends, rent, refunds, salary)?** (`04 §4`, `04 §1` dividends, `06 5.2`)
  - A. Leave it to the learner + seed.
  - B. Explicit income-type tags on entries + an income summary with TDS.
- [ ] **D-AIS — AIS / TIS / 26AS reconciliation?** (`04 §4`, `06 5.3`, `02 §6`) — CA on formats
  - A. Out of scope.
  - B. Defer to after ITR-season basics.
  - C. Build: import AIS JSON, match payer / amount / date both ways.
- [ ] **D-GST — GST / TDS on expenses and payments?** (`04 §5`)
  - A. Out of scope (individual / HUF books); document it.
  - B. Per-ledger GST rate + auto-split (only after D-SPLIT B).
- [ ] **D-COSTING — Tally stock valuation (Avg. Cost) vs our FIFO capital gains?** (`04 §2`)
  The app creates stock items as Avg. Cost; CG vouchers use FIFO, so Tally's stock valuation won't equal the CG cost basis.
  - A. Create new items with FIFO costing (and warn on existing ones).
  - B. Warn on push when an item isn't FIFO.
  - C. Accept and document (CG vouchers are authoritative).

## E. Bookkeeping features

- [ ] **D-SPLIT — Split (multi-line) bank entries?** (`04 §3`, `06 6.1`)
  - A. Two-line only; split in Tally.
  - B. N counterpart lines per entry (schema, Classify Bank editor, renderer).
  - C. Narrow special cases only (e.g. EMI principal + interest).
- [ ] **D-BILLWISE — Bill-wise details for party ledgers?** (`04 §3`)
  - A. None.
  - B. Default "On Account" `BILLALLOCATIONS` for bill-by-bill party ledgers.
  - C. Bill picker (Agst Ref).
- [ ] **D-COSTCENTRE — Cost centres?** (`04 §3`, `06 6.3`) — A. No. B. Optional column.
- [ ] **D-YEAREND — Year-end checklist?** (`06 5.4`) — A. Extend Home's "needs attention". B. Dedicated screen. (Most useful after D-LOCK / D-BRS / D-AIS.)

## F. Workflow & polish

- [ ] **D-INBOX — Folder watch / inbox for dropped files?** (`06 3.2`) — A. No. B. Bank statements only. C. Statements + contract notes.
- [ ] **D-GODOWN — Create missing godowns from the app (like stock items)?** (`06 4.3`) — A. No. B. Yes.
- [ ] **D-UNDO — Session undo for Classify Bank edits?** (`06 6.4`) — A. No (un-review exists). B. Session undo stack.
- [ ] **D-LLM — LLM help for counterparty names?** (`06 6.5`) — A. No. B. Opt-in local model only.

## G. Repo & docs

- [ ] **D-FIXTURES — Anonymised real samples for tests?** (`07` testing)
  Real statements, contract notes and docling output found every parser bug so far, but none are in the repo.
  - A. You supply anonymised samples → committed under `src-tauri/tests/fixtures/`.
  - B. Keep them local-only (git-ignored), tests run when present.
  - C. None.
- [ ] **D-CLAUDEMD — Split CLAUDE.md (2,070 lines)?** (`07` docs)
  - A. Short CLAUDE.md + `docs/architecture.md` + `docs/flows/*.md`.
  - B. Only prune changelog-style text.
  - C. Leave.

---

## Decided

*(none yet — decisions move here with the chosen option and the tasks they created)*
