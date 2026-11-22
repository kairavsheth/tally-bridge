# 05 — Reviving Auto-Classification (Human-in-the-Loop)

## Status at v1.0.0 (2026-11-22)

Re-checked against `main` @ `9ef6cb9` (tag v1.0.0). Open items map to [DECISIONS.md](DECISIONS.md) (`D-…`) or [TASKS.md](TASKS.md) (`T-…`). The original 2026-09-30 text below is kept for history; its line numbers are stale.

The parked rules engine was **removed**. Classification is now the `learn/`
kNN assignment learner (shared with trades) behind **Classify Bank**
(`daybook/`, `commands/bank_classify.rs`; design `docs/daybook-classifier.md`,
which deliberately has no rule tables). It never applies silently: confident
values are filled as `auto` but stay *to review*, and push requires every
entry reviewed.

| Point | v1.0.0 | Next |
| --- | --- | --- |
| Flaw 1 company scope | **Superseded** — examples are per company; GUIDs embed the company | — |
| Flaw 2 narration-only signals | **Done** — counterparty, VPA, IFSC, channel, direction, account, amount band, recurrence, expense + phone inputs (no day-of-month) | — |
| Flaw 3 resolve by GUID | **Done** | — |
| Flaw 4 regex case | **Obsolete** | — |
| Flaw 5 apply to existing | **Done** (`classify_bank_entries` rerun; seed import) | — |
| Flaw 6 `classified_by` | **Partial** (per-slot state / reason in `learn_assignments`; no badge or filter) | D-DECIDEDBY |
| Step 1 features / counterparty | **Done** (`daybook/narration.rs`); not persisted, few tests | D-COUNTERPARTY-FILTER, T-18 |
| Step 2 explicit rules | **Superseded** by design | D-PINRULE |
| Step 2 history / category | **Done** (kNN with abstain thresholds; category facet) | — |
| Step 2 structural heuristics | **Partial** (channel tags, cash contra, transfers) | D-STARTER |
| Step 3 tiers | Suggest tier **done**; no true auto tier | D-TRUST |
| Step 3 feedback | **Done** (signed rewards, exact un-review) | — |
| Step 4 review queue | **Mostly done** ("Needs you", Home counts, similar decisions); no anomaly badges | D-ANOMALY |
| Step 5 rails: amount limit | Moot while nothing auto-accepts | D-ANOMALY / D-TRUST |
| Step 5 rails: first occurrence, transfers | **Covered** (abstains; type only proposed) | — |
| Step 5 rails: locked period | Open | D-LOCK |
| Step 5 push gate | **Done, stricter** (all must be reviewed) | — |
| Step 5 undo | **Partial** (per-slot un-review; no bulk) | T-17 |
| Step 5 explainability | **Done** (reasons + similar decisions) | — |
| Implementation 1–7 | Done or superseded (Rules screen gone) | — |

---

Classification is where most of the clicks go (`02` §3: ~4 interactions per
entry). This is a design for bringing the parked engine back in a way that
removes clicks **without** removing accountability.

## What exists today (parked)

| Piece | State | Location |
| --- | --- | --- |
| `rules` table (pattern, match_kind, ledger_guid/name, voucher_type, enabled, auto_apply) | Schema only, always empty | `db/sql/0001_initial.sql` |
| `classification_history` table | Schema only, never written | `0001_initial.sql:49` |
| Matcher (contains / exact / regex, first match wins) | Works, tested (2 tests) | `rules/mod.rs` |
| Suggestion combiner (rule → history) | Stub. History is an exact-string match. | `classify/mod.rs` |
| Rule CRUD commands | `NotImplemented` / empty | `commands/rules.rs` |
| Import-time application | Wired: auto-apply fills the open side, else `metadata.suggested` | `db/store.rs:848-867` |
| Expense-time hint | Wired, runs on the category/particulars text | `commands/expense.rs:148-189` |
| Rules screen | Commented out | `src/app.tsx`, `features/rules/RulesView.tsx` |
| **Day Book display of suggestions** | **Missing**. Nothing renders `metadata.suggested`. | `features/classify/*` |

## Design flaws to fix before reviving

