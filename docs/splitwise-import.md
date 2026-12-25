# Splitwise import (Bank › Splitwise import, Alt+W)

Shared expenses tracked in Splitwise are booked through **one Splitwise
ledger** in Tally. Two sources post to it, and what is left on it is always
your Splitwise balance:

| Money / fact | Where it comes from | Booking |
| --- | --- | --- |
| A bill you paid for the group | your **bank statement** (Daybook) | Dr Splitwise · Cr Bank |
| A friend settles up with you | your **bank statement** (Daybook) | Dr Bank · Cr Splitwise |
| You settle up with a friend | your **bank statement** (Daybook) | Dr Splitwise · Cr Bank |
| **Your share** of any group expense (whoever paid) | **this import** | Dr expense head · Cr Splitwise |

Splitwise ledger = what you paid − your shares ± settle-ups = your Splitwise
balance ("you are owed ₹X" = X Dr in Tally).

![How it cancels out](splitwise-import/6-diagram.png)

## Steps

1. **Once:** create a ledger (e.g. *Splitwise*) under Sundry Debtors / Loans &
   Advances. The screen remembers it per company (setting
   `splitwise.prefs.<company GUID>` = `{ledgerGuid, member, startFrom}`) and
   preselects a lone ledger named "Splitwise".
2. **Bank side:** on the Daybook, book every Splitwise money movement in your
   bank to the Splitwise ledger (it is an ordinary external ledger there).
3. **Shares:** in Splitwise, open the group (or friend) → *Export as
   spreadsheet*. On Bank › Splitwise import pick the CSV, the company, the
   Splitwise ledger and **which member column is you** (guessed from the
   company's name; remembered). Optional **Start from** date: earlier rows are
   left out and their net is shown as the ledger's opening on that date.
4. **Check the rows** (tabs *To import · Type your share · Left out · All*).
   Type a share to correct one; 0 leaves a row out.
5. **Review →** the statement import's own preview (a newer export repeats every
   old row — those are skipped as duplicates). **Confirm & Save**, and the
   Daybook opens on the new entries to choose each expense head (the Splitwise
   category is a classifier input). Push as usual: each is a Journal voucher.

## The export format

No official spec; this matches the exports seen in the wild. The dummy
example used in the screenshots:

```
Date,Description,Category,Cost,Currency,Kishan Desai,Arjun Mehta,Priya Nair

2026-12-01,Villa booking,Hotel,36000.00,INR,24000.00,-12000.00,-12000.00
2026-12-02,Dinner at the wharf,Dining out,5400.00,INR,-1800.00,3600.00,-1800.00
2026-12-02,Scooter rental,Car,2400.00,INR,1600.00,-800.00,-800.00
2026-12-03,Groceries,Groceries,1850.00,INR,0.00,-925.00,925.00
2026-12-03,Cruise tickets,Entertainment,6000.00,INR,1000.00,1000.00,-2000.00
2026-12-04,Beach shack lunch,Dining out,3150.00,INR,-1050.00,-1050.00,2100.00
2026-12-05,Airport cab,Taxi,1800.00,INR,1800.00,-900.00,-900.00
2026-12-08,Arjun Mehta paid Kishan Desai,Payment,10000.00,INR,-10000.00,10000.00,0.00
2026-12-10,Priya Nair paid Kishan Desai,Payment,9000.00,INR,-9000.00,0.00,9000.00

2026-12-23,Total balance, , ,INR,6550.00,-1075.00,-5475.00
```

* Each member cell = that member's **net** for the row: paid − share (each row
  sums to zero; ± a paisa per member of Splitwise rounding is accepted).
* **Settle-ups** are rows under the *Payment* category ("A paid B").
* The last row, **Total balance**, is each member's balance.

## How your share is worked out (`ingest::splitwise::infer`)

Paid and share are not printed separately, only their difference.

| Row shape | Result |
| --- | --- |
| Exactly one member positive (one payer) | the payer paid the whole cost → share = paid − net (`expense`, or `notInvolved` when 0) |
| Several payers, you not positive | assumed you paid nothing → share = −net (note says so) |
| Several payers, you among them | **Type your share** — Review is blocked until typed |
| A refund (negative cost) | worked out as the mirror of an expense; your share is negative and books as a deposit back onto the Splitwise ledger |
| Every net zero | `notInvolved` (type a share if it was yours) |
| Settle-up | left out — the bank has it |
| Other currency than the file's main one | left out — Tally Bridge books rupees |
| Before the start date | left out — part of the opening |

## What it reuses

`ingest::splitwise::build` turns the booked rows into a `ParsedStatement`
(one withdrawal of your share per row; a negative share — a refund split with
you — is a deposit; no balances), and `preview_splitwise` runs
`commands::import::preview_parsed` with `PreviewSource::Splitwise`: no
opening-balance continuity (the Splitwise ledger also carries your bank
entries — the screen's balance card is the check instead) and no contra /
fund-transfer / cash detection. `confirm_import` saves it like any statement
(file hash `splitwise:<sha256>`, skipped by the statement-account learner) and
then `db::splitwise::enrich_statement` writes each row's Splitwise category to
`metadata.expense` (`source: "splitwise"`).

## Known limits

* A row edited in Splitwise after it was imported (new share or description) is
  a **new** row next time; the old entry stays — delete it on the Daybook.
* Shares in another currency are not imported.
* Several groups → several exports, each imported separately into the same
  ledger; each file's balance card covers only that group.
* Not yet tried against a real Splitwise export or a live Tally.
