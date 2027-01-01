# Bank auto-classifier + Classify Bank screen — design (draft 2)

Status: **implemented (2026-10-17)** — see *Implementation notes* at the end
for where the build deviates from this text. Goal: reuse the assignment
learner behind Classify Trades (`learn/` + `trades::classify` + `db::learn`)
for imported bank / card entries, on a new **Classify Bank** screen that has
the Day Book's functionality, the Classify Trades UI and the Classify Trades
operational flow. Over time it replaces the Day Book — **done: the Day Book
screen was removed on 2026-10-17** once its last features (bulk type change /
delete / restore, Void whole statement, the linked entry's rows and the
override reasons) had moved to Classify Bank. Where this text says "Day
Book", read the old screen; Day Book edits no longer exist.

Contents:

- §1 decisions taken
- §2 the unit classified
- §3 inputs
- §4 outputs
- §5 engine reuse
- §6 operational flow, review and push gate
- §7 the screen
- §8 starting knowledge (seed)
- §9 edge cases
- §10 build order
- §11 what is left open

---

## 1. Decisions taken (2026-10-17)

| # | Decision |
|---|---|
| D1 | **Classification happens only on Classify Bank.** The expense import will be redone later as pure matching + enrichment (no inputs). **Importing (statement or expense) is not touched by this work.** |
| D2 | Classify Bank gets the Day Book's functionality with the Classify Trades UI and flow. It gradually replaces the Day Book. Both coexist meanwhile. |
| D3 | **Everything is learned, nothing is standard.** No routine / standard ledgers per company, no rule tables. The only deterministic parts are *feasibility* (what is possible at all, §4.3) and *opposite-entry matching* (same date + amount, as today). |
| D4 | When two links connect the same two companies (e.g. Family Loan *and* Add-on Card), **the learner learns which one is used when.** It is not derived from the account kind. |
| D5 | **Narration is learned as templates** (§4.5). |
| D6 | **Type and ledger suggestions:** if the type need not change, only ledgers (and narration) are proposed. If the classifier thinks the current type is wrong, a **type row** appears with chips "Keep *current*" / "Change to *X*", and the ledger rows follow the chosen type. |
| D7 | **Everything must be accepted, as on trades.** An entry pushes to Tally **only when fully reviewed** (§6.4). |
| D8 | **No in-app starting knowledge.** The app's data is empty during development. The seed is produced later by a Claude Code CLI run against a live Tally (instructions: `docs/daybook-seed.md`) and imported through a seed command (§8). |

---

## 2. The unit being classified

One **`ledger_entries` row imported from a statement** (`is_mirror = 0`) is
the *entity* (`learn_assignments.entity_id`, domain **`daybook`**).

- A cross-posting **mirror** is not an entity. Its pair half and external head
  are *outputs* of its source entry.
- A **merged contra** survivor is one entity. The superseded side is not.
- A **fund transfer** is two entities (one per company). Their narration and
  link are shared, and accepting them on one side settles the other (§6.3).
- **Pushed** and **deleted** entries are never classified. Pushed ones are history.

---

## 3. Inputs — everything we know about an entry

**Use** column: **F** = context feature (kNN similarity) · **K** = name
keyword (matched against candidate names) · **D** = deterministic gate /
feasibility · **—** = not a feature (unique per row or display-only).

### 3.1 Statement row (`ledger_entries` + `metadata`)