1. **Rules aren't company-scoped.** A ledger GUID belongs to one Tally
   company. A global rule would write company A's GUID into company B's
   entry. Add `company` (nullable = "all companies, resolve by ledger
   **name** per company").
2. **Matching uses narration text only.** Real signals are richer: direction
   (Dr/Cr), amount (exact or range), bank account, day-of-month, and the
   **counterparty** hidden inside UPI/NEFT/IMPS strings.
3. **Rules reference the ledger by name/GUID captured at creation.** Resolve
   by GUID at apply time, and flag the rule as broken if the GUID is gone.
4. **Regex is case-sensitive while contains/exact are not** (`rules/mod.rs:42-47`).
   That's surprising for non-technical users. Default regex to `(?i)`.
5. **Rules are applied once, at import.** Entries imported before a rule
   existed never benefit. Rules need an "apply to existing unclassified
   entries" action (preview → confirm).
6. **Auto-apply entries are indistinguishable from manual ones.** Nothing
   records *who* decided. Add `classified_by` (`user` | `rule:{id}` |
   `history` | `expense`) and `classified_at` for audit, filtering and undo.

## Proposed engine

### Step 1: Normalise the narration into features

A pure function `classify::features(entry) -> Features`:

- `channel`: UPI / NEFT / IMPS / RTGS / ACH / NACH / ATM / POS / CHQ / INT / CHG …
- `counterparty`: the payee/payer name or VPA extracted per channel pattern
  (e.g. `UPI/DR/412345678901/SWIGGY/YESB/swiggy@ybl/…` → `swiggy`,
  `swiggy@ybl`). Store the extraction on the entry (`metadata.counterparty`)
  so users can filter on it.
- `tokens`: the narration with reference numbers, dates, amounts and
  masked/unmasked account digits stripped. Replace the
  `narration_key` TODO at `classify/mod.rs:65`.
- `direction`, `amount`, `bank_guid`, `company`, `day_of_month`, and the
  expense `category`/`tags` when enriched.

### Step 2: Candidate sources, in priority order

1. **Explicit rules** (user-authored, company-scoped). Match on any feature:
   counterparty equals, token contains, channel, direction, amount range,
   account.
2. **Learned history.** Every manual classification writes
   `(company, counterparty|token_key, direction) → ledger_guid` with a count
   and last-used date. Suggest the dominant ledger when its share is at least
   80 % and the count is at least 2.
3. **Expense category mapping.** Learn `category → ledger` per company from
   past expense imports.
4. **Structural heuristics** (no learning needed): bank charges
   (`CHG`, `GST ON`, `SMS CHARGES`), interest (`INT PD`), ATM → cash contra
   (already exists), tax payments (`CBDT`, `GSTN`), card bill payments →
   add-on card ledger / contra.

### Step 3: Confidence tiers → UI behaviour

| Tier | Criteria | Behaviour |
| --- | --- | --- |
| **Auto** | An explicit rule with `auto_apply`, *or* history with ≥ 5 uses, 100 % agreement, same direction | Filled in. Marked `classified_by = rule/history`. Shown with a subtle "auto" badge. Included in the push. **Reviewable in bulk** via a `classified:auto` filter. |
| **Suggest** | A rule without auto_apply, or history with ≥ 80 % agreement | Ghost-filled in the ledger cell. **Enter/Tab accepts** (1 keystroke), typing overrides. |
| **None** | Anything else | Manual, as today. |

Accepting or overriding feeds back into history. Overriding an **auto**
classification decrements that source's confidence. After K overrides a rule
is flagged for review.

### Step 4: The review queue (replaces "scroll the Day Book")

A focused view that shows only entries needing a human:
incomplete → suggested (unconfirmed) → potential transfers → anomalies (first
time this counterparty was seen, or an amount above 3× the counterparty's
median). Keyboard: `Enter` accept, `↓` next, `/` pick another ledger,
`r` "make a rule from this". The rule dialog is prefilled with the extracted
counterparty, direction and chosen ledger. Its preview shows how many
existing unclassified entries it would classify.

### Step 5: Safety rails (human in the loop)

- **Never auto-apply** to: amounts above a per-company threshold, the first
  occurrence of a counterparty, transfers between our own accounts
  (contra/transfer detection has priority), or any entry in a locked period.
- **Push gate:** add a count of "auto-classified, not yet reviewed" to the
  push summary. Optionally require an explicit "I've reviewed N auto entries"
  tick.
- **Undo:** `classified_by` makes it possible to revert every entry a rule
  touched, until they're pushed.
- **Explainability:** hovering a suggested or auto ledger shows *why*
  ("Rule #12: counterparty = swiggy → Food Exps" / "History: 14 of 14 times").

## Implementation order

1. Migration: `rules.company`, `rules.direction`, `rules.counterparty`,
   `rules.amount_min/max`, `rules.priority`; `ledger_entries.classified_by`,
   `classified_at`; rebuild `classification_history` keyed as above.
2. `classify::features` + counterparty extraction (pure, table-driven, with
   heavy tests from real narrations in the repo's test fixtures).
3. Implement `list_rules`/`save_rule`/`delete_rule` +
   `apply_rules_to_unclassified(preview|commit)`.
4. Write history on every manual classification (`set_counterpart`,
   bulk-set, expense enrichment).
5. Day Book: render suggestions (ghost value + Enter to accept) and the auto
   badge; add filters `classified:auto|rule|history|user`.
6. Review queue view + "make rule from this".
7. Un-comment the Rules screen (Alt+R).

**Expected effect:** for a household or proprietor book, 70–90 % of monthly
bank lines are recurring counterparties. After one or two months of history,
the review cost drops from ~4 interactions per entry to ~1 keystroke for
suggestions and 0 for auto entries (bulk-reviewed).
