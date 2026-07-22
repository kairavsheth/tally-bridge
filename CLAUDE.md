# Tally Bridge

Lightweight desktop app for accountants: import bank statement CSVs/text
exports, review and classify transactions against Tally ledgers, generate
vouchers, and push them to Tally through its local XML API (default
`http://localhost:9000`; the host/port are configurable in **Settings → Tally
connection**, persisted as `tally.host`/`tally.port` and applied to the live
`TallyClient` on save and on unlock — see `TallyClient::build_endpoint` /
`commands::tally::apply_tally_endpoint`). Fully offline — no internet
dependency. (A
rule/history-based suggestion engine is scaffolded but currently **parked** —
classification is manual; see *Current status*.)

## Tech stack

- **Tauri 2** desktop shell, **Rust** backend (`src-tauri/`)
- **Preact + TypeScript + Vite** frontend (`src/`)
- **SQLite via SQLCipher** with **vendored OpenSSL** (rusqlite
  `bundled-sqlcipher` + `bundled-sqlcipher-vendored-openssl`) — no system
  crypto/OpenSSL needed, but the build requires **Perl** (Strawberry Perl on
  Windows) to compile vendored OpenSSL. Data at rest is encrypted; the key
  is released by a FIDO2 passkey and never persisted. See `src-tauri/src/auth/`.

## Commands

```sh
npm install            # once
npm run tauri dev      # run the app (starts Vite + cargo)
npm run tauri build    # production bundle
npm run build          # frontend only: tsc typecheck + vite build
cargo test             # Rust tests (run inside src-tauri/)
cargo clippy           # lint (inside src-tauri/)
```