| # | Input | Where | Use | Notes |
|---|---|---|---|---|
| 1 | **Direction** cr / dr | locked side (`debit_locked` ⇒ cr) | F, D | Also decides which side the counterpart fills. |
| 2 | **Amount** | `amount` (paise) | F | Bucketed only (3.4), never raw. |
| 3 | **Date** | `entry_date` | F (derived) | 3.4. |
| 4 | **Particulars** (original narration) | `metadata.statementNarration` | F, K | Main text signal; parsed in 3.4. |
| 5 | **Reference** (cheque / UTR) | `metadata.reference`, `txn_ref` | — | Unique. Only its *shape* feeds the channel (#25). |
| 6 | Running balance | `running_balance` | — | |
| 7 | **Raw statement columns** | `metadata.raw` × `statements.raw_headers` | F | Value date, txn type / code, branch, cheque no, **add-on holder name**, merchant category … Known roles get their own namespace. Unknown columns go in as low-weight `raw~kw`. |
| 8 | Occurrence index | `occurrence_index` | — | |
| 9 | **Transfer detection** | `metadata.transferDetection` | D, F | The narration named one of our accounts (import-time). `clearedByUser` = the user said "not a transfer" (negative signal). |
| 10 | Override / skip comments | | — | |

### 3.2 Statement and account

| # | Input | Where | Use | Notes |
|---|---|---|---|---|
| 11 | **Company** (GUID) | `statements.company` | F, D | Candidates restricted to it. |
| 12 | **Account** (bank / card ledger GUID) | `statements.bank_ledger_guid` | F | The same narration means different things per account. |
| 13 | **Account kind** (bank / bankOd / addonCard) | ledger roles | F | Add-on card spends are often someone else's (cross-posting). OD deposits are repayments. |
| 14 | Account parent group | `tally_ledgers.parent` | F (low) | |
| 15–16 | Statement entity, file name, period | `statements` | — | |

### 3.3 Expense enrichment (`metadata.expense`), when matched

| # | Input | Use | Notes |
|---|---|---|---|
| 17 | **Category** | F (high), K | Probably the strongest signal for the ledger *and* for cross-posting. |
| 18 | **Tags** (split) | F, K | Often the person / company / project. |
| 19 | **Comment** | F, K | Also a narration field (`@Comment`). |
| 20 | Home-account text | F (low) | Separates two holders of one card. |
| 21 | Expense particulars / payee | F, K | Often cleaner than the bank text. |
| 22 | Leftover expense columns | F (low) | Payment mode, notes … |
| 23 | Expense date lag | — | |
| 24 | **Enriched or not** | F | |

### 3.4 Derived signals (pure)

| # | Signal | Use | Notes |
|---|---|---|---|
| 25 | **Channel**: UPI / NEFT / IMPS / RTGS / ACH-NACH-ECS / CHQ / ATM / POS / online card / SI / interest / bank charges / reversal | F (high) | New pure parser `daybook::narration` over the common Indian narration grammars. |
| 26 | **Counterparty name** | F (high), K | Cleaned payee / payer: what recurs. |
| 27 | **Counterparty handle**: VPA, IFSC bank, account tail, UMRN | F (exact) | Near-perfect identity for repeat payees. |
| 28 | Cash keywords | D, F | `ingest::cash`. |
| 29 | Our-account mention (last-4 / full no.) | D | `ingest::contra` / `ingest::fund_transfer`. |
| 30–31 | Amount bucket, round amount | F (low) | |
| 32 | **Recurrence** (same counterparty ± same amount in earlier months, same account) | F | Rent / EMI / SIP / salary. |
| 33 | Day of month, weekday, month, FY tokens | F (low) | |
| 34 | **Reversal / refund** of an earlier entry | F | The refund books where the purchase did. |

### 3.5 Cross-entry context (lookups)

| # | Input | Use |
|---|---|---|
| 35 | Same-company opposite candidates (`transfer_candidates`) | D, F |
| 36 | Other-company opposite candidates | D, F |
| 37 | Waiting transfer signature | D |
| 38 | Company's cash ledgers | D (candidates) |
| 39 | **Intercompany links** of the company (target companies; several links per pair possible) | D (feasibility, candidates) |
| 40 | The counterparty's history | F (the kNN memory itself) |

### 3.6 Entry state (decides *what* to propose)

| # | Input | Use |
|---|---|---|
| 41 | Current type / statuses | Baseline for "keep vs change" (D6). A potential transfer only offers "link opposite / convert to regular". |
| 42 | Open side already set | A disagreeing verdict is a `conflict`, never an overwrite. |
| 43 | User-typed narration | Never overwritten. It is an example. |
| 44 | Pushed / deleted | Excluded. |

### 3.7 Masters (candidate pools, never features)

- own company: external ledgers, cash ledgers
- linked companies
- links between the two companies (named by **our half's ledger GUID** — each ledger is on at most one link, so this names the link and survives renames)
- the target company's external ledgers

---

## 4. Outputs

### 4.1 Decision tree

```
entry
 └─ type ∈ { normal, contra, cashContra, fundTransfer, crossPosting }
     ├─ normal        → counterLedger · narration
     ├─ contra        → opposite (same company)            · narration
     ├─ cashContra    → cashLedger                         · narration
     ├─ fundTransfer  → opposite (other company) · transferPair · narration (shared)
     └─ crossPosting  → crossPostCompany · crossPostPair · crossPostHead · narration (shared with mirror)
```

### 4.2 Slots (domain `daybook`)

| Slot | Label remembered | Candidates | Learned? |
|---|---|---|---|
| `type` | `normal` / `contra` / `cashContra` / `fundTransfer` / `crossPosting` | feasible types (4.3) | yes (kNN, no name match) |
| `counterLedger` | ledger GUID | own external ledgers | yes (kNN + name match) |
| `cashLedger` | ledger GUID | own cash ledgers | yes. A sole candidate is still only proposed and needs accepting. |
| `opposite` | entry id | `transfer_candidates` | **no**: one ⇒ proposed, several ⇒ chips, none ⇒ waits as *potential* |
| `transferPair` | our-half ledger GUID | links to the opposite's company | yes (D4) |
| `crossPostCompany` | company GUID | linked companies | yes (kNN + tag / comment vs company names) |
| `crossPostPair` | our-half ledger GUID | links to the target company | yes (D4) |
| `crossPostHead` | ledger GUID in the target company | target's external ledgers | yes. Same features as `counterLedger` + target company. |
| `narration` | template hash | templates in history + ⭐ saved templates | yes (4.5) |

- **Dependent slots** carry the type (and the target company) as a feature, so
  "Swiggy as an expense of A" and "Swiggy cross-posted to B" are separate
  memories.
- **Slot names of a *proposed* type are prefixed** (`alt.crossPostHead`) while
  the type change is not accepted. That way they never collide with the
  current type's verdicts.

### 4.3 Feasibility (the only deterministic part, D3)

| Type | Possible only if |
|---|---|
| normal | always |
| contra | a same-company opposite exists, or the narration names a same-company account |
| cashContra | the company has a cash ledger |
| fundTransfer | an other-company opposite exists or the narration names an account there, **and** a link to that company exists |
| crossPosting | the company has ≥1 intercompany link |

An infeasible type never gets a vote or a chip.

### 4.4 Executing accepted outputs (existing store calls only)

| Accepted | Store call |
|---|---|
| normal: counterLedger | `set_counterpart` |
| contra: opposite | `convert_to_contra` (or `merge_contra` for a potential) |
| cashContra: cashLedger | `convert_to_cash_contra`, then `set_counterpart` (cash side) |
| fundTransfer: opposite + pair | `convert_to_transfer` (or `link_fund_transfer`) / `set_transfer_pair` |
| crossPosting: company + pair + head | `convert_to_cross_posting` / `set_transfer_pair` / `set_counterpart` on the mirror |
| narration | `set_narration` (propagates to the partner / mirror) |
| type → normal | `clear_transfer_tag` |

### 4.5 Narration templates

- **Learning.** When a narration is accepted or typed, it is
  reverse-substituted against the entry's own values into the `@mention`
  vocabulary (`MentionInput` / `bulk_apply_narration_template`). For example,
  "Rent May 2026 – Mehta" becomes `Rent @Month – @Counterparty`.
- **Fields.** The vocabulary gains the derived fields `@Counterparty`,
  `@Month`, `@FY`, `@Channel` and `@Category`, beside the statement / expense
  columns, `@Date` and `@Amount`.
- **Label.** The template (hashed) is the label. kNN picks one, and it is
  rendered with this entry's values. A fixed text ("Electricity bill") is a
  template with no fields.
- **Baseline.** **"Keep statement narration"** is always a candidate (blank
  narration, push falls back to the original), so every entry has a narration
  row to accept.

---

## 5. Engine reuse

- `learn::knn::classify`, `FeatureBag`, `db::learn` (`record`,
  `record_delta`, assignments, un-review) are used **unchanged**.
- New adapter **`daybook::classify`**, the sibling of `trades::classify`:
  entry → `SlotSpec`s + the feasibility gate.
- New pure **`daybook::narration`**: the channel / counterparty parser and the
  template derive / render.

### 5.1 Type slot

- Candidates are the type vocabulary. **Name weight 0**, so the decision comes
  from history only.
- It is proposed as a *change* only when the leader ≠ the current type and
  passes **stricter** thresholds (score ≥ 0.8, share ≥ 0.75), because a wrong
  type creates mirrors and links. Otherwise nothing about type is shown (D6).
- Cold start (empty history) therefore never proposes a type change. The
  import-time detection (contra / fund transfer / cash `potential`) still runs
  as today. It is part of import, which D1 leaves alone.

### 5.2 Feature bags (first cut; tune on live data)

| Namespace | counterLedger / crossPostHead | type | crossPostCompany | pairs | narration |
|---|---|---|---|---|---|
| `cp` counterparty (text) | 1.0 | 0.6 | 0.6 | 0.3 | 0.8 |
| `vpa` / `ifsc` / `acct` (exact) | 0.8 | 0.5 | 0.5 | 0.3 | 0.6 |
| `chan` channel | 0.4 | 0.5 | 0.2 | 0.2 | 0.5 |
| `dir` direction | 0.5 | 0.4 | 0.2 | 0.3 | 0.4 |
| `acc` account (exact) | 0.3 | 0.5 | 0.6 | 0.5 | 0.3 |
| `acck` account kind | 0.2 | 0.4 | 0.5 | 0.5 | — |
| `cat` category (text) | 1.0 | 0.6 | 0.8 | 0.2 | 0.6 |
| `tag` tags (text) | 0.6 | 0.4 | 0.8 | 0.3 | 0.3 |
| `cmt` comment (text) | 0.4 | 0.2 | 0.4 | — | 0.3 |
| `narr` particulars rest (text) | 0.4 | 0.3 | 0.2 | — | 0.5 |
| `holder` add-on holder (text) | 0.2 | 0.4 | 0.8 | 0.6 | — |
| `amt` / `round` / `recur` / `dom` | 0.2 | 0.3 | 0.1 | — | 0.2 |
| `type` (cat) | 0.5 | — | — | 0.5 | 0.6 |
| `tco` target company (exact) | 0.6 (head) | — | — | 0.6 | — |
| `co` own company (exact) | 0.2 | 0.3 | 0.4 | 0.4 | 0.2 |

**Name keywords** (vs ledger / company names): counterparty, category, tags,
payee, FY tokens. **No required phrases** (bank text rarely carries a
ledger's exact words).

#### Phone (Kharcha) inputs

Every field a paired phone syncs is an input (`MobileContext`, built from
`metadata.mobile` + the linked `mobile_txns` row). Weights per field:

| Namespace | counterLedger / crossPostHead | cashLedger | type | crossPostCompany | pairs | narration |
|---|---|---|---|---|---|---|
| `given` given name (text) | = `cp` | — | — | — | — | = `cp` |
| `obo` on behalf of (exact GUID, or `self`) | — | — | 0.6 (self 0.42) | 0.9 | 0.5 | — |
| `mk` merchant key (exact) | 0.8 | 0.2 | 0.5 | 0.5 | 0.2 | 0.6 |
| `smscp` SMS counterparty (text) | 0.7 × `cp` | 0.2 | 0.3 | 0.3 | 0.2 | 0.7 × `cp` |
| `smsch` SMS channel | 0.5 × `chan` | ← | ← | ← | ← | ← |
| `mkind` user's kind | 0.5 | 0.3 | 0.8 | 0.2 | 0.3 | 0.3 |
| `rt` / `sr` receipt type / settlement reason | 0.8 / 0.6 | — | 0.4 / 0.3 | 0.2 / 0.15 | — | 0.5 / 0.375 |
| `tod` / `wkend` time of day / weekend (IST) | 0.1 | — | — | — | — | — |

Category, tags and notes arrive as `metadata.expense` (`cat` / `tag` /
`cmt` above). Not used: the SMS reference (a UTR — pure noise), amount /
direction / date (the statement's own), the SMS sender (identifies the
bank, i.e. the account we already know). Location is not on the wire.

#### Facets — a strong input's own past mappings

The kNN hears an input only through the whole context's cosine: a
"Staff food" spend from a different card, channel and amount band than its
past examples falls below the 0.35 similarity floor, and the category's
history is lost. A **facet** (`learn::Facet`) re-scores the past decisions
through one input alone:

- sub-vectors of the query and each example restricted to the facet's
  feature keys, re-normalised; examples with cosine ≥ 0.7 count;
- `scope` keys (the direction on ledger rows) must agree exactly;
- each counts `reward × sim²` for its label; the facet's score for a label
  is `weight × vote / (positive mass + 1)`, clamped to ±weight. One
  consistent decision ⇒ ½·weight, three ⇒ ¾·weight; a 50/50 split ⇒ each
  ≈ weight/2·(n/(n+1)) and the leader rule abstains; a rejection ⇒ negative
  and auto-assign is blocked.

| Field | Facets (weight) |
|---|---|
| counterLedger / crossPostHead | category 1.2, merchant 1.0, payee 0.9, UPI handle 0.8, counterparty 0.6, tags 0.4 — all scoped to direction |
| type | on behalf of 1.2, phone kind 0.8, merchant 0.6 |
| crossPostCompany | on behalf of 1.5, card holder 0.6, tags 0.5, merchant 0.4, category 0.4 |
| transferPair / crossPostPair | on behalf of 0.8, card holder 0.5 |
| narration | payee 0.6, merchant 0.6, category 0.5 |

A positive facet counts as history support for auto-assign (the usual score
≥ 0.6, margin 0.25, share 0.6 still apply); the type row keeps its 1.5
threshold. Direct proposals sit above the learner: on behalf of another
linked company ⇒ "Change to Cross-posting → X"; on behalf of the entry's own
company ⇒ a history cross-posting proposal is withdrawn to a chip; kind
`cashWithdrawal` ⇒ "Change to Cash contra".

### 5.3 Order within an entry

`type` → `crossPostCompany` → pairs / `cashLedger` / `opposite` →
`counterLedger` / `crossPostHead` → `narration`. A slot whose parent is
undecided waits, and shows no chips until the parent is chosen.

---

## 6. Operational flow (as on Classify Trades)

### 6.1 Classification runs

- On screen open, for never-classified active entries (batched, newest
  filter first). On **↻ Re-classify** for the selection. Reviewed slots are
  never touched.
- **Values of the current type's slots are written into the entry** (as trades
  writes into groups): counterpart, cash side, pair, narration. State `auto`
  = to review. Writing a counterpart makes the entry *valid*, but the push
  gate (6.4) still holds it back.
- **A proposed type change writes nothing** until accepted. Its dependent
  verdicts live only in `learn_assignments` (`alt.*` slots).

### 6.2 Review actions (per row)

| Action | Effect | Reward |
|---|---|---|
| ✓ accept an auto value | slot → reviewed | Accepted +1 |
| chip click | value set (store call), reviewed | Suggestion +1 (−1 to the replaced auto) |
| manual pick (E) | value set, reviewed | Manual +1 / Corrected +1.5 & −1 |
| **Keep *current type*** | type confirmed, `alt.*` dropped | +1 to current, −1 to proposed |
| **Change to *X*** | opens the `alt.*` rows inline; one **Convert** applies the type with its required values (§4.4) once they're chosen. Those rows are then reviewed. | +1 X, −1 old type, and each dependent rewarded as its own row |
| un-review (U) | exact reversal (`record_delta`), re-classify the slot | − |
| Delete… / Restore | soft delete with reason (as Day Book) | none |

- **Implicit type confirmation:** when the type needed no change (no type
  row), accepting the entry's last pending row also records the current type
  as Accepted (+1). Type is still learned from every review.
- **Day Book edits** made meanwhile (inline ledger, ⋮ conversions, bulk set
  ledger / narration) are human decisions. They `record` as Manual and mark the
  slot reviewed, so both screens stay consistent.

### 6.3 Shared outputs

- **Fund transfer.** Accepting the pair on one side sets and reviews the other
  side's half. Narration accepted on either side counts for both. The
  `opposite` is reviewed once linked.
- **Cross-posting.** The mirror is reviewed through its source (pair + head +
  narration rows on the source).

### 6.4 Push gate (Push to Tally)

An entry is pushable only when its **review status is `reviewed`**: every slot
of its (accepted) type is reviewed, including narration and the implicit type.

- `push_summary` / `entries_to_push` / the per-company gate get a third
  blocker after *incomplete* and *potential*: **to review**, counted per
  company.
- A cross-posting mirror follows its source's status.
- This is a change to push, not import (D1 allows it).

### 6.5 Entry review status

`unclassified` · `toAssign` (a required slot has no value) · `toReview`
(values awaiting acceptance, or a type change proposed) · `reviewed` ·
`pushed` · `deleted`, plus `potential` (an opposite still awaited). It is
computed like `trades::classify::group_status`, and it is a new `review:`
field for `query_entries` (a server-side join on `learn_assignments`,
because the book is large and paged).

---

## 7. The Classify Bank screen

- **Menu:** Bank → **Classify Bank**, **Alt+B** (free), placed before Day Book.
  It autofocuses the list on mount.
- **Layout:** `ReviewLayout`, three resizable columns. Widths and source
  collapse are remembered (`classifyBank.layout`).
  1. **List:** the Day Book **QueryBar** (same smart terms, date panel,
     ⭐ / 🕘 queries under `classifyBank.*Queries`) over **server-side**
     `query_entries`, paged with `pagination.ts`.
     - Opens on `review:toAssign` + `review:toReview` (+ the implicit date
       default).
     - Item: date · Dr / Cr amount · cleaned counterparty / particulars ·
       company chip · type pill · "x to review · y to assign".
  2. **Entry:**
     - Header: account, date, amount + direction, company, type pill, original
       particulars.
     - **Narration row** (template rendered, ghost = statement narration).
     - The **type row**, only when a change is proposed: "Keep Normal" /
       "Change to Cross-posting → Company B"; the `alt.*` rows nest under it.
     - The current type's slot rows (`SlotRow`, `SuggestionChips`,
       `StateBadge`).
     - The **opposite** row as `TxnRef` chips.
     - For a transfer / cross-posting: a nested read-only line for the partner /
       mirror.
     - Action bar: Accept all, Re-classify, Delete… / Restore, Change type…
       (manual), Un-review all.
  3. **Source:**
     - the original statement row (headers → values) with neighbouring rows of
       the same statement;
     - the expense row (if enriched);
     - **"similar past decisions"**: the kNN neighbours that voted, so the user
       sees why.
     - It can pop out (⧉) like the trade source window.
- **Keys** (as Classify Trades):
  - ↑ / ↓ row; PgUp / PgDn (j / k) entry.
  - Enter accepts the row and advances; Shift+Enter accepts all.
  - 1–9 chip; E edit; U un-review; Esc cancel.
  - Focus follows the DOM, with one roving tab stop per list.
- **Bulk** (Day Book parity, built — see Implementation notes): select many in the list →
  accept all acceptable / set ledger / set narration template. Each applied
  value records as a decision.
- Reused components: `ReviewLayout`, `SlotReview`, `SuggestionChips`,
  `QueryBar`, `DateFilterPanel`, `MentionInput`, `TxnRef`, `Combobox`, dialogs.

---

## 8. Starting knowledge (seed)

The app has no real data yet (D8). The seed comes from historical Tally
vouchers, extracted by a Claude Code CLI agent following
**`docs/daybook-seed.md`** (format, extraction rules, privacy).

App side:

- New command **`import_daybook_seed(path)`**, with a **Settings → Bank
  classifier → Import seed…** button.
- It validates every record against the cached masters (unknown company /
  ledger GUID ⇒ record skipped and reported).
- It builds features through the **same** `daybook::classify` adapter (the seed
  carries raw inputs, not vectors, so weights can be retuned). It records
  examples at a reduced **seed reward (0.5)**, so real reviews quickly dominate.
- Seed examples are kept apart from user examples: `learn_examples` gets an
  `origin` (`user` / `seed:<file hash>`) in its unique key, so re-importing a
  seed replaces it, and **Remove seed** deletes it without touching anything the
  user taught.
- The baseline schema is still editable (pre-release).

---

## 9. Edge cases

- **Potential transfers:** the entry's rows are "link opposite (chips) /
  convert to regular". Nothing else is classifiable until resolved.
- **`clearedByUser`:** a negative prior for contra / fundTransfer on that entry.
- **Add-on card statements:** the holder name is the cross-posting signal.
- **OD accounts:** handled by the account-kind feature.
- **Refunds:** the original's ledger (#34) is a strong neighbour.
- **Split lines** (one bank line, two heads) stay out of scope (needs a
  multi-line entry kind).
- **Mirror head cleared** in the Day Book: the source's `crossPostHead` row
  reopens.

---

## 10. Build order (proposed)

1. `daybook::narration` (channel / counterparty parser, templates) + tests on
   real narration samples.
2. `daybook::classify` adapter + feasibility + entry status (pure, tested like
   `trades::classify`).
3. Commands `classify_bank_entries`, `bank_review_items`,
   `record_bank_decisions`, `unreview_bank_slots`, `convert_bank_type` +
   `review:` query field + push gate.
4. Classify Bank screen (list + entry + source), then bulk.
5. Seed import + Settings section.
6. CLAUDE.md update (module table, screen, push gate).

## 11. Left open (non-blocking; defaults above unless you say otherwise)

- Seed reward 0.5 and the type-change thresholds (0.8 / 0.75) are guesses until
  tuned on the seed.
- Should a type change ever be proposed on an already-merged/linked
  transfer (made at import), or are import-made transfers trusted as the type?
  Default: they can be challenged like any other type.

---

## Implementation notes (2026-10-17)

Built as designed, with these deviations / specifics:

- **Type thresholds**: a type change is proposed at score ≥ **1.5** (two
  consistent decisions in a near-identical context) and a 75 % share — one
  past decision is not enough (`classify::type_config`).
- **Proposed type's rows** are *not* stored as `alt.*` verdicts: they are
  computed on demand by `bank_type_options(entry, type, company?, opposite?)`
  (pre-decided, nothing written), and `convert_bank_entry` applies the change
  with the chosen values and teaches type + values in one action.
- **Day Book edits don't teach** the learner; a value changed there after
  review simply falls back to *to review* (the reviewed label no longer
  matches the entry). Classify Bank is the review authority.
- **Cross-posting push**: a mirror whose head was cleared now holds back the
  paying company's source too (the head is a row of the source's review).
