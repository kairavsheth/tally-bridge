# Tally Bridge

Lightweight desktop app for accountants: import bank statement CSVs/text
exports, review and classify transactions against Tally ledgers, generate
vouchers, and push them to Tally through its local XML API (default
`http://localhost:9000`; the host/port are configurable in **Settings → Tally
connection**, persisted as `tally.host`/`tally.port` and applied to the live
`TallyClient` on save and on unlock — see `TallyClient::build_endpoint` /
`commands::tally::apply_tally_endpoint`). Offline except for the **mobile-sync LAN listener** (paired phones on the
local network only — see *Mobile sync*), the **Sources link** (only once paired in Settings › Mailed statements: the signed HTTPS feed of mailed statements and contract notes, at unlock and every 15 min while unlocked — see `sources/`), the **update check** (the public
release feed, shortly after launch and every 6 h unless turned off in Settings ›
Updates — see `docs/updates.md`) and **usage statistics** (anonymous PostHog events, only when a key is set — none is in the repo — and switchable off in Settings › Usage statistics; events and ids only, see `docs/telemetry.md`, `src-tauri/src/telemetry.rs`) and explicit, user-triggered calls: **Fetch corporate actions** (Import Trades) reads NSE's
public corporate-actions feed + security lists, BSE's bhavcopy, and the
BharatStock API for BSE-only stocks; **Create stock item** reads the same
exchange lists (see *Corporate actions module*). Bank-side classification
runs on **Classify Bank** (Alt+B) — the **assignment learner** (`learn/`,
shared with Classify Trades) proposes, a human accepts, and only fully
reviewed entries push (see *Classify Bank (bank auto-classifier)*).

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
cargo test -- --ignored  # the live/external tests (Tally, network, Claude CLI, private samples); each needs the env vars its #[ignore] reason names
cargo clippy           # lint (inside src-tauri/)
```

**Releases**: `main` is the only long-lived branch. Every push to `main` runs
`.github/workflows/release.yml` (windows-latest): it builds the MSI + NSIS
installers and, when no `v<version>` release exists yet (version read from
`src-tauri/tauri.conf.json`), publishes that GitHub release. To ship, bump the
version in `tauri.conf.json`, `Cargo.toml` and `package.json` (keep them equal)
and merge to `main`; without a bump it only builds. Each release (in this
public repo) carries a signed `latest.json` for the **in-app updater**
(Settings › Updates, `src/lib/updater.ts`; signing-key secrets + the public
key in `tauri.conf.json` — setup in `docs/updates.md`). v1.0.0 (2026-11-22) is the
first real release — migrations are forward-only from here.

Tests sit in each module's `#[cfg(test)] mod tests`. Shared fixtures
(`trade_group`, `trade_line`) live in `src/test_support.rs` (test-only);
override fields with struct-update syntax rather than spelling every field
out, and build `TallyLedger`s with `..Default::default()`.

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
| `trades/` | Trade import (a separate, independent module reusing only the Tally utilities): parses broker **contract notes** — the only source with a full charge breakdown — into **trade groups**. Formats: the Zerodha `<contract_note>` XML export (`zerodha_xml`), contract notes saved as workbooks (`contract_sheet`, via `sheet` = calamine→string grids), and **PDF** contract notes converted to Markdown by an external tool (docling) then parsed by `contract_md` (broker/format-agnostic — keys off two universal table archetypes: per-ISIN WAP summary, or order-level rows). PDF support: `convert` (shells out to the user's configured converter via `spawn_blocking`), `pdf_text` (recovers client metadata from the PDF's own text layer to complement docling's tables), `markdown` (GitHub-table/text block splitter). Shared: `value` (money/rate/qty/date + Cr/Dr parsing), `charges` (charge label → normalized kind), `charge_split` (splitting a group's aggregated charges across its scrips — evenly / proportional-by-value / custom), `holdings` (the push FIFO **replay**: batch draws, same-day cost-suffixed receipt batches, corporate-action lots, projected holdings), `holding_period` (calendar-month LTCG/STCG test + per-instrument-class rule table), `holding_report` (broker-agnostic holdings-report parser for the push quantity gate — splits a file into per-investor **sections** and reads its as-of date), `holding_match` (which company · godown a report section belongs to: client code → investor name → holdings overlap), `matching` (investor→company incl. FY-suffix disambiguation, broker/shares/charge/godown/stock-item/STCG/LTCG suggestions). Trade `amount` is always derived as `qty × WAP-before-brokerage` (never the printed after-brokerage total), reconciled against the printed pay-in/pay-out obligation. **Capital gains**: charges are per-charge **deductible** (all but STT); on a buy they fold into cost of acquisition, on a sell a separate capital-gains voucher books the LTCG/STCG gain (per-FIFO-batch holding period) against the Shares + capital + STCG/LTCG ledgers. **Only contract notes are imported** (pdf / xml / xlsx / xls / csv / md); transaction *reports* — and with them corporate actions, IPO allotments and off-market transfers — are **parked** (rejected at import; the old `report` parser was removed). `reconcile` checks every parse format-independently (completeness, `qty × rate ≈ amount`, trades vs obligation, obligation − charges vs net); `ai_fix` is the **Claude Code fallback** for files that fail it (see *Trade module*). Pure; DB context is wired in `commands/trades`; persistence in `db/trades.rs`. See *Trade module* below. |
| `corporate_actions/` | **Corporate actions from the BharatStock API** (pure except `api`): `api` (HTTPS client — `GET /v1/stocks/{ticker}?exchange=` resolve, `GET /v1/stocks/{symbol}/corporate-actions` paged; responses classified quota / invalid key / not found / network), `keys` (rotation across several free-tier keys, 25 requests per key per UTC day), `nse` (**NSE's public corporate-actions feed** — `nseindia.com/api/corporates-corporateActions?index=equities|sme&symbol=`, a symbol's whole history, no key/quota; the primary source), `listings` (NSE's `EQUITY_L`/`SME_EQUITY_L` + BSE's daily bhavcopy — key-less ISIN ↔ NSE/BSE ticker index, downloaded once a day), `isin` (shape + Luhn check digit), `names` (Tally stock name vs API company name agreement), `subject` (API type + subject text → kind; suggested ratio/price), `eligibility` (holding at the close before the ex-date, per godown). `CaActionInputs`/`CaHoldingInputs`, `missing_inputs`, `holding_qty`. DB context in `commands/corporate_actions`, persistence in `db/corporate_actions.rs`. See *Corporate actions module*. |
| `ingest/` | Import reconciliation (pure logic, given DB/Tally context by the command layer): `account` (which company · bank ledger a statement file belongs to — account number / last-4 / learned memory of earlier imports), `entity` (mask-aware account matching), `dedupe` (idempotency keys), `balance` (continuity + per-row running-balance flags, kept-rows-only), `contra` (same-company inter-account transfer detection — narration mentions another account by masked last-4 or full account number, via `account_in_runs`), `fund_transfer` (cross-company transfer detection — same account-number narration signal as contra, counterpart in another company), `card_fees` (a card's markup + GST lines linked to their purchase by arithmetic — see *Card fee lines*). |
| `daybook/` | **Bank-entry classification** (pure): `narration` (bank narration → channel UPI/NEFT/ACH/POS/ATM/… + cleaned **counterparty** + VPA / IFSC handles; `@field` narration **templates**: `derive` reverse-substitutes an entry's own values, `render` fills them for another), `classify` (the learner adapter: `EntryFacts` → `slots` per type, `query` feature bags per field, `feasible_types`, `type_config`, `review_slot` / `entry_status` incl. the implicit type row), `seed` (the starting-knowledge file of `docs/daybook-seed.md` → examples). DB context `db::daybook`, commands `commands::bank_classify`. See *Classify Bank*. |
| `learn/` | **Human-in-the-loop assignment learner** (pure, domain-agnostic, reusable): `clean` (noise stripping + keyword extraction; `name_keywords` keeps short numbers like FY suffixes), `features` (namespaced, weighted, L2-normalised sparse context vectors), `knn` (kNN vote over remembered decisions + idf name match vs the candidate masters; **abstains** on doubt and returns ranked suggestions), `Outcome`/`rewards_for` (review action → signed reward). Masters are labels by **Tally GUID**. Domain adapter for trades: `trades::classify`; persistence: `db::learn`. See *Auto-classify (assignment learner)*. |
| `reports/` | **Reports** (pure, read-only): Tally's Trial Balance / Group Summary / Ledger Vouchers with the **unpushed** entries added. `year_start` (1 Apr or a later books-beginning), `is_revenue` (primary group Sales / Purchase / Direct·Indirect Incomes·Expenses), `tally_movement` (period Dr / Cr + an income/expense head's opening from its vouchers since the year start), `unpushed_sums` (all vs reviewed-only), `build_ledgers`, `mismatched` (Tally's as-of closing ≠ opening + Dr − Cr), `tally_lines` / `unpushed_lines`. Debit-positive paise. Postings from `db::reports`, commands `commands::reports`. See *Reports*. |
| `sources/` | **The Sources link** (plan step 2; wire contract money-agent `docs/formats/bridge.md`): pairs once with the pairing text `moneyctl pair-bridge` prints (Settings › Mailed statements, `SourcesSection`), signs every request with an Ed25519 key kept only in the encrypted settings (`sources.link`: URL, PC id, PKCS#8 key, feed cursor, last sync / error; `ring`), and collects the read-only feed of mailed statements (with Sources' reading) and contract notes (files) into `sources_docs` (migration `0011`, one row per Sources id, replaced on change, `queue_state` new / imported / dismissed kept across changes; locked files arrive without bytes; a file Sources won't serve is stored without bytes with `file_error` and tried again on later rounds, up to `MAX_FILE_TRIES`, so it never holds back the feed. The key is in the settings, so a `.tbbackup` carries the link: a restore on a new PC keeps collecting; restoring onto a second PC while the first still runs gives both one identity, so unpair one). `client` = the HTTP calls; `commands::sources` (`sources_status` / `_pair` / `_unpair` / `_sync`, never holding the DB lock across a call, cursor stored per page); `lib/sourcesMonitor.ts` collects at unlock and every 15 min. Nothing is booked: the Import screens queue these. `reading` (pure) turns Sources' reading of a mailed statement (and each `parts` account of a combined one) into a `ParsedStatement`; `statement_queue` / `queued_part` / `mark_imported_if_done` / `dismiss` drive Import statement's queue (see *Mailed statements*); `contract_queue` / `queued_contract` drive Import trades' (see *Mailed contract notes*). A `/file` download that times out or breaks off is that file's error (retried), not the round's. |
| `vouchers/` | Classified entry → Tally voucher `<TALLYMESSAGE>` (`render_tally_message`): voucher type from **both ledgers' group roles** via `tally::xml::voucher_type(debit_money, credit_money)` (money=Cash/Bank-not-OD, `group_roles::is_money`: money↔money=Contra, money debit=Receipt, money credit=Payment, else Journal); stable `REMOTEID` for idempotent re-push. Driven by `commands/vouchers` (`push_summary` + chronological, resumable `push_vouchers`). `vouchers/trade.rs` renders a trade group as a Journal voucher (verified template shape; consumed once trade push wires in). |
| `tally/` | HTTP client + XML envelope builders/parsers. **Every `TallyClient` method takes a company GUID** and resolves its current name (writes: always live; reads: a ≤20 s memo); writes take names only from a live `LiveMasters` snapshot (`live_masters(company, MasterSet)` → `ledger(guid)` / `stock_item(guid)` / `godown(guid)`, an error if the GUID is gone from Tally) — see *Tally entity identity*. `xml.rs` builds the company/ledger export envelopes and parses GUID, `<BANKDETAILS>` account no, parent group, opening/closing balances, plus the account-/stock-group trees (`account_groups_request`, `stock_groups_request`, `PARENT` on every master). The parsed bank/cash/link flags are only provisional guesses — the cache re-derives them from the user's **group roles**. All Tally XML quirks stay here. **Verified against a live Tally version.** |
| `sync/` | **Mobile sync daemon** (phase 3b; wire contract `docs/mobile-protocol/PROTOCOL.md`): HTTPS on the LAN (hyper 1 over tokio-rustls, self-signed desktop cert, client certs requested but authenticated at the route layer by SHA-256 pin) that runs whenever the app is open, locked or unlocked. `identity` (`sync_identity.json` beside `vault.json`: cert + key — DPAPI-wrapped on Windows, 0600 elsewhere —, device allowlist, port, spool **public** key; started at launch only if it exists, created by `ensure_identity`), `routes` (thin handlers over `db::mobile`; db mutex held only inside `spawn_blocking`), `spool` (locked `POST /v1/txns` bodies sealed to the spool public key — X25519 + HKDF + XChaCha20-Poly1305 — appended to `sync_spool.bin`, 64 MiB cap; the private key lives only in the DB, setting `mobile.spoolKey`; `drain_spool` replays on unlock), `mdns` (`_tallybridge._tcp`), `tls`, `server`. `install_connection` publishes the unlocked connection (allowlist rewrite + spool drain under the db mutex). |
| `intercompany` | **Intercompany linked accounts** (pure): `reciprocal_links` finds Family-Loan / Add-on-Card ledger pairs whose `LINKEDCOMPANY`/`LINKEDLEDGER` UDFs point at each other across **every** company combination; `compare_balances` checks the two closing balances are equal and opposite (Tally sign ⇒ `a + b = 0`), net of the app's unpushed entries (`db::intercompany::pending_net`) → `matched` / `pendingPush` / `mismatch` / `unknown`. See *Intercompany accounts*. |
| `group_roles` | **Which Tally groups play which role** (pure; replaces the old hard-coded group-name checks). `ROLES`: ledger roles bank / bankOd / cash / familyLoan / addonCard / broker / investment / capital / capitalGains / dividend / tradeExpense, stock roles shares / etf. Config = setting `masters.groupRoles` `{role: [group names]}` (names, not GUIDs — shared across companies). A master plays a role when its parent group **or any ancestor** (`GroupTree.lineage`) is configured; an **unset** role uses its built-in guess (`guess_bank` etc. — banking roles only) or filters nothing. `ledger_flags` → `is_bank`/`is_od`/`is_cash`/`link_group`; `filter_by_roles` (falls back to everything when nothing matches). See *Group roles*. |
| `auth/` | Key management: master DB key wrapped (XChaCha20-Poly1305) under authenticator-derived KEKs (HKDF-SHA256) in `vault.json`. Authenticators implement `SecretSource` (FIDO2 hmac-secret semantics): `windows_passkey.rs` (native WebAuthn dialog), `fido2.rs` (raw CTAP2/USB-HID, Linux/macOS), `recovery.rs` (one-time recovery code), INSECURE dev secret when `TALLY_BRIDGE_INSECURE_DEV_AUTH=1`. |
| `backup` | **Settings › Data** (`backup.rs`, commands in `commands/auth.rs`): `export_backup(path)` writes one `.tbbackup` JSON file = the vault text + the still-encrypted DB bytes (WAL checkpointed first); `restore_backup({path, recoveryCode, replaceExisting})` proves the code against the backup's vault (`auth::master_from_vault_json`) and opens the staged DB **before** touching anything, then moves current data into `before-restore-<ts>/`, installs the backup and `auth::rebind_local_device` replaces dead machine-bound keys (DPAPI / dev secret) so the next unlock needs no code (also run after any recovery-code unlock); offered on Settings and on the lock / first-run screens (new computer). `delete_all_data({confirmation: "DELETE ALL DATA"})` stops sync, closes the DB and removes every app data file (DB, vault, dev secret, sync identity + spool, old before-restore folders) → first-run setup. Sync identity is not in a backup (machine-bound), so a restore on a new PC means re-pairing phones. |
| `db/` | Encrypted connection (`mod.rs`), migrations (one flattened baseline `db/sql/0001_schema.sql`; forward-only from the first release), `cache.rs` (Tally masters cache + TTL, keyed by GUID; `refresh_display_names` re-labels every stored reference after a fetch), `store.rs` (statement/entry persistence, dedupe, contra merge/fund-transfer link + `transfer_signatures` lookup, `entry_ref` references, soft-delete). |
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
reason prompt.

### App shell & keyboard (Tally ERP 9-styled)

`src/app.tsx` renders a title bar (the current `Section › Page` + a Tally
status dot — no fixed slogan), a left **Gateway** menu (collapsible to an icon
rail, `app.gatewayRail` in browser storage) of **Home + four sections** —
`SECTIONS`: **Home** (Alt+H, the landing screen), **Bank** (Import statement ·
Statements · Passbook entry · Splitwise import · Daybook · Phone transactions ·
Push to Tally), **Trades** (Import trades · Manual entry · Trade review · Corporate
actions · Push to Tally), **Reports** (Trial balance · Audit *(parked)*) and **Settings** — where only
the open section lists its pages, and a bottom status bar (the page's key
hints). Section buttons carry **count badges** (Bank / Trades: work waiting;
Settings: intercompany mismatches) from `lib/attention.ts`. Design:
`docs/ui-rework-spec.md` (2026-11-17) + the UX pass of 2026-11-18
(`/mnt/project-files/docs/desktop-ux-eval/`). Keys (a `window` keydown
listener, so they work wherever focus is): **Ctrl+1…4** open a section (its
last-used page); page access keys **Alt+H** Home (`HomeView`), **Alt+S** Import
statement (`BankImportPage` over `ImportView`; several files picked or
**dropped on the window** — `getCurrentWebview().onDragDropEvent` — form a
per-file queue, each previewed / saved in turn, then the Daybook opens on all
of them; the **Import Expense screen was removed** 2026-11-18 — expenses arrive
from the paired Kharcha phones), **Alt+E** Statements (`StatementsView`:
every imported statement — `list_statements` → `StatementSummary` — with
per-account coverage + gaps — a gap can be confirmed as **no transactions** (`confirm_statement_gap`, optional note, undoable; table `statement_gap_confirmations`, migration `0007`), after which `account_coverage` counts it as covered on Statements / Home / Push —, Open entries → Daybook, and **Void statement…**,
moved here from the Daybook entry panel), **Alt+K** Passbook entry
(`PassbookEntryView`, `docs/manual-passbook-entry.md`: for passbook-only
accounts — company · bank ledger · optional page label · opening prefilled by
`passbook_opening` (the statement import's opening anchor); a spreadsheet-like
Date · Particulars · Chq/Ref · Withdrawal · Deposit · Balance grid with a live
running balance (blank balance shows the computed one as ghost text, a typed
one that disagrees flags the row), dd/mm with the year inferred from the row
above; Enter next cell, Ctrl+D copy from above, Ctrl+Ins/Del rows,
Ctrl+Enter review. **Review** = `preview_passbook` → `ingest::passbook::build`
turns the rows into a `ParsedStatement` and runs the statement import's own
preview (`commands::import::preview_parsed`, `PreviewSource::Passbook`: no OD
sign flip, account "matched"), shown in `ImportView`'s `preset` mode and saved
by `confirm_import` — so duplicates, transfers, balance overrides and the
Daybook hand-off are identical. File hash `passbook:<sha256 of the rows>`
(the account learner skips it); the draft lives in settings
`passbook.draft.<ledger GUID>` + `passbook.lastLedger`), **Alt+W** Splitwise import
(`SplitwiseImportView`, `docs/splitwise-import.md`: a Splitwise CSV export →
your **share** of each expense as a statement of the user's *Splitwise*
ledger — bank entries for what you paid / settle-ups are booked to the same
ledger on the Daybook, so it equals your Splitwise balance; `ingest::splitwise`
parses + infers shares, `preview_splitwise` runs `preview_parsed` with
`PreviewSource::Splitwise` (no balance continuity, no transfer detection), saved
by `confirm_import`, which records the Splitwise category as
`metadata.expense`), **Alt+D** (alias Alt+B) Daybook
(`ClassifyBankView`), **Alt+O** Phone transactions (`PhoneTransactionsView`:
accounts to bind, then every phone txn by tab — Needs you / Waiting for
statement / Matched / Dismissed / All, `mobile_txn_list` → `MobileTxnRow` — and
a drawer with the SMS, link / tied candidates and Dismiss), **Alt+P** Push to
Tally, **Alt+Y** Reports › Trial balance (`ReportsView`, see *Reports*), **Alt+T** Import trades, **Alt+N** Manual entry (`ManualTradeEntryView`:
IPO / FPO / OFS and Off-market & gifts), **Alt+R** (alias Alt+C) Trade review
(`TradeClassifyView`, formerly "Classify trades"), **Alt+A** Corporate actions
(inbox: To do / Done / Skipped / All, detail in steps, Stock mapping as a
secondary view), **Alt+U** Trades › Push to Tally, **Alt+G** Settings, **Alt+M**
Settings › Mobile devices, **Alt+L** Lock. **Home** ("What needs attention")
is an inbox of counts, each a link into the filtered view (Daybook review
chips, Statements, Phone transactions, Push, Trade review, Corporate actions;
Tally status), composed client-side by `lib/attention.ts` from existing
commands (bank review counts over this FY, `push_summary`, the mobile work
lists, `trade_review_items`, `ca_overview`), refreshed on every screen switch
and every 2 min. **Settings** (`SettingsView({section, onSection,
onOpenPhoneTxns})`) is a sub-menu (General: Tally connection, Companies,
Security & keys, Updates · Tally masters: Group roles, Intercompany accounts · Bank:
Mobile devices — pairing / revoking only; its counts link to Phone
transactions —, Classifier starting knowledge · Trades: Default ledgers &
charges, Contract-note import, Corporate actions API · Data: Back up & recover,
Delete all data — see `backup.rs`) showing one section at a
time (selection follows focus); alerts deep-link to a section. **Hand-offs**
(`App.openDaybook(items)` / `openTradeReview` / `openPhone(tab)`): Import
trades → Trade review filtered to the new files; **Import statement → Daybook
filtered to the saved statement(s)** (`statementClause(fileHash)`, which also
suppresses the implicit date window); every blocker count on Push to Tally /
Home → the Daybook on that company · account · status.
Shared widgets: `PageHeader`, `Segmented`, `ParkedScreen`, `Menu` (`MenuButton`
— a real action menu, never a `<select>` used as one; `HelpToggle` — a "?"
that reveals long help under a one-line summary), `DateInput` (dd/mm/yyyy text
+ calendar button; the native date input follows the OS locale). Dates and
money are shown through `lib/format.ts` only (`formatDate` "1 Oct 2026",
`formatDateTime`, `rupee`, `signedRupee` "−₹150.00") — never
`toLocaleDateString`. Status words are the same four everywhere: **Needs
ledger / Needs input · Check · Waiting · Done** (+ New / Pushed / Deleted).
Switching screens remounts the
view; each screen autofocuses its first control on mount (ImportView focuses
the Statement file button) — replicate this for new screens.

## Import module — end-to-end flow

This is the core of the app. Three IPC commands drive it
(`commands/import.rs`); nothing is persisted until `confirm_import`.

**The screen starts from the file** (Import Statement, Alt+S: Statement file
· Company · Bank ledger). Picking a file runs `suggest_statement_account(path)`
(`ingest::account`, pure): every cached bank ledger of **every** company is
ranked by the file's account / card number against the ledger's
`<BANKDETAILS>` number (mask-aware, `ingest::entity`), its last four digits
in the ledger's name ("HDFC CC 1234"), and the learner's memory of earlier
imports (domain `statementAccount`, field `bankLedger`; features = the
account's last 4, the column-header layout, the file-name words). A sure
best (`StatementAccountGuess.sure`) preselects company + ledger; the ranked
alternatives show as chips, and both pickers stay editable (picking a
company preselects its best suggestion). The preview re-runs on every change.
At save, `ConfirmImportArgs.suggested_ledger_guid` (the top suggestion) and
the chosen ledger teach the learner (`learn_account`: kept = accepted, a
correction = +1.5 chosen / −1 suggested) — never failing a saved import.

**Mailed statements** (Sources link paired): Import statement lists the
statements Sources read from the mail (`sources_statement_queue`,
`MailedQueue.tsx`) — locked ones wait for their password, an unreadable one
shows Sources' problems and is imported anyway when it has a reading, or
dismissed with a reason (`sources_dismiss`). Each account of a statement
(a combined statement is one per account) is reviewed in `ImportView`'s
`mailed` mode: `suggest_sources_account` ranks the account exactly like a
file, plus `StatementAccountGuess.member_company` — the company of the
mailbox it came to (`sources::reading::member_company`, a hint: preselected
only when the file isn't sure; the ledger is left to pick unless that company
has one candidate); `preview_sources_statement` runs `preview_parsed` with
`PreviewSource::File` (balances as printed, so OD negation and the account
match apply); `confirm_import` with `sources_doc_id` saves it as a file import
(the account learner learns it) and the statement leaves the queue once every
account is saved — also when the same file was imported by hand. File hash =
the mailed file's SHA-256 (`{sha}#part{n}` for a combined statement's other
accounts); headers are canonical (Date · Particulars · Reference · Withdrawal ·
Deposit · Balance, + Card holder · Add-on card), since Sources sends fields,
not the printed cells.

Files: text exports (csv / txt / tsv) and **workbooks** (xls / xlsx / ods —
`csv_import::read_text` turns the largest sheet into tab-separated lines via
`trades::sheet`, so the signal-based parser below is unchanged).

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
   balance** / **card holder** (card statements' "Primary / Addon Customer
   Name", `split_card_holder` → the name + the add-on card number printed as
   "[Card No : 4567XXXXXX5678 ]"), by header synonym then by data shape. A header naming both
   sides ("Debit /Credit") is treated as a Cr/Dr indicator, not an amount
   pair; blank-indicator meaning is inferred when only one side is ever spelled.
5. **Amounts** (`amount.rs`): `1,23,456.78`, `₹ 500`, `(500.00)`, `118 DR.`
   → signed integer paise. Positive = credit/deposit, negative = debit/withdrawal.
6. **Balances** (`balances.rs`): summary block (Opening/Closing/Debits/
   Credits/Dr count/Cr count), from a label-row + value-row pair (space- or
   delimiter-separated). A card summary written as a sum ("Opening Bal − Payment
   / Credit + Purchase / Debits + Finance Charges = Total Dues") drops its
   operator cells so labels stay aligned; dates may carry a time after a
   separator ("18/09/2026 / 18:30").

### 2. Preview — `import_statement(path, company, bank_ledger_guid)`

Builds an `ImportPreview` from the parse plus DB/Tally context (DB must be
unlocked):

- Looks up the selected ledger from the cache by **GUID**.
- **OD accounts**: if the ledger plays the Bank-OD role (`TallyLedger.is_od`),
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
  leaves a signature (see Confirm above); Classify Bank offers the opposite
  later (`transfer_candidates`).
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
- **Ctrl+Enter** on the preview saves a *clean* import without the button
  (`ImportView`: not already imported, account matched, no severe mismatch,
  no flagged running balance, no missing reason); anything else keeps the
  button's confirmation / override friction and says why.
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

### Card fee lines

A card bills the markup on a foreign-currency or DCC purchase, and the GST on
it, as two lines of their own a few days later, naming neither the purchase
nor (reliably) the right cardholder. After every statement import
`db::card_fees::after_statement_import` links them by arithmetic
(`ingest::card_fees::find`, pure): a GST line = 18 % of a markup line (± 1
paisa, ≤ 1 day apart, same reference when both have one), and the markup = a
listed rate of one purchase on the same card up to 5 days before it (± 1
paisa). Rates tried in order: the card's own (earlier links, newest first),
then 1.75 % / 3.5 %, then the other published ones (0.99–3 %); only listed
rates, so a round annual fee + GST never fits some round purchase. A tie
between purchases links nothing. Stored in `card_fee_links` (one row per fee
line, role markup / gst, the rate); a link whose side is deleted no longer
counts. Shown in the Daybook's source column ("Card fees", both ways).
**Fee lines follow their purchase** on Classify Bank (`Context.card_fee`,
built by `db::daybook::context`; only a normal or cross-posted purchase, never
a cash withdrawal or transfer): the counterpart is proposed as the purchase's
ledger (booked to the same ledger as the expense, not bank charges), a
cross-posted purchase proposes the same cross-posting and head there
(`daybook::classify::cross_post_target`, the phone's on-behalf-of wins), and
the narration "Card fee (1.75%) on {purchase}, ₹4,000.00 on 2 May 2026" /
"GST on card fee on …" (`CardFeeContext::narration`). Each is a proposal to
review. A decision or type change on the purchase re-decides its fee lines'
unreviewed slots (`commands::bank_classify::follow_fees`; a differing value
becomes a conflict) and the screen re-reads them (`BankEntryReview.
fee_entry_ids`). **Phones learn the fees**: `/v1/changes` carries
`cardFees {markupPaise, gstPaise, rateBps}` on a matched row whose entry has
linked fee lines (`db::mobile::changes_since`); linking (`link_range`) and
deleting / restoring a fee line (`card_fees::touch_purchase_of`, from the
mobile lifecycle hooks) re-stamp the purchase's phone rows. Not yet: CGST +
SGST billed as two 9 % lines (only one 18 % line links).

**Card refunds** (`ingest::card_refunds`, pure; `db::card_refunds`, migration
`0012_card_refund_links.sql`, run by `confirm_import` after the fee lines): a
refund is a deposit on the card up to 90 days after a withdrawal of at least
its amount whose payee shares a name word with it (refund / reversal / fee …
words and bank names ignored; a deposit reading like a bill payment — payment
received, NEFT, netbanking, BBPS … — or a reward — cashback, points, waiver —
is never a refund); the same-amount purchase wins,
else the only one that fits, a tie links nothing, each purchase is refunded
once (a refund in two parts links only the first). On a purchase with a linked markup, a deposit within 10 days that is
that rate of the refund is the **card fee refund**, and 18 % of it a day apart
the **GST refund**. Refund lines follow their purchase on Classify Bank
exactly like fee lines (`CardFeeContext.role` = `refund` / `refundMarkup` /
`refundGst`; narration "Refund on Store, ₹2,500.00 on 2 May 2026"), and show
in the source column ("Card fees and refunds"). **Phones hear of refunds**:
`/v1/changes` carries `cardRefund {refundPaise, markupPaise, gstPaise}` on a
matched purchase with linked refund lines (`db::mobile::changes_since`);
linking and deleting / restoring a refund line re-stamp the purchase's phone
rows (`card_fees::touch_purchase_of` covers both link tables). A deposit
whose whole narration reads like a bill payment / reward is dropped before
the payee is read.

### Reconciliation rules (kept-rows-only)

Reconciliation is over the rows being **kept** (skipped rows excluded), and
it recomputes live in the UI as Skip is toggled (`ingest::balance::check`
mirrors this on the backend).

- **Opening** = declared summary opening, else derived from the first row
  (`running − amount`). For OD it's negated (see above).
- **Continuity opening** = the balance *just before the first kept row*:
  that row's running balance, else `statement opening + Σ(leading skipped
  amounts)`. This is compared against `expected_opening` (always enforced).
  `expected_opening` is **anchored on the first kept row's date `D`**
  (`commands::import::anchor_point` → `OpeningAnchor`; not the statement's
  first date, so leading rows skipped as duplicates or by hand are inside
  Tally's as-of balance): `-(Tally balance as of D−1) + net_pending(before D)
  + Σ(the skipped rows dated D ahead of the first kept row)` — a day split
  across two downloads. The preview reports the anchor it used
  (`ImportPreview.opening_anchor`); when a Skip change moves it, `ImportView`
  re-anchors via `reevaluate_balance(.., refreshLedgers: false)` — Tally stores a bank asset as a negative (debit)
  balance, so it's **negated** into the statement's sign convention;
  `net_pending` is the net of our active **not-yet-pushed** entries for the
  account (pushed ones are already inside Tally's balance — counting them
  again made every month after a push a false mismatch); the leading-duplicate
  term keeps an overlapping export reconciling. The as-of balance is a live
  `ledgers_request_as_of` (`SVFROMDATE`=`SVTODATE`=`D−1`; **verified live
  2026-10-17** on the Dummy company — a Bank-OD ledger matched opening + voucher
  lines on all 89 days probed; valid for balance-sheet ledgers only, an
  income/expense ledger reports just the day's movement; env-gated test
  `tally::client::tests::live_ledger_closing_as_of`), fetched at preview and
  again at confirm; so a
  gap-filling earlier statement, or a voucher entered in Tally after the
  statement, no longer reads as a mismatch. When Tally can't answer, it falls
  back to `-cached current closing + every pending entry` with a warning. A
  **"↻ Re-evaluate from Tally"** affordance on the preview's balance band
  (`reevaluate_balance` command → `BalanceReeval`) re-fetches and recomputes
  `expected_opening` in place (keeping the user's row decisions) — for when a
  historic entry was fixed in Tally and the mismatch is now stale.
- **Statement period**: `csv_import::period` reads the declared period from
  the metadata ("Statement Period : 01/04/2026 to 30/04/2026", "Statement From
  … To …"); it is editable on the preview's balance band and saved as the
  statement's `from_date`/`to_date` (widened to the kept rows' dates; without
  one, just the kept rows' dates) — so coverage gaps reflect the statement
  period, not when the first/last transaction happened to fall.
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

> **UI removed (2026-11-18).** The Import Expense screen is gone — expenses
> come from paired phones (*Mobile sync*). The `expense/` module stays: its
> matching / routing is shared with mobile sync, and the
> `import_expense_report` / `confirm_expense_import` commands are still
> registered (no frontend caller) until a backend clean-up removes them.

An expense report (from an expense-tracker app) carries the classification a
bank statement lacks — which **home account** paid, plus category, tags and a
free-text comment. Importing one matches its rows to already-imported
statement entries and enriches them. Two IPC commands drive it
(`commands/expense.rs`); only matched rows are persisted, and only as
enrichment of existing entries.

**This step only links and enriches** — no narration, no ledger: those are
decided on Classify Bank, which reads the enrichment as inputs.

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
  `ledger_entries` whose locked bank side == the bound ledger, on **account +
  amount** (`amount.abs()`) with the dates within **±3 days**
  (`DATE_WINDOW_DAYS`, card posting lag — the nearest date wins), and the
  **direction** when the report spells it out (debit/credit split, Dr/Cr
  indicator, a Cr marker — an unsigned amount column says nothing, so either
  side matches); particulars (vs the narration, else the preserved statement
  narration) only break ties / are reported. Entries another report already
  enriched are not candidates. A statement entry is claimed by at most one
  expense row. Row status: `matched | unmatched | unbound | invalid` (missing
  date/amount).
- **Add-on cards**: an add-on holder's spends are billed on the **parent
  card's** statement (imported in the primary holder's company). An account
  bound to an add-on card ledger whose parent card is known
  (`db::intercompany::parent_card_of`: the link's parent card, else the
  ledger's cached PARENTCARDLEDGER UDF) matches in the **parent card's
  ledger** (`ExpenseAccount.matched_in`), and each candidate entry's card
  holder must agree (`expense::matching::HolderCheck`: the add-on card number
  printed beside the holder vs the add-on ledger's account number, else the
  holder's name vs the report company / add-on ledger name —
  `person_matches`, enough words that a sibling sharing the surname fails).
  An entry naming someone else is never claimed; one without a holder column
  matches as "card holder unverified". The matched holder shows per row.

### 2. Confirm — `confirm_expense_import(args)`

`db::store::apply_expense_enrichment` links each matched entry to its expense
row and enriches it — category / tags / comment / the full row under
`metadata.expense` — and nothing else (the narration and ledgers stay for
Classify Bank). The file is recorded in
`expense_imports` (SHA-256, unique) as an idempotency guard. **Unmatched rows
are reported but never persisted** (e.g. cash expenses that never hit a bank
statement); nothing new is created.

## Trade module — end-to-end flow

A **separate, independent module** (reusing only the Tally utilities): import
broker **contract notes** for share trades of multiple
individuals (Tally companies) across multiple brokers (currently NJ, Zerodha,
Groww). Two screens — **Import Trades** (`TradeImportView`, Alt+T) and
**Classify Trades** (`TradeClassifyView`, Alt+C — see *Auto-classify*) — with
import/list/delete/restore in `commands/trades.rs` and review in
`commands/trade_classify.rs`. Nothing is persisted until `confirm_trade_import`.

> **Corporate actions come from the market-data API, not from files**
> (2026-10-06 — see *Corporate actions module*). The trade import takes
> contract notes only (plain buy/sell lines); no corporate action, IPO or
> off-market transfer is imported from a file. Corporate-action trade groups
> are created by the Corporate Actions screen (`source_kind = corporateAction`)
> and render through the bonus / split / demerger / merger / rights renderers
> below (a buyback is a plain sell). Old report-imported CA groups (non-bonus)
> still show **CA — pending** (they have no input screen). History:
> `docs/corporate-actions.md`. **IPOs are entered by hand** on Corporate Actions →
> *IPO allotments* (the API has no IPO data) — see *IPO allotments* below.

The central concept is the **trade group**: trades whose charges are
aggregated and therefore cannot be stored apart; each group is one future
voucher (one set of charges per group). A contract note = one group (its
trades share the note's net charges).

### 1. Preview — `import_trade_files(paths)`

- **Flow** (`commands/trades.rs`): multi-file select of **contract notes only**
  (`pdf`/`xml`/`xlsx`/`xls`/`csv`/`md`, `trades::CONTRACT_NOTE_EXTENSIONS`) →
  per file: read + SHA-256 → deterministic parse → **`reconcile::check`** → if
  any issue (or the parse failed), the **Claude Code fallback** → re-check →
  **duplicate detection** → preview. While this runs the screen is a **centered
  spinner on a blank screen**, fed by `trade-import-progress` events
  (`TradeImportProgress`: file i of n · stage reading / converting / parsing /
  aiFix / checking; `onTradeImportProgress` in `ipc.ts`). Detection by shape:
  `.xml` must be a `<contract_note>` export; `.pdf` is converted to Markdown
  (see below) and parsed by `contract_md`; `.md` is parsed by `contract_md`
  directly; workbooks/CSVs must carry a "CONTRACT NOTE" banner
  (`contract_sheet`) — anything else (a transaction report) is **rejected**.
  A file that fails never fails the batch: it comes back with an `error`.
- **Reconciliation** (`trades::reconcile`, format-independent, every parser +
  the fallback): broker, investor, contract number, trade date (not future),
  ≥1 trade; every line a plain **buy/sell** (anything else — a corporate action,
  IPO, off-market — is an issue), symbol, positive qty/rate/amount, ISIN shape;
  `qty × rate ≈ amount` (± qty/2 + 2 paise — a 2-dp WAP); Σsells − Σbuys vs the
  printed **pay-in/pay-out obligation** (`ParsedTradeGroup.obligation`, ±₹1);
  obligation − Σcharges vs the printed **net** (±5 paise; without an obligation,
  trades − charges vs net ±₹1); a missing net is an issue; parser warnings (a
  skipped sheet …) are issues too. `Issue.figures` marks arithmetic ones.
- **Claude Code fallback** (`trades::ai_fix`): the file goes to the Claude Code
  CLI in print mode — `claude -p --output-format json --allowedTools
  Read,Glob,Grep --disallowedTools Bash,Edit,Write,…` with the **prompt on
  stdin** (no quoting/length limits; safe for a Windows `.cmd` shim, retried as
  `{cmd}.cmd` on NotFound; Settings shows the resolved command line and a
  **Test Claude Code** button — `check_trade_tool`, see the PDF converter
  below) — run in a fresh **isolated temp folder**
  (`%TEMP%/tally-bridge-ai/<hash>-…`, removed afterwards) holding only
  `contract-note.<ext>` (the original), the parser's artifacts (`docling.md`,
  `pdf-text.txt`, `sheets.tsv` — Claude can't open xlsx), `extracted.json` (the
  parse, in the answer schema) and `issues.txt`. The answer (JSON in the
  envelope's `result`, fences tolerated; rupees, charges positive = cost,
  obligation/net positive = receivable) maps back to a `ParsedTradeFile` and is
  **re-reconciled — never trusted on its own**: still failing ⇒ the file can't
  be imported; `isContractNote: false` ⇒ rejected. 8-minute timeout. Command =
  setting `trades.aiFixCommand` (default `claude`, **Settings → Trade import —
  Claude Code fallback**; empty disables it — such files then can't import).
  Verified end-to-end against the real CLI (`real_cli_when_available` test,
  env `TRADE_AI_SAMPLE`).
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
  either can cover the other's gaps. Never guessed: anything still missing is a
  reconciliation issue → the Claude Code fallback reads it off the document.
- Per trade: symbol + ISIN, buy/sell (`corporateAction` lines exist only on
  groups imported before the rebuild), whole-unit qty, **rate** (usually the WAP) in **1e-4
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
  casing. `trade_charges.amount` has no non-negative `CHECK` (an early schema had
  one, assuming the same wrong always-positive convention). The tight obligation − charges vs
  net check (see *Reconciliation*) is what catches a mis-parsed charge — e.g. a
  charge parsed with the wrong sign, or a scrambled "Settlement Number" row
  misread as a bogus charge (its label-only detection scans the whole row, not
  just the first cell, for documents where docling reorders that row's cells).
- **Broker** is normalized to a slug (`broker_slug`; the fallback's broker
  name too) — part of every trade's identity key; an unidentified broker is a
  reconciliation issue.
- **Duplicates** (`db::trades::find_duplicates`, against **still-active
  groups only — a soft-deleted group never blocks a re-import**): the file's
  **SHA-256**, the **contract number** per broker (`norm_contract_no`,
  whitespace-free lowercase), and each trade's `dedupe_key` =
  `broker|demat|share(ISIN, else symbol)|date|investor` (a key may repeat
  *within* one file — several same-day orders — so only other imports count).
  Two files of the same selection that duplicate each other are flagged
  `inBatch` (only removable). A `TradeDuplicate` lists the reasons + the
  earlier groups (and `pushed` — a duplicate of anything already pushed to
  Tally can't be overwritten).
- **No assignment at import.** Company, ledgers, godown and stock items are
  left blank by the preview — the old name heuristics (investor → company,
  broker → party ledger, "Shares"/"ETF", charge keyword → expense ledger, broker
  → godown, symbol → stock item) silently mis-assigned overlapping partial
  matches and were removed. Assignment is the learner's job on **Classify
  Trades** (Alt+C); `trades::matching` now only keeps `fy_tokens`, `is_etf` and
  `charge_keywords` (used by the learner's adapter and the renderer).
- **The preview takes no input** (`TradeImportView`): a card per file —
  format, broker, status pill (Ready / Can't import / Duplicate / Overwrites
  earlier, + "corrected by Claude Code" with its note and the original issues)
  and its contract notes (contract no · date · investor · demat · buy/sell
  totals · charges · net) each followed by its trades (security · side · qty ·
  rate · amount) — and **✕ Remove** per file. The **parsed files stay
  server-side** (`AppState::pending_trade_files`, keyed by hash, replaced per
  preview). **Import is blocked** until every file that can't be imported is
  removed and every duplicate is **removed or overwritten**: Overwrite asks for
  a required reason (prompt) and then a **critical** red confirm.
- The PDF converter command is configured in **Settings →
  Trade import — PDF converter** (`trades::convert::CONVERTER_COMMAND_KEY` /
  `CONVERTER_ARGS_KEY`). It **defaults to docling out of the box**
  (`DEFAULT_CONVERTER_COMMAND`/`_ARGS` = `docling` + `{input} --output
  {output}`, mirrored by the Settings UI prefill) when the setting was never
  written; an explicit empty command (the user clearing it) still disables PDF
  import — xml/xlsx notes always work. Both tool sections show the **fully
  resolved command line** as typed (placeholders filled with the staged temp
  paths, `trades::tool_check::command_line` — the converter's arguments come
  from the same `convert::build_args` an import uses) with where it resolves
  on PATH, and a **Test converter** / **Test Claude Code** button
  (`check_trade_tool(tool, command, args, run)`) that runs the command with
  `--version` only (no file, 60 s timeout) → found / version / error.

- **Mailed contract notes** (Sources link paired): Import trades lists the
  contract notes Sources collected from the mail (`sources_contract_queue`,
  `MailedContractNotes.tsx`; locked ones wait for their password, one not
  downloaded yet shows why). **Preview** / **Preview all** runs
  `import_trade_files(paths: [], sourcesIds)` — the stored bytes go through
  exactly the same parse, reconciliation, fallback and duplicate checks as a
  picked file (`TradeImportFile.sources_doc_id` marks them). A note leaves the
  queue while an import of its bytes (file hash = SHA-256 of the served file)
  has a group that isn't deleted — imported here or by hand — and comes back
  if they are all deleted / overwritten; **Dismiss…** needs a reason.

### 2. Confirm — `confirm_trade_import({files: [{fileHash, overwriteReason}]})`

Imports exactly the previewed (server-side) parses — nothing comes back from
the frontend but the hashes and overwrite reasons. Pre-flight re-verifies
everything before writing: each file importable, no in-batch duplicates, and
every DB duplicate has a reason and nothing pushed. `db::trades::save_file`
(`NewTradeFile`, one transaction per file) re-detects duplicates again,
soft-deletes the overwritten groups ("Overwritten by re-import of X: reason"),
releases a reused file hash on the old `trade_imports` row (renamed
`{hash}~superseded~{id}`, kept for audit), records `override_comment` /
`ai_corrected`, refuses any non buy/sell line, stores the
original document (`trade_import_sources`) and assigns nothing. The result
carries the new `importIds`; the app then **opens Classify Trades filtered to
them** (`import:<id>` clauses — `tradeFilter`'s hidden `import` field, chip
"imported file #N"; `App.openImportedTrades` remounts the view with
`initialItems`).

### 3. Review — Classify Trades

Review happens on **Classify Trades** (Alt+C; see *Auto-classify (assignment
learner)*). It keeps the **Classify Bank-style query bar** (`TradeQueryBar` +
`tradeFilter.ts` + `tradeSavedQueries.ts` — a trade-group parallel of the Day
Book's `QueryBar`/`filterQuery`/`savedQueries`, reusing its generic clause type
and pure date/period helpers): typed chips over the loaded groups, applied
**client-side** by `applyTradeFilter(groups, items, statusOf)`. Fields —
`company` / `investor` / `broker` (substring, autocompleted), `status` (the
auto-classify + review status — toAssign / toReview / reviewed / unclassified /
pushed / deleted — from `tradeReviewItems`, via `tradeStatus(g, item)`),
`kind` (buy / sell / bonus / demerger / split / rightIssue / corporateAction /
caPending), `source` (contractNote / report), and `date` / `period` (`on …` /
`between …` via the reused `DateFilterPanel`, plus thisFY / prevFY / thisMonth
/ lastMonth / today). Bare-word smart terms resolve to clauses (`to assign`,
`to review`, `reviewed`, `sell`, `bonus`, `pushed`, a company name, `this
financial year`, …); `-field:value` negates. Soft-deleted groups are hidden
unless a `status:deleted` chip asks for them (no show-deleted toggle). ⭐
starred + 🕘 recent queries persist in `settings` (`trades.starredQueries` /
`trades.recentQueries`).
`delete_trade_group` (comment required) / `restore_trade_group` follow the
app-wide soft-delete rule (Classify Trades: **Delete…** prompts for the reason;
a deleted group shows **Restore**). Status pill: the auto-classify + review status
(**the old ready / needs-ledgers status was removed**) — new · to assign · to
review · reviewed · Voucher #… · deleted — plus a separate **CA — pending**
marker for a corporate action the renderer can't yet handle (not bonus, not
demerger, not split, not rights issue). **No batch allocation is
done here**; bonus, demerger, split and rights issue render, other corporate actions are
pending by design.

### Push Trades to Tally (screen **Alt+U**, `TradeVouchersView`)

A dedicated push screen for the trade module (separate from the bank
**Push to Tally**), driven by `commands/trade_vouchers.rs` (`trade_push_overview
(overrides)`, `push_trade_vouchers(company, overrides)`, the holdings-report
commands and `set_trade_instrument_class`). Grouped **by company**, with **two
tabs** and a **per-company confirm**. Rebuilt 2026-10-17 around these rules:

- **Accurate FIFO by full replay** (`trades::holdings::fifo_allocate`, see
  *Batches*). The replay starts at `D` = the earliest **pending** group's date:
  Tally's batch snapshot is fetched **as of `D`** (the opening of `D` = every
  voucher before it, ours and the user's), then **every** active group dated
  on/after `D` — already-pushed ones too (`db::trades::groups_for_replay`) — is
  replayed in date order. So a missing earlier trade imported late re-orders the
  consumption of everything after it.
- **Re-booking**: each pushed group in the window is re-rendered against the
  replay; its **fingerprint** (SHA-256 of a *GUID-canonical* render —
  `canonical_group` swaps every master name for its GUID, so a rename alone never
  counts) is compared with the one stored when it was booked
  (`trade_booked_vouchers`; groups pushed before that table fall back to their
  last successful XML in `trade_voucher_log`). A difference **re-books** it: the
  same stable REMOTEID is posted again with `ACTION="Create"`, which Tally
  applies as an ALTER (**verified live 2026-10-17**: the response reports
  `ALTERED 1`, the voucher keeps its master id, no duplicate). The confirm
  dialog names the re-book count. (Tally exports its own GUID-style REMOTEID,
  not ours — don't look a voucher up by our REMOTEID in an export.)
- **Holdings gate** (qty only): the user uploads **holdings reports** —
  xlsx/xls/csv/tsv/txt, several at once (`upload_trade_holdings_reports`),
  stored file-level in `trade_holding_reports`. Brokers differ, so a file is
  parsed broker-agnostically (`trades::holding_report`: header row with a
  quantity column + ISIN / symbol / name; every quantity-like column offered,
  the most total-like preselected and switchable; percentage columns excluded)
  into **sections**, one per investor / account: a **combined** report (NJ's
  "Investor Wise Scrip Summary" — an `Investor Name : X` row opens each block,
  `Sub Total` rows skipped) gives one section per investor; a per-investor
  statement (Groww — `Name` / `Unique Client Code` above the table) gives one
  named, coded section; an identity-less export (Zerodha's `holdings.csv`)
  gives one anonymous section. The **as-of date** is read from the file
  ("As on Date: 17-10-2026", "… as on 16-10-2026") else its file name, else
  assumed today and flagged "date assumed — check it" (`as_of_source` file /
  assumed / user; editable). **Each section is matched to a (company, godown)**
  (`trades::holding_match::choose`, run live in `commands::trade_vouchers::
  resolve_sections` over the godowns of every company with pending groups):
  its **client code** against the godown's groups' `demat` (alphanumerics, or a
  ≥ 6-digit tail — DP id + client id vs client id), else its **investor name**
  against the groups' `investor` (same words, honorifics / initials ignored),
  with the **holdings overlap** (share of the section's rows whose stock and
  quantity the godown's replayed projection agrees with on the report date)
  breaking ties between one investor's godowns at several brokers and being
  the only signal for an anonymous file (≥ 60 % and ≥ 25 points clear). A
  section that names someone no godown knows is **never** assigned by holdings
  alone (it stays unassigned, the overlap only ranks suggestions). The user can
  choose a section's godown or ignore it (`assign_trade_holdings_section` →
  `trade_holding_report_sections`; only decisions are stored, auto matches are
  recomputed). Per godown the **newest** report (as-of date, then upload) wins;
  older sections show *superseded*. Report rows map to stock items by the
  user's mapping, else ISIN, else symbol (both as assigned on the company's
  trade lines), else NSE/BSE ticker (`ca_stock_items`), else equal name;
  unmapped rows are listed for manual mapping. **Every** holding of the
  replayed groups' godowns is compared at the report's as-of close (replayed
  projection vs report). A pending group pushes
  only if every holding it moves is **matched** and it is dated on/before the
  report — or the holding is **overridden** (friction: required multi-line
  reason prompt + red confirm; overrides live on the screen until pushed and are
  re-checked server-side; the reason is appended to
  `trade_groups.push_override_comment` of every group pushed under it and shown
  on the push screen and Classify Trades). The push recomputes the section
  matching itself (never trusting the overview).
- **Partial push**: the push set = verified, renderable pending groups,
  **replayed without the held-back ones** (so nothing pushed ever draws on a
  batch a held-back group would create; a group that goes short without them is
  dropped too). A pushed group needing a re-book that is itself unverified pulls
  back the pending groups that caused it (same holding, dated on/before it);
  one already stale without any pending group is reported, not re-booked.
  New vouchers and re-books post **in date order** and the run **stops at the
  first failure** (later allocations depend on earlier ones); every success is
  acknowledged immediately (`trade_booked_vouchers` row + `trade_voucher_log`;
  a new group's `tally_voucher_id` once all its vouchers land), so a re-run
  resumes. The pure core is `analyse(CompanyData, TallyData, overrides)`.
- **Pre-flight** (`commands::trade_vouchers::preflight`, run on every group in
  the window before anything posts): a group is **blocked** with the reason when
  it is dated before the company's **books-beginning date** (`BOOKSFROM`, read
  with the company list into `LiveCompany.books_from`; `date_problem`) or when a
  stock item it moves (trade lines + a demerger / merger's parent) has
  **Maintain in batches** (`ISBATCHWISEON`) or **Track date of manufacturing**
  (`HASMFGDATE`) off — Tally would silently drop the batch allocations
  (`tally::xml::stock_batch_settings_request`, fetched live each load). A
  setting Tally doesn't send blocks nothing but is named in a warning
  (`unreported_batch_settings`); if the request fails — including a refusal,
  which `masters_reply_error` tells from an empty list — the screen warns that
  it wasn't checked. Both fields and `BOOKSFROM` are **not yet
  verified against a live Tally**. Trade and corporate-action / IPO / off-market
  groups all push through this one path, so they all resolve names via
  `live_masters(ALL)` + `resolve_group` (audit T-20, confirmed 2026-12-23).
- **Consistency check**: replaying only the pushed groups over the snapshot must
  give Tally's current holding (snapshot as of the day after today / the last
  trade); a gap is warned as a stock entry made outside Tally Bridge on/after
  `D`, which the replay can't see.

Tabs:

- **Stock Summary**: per (stock item, godown) of the replayed groups' godowns —
  Tally now · pending ± · projected (at the report date) · report qty · status
  (matched / mismatch / no report / overridden, with **Override…** / ✕) and the
  **holding-period class** select (see *Capital-gains voucher*). Above the
  companies, the global **Holdings reports** panel lists every uploaded file
  (as-of date, qty column, remove) with its sections (investor / code · rows ·
  godown select "Auto — …" / a company · godown with the % of rows that agree
  / Ignore · status assigned-by / unassigned / ignored / superseded + why);
  each company card lists its **Godowns checked** (which file / section covers
  each, unmapped rows to map).
- **Voucher Preview**: each pending group rendered to a structured
  `TradeVoucherPreview` (party/shares/charge lines + batch allocations) flagged
  *will push* / *held back* (with the unmatched holdings) / *blocked*, plus the
  **re-book** cards of pushed groups whose allocation changed; overrides shown.

`vouchers/trade.rs::render_trade_message(group, fifo)` builds one **Journal
voucher** (matches the verified template) from a single intermediate that also
produces the preview (`trade::preview`), so XML and UI never diverge: the
broker ledger is the party side (buys + charges − sells), inventory books
under an **inventory ledger** (buys Dr / sells Cr, one `INVENTORYALLOCATIONS.LIST`
per line), and every inventory line carries a `BATCHALLOCATIONS.LIST`. A stable
`REMOTEID = TALLYBRIDGE-TRADE-{groupId}` makes a re-push ALTER, not duplicate.

**Charges: deductibility + cost-of-acquisition.** A charge can be
**deductible** from capital gains — a **per-kind default** (built-in: all but
STT; overridable in Settings → Trade defaults → *Deductible charges · all companies*,
setting `trades.deductibleDefaults`, applied to every unpushed charge of the
kind) and a **per-charge toggle** in the Expense ledgers list (sets
`trade_charges.deductible_by_user`, so later default changes
skip it) — and each is split across the group's scrips by a per-charge method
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
classified **LTCG** or **STCG** from the batch's acquisition date (the
`YYYYMMDD` prefix of the batch name, else its `MFDON`) vs the trade date by the
**calendar-month holding-period test** (`trades::holding_period::is_long_term`:
long-term iff `acquired + N months < sale date`, month-end clamped — not
`> 365 days`). `N` comes from a per-class rule table keyed by the transfer date:
`equity` (INE…) and `equityFund` 12 months; `nonEquityFund` (gold / silver /
international units) 36 months before 23-Jul-2024, 12 on/after; `specifiedFund`
(Sec 50AA debt units) always short-term when acquired on/after 1-Apr-2023, else
as `nonEquityFund`. The class defaults from ISIN + name (`default_class` — an
`INF…` unit is an equity fund unless its name says liquid/gilt/bond/… or
gold/silver/nasdaq/…) and is overridable per stock item (setting
`trades.instrumentClasses` `{stock item GUID: class}`, Stock Summary select;
`FifoPlan::instrument_class`). Buybacks use the same test. The Shares/ETF ledger is **debited** for the gain-over-cost, the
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
`render_demerger_message`/`build_demerger(group, lots)` over the parent's lots
**as the replay holds them on the demerger date** (`FifoPlan::ca_lots` — Tally's
snapshot lots and lots our own earlier groups created alike; the renderer and
the replay therefore can't disagree). The user supplies, on Review, the
**parent stock item** (whose lots are split) and the **cost %** moving to the
demerged company (stored as `demerger_cost_bps`); the demerged company + total
quantity come from the report line. Like every group, a demerger/split carries a
**godown (demat)** and acts **only on that godown's lots** — a corporate action
reported for one demat never touches another's holding of the same stock. For
**each** of the parent's lots (cost = the snapshot batch's
`OPENINGVALUE`, or the cost the replay carried): the whole lot is **consumed** at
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
stock item, cost %, inventory ledger and held lots are all present.

**Split** groups (every line a SPLIT / consolidation, `is_split_group`) render
via `build_split(group, lots)` (the replay's lots) reusing the demerger's `render_reallocation`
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
ledger) — now assigned by the learner on Classify Trades (or set as routine
ledgers) into `trade_groups.etf_ledger_guid/name`.

**Batches** (`trades::holdings`, the replay): a **buy** creates a new batch
`"{YYYYMMDD} Pur"`, a **bonus** receipt `"{YYYYMMDD} Bonus"`, a **rights issue**
/ **IPO** `"{YYYYMMDD} Right Issue"` / `"… IPO"` (at the subscription /
allotment rate). **Same-day cost suffix**: when one (stock item, godown, date,
kind) receives lots at **more than one cost** — a distinct (group, rate) is a
distinct cost (another contract note carries different charges even at the same
rate) — each gets its own batch with an alphabetic date suffix in first-seen
(group, line) order: `"20261017a Pur"`, `"20261017b Pur"` … (`z` → `aa`), so
Tally never averages their cost; one cost keeps the plain name
(`receipt_batch_names`, read by the renderers via `FifoPlan::receipt_batch`).
Within a date the replay runs **corporate actions first** (they act on the
holding at the close before the ex-date — the corporate actions module's
entitlement rule — so a trade on the ex-date is never re-scaled), then
**receipts**, then **sells** (a same-day buy feeds a same-day sale); ties by
group id, line id. A **sell** depletes lots **FIFO by acquisition date — the
`YYYYMMDD` prefix of the batch name, else `MFDON` — then batch name** (undated
last), so a demerged / split / merged lot (whose `MFDON` is the action date but
whose name keeps the original prefix) keeps its original-procurement FIFO place.
A **demerger / split / merger** consumes **every** lot of the stock held in its
godown at that point of the replay (snapshot lots and our own earlier lots
alike — a buy before the record date is entitled) and re-creates them
(`"{orig} Demerged {parent} {YYYYMMDD}"`, `"{orig} Split {YYYYMMDD}"`,
`"{orig} Merged {old} {YYYYMMDD}"`; `demerge_lots` / `rescale_lots` mirror the
renderers' math); the consumed lots are handed to the renderer
(`FifoPlan::ca_lots`). A sell that outruns the pool marks its group **short**
(blocked, never rendered wrong). The plan also carries the quantity timeline
(`qty_at(item, godown, as_of, include)`, `touched(group)`) behind the Stock
Summary and the holdings gate. The batch snapshot is **fetched live from Tally
on every load and never persisted** (`fetch_stock_holdings_live(live, as_of)` →
`tally/xml.rs::stock_holdings_request` / `parse_stock_holdings`, **verified
against a live Tally on 2026-10-17 (Dummy company)**: a union collection of one
`Batch` collection per stock item (`CHILDOF` the item — without it Tally
returns nothing; chunks of 200 items per request), with `SVFROMDATE` =
`SVTODATE` = the snapshot date; each `<BATCH>` carries `PARENT` (item),
`GODOWNNAME` (a batch name held in two godowns is two rows), `MFDON`, and
`OPENINGBALANCE` / `OPENINGVALUE` = the quantity / cost carried **into** that
day (vouchers dated on it excluded), kept as `StockBatchBalance.qty` /
`.value`. The earlier `StockItem` + `BatchAllocations.*` request only returned
the batches typed into the item *master* as opening balances — never batches
created by vouchers — so it must not come back. The corporate actions module
uses the same fetch for its ex-date holdings).

## Corporate actions module — end-to-end flow

Corporate actions of every security held are fetched from **NSE's public
feed** for every NSE-listed security (`corporate_actions/nse.rs` — no key, no
quota, requests spaced 350 ms) and from the **BharatStock API** only for
**BSE-only** securities (`https://bharatstockapi.com`, header `X-API-Key`;
`corporate_actions/api.rs` — BSE's own endpoints refuse non-browser clients),
turned into **actions** shared across every company/godown that held
the security, completed with the user's inputs on **Corporate Actions**
(Alt+A, `CorporateActionsView`), and booked as ordinary **trade groups**
(`source_kind = corporateAction`) that Push Trades to Tally pushes with the
FIFO / Stock Summary machinery. Commands in `commands/corporate_actions.rs`,
persistence in `db/corporate_actions.rs`.

- **Keys** (BSE-only stocks; `corporate_actions::keys`, setting `corporateActions.apiKeys` = JSON
  array; **Settings → Corporate actions**, `add_ca_api_key`/`remove_ca_api_key`,
  shown masked): several free-tier keys rotate — each request goes on the
  available key with the most requests left; a key is out for the day at 25
  (`ca_api_usage`, per key id = SHA-256 prefix, per **UTC** day) or when the API
  refuses it for quota; an invalid key (401) is skipped. When every key is out
  the fetch stops with that error **on the screen where it was attempted**
  (Import Trades' `CaFetchButton`), keeping what it fetched.
- **Correlation is by exchange ticker, not ISIN** (an ISIN changes on a split /
  consolidation / demerger …). A stock item's **NSE and BSE tickers** live in two
  custom Stock Item fields added by **`tdl/TallyBridgeTickers.txt`** (UDFs
  `TBNSE` / `TBBSE`, read by `tally::xml::stock_tickers_request` /
  `parse_stock_tickers`, written by `alter_stock_tickers_envelope` — verified
  on a live Tally 2026-12-23). A security is keyed `"NSE:SYMBOL"` (else
  `"BSE:SYMBOL"`, `db::corporate_actions::security_key`). Tickers are **never
  inferred from contract notes**: a stock item with both fields blank is
  `missing` (skipped, with name-matched suggestions from the exchanges' lists —
  old items are populated outside the app). A ticker absent
  from today's list is `unlisted` (renamed / merged away — flagged, still used).
  Checks: one stock item per ticker per company (else `duplicate`); the API's
  company name (NSE's security list / feed, or BharatStock's `/v1/stocks/{ticker}
  ?exchange=BSE` for a BSE-only one, which must answer for the same symbol — else
  `mismatch` / `notFound`) vs the Tally name (`names::score` ≥ 0.6, else
  `needsConfirmation` until confirmed on **Stock mapping**). A BSE-only security
  with no BharatStock key configured is skipped (`error`). The user can set tickers there
  (`set_ca_stock_tickers(company, stockItemGuid, …)` → Tally, the item's
  current name re-fetched by GUID, + the list) or click a suggestion. Actions
  are fetched by the resolved symbol + exchange (cached in `ca_stocks`, with the
  listing's current ISIN for display / ETF routing).
- **Fetch** (`fetch_corporate_actions`, `ca-fetch-progress` events): (1) Tally,
  per company (companies are **not** split by financial year): tickers, batch snapshots at the window start / today, stock traded in the
  window → securities **held at any point since the last complete fetch**
  (setting `corporateActions.lastRun`; first run: `corporateActions.initialFrom`,
  default a year back), plus never-fetched securities held since the first-fetch
  date and ones marked "refetch from". (2) Per security: NSE's feed (whole
  history in one call) or, BSE-only, BharatStock (resolve once, page newest
  first, 200/page); check the name; keep actions from the **cursor =
  `ca_stocks.last_ex_date`** (newest ex-date already fetched; `refetch_from`
  overrides). Dividends are skipped; future ex-dates wait; "other" records that
  never change a holding (AGM, interest …) are stored auto-ignored. (3)
  Entitlement per action (`eligibility::entitled`): Tally's batch snapshot **at
  the ex-date** (= the previous day's close — trade-date booking makes that the
  entitled holding in T+1 and T+2) + unpushed earlier trades of that company,
  per godown, for each company holding the security; a holding whose Tally
  quantity changed after the ex-date carries a warning (shown for split /
  demerger / merger). `lastRun` advances only after a complete run.
- **Kinds** (`subject::kind_of`): the API types bonus / split / rights / buyback
  / dividend / other; demerger and merger are read from an "other" subject. The
  kind is user-editable. Inputs (`CaActionInputs`, once per action; ratios read
  "`ratioNew` for every `ratioOld` held", split/merger "every old become new"):
  bonus ratio; split ratio; demerger ratio + cost % (bps) + the demerged
  company's stock item; merger ratio + the merged-into stock item; rights /
  buyback price. Per holding (`CaHoldingInputs`): qty override (bonus/demerger),
  **rights/buyback: subscribed/tendered? (yes/no) → qty, price, ledger**; bonus:
  capital ledger; demerger/merger: a per-company new stock item override.
  **Suggestions** (never applied silently): ratio/price parsed from the subject
  and the API ratio/face value (`subject::suggest`), ledgers used on earlier
  actions of the kind in that company / the demat's broker ledger / capital,
  suspense and bank ledgers, new stock items sharing words with the subject.
- **Create vouchers** (`create_ca_vouchers` → `db::corporate_actions::
  create_groups`): one trade group per ready holding (company · stock item ·
  godown), dated the ex-date, under a per-run `trade_imports` row
  (`corporate-action:{id}:{n}`), shares/ETF/STCG/LTCG/dividend ledgers from the
  company's **default ledgers** (a missing one is listed as a needed input and
  blocks creation; setting a routine ledger later writes it into the company's
  unpushed CA groups too): bonus → `BONUS` line + capital ledger; split →
  `SPLIT` + `split_ratio_*`; demerger → `DEMERGER` line on the new item +
  `parent_stock_item` + `demerger_cost_bps`; **merger** → `MERGER` line on the new
  item + `parent_stock_item` + `split_ratio_*` (rendered by
  `vouchers::trade::build_merger`: every lot of the old stock consumed, the new
  stock received lot by lot at the same cost, `"{orig} Merged {old} {date}"`
  batches, total-based rounding like a split; FIFO `merge_lots`); rights →
  `RIGHTS` + `right_issue_rate` + the paid-from ledger as `suspense_ledger_*`;
  **buyback → a `sell` line labelled `BUYBACK`** (`trades::is_buyback_line`;
  FIFO draws the shares out) rendered by `vouchers::trade::build_buyback` as
  the post-1-Oct-2024 tax treatment: **Dr received-in ledger / Cr dividend income
  ledger** for the consideration (`trade_groups.dividend_ledger_*`, from the routine *Dividend income ledger*), and the shares **out at
  their FIFO cost** (Cr Shares/ETF) against **Dr STCG / LTCG = the cost as a
  capital loss**, per batch by holding period (the calendar-month class test of
  `trades::holding_period`). One
  voucher; no separate CG voucher. Learner kind `buyback` (slots: received-in,
  dividend, STCG/LTCG, …).
  Changing inputs (or ignoring) withdraws unpushed groups (soft-delete, reason
  recorded); a pushed holding is read-only. CA-module groups skip the learner
  (`trades::classify::is_corporate_action_source`; a filled slot counts as
  decided) and are never `caPending`.
- **Push-time mechanics**: a split / demerger / merger acts on the lots the
  push's FIFO replay holds on its ex-date (see *Push Trades to Tally* →
  *Batches*): earlier trades — pushed or not — are replayed before it, and a
  corporate action imported after later trades re-books them.
- **Status** (`CaActionRow.status`): ignored · notHeld · declined (every holder
  said no) · needsInput · ready · created · pushed. Ignore needs a comment.
- **Not done**: cash in lieu of fractional entitlements;
  (push-time ordering is now the trade push's replay).

### IPO allotments (Corporate Actions → *IPO allotments* tab)

The API has no IPO data, so an IPO is entered by hand (`IpoTab.tsx`,
`commands/ipo.rs`, `db/ipo.rs`). The **security** is picked from a backend
typeahead over the same daily NSE/BSE listing index the fetch uses
(`search_ipo_securities` → `ListingIndex::search`: exact ticker / BSE code /
ISIN, then ticker prefix, name prefix, name-word prefixes, substring; NSE+BSE
of one ISIN merged into a `ListedSecurity`) — a just-listed company appears
once it's in `EQUITY_L` or has traded on BSE. **FPOs** and **OFSs** are
entered here too, exactly like an IPO (no separate kind — the per-company
stock-item choice below covers the difference), so the duplicate check is per
ISIN · company · demat · **date** (a later offer of the same security books on
its own date). Then **one row per company ·
demat**: godown, allotment date (not future), shares, price, **paid-from
ledger** (unfiltered, like a rights issue's; suggestions = earlier IPO, then
rights, ledgers). The **stock item is chosen once per company** (required,
any offer kind — `CreateIpoArgs.stock_choices`, `db::ipo::resolve_stock_item`):
an existing item, or **create new**. `ipo_draft` pre-selects the item the
company already has for the share — by its **ticker** (`ca_stock_items`
nse/bse) else the **same name**, re-reading the company's items live when the
cache has no match — (a pre-IPO off-market holding), else "create new" (a new
listing, a first FPO / OFS investment); the user can change either.
`create_ipo` settles every company's choice before touching Tally (a gone
GUID, or a new name an existing item has, is refused), then creates the new
items (house-style name, editable; `stock_items::default_stock_group`; both
tickers). `db::ipo::validate` runs before Tally is
touched (each company · demat once; no live IPO group of that ISIN there on that date — delete
it to re-enter; the routine Shares/ETF ledger set). Each allotment = one trade
group, `source_kind = 'ipo'`, broker `ipo`, one `corporateAction` line labelled
`IPO` (`trades::is_ipo_line`), under one `trade_imports` row `ipo:{ISIN}:{n}`.
It **books exactly like a rights issue** (`vouchers::trade::build_right_issue`,
`is_ipo_group`): the price in `right_issue_rate`, the paid-from ledger in
`suspense_ledger_*`, Shares/ETF Dr into a `"{YYYYMMDD} IPO"` batch, ledger Cr.
FIFO / Stock Summary / entitlements treat it as a receipt
(`is_priced_receipt_line`); the learner skips it (`is_corporate_action_source`);
Classify Trades filters `kind:ipo` / `source:ipo`. Booked allotments are listed
on the tab (delete with a reason until pushed).

### Off-market trades & gifts (Corporate Actions → *Off-market & gifts* tab)

Shares that moved without a contract note, entered by hand (`OffMarketTab.tsx`,
`commands/offmarket.rs`, `db/offmarket.rs`): company · demat · date ·
counterparty (`trade_groups.counterparty`, migration `0005`) · reference
(DIS / slip no., kept as `contract_no`) · narration (blank = generated) and a
ledger the user picks (suggestions = earlier entries). Default Shares / ETF
(+ STCG / LTCG and the capitalise-deductible ledger on an off-market sale) come
from Settings → Trade defaults; the learner skips these groups
(`is_corporate_action_source`: sources `offMarket` / `gift`).

- **Off-market trade** (`source_kind = 'offMarket'`, broker `offmarket`): plain
  buy / sell lines (stock item from the company's Shares / ETF items; symbol /
  ISIN from Stock mapping) + optional charges (kind, label, amount, expense
  ledger), the party ledger = the ledger it was paid from / received in. Books
  **exactly like a contract note** (FIFO, deductible charges into cost, a CG
  voucher on a sale).
- **Gift given** (`source_kind = 'gift'`, one `sell` line labelled `GIFT`,
  `trades::is_gift_out_line`): FIFO draws the shares out; `build_gift_out`
  books gift ledger (`suspense_ledger_*`) Dr / Shares Cr at the drawn batches'
  cost — **no CG voucher** (a gift isn't a transfer).
- **Gift received** (one `corporateAction` line labelled `GIFT` per donor lot,
  `is_gift_in_line`; `trade_ref` = the donor's batch `"{YYYYMMDD} {Pur|Bonus…}"`,
  `amount` = the lot's cost): each lot received at the donor's cost into
  `"{donor batch} {YYYYMMDD} Gift"` (`trades::gift_batch_name`, MFDON = gift
  date — the donor's acquisition date leads the name, so FIFO place and holding
  period carry over); Shares Dr / gift ledger Cr. Zero-cost lots carry no
  rate / amount; a wholly zero-cost gift gets the ±1-paise pair on the gift
  ledger. Both shapes mirror the user's own Tally gift vouchers.
- Classify Trades: kinds `giftIn` / `giftOut`, sources `offMarket` / `gift`; a
  gift's ledger is the `suspenseLedger` slot. Gifts received count toward
  corporate-action entitlements.

### Creating stock items

Stock items can be created in Tally from any stock-item picker — the
`Combobox`'s `onCreate` row "＋ Create stock item…" (Classify Trades' edit mode,
the Corporate Actions demerger/merger pickers) — and from a **"＋ Create stock
item" pill** on a Classify Trades stock-item slot the classifier couldn't match
closely (no value, not auto, best suggestion < 0.6). `CreateStockItemModal`
loads `stock_item_draft` (`commands/stock_items.rs`): name in the house style
("… Limited" → "… Ltd.", all-caps BSE names title-cased — `house_name`), stock
group (`Shares`, `ETF` for an `INF…` ISIN / ETF name, from the company's own
groups via `tally::xml::stock_groups_request`), NSE / BSE tickers and ISIN from
the exchanges' lists — by the trade line's ISIN, else its symbol, else the name —
and warns when an item of that name exists. `create_stock_item` refuses a
duplicate name, requires a ticker, posts `tally::xml::create_stock_item_envelope`
— **the exact shape of the user's existing Shares/ETF items, taken from a live
Tally export** (Nos, batch-wise + `HASMFGDATE`, Avg. Cost / Avg. Price, GST
"Applicable", goods) plus the `TBNSE` / `TBBSE` UDFs — then re-reads the stock
items (refreshing the picker cache) and confirms the item exists. Tickers are
**only** entered this way (or by hand / an agent for older items); nothing is
inferred from contract notes.

## Auto-classify (assignment learner)

Heuristic name matching mis-assigned ledgers when partial matches overlapped
(e.g. "(Trading) STT" vs "(MF) STT", two NJ broker ledgers). The **assignment
learner** (`learn/`) replaces guessing with a reviewable, learning classifier;
the **Classify Trades** screen (Alt+C) is its review UI. Import assigns nothing
(see *No assignment at import*); classification runs on stored groups when the
screen opens (never-classified groups) or on ↻ Re-classify. Push is **not yet
wired** to it (planned once it proves itself).

- **Slots** (`trades::classify::slots`): per group — company, broker / shares /
  ETF / capital / STCG / LTCG / suspense ledgers (only those the group's kind
  needs, mirroring `isReady`), godown, one expense ledger per charge, one stock
  item per line. Each slot carries context features (action/group kind, broker,
  demat, investor, charge kind + label, ISIN/symbol/security name, exchange),
  name keywords (+ field hints, e.g. `charge_keywords`, FY tokens for company)
  and **required phrases** (a candidate must contain a whole phrase to
  name-match — "transaction charge" doesn't admit "Bank Charges").
- **Decision** (`learn::knn::classify`): score = kNN vote (k nearest remembered
  decisions, `weight × similarity²`) + idf-weighted name cosine. Auto-assign
  only if score ≥ 0.6, lead over runner-up ≥ 0.25, leader/(leader+runner-up) ≥
  0.6, no net-negative history, **and** (history support or name match ≥ 0.75).
  Otherwise nothing is assigned and the top 5 come back as chips. Tuned against
  live ledgers: clear names auto-assign; overlaps abstain.
- **GUIDs**: labels are Tally GUIDs (rename-proof). **Verified live: every
  master GUID is `{company GUID}-{master id}`**, so a GUID never matches across
  companies — an example from another company transfers **by name** at a 0.6
  discount (`name_transfer`).
- **Default ledgers** (UI name; internally still "routine" —
  `trades::classify::ROUTINE_FIELDS`, setting
  `trades.routineLedgers` = `{company: {field: {id, name}}}`): Shares, ETF,
  STCG, LTCG, the **ledger to capitalise deductible expenses** and the
  **dividend income ledger** (buybacks) are set once
  per company (**Settings → Trade defaults**, `features/trades/
  TradeDefaultsSection.tsx`, or ★ on a Classify Trades row) via
  `set_trade_routine_ledger`, which re-applies to the company's
  unpushed groups. Classify Trades shows only the defaults the selected group
  used, read-only, in a collapsed *Used defaults* panel (slot badge "default"). A routine slot takes the standard at classification time
  (state `routine`, never queued, no learning) unless the user already reviewed
  that slot; clearing a routine returns the field to normal classification.
- **Capitalise-deductible ledger**: on a **sell** group the `capital_ledger_*`
  column is the *ledger to capitalise deductible expenses* — an intermediate
  ledger the CG voucher credits for the deductible charges (not the capital
  account directly). It is its own learner field (`deductibleCapLedger`); a
  **bonus** group's `capital_ledger_*` stays the investor's capital ledger
  (field `capitalLedger`, ±1-paise balancing pair).
- **Group status** (`trades::classify::group_status` → `TradeReviewItem`,
  the single trade-group status app-wide): `deleted` · `pushed` ·
  `unclassified` (no verdicts yet) · `toAssign` (some slot has **no value** —
  the classifier wasn't definitive, choose from chips) · `toReview` (values
  awaiting review: auto / disagreement / unverified) · `reviewed`. Each item
  carries `toReview` / `toAssign` counts (routine and reviewed slots excluded)
  and `caPending` (any corporate action but a bonus — parked). `slot_pending` mirrors the frontend's `slotPending`.
- **Verdicts** (`learn_assignments`, per entity + slot): `auto` (classifier
  filled an empty slot), `suggested` (undecided — chips), `conflict` (confident
  verdict disagrees with the stored value — **never overwritten**; also shown
  when a value was changed elsewhere after an auto-assignment), `reviewed`
  (human decided — never touched by a re-run), `routine` (company standard).
  `classify_trade_groups(ids?,
  rerun)` classifies never-classified groups (or re-decides non-reviewed slots).
- **Learning** (`record_trade_decisions` → `db::learn::record`): Accept
  (auto kept) +1, chip click +1, manual pick +1, override of an auto value +1.5
  for the chosen and −1 for the rejected. Rewards accumulate per (context,
  master) in one row, clamped to [−3, 5]. Clearing a slot drops its verdict so
  it is re-proposed. Each reviewed slot stores the context + rewards it applied
  (`learn_assignments.context/rewards`,) so **un-review**
  (`unreview_trade_slots`, ↺ per row / "Un-review all") reverses them exactly
  (`db::learn::record_delta`), drops the verdict and re-classifies the slot. A company change clears the group's ledgers/godown and
  re-classifies.
- **Screen** (`TradeClassifyView`, reusable `components/ReviewLayout`,
  `SlotReview`, `SuggestionChips`, `SourceViewer`): **three resizable columns**
  (draggable splitters; widths + source collapse remembered in browser storage,
  key `classifyTrades.layout`) — list (`TradeQueryBar` + saved queries, see
  *3. Review*; opens on `status:toAssign` + `status:toReview`; each list
  item tagged **"x to review · y to assign"**) · selected group's slots
  (routine ones hidden into the collapsed panel; **expense ledgers last, in
  their own collapsed "Expense ledgers" list** with an "✓ Accept n" for all
  acceptable charges — navigation and auto-advance reach them after the main
  rows, opening the list) + trades + charges · **source document** column
  (`TradeSourcePanel`: PDF via blob iframe — CSP allows `frame-src blob:`;
  XML/CSV as text; workbooks not previewable; older imports can **attach** the
  byte-identical file), collapsible and **⧉ pop-out** into its own window
  (`SourceWindow`: `index.html?view=source&group=N` in a `WebviewWindow`
  labelled `source-*` — capability `core:webview:allow-create-webview-window`,
  windows `main` + `source-*`; `main.tsx` renders the source-only root for that
  query). **Review is per row**: ✓ (or Enter on the focused row) accepts that
  slot only and moves to the next pending row, then to the next group;
  Shift+Enter / "Accept all" takes every acceptable row (a `conflict` row
  always needs a chip — "Keep …" or the alternative). Keys: ↑/↓ row, PgUp/PgDn
  (j/k, Ctrl+↑/↓) group, 1–9 chip on the focused row, U un-review, E edit,
  Esc cancel. **Focus**: the highlight follows real DOM focus — slot rows and
  list items are focusable (one roving tab stop each; CSS `:focus-within`), so
  nothing stays lit once focus moves (e.g. to the query bar); the open group
  keeps only a faint edge mark. In the list ↑/↓ moves groups and Enter enters
  the group's first pending row. **Narration** is an inline field under the
  header, auto-filled (`trades::classify::default_narration`: "Contract
  No.X: Buy 50 SBIN, Sell 10 ITC", else the trade date) at classification and
  used by the voucher renderer whenever the stored narration is blank; ↺
  restores it; an advanced edit regenerates an auto narration. **Delete… /
  Restore** live in the action bar. **Edit** = assignments only; **Advanced edit…** (critical warning
  + required reason, `save_trade_advanced_edit` → `trade_edit_log`) edits trade
  date, investor, demat, contract no, net obligation, lines and charges;
  identity keys are re-derived and a clash with another import is refused; the
  group is re-classified.
- **Reused for bank entries** by Classify Bank (`daybook::classify`, see
  *Classify Bank (bank auto-classifier)*): same engine, store, chips, slot rows
  and layout.

## Mobile sync (Settings-adjacent: **Alt+M Devices**)

The txnTracker Android app pushes its transactions to the desktop over the LAN;
wire contract in `docs/mobile-protocol/PROTOCOL.md`. Pieces: `sync/` (daemon),
`db/mobile.rs` (devices, pairing tokens, `mobile_txns`, account bindings),
`mobile/` (pure rules; `mobile::pairing` = LAN address filter + QR payload/SVG),
`commands/mobile.rs` + `features/mobile/DevicesView.tsx`.

- **Daemon**: an HTTPS listener (self-signed cert pinned by the phone, port
  47563 + up to 10 fallbacks) started at launch whenever `sync_identity.json`
  exists, and by the first pairing; it runs locked or unlocked. The identity file
  (beside `vault.json`) holds the cert + key, the device allowlist and the spool
  **public** key, so the daemon needs no database key. While locked, pushes are
  sealed into a **spool** (X25519 to the DB-held private key) and replayed on
  unlock (`sync::install_connection`). mDNS advertises `_tallybridge._tcp`.
- **Sources** (`facts.source`): `sms`, `manual` and `mail` (a bank's payment
  alert mail read for the phone; `facts.mail` = sender, subject, receivedAt,
  optional messageId / body ≤ 4,096 chars, kept inside `mobile_txns.facts`).
  The hello response lists them (`txnSources`) — an older desktop refuses the
  whole page on an unknown source, so the phone sends `mail` only when listed.
  A mail row matches and waits for the statement exactly like an SMS row; on one
  device an SMS row and a mail row for the same payment are duplicates
  (`mobile::dedupe`, the fallback when the phone didn't fold them; a source
  change is a matcher-facts change).
- **Input fields** (hello `inputFields`, today `["people", "place", "parts"]`): the optional
  Input fields this desktop reads; a phone sends one only when listed (an older
  desktop would drop it silently). `input.people` = who it was with
  (`with[]` name + optional family company GUID, `for` ride / split / other;
  `with: []` = "Just me"): checked by `mobile::people::clean_people` in
  `process_txn` (a bad value is dropped, the row kept, logged without names),
  stored under `metadata.mobile.people` only when confirmed (a company not in
  Bridge = a name only), shown on the Daybook row (`ExpenseEnrichment.people`)
  and source column (`MobileDetail.people`), and a **local learner input only**
  (`ppl=` / `pfor=` features; no proposal, no narration field, never in logs or
  usage statistics). `input.place` = the family place it was for (`id`,
  `revision`, `name` ≤ 60 chars, `noSplits`; never an address): checked by
  `mobile::place::clean_place` (dropped the same way, logged without the
  name); per id the highest revision's name is kept in `mobile_places`
  (migration `0009`; a newer name relabels unpushed entries); stored under
  `metadata.mobile.place` when confirmed, shown on the Daybook row
  (`ExpenseEnrichment.place`) and source column (`MobileDetail.place`), and a
  local learner input by id only (`plc=` / `pns=`). `input.parts` = a payment
  borne by two sides (two `{amountPaise, category name, onBehalfOf}` adding up
  to it): checked by `mobile::parts::clean_parts` (dropped the same way),
  stored under `metadata.mobile.parts` when confirmed, and the only thing that
  ever *proposes* a split: the Daybook's type row suggests "Change to Split"
  (`classify::direct_split`) and accepting opens the split editor filled in
  from `BankEntryReview.split_proposal`. See
  `docs/daybook-classifier.md` for what a future AI may see.
- **Pairing** (`mobile_pair_start(company GUID, label)`): ensures the
  identity, creates a one-time 5-minute token (only its SHA-256 stored) and
  returns the PROTOCOL §2.1 QR payload (every non-loopback, non-link-local IPv4
  address) + a server-rendered SVG. The modal polls `mobile_pair_status(pairingId
  = token hash)` every 2 s (pending / paired / expired). A device's person *is* its company: the add-on
  card holder check uses the company name + the add-on ledger name.
- **Revoke** (`mobile_revoke_device`, reason required, stored in
  `devices.revoked_comment`) rewrites the allowlist at once. The device table
  shows per-device counts by `mobile_txns.status` (pending / unbound / unmatched
  / tied).
- **Work list**: unbound accounts (stored phone proposals whose tail didn't match
  the proposed ledger, plus tails with `unbound` transactions) are bound to one of
  the company's bank / bank-OD / add-on-card ledgers (`mobile_bind_account`,
  validated server-side) — which moves its transactions to `pending`.
- **Matching** (`db/mobile_match.rs`, over the pure `mobile::{matching, dedupe,
  enrich, binding}` + `expense::routing`): `run_matching(scope)` — scope = uuids |
  ledger + date range | account — runs inside the page's transaction at the end of
  every pushed / spooled `/v1/txns` page, after `bind_account`, and at the end of
  `confirm_import` (statement period ± 3 days; failures are logged, never fail the
  caller). Per eligible row (unbound / pending / ambiguous / unmatched /
  duplicate): auto-bind when `rank_ledgers` has exactly one hit (never over a
  removed binding or a phone proposal) in the device's company, else (no hit
  there) exactly one in another company, on its account number with the
  bank's name in the ledger name (never a name-only fit) — a joint account is a ledger only in
  its primary holder's company (`auto_ledger`; the Devices work list offers
  every company's ledgers) —, route add-on cards to the parent ledger
  (holder check = the name of the company the add-on ledger is in + the add-on ledger, `expense::routing::holder_check`), dedupe across devices
  (arrival order = rowid, but a confirmed row comes before every unconfirmed
  one: a later confirmed copy displaces the standing unconfirmed one,
  `fold_into` — a joint account's manager answers after another holder's quiet
  backup arrived; a copy linked to a pushed entry is never displaced), load **free** candidates in SQL
  (`store::entries_for_match(.., MatchFor::Mobile)`: not deleted / pushed /
  mirror, no non-mobile `metadata.expense`, side not already linked; a merged
  contra offers both sides), `match_txn` → `matched` (+ enrichment of confirmed
  input onto `metadata.expense`/`metadata.mobile`, `applied_rev`), `ambiguous`
  (tie), `pending` or `unmatched` (statement coverage ≥ 3 days past). A row in
  another currency (`mobile::matching::fx_tiers`) is matched to the INR line on
  the same side from 1 day before to 5 after: the narration printing the code +
  foreign amount (`foreignAmount`), else the one line within −3 %/+6 % of the
  phone's reference-rate estimate `facts.fx` (`fxBand`); none once the statement
  covers the 5 days → `unmatched` `foreignCurrency`. A changed row gets a new `seq`. A later rev: matcher facts
  changed → release (strip enrichment) then re-match; input only → re-sync
  enrichment (un-confirmed removes it, link stays); notExpense / deleted → release,
  `ignored`. Re-classifying after enrichment is implemented
  (`db::mobile_match::reclassify_after_enrichment`, see *Classify Bank*): inside
  `run_matching` the enriched entry ids are collected and classified **once** at the
  end of the outermost run (one `classify_entries` call, one shared `Cache`).
  The row's `match_ledger_guid` (the parent card for an add-on) survives a newer
  rev that keeps its link; the push lock and `Change.locked` are partner-aware
  (`store::entry_push_locked`), and `mark_voucher_pushed` stamps a seq on the
  linked txns (`db::mobile::touch_linked`) so `locked` reaches the phones.
- **Lifecycle** (hooks inside `store.rs` transactions): soft delete / void →
  linked txns back to `pending` (`awaitingStatement` / `voided`, enrichment
  removed); contra merge → links follow the superseded entry to the survivor
  (unenriched when the survivor already carries another txn's); unmerge releases
  the survivor's txns matched through the revived entry's ledger and re-matches
  them (they re-link to the revived entry); restore / statement import re-match the
  ledger over the date range padded by `CANDIDATE_DAYS` (7).
- **Match work list** (Bank › Phone transactions, moved out of Settings
  2026-11-18): tied matches (pick one of the candidate entries)
  and unmatched / foreign-currency rows (link by hand from the free entries of that
  ledger ±7 days, or **Dismiss…** with a required comment → `ignored`, reason
  `dismissed`, `dismissed_comment`) — `mobile_match_work_list`,
  `mobile_txn_candidates`, `mobile_link_manual`, `mobile_dismiss_txn`.

## Companies (setup step + Settings → Companies)

Tally Bridge does **not** take every company open in Tally (extra companies are
often open). After the first unlock with no companies, `App` shows
`CompanySetupView`: `company_choices` reads the companies open in Tally
(launching it if needed) and the user ticks which belong to Bridge (the
Tally address / port can be changed right there — the shared
`TallyConnectionSection`, also Settings → Tally connection — and saving
re-reads the list) →
`set_bridge_companies` (replaces the whole set; at least one). From then on
only those are fetched / offered anywhere (`fetch_companies` returns just them —
empty means "not set up"; corporate actions, intercompany scans, group roles,
mobile pairing and reference data all read `read_companies`). **Settings →
Companies** (`CompaniesSection`) adds more (open companies not yet in Bridge)
or removes one (danger confirm; its data stays, hidden; the last one can't be
removed).

**Tally status** (`tally_status(launch)` → `TallyStatus { state ready |
launched | unreachable, message, openCompanies, missing }`, never an error for a
Tally problem): `lib/tallyStatusMonitor.ts` runs it with `launch: true` once
after unlock (starts Tally if it isn't running — see *Tally client retries*),
then with `launch: false` every 2 min and on window focus (a background check
never reopens a Tally the user closed). Alert strips under the title bar:
Tally unavailable (message + Start Tally / Retry), **"Open X and Y in Tally"**
for Bridge companies not loaded in Tally (Re-check / Dismiss until the set
changes, plus a title-bar badge), and an info strip when we started Tally.

## Intercompany accounts (Settings → Intercompany Accounts)

A link pairs company A's Family-Loan / Add-on-Card ledger for B with B's ledger
for A (`intercompany_links`; saving writes the `LINKEDCOMPANY`/`LINKEDLEDGER`
UDFs to both ledgers). It can also pair two ordinary **income / expense heads**
(kind `incomeExpense`, Settings' "Expense ↔ income" switch) — e.g. pocket money,
booked as an expense by the parent's company and as income by the child's. Such
a head has no group role; being on a link makes it a pair ledger:
`db::cache::mark_linked_heads` (run at the end of every `reclassify` and after a
link is saved / deleted / scanned) sets its `link_group = 'incomeExpense'`, so it
books fund transfers and cross-postings like a family loan and is no longer an
external head. The scan pairs UDFs by `intercompany::link_kind` (a group kind,
else any non-bank, non-cash ledger = income / expense; kinds never mix); an
income / expense link can't be removed while unpushed transfers book through it
(`db::intercompany::unpushed_pair_uses`). The TDL shows the link fields on
Profit & Loss ledgers too (`$IsRevenue:Group:$Parent` — verified on a live
Tally 2026-12-23). Commands in `commands/intercompany.rs`; the frontend
driver is `src/lib/intercompanyMonitor.ts` (started by `App` on unlock).

- **First-run scan** (`scan_intercompany_links`, no arguments): fetches every
  company's ledgers live and records each reciprocal UDF pair not yet tracked,
  across **all** company combinations. Runs automatically on unlock while the
  setting `intercompany.scannedAt` is absent — written only by a scan that
  reached Tally for every company, so a partial (offline) scan retries next
  unlock. Settings → "Scan all companies for links" re-runs it on demand.
- **Balance check** (`check_intercompany_balances`): re-fetches the linked
  companies' ledgers live (cached balances + a warning when Tally is down)
  and compares each pair's closing balances. A gap the app's pending
  (unpushed) entries would close is `pendingPush`, not a mismatch. The report
  is stored in `intercompany.lastBalanceCheck` (`last_intercompany_balance_check`)
  so an alert survives restart.
- **Monitoring**: checked on unlock, every 15 min (`CHECK_INTERVAL_MS`),
  after every bank push and link change (`requestIntercompanyCheck`). A
  mismatch shows a red title-bar badge and an alert strip under the title bar
  (Review → Settings; Dismiss hides it until the set of mismatches changes).
  Deliberately **not** a modal — the dialog service shows one dialog at a
  time and a background alert would clobber the user's open prompt.
- Balances are Tally's ledger `CLOSINGBALANCE` without a date range — each
  company's current period end; companies on different periods can differ.
- **Add-on card parent** (`tdl/LedgerMappingUDFs.tdl` adds the
  `PARENTCARDLEDGER` UDF beside LINKEDCOMPANY / LINKEDLEDGER): an add-on card
  link has a second row in Settings — which side holds the add-on card (the
  **child**) and the **parent card ledger** (a bank / card ledger of the other
  company). `set_addon_parent_card(link, child_company, parent_card_guid)`
  stores it on the link (`child_company`, `parent_card_guid/name`) and writes
  the child ledger's PARENTCARDLEDGER UDF (the other side's is cleared; best
  effort like the link UDFs). The UDF is read with the ledgers
  (`tally_ledgers.parent_card_ledger_guid`) and adopted into links on a scan
  (`db::intercompany::adopt_parent_cards`). Used by the expense import's
  add-on matching. Verified on a live Tally 2026-12-23.

## Group roles (Settings → Tally groups)

Which Tally groups are banks, overdrafts, cash, family loans, add-on cards,
brokers, investment (Shares/ETF) ledgers, capital, capital-gains, dividend and
trade-charge ledgers — and which **stock groups** hold Shares vs ETFs — is a
**setting**, not hard-coded (`group_roles`, `commands/group_roles.rs`:
`get_group_roles(refresh)` / `set_group_roles(roles)`; UI
`features/settings/GroupRolesSection.tsx`). A role is a list of group names; a
group covers its **subgroups** (the cached `tally_groups` tree, fetched with
the ledgers / stock items or by "↻ Refresh groups from Tally" — verified on a
live Tally 2026-12-23; the masters' own parent groups are offered too).

- **Unset roles**: the banking roles (bank / bankOd / cash / familyLoan /
  addonCard) fall back to the old name guesses, so nothing changes until they
  are configured (Settings shows what the guess picks + "Use these"); every
  other role filters nothing.
- **Derived flags**: `db::cache::reclassify` writes each cached ledger's
  `is_bank` (bank ∪ bankOd) / `is_od` / `is_cash` / `link_group` / `roles` and
  each stock item's `roles`; everything downstream (statement import's
  bank picker + OD negation, Classify Bank's ledger options and `ledger:`
  grouping, cash contra, intercompany links, expense home accounts, voucher
  type) reads those flags.
- **Pickers** narrow to a field's roles: lists carry `activeRoles`, items
  carry `roles`, `lib/groupRoles.ts::filterByRoles` (mirror of
  `group_roles::filter_by_roles`) — an inactive role, or a filter that would
  leave nothing, offers everything; an already-set value outside the filter
  stays shown. Classify Trades slots carry `ReviewSlot.roles`
  (`trades::classify::slot_roles`: broker → broker (buyback: broker ∪ bank),
  Shares/ETF ledger → investment, capital → capital, STCG/LTCG →
  capitalGains, dividend → dividend, charges → tradeExpense, stock item →
  shares or etf by the line's ISIN; the capitalise-deductible ledger, suspense
  and godown are unfiltered) — the **learner's candidates are filtered the
  same way** (`commands/trade_classify::Masters::candidates`). Routine ledgers
  use `routine_roles`; Corporate Actions' bonus capital / buyback received-in
  pickers and new-stock-item pickers (shares ∪ etf) too. New stock items
  default to the first configured Shares / ETF group (`stock_item_draft`).
- **Corporate actions** consider only Shares / ETF stock items once either
  role is set: the fetch skips the rest (`db::corporate_actions::
  non_share_items`) and the Stock mapping list hides them (`mappings` joins
  `tally_stock_items.roles`; an item Tally no longer has still shows).

## Reports (Reports › Trial balance, **Alt+Y**, Ctrl+3)

Read-only (`features/reports/ReportsView.tsx` + pure `reportMath.ts`;
commands `commands/reports.rs`: `report_trial_balance({company, from, to})`,
`report_ledger_vouchers(company, ledgerGuid, from, to)`,
`report_unpushed_span(company)`, `save_report_csv(path, contents)` — `.csv`
only). Nothing writes to Tally or changes an entry. One company, a period
(this / last month, this / last FY, the **unpushed period** = first..last
unpushed entry date, or custom), a **basis** (B): *Tally + not pushed*
(default) / *Tally only* / *Not pushed only*, and the unpushed entries **All**
or **Reviewed only** (V, what the next push would send). Views: **By group**
(Group Summary — groups → sub-groups → ledgers, breadcrumb, Enter / Esc) and
**All ledgers**; a ledger opens **Ledger Vouchers** (Tally's voucher lines +
the unpushed lines with their status, running balance); Enter on an unpushed
line opens the Daybook on its date · amount · company. Columns: opening ·
debit · credit · net · closing (Dr / Cr), the not-pushed part shown under the
debit / credit ("incl. ₹x not pushed"). CSV export of the current view.

- **Tally side** (per load, live): `resolve_company` (books-from), ledgers
  **as of `from − 1`** (balance-sheet openings, the verified as-of read; a
  date before the books begin uses the ledger masters' `OPENINGBALANCE`
  instead — `commands::reports::ledgers_at`), as of `to` (self-check) and as
  of `year_start − 1` (early self-check), account groups with Tally's
  **IsRevenue** (`group_natures_request`; decides income / expense heads,
  falling back to the primary group's name), and the **vouchers** from the
  year start to `to` (`tally::xml::vouchers_request` — a `Voucher`
  collection with `AllLedgerEntries` / `LedgerEntries` plus the invoice-mode
  `AllInventoryEntries` / `InventoryEntries` › `AccountingAllocations`, no
  filter formula, dates filtered in Rust; cancelled / optional vouchers
  dropped; an unreadable amount counted in `unread_lines` —
  `parse_vouchers`). Period Dr / Cr come from those vouchers by ledger name,
  gross (a ledger on both sides of a voucher shows in both columns, as
  Tally's own Trial Balance does); an income / expense head's opening = its vouchers from
  the year start to `from − 1`. Warnings: a balance-sheet ledger whose as-of
  closing ≠ opening + Dr − Cr, or whose `from − 1` balance ≠ the
  `year_start − 1` one + the vouchers in between (vouchers before the period
  missing), vouchers that don't net to zero (`reports::unbalanced`), Tally
  sending no IsRevenue, and the whole company's Dr ≠ Cr / openings ≠ 0 (on
  every view). An empty ledger / group list is an error. Tally down ⇒ only
  the unpushed side, grouped by the cached masters, with a warning. A push
  that finishes while the report reads (an unpushed id gone afterwards,
  `db::reports::unpushed_ids`) re-reads once, then warns.
  **Verified on a live Tally ERP 9 (Dummy company) 2026-12-27**: last FY and
  this FY match Tally's own Trial Balance line for line, IsRevenue on groups,
  master openings at the books' start, and a pushed earlier-year expense
  moving from the *earlier years* row into Tally's Profit & Loss A/c. Live
  quirks handled: a master's NAME attribute (not LANGUAGENAME.LIST) is the
  name vouchers use; an accounting-view journal repeats its stock line under
  ALLINVENTORYENTRIES (counted only when ISINVOICE is Yes); Dr / Cr are
  gross; Profit & Loss A/c's as-of balance adds the year's profit and stock
  valuation, so it opens at the year start and is no self-check. **Not
  shown**: Tally's stock valuation line ("Opening Stock" and its P&L part,
  phase 2); invoice-mode vouchers are still only fixture-tested.
- **Unpushed side** (`db::reports::unpushed_postings`): every active entry of
  the company with no `tally_voucher_id` (pushed ones are already in Tally's
  vouchers — never counted twice), dated ≤ `to`; both sides as postings, a
  split = the bank side in full + a line per split line (negative lines on
  the bank's side), an empty open side → the **Not classified** pseudo-ledger
  (`__unclassified__`) so the report still balances; before `from` it moves
  the opening (an income / expense head only within the year; an earlier
  year's goes to the **Profit & Loss A/c (not pushed, earlier years)** row,
  `__earlier_pl__`, so the openings still net to zero). Reviewed =
  not in `db::daybook::unreviewed`. Unpushed **trade groups** are only
  counted on the strip (phase 2: stock summary + trades via the FIFO replay).

## Domain conventions

- **Money is integer paise** (`i64`), never floats. Parsed amount: positive =
  credit (deposit), negative = debit (withdrawal). Convert to decimal strings
  only at the Tally XML boundary.
- **Tally entity identity — everything by GUID; names are re-fetched before
  any write.** (A company rename once broke every ledger link, so this is a
  hard rule.)
  - **Stored**: every `company` column / setting key / IPC `company` argument
    is the **company GUID** (`TallyCompany.guid`); ledgers, stock items and
    godowns are stored by `*_guid`. A name stored beside a GUID is a **display
    label only** — `db::cache::refresh_display_names` rewrites them from the
    cache after every master fetch — and is never a key, a join or a match
    target. A slot with no GUID is *unassigned* (the learner never matches a
    current value by name).
  - **Written**: Tally's XML API addresses everything by *name*, so every write
    re-fetches names live by GUID first — `TallyClient::resolve_company` /
    `live_masters`. Bank push (`push_vouchers`) renders each entry with live
    ledger names; trade push / preview work on a **name-resolved copy** of each
    group (`commands::trade_vouchers::resolve_group`), which is also how the
    live batch holdings name stock items/godowns, so FIFO matching survives
    renames; a GUID gone from Tally blocks that group/entry with a clear
    reason. Ticker edits, intercompany UDF writes and stock-item creation
    resolve the same way. The intercompany UDFs (`LINKEDCOMPANY` /
    `LINKEDLEDGER`) store the counterpart's **GUIDs**.
  - **Cache**: masters are cached by GUID (`tally_companies` upserted, never
    wiped; ledgers/stock items/godowns replaced per company GUID) with a TTL
    (`db::cache::DEFAULT_TTL_SECS`, 24h), refreshed on demand, and served stale
    (with a warning) when Tally is unreachable. Every dropdown has a refresh
    affordance (Ctrl+R / ↻). An **empty** stock-item / godown list from Tally
    is never shown as a bare "no items": Tally's own refusal (`<LINEERROR>` /
    `<RESPONSE>`, or a non-Tally reply — `tally::xml::masters_reply_error`) is
    an error, and a well-formed empty list comes back with a warning (a
    company may really have none) that the picker shows as its empty text
    (`lib/masterLists.ts`); it never overwrites a non-empty cached list.
  - **UI**: show a stored company with `companyName(guid)` / `useCompanyNames`
    (`src/lib/companies.ts`, fed by every company list the backend returns);
    company pickers are valued by GUID; the Classify Bank / trade `company:` filters
    take the GUID (a typed current name also matches).
  - **By design still by name**: group roles (`masters.groupRoles` — group
    *names* shared across companies; a renamed group drops its role until
    re-picked) and a corporate action's action-level *new stock item* (one
    action spans companies; matched per company at creation, then stored by
    GUID — a holding can pin its own by GUID).
- **Double entry in `ledger_entries`** (by GUID): a statement Cr (deposit)
  puts the bank ledger on the **debit** side; a Dr (withdrawal) on the
  **credit** side. `amount` is always positive (direction carried by which
  side holds the bank ledger). The open (counterpart) side stays NULL until
  it is classified (Classify Bank proposes it, or the user sets it there).
  `status` is `incomplete`
  until both sides set, then `valid`. The open side can also be **cleared back
  to NULL** (`clear_counterpart` / `clearEntryCounterpart`), not only re-edited.
- **Narration defaults to blank; the original is preserved.** At import the
  editable `narration` is stored as `""`; the parser's particulars are kept
  read-only in `metadata.statementNarration` (and the full row in
  `metadata.raw` against `statements.raw_headers`). Classify Bank shows the
  original in the entry header and the source column, and free-text search matches **both**
  narration and the preserved original. Contra/transfer re-detection also falls
  back to the preserved original.
- **Bank side is locked** (`debit_locked`/`credit_locked`) — the side
  representing the imported account can't be edited. A merged contra locks
  **both** sides (narration stays editable).
- **Idempotency** (`dedupe_key`): a usable transaction reference **plus the
  signed amount** (`{bank_guid}|R|{reference}|{amount}` — a charge, GST or
  reversal line often repeats the parent's UTR and is *not* a duplicate),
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
  entry) = all ledgers − (bank/bank-OD ∪ cash ∪ Family Loans ∪ Add-on
  Cards), i.e. `!isBank && !isCash && linkGroup === null`:
  - *normal* — narration + one external ledger on the open side.
  - *contra* (same-company account-to-account) — narration only; both bank
    sides lock via a merge. A **cash contra** is the special case where the
    counterpart is a **Cash-in-Hand** ledger (a bank↔cash withdrawal/deposit):
    there is no opposite statement to merge, so it is detected at import from
    narration keywords (ATM/WD/WDL/NWD/withdrawal/deposit/cash — `ingest::cash`)
    against the company's cash ledger and tagged `contra_status=potential` (a
    *potential contra*). Confirming it on Classify Bank (the opposite row's
    "Confirm" chip, `store::confirm_cash_contra`) shifts it to
    `contra_status=cash` (a confirmed cash contra). Unlike a bank↔bank contra
    the **cash side never locks** — it is the entry's cash-ledger row (the
    company's Cash-in-Hand ledgers), proposed as "the only option" when there
    is exactly one. An *undetected* cash transaction is converted with Change
    type → Cash contra (`store::convert_to_cash_contra`), which skips the
    potential stage and goes straight to `cash`. "Convert to regular"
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
  from `transfer_candidates` (same |amount|, ≤ 2 days apart for a manual link, + opposite direction; contra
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
  and its generated mirror. Converting to regular drops the
  mirror and reopens the source.
- **Potential transfers are disabled**: an entry with `contra_status` /
  `fund_transfer_status` = `potential` rejects open-side classification
  (`set_counterpart` guard) until its opposite is linked or it is converted to
  a normal transaction — surfaced on Classify Bank as the entry's "opposite"
  row (or a type change back to normal).
- **Transaction references are intrinsic, not statement-relative.** Anything
  that points at another transaction (contra/fund-transfer partner, a
  duplicate's original, the drawer) is shown as an `EntryRef` — account +
  masked tail + amount + direction + date (`components/TxnRef.tsx`,
  `store::entry_ref`). The DB id is carried only for navigation; the
  statement→transaction link is purely for backtracking.
- **Cross-company mirrors**: schema only (`is_mirror`, `mirror_source_id`) —
  no logic/UI yet.
- **Suggestions are reviewable.** Assignments come from the assignment learner
  (`learn/`): it auto-fills only when confident, and every auto value stays
  `toReview` until a human accepts it (see *Auto-classify*; bank entries:
  *Classify Bank*, where only fully reviewed entries push).
- Statement imports dedupe whole files on SHA-256 (`statements.file_hash`).
  A wrong import (wrong account / wrong file) is undone with **Void whole
  statement…** (Classify Bank's action bar → `void_statement`, reason + red
  confirm): every entry
  is soft-deleted with the reason after its links are undone (a merged contra
  unmerged — the other side revives as a potential —, a fund-transfer link
  unlinked, a cross-posting mirror dropped), the statement is marked `voided`
  and its hash renamed `{hash}~voided~{id}` so the file can be re-imported,
  and it drops out of coverage. Refused if any entry (or a linked partner) is
  pushed.
- **Pushed entries are read-only in the backend**, not just the UI: every
  `store.rs` mutator calls `ensure_not_pushed` (the entry *and* its
  contra / transfer / cross-posting partner); bulk delete / narration skip
  pushed rows; an expense report only records `metadata.expense` on a pushed
  entry. A pushed entry is never a transfer-matching candidate (an import
  auto-merge would otherwise supersede a voucher already in Tally).
- Every Tally push is logged in `voucher_log` (request + response XML). A
  voucher response counts as success only with `CREATED + ALTERED ≥ 1`, no
  `EXCEPTIONS` and recognisable import counters (`parse_voucher_response`) —
  `IGNORED 1` or a non-Tally reply is a failure, never stamped pushed.
- **Tally client retries**: only a failed *connection* (the request never
  left) goes through `TallyClient::ensure_running`, then retries once; a
  timeout after sending is reported, never re-sent (re-pushing is the safe
  recovery — the stable REMOTEID ALTERs). `ensure_running` (serialised by a
  launch lock, so a burst launches once): `probe()` — a GET that must return
  Tally's own "Server is Running" reply (another program on the port is
  `Foreign`, an accepted-but-silent connection `Busy`, nothing `Down`); on a
  **local** endpoint a `Down` Tally is launched (TallyPrime, else ERP 9, if
  found) unless its process is already running (`tasklist` on Windows — then
  it's waited for, never launched twice), polling every second up to 60 s
  (20 s for an already-starting one). Every failure is a user-facing message
  (open Tally / check F1 › Settings › Connectivity / fix the port).

## Data schema

A baseline migration, `db/sql/0001_schema.sql`, plus `0002_learn_origin.sql`
(seed vs user learner examples) and `0003_addon_parent_card.sql`
(`tally_ledgers.parent_card_ledger_guid`; `intercompany_links.child_company /
parent_card_guid / parent_card_name`), `0004_mobile_sync.sql` (mobile sync: devices, pairing tokens, `mobile_txns`, account bindings) and `0005_trade_counterparty.sql` (`trade_groups.counterparty`), `0006_entry_splits.sql` and `0007_statement_gap_confirmations.sql` (gaps confirmed to have had no transactions), `0008_split_negative_lines.sql` and `0009_mobile_places.sql` (the phones' named places, newest name per id), `0010_card_fee_links.sql` (card fee lines → their purchase), `0012_card_refund_links.sql` (card refunds → their purchase) (applied by `db/migrations.rs`). The history was flattened on 2026-10-15 (and again on
2026-10-17, folding in the trade-push tables, then statement voiding and the
holdings-report sections) while still building v0 (all data was test data,
wiped). From the first real release on migrations are **forward-only — never
edit a shipped file, append a new one**.

**Identity rule (see *Tally entity identity* under Domain conventions):**
every `company` column holds the **company GUID**; ledgers / stock items /
godowns are referenced by `*_guid`; a name column beside a GUID is a display
label refreshed by `db::cache::refresh_display_names` and never a key.

- **`tally_companies`** `(guid PK, name, in_bridge, fetched_at)` — **only the
  companies the user chose for Tally Bridge** (see *Companies*), never every
  company open in Tally. A Tally refresh only renames existing rows by GUID
  (`cache::upsert_companies` never inserts); `cache::set_bridge_companies`
  replaces the set. A removed company keeps its row with `in_bridge = 0` (its
  data keeps a name) and drops out of `read_companies` / every picker.
- **`tally_ledgers`** `(guid PK, company, name, parent, is_bank, is_od,
  is_cash, link_group, roles, bank_account_no, opening_balance,
  closing_balance, linked_company_guid, linked_ledger_guid, fetched_at)` —
  `is_bank` / `is_od` / `is_cash` / `link_group` / `roles` are **derived** from
  the group roles by `db::cache::reclassify` (on every upsert, group refresh,
  settings save and DB open) — never trust the parsed values;
  `bank_account_no` from `<BANKDETAILS>` (may be masked); balances in paise
  (Tally's sign — negative = debit/asset); `linked_*_guid` are the intercompany
  UDFs as read from Tally.
- **`tally_groups`** `(company, kind 'ledger'|'stock', name, parent,
  fetched_at, PK(company, kind, name))` — each company's group tree, refreshed
  with the ledgers / stock items (and from Settings → Tally groups), so a role
  picked at a group covers its subgroups.
- **`tally_stock_items`** `(guid PK, company, name, parent, roles, fetched_at)`
  / **`tally_godowns`** `(guid PK, company, name, fetched_at)` — masters for the
  trade module's pickers (a master Tally sends without a GUID is skipped).
- **`statements`** `(id PK, file_name, file_hash UNIQUE, company,
  bank_ledger_guid, entity, entity_verified, imported_at, from_date, to_date,
  opening_balance, closing_balance, total_debits, total_credits, debit_count,
  credit_count, overridden, override_comment, raw_headers, voided,
  voided_comment, voided_at)` — one per import; `from_date`/`to_date` = the
  declared period widened to the kept rows; a voided statement keeps its row
  (hash renamed `{hash}~voided~{id}`).
  `raw_headers` is the JSON array of parsed column headers, zipped with each
  entry's `metadata.raw` for the expanded row and @mention fields.
- **`ledger_entries`** `(id PK, statement_id→statements, entry_date,
  debit_ledger_guid, credit_ledger_guid, debit_ledger_name,
  credit_ledger_name, debit_locked, credit_locked, amount≥0, narration,
  running_balance, status, txn_ref, occurrence_index, dedupe_key, deleted,
  deleted_comment, deleted_at, overridden, override_comment, contra_status,
  contra_partner_id, fund_transfer_status, fund_transfer_partner_id,
  cross_post_status, cross_post_partner_id, is_mirror, mirror_source_id,
  tally_voucher_id, metadata JSON, created_at)` — a generated mirror is
  `is_mirror=1` + `mirror_source_id`/`cross_post_partner_id`, dedupe_key
  `XPOST|{sourceId}`, hung off a synthetic `'__generated__:{company GUID}'`
  statement. Indexes on statement, status, contra_status, cross_post_status,
  dedupe_key, both ledger GUIDs, and the partial-unique
  `idx_entries_dedupe_active`. `metadata` JSON holds `{ raw: [...],
  statementNarration (preserved original; `narration` itself defaults blank),
  reference,
  transferDetection: {kind, counterpartGuid, counterpartLedger,
  counterpartCompany, clearedByUser}, cardHolder, cardHolderCard }` (card
  statements' primary / add-on holder name and add-on card number —
  `LedgerEntryRow.card_holder`; the `addon:` filter, the expense import's
  add-on check and the classifier's holder input read it, older imports fall
  back to the raw column), plus `expense: {category, tags,
  comment, source, fileHash, fileName, columns:[{key,value}…]}` once an expense
  report enriches the entry. The expanded-row detail is fetched on demand via
  `entry_detail` (raw columns kept off the grid payload).
- **`transfer_signatures`** `(id PK, entry_id→ledger_entries, company,
  own_guid, counterpart_guid, counterpart_company, entry_date, amount,
  direction, kind, created_at)` — a potential contra/fund transfer whose
  opposite side is not yet imported leaves one here; a later import matches it
  by `(counterpart_guid = own account, entry_date, amount, inverted
  direction)`. Removed on match/merge/link/clear/delete.
- **`intercompany_links`** `(id PK, company_a, ledger_a_guid, ledger_a_name,
  group_kind_a, company_b, ledger_b_guid, ledger_b_name, group_kind_b,
  synced_to_tally, created_at)` — a Family-Loan / Add-on / income-expense
  (`familyLoan | addonCard | incomeExpense`) pair across two companies (each
  ledger on at most one link).
- **`expense_imports`** `(id PK, file_name, file_hash UNIQUE, company,
  imported_at, matched_count)` — audit/idempotency guard for applied expense
  reports. The enrichment itself lives on the affected `ledger_entries`;
  unmatched expense rows are not persisted.
- **`trade_imports`** `(id PK, file_name, file_hash UNIQUE, broker,
  imported_at, group_count, override_comment, ai_corrected)` — one per
  imported contract-note file (or corporate-action run). Re-importing an
  identical file whose groups are all deleted/overwritten renames the old
  row's hash `{hash}~superseded~{id}`. **`trade_import_sources`** keeps the
  original document (encrypted) for the review screen.
- **`trade_groups`** `(id PK, import_id→trade_imports, broker, investor,
  demat, trade_date, contract_no, source_kind, company, {broker, shares, etf,
  capital, suspense, stcg, ltcg, dividend}_ledger_{guid,name}, godown_guid,
  godown, parent_stock_item_guid, parent_stock_item, demerger_cost_bps,
  split_ratio_from, split_ratio_to, right_issue_rate, net_obligation,
  narration, tally_voucher_id, deleted, deleted_comment, created_at)` — one
  voucher-to-be per group. `shares_*` / `etf_*` are the inventory ledgers
  chosen per trade line by ISIN; `capital_*` is the investor's capital ledger
  (bonus balancing pair) or, on a sell, the ledger to capitalise deductible
  expenses; `parent_stock_item_*` + `demerger_cost_bps` are a demerger's /
  merger's old stock and cost split; `split_ratio_*` a split's / merger's old
  : new ratio; `right_issue_rate` (1e-4 rupees) + `suspense_*` a rights issue's
  price and paid-from ledger; `stcg_*`/`ltcg_*` the CG voucher's income
  ledgers; `dividend_*` a buyback's dividend income ledger. Soft-deleted when
  superseded by a conflicting re-import or deleted on review (comment
  required). `push_override_comment` holds the reason(s) a group was pushed
  past a holdings-report mismatch. **`trade_edit_log`** audits advanced edits
  (before/after JSON).
- **`trade_lines`** `(id PK, group_id→trade_groups, isin, symbol,
  security_name, action, corporate_action, quantity≥0, rate, amount≥0,
  exchange, order_no, trade_ref, stock_item_guid, stock_item, dedupe_key)` —
  `rate` is 1e-4 rupees (4-dp WAP); `stock_item_guid` is the assignment (NULL =
  unassigned; `stock_item` defaults to the symbol as a label); `dedupe_key` =
  broker|demat|share|date|investor is the trade-level idempotency identity
  (indexed, deliberately not unique — lots repeat within a file).
- **`trade_charges`** `(id PK, group_id→trade_groups, kind, name, amount,
  ledger_guid, ledger_name, deductible, deductible_by_user, split_method,
  split_custom)` — one row per levy, each booked to its own expense ledger.
  `amount` is signed (positive = cost, negative = a credit, e.g. a rounding
  reversal; no non-negative `CHECK`). `deductible` (1/0, default STT-off) marks
  a charge deductible from capital gains (`deductible_by_user` = set by hand,
  so per-kind default changes skip it); `split_method`
  (`evenly`/`proportional`/`custom`) + `split_custom` (JSON `{lineId: paise}`)
  say how the charge is attributed across the group's scrips.
- **`voucher_log`** `(id PK, entry_id→ledger_entries, request_xml,
  response_xml, ok, created_at)` / **`trade_voucher_log`** `(…, group_id→
  trade_groups, …)` — push audits. Batch/holding data is never stored (FIFO is
  recomputed live from Tally).
- **`trade_booked_vouchers`** `(group_id, remote_id, fingerprint, xml,
  booked_at, PK(group_id, remote_id))` — what is booked in Tally per pushed
  voucher; `fingerprint` = SHA-256 of the GUID-canonical render, compared on
  every push overview to decide a re-book.
- **`trade_holding_reports`** `(id PK, file_name, file_hash, as_of,
  as_of_source, report JSON (ParsedHoldingReport incl. sections), qty_column,
  mappings JSON {row: [guid, name]}, uploaded_at, active)` — holdings report
  files for the push's quantity gate (a re-upload of the same file replaces it,
  keeping its decisions; removed ones kept inactive).
  **`trade_holding_report_sections`** `(report_id, section, company,
  godown_guid, godown, ignored, PK(report_id, section))` — the user's decision
  per section (absent = matched automatically).
- **`learn_examples`** `(domain, field, company, origin, feature_key, features,
  label_id, label_name, weight, last_outcome, uses, …,
  UNIQUE(domain, field, company, origin, feature_key, label_id))` /
  **`learn_assignments`** `(domain, entity_id, slot, field, label_id,
  label_name, state, confidence, suggestions, reason, context, rewards, …)` —
  the assignment learner; labels are master GUIDs (bank domain: also a type
  id, a narration template id, a value id `stmt` / `n:<text>`), `company` the
  company GUID; `origin` = `user` or `seed:<file hash>` (a seed is replaced /
  removed on its own — `db::learn::record_seed` / `remove_seed`).
- **`ca_stocks`** `(security PK, exchange, symbol, company_name, isin,
  resolved_at, confirmed, last_ex_date, refetch_from, last_fetched_at,
  last_error)` — per-security API identity + fetch cursor (`company_name` is
  the *listed* company's name per the API, not a Tally company).
  **`corporate_actions`** `(id PK, security, isin, symbol, company_name,
  action_type, kind, subject, ex_date, record_date, ratio_from, ratio_to,
  face_value, raw, inputs JSON, ignored, ignore_comment, fetched_at,
  UNIQUE(security, action_type, ex_date, subject))`.
  **`corporate_action_holdings`** `(id PK, action_id, company,
  stock_item_guid, stock_item, godown_guid, godown, eligible_qty, warning,
  participated, inputs JSON, group_id→trade_groups, UNIQUE(action_id, company,
  stock_item_guid, godown_guid))`. **`ca_stock_items`** `(company,
  stock_item_guid PK, stock_item, nse, bse, security, status, detail,
  suggestions JSON)` — the held-stock mapping list. **`ca_api_usage`**
  `(key_id, day PK, count, exhausted)`.
- **`settings`** `(key PK, value)` — JSON settings keyed by company use the
  company GUID (e.g. `trades.routineLedgers`); **`schema_migrations`**
  `(version, …)`.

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
**Import Trades** / **Classify Trades** screens (the independent trade module —
see *Trade module — end-to-end flow*) work end-to-end: multi-file parse of
broker **contract notes** only (`.pdf` via a configured docling converter,
`.xml`/`.xlsx`/`.xls`/`.csv`/`.md`) → reconciled (Claude Code fallback for
failures) + duplicate-checked read-only preview → save → Classify Trades
(filtered to the new imports) → push. Corporate actions, IPO and off-market
transfers are not imported from files; off-market trades and gifts are entered
by hand on Corporate Actions → *Off-market & gifts*. Bank entries are reviewed, edited and corrected on **Classify
Bank** (Alt+B — see *Classify Bank (bank auto-classifier)*), which replaced
the old **Day Book** grid (`ClassifyView`, removed 2026-10-17 once every one
of its features had moved): per-entry review and edit, type conversions
(contra / cash contra / fund transfer / cross-posting / back to regular,
linking a potential's opposite, confirming a cash contra), delete / restore,
**Void whole statement…**, bulk actions over ticked or all matching entries,
and the original statement / expense rows (the linked entry's too) and
override / deletion reasons in the source column.

### Entry query filtering (Classify Bank's list)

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
`is_bank` or `link_group = addonCard`) vs all others — OR **within** a
group, AND **across** them, so `(HDFC or ICICI) and Expenses` means "this bank
side, booked to that head" rather than a flat OR. Soft-deleted rows are hidden unless `includeDeleted`
(the frontend sets it only when a `status:deleted` clause is present — there is
**no** "show deleted" toggle). `store::entry_filter_context` returns the
companies, ledgers, keys and distinct expense values that power autocomplete.

Frontend (shared pieces under `features/bank/`, also reused by Classify
Trades' query bar): `filterQuery.ts` is the **accountant-facing query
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
`get_setting`/`set_setting` commands (`savedQueryStore(prefix)` — Classify
Bank's keys `classifyBank.recentQueries` / `.starredQueries`). When the input is empty the
dropdown lists starred + recent (those that *extend* the current chips ranked
first), so a partial chip combination surfaces the fuller saved query; selecting
one loads it. Each row shows a right-aligned source icon (★ starred / 🕘
history) that becomes an ✕ on hover to remove it from both lists
(`removeSaved`). Pure helpers (`queryKey`, `savedSuggestions`, `savedLabel`) are
I/O-free. The list pages by `PAGE_SIZE` (100, `pagination.ts`), loading the
next page as the list scrolls near its end. **Implicit date default** (`implicitDateDefault`,
applied in `itemsToQuery`, not a visible chip, shown as a "(default)" hint by
the count): an empty query means **last month**; any other filter with no
date/period means **this financial year**; an explicit date/period overrides.
So a large book never loads in full and there's always a date bound. Rows are
returned **oldest-first** (`ORDER BY e.entry_date ASC, e.id`).

Done — voucher generation & push (the **Push to Tally** screen, **Alt+P**):

- **`vouchers::render_tally_message(entry, debit_money, credit_money)`** turns
  a classified entry into a `<TALLYMESSAGE>` voucher. Voucher type comes from
  **both ledgers' group roles** (`tally::xml::voucher_type`, the full
  Cash/Bank/OD/Family-Loan/External matrix): treating *money* = Cash or Bank
  (but **not** OD), money↔money → **Contra**, money on the debit only →
  **Receipt**, money on the credit only → **Payment**, neither → **Journal**.
  So a Bank↔OD transfer is a Receipt/Payment (OD isn't "money"), an
  OD-against-external entry and a cross-posting mirror (loan → external head)
  are Journals. The double entry is already in the row; `tally::xml::
  voucher_message` applies Tally's debit-negative / credit-positive sign
  convention. Each voucher carries a stable `REMOTEID = "TALLYBRIDGE-{id}"` so a
  re-push ALTERs rather than duplicates. Its narration is the user's, else the
  preserved statement narration (`vouchers::push_narration` — a voucher never
  reaches Tally blank; a cross-posting mirror carries its source's original).
- **`push_summary(cutoff?)`** (`commands::vouchers`) drives the home/summary
  page: per bank account it reports statement coverage (interior gaps + short
  coverage vs. the cutoff), a **balance check** — the latest statement's
  closing (`store::statement_closing`: its last row's running balance, read
  from the top when the file lists newest first) vs **Tally after the push** =
  Tally's book balance now + `net_pending` of every unpushed entry (whatever the
  cutoff); before a push the raw balances always differ by exactly the pending
  net, so the column reads "Will match after push" and only a gap that remains
  after the push is a ⚠ (balances re-read live on load and after a push by
  `refresh_push_balances`, else the cache) — and entry readiness counts, plus
  **per-company** readiness (`companies: PushCompanyStatus[]`). Push is
  **hard-gated per company**: a company pushes on its own (`push_vouchers(cutoff,
  company)`) once its in-scope entries are all valid — no incomplete (a
  cross-posting **mirror** whose head was cleared counts, in the cross-posted
  company) or *potential* transfers — **and fully reviewed on Classify Bank**
  (`store::unreviewed_in_scope` → `db::daybook::unreviewed`, counted as
  `to_review` per account / company / total; a mirror follows its source;
  `entries_to_push` also filters them) — so one company's unresolved entries
  never hold back another's; "all companies" needs the global `ready_to_push`.
  **Month-close check** (`store::uncovered_accounts`, pure → `PushSummary.
  uncovered`): every account whose statements don't cover the cutoff — they
  stop before it, or an unconfirmed gap overlaps the cutoff's month — is
  named under the push button and in the push confirmation ("Push before the
  month is closed?"), and `push_vouchers(.., acceptUncovered)` refuses unless
  each such account in scope was accepted. An account whose statements
  stopped over `DORMANT_DAYS` (92) before, with nothing left to push, counts
  as closed and is left out.
- **`push_vouchers(cutoff, company?)`** posts **one voucher per envelope**, in
  **chronological order** (`entries_to_push` = active, unpushed, valid,
  on/before cutoff, ordered by date), and writes the per-entry acknowledgment
  (`tally_voucher_id` + a `voucher_log` row) **immediately after each success**
  — so a crash mid-run never re-creates earlier vouchers and a re-run skips
  what's already pushed. An entry dated before its company's books-beginning
  date (`LiveCompany::date_problem`) fails with that reason and isn't posted. Failures are logged and skipped (per-entry
  `VoucherResult`), not fatal. The confirm step warns the step can't be undone.
  Cross-posting mirror entries are now pushed as Journal vouchers (counted as
  `cross_posting_journals` in the summary).
- **Trade-group push is done** (the **Push Trades to Tally** screen, **Alt+U** —
  see *Push Trades to Tally* under the trade module): per-company Stock Summary +
  Voucher Preview tabs, a full FIFO replay over Tally's batch snapshot (with
  re-booking of pushed vouchers whose allocation changes, a holdings-report
  quantity gate with commented overrides, and partial push of the matched
  groups), per-company confirm posting one Journal voucher per group (a **sell** group
  also posts a second **capital-gains** voucher — deductible charges folded into
  buy cost, per-batch LTCG/STCG on sells). **Bonus** receipts
  push as their zero-cost stock-receipt voucher, **demergers** as their cost-split
  reallocation voucher, **splits** as their quantity reallocation, and **rights
  issues** as their subscription-rate inventory receipt against a suspense ledger
  (now created by the Corporate Actions screen), **mergers** as the old
  holding replaced by the new stock (cost carried), and **buybacks** as dividend
  income with the shares' cost as a capital loss. Other corporate actions (off-market
  transfers / …) still refuse to render.
- **Manual classification is wired** for all four kinds on Classify Bank
  (normal/contra/fund-transfer/cross-posting conversions, pair selection,
  bulk actions). The cross-company mirror columns (`is_mirror`/
  `mirror_source_id`) are used by cross-posting; the *expense/import-time*
  mirror flow remains schema-only.
- Contra / fund transfer **auto-detection** at import (signature lookup +
  auto-merge/link at save) works; manual conversion adds the rest.

### Classify Bank (bank auto-classifier)

Design: `docs/daybook-classifier.md`; the old narration rules engine was
removed in favour of the assignment learner. Screen **Classify Bank** (Alt+B,
`features/bank/ClassifyBankView.tsx`) — the Classify Trades UI and flow over
the imported entries (`ReviewLayout` list · entry · statement-row source; the
entry `QueryBar` + `review:` terms (`REVIEW_TERMS`, applied by the screen —
`bank_review_list(query, statuses, exclude)` runs the entry query then the
status filter; review chips count as a filter for the implicit date window);
⭐ / 🕘 under `classifyBank.*Queries`). Commands in
`commands/bank_classify.rs`; **import is untouched** (statement / expense
import assign nothing — the expense import will become pure matching).


**Two views** (`classifyBank.view`, browser storage): the **grid** (default) —
one compact row per entry: date · **account** (the bank ledger; a transfer
shows its route "HDFC → ICICI") · payee (the cleaned **counterparty**,
`LedgerEntryRow.counterparty` from `daybook::narration::parse` on the
preserved statement narration; the raw narration small underneath) · company ·
signed amount · an **inline ledger picker** for the counterpart / cash ledger
(suggestions first with their %, a pick = a learned decision) · inline
narration · one status word · ✓ (accept what the row shows, then the next
row needing work) or **Open** (a disagreement, a proposed type change, a
waiting transfer, or an empty non-ledger slot). Keys ↑/↓ row, Enter open, A
accept, **Ctrl+A** save + accept the active row (even while typing its
narration or in its ledger picker), L ledger, N narration, Space select; a
click only selects (no double-click open). Rows are tinted + left-striped by
status (`dg-st-<status>`); an auto-filled ledger shows a small ✦ (confidence
+ reason on hover). Messages float as a toast over the grid (`dg-toast`, a
notice fades after 4 s) and the bulk bar sits above the scroller, so neither
moves the table. **Enter / ⋯ opens the entry in a
drawer** over the grid (or **pinned beside** it, `classifyBank.drawerPinned`)
with every row, the type change, ⋯ More (Re-classify, Un-review all, Delete…)
and the statement row / similar decisions in a collapsible section. The
**detail** view is the three-column `ReviewLayout` (which slides the source
column over the entry when the window is too narrow for three columns).
Status tabs (Needs you · Needs ledger · Check · Waiting · Done · Pushed · All,
counts before the status filter) replace the review chips.
**Two-sided transfers fold to one row** (`pairTransfers`, frontend only): a
linked fund transfer whose other side is loaded too, and a potential contra /
fund transfer whose opposite is loaded and proposes it back, show as one row
led by the withdrawal side — route "from → to", both companies, a neutral
"⇄ amount", the more urgent status of the two, and **⇄ 2 entries** to expand
both sides; ✓ accepts both, **Link as contra / fund transfer** picks the
opposite on a potential pair. A decision on one side re-reads the other
(`syncLinked`; a side a contra merge superseded drops out). The drawer header
and the source column name the account (`EntryDetail.account` /
`.statement`: ledger ····tail, company, statement file + period), the linked
entry's too. Bulk actions keep the selection afterwards — only **Accept all**
clears it.
- **Entity** = an imported `ledger_entries` row (`is_mirror = 0`), learner
  domain `daybook`. **Slots** by type (`daybook::classify::slots`): `type`
  (always), then normal → `counterLedger`; cash contra → `cashLedger`; contra
  → none; fund transfer → `transferPair` (our half's ledger GUID names the
  link); cross-posting → `crossPostCompany`, `crossPostPair`, `crossPostHead`
  (the mirror's external head, in the target company); plus `narration`
  always and `opposite` while a contra / fund transfer / cash contra is
  *potential* (chips of `transfer_candidates`, or "confirm" for cash — not
  learned). **Everything is learned, nothing is standard** (no routine
  ledgers); the only fixed logic is feasibility (`feasible_types`: contra needs
  an opposite / named account, cash a cash ledger, fund transfer a linked
  opposite company, cross-posting a link) and opposite matching.
- **Inputs** (`db::daybook::context`, design §3): direction, amount band /
  round, date, the parsed narration (channel, counterparty, VPA, IFSC bank,
  remarks), the card holder (`metadata.cardHolder`, else the raw column), account + kind +
  parent, expense category / tags / comment / columns, import-time transfer
  detection (incl. *cleared by user*), recurrence on the account. Features per
  field in `classify::query`.
- **Type**: decided from history only (`type_config`: name weight 0, score ≥
  1.5 — two consistent decisions — and 75 % share), and only ever
  **proposed** (`conflict` verdict = "Change to X?", naming where it goes —
  "Cross-posting → Company B" from the same decision the change panel makes,
  "Fund transfer → Company B" when there's a single opposite; `proposed_target`). While it agrees it is a
  hidden, *implicit* row confirmed with the entry's last accepted row
  (`confirm_implicit_type`); when it's the only thing left it shows. A change
  goes through `bank_type_options(entry, type, company?, opposite?)` (the new
  type's rows pre-decided, nothing written) and `convert_bank_entry` (the Day
  Book's store conversions — `clear_transfer_tag`, `convert_to_*`,
  `set_transfer_pair`; the type and its values are reviewed and taught by
  that one action). Two links between the same companies are learned
  (`crossPostPair` / `transferPair`); a single possible value is proposed as
  "the only option" (still to accept).
- **Values** the classifier is sure of are **written** into the entry (state
  `auto`, to review — like trades); disagreement with a stored value is a
  `conflict`, never an overwrite. A reviewed value that no longer matches the
  entry (changed elsewhere since) is back to review (`review_slot`).
- **Narration** = learned **templates** (labels = template ids, the segment
  JSON as name; candidates = templates in history rendered for this entry +
  "keep the statement narration" `stmt` + the expense comment); values are
  compared as `stmt` / `n:<text>`. Accepting or typing a narration teaches
  its derived template. Every entry has a narration row to accept.
- **Fund transfers**: the pair and narration decided on one side review the
  other (`mark_reviewed_plain`). **Cross-posting**: the mirror is reviewed
  through its source's rows (a missing mirror head holds back the source too).
- **Status** (`entry_status`): unclassified · potential · toAssign · toReview
  · reviewed · pushed · deleted. **Only `reviewed` entries push.**
- **Starting knowledge**: a seed file produced by a Claude Code CLI agent from
  a live Tally (`docs/daybook-seed.md`; never committed —
  `*daybook-seed*.json` is git-ignored), imported on **Settings → Bank
  classifier — starting knowledge** (`import_daybook_seed` /
  `daybook_seeds` / `remove_daybook_seed`): every GUID checked against the
  masters cache (unknown → skipped with a reason), examples built through the
  same feature adapter at half a decision's reward (`seed::SEED_REWARD`),
  stored under `origin = seed:<hash>`.
- **Bulk** (`bulk_bank_review(entry_ids, action)`, `BankBulkAction`): tick
  entries in the list (checkbox / Space; "select all N matching" →
  `bank_review_ids`) → **Accept all** (per entry what Shift+Enter takes),
  **Set ledger…** (counterpart / cash ledger, per company), **Set
  narration…** (`MentionInput` template incl. the derived `@Counterparty` /
  `@Month` …, rendered per entry; the modal previews it live —
  `bank_narration_preview`: how many entries get one, which merged field is
  empty on how many, a few rendered samples — and an entry whose merged field
  is empty is skipped naming it ("@Payee is empty") unless *Leave an empty
  field blank* is ticked (`blankMissing`); a bulk result that skipped entries
  stays on screen until dismissed, and one that applied nothing shows as an
  error), and under **More…**: **Cross-post…**
  (target company, our half of the link, the head there), **Convert to
  regular**, **↺ Un-review** (every reviewed row of each entry back to
  review, its rewards reversed exactly like the per-row ↺ —
  `bank_classify::unreview_entry`, shared with `unreview_bank_slots`; for an
  older selection, as Ctrl+Z only takes back the latest action),
  **Delete…** (reason) and **Restore**. Every value / type change
  goes through the entry panel's own paths (`record_decisions`, `convert` —
  reviewed and taught); an entry an action doesn't fit is skipped with the
  reason (`BankBulkResult.skipped`). With **exactly two** entries ticked,
  **⇄ Link as transfer…** (`LinkTransferModal` → `link_bank_entries(entry,
  other, pairGuid?)` → `commands::bank_classify::link_entries`) links a pair
  the importer missed (a garbled narration): a **contra** in one company, a
  **fund transfer** across companies (the only intercompany link between
  them, else the user picks one). Only a **perfect opposite** links
  (`store::check_manual_link`: same amount, dated at most `MANUAL_LINK_MAX_DAYS` = 2 apart — a card payment shows up a day late; a contra takes the withdrawal's date — one withdrawal + one
  deposit, two different bank accounts, nothing pushed / split / already
  linked); either side may be normal or still *waiting* (potential — released
  to normal first by `store::release_waiting`). It runs the same
  `convert` as a type change (reviewed + taught). `transfer_candidates` (the
  Change type / opposite-row chips) uses the same 2-day window (nearest
  first), offers waiting opposites too and never an entry in the same account.
  The importer's automatic pairing still needs the same date.
- **Phone inputs** (mobile sync; `metadata.mobile` beside `metadata.expense`
  with `source: "mobile"`): **every Kharcha field is a classifier input**
  (`db::daybook::context` → `Context.given_name` / `on_behalf_of` +
  `Context.mobile: MobileContext`, the rest read from the linked
  `mobile_txns` row by `metadata.mobile.uuid`): category / tags / notes (as
  `metadata.expense`), given name, on behalf of, the SMS **merchant key**
  (`mk=`), SMS counterparty (`smscp~`) and channel (`smsch=`), the user's
  **kind** (`mkind=`: expense / income / ownTransfer / cashWithdrawal /
  notMine), **receipt type** + **settlement reason** (`rt=` / `sr=`, money
  received), and time of day / weekend (`tod=` / `wkend=`, IST). Weights per
  field are in `classify::query`; the SMS reference (a UTR) is noise and the
  amount / direction / date duplicate the statement's. On top of the
  full-context kNN, **facets** (`learn::Facet`, `classify::facets`) give a
  strong single input its own vote from its past mappings — the smoothed
  share `weight × vote / (mass + 1)` of decisions that input alone matches
  (≥ 0.7 cosine on its sub-vector; `scope` keys like the direction must
  agree): ledger rows weigh the **category** 1.2, merchant 1.0, payee 0.9,
  UPI handle 0.8, counterparty 0.6, tags 0.4 (all scoped to the direction);
  the type row **on behalf of** 1.2 and the phone kind 0.8; the cross-posted
  company **on behalf of** 1.5 (+ holder, tags …); the linked pair on behalf
  of 0.8. **Who paid** (`MobileContext.payer` = the sending phone's company,
  `mobile_txns.company`; `Context::paid_by_other` when it isn't the entry's
  company — an add-on holder's spend booked on the primary card, in the
  primary holder's company) is the exact feature `payer=` and a facet on the
  type row (1.0), the cross-posted company (1.2) and the linked pair (0.8):
  learned only, so an add-on line is never proposed for cross-posting just
  for being one — two past cross-postings of that payer's spends make the
  third a "Change to Cross-posting → …" proposal. A facet counts as history support for auto-assign and its reason
  ("category “Food” → this in 3 of 3 past decisions", `Scored.facet_basis`)
  shows on the slot. `onBehalfOf` (another company) also raises a **direct
  proposal** (`classify::direct_cross_post`): on a normal entry whose company
  is linked to that company, the `type` row is a `conflict` "Change to
  Cross-posting → Company B" at once (and `crossPostCompany` pre-picks it);
  `onBehalfOf` = the entry's **own** company is a deliberate "not a
  cross-posting" (`obo=self` feature, and a history-based cross-posting
  proposal is withdrawn to a chip); kind **cashWithdrawal** proposes **Cash
  contra** directly (`classify::direct_cash_contra`). Proposals are never
  applied except through `convert_bank_entry` on accept. The given name is
  also a name keyword (as are the merchant key and SMS counterparty) and the
  **`@Payee`** template field (without one, `@Payee` is the payee read from
  the bank narration — the grid's Payee column); `@Merchant` (SMS counterparty) and
  `@Received` ("Settlement (refund)") are template fields too. After every
  enrichment write or removal `db::mobile_match::reclassify_after_enrichment`
  runs `db::bank_classify::classify_entries(conn, ids, rerun = true)` (the
  reusable, Tally-free body of `classify_bank_entries`; errors are logged and
  undone, never fail matching) — reviewed slots are untouched, values land as
  `auto`. The phone teaches the learner nothing (no `db::learn::record` in the
  mobile path); only review on Classify Bank does. Location is not on the
  wire yet (protocol v1), so it is not an input. UI: 📱 badge + given name on
  list rows / entry header, the SMS (`mobile_txns.sms`, via
  `EntryDetail.mobile`) in the source column (incl. "Received as: Settlement
  (refund)"), and a `mobile` smart term (`expense.source:mobile`).
- **Void statement…** lives on **Bank › Statements** (reason + red confirm →
  `void_statement`; it was on this screen's action bar until 2026-11-18). The
  original statement / expense rows of the entry
  **and of its linked entry**, and its override / deletion / statement
  balance-override reasons are in the source column; ↻ (Ctrl+R) in an edit
  picker re-reads the ledgers from Tally.
- **Split across ledgers** (`db::split`, migration `0006_entry_splits.sql`,
  `SplitEditor.tsx`; entry ⋯ More → *Split across ledgers…*): a normal entry's
  amount is booked to ≥ 2 lines (`entry_splits`: ledger GUID, amount in paise,
  note; a **negative** line is a deduction booked on the bank's own side —
  migration `0008` allows it), summing exactly to the entry; the open side stays NULL and the entry
  type is `split` (`type:split` filter, `ledger:` also matches split lines).
  A line can be **cross-posted**: its ledger is our half of an intercompany
  link and it gets its own mirror entry (dedupe `XSPLIT|{entry}|{line}`) in
  the other company, booked against a head there. Saving (`set_bank_entry_split`)
  marks the type + `splitLines` rows reviewed (nothing is learned or proposed
  — split is never a classifier type); narration keeps its own review;
  `clear_bank_entry_split` / Convert to regular undo it (mirrors soft-deleted).
  Push renders one voucher (`vouchers::render_split_message`): the bank line
  for the full amount + a line per split line; type from the bank side alone
  (Receipt / Payment, Journal for OD). Mirrors push as ordinary Journals.
- **Undo (Ctrl+Z)** (`db::undo`, commands `undo_bank_action` /
  `bank_undo_label`): every Daybook action — a decision / accept, a type
  change, a split, un-review, Re-classify, delete / restore, and a **whole bulk
  action as one step** — runs under `db::undo::record`, a row-level journal of
  inverse SQL written by TEMP triggers on every table (installed on each open,
  after migrations; no migration — the journal is TEMP, per connection, so
  locking or restarting starts an empty history; last 50 actions). Ctrl+Z (not
  while typing in a field, where it stays the field's text undo) replays the
  latest group backwards in one transaction, so entries, mirrors, links,
  splits and what the learner was taught are exactly as before. A row changed
  since by something not undoable (push, phone sync, import) blocks that undo
  with a message rather than overwriting it. The grid toast carries
  **↶ Undo**. Nothing here writes to Tally, so undo is purely local.
- **Resizable grid columns**: drag a header's right edge (double-click
  resets it); widths in browser storage `classifyBank.columns`; the
  narration column takes the rest (the grid scrolls sideways if needed).
- **Similar past decisions** (`bank_similar_decisions(entry)` →
  `SlotNeighbours[]`, source column): per row, the kNN neighbours
  (`learn::nearest`, shared with the vote; `db::learn::stored_examples` adds
  origin / source entry / uses) — label, similarity, you / seed, and the entry
  that last taught it; a neighbour that isn't an option for the entry is
  dimmed. Re-read after every decision.
- The old **Day Book** screen was removed once all of the above had moved
  here (its learner domain is still named `daybook`).