Linux builds need the Tauri system deps (webkit2gtk-4.1, libgtk-3, etc.) —
see https://v2.tauri.app/start/prerequisites/ — plus `libudev-dev` for the
FIDO2 USB-HID stack (`ctap-hid-fido2`/`hidapi`). Talking to security keys
as a non-root user typically also needs FIDO udev rules
(https://github.com/Yubico/libfido2/blob/main/udev/70-u2f.rules).

Developing without a security key: set `TALLY_BRIDGE_INSECURE_DEV_AUTH=1`
to let setup/unlock fall back to a device-local secret file (loud warning,
never on by default).

## Architecture

Strict layering in the Rust backend (`src-tauri/src/lib.rs` documents it):

| Module | Responsibility |
| --- | --- |
| `commands/` | Tauri IPC handlers. Thin: validate, delegate, map errors. No business logic here. |
| `csv_import/` | Bank-agnostic statement parsing, signal-based (no per-bank templates). Submodules: `delimiter` (single/multi-char detection), `fixed_width` (column-aligned + multipage statements), `table` (transaction-region isolation, date/amount predicates), `columns` (synonym→data column mapping incl. reference + running balance), `amount` (paise parsing, Cr/Dr), `entity` (account/card no), `balances` (summary opening/closing/totals/counts). `extract_table` isolates the raw table (headers + body + metadata lines) and is the shared layout/region foundation under both `parse` (→`ParsedStatement`) and the expense parser. |
| `expense/` | Expense-report import. Reuses `csv_import::extract_table`, then `columns` maps the report's columns onto its own targets (date, **account** = "home account", amount, particulars, category, tags, comment; leftover columns → metadata), and `matching` greedily, one-to-one matches rows to imported statement entries by **account+date+amount** (particulars a weak tie-breaker). Pure; DB lookups (`suggest_ledger`, candidate entries) are wired in `commands/expense`. |
| `trades/` | Trade import (a separate, independent module reusing only the Tally utilities): parses broker **contract notes** — the only source with a full charge breakdown — into **trade groups**. Formats: the Zerodha `<contract_note>` XML export (`zerodha_xml`), contract notes saved as workbooks (`contract_sheet`, via `sheet` = calamine→string grids), and **PDF** contract notes converted to Markdown by an external tool (docling) then parsed by `contract_md` (broker/format-agnostic — keys off two universal table archetypes: per-ISIN WAP summary, or order-level rows). PDF support: `convert` (shells out to the user's configured converter via `spawn_blocking`), `pdf_text` (recovers client metadata from the PDF's own text layer to complement docling's tables), `markdown` (GitHub-table/text block splitter). Shared: `value` (money/rate/qty/date + Cr/Dr parsing), `charges` (charge label → normalized kind), `charge_split` (splitting a group's aggregated charges across its scrips — evenly / proportional-by-value / custom), `matching` (investor→company incl. FY-suffix disambiguation, broker/shares/charge/godown/stock-item/STCG/LTCG suggestions). Trade `amount` is always derived as `qty × WAP-before-brokerage` (never the printed after-brokerage total), reconciled against the printed pay-in/pay-out obligation. **Capital gains**: charges are per-charge **deductible** (all but STT); on a buy they fold into cost of acquisition, on a sell a separate capital-gains voucher books the LTCG/STCG gain (per-FIFO-batch holding period) against the Shares + capital + STCG/LTCG ledgers. **Tabular transaction *reports*** (`report`) are accepted **only for corporate actions** — they omit the charge breakdown regular trades need, so a report carrying any normal buy/sell is rejected: **bonus** receipts render (zero-cost stock receipt), **demergers** render (cost-split across the parent's lots — see below), **splits** render (quantity reallocation at unchanged value), **rights issues** render (inventory receipt at a review-entered subscription rate against a suspense ledger), **other corporate actions import as blocked groups** (voucher review pending), dividends are skipped. Pure; DB context is wired in `commands/trades`; persistence in `db/trades.rs`. See *Trade module* below. |
| `ingest/` | Import reconciliation (pure logic, given DB/Tally context by the command layer): `entity` (mask-aware account matching), `dedupe` (idempotency keys), `balance` (continuity + per-row running-balance flags, kept-rows-only), `contra` (same-company inter-account transfer detection — narration mentions another account by masked last-4 or full account number, via `account_in_runs`), `fund_transfer` (cross-company transfer detection — same account-number narration signal as contra, counterpart in another company). |
| `classify/` | Suggestion engine: rules first, then narration history. (history side still a stub.) **PARKED — inert no-op; see *Current status*.** |
| `rules/` | Pure matching engine (contains/exact/regex), `CompiledRule`, `first_match`. No I/O. **PARKED — inert no-op; see *Current status*.** |
| `vouchers/` | Classified entry → Tally voucher `<TALLYMESSAGE>` (`render_tally_message`): voucher type from **both ledgers' account groups** via `tally::xml::voucher_type` (money=Cash/Bank-not-OD: money↔money=Contra, money debit=Receipt, money credit=Payment, else Journal); stable `REMOTEID` for idempotent re-push. Driven by `commands/vouchers` (`push_summary` + chronological, resumable `push_vouchers`). `vouchers/trade.rs` renders a trade group as a Journal voucher (verified template shape; consumed once trade push wires in). |
| `tally/` | HTTP client + XML envelope builders/parsers. `xml.rs` builds the company/ledger export envelopes and parses GUID, `<BANKDETAILS>` account no, parent group, opening/closing balances; also `is_bank_group` / `is_od_group`. All Tally XML quirks stay here. **Verified against a live Tally version.** |
| `auth/` | Key management: master DB key wrapped (XChaCha20-Poly1305) under authenticator-derived KEKs (HKDF-SHA256) in `vault.json`. Authenticators implement `SecretSource` (FIDO2 hmac-secret semantics): `windows_passkey.rs` (native WebAuthn dialog), `fido2.rs` (raw CTAP2/USB-HID, Linux/macOS), `recovery.rs` (one-time recovery code), INSECURE dev secret when `TALLY_BRIDGE_INSECURE_DEV_AUTH=1`. |
| `db/` | Encrypted connection (`mod.rs`), forward-only migrations (`db/sql/NNNN_*.sql`, **never edit shipped ones**), `cache.rs` (Tally masters cache + TTL), `store.rs` (statement/entry persistence, dedupe, contra merge/fund-transfer link + `transfer_signatures` lookup, `entry_ref` references, soft-delete). |
| `models.rs` | Serde types crossing IPC, all `#[serde(rename_all = "camelCase")]`. **Must stay in sync with `src/lib/types.ts`.** |
| `error.rs` | Single `Error` enum; every command returns `Result<T, Error>` (serialized as its display string). |

Frontend: `src/lib/ipc.ts` is the only place `invoke()` is called — add a
typed wrapper there for every new command, and mirror types in
`src/lib/types.ts`. Views live under `src/features/<area>/`; shared widgets
in `src/components/` (`Combobox`, `Drawer`, `Modal`).

**In-app dialogs**: use the modal service, not `window.confirm`/`prompt`.
`src/components/dialogs.tsx` provides `DialogProvider` (wraps `<App>` in
`main.tsx`) and `useDialogs()` → promise-based `confirm(opts)` and
`prompt(opts)` rendered as in-app modals (`components/Modal.tsx`). Options:
`title`, `message`, `confirmLabel`/`cancelLabel`, `danger` (red confirm),
and for prompts `placeholder`/`initial`/`required`/`multiline`. Esc or a
backdrop click cancels (`confirm`→false, `prompt`→null). The import save
flow uses it for the account-check confirmation and the balance-override
reason prompt; the Day Book grid still uses native dialogs pending rework.

### App shell & keyboard (Tally ERP 9-styled)

`src/app.tsx` renders a title bar, a left **Gateway** menu with highlighted
access keys (grouped under **Bank** / **Trades** / **Config** headings —
`MENU` is a list of groups; `MENU_ITEMS` is the flat view used for keyboard
lookup and the current-screen label), the active screen, and a bottom status
bar showing only the current screen name on the right (the old function-key
button row was removed). Screens and hotkeys: **Alt+S** Import Statement,
**Alt+E** Import Expense, **Alt+T** Import Trades, **Alt+W** Review Trades,
**Alt+D** Day Book (the `ClassifyView`, to be reworked/renamed),
**Alt+P** Push to Tally (the home/summary + voucher-push screen, `VouchersView`),
**Alt+U** Push Trades to Tally (the trade-voucher push screen,
`TradeVouchersView`), **Alt+G** Settings, **Alt+L** Lock. (The **Rules** screen /
**Alt+R** is **parked**: its `RulesView` import, MENU entry and render are
commented out in `app.tsx` — uncomment all three to bring it back once rule
persistence lands; see *Current status*.)
Switching screens remounts the
view; each screen autofocuses its first control on mount (ImportView focuses
the Company picker) — replicate this for new screens.

## Import module — end-to-end flow

This is the core of the app. Two IPC commands drive it
(`commands/import.rs`); nothing is persisted until `confirm_import`.

### 1. Parse — `csv_import::parse(text) -> ParsedStatement`

Signal-based, no per-bank templates:

1. **Layout choice** (`mod.rs::choose_layout`): try delimiter detection and
   fixed-width detection; pick whichever yields more transaction-shaped rows
   (delimiter wins ties). Delimiters include multi-char (`~|~`, `|||`, `^|^`).
   Fixed-width uses a dash/equals **ruler row** to define columns (falling
   back to shared whitespace gaps), expands tabs to 8-col stops, and **folds
   wrapped narration** continuation lines into the row above.
2. **Transaction region** (`table.rs`): the table spans from the first to the
   last transaction-shaped row of the dominant width. **Multipage** statements
   (repeated page headers/column headers/rulers between pages, `**Continue**`
   markers, trailing summary) work because the in-between furniture is not
   transaction-shaped and is dropped by the body filter; `**Continue**`
   markers are blanked so they don't pollute narration.
3. **Entity** (`entity.rs`): account/card/folio number from the raw metadata
   lines above the table (handles masked + space-grouped numbers).
4. **Columns** (`columns.rs`): map date / particulars / debit+credit (or a
   single amount + a Cr/Dr indicator) / **reference** (cheque/UTR) / **running
   balance**, by header synonym then by data shape. A header naming both
   sides ("Debit /Credit") is treated as a Cr/Dr indicator, not an amount
   pair; blank-indicator meaning is inferred when only one side is ever spelled.
5. **Amounts** (`amount.rs`): `1,23,456.78`, `₹ 500`, `(500.00)`, `118 DR.`
   → signed integer paise. Positive = credit/deposit, negative = debit/withdrawal.
6. **Balances** (`balances.rs`): summary block (Opening/Closing/Debits/
   Credits/Dr count/Cr count), from a label-row + value-row pair (space- or
   delimiter-separated).

### 2. Preview — `import_statement(path, company, bank_ledger_guid)`

Builds an `ImportPreview` from the parse plus DB/Tally context (DB must be
unlocked):

- Looks up the selected ledger from the cache by **GUID**.
- **OD accounts**: if the ledger's group is overdraft/OCC (`is_od_group`),
  the parsed summary **opening balance is negated** (OD statements print it
  with the opposite sign) — with a warning in the preview.
- **Entity match** (`ingest::entity`): mask-aware — compares the longest
  common suffix of the digit-only forms (≥4 trailing digits = matched);
  status `matched | mismatch | unknown`. Mismatch is a prompt, not a block.
- **Idempotency** (`ingest::dedupe`): computes a `dedupe_key` per row and
  flags `duplicateOf` (overlaps an existing active entry in this account) and
  `withinFileDuplicate`. Duplicates default to **skip**.
- **Contra** (`ingest::contra`): a row whose narration mentions another of
  our **same-company** accounts — by its masked last-4 (a clean digit group) or
  its full account number (a digit run sharing a long suffix; `account_in_runs`
  distinguishes a real account number from a UTR ending in the same 4 digits) —
  is a contra candidate. The preview attaches a single `transfer:
  TransferCandidate` (kind, counterpart account, and the opposite-side
  `partner` as an `EntryRef` if already imported). On save it auto-merges or
  leaves a signature (see Confirm above); `suggest_contra_partner` re-detects
  at grid time.
- **Fund transfer** (`ingest::fund_transfer`): the cross-company sibling of
  contra — a row mentioning one of our accounts (same last-4-or-full-number
  signal) in a **different** company (e.g. Company A's bank → Company B's
  overdraft) gets a `transfer` candidate of kind `fundTransfer`. On save the
  two sides are cross-**linked** (both entries remain) rather than collapsed.
- **Balance check** (`ingest::balance`): see reconciliation rules below.
- `alreadyImported` is set on a file-hash match.

### 3. Confirm — `confirm_import(args: ConfirmImportArgs)`

The frontend sends per-row decisions (skip + comment + override flags). The
backend **re-verifies** (defense; doesn't trust the frontend):

- Re-runs the balance check (kept-rows-only) and rejects a **severe**
  mismatch unless `overrideBalance` + a comment is given.
- Requires a **comment** for every skipped row, duplicate-override row, and
  **running-balance-mismatch** kept row.
- `db::store::save_import` writes one `statements` row + one `ledger_entries`
  row per transaction.
- **Transfer auto-link at save** (narration-primary, signature-verified):
  - **1. Narration entity is primary.** If a kept row's narration named a
    counterpart **account**, the backend links it to the opposite entry **in that
    account** (`resolve_narration_opposite`): among the same-date/amount
    candidates there, one whose own waiting *signature* names **this** account is
    the **verified** match (so several look-alike transfers don't cross-link);
    else the preview-found partner or a lone candidate is used, and **several
    uncorroborated candidates ⇒ left `potential`** (no guess). With no opposite
    present yet it **leaves a signature** and is tagged `potential`.
  - **2. Signature lookup is the fallback** for a row that named nothing: a
    waiting signature (`transfer_signatures`) keyed by **this** account + date +
    amount + **inverted** direction lets the *silent* side find the partner an
    earlier (naming) import left; the detection is then written to
    `metadata.transferDetection`.
  - A match auto-**merges** a contra (collapses to one record, both ledgers
    locked) or auto-**links** a fund transfer (two cross-referenced entries,
    different companies), consuming the signature. Detection persists in
    `metadata.transferDetection` so it survives clearing the tag
    (`clear_transfer_tag`), which reverts to a normal transaction
    (unmerging/unlinking first) but keeps the record. Signature direction is the
    statement direction (`cr` deposit / `dr` withdrawal); a row's own signature
    is keyed by the *counterpart* account it names.

### Reconciliation rules (kept-rows-only)

Reconciliation is over the rows being **kept** (skipped rows excluded), and
it recomputes live in the UI as Skip is toggled (`ingest::balance::check`
mirrors this on the backend).

- **Opening** = declared summary opening, else derived from the first row
  (`running − amount`). For OD it's negated (see above).
- **Continuity opening** = the balance *just before the first kept row*:
  that row's running balance, else `statement opening + Σ(leading skipped
  amounts)`. This is compared against `expected_opening` (always enforced).
  `expected_opening` = `-tally_closing_balance + net_pending` — Tally stores
  a bank asset as a negative (debit) balance, so it's **negated** into the
  statement's sign convention; `net_pending` is the net of our active
  not-yet-pushed entries for the account. A **"↻ Re-evaluate from Tally"**
  affordance on the preview's balance band (`reevaluate_balance` command →
  `BalanceReeval`) re-fetches the account's balance from Tally and recomputes
  `expected_opening` in place (keeping the user's row decisions) — for when a
  historic entry was fixed in Tally and the mismatch is now stale.
- **Declared closing / totals / running chain** describe the statement as
  printed, so they are only enforced when **nothing is skipped**.
- **Severe** (needs override-with-comment) = opening-continuity mismatch, or
  (no skips) declared closing/totals mismatch.
- **Per-row running balance**: re-chained over kept rows (anchored on the
  previous *kept* row's running balance). A kept row whose running balance
  doesn't tally is highlighted (full row) and **requires its own comment** to
  import — it is stored as an overridden entry. This deliberately also flags
  the row right after a skipped run (accepted friction).

## Expense module — end-to-end flow

An expense report (from an expense-tracker app) carries the classification a
bank statement lacks — which **home account** paid, plus category, tags and a
free-text comment. Importing one matches its rows to already-imported
statement entries and enriches them. Two IPC commands drive it
(`commands/expense.rs`); only matched rows are persisted, and only as
enrichment of existing entries.

### 1. Preview — `import_expense_report(path, company, overrides?)`

- **Parse**: `csv_import::extract_table` isolates the table; `expense::columns`
  auto-maps the report's columns to targets (date/account/amount required;
  particulars/category/tags/comment optional; everything else → metadata). The
  mapping is returned for display and is **user-overridable** — re-call with
  `overrides.mapping` to remap.
- **Account binding**: every distinct home-account string is bound to a Tally
  ledger — `expense::suggest_ledger` auto-suggests by name/last-4 (flagged
  `auto`), and the user can rebind via `overrides.accountBindings`. The
  candidate ledgers are **bank/bank-OD plus add-on-card** groups (an add-on
  card is its own home account in a tracker but isn't a Bank group in Tally);
  this wider set is specific to the expense module — statement import is
  unaffected.
- **Match** (`expense::matching`): greedy, one-to-one against active statement
  `ledger_entries` whose locked bank side == the bound ledger, on
  **date + account + amount** (`amount.abs()`); particulars only break ties /
  are reported. A statement entry is claimed by at most one expense row. Row
  status: `matched | unmatched | unbound | invalid` (missing date/amount).
- **Classify hint**: for matched rows the category (then particulars/comment)
  is run through the rules engine to suggest a counterpart ledger. **(Inert
  while the rules engine is parked — the rules table is always empty, so no
  suggestion is produced; see *Current status*.)**

### 2. Confirm — `confirm_expense_import(args)`

`db::store::apply_expense_enrichment` enriches each matched entry: comment →
narration (when the user keeps it), chosen counterpart → the open side (via
`set_counterpart`, skipped if both sides are locked), and
category/tags/comment stored under `metadata.expense`. The file is recorded in
`expense_imports` (SHA-256, unique) as an idempotency guard. **Unmatched rows
are reported but never persisted** (e.g. cash expenses that never hit a bank
statement); nothing new is created.

## Trade module — end-to-end flow

A **separate, independent module** (reusing only the Tally utilities): import
broker contract notes and transaction reports for share trades of multiple
individuals (Tally companies) across multiple brokers (currently NJ, Zerodha,
Groww). Two screens — **Import Trades** (`TradeImportView`, Alt+T) and
**Review Trades** (`TradeReviewView`, Alt+W) — and six IPC commands
(`commands/trades.rs`). Nothing is persisted until `confirm_trade_import`.

The central concept is the **trade group**: trades whose charges are
aggregated and therefore cannot be stored apart; each group is one future
voucher (one set of charges per group). A contract note = one group (its
trades share the note's net charges); a report row carrying its own charge
columns = a group of one.

### 1. Preview — `import_trade_files(paths, brokers?)`

- Multi-file select (`pdf`/`xml`/`xlsx`/`xls`/`csv`) — **contract notes** (full
  trades + charges) **or corporate-action reports** (see below). Detection by
  shape: `.xml` must be a `<contract_note>` export; `.pdf` is converted to
  Markdown (see below) and parsed by `contract_md`; workbooks/CSVs carrying a
  "CONTRACT NOTE" banner parse as contract notes (`contract_sheet`), else as a
  tabular **report** (`report`). A report is accepted **only for corporate
  actions** — it omits the charge breakdown regular trades need, so a report
  carrying **any normal buy/sell rejects the whole file** (import the contract
  note for those). **Bonus** rows aggregate (one group per investor + scrip +
  date, quantities summed, zero cost) and **render**; **DE-MERGE** rows likewise
  aggregate per investor + scrip + date and **render** as the demerger cost-split
  voucher (parent stock item + cost % supplied on Review — see below); **SPLIT**
  rows render as a quantity reallocation (old : new ratio supplied on Review);
  **RIGHT ISSUE** rows render as an inventory receipt at a subscription rate +
  suspense ledger supplied on Review; **other corporate actions** (mergers / …)
  import as **blocked groups**
  (voucher review pending); **dividends** are skipped. A file that fails to
  parse (bad converter, wrong kind) doesn't fail the batch — it returns as a
  file with no groups and the error in its `warnings`.
- **PDF pipeline** (`trades::parse_pdf`, run before any DB lock): shell out to
  the user's configured converter (`trades.pdfConverterCommand` +
  `trades.pdfConverterArgs` settings — **command and arguments kept as
  separate fields**, not one string split on spaces, so a command path
  containing spaces works; args support `{input}`/optional `{output}`;
  docling or equivalent, run via `spawn_blocking` + `std::process::Command`,
  no shell) to get Markdown. The app always looks for the output at the input's
  own path with the extension changed to `.md`; `{output}` resolves to the
  input's **directory** (docling's `--output` flag takes a directory, not a
  file — a file-shaped substitution there makes docling create that path as a
  directory and write the real file inside it, doubling the path), so
  `docling {input}` with no `{output}` at all is normally enough. The
  converter's stdout is read as a fallback when no matching file appears. Output
  is decoded with `String::from_utf8_lossy` (real docling output has been seen
  carrying a stray non-UTF-8 byte). Then parse the Markdown. `contract_md` is
  broker/format-agnostic — it keys off two
  universal contract-note table archetypes (a **per-ISIN WAP summary** with a
  Buy region + Sell region, preferred; else **order-level** rows) and a
  charges/obligation table (values may carry `CR`/`DR` markers). An
  order-level *annexure* is ignored when a summary table exists (no doubling).
  docling sometimes **fuses the trades table and the charges table into one
  pipe block** (drops the blank line between them), so each block is first
  **split at the charges-section boundary** (`split_at_charges`: the first row
  whose first non-empty cell is the `Description` header / a `Settlement
  Number` row / a pay-in-out-obligation or net-amount label) — otherwise trade
  rows would be mis-read as charges and vice-versa. The **order-level parser
  reads by column *meaning*, not position** (`parse_order_table`): docling
  keeps every data row rectangular but occasionally drops a genuinely-blank
  cell, so a value lands ±1 column from its header word (and different
  documents drift differently). It locates the **gross-rate (Rs)** and
  **Net Total (Before Levies)** columns by their header text, reads each from
  the *nearest numeric cell* (drift-tolerant), and — since the header
  guarantees `Net Total = quantity × gross-rate` — **derives the quantity**
  (`net_total ÷ rate`, `derive_qty`) rather than trusting the quantity cell
  (the one docling mangles); a rate candidate that doesn't divide the total
  into whole units is rejected, which also disambiguates gross vs net/closing
  rate. Side is an explicit `B`/`S` marker (incl. a combined `B 330` / `S -50`
  cell, `cell_side`) else the sign of the net total (buy negative); the
  security name is the nearest description-like cell (`find_description`).
  **ISINs printed only on the per-security `Symbol :… ISIN :… Net` summary
  rows** (order rows omit them) are backfilled onto the preceding trades, and
  such summary/`Total` rows are never counted as their own trade.
- **Metadata resolution** (investor / demat / contract-no / trade-date): from
  Markdown *tables* first (docling keeps those intact — Groww prints client
  meta as tables), then loose Markdown text under **strict distance-1
  adjacency + a per-field shape check** (docling can reorder loose lines), and
  finally the **PDF text layer** (`pdf_text`, via `pdf-extract`) which keeps
  `Label : value` on one line — the two sources merge (`MdMeta::fill_from`) so
  either can cover the other's gaps. Anything still ambiguous (e.g. NJ's UCC,
  orphaned from its label in both sources) is left blank and **editable on the
  import preview**; investor (part of the identity key) must be non-blank to
  save. Never guessed.
- Per trade: symbol + ISIN, buy/sell/**corporateAction** (the printed kind —
  BONUS / DE-MERGE / SPLIT / RIGHT ISSUE / Off market … — kept in
  `corporate_action`), whole-unit qty, **rate** (usually the WAP) in **1e-4
  rupees** (4-dp precision; the one deliberate exception to paise), amount in
  paise. Charges normalized to kinds (brokerage / stt / stampDuty / gst* /
  exchangeTxn / sebi / clearing / demat / other) with the printed label kept;
  zero-value charges and total lines are dropped; the printed net
  receivable/(payable) is kept as `net_obligation`. **A charge is not always a
  debit**: `TradeCharge.amount` is signed (positive = cost, negative = a
  credit — e.g. a rounding/rebate line a broker prints as "CR" rather than
  "DR"), and every parser converts *its own* source convention into that one
  internal sign (NJ/Groww's markdown `DR`/`CR` suffix is inverted; the
  Zerodha-workbook layout prints a cost as *negative* so is also inverted;
  Zerodha's XML/report layouts print a cost as plain positive so pass through
  unchanged) — never `.abs()`, which would silently turn a credit into a cost.
  The voucher renderer's `-c.amount` per charge line then does the right thing
  either way (Tally: negative = debit, positive = credit) with no special
  casing. `trade_charges.amount` has no non-negative `CHECK` (migration
  `0013` dropped the one migration `0010` shipped with, which had assumed the
  same wrong always-positive convention). **Two independent reconciliation
  checks** run per `contract_md` group (each just a warning, never a hard
  error): trades (Σsells − Σbuys) against the printed pay-in/pay-out
  obligation (±₹1, since that compares two independently-rounded figures);
  and — the one that actually catches a mis-parsed charge — obligation minus
  every charge against the printed net receivable/(payable) (±5 paise, tight,
  since all three figures come from the same table's own arithmetic). The
  second check is what would have caught (and, once added, immediately did
  catch on a real sample) both a charge parsed with the wrong sign and a
  scrambled "Settlement Number" row being misread as a bogus charge (its
  label-only detection now scans the whole row, not just the first cell, for
  documents where docling reorders that row's cells). **Dividend records are
  never imported** (counted as `skipped_dividends`).
- **Broker** is normalized to a slug (`broker_slug`). A note that doesn't
  name its broker gets an editable broker field in the UI; committing it
  re-runs the preview with the `brokers` override — the broker is part of
  every trade's identity key. Investor/demat are likewise editable inline on
  the preview (identity fields; re-verified server-side at save).
- **Idempotency / conflicts**: per-trade `dedupe_key` =
  `broker|demat|share(ISIN, else symbol)|date|investor` (normalized). A key
  may legitimately repeat *within* one file (partial lots of a corporate
  action, several same-day orders), so a clash only conflicts against groups
  from **other** imports. A conflicted group carries a `TradeConflict`
  (common keys + the existing groups with all their trades); whole files
  dedupe on SHA-256 (`already_imported`). Overlaps between two files in the
  same selection are surfaced as a warning (import them in separate runs).
- **Basic matching** (suggestions, all editable on review): investor →
  company (alphanumeric name match; a financial-year suffix in the company
  name — e.g. "… 2425" — disambiguates when several years match, and when
  several *entities* share the FY — "… Desai 2425" vs "… Desai - HUF 2425" —
  the company whose name minus the FY suffix equals the investor exactly
  wins), broker → party ledger (word match on the slug, prefers
  broker/margin/demat names), the inventory ledgers ("Shares" for equity +
  "ETF" for mutual-fund units, routed per trade by ISIN via `is_etf`), charge
  kind → expense ledger (keyword scored, prefers Exps/(Trading) names), broker → **godown**
  (godowns represent the broker/demat holdings sit in). Stock item defaults
  to the symbol, snapped to Tally's canonical stock-item name when one
  matches (case/spacing-insensitive).
- The import grid lists every trade (investor · date · stock ·
  buy/sell/CA · qty · amount · charges · status) under a per-group header row
  carrying the **editable investor + demat**; conflicted groups show a
  **Conflict** pill. The PDF converter command is configured in **Settings →
  Trade import — PDF converter** (`trades::convert::CONVERTER_COMMAND_KEY` /
  `CONVERTER_ARGS_KEY`). It **defaults to docling out of the box**
  (`DEFAULT_CONVERTER_COMMAND`/`_ARGS` = `docling` + `{input} --output
  {output}`, mirrored by the Settings UI prefill) when the setting was never
  written; an explicit empty command (the user clearing it) still disables PDF
  import — xml/xlsx notes always work.

### 2. Conflict resolution (modal)

The `ConflictModal` shows the **common trades**, the **other trades in the
earlier group(s)**, and the **other trades in the current group**, and the
user keeps one side whole: **keepNew** soft-deletes the earlier group(s)
("Superseded by re-import …"), **keepOld** skips the incoming group. Charges
are aggregated per group, so groups are never split. One decision covers
every incoming group hitting the same set of earlier groups (a 14-lot
corporate action needs one answer). Saving requires every conflict resolved;
the backend re-detects and re-verifies (`db::trades::save_file`, one
transaction per file).

### 3. Review — `list_trade_groups` / `save_trade_review`

The Review Trades screen lists stored groups under a **Day Book-style query
bar** (`TradeQueryBar` + `tradeFilter.ts` + `tradeSavedQueries.ts` — a
trade-group parallel of the Day Book's `QueryBar`/`filterQuery`/`savedQueries`,
reusing the Day Book's generic clause type and pure date/period helpers): typed
chips over the loaded groups, applied **client-side** by `applyTradeFilter`.
Fields — `company` / `investor` / `broker` (substring, with autocomplete from
the loaded groups), `status` (ready / needsLedgers / pending / pushed /
deleted, via the shared `tradeStatus` helper that also drives the status pill),
`kind` (buy / sell / bonus / demerger / split / rightIssue / corporateAction,
matched if any line is that kind), `source` (contractNote / report), and
`date` / `period` (trade date; `on …` / `between …` via the reused
`DateFilterPanel`, plus thisFY / prevFY / thisMonth / lastMonth / today).
Bare-word smart terms resolve to clauses (`ready`, `sell`, `bonus`, `pushed`, a
company name, `this financial year`, …); `-field:value` negates. Soft-deleted
groups are hidden unless a `status:deleted` chip asks for them (all groups are
loaded, `listTradeGroups(true)`, and filtered in memory — there is **no**
show-deleted toggle). ⭐ starred + 🕘 recent queries persist in the `settings`
table (keys `trades.starredQueries` / `trades.recentQueries`), same as the Day
Book. Clicking a row expands an inline editor for **company**, **broker
(pay-in/pay-out obligation) ledger** (hidden for a **bonus** group — it has no
broker side, and for a **demerger**), **Shares ledger** + **ETF ledger** (each
flagged "required" only when the group has that kind of trade), a **capital
ledger** (bonus — its balancing entry; **or a sell group** — the capital-gains
adjustment), **short-/long-term capital-gains ledgers** (sell groups only),
a **parent stock item** + **cost %
to the demerged company** (demerger only), a **split ratio** (old : new,
split only), a **subscription rate** + **suspense ledger** (rights issue only —
the report prints the market rate, not the price paid), **godown**,
**narration**, per-trade **stock items**, and per-charge
**expense ledgers** with a **deductible-from-capital-gains toggle** and a
**split-across-scrips method** (evenly / by value / custom per-scrip amounts) —
saved atomically via
`save_trade_review` (rejected once pushed to Tally or while deleted).
Required-but-empty slots are red-highlighted (`isReady`/the `pending` helper
mirror the backend block reasons). Stock items and godowns are **name-keyed
dropdowns** fed from Tally (`fetch_stock_items` / `fetch_godowns`, cached per
company like ledgers — migration `0011`; requests in
`tally/xml.rs::masters_request`, **not yet verified against a live Tally**); a
value Tally doesn't know is kept selectable with a "not in Tally" hint. **Every
Tally-fed picker carries a visible ↻ refresh button** (a shared
`RefreshableCombobox` wrapper mirroring the bank Import screen; ↻ / Ctrl+R both
force a live re-fetch, bypassing the 24h cache) — the company picker refreshes
the company list, every other picker (ledgers, stock items, godowns, per-line
stock items, per-charge ledgers) re-fetches ledgers, stock items and godowns
together for the group's company.
`delete_trade_group` (comment required) / `restore_trade_group` follow the
app-wide soft-delete rule. Status pill: ready (all ledgers assigned) · needs
ledgers · CA — pending (a corporate action the renderer can't yet handle — not
bonus, not demerger, not split, not rights issue) · Voucher #… · deleted. **No batch allocation is
done here**; bonus, demerger, split and rights issue render, other corporate actions are
pending by design.

### Push Trades to Tally (screen **Alt+U**, `TradeVouchersView`)

A dedicated push screen for the trade module (separate from the bank
**Push to Tally**), driven by two commands (`commands/trade_vouchers.rs`).
Grouped **by company**, with **two tabs** and a **per-company confirm**:

- **Stock Summary** tab: per (stock item, godown) the projected holding —
  Tally's closing qty **+ pending net buys − net sells** (`trades::holdings::
  project_holdings`) — for the user to eyeball against the broker's holding
  report before confirming. **All corporate actions are folded in** the same way
  the push does: bonus/rights-issue receipts add quantity, a demerger creates
  the demerged company's shares (apportioned across the parent's godowns, parent
  unchanged), and a split re-scales the quantity by its ratio.
- **Voucher Preview** tab: each pending group rendered to a structured
  `TradeVoucherPreview` (party/shares/charge lines + batch allocations);
  blocked groups show their reason.

`vouchers/trade.rs::render_trade_message(group, fifo)` builds one **Journal
voucher** (matches the verified template) from a single intermediate that also
produces the preview (`trade::preview`), so XML and UI never diverge: the
broker ledger is the party side (buys + charges − sells), inventory books
under an **inventory ledger** (buys Dr / sells Cr, one `INVENTORYALLOCATIONS.LIST`
per line), and every inventory line carries a `BATCHALLOCATIONS.LIST`. A stable
`REMOTEID = TALLYBRIDGE-TRADE-{groupId}` makes a re-push ALTER, not duplicate.

**Charges: deductibility + cost-of-acquisition.** A charge can be
**deductible** from capital gains (all but STT, by default) — toggled per charge
on Review — and each is split across the group's scrips by a per-charge method
(`trades::charge_split`: brokerage **evenly**, everything else **proportional**
by trade value, or **custom** per-scrip amounts). On a **buy**, a scrip's
deductible charges fold into its **cost of acquisition** (`ADDLAMOUNT` on the
inventory line + one `ADDITIONALDETAILS.LIST` per charge in the batch), raising
the Shares/ETF debit; on a **sell** they stay expensed (and reduce the gain in
the CG voucher below). **Non-deductible** charges (STT) always book to their own
expense ledger as today. The party math is unchanged — every charge is still
owed to the broker, deductible ones just move into stock cost rather than an
expense line. A same-day-buy-fed sell's cost basis includes the buy's folded
charges (`holdings` seeds the FIFO lot value with them).

**Capital-gains voucher (sell groups).** A plain sell books a **second Journal
voucher** (`render_cg_message`, `REMOTEID …-CG`, no party ledger) alongside its
trade voucher. Per consumed FIFO batch: gain = sale value − the batch's stored
cost (`BatchDraw.cost`) − the deductible sale charges (apportioned by qty),
classified **LTCG** (held > 365 days) or **STCG** from the batch's acquisition
date (the `YYYYMMDD` prefix of the batch name, else its `MFDON`) vs the trade
date. The Shares/ETF ledger is **debited** for the gain-over-cost, the
investor's **capital ledger credited** for the deductible charges, and the
**STCG/LTCG income ledgers credited** for the gains — balancing by construction.
`render_messages` returns both envelopes (trade + CG) and `previews` shows the CG
as its own card; if the CG can't render (missing STCG/LTCG/capital ledger) the
whole group blocks so a sell voucher never pushes without its CG voucher. Both
are pushed together, the group marked pushed only once both land (durable,
idempotent re-push via the stable REMOTEIDs).

**Bonus** groups (every line a bonus receipt, `is_bonus_group`) render via a
dedicated path (`render_bonus_message`, same intermediate → preview parity):
one **zero-cost** inventory receipt of the summed quantity into a
`"{YYYYMMDD} Bonus"` batch (no ledger AMOUNT, no inventory RATE/AMOUNT — the
receipt has no value), **no party ledger**, balanced by a self-cancelling
**±1-paise pair on the investor's capital ledger** (`capital_ledger`, Dr 0.01 /
Cr 0.01) so Tally persists the otherwise-zero voucher. The voucher/batch use the
report's **corporate-action trade date**. `build_bonus` blocks the group (with a
reason) until its stock item, inventory ledger, godown and capital ledger are
assigned.

**Demerger** groups (every line a DE-MERGE, `is_demerger_group`) render via
`render_demerger_message`/`build_demerger(group, tally)` — the one renderer that
needs the **live Tally holdings** (the parent's lots), so `render_trade_message`
and `preview` take a `&[StockBatchBalance]`. The user supplies, on Review, the
**parent stock item** (whose lots are split) and the **cost %** moving to the
demerged company (stored as `demerger_cost_bps`); the demerged company + total
quantity come from the report line. Like every group, a demerger/split carries a
**godown (demat)** and acts **only on that godown's lots** — a corporate action
reported for one demat never touches another's holding of the same stock. For
**each** of the parent's current Tally
batch lots (cost = the batch's `OPENINGVALUE`): the whole lot is **consumed** at
full cost (Cr), the **retained** parent portion (same qty, `cost − demerged`) is
re-received (Dr), and the **demerged** company portion (qty = the report total
split across lots by `largest_remainder`, cost = `cost × bps`) is received (Dr).
Both new receipts go into a `"{original batch} Demerged {parent} {YYYYMMDD}"`
batch with **mfdon = the demerge date** (so the original-date prefix keeps FIFO
order — see *Batches*). Zero-cost (bonus/gift) lots split to zero-cost lots (no
RATE/AMOUNT). Both stocks book under the group's **Shares/ETF** ledger (routed by
ISIN), so a single-Shares book collapses to one Shares-Dr / one Shares-Cr line
that nets to zero; the voucher balances by construction. When the **whole**
holding is zero-cost (every parent lot a bonus lot), the reallocation carries no
monetary amount anywhere, so `render_reallocation` appends a **self-cancelling
±1-paise pair** on the inventory ledger (Dr 0.01 / Cr 0.01) — otherwise Tally
discards the valueless voucher — with zero net ledger effect (the same trick as
the bonus voucher, and shared by split). Blocked until the parent
stock item, cost %, inventory ledger and matching Tally lots are all present.

**Split** groups (every line a SPLIT / consolidation, `is_split_group`) render
via `build_split(group, tally)` reusing the demerger's `render_reallocation`
serializer. A split scales quantity by an **old : new ratio** (`split_ratio_from`
/ `split_ratio_to`, given on Review) while keeping each lot's **value unchanged**
(per-unit rate scales by the inverse). The **new total is `round(total × to /
from)` over the whole godown holding**, then distributed across the lots
(largest-remainder) — **never rounded per lot**, so 50 shares at 10 : 1 give 5,
not 4. Each lot is **consumed** at full cost (Cr) and **re-received** with its
distributed quantity (Dr) into a `"{original batch} Split {YYYYMMDD}"` batch
(mfdon = the split date); a lot whose share rounds to zero is **absorbed into the
largest lot** (its value carried, so the voucher still balances). It runs on the
**group line's own stock item** (no parent), books under the group's Shares/ETF
ledger, and nets to zero. Zero-cost lots stay zero-cost; a wholly zero-value
holding blocks the group. The demerger's **demerged** stock item
and the split's stock item are both the report line's own, editable on Review via
the per-line stock-item dropdown (the report name often differs from Tally's).

**Rights issue** groups (every line a RIGHT ISSUE, `is_right_issue_group`) render
via `render_right_issue_message`/`build_right_issue(group)` as a plain inventory
receipt (no Tally lots needed): the group's summed quantity is received into a
`"{YYYYMMDD} Right Issue"` batch (mfdon = the corporate-action date) under the
group's **Shares/ETF** ledger (Dr, `qty × rate`), balanced by the **suspense
ledger** (Cr). The **subscription rate** (`right_issue_rate`, 1e-4 rupees) and
**suspense ledger** (`suspense_ledger_*`) are review inputs — the report prints
the *market* rate, not the price paid, so the rate is never taken from the
report. Reuses the standard `Entry`/`write_entry`/batch machinery (unlike bonus,
a rights issue carries a real RATE/AMOUNT). Blocked until the rate, suspense
ledger, stock item, inventory ledger and godown are all present. **Other
corporate-action groups (mergers / …) still refuse to render** (pending review).

**Shares vs ETF inventory ledger**: a group carries **two** inventory ledgers —
`shares_ledger` (equity) and `etf_ledger` (mutual-fund units) — and each trade
**line** is routed to one of them by `trades::matching::is_etf`, whose signal
is the ISIN's 3rd char (`INE…` = equity → Shares, `INF…` = mutual-fund unit →
ETF), falling back to the security name containing "etf"/"bees" when no ISIN.
So one note that mixes shares and ETFs books each under its own ledger in the
**same** voucher (the renderer buckets inventory by `(ledger, side)`); the
broker/balance math is ledger-agnostic so it still nets to zero. Each ledger is
required only when the note actually has that kind of trade (build_entries
blocks a group missing the `Shares`/`ETF` ledger it needs — surfaced as the
group's blocked reason). Both are auto-suggested at import
(`suggest_shares_ledger` = a "Shares" ledger, `suggest_etf_ledger` = an "ETF"
ledger) and editable per group on the Review Trades screen; migration `0014`
added `trade_groups.etf_ledger_guid/name`.

**Batches** (`trades::holdings`): a **buy** creates a new batch
`"{YYYYMMDD} Pur"`, a **bonus** receipt a `"{YYYYMMDD} Bonus"` batch, and a
**rights issue** a `"{YYYYMMDD} Right Issue"` batch at the subscription rate — so
shares acquired via a corporate action in the same push can be **sold** in that
push (trade date, `MFDON` = trade date); a **sell** depletes batches **FIFO** by acquisition
date **then batch name** (undated lots last), drawing from Tally's opening lots
**and** the batches this push's own earlier buys/bonuses create (same-day buy
feeds same-day sell; `project_holdings` folds in every corporate action —
bonus/rights receipts add quantity, a demerger adds the demerged company's
shares, a split re-scales — so the Stock Summary matches this projection). **A
pending demerger/split in the same push
transforms the pool** (`fifo_allocate` processes units by date, then phase
receipt→corporate-action→sell): a demerger **consumes the parent's opening
(Tally) lots and re-creates** the retained parent lot (full qty, reduced cost)
plus the demerged-company lot (apportioned qty/cost) in a `"{orig} Demerged
{parent} {YYYYMMDD}"` batch; a split rescales into `"{orig} Split {YYYYMMDD}"` —
`demerge_lots`/`split_lots` mirror the renderer's math (batch names must stay in
lockstep). So a sell **after** a same-push corporate action draws from the **new**
batches Tally will have, not the now-consumed old ones. Only **opening** lots are
consumed (a `Lot.from_tally` flag) — a buy this push makes before the demerger
survives it, matching the renderer, which builds each corporate action from the
raw Tally snapshot. The **batch-name tiebreak** matters after a
**demerger** or **split**: their new batches all carry the corporate-action date
as `MFDON`, so `acquired` no longer orders them, but their names keep the
original acquisition-date prefix — so sorting by name restores
original-procurement FIFO order. A sell that outruns known stock **blocks that group**
(never emits a wrong allocation). The batch-wise holdings are **fetched live
from Tally on every load and never persisted** (`fetch_stock_holdings` →
`tally/xml.rs::stock_holdings_request` / `parse_stock_holdings`, **verified
against a live Tally**: a company-wide `StockItem` collection fetching `Name`
and the wildcarded `BatchAllocations.*`, with `SVFROMDATE`/`SVTODATE` both set
to today for a point-in-time snapshot — this carries `GODOWNNAME` per batch,
unlike the per-item `Batches`/`CHILDOF` shape tried first, which turned out to
echo back the stock item as `PARENT` and never named a godown at all; each batch
also carries `OPENINGVALUE`, kept as `StockBatchBalance.value` — the acquisition
cost the demerger apportions, ignored by every other renderer) — the FIFO plan
is recomputed on every load, since adding a missing earlier trade re-orders the
allocation.

`push_trade_vouchers(company)` re-fetches holdings, re-renders, and posts **one
voucher per envelope** in date order, stamping `trade_groups.tally_voucher_id`
+ a `trade_voucher_log` row (migration `0012`) immediately after each success
(durable, resumable) — the pattern of `commands/vouchers.rs`. Corporate-action
trade vouchers still await their format review.

## Domain conventions

- **Money is integer paise** (`i64`), never floats. Parsed amount: positive =
  credit (deposit), negative = debit (withdrawal). Convert to decimal strings
  only at the Tally XML boundary.
- **Ledgers are referenced by Tally GUID everywhere.** Name/parent/balances
  are cached (`tally_ledgers`) with a TTL (`db::cache::DEFAULT_TTL_SECS`,
  24h), refreshed on demand, and served stale (with a warning) when Tally is
  unreachable. Every ledger dropdown has a refresh affordance (Ctrl+R / ↻).
- **Double entry in `ledger_entries`** (by GUID): a statement Cr (deposit)
  puts the bank ledger on the **debit** side; a Dr (withdrawal) on the
  **credit** side. `amount` is always positive (direction carried by which
  side holds the bank ledger). The open (counterpart) side stays NULL until
  the user classifies it in the Day Book (auto-apply rules *would* fill it at
  import, but the rules engine is currently parked — see *Current status*).
  `status` is `incomplete`
  until both sides set, then `valid`. The open side can also be **cleared back
  to NULL** (`clear_counterpart` / `clearEntryCounterpart`), not only re-edited.
- **Narration defaults to blank; the original is preserved.** At import the
  editable `narration` is stored as `""`; the parser's particulars are kept
  read-only in `metadata.statementNarration` (and the full row in
  `metadata.raw` against `statements.raw_headers`). The Day Book shows the
  original as ghost text / on expand, and free-text search matches **both**
  narration and the preserved original. Contra/transfer re-detection also falls
  back to the preserved original.
- **Bank side is locked** (`debit_locked`/`credit_locked`) — the side
  representing the imported account can't be edited. A merged contra locks
  **both** sides (narration stays editable).
- **Idempotency** (`dedupe_key`): usable transaction reference if present,
  else `{bank_guid}|H|{date}|{whitespace-stripped lowercase particulars}|
  {amount}|{occurrence_index}`. **Whitespace-insensitive** so wrapped/spacing
  differences across exports still dedupe. A partial unique index
  (`idx_entries_dedupe_active`, `WHERE deleted=0`) enforces "one active copy
  per identity per account"; soft-deleted rows are exempt.
- **Soft deletes only, comment required.** Skipping a duplicate records a
  soft-deleted entry with an **auto-generated** comment ("Duplicate of …")
  that is read-only and links to the original; manual skips/overrides need a
  user comment. `deleted=1` + `deleted_comment`; overrides set `overridden=1`
  + `override_comment`.
- **Four transaction kinds** (`LedgerEntryRow.entryType`, derived in
  `effective_entry_type`, priority crossPosting → contra → fundTransfer →
  normal). **External ledgers** (the only valid counterpart for a *normal*
  entry) = all ledgers − (bank/bank-OD ∪ Cash-in-Hand ∪ Family Loans ∪ Add-on
  Cards), i.e. `!isBank && !isCash && linkGroup === null`:
  - *normal* — narration + one external ledger on the open side.
  - *contra* (same-company account-to-account) — narration only; both bank
    sides lock via a merge. A **cash contra** is the special case where the
    counterpart is a **Cash-in-Hand** ledger (a bank↔cash withdrawal/deposit):
    there is no opposite statement to merge, so it is detected at import from
    narration keywords (ATM/WD/WDL/NWD/withdrawal/deposit/cash — `ingest::cash`)
    against the company's cash ledger and tagged `contra_status=potential` (a
    *potential contra*). A **"Confirm cash"** button in the Day Book counterpart
    column (`confirm_cash_contra`) shifts it to `contra_status=cash` (a confirmed
    cash contra). Unlike a bank↔bank contra the **cash side never locks** — it is
    an ordinary inline dropdown of the company's Cash-in-Hand ledgers, **auto-
    filled** when there is exactly one and left **blank/incomplete** when there
    are several. An *undetected* cash transaction can be converted manually
    (Convert-to-Contra modal → "Cash" → `convert_to_cash_contra`), which skips
    the potential stage and goes straight to `cash`. "Convert to regular"
    (`clear_transfer_tag`) clears the cash side back to a normal incomplete entry.
  - *fund transfer* (intercompany account-to-account) — narration + the
    opposite other-company entry + a **linked Family-Loan/Add-on pair** (an
    `intercompany_links` row); each side's open ledger = its half of the pair.
  - *cross-posting* (booked under another company) — narration + a linked pair
    + an **external head in the cross-posted company**; the second entry is an
    **auto-created mirror** (`is_mirror=1`, `mirror_source_id`) hung off a
    synthetic per-company statement (`file_hash '__generated__:{company}'`).
  Conversions live in `store.rs` (`convert_to_contra/_transfer/_cross_posting`,
  `clear_transfer_tag` = "convert to regular"); the required opposite is chosen
  from `transfer_candidates` (same date + |amount| + opposite direction; contra
  ⇒ same company, transfer ⇒ different). For transfer **and** cross-posting the
  two entries are cross-referenced, **share one narration** (`set_narration`
  propagates), and **changing the linked pair on one updates the other**
  (`set_transfer_pair`).
- **Contra**: `contra_status` is `none | potential | merged | superseded`;
  `contra_partner_id` links the counterpart. Merging two entries (one per
  account) makes one carry both real ledgers (both locked) and supersedes the
  other (soft-deleted, pointing at the survivor); unmerge reverses it. A **cash
  contra** is `contra_status='cash'` with `contra_partner_id` NULL — the bank
  side is locked but the **cash side stays unlocked** (an editable Cash-ledger
  dropdown, no statement of its own); reverting it just clears the cash side
  rather than reviving a partner.
- **Fund transfer** (cross-company contra): `fund_transfer_status` is
  `none | potential | linked`; `fund_transfer_partner_id` is the 2-way
  cross-reference. The two entries **always remain** (different companies'
  books) — link/unlink are the fund-transfer equivalents of merge/unmerge.
- **Cross-posting**: `cross_post_status` is `none | posted`;
  `cross_post_partner_id` is the 2-way cross-reference between the paying entry
  and its generated mirror (migration `0008`). Converting to regular drops the
  mirror and reopens the source.
- **Potential transfers are disabled**: an entry with `contra_status` /
  `fund_transfer_status` = `potential` rejects open-side classification
  (`set_counterpart` guard) until its opposite is linked or it is converted to
  a normal transaction — surfaced in the Day Book classifier as a dedicated
  "link opposite / convert to regular" panel.
- **Transaction references are intrinsic, not statement-relative.** Anything
  that points at another transaction (contra/fund-transfer partner, a
  duplicate's original, the drawer) is shown as an `EntryRef` — account +
  masked tail + amount + direction + date (`components/TxnRef.tsx`,
  `store::entry_ref`). The DB id is carried only for navigation; the
  statement→transaction link is purely for backtracking.
- **Cross-company mirrors**: schema only (`is_mirror`, `mirror_source_id`) —
  no logic/UI yet.
- **Suggestions always require user review.** The single exception: rules the
  user explicitly marked `auto_apply`. Rule evaluation is ordered, first match
  wins. **(All of this is currently parked/inert — see *Current status*;
  classification is manual in the Day Book until the rules engine is finished.)**
- Statement imports dedupe whole files on SHA-256 (`statements.file_hash`).
- Every Tally push is logged in `voucher_log` (request + response XML).

## Data schema

Forward-only migrations in `db/sql/` (applied by `db/migrations.rs`; never
edit a shipped file — append a new one). Current shape comes from
`0004_tally_core.sql` (it rebuilt the draft tables) plus `0001`'s
`rules` / `classification_history` / `settings`, `0005`'s intercompany
links, `0006`'s `expense_imports`, `0007`'s `transfer_signatures` (+
`fund_transfer_*` columns), `0008`'s `cross_post_*` columns, `0009`'s
`statements.raw_headers` (preserved statement column headers), `0010`'s
trade-import tables, `0011`'s stock-item/godown caches +
`trade_groups.godown`, `0012`'s `trade_voucher_log` (trade-voucher push
audit), `0013`'s `trade_charges.amount` sign fix (dropped the non-negative
`CHECK` so a charge can be a credit), `0014`'s `trade_groups.etf_ledger_*`
(the ETF inventory ledger alongside `shares_ledger_*`), `0015`'s
`trade_groups.capital_ledger_*` (the investor's capital ledger that carries a
bonus voucher's balancing 1-paise entry), `0016`'s
`trade_groups.parent_stock_item` + `demerger_cost_bps` (the demerger's parent
stock and cost-split ratio), `0017`'s `trade_groups.split_ratio_from` +
`split_ratio_to` (a split's old : new quantity ratio), `0018`'s
`trade_groups.right_issue_rate` + `suspense_ledger_*` (a rights issue's
subscription rate and the suspense ledger it credits), and `0019`'s
`trade_charges.deductible`/`split_method`/`split_custom` (capital-gains
deductibility + how a charge splits across scrips) plus
`trade_groups.stcg_ledger_*`/`ltcg_ledger_*` (the short-/long-term
capital-gains income ledgers a sell group's CG voucher credits).

- **`tally_companies`** `(name PK, guid, fetched_at)` — cached company list.
- **`tally_ledgers`** `(guid PK, company, name, parent, is_bank,
  bank_account_no, opening_balance, closing_balance, fetched_at)`,
  `UNIQUE(company,name)` — cached ledgers. `is_bank` = in a Bank/Bank-OD
  group; `bank_account_no` from `<BANKDETAILS>` (may be masked); balances in
  paise (Tally's sign — negative = debit/asset).
- **`tally_stock_items`** / **`tally_godowns`** `(company, name PK(company,
  name), guid, fetched_at)` — name-keyed master caches for the trade module's
  stock-item/godown pickers (voucher XML references both by **name**; the
  GUID is cache metadata only). Migration `0011`.
- **`statements`** `(id PK, file_name, file_hash UNIQUE, company,
  bank_ledger_guid, entity, entity_verified, imported_at, from_date,
  to_date, opening_balance, closing_balance, total_debits, total_credits,
  debit_count, credit_count, overridden, override_comment, raw_headers)` — one
  per import. `raw_headers` (migration `0009`) is the JSON array of parsed
  column headers, zipped with each entry's `metadata.raw` for the expanded row
  and @mention fields.
- **`ledger_entries`** `(id PK, statement_id→statements, entry_date,
  debit_ledger_guid, credit_ledger_guid, debit_ledger_name,
  credit_ledger_name, debit_locked, credit_locked, amount≥0, narration,
  running_balance, status, txn_ref, occurrence_index, dedupe_key, deleted,
  deleted_comment, deleted_at, overridden, override_comment, contra_status,
  contra_partner_id→ledger_entries, fund_transfer_status,
  fund_transfer_partner_id→ledger_entries,
  cross_post_status, cross_post_partner_id→ledger_entries, is_mirror,
  mirror_source_id→ledger_entries, tally_voucher_id, metadata JSON,
  created_at)` (`cross_post_*` from migration `0008`; a generated mirror is
  `is_mirror=1` + `mirror_source_id`/`cross_post_partner_id`, dedupe_key
  `XPOST|{sourceId}`, hung off a synthetic `'__generated__:{company}'`
  statement). Indexes on statement, status, contra_status, cross_post_status,
  dedupe_key, and the partial-unique `idx_entries_dedupe_active`. `metadata` JSON holds `{ raw:
  [...], statementNarration (preserved original; `narration` itself defaults
  blank), suggested: [{ledger, ledgerGuid, source, ruleId}], reference,
  transferDetection: {kind, counterpartGuid, counterpartLedger,
  counterpartCompany, clearedByUser} }`, plus `expense: {category, tags,
  comment, source, fileHash, fileName, columns:[{key,value}…] (full original
  expense row)}` once an expense report enriches the entry. The expanded-row
  detail is fetched on demand via `entry_detail` (raw columns kept off the grid
  payload).
- **`transfer_signatures`** `(id PK, entry_id→ledger_entries, company,
  own_guid, counterpart_guid, counterpart_company, entry_date, amount,
  direction, kind, created_at)` — a potential contra/fund transfer whose
  opposite side is not yet imported leaves one here; a later import matches it
  by `(counterpart_guid = own account, entry_date, amount, inverted
  direction)`. Removed on match/merge/link/clear/delete (migration `0007`).
- **`expense_imports`** `(id PK, file_name, file_hash UNIQUE, company,
  imported_at, matched_count)` — audit/idempotency guard for applied expense
  reports (migration `0006`). The enrichment itself lives on the affected
  `ledger_entries`; unmatched expense rows are not persisted.
- **`trade_imports`** `(id PK, file_name, file_hash UNIQUE, broker,
  imported_at, group_count)` — one per imported contract-note/report file
  (whole-file idempotency; migration `0010`).
- **`trade_groups`** `(id PK, import_id→trade_imports, broker, investor,
  demat, trade_date, contract_no, source_kind, company, broker_ledger_guid,
  broker_ledger_name, shares_ledger_guid, shares_ledger_name, etf_ledger_guid,
  etf_ledger_name, capital_ledger_guid, capital_ledger_name, parent_stock_item,
  demerger_cost_bps, split_ratio_from, split_ratio_to, right_issue_rate,
  suspense_ledger_guid, suspense_ledger_name, stcg_ledger_guid, stcg_ledger_name,
  ltcg_ledger_guid, ltcg_ledger_name, godown, net_obligation,
  narration, tally_voucher_id, deleted, deleted_comment, created_at)` — one
  voucher-to-be per group; the two
  inventory ledgers (`shares_*` equity, `etf_*` mutual-fund units, migration
  `0014`) are chosen per trade line by ISIN, `capital_*` (migration `0015`) is
  the investor's capital ledger that carries a bonus voucher's balancing 1-paise
  entry, and `parent_stock_item` + `demerger_cost_bps` (migration `0016`) are the
  demerger's review inputs (the parent stock whose lots are split, and the cost %
  in basis points moving to the demerged company), `split_ratio_from/to`
  (migration `0017`) are a split's old : new quantity ratio, and
  `right_issue_rate` (1e-4 rupees) + `suspense_ledger_*` (migration `0018`) are a
  rights issue's subscription rate and the suspense ledger it credits, and
  `stcg_ledger_*`/`ltcg_ledger_*` (migration `0019`) are the short-/long-term
  capital-gains income ledgers a sell group's separate CG voucher credits.
  Soft-deleted when
  superseded by a conflicting re-import or deleted on review (comment required).
- **`trade_lines`** `(id PK, group_id→trade_groups, isin, symbol,
  security_name, action, corporate_action, quantity≥0, rate, amount≥0,
  exchange, order_no, trade_ref, stock_item, dedupe_key)` — `rate` is 1e-4
  rupees (4-dp WAP); `dedupe_key` = broker|demat|share|date|investor is the
  trade-level idempotency identity (indexed, deliberately not unique — lots
  repeat within a file).
- **`trade_charges`** `(id PK, group_id→trade_groups, kind, name, amount,
  ledger_guid, ledger_name, deductible, split_method, split_custom)` — one row
  per levy, each booked to its own expense ledger. `amount` is signed (positive
  = cost, negative = a credit, e.g. a rounding reversal) — migration `0013`
  dropped the original non-negative `CHECK`. `deductible` (1/0, default STT-off)
  marks a charge deductible from capital gains; `split_method`
  (`evenly`/`proportional`/`custom`, brokerage defaults to `evenly` else
  `proportional`) + `split_custom` (JSON `{lineId: paise}`) say how the charge
  is attributed across the group's scrips (migration `0019`).
- **`voucher_log`** `(id PK, entry_id→ledger_entries, request_xml,
  response_xml, ok, created_at)`.
- **`trade_voucher_log`** `(id PK, group_id→trade_groups, request_xml,
  response_xml, ok, created_at)` — trade-voucher push audit (migration `0012`);
  the trade analogue of `voucher_log`. Batch/holding data is never stored (FIFO
  is recomputed live from Tally).
- **`rules`** `(id PK, pattern, match_kind, ledger_name, ledger_guid,
  voucher_type, enabled, auto_apply, created_at)` — classification rules.
- **`classification_history`** `(narration_key, ledger_name, use_count, …)` —
  for the history suggestion source (not yet wired).
- **`settings`** `(key PK, value)`; **`schema_migrations`** `(version, …)`.

## Design goals to preserve

- Fast with thousands of transactions: keep IPC payloads lean and
  stream/parse efficiently. The preview grids render every parsed row (no
  cap); virtualize them if row counts ever make the DOM the bottleneck.
- **Keyboard-first UX.** Alt+letter access keys switch screens; the import
  grid uses roving-tabindex rows (↑/↓ move, Space toggles Skip, Enter edits
  the reason, O opens a drawer link, Tab leaves the grid); the `Combobox`
  filters by substring (focus selects contents, blank on load, highlight only
  after typing/arrow, Enter/Tab commits).
- Minimal footprint: Preact over React, size-optimized release profile, avoid
  heavy deps both sides.

## Current status

Working end-to-end: company → bank-ledger selection (GUID-keyed, cached) →
parse → reconciled preview → confirm → soft-deletable/overridable
`ledger_entries`. The **Import** screen is the most developed and
keyboard-polished. The **Import Expense** screen (`ExpenseImportView`) parses
an expense report, maps columns + home accounts (with user override), matches
rows to imported statement entries, and applies the matches as enrichment. The
**Import Trades** / **Review Trades** screens (the independent trade module —
see *Trade module — end-to-end flow*) work end-to-end: multi-file parse of
broker **contract notes** (`.pdf` via a configured docling converter,
`.xml`/`.xlsx`) **and corporate-action reports** → conflict-checked preview →
save → review/edit of company, ledgers and stock items → push. **Bonus** report
receipts render (zero-cost stock receipt balanced on the investor's capital
ledger), **demergers** render (cost-split across the parent's Tally lots, parent
stock + cost % given on review), **splits** render (quantity reallocation at
unchanged value, old : new ratio given on review), and **rights issues** render
(inventory receipt at a subscription rate against a suspense ledger, both given
on review); other corporate actions import
as blocked groups (voucher review pending); a report carrying any normal buy/sell
is rejected. The
**Day Book** screen (`ClassifyView`) spans **all** statements/companies and is
filtered by a GitHub-issues-style **query bar** (`query_entries` +
`entry_filter_context`; see below) rather than a statement dropdown. It is a
**keyboard-first, full-width grid** whose **columns are** date · company ·
debit ledger · credit ledger · type · amount · narration · status · ⋮, with
roving-tabindex rows (↑/↓ move, `Space` select, `Shift+↑/↓` range-select, `a`
select page, `Enter`/`e` expand, `Del` delete, `Esc` clear/collapse; a hint bar
lists these). **Row background is colour-coded by transaction type**
(`typeRowClass`); the **company** cell is a bright **colour-coded chip**
(`companyHue`). **Deleted** rows are grayed (`row-skip`); rows **pushed to Tally**
(`tally_voucher_id` set — `isPosted`) are **read-only** (no inputs; "Voucher #…"
shown) and grayed but **distinct** from deleted (`row-posted`); these are set by
the **Push to Tally** screen once a voucher is created. **Import override reasons are
surfaced**: a per-row **`override`** badge (the kept-duplicate / running-balance
override `overrideComment`, on hover) and a **`balance override`** badge on every
entry whose statement was force-imported past a severe balance mismatch
(`statement_overridden` on the row; the reason `statement_override_comment` shown
on expand in `RowDetail` Details alongside the per-row override / deleted
comments).

**Editing is inline**: narration (commit on blur; blank shows the preserved
`statementNarration` as ghost) and the **open-side counterpart ledger** are
edited in the row cells. For a *normal* entry (and a cross-posting mirror's
external head) the open side is an inline external-ledger `Combobox` with a
**Clear** × (`setEntryCounterpart`/`clearEntryCounterpart`); a **linked-pair**
ledger (`ledgerCellRole === "pair"` — a transfer side or **either** cross-posting
side) is an inline dropdown of the company's intercompany-linked ledgers, and
choosing one calls `set_transfer_pair` so the pair ledger updates on **both**
entries.
**Type conversions have friction** and live in the **⋮ `RowMenu`** (Convert to
Contra/Transfer/Cross-posting/Regular, Delete, Restore; for a *potential* it's
Confirm-merge/link / Convert-to-regular). Each opens **`ConversionModal`** which
confirms **and** collects the link target in the same modal (`OppositePicker`
for the contra/transfer opposite — incl. the potential merge/link case; the
intercompany-link **pair** picker chosen at conversion time for
transfer/cross-posting; the external head for cross-posting). Once linked, the
pair ledger is **re-edited inline** in the row (see above), not via the menu.
**Deleted entries can be restored** at row level (⋮ → Restore, `restore_entry`)
and in bulk (`bulk_restore`).

**Selection and per-row editing are mutually exclusive**: while any rows are
selected, expansion / inline editing / ⋮ are disabled. Expanding a transfer /
cross-posting row inserts a **nested linked row** for the counter-entry —
aligned to the grid columns, directly below the primary row and above the
metadata — showing its company + Dr/Cr ledgers (`getEntry`, `LedgerCell`). The
**linked-pair ledger is editable on both entries** (each side's pair is a
linked-ledger dropdown that re-pairs both via `set_transfer_pair`), so a
**transfer** exposes **2** editable ledgers (the two pair halves; both banks
locked) and a **cross-posting** exposes **3** (the source's pair + the mirror's
pair + the mirror's external head; only the source bank locked) — the same in
either appearance. To make the mirror's pair editable, the generated mirror is
stored **fully unlocked** (`ledger_cell_role` / `pair_side_is_debit` tell the
pair side from the external head by linkable group, not a lock flag). Below it,
`RowDetail` (read-only) shows the preserved original statement narration, all
statement/expense columns and details for **both** entries ("saved metadata from
both entries"). The nested row/partner shows on **expand only**, never grouped at
the top level — both sides list independently if both match the filter. A
cross-posting row carries a **source/target** indicator (`is_mirror=0` = occurred
here, `is_mirror=1` = booked here).

**Select-all** covers the whole filtered set, not just loaded rows
(`query_entry_ids`); a banner offers "select all N matching". Which bulk actions
are valid for the **whole** matching set is computed **server-side** as
`EntryPage.availability` (a `BulkAvailability` SQL aggregate) so all-matching
filtering is precise without loading rows. The slim **`BulkActionBar`** opens a
combined **`BulkActionsModal`** where **multiple actions apply together** in one
pass (set narration · set external ledger · type change [cross-post /
convert-to-regular] · delete · restore); only sections valid for every selected
row are shown, and an all-matching apply **confirms with the count**. **Set
narration** uses an **@mention template builder** (`MentionInput`:
statement/expense columns + `@Date`/`@Amount` as inline chips →
`bulk_apply_narration_template`, substituted per row, blank for missing) with
**⭐ saveable templates** (`narrationTemplates.ts`, persisted in `settings`). A
**loading indicator** shows while results fetch. Uses the modal service
(`useDialogs`), not native dialogs. See the four transaction kinds under *Domain
conventions* for conversion semantics.

### Day Book query filtering

`store::query_entries(EntryQuery)` runs a flat, GitHub-style filter over
`ledger_entries` joined to `statements`, **one page at a time**. An
`EntryQuery` is `{ clauses: [FilterClause], text, includeDeleted, limit, offset
}`; clauses of the same `field` (+`key`) OR together, different fields AND, a
`negate` clause becomes AND-NOT, and `text` matches narration. It returns an
**`EntryPage` `{ rows, total, offset, limit }`** — `total` is the full match
count (ignoring limit/offset) for the UI's "Showing X of Y". `LIMIT -1` = all.
Fields: `date` (incl. `between` op, value `start..end`), **`period`**
(`thisFY`/`prevFY`/`thisMonth`/`lastMonth`/`today`, resolved to a date range by
the pure `period_range(period, today)`; Indian FY = 1 Apr–31 Mar), `amount`
(rupees→paise), **`direction`** (`cr`/`dr` — which bank side is locked),
`company`, `ledger`, `type` (normal/contra/fundTransfer/crossPosting, via status cols +
`metadata.transferDetection`), `status` (valid/incomplete/voucher/overridden/
deleted), `statement.<key>` (whitelisted columns), **`category`** (the expense
category, promoted from `expense.category` to a top-level field with **bare-word
value suggestions** like company/ledger; `json_extract` of
`metadata.expense.category`), the remaining `expense.<key>`
(`json_extract` of `metadata.expense`; tags/comment/source/…), and **`addon`** — the primary/add-on
card-holder name, a *raw* statement column (header contains "addon", e.g. card
statements' "Primary / Addon Customer Name") read positionally from
`metadata.raw` via `json_each(s.raw_headers)` (`ADDON_PREDICATE`); its distinct
values feed `addon:` autocomplete (`entry_filter_context().addon_values`) and it
is **not** a bare word — suggestions appear only after `addon:`. All values are
bound params; dynamic keys are whitelisted. **`ledger` grouping** (`build_where`): ledger clauses are
split into two groups — bank/bank-OD/add-on-card ledgers (`ledger_value_is_bankish`:
`is_bank` or `is_addon_cards_group(parent)`) vs all others — OR **within** a
group, AND **across** them, so `(HDFC or ICICI) and Expenses` means "this bank
side, booked to that head" rather than a flat OR. Soft-deleted rows are hidden unless `includeDeleted`
(the frontend sets it only when a `status:deleted` clause is present — there is
**no** "show deleted" toggle). `store::entry_filter_context` returns the
companies, ledgers, keys and distinct expense values that power autocomplete.

Frontend: `features/classify/filterQuery.ts` is the **accountant-facing query
language** — a `SMART_TERMS` vocabulary maps bare words to clauses, so typing
`credit`/`cr`, `contra`, `this financial year`, `deleted`, a company or a
ledger name (no `field:` prefix) surfaces the right filter in suggestions;
explicit `field:value`/`-field:value` tokens still work for power users, and
chips read as friendly labels (dates humanised: "on 2 May 2025", "1 Apr 2025 →
30 Jun 2025"). **Date entry**: the `on …` / `between …` keywords appear in
suggestions and open an inline `DateFilterPanel` (native pickers); the same
expression can be typed loosely — `parseFlexibleDate` accepts `d/m`, `d/m/yy`,
`dd/mm/yyyy` with `/` or `-` separators and **infers a missing year** as the
last occurrence on/before `dateAnchorEnd(items)` (the end of any date/period
filter already in the query — e.g. with `prevFY` present `on 2/5` → 2 May of
that FY — else today). All inference/serialisation is frontend; the backend
only ever receives ISO `date:eq` / `date:between` clauses. `QueryBar.tsx` (typed
chips + completions + date panel + a **"+ Add filter"** builder button →
`FilterBuilderModal.tsx`), `LedgerEntryRow` carries `company`. **Saved/recent
queries** (`savedQueries.ts`): a committed query (its chips) can be ⭐-starred
(toolbar ☆/★) or is auto-recorded as recent **5s after the filter input loses
focus**; both persist in the encrypted `settings` table via generic
`get_setting`/`set_setting` commands (keys
`daybook.recentQueries`/`daybook.starredQueries`). When the input is empty the
dropdown lists starred + recent (those that *extend* the current chips ranked
first), so a partial chip combination surfaces the fuller saved query; selecting
one loads it. Each row shows a right-aligned source icon (★ starred / 🕘
history) that becomes an ✕ on hover to remove it from both lists
(`removeSaved`). Pure helpers (`queryKey`, `savedSuggestions`, `savedLabel`) are
I/O-free. `pagination.ts` holds the **reusable scroll tracker**
(`PAGE_SIZE`=100, `PREFETCH_ROWS`=50, `shouldFetchMore*`,
`lastVisibleRowFromScroll`) — pure/UI-agnostic so the upcoming grid rework can
reuse it; `ClassifyView` prefetches the next 100 once the user scrolls within
50 rows of the loaded end. **Implicit date default** (`implicitDateDefault`,
applied in `itemsToQuery`, not a visible chip, shown as a "(default)" hint by
the count): an empty query means **last month**; any other filter with no
date/period means **this financial year**; an explicit date/period overrides.
So a large book never loads in full and there's always a date bound. Rows are
returned **oldest-first** (`ORDER BY e.entry_date ASC, e.id`).

Done — voucher generation & push (the **Push to Tally** screen, **Alt+P**):

- **`vouchers::render_tally_message(entry, debit_parent, credit_parent)`** turns
  a classified entry into a `<TALLYMESSAGE>` voucher. Voucher type comes from
  **both ledgers' account groups** (`tally::xml::voucher_type`, the full
  Cash/Bank/OD/Family-Loan/External matrix): treating *money* = Cash or Bank
  (but **not** OD), money↔money → **Contra**, money on the debit only →
  **Receipt**, money on the credit only → **Payment**, neither → **Journal**.
  So a Bank↔OD transfer is a Receipt/Payment (OD isn't "money"), an
  OD-against-external entry and a cross-posting mirror (loan → external head)
  are Journals. The double entry is already in the row; `tally::xml::
  voucher_message` applies Tally's debit-negative / credit-positive sign
  convention. Each voucher carries a stable `REMOTEID = "TALLYBRIDGE-{id}"` so a
  re-push ALTERs rather than duplicates.
- **`push_summary(cutoff?)`** (`commands::vouchers`) drives the home/summary
  page: per bank account it reports statement coverage (interior gaps + short
  coverage vs. the cutoff), the closing balance per imported statements vs. the
  Tally book balance (for manual matching), and entry readiness counts. The
  Push button is **hard-gated** on `ready_to_push` (every active, unpushed,
  in-scope entry up to the cutoff is valid — no incomplete or *potential*
  transfers).
- **`push_vouchers(cutoff)`** posts **one voucher per envelope**, in
  **chronological order** (`entries_to_push` = active, unpushed, valid,
  on/before cutoff, ordered by date), and writes the per-entry acknowledgment
  (`tally_voucher_id` + a `voucher_log` row) **immediately after each success**
  — so a crash mid-run never re-creates earlier vouchers and a re-run skips
  what's already pushed. Failures are logged and skipped (per-entry
  `VoucherResult`), not fatal. The confirm step warns the step can't be undone.
  Cross-posting mirror entries are now pushed as Journal vouchers (counted as
  `cross_posting_journals` in the summary).
- **Trade-group push is done** (the **Push Trades to Tally** screen, **Alt+U** —
  see *Push Trades to Tally* under the trade module): per-company Stock Summary +
  Voucher Preview tabs, FIFO batch allocations fetched live from Tally,
  per-company confirm posting one Journal voucher per group (a **sell** group
  also posts a second **capital-gains** voucher — deductible charges folded into
  buy cost, per-batch LTCG/STCG on sells). **Bonus** receipts
  push as their zero-cost stock-receipt voucher, **demergers** as their cost-split
  reallocation voucher, **splits** as their quantity reallocation, and **rights
  issues** as their subscription-rate inventory receipt against a suspense ledger
  (all from
  corporate-action reports). Only **other corporate-action trade vouchers (mergers
  / …) still await their format review** (the renderer refuses them for
  now).
- **Manual classification is wired** for all four kinds in the Day Book
  (normal/contra/fund-transfer/cross-posting conversions, pair selection,
  bulk actions). The cross-company mirror columns (`is_mirror`/
  `mirror_source_id`) are used by cross-posting; the *expense/import-time*
  mirror flow remains schema-only.
- Contra / fund transfer **auto-detection** at import (signature lookup +
  auto-merge/link at save) works; manual conversion adds the rest.

### Parked — present but inert (kept to finish later)

- **Classification rules engine & history suggestion source** (`rules/` +
  `classify/`, the `list_rules`/`save_rule`/`delete_rule` commands, the
  `rules` + `classification_history` tables) are **scaffolded but a verified
  no-op**, and the **Rules screen / Alt+R is hidden** (commented out in
  `app.tsx`). Why it is inert: `save_rule`/`delete_rule` are unimplemented
  (`NotImplemented`) and `list_rules` returns empty, so **nothing can write a
  rule** — the `rules` table is always empty, so the `load_rules` →
  `first_match` lookups in `save_import` and the expense preview return nothing
  (no auto-apply, no suggestions, `metadata.suggested` is `[]`). The only cost
  is an empty-table `SELECT` per import/expense.
- **To revive it later**: implement persistence in the three stub commands,
  uncomment the Rules screen in `app.tsx` (import + MENU entry + render), and
  optionally wire the `classification_history` source. The consuming plumbing
  (`save_import`/expense lookups, models, IPC wrappers, frontend types) is
  already in place and merely waiting for a non-empty table — no re-wiring
  needed.