- **Single option**: one possible value (one link, one cash ledger, one
  linked company) is proposed as "the only option" — still to accept.
- **Seed**: `origin = seed:<file hash>` on `learn_examples` (migration 0002),
  reward 0.5 per record; the file's own `companies` / `ledgers` lists are
  informational — GUIDs are checked against the app's masters cache.
- **Bulk** (`bulk_bank_review(entry_ids, action)`): tick entries in the list
  (checkbox / Space, "select all N matching" → `bank_review_ids`), then
  **Accept all** (per entry exactly what Shift+Enter takes — every visible
  row with a value and no open disagreement, so a fresh entry's "keep the
  statement narration" too), **Set ledger…** (a normal entry's counterpart
  or a cash contra's cash ledger, picked per company) or **Set narration…**
  (an `@mention` template incl. the derived fields, rendered per entry).
  Each applied value goes through the same `record_one` path as the entry
  panel (learned, reviewed, un-reviewable per entry); an entry the action
  doesn't fit (another company's ledger, another type, an empty merged
  field, read-only, nothing to accept) is skipped with its reason, never
  failing the rest.
- **Similar past decisions** (`bank_similar_decisions(entry)`, source
  column): per row, the remembered decisions nearest to the entry
  (`learn::nearest` — the same k / min-similarity the vote uses), with the
  label (narration templates as `@field` text, another company's ledger
  named with its company), similarity, origin (you / seed), weight, and the
  entry that last taught it (click to open it if it is in the list). One
  that isn't an option for this entry is dimmed (it doesn't vote).

