# Bank classifier seed — instructions for the Claude Code CLI agent

You are asked to produce **starting knowledge** for Tally Bridge's bank
auto-classifier (design: `docs/daybook-classifier.md`) from the **historical
vouchers in a live Tally**. Tally Bridge itself has no history yet. You write
one JSON seed file, which the user imports in the app (Settings → Bank
classifier → Import seed…).

## Ground rules

- **Read-only against Tally.** Only *export* requests (`<TALLYREQUEST>Export`)
  to the configured endpoint (default `http://localhost:9000`). Never send an
  Import / Alter / Create / Delete request.
- **Privacy.**
  - The seed is real financial data. Write it **outside the repository** (e.g.
    `~/tally-bridge-seed/daybook-seed-<date>.json`).
  - Never `git add` it. Never paste it into a PR, an issue or a chat log.
  - Don't print voucher contents beyond small samples while debugging.
- **GUIDs, not names.**
  - Every company, ledger and link is referenced by its Tally **GUID**. Names
    are display labels only.
  - Master GUIDs are `{company GUID}-{master id}`, so a GUID never crosses
    companies.
  - Take GUIDs from Tally's own export (`<GUID>` on the master), never invent
    them.
- **Don't guess.** A voucher you can't classify confidently with the rules
  below is **skipped and counted** (report the counts by reason), never forced
  into a type.
- Verify every request shape against the live Tally before bulk use. The app's
  verified envelopes in `src-tauri/src/tally/xml.rs` are the reference
  (`ledgers_request`, the company list).

## What to fetch

Per company the user names (or every open company):

1. **Company GUID + name** (as the app's company list request does).
2. **Ledgers:** GUID, name, parent group, the group lineage, `<BANKDETAILS>`
   account no, and the `LINKEDCOMPANY` / `LINKEDLEDGER` UDFs (intercompany
   links; their values are the counterpart's GUIDs).
   - Classify each ledger as **bank / bankOd / cash / familyLoan / addonCard /
     external**.
   - Use the user's group roles if they give them (setting
     `masters.groupRoles`), else the group names (Bank Accounts, Bank OD A/c,
     Cash-in-Hand, Family Loans, Add-on Cards …).
   - **Ask the user when the grouping is ambiguous.**
3. **Vouchers** over the requested period (default: the last two complete
   financial years), via a Day Book / Voucher collection export.
   - Per voucher: GUID, date, voucher type, narration, and every
     `ALLLEDGERENTRIES.LIST` (ledger name, amount, `ISDEEMEDPOSITIVE`).
   - Bank lines also carry `BANKALLOCATIONS.LIST`: transaction type,
     instrument number / date, unique reference, payee / favouring name. Keep
     these; they are the closest thing to the bank's own text.

## How to turn vouchers into records

**Sign convention.** In Tally a bank ledger **debited** (money in) is a
statement **cr** (deposit); a bank ledger **credited** is a statement **dr**
(withdrawal). `amount` is positive paise (`round(|amount| × 100)`).

Only vouchers with **exactly one bank / bankOd / addonCard line and exactly one
other line** are used. Skip and count the rest ("multi-line"). One record =
one such bank line.

Classify each one:

| Other line's ledger | Type | Decision fields |
|---|---|---|
| external ledger of the same company | `normal` | `counterLedger` |
| another bank / bankOd ledger of the same company | `contra` | `contraAccount` (context only) |
| cash ledger | `cashContra` | `cashLedger` |
| familyLoan / addonCard ledger whose link points to company B, **and** company B has a bank voucher on the same date, same amount, opposite direction against B's half of that link | `fundTransfer` | `transferCompany`, `transferPair` (= the ledger in *this* voucher) |
| familyLoan / addonCard ledger linked to company B, **and** company B has a voucher on the same date, same amount, of B's half of the link against an **external** ledger of B (not a bank) | `crossPosting` | `crossPostCompany`, `crossPostPair` (= the ledger in *this* voucher), `crossPostHead` (= B's external ledger) |
| familyLoan / addonCard with no matching counterpart voucher in B | skip | count as "unpaired link" |

- **Links** come from the `LINKEDCOMPANY` / `LINKEDLEDGER` UDFs. If those are
  empty, ask the user before pairing by ledger names.
- **Duplicates:** if two candidate counterpart vouchers match, skip both
  ("ambiguous pair").
- **Fund transfers** produce a record **for each side**, from each company's
  own bank voucher.

**Bank-side text for `particulars`.** Use the best available, in this order:

1. the bank allocation's own text (payee / favouring name + transaction type +
   instrument / UTR);
2. the voucher narration.

Set `particularsSource` to `"bankAllocation"` or `"narration"` accordingly.
Also put the voucher **narration** in `narration` verbatim (it becomes a
narration-template example). If it is empty, use `""`.

Bank allocations are often just Tally's defaults (favouring = the ledger
name) and carry no bank text. **When the user supplies old bank / card
statements, prefer them** — see the next section.

