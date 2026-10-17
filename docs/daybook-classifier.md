# Day Book auto-classifier — design (draft 1)

Status: **design on paper, nothing implemented.** Goal: reuse the assignment
learner that already runs Classify Trades (`learn/` + `trades::classify` +
`db::learn`) for bank / card / expense-enriched entries in the Day Book. This
document lists (1) every input we have for one entry, (2) every output the
classifier must produce, and (3) how the existing engine maps onto it. Open
questions are collected at the end (§8) — they need answers before code.

---

## 1. The unit being classified

One **`ledger_entries` row imported from a statement** (`is_mirror = 0`,
`deleted = 0`, not pushed). That row is the *entity* (`learn_assignments.entity_id`,
domain `daybook`).

- A cross-posting **mirror** is never its own entity. It is an *output* of
  classifying its source entry (§3.5).
- A **merged contra** survivor is one entity. The superseded side is not.
- A **fund transfer** is two entities (one per company) that share some
  outputs: the narration, and the pair (each side's half of the link).
- **Pushed** entries are never re-classified. They (and every other entry a
  human already finished) are the **training history** (§6.3).

---

## 2. Inputs — everything we know about an entry

Grouped by where each input comes from. The **Use** column says how it enters
the model:

- **F** = context feature (kNN similarity)
- **K** = name keyword (matched against candidate master names)
- **D** = deterministic signal / gate (decides or filters outright, not voted on)
- **—** = not used as a feature (noise or unique per row), kept for display or matching

### 2.1 The statement row itself (`ledger_entries` + `metadata`)

| # | Input | Where it lives | Use | Notes |
|---|---|---|---|---|
| 1 | **Direction** cr (deposit) / dr (withdrawal) | which side is locked (`debit_locked` ⇒ cr) | F, D | Strong for type and ledger (salary vs rent). Also decides which side the output ledger fills. |
| 2 | **Amount** (paise) | `amount` | F | As log-scale buckets, never raw. See derived signals in 2.4. |
| 3 | **Entry date** | `entry_date` | F (derived) | Day of month, weekday, month, FY (2.4). |
| 4 | **Particulars** (original narration) | `metadata.statementNarration` | F, K | The main text signal. Cleaned with `clean::keywords`, plus the parsed parts in 2.4. |
| 5 | **Reference** (cheque no / UTR) | `metadata.reference`, `txn_ref` | — / D | Unique per row, so useless for similarity. Its *shape* is a feature (cheque vs UTR vs none) → channel (2.4). |
| 6 | **Running balance** | `running_balance` | — | Not a classification signal. |
| 7 | **Raw statement columns** (header → value) | `metadata.raw` zipped with `statements.raw_headers` | F | Bank-specific extras: value date, transaction type/code, branch, cheque no, **add-on card holder name** ("Primary / Addon Customer Name"), merchant category on card statements, etc. Featurised by header *role* where we recognise it (holder name, txn code, MCC). Unknown columns go in as low-weight `raw.<header>~keyword`. |
| 8 | **Occurrence index** | `occurrence_index` | — | Dedupe only. |
| 9 | **Transfer detection** (narration named one of our accounts) | `metadata.transferDetection` {kind, counterpart GUID / ledger / company, clearedByUser} | D, F | Today's deterministic contra / fund-transfer detection. `clearedByUser` is a negative signal: the user said "not a transfer". |
| 10 | **Override / skip comments** | `override_comment`, statement `override_comment` | — | Audit only. |

### 2.2 The statement and the account (`statements` + the bank ledger)

| # | Input | Where | Use | Notes |
|---|---|---|---|---|
| 11 | **Company** (GUID) | `statements.company` | F, D | Ledger candidates are restricted to it. A feature for type (some companies never cross-post). |
| 12 | **Account** = bank / card ledger (GUID + name) | `statements.bank_ledger_guid` | F | The same narration means different things on different accounts. |
| 13 | **Account kind**: bank / bankOd / addonCard / card, from group roles | `tally_ledgers.is_bank/is_od/link_group/roles` | F | An OD account's deposits are often loan repayments. An add-on card's spends often belong to the card holder's company (cross-posting). |
| 14 | **Account parent group** | `tally_ledgers.parent` | F (low) | |
| 15 | **Statement entity** (account / card no) | `statements.entity` | — | Identity check only. |
| 16 | **Statement file name / period** | `statements.file_name`, `from_date/to_date` | — | |

### 2.3 Expense-tracker enrichment (`metadata.expense`), when a report matched

| # | Input | Where | Use | Notes |
|---|---|---|---|---|
| 17 | **Category** | `expense.category` | F (high), K | The tracker's own classification. Probably the strongest single signal for the counterpart ledger *and* for cross-posting ("Office – Company B"). Also a name keyword: category "Electricity" ↔ ledger "Electricity Exps". |
| 18 | **Tags** | `expense.tags` | F, K | Split into individual tags. Often carry the person / company / project. |
| 19 | **Comment** (free text) | `expense.comment` | F, K, narration | Also a narration candidate (§4). |
| 20 | **Home-account text** as the tracker wrote it | `expense.columns` (account column) | F (low) | Mostly redundant with #12, but distinguishes e.g. two holders of one card. |
| 21 | **Expense-side particulars / payee** | `expense.columns` | F, K | Often cleaner than the bank narration ("Swiggy" vs "UPI/4123…/SWIGGY8@ybl"). |
| 22 | **Leftover expense columns** (payment mode, notes, location, …) | `expense.columns` | F (low) | Same treatment as raw statement columns. |
| 23 | **Expense date lag** (report date − statement date) | derived | — | Match quality only. |
| 24 | **Enriched or not** | `metadata.expense` present | F | Lets kNN tell "enriched" history apart from "bare" history. |

### 2.4 Derived signals (computed, pure)

| # | Signal | From | Use | Notes |
|---|---|---|---|---|
| 25 | **Channel**: UPI / NEFT / IMPS / RTGS / ACH-NACH-ECS / CHQ / ATM / POS / card-online / SI / interest / charges / reversal | particulars + reference shape | F (high) | One parser (`daybook::narration::parse`) keyed off the common Indian bank narration grammars (`UPI/<ref>/<name>/<vpa>/<bank>`, `NEFT-<IFSC>-<name>-…`, `ACH D- <mandate>-…`, `POS 4321XXXX <merchant>`, `ATW-…`). |
| 26 | **Counterparty name** | particulars (parsed) / expense payee | F (high), K | The cleaned payee / payer name. This is what recurs. |
| 27 | **Counterparty handle**: UPI VPA, IFSC bank, account tail, mandate / UMRN | particulars (parsed) | F (exact) | `exact("vpa", …)` is near-perfect identity for repeat payees. |
| 28 | **Cash keywords** (ATM / WDL / CDM / cash …) | `ingest::cash::is_cash_transaction` | D, F | Today's cash-contra signal. |
| 29 | **Account mention** (another of our accounts by last-4 / full number) | `ingest::contra` / `ingest::fund_transfer` | D | Today's transfer detection (#9). |
| 30 | **Amount bucket** (log₂ or ₹ bands) | amount | F (low) | |
| 31 | **Round amount** (multiple of ₹1,000 / ₹100) | amount | F (low) | Transfers and loans are round, purchases rarely are. |
| 32 | **Recurrence**: same counterparty (+ ± same amount) seen in earlier months on this account | DB lookup | F | Rent, EMI, SIP, salary. `recur=monthly`, `recur_amt=same`. |
| 33 | **Day of month / weekday / month / FY** | date | F (low) | Salary on the 1st, EMIs on fixed days. FY tokens help the company / ledger name match ("… 2526"). |
| 34 | **Reversal / refund of an earlier entry**: same counterparty, same amount, opposite direction, within N days | DB lookup | F | A refund should book to the same ledger as the original purchase. |

### 2.5 Cross-entry context (DB lookups at classification time)

| # | Input | Where | Use | Notes |
|---|---|---|---|---|
| 35 | **Opposite-entry candidates**: same date, same \|amount\|, opposite direction, **same company** | `store::transfer_candidates` (contra) | D, F | Exists ⇒ contra is *possible*. Exactly one ⇒ it is the partner. |
| 36 | **Opposite-entry candidates, other companies** | `transfer_candidates` (transfer) | D, F | Exists ⇒ fund transfer is possible. Its company tells us which link to use. |
| 37 | **Waiting transfer signature** for this account / date / amount | `transfer_signatures` | D | Today's import auto-link. |
| 38 | **Cash ledgers** of the company (count) | `tally_ledgers.is_cash` | D | One ⇒ auto-fill the cash side (as today). |
| 39 | **Intercompany links** of the company (with which companies, which kind) | `intercompany_links` | D | Cross-posting and fund transfer are only possible to companies we have a link with. |
| 40 | **Same counterparty's history**: how its earlier entries were classified (type, ledger, company) | `learn_examples` / classified entries | F (kNN) | This *is* the kNN memory. Listed so it's clear that history is an input. |

### 2.6 Current state of the entry (governs *what* to classify, not similarity)

| # | Input | Use |
|---|---|---|
| 41 | `entry_type` / `contra_status` / `fund_transfer_status` / `cross_post_status` | A potential transfer only gets "link opposite or convert to regular". Types already fixed by a human aren't re-proposed. |
| 42 | Open side already set (`*_ledger_guid` on the unlocked side) | Like trades: a filled value the classifier disagrees with becomes a `conflict`, never an overwrite. |
| 43 | User-typed narration (non-blank `narration`) | Never overwritten. Becomes a narration *example*. |
| 44 | `tally_voucher_id`, `deleted` | Excluded from classification, used as history (pushed). |

### 2.7 Masters (the candidate pools, never features)

- The company's **external ledgers** (`!isBank && !isCash && linkGroup === null`), filtered by the group roles of the field.
- The company's **cash ledgers**.
- **Companies** linked to this company by an intercompany link.
- **Intercompany links** between this company and the target company (identified by our half's ledger GUID; each ledger is on at most one link, so that GUID names the link and is rename-proof).
- The **target company's external ledgers** (cross-posting head).

---

## 3. Outputs — what the classifier decides

### 3.1 Decision tree

```
entry
 └─ T  type ∈ { normal, contra, cashContra, fundTransfer, crossPosting }
     ├─ normal        → L  counterpart ledger (own company, external)
     │                  N  narration
     ├─ contra        → O  opposite entry (same company)          [deterministic]
     │                  N  narration
     ├─ cashContra    → C  cash ledger (only if company has >1)
     │                  N  narration
     ├─ fundTransfer  → O  opposite entry (other company)         [deterministic]
     │                  P  pair = our half of the link to that company
     │                  N  narration (shared by both entries)
     └─ crossPosting  → X  target company (one we have a link with)
                        P  pair = our half of the link to X
                        H  head = external ledger in company X
                        N  narration (shared with the mirror)
```

### 3.2 Slots (the learner's fields, domain `daybook`)

| Slot / field | Label (what is remembered) | Candidates | How decided |
|---|---|---|---|
| `type` | `normal` / `contra` / `cashContra` / `fundTransfer` / `crossPosting` (a fixed vocabulary, not a GUID) | only the **feasible** types (§3.3) | kNN on history + deterministic priors (§5.1). No name match. |
| `counterLedger` | ledger GUID | company's external ledgers | kNN + name match (category / counterparty / tags vs ledger names). Same engine as trades. |
| `cashLedger` | ledger GUID | company's cash ledgers | Sole candidate ⇒ assign. Else kNN. |
| `opposite` | entry id | `transfer_candidates` | **Deterministic, not learnt**: one candidate ⇒ it, several ⇒ chips (by narration signature, as at import), none ⇒ stays `potential` and waits. |
| `transferPair` | our-half ledger GUID of a link | links between own company and the opposite's company | Sole link ⇒ assign. Else kNN (e.g. Family Loan vs Add-on Card link to the same company). |
| `crossPostCompany` | company GUID | companies linked to own company | kNN (category / tags / holder name / account kind). Name match of tags / comment vs company names. |
| `crossPostPair` | our-half ledger GUID | links between own company and the target company | Sole link ⇒ assign. Else kNN. |
| `crossPostHead` | ledger GUID **in the target company** | target company's external ledgers | Same as `counterLedger`, but company = target. Shares examples with `counterLedger` through the 0.6 name-transfer discount where heads have the same name across companies. |
| `narration` | narration **template** (§4) | templates seen in history + built-in ones | kNN over templates, then rendered for this entry. |

Dependent slots carry the chosen **type** (and, for the cross-posting slots,
the **target company**) as a feature. So "Swiggy as a normal expense in
company A" and "Swiggy cross-posted to company B" are remembered separately.

### 3.3 Feasibility gates (deterministic, before voting)

| Type | Feasible only if |
|---|---|
| normal | always |
| contra | ≥1 same-company opposite candidate (#35) **or** the narration names a same-company account (#29) |
| cashContra | the company has ≥1 cash ledger, **and** the narration has cash keywords (#28) or history says so |
| fundTransfer | ≥1 other-company opposite candidate (#36) or the narration names an account in another company, **and** ≥1 link to that company (#39) |
| crossPosting | the company has ≥1 intercompany link (#39) |

A type that fails its gate never gets a vote and never shows as a chip.

### 3.4 Executing an accepted output

Each accepted type maps to an existing store action. No new write paths:

| Accepted | Store call |
|---|---|
| normal + L | `set_counterpart(entry, L)` |
| contra + O | `merge_contra` / `convert_to_contra(entry, O)` |
| cashContra + C | `convert_to_cash_contra` → then set the cash side |
| fundTransfer + O + P | `convert_to_transfer(entry, O, link)` |
| crossPosting + X + P + H | `convert_to_cross_posting(entry, link, H)` (creates the mirror) |
| N | `set_narration` (propagates to the mirror / transfer partner) |

### 3.5 What "cross-posting" outputs concretely mean

For a payment from company A's bank that belongs to company B:

- Source entry (A): bank (locked) ↔ **A's family-loan ledger for B** = `crossPostPair`.
- Mirror (B): **B's family-loan ledger for A** (the other half of the same link — implied by the pair, not a separate decision) ↔ **head in B** = `crossPostHead`.
- Narration: one, shared.

So cross-posting takes three real decisions (X, P, H). P is almost always
forced, because two companies usually have exactly one link.

---

## 4. Narration as an output

Narration is free text, not a master. Three ways to produce it, cheapest first:

1. **Blank** (today's default). The push falls back to the statement
   narration. Always valid.
2. **Expense comment** when the report has one (already offered at expense
   import).
3. **Learned template.** When a user writes a narration, we reverse-substitute
   the entry's own field values into the existing `@mention` vocabulary
   (`MentionInput` / `bulk_apply_narration_template`). For example,
   "Rent for May 2026 – Mehta" on an entry whose counterparty is "MEHTA" and
   date is May 2026 becomes `Rent for @Month – @Counterparty`. The template
   (hashed) is the **label**, so kNN picks a template for a new similar entry,
   and it is rendered with that entry's values.
   - A template with no `@` field left (a fixed text such as "Electricity bill")
     is still a valid label.
   - A narration that is unique, with nothing to generalise, is stored as an
     example but will rarely win the vote. That's fine.
   - Saved ⭐ narration templates (`narrationTemplates.ts`) are seeded as
     candidates.

Narration is only ever **suggested** (ghost text + chip). It is not a
required slot, so it never blocks "reviewed".

---

## 5. How the engine is reused

### 5.1 Type decision (the new part)

`learn::knn::classify` works unchanged, with `Candidate { id: "crossPosting",
name: "Cross-posting" }` etc. and **name weight 0** (keywords empty). Cold
start has no history, so we add **priors** as pseudo-scores before the
auto-assign test:

- transfer detection names an account / waiting signature → contra or fundTransfer **prior 1.0**: auto, as today
- cash keywords + cash ledger → cashContra prior 0.5: suggestion
- otherwise normal prior 0.3: suggestion only, until history exists

The type slot uses **stricter** auto thresholds (e.g. score ≥ 0.8,
share ≥ 0.75), because a wrong non-normal type creates mirrors and links.

### 5.2 Per-slot feature bags (first cut; weights to tune on live data)

| Namespace | counterLedger / crossPostHead | type | crossPostCompany | pairs |
|---|---|---|---|---|
| `cp` counterparty name (text) | 1.0 | 0.6 | 0.6 | 0.3 |
| `vpa` / `ifsc` / `acct` (exact) | 0.8 | 0.5 | 0.5 | 0.3 |
| `chan` channel (cat) | 0.4 | 0.5 | 0.2 | 0.2 |
| `dir` direction (cat) | 0.5 | 0.4 | 0.2 | 0.3 |
| `acc` account GUID (exact) | 0.3 | 0.5 | 0.6 | 0.5 |
| `acck` account kind (cat) | 0.2 | 0.4 | 0.5 | 0.5 |
| `cat` expense category (text) | 1.0 | 0.6 | 0.8 | 0.2 |
| `tag` expense tags (text) | 0.6 | 0.4 | 0.8 | 0.3 |
| `cmt` expense comment (text) | 0.4 | 0.2 | 0.4 | — |
| `narr` particulars leftovers (text) | 0.4 | 0.3 | 0.2 | — |
| `holder` add-on holder (text) | 0.2 | 0.4 | 0.8 | 0.6 |
| `amt` bucket, `round`, `recur`, `dom` | 0.2 each | 0.3 each | 0.1 each | — |
| `type` chosen type (cat) | 0.5 | — | — | 0.5 |
| `tco` target company (exact) | 0.6 (head only) | — | — | 0.6 |
| `co` own company (exact) | 0.2 | 0.3 | 0.4 | 0.4 |

**Name keywords** (matched against ledger names): counterparty name, category,
tags, expense payee, FY tokens. **Required phrases** are off by default (bank
narrations rarely contain a ledger's exact words). Trades uses them, the Day
Book probably shouldn't.

### 5.3 Ordering within one entry

`type` → (`crossPostCompany` →) `crossPostPair` / `transferPair` / `cashLedger`
→ `counterLedger` / `crossPostHead` → `narration`. A slot that depends on an
undecided parent stays undecided, and only shows chips once the parent is chosen.

---

## 6. Review and learning

### 6.1 States

Reuse `learn_assignments.state` as is: `auto`, `suggested`, `conflict`,
`reviewed`, plus `routine` if we add per-company standards (e.g. "bank
charges → Bank Charges", "interest → Interest Received"). Entry status, as
on trades: `toAssign` / `toReview` / `reviewed`.

### 6.2 Rewards

Same as trades (`learn::rewards_for`, `db::learn::record`, exact un-review via
stored rewards). New points:

- A **type override** (auto said crossPosting, user picked normal) penalises
  `crossPosting` for that context.
- Accepting the type does not count as accepting its dependent slots. Each
  slot is rewarded on its own.
- Manual Day Book edits made outside the review flow (inline ledger pick,
  ⋮ conversions, bulk "set external ledger") also call `record` as `Manual`.
  Otherwise most real decisions would never teach the model.

### 6.3 Bootstrapping from existing data

Every entry a human already finished is a labelled example. Backfill once (and
on demand):

- pushed / valid normal entries → `type=normal` + `counterLedger`
- merged contras → `type=contra`
- cash contras → `type=cashContra` + `cashLedger`
- linked fund transfers → `type=fundTransfer` + `transferPair`
- posted cross-postings → `type=crossPosting` + `crossPostCompany` + `crossPostPair` + `crossPostHead` (the head from the mirror)
- non-blank narrations → `narration` templates

All of them at reward `Manual` (+1), so the classifier is useful on day one.

---

## 7. Edge cases to keep in mind

- **Potential transfers** (`contra_status` / `fund_transfer_status` = `potential`)
  reject open-side classification. The classifier only offers "link opposite
  (O)" or "type = normal".
- **`clearedByUser`** transfer detection: the user rejected a transfer, so
  treat it as a negative prior for contra / fundTransfer on this entry.
- **Add-on card statements**: the holder name (raw column #7) usually *is*
  the cross-posting signal.
- **OD accounts**: direction semantics are the same (locked side), but deposits
  are repayments. The account-kind feature covers this.
- **Refunds / reversals**: suggest the original's ledger (#34).
- **Splits**: one bank line covering two heads (half personal, half business)
  is out of scope. Our double entry is two-sided, so it would need a new
  multi-line entry kind.
- **Pushed** entries and their partners are read-only: never classified, only learnt from.
- **Mirrors whose head was cleared**: re-propose `crossPostHead` on the
  *source's* review row.

---

## 8. Open questions (need your call before code)

1. **Do auto values write to the entry before review?** Trades writes auto
   values into the group immediately (reviewed later). In the Day Book, writing
   the counterpart flips `status` to `valid`, which makes the entry pushable.
   Options:
   - (a) keep verdicts only in `learn_assignments` until accepted
     (recommended for type and cross-posting);
   - (b) write normal-entry counterparts immediately but add "reviewed" to the
     push gate.
2. **Should a non-normal type ever auto-apply**, or always need one keystroke?
   Today's import already auto-merges a detected contra / transfer. Keep that,
   and make learned crossPosting / cashContra suggestion-only?
3. **Review UI**: a dedicated "Classify Bank" screen reusing `ReviewLayout` /
   `SlotReview` (as Classify Trades does), or chips inline in the Day Book
   counterpart cell (as CLAUDE.md sketches)? Or both: inline chips, plus a
   review queue filter `status:toReview`?
4. **Narration templates**: is reverse-substituting into `@` fields what you
   want, or should narration simply be "nearest past narration verbatim" /
   "expense comment" for now?
5. **Routine rules per company** (bank charges, interest, GST on charges):
   worth a routine-ledger panel like trades?
6. **Cross-posting target with several links** to the same company (Family
   Loan *and* Add-on Card): is the link choice driven by account kind (the
   add-on card's statement → Add-on link) or does it really vary? If it's
   account-driven, it can be deterministic.
7. **Expense-preview counterpart**: should the same classifier run on the
   expense import preview's matched rows (with the report's category / tags)
   before they are saved?