## People and places from the phone, and what an AI may see

Kharcha can say who a payment was with (`input.people`, PROTOCOL.md section
3.3): names, a family member's company, and why (ride / split / other). The
desktop stores it under `metadata.mobile.people` only when the phone confirmed
it, shows it on the Daybook row and in the source column, and feeds it to the
**local** learner only (`ppl=` per person, keyed by company else the name with
case and spacing ignored; `ppl=alone` for "Just me"; `pfor=`). It is not a
name keyword, not a narration field (narrations go into Tally), never raises a
proposal on its own, and never reaches logs, error texts or usage statistics.

A payment can also name the family place it was for (`input.place`: id,
revision, name, no-splits switch; only a name, never an address or a
location). It is stored under `metadata.mobile.place` only when confirmed,
with the name of the highest revision seen for its id (`mobile_places`;
a newer name relabels unpushed entries), shown on the Daybook row and in the
source column, and fed to the local learner by **id** only (`plc=<id>`,
`pns=yes` when the place has no splits), so a rename keeps what was learned.
Like people it is not a keyword, not a narration field, raises no proposal
and never reaches logs, error texts or usage statistics.

A payment can be **shared by two sides** (`input.parts`: two amounts, each
with a category and who bears it). It is stored under `metadata.mobile.parts`
only when confirmed (dropped whole when a company isn't in Bridge) and is not
a learner input. On a normal entry whose amount the parts add up to, and whose
company is linked to the other side's, the `type` row proposes "Change to
Split" (`classify::direct_split`; a conflict, so Accept all can't pass it by).
Accepting opens the split editor filled in from `BankEntryReview.
split_proposal`: each part's ledger decided as if it were a payment of its own
with that category, the other side's part as a cross-posted line; an unsure
ledger stays blank. Saving the editor is the review, as for any split.

**For the AI Daybook (not built yet).** The one function that assembles what
an AI may see about an entry must, by default, **leave out** people, places,
and the ride text Kharcha writes into stored notes, behind a Settings switch
that starts off. Typed notes, given names, tags and comments can contain
names too, so that function must treat them the same way until Kairav decides
otherwise. Nothing today sends any of this to an AI.