## With old statements (preferred)

The classifier's features come from the **statement's** particulars, so
records built from real statement rows teach far better than voucher text.

- Map each statement file to its bank ledger by account / card number
  (`<BANKDETAILS>`). One record = one **statement row**; `particulars` = the
  row's narration / description, `particularsSource: "statement"`,
  `reference` = its Chq./Ref. no, and on card statements `cardHolder` = the
  primary / add-on customer name (the app uses it as a feature, as on a live
  entry). `date` / `amount` / `direction` are the row's.
- **Match** a row to a voucher line on that ledger: same amount and
  direction, nearest date within ±5 days. Several same-day same-amount rows
  are paired only when their candidate vouchers have the same counter side —
  else skipped ("ambiguous"), unless each row's own recurring identifier (VPA,
  payee, standing-instruction / account number, ≥ 2 unanimous earlier
  records) picks exactly one candidate.
- **Gross-up vouchers** (commission / dividend + TDS, salary + EPF + HRA,
  redemption + gain, pay − loan recovery): the counter ledger is the
  dominant opposite-side line (≥ 65 % of that side, unique). Equal splits
  (one payment across five funds) are skipped.
- **Net-effect vouchers** (several rows booked as one, e.g. fuel + surcharge
  waiver, three same-merchant card swipes): accept only a **unique** set of
  2–5 rows within ±3 days of the voucher that sums exactly to it, all of one
  merchant (a surcharge-waiver row may attach), with no exactly cancelling
  dr / cr pair (a bounce or returned transfer carries no booking). Every row
  of the set gets the voucher's decision.
- **Transfers whose other side is not in Tally**: a fund transfer is still
  recorded (both sides) when the other company's **statement** has the
  opposite row (same amount, opposite direction, ±4 days, unique), or — for
  a period without that statement — when the row's narration names the other
  company's account (masked / full number).
- **Add-on card rows booked in the holder's own company** (holder's add-on
  ledger against an expense, nothing on the card's company side): a
  `crossPosting` to the holder's company — pair = the card company's ledger
  linked to the holder's add-on ledger, head = the holder's expense.
- **Patterns over one-offs**: group the records by account, direction,
  counterparty identity (VPA, else payee words + any account / card number
  the narration names) and card holder. In a group of ≥ 5 whose dominant
  decision has ≥ 80 %, drop the minority (one-offs / likely mistakes) and
  count them as `patternOutlier`. Smaller or genuinely split groups keep
  every record, so the classifier abstains there instead of guessing.
- Rows with no booking at all (refund pairs, EMI / GST lines never entered)
  are skipped: there is nothing to learn from them.

## Output format (version 1)

```json
{
  "format": "tally-bridge.daybook-seed",
  "version": 1,
  "generatedAt": "2026-10-20T10:00:00+05:30",
  "source": { "endpoint": "http://localhost:9000", "from": "2024-04-01", "to": "2026-03-31" },
  "companies": [ { "guid": "…", "name": "…" } ],
  "ledgers": [
    { "guid": "…", "company": "<company guid>", "name": "…", "parent": "…",
      "kind": "bank|bankOd|cash|familyLoan|addonCard|external",
      "linkedCompany": "<guid or null>", "linkedLedger": "<guid or null>" }
  ],
  "records": [
    {
      "ref": "tally:<voucher GUID>:<bank ledger GUID>",
      "company": "<company guid>",
      "account": "<bank ledger guid>",
      "date": "2025-05-03",
      "direction": "dr",
      "amount": 1250000,
      "particulars": "NEFT MEHTA PROPERTIES N123456789",
      "particularsSource": "bankAllocation",
      "reference": "N123456789",
      "cardHolder": null,
      "voucherType": "Payment",
      "narration": "Rent May 2025 - Mehta",
      "decision": {
        "type": "normal",
        "counterLedger": "<ledger guid>"
      }
    }
  ],
  "skipped": { "multiLine": 0, "unpairedLink": 0, "ambiguousPair": 0, "unknownLedger": 0 }
}
```

`decision` holds only the fields of its type:

- `normal`: `counterLedger`
- `contra`: `contraAccount`
- `cashContra`: `cashLedger`
- `fundTransfer`: `transferCompany`, `transferPair`
- `crossPosting`: `crossPostCompany`, `crossPostPair`, `crossPostHead`

All values are GUIDs, and every GUID must appear in `ledgers` / `companies`.

## Before handing over

- [ ] Every record's `company`, `account` and decision GUIDs resolve in `companies` / `ledgers`.
- [ ] Each fund transfer has its two records. Each cross-posting's head belongs to `crossPostCompany`.
- [ ] Report to the user:
  - record counts per company × type;
  - the `skipped` counts;
  - a few anonymised samples per type;
  - anything you asked them or assumed.
- [ ] The file is outside the repository and not staged.

The app re-validates everything against its own cached masters on import.
Records it can't resolve are skipped and listed, not guessed.
