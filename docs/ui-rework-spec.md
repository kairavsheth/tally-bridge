# UI rework — design spec (2026-11-17)

Scope: reorganise the desktop app into four sections, restructure Settings,
split the crowded Corporate Actions screen, and make Bank and Trades behave
the same way. **No functional change** — every command, check and flow stays
as it is. Two new screens are added as *parked placeholders*: **Audit** and
**Bank → Manual passbook entry** (feature described in
`docs/manual-passbook-entry.md`).

## 1. Information architecture

Four sections; every section opens on its first page (or the page last used in
that section during this session).

| Section | Pages (in workflow order) |
| --- | --- |
| **Bank** | Import statement · Passbook entry *(parked)* · Daybook · Push to Tally |
| **Trades** | Import trades · Manual entry · Classify trades · Corporate actions · Push to Tally |
| **Audit** | Audit *(parked placeholder, single page)* |
| **Settings** | one page with its own sub-menu (§3) |

Each section reads left to right as the job is done: *bring data in → review /
classify → push*. Bank and Trades now have the same shape (import, manual
entry, review, push), which is the main uniformity win.

### Old → new mapping

| Today | Moves to |
| --- | --- |
| Bank · Import Statement (Alt+S) | Bank › Import statement |
| Bank · Import Expense (Alt+E) | Bank › Import statement, second mode "Expense report" (a two-way switch in the page header). Kept until mobile sync replaces it; then the switch is deleted. |
| Bank · Classify Bank (Alt+B) | Bank › **Daybook** (same screen, renamed — the accountant's word) |
| Bank · Push to Tally (Alt+P) | Bank › Push to Tally |
| — | Bank › Passbook entry *(new, parked)* |
| Trades · Import Trades (Alt+T) | Trades › Import trades (the "Corporate actions" fetch box moves to Corporate actions; the empty state links there) |
| Trades · Corporate Actions → *IPO allotments* tab | Trades › **Manual entry** › IPO / FPO / OFS |
| Trades · Corporate Actions → *Off-market & gifts* tab | Trades › **Manual entry** › Off-market & gifts |
| Trades · Classify Trades (Alt+C) | Trades › Classify trades |
| Trades · Corporate Actions → *Actions* tab | Trades › Corporate actions (inbox + detail, §4) |
| Trades · Corporate Actions → *Stock mapping* tab | Trades › Corporate actions › **Stock mapping** (secondary view of the same page, reached from the header and from the "n stocks need mapping" banner) |
| Trades · Push Trades to Tally (Alt+U) | Trades › Push to Tally |
| Config · Devices (Alt+M) | Settings › Bank › **Mobile devices** (the work list badge stays visible in the Settings sub-menu so pending matches aren't hidden) |
| Config · Settings (Alt+G) | Settings (sub-menu, §3) |
| — | Audit *(new, parked)* |

Rationale for *Manual entry* under Trades: IPO allotments and off-market
trades / gifts are hand-entered trade groups, not corporate actions (they were
only parked there because the API has none). Putting them beside *Import
trades* mirrors Bank's *Passbook entry* beside *Import statement*, and leaves
Corporate actions about one job: the fetched announcements.

## 2. Shell & navigation

Keep the Tally ERP 9 look (title bar, left Gateway, status bar) — accountants
already know it and it costs nothing.

- **Section bar**: the four sections render as large tabs at the top of the
  Gateway (stacked), each with its access key. Only the **active section's
  pages** are listed below it, so the menu is never longer than five items.
  The active page is highlighted; the section header shows a count badge
  where something waits (Daybook to-review, Trades to-review, Settings →
  Mobile devices work items) — counts only where the data is already loaded,
  never a new query.
- **Access keys** — sections use `Ctrl+1…4`; pages keep their Alt letters
  (muscle memory) and jump across sections directly:

  | Key | Target | | Key | Target |
  | --- | --- | --- | --- | --- |
  | Ctrl+1 | Bank | | Alt+T | Trades › Import trades |
  | Ctrl+2 | Trades | | Alt+N | Trades › Manual entry |
  | Ctrl+3 | Audit | | Alt+C | Trades › Classify trades |
  | Ctrl+4 / Alt+G | Settings | | Alt+A | Trades › Corporate actions |
  | Alt+S | Bank › Import statement | | Alt+U | Trades › Push to Tally |
  | Alt+E | Bank › Import statement (expense mode) | | Alt+M | Settings › Mobile devices |
  | Alt+K | Bank › Passbook entry | | Alt+L | Lock |
  | Alt+D (and Alt+B) | Bank › Daybook | | | |
  | Alt+P | Bank › Push to Tally | | | |

  Alt+B is kept as an alias so the old Classify Bank key still works. In the
  Gateway, ↑/↓ moves between pages, Enter opens, Tab leaves to the content.
- **Status bar**: `Section › Page` on the right; on the left the page's key
  hints (each page passes a short hint string; the long hint bars inside
  Daybook / Classify trades stay where they are).
- **Hand-offs** (one helper, `navigate(page, params)`): bank import → Daybook
  filtered to the statement; trade import → Classify trades filtered to the
  files (exists); Corporate actions "vouchers created" → Trades › Push;
  Manual entry "booked" → Classify trades filtered to the new groups' import
  (if the ids are returned, else Push); title-bar intercompany alert →
  Settings › Intercompany accounts (deep link to that section, not the top).

## 3. Settings

A two-column page: a **sub-menu** on the left (grouped headings, ↑/↓ + Enter,
first letter jumps) and **one section at a time** on the right — no endless
scroll. The last section opened is remembered for the session; deep links
(`navigate("settings", {section})`) open a section directly.

| Group | Sections (source today) |
| --- | --- |
| **General** | Tally connection (`TallyConnectionSection`) · **Companies** *(slot for the company-selection work; that thread owns its content)* · Security & keys (the key table + backup enrolment) |
| **Tally masters** | Group roles (`GroupRolesSection`) · Intercompany accounts (`IntercompanyLinksSection`, incl. add-on parent card) |
| **Bank** | Mobile devices (`DevicesView`) · Classifier starting knowledge (`BankSeedSection`) |
| **Trades** | Default ledgers & deductible charges (`TradeDefaultsSection`) · Contract-note import — PDF converter + Claude Code fallback (`TradeConverterSection` + `TradeAiFixSection`, one section, two cards) · Corporate actions API keys (`CaSettingsSection`) |

Section layout convention: section title + one-line description of what it
controls; settings in **cards** (a card = a heading, a short help line, the
fields, its own Save); primary button at the card's bottom-right; destructive
actions keep their existing two-step confirm. Every section autofocuses its
first field when opened from the sub-menu with Enter.

## 4. Corporate actions

Today one screen carries a fetch button, four tabs, nine filter chips, a list,
a dense detail form, a holdings table with inline inputs and three footer
actions. New layout — a **work inbox**:

- **Header**: title · last fetched date · **Fetch corporate actions** (primary,
  the existing `CaFetchButton` in compact form) · "Stock mapping" link with a
  warning count when mappings need attention.
- **Left: inbox list** with three filter tabs instead of nine chips —
  **To do** (needs input · ready · vouchers created; sub-status as the row's
  pill), **Done** (pushed), **Skipped** (not taken up · not held · ignored) —
  plus *All*. Rows: symbol, kind pill, ex-date, status pill, companies. ↑/↓,
  Enter focuses the detail.
- **Right: action detail** as three numbered steps, top to bottom:
  1. **Announcement** — symbol, subject, ex/record date; ISIN / API ratio /
     face value / reported type collapsed under "Details".
  2. **Terms** — kind, ratio phrase, cost %, price, new stock item, with the
     announcement's suggestions as chips *inside* the field they fill.
  3. **Holdings** — one compact row per company · godown (held qty →
     voucher qty, status). Rows that need input expand inline; finished rows
     stay collapsed. Rights / buyback ask *Yes / No* first and reveal qty,
     price and ledger only on Yes.
  Footer: **Create vouchers** (primary, enabled when ready) and a **More ▾**
  menu for Ignore… / Un-ignore and Refetch from…. After creating, the
  existing note gets the "Open Push to Tally →" link.
- **Stock mapping** is a full-width secondary view of the same page (← back to
  actions), unchanged in content.
- Keys: `F` fetch, `M` stock mapping, `1/2/3` filter tabs, `Ctrl+Enter`
  create vouchers.

## 5. Other trade screens

- **Import trades**: drop the in-page Corporate actions box; the empty state
  says contract notes only and links "Corporate actions →" and "Manual entry →".
- **Manual entry**: a page with a two-way switch *IPO / FPO / OFS* · *Off-market
  & gifts* (the existing `IpoTab` / `OffMarketTab` bodies). Within each, the
  entry form first and the "Booked …" list below a divider, collapsed when
  long.
- **Push to Tally (trades)**: title renamed to match the bank page; no other
  change.

## 6. Bank ↔ Trades uniformity checklist

1. **After a statement import, open Daybook filtered to that statement**
   (`ImportView` → `App.navigate`). Filter = `statement.fileHash:<hash>` (the
   file hash is on the preview), and the bank query must **not** add its
   implicit date default when a statement filter is present (else an import of
   an older period would show nothing) — `filterQuery.implicitDateDefault`
   treats a `statement.fileHash` clause like a date bound. The saved summary
   stays visible on Import for a second view via "Open in Daybook →".
2. Page titles: one `PageHeader` (title · subtitle · actions) on every page;
   names match the menu ("Daybook", "Classify trades", "Push to Tally").
3. Autofocus on mount for every page (Daybook, Push, Manual entry, Settings
   sections included).
4. Empty states: one sentence + the next-step link, same style on all pages.
5. Push screens: both titled "Push to Tally", both with the cutoff/summary at
   the top and the primary push button in the same place.
6. Next-step links after a success: import → review, review complete → push,
   push → back to review — same `link-btn →` style everywhere.

## 7. Shared UI conventions

- `components/PageHeader.tsx`: `<header class="page-head">` with `h2`, an
  optional muted subtitle and a right-aligned actions slot.
- `components/Segmented.tsx`: a two/three-way switch (`role="tablist"`,
  ←/→ moves) used by Import statement (statement / expense), Manual entry,
  the CA inbox filters and Push trades tabs.
- `components/ParkedScreen.tsx`: the placeholder layout for parked pages.
- Buttons: one primary per view; secondary actions as plain buttons; rarely
  used or risky ones in a "More ▾" menu.
- CSS: additions only, in `style.css` under a `/* --- UI rework --- */`
  block, reusing the existing tokens (`--navy`, `--cream`, `--accent`, …).

## 8. Parked screens

- **Audit** — title, one paragraph ("Planned: checks across Bridge and Tally —
  scope to be defined."), a "Parked" pill, no controls.
- **Passbook entry** — title, a paragraph on what it will do, a static,
  disabled preview of the entry grid columns (Date · Particulars · Chq / Ref ·
  Withdrawal · Deposit · Balance) and a link to the README.

## 9. Work packages

All build on the company-selection branch. WP1 lands first (it owns
`app.tsx`); WP2–WP4 then touch disjoint files.

| WP | Content | Files | Size |
| --- | --- | --- | --- |
| 1 | Shell: sections, Gateway, keys, `navigate`, status bar; `PageHeader`, `Segmented`, `ParkedScreen`; Audit + Passbook placeholders; Import statement/expense switch | `app.tsx`, `components/*`, `features/audit/`, `features/passbook/`, `style.css` | complex |
| 2 | Settings sub-menu + sections, Devices inside Settings | `features/settings/*`, `features/mobile/DevicesView.tsx` (header only) | simple |
| 3 | Corporate actions inbox/detail/mapping split; Manual entry page | `features/corporateActions/*`, `features/trades/TradeImportView.tsx` | complex |
| 4 | Uniformity: bank import → Daybook hand-off, implicit-date exemption, page headers/autofocus/empty states on bank + push pages | `features/import/ImportView.tsx`, `features/bank/*`, `features/vouchers/*` | simple |
