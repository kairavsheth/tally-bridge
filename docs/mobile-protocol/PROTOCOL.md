# Tally Bridge mobile sync protocol, version 1

Normative wire contract between the txnTracker Android app ("phone") and the
Tally Bridge desktop app ("desktop"). Words MUST / SHOULD / MAY are used in the
RFC 2119 sense. The files next to this one (`fixtures/`, `merchant_key_cases.json`,
`direction_table.json`) are part of the contract. Where this document and
`plan.md` disagree, the Decisions section of the plan wins.

Conventions: JSON, UTF-8, field names camelCase. Money is integer paise (`i64`),
never floats. Unknown response fields MUST be ignored by the receiver; unknown
request fields SHOULD be ignored by the desktop. A field marked "required" MAY
still be `null` only where the table says "nullable".

## 1. Transport and identity

- HTTPS on the LAN only. TLS 1.3 preferred, 1.2 minimum.
- Both sides use self-signed certificates and pin the peer. There is no CA trust
  and **no hostname check** (the desktop's address changes); the pin replaces it.
  Certificate validity dates are not checked either.
- **Cert pin** = SHA-256 of the certificate's DER encoding, written as 64
  lowercase hex characters. Written `certSha256` below.
- The phone verifies the desktop's `certSha256` against the value learned from
  the QR code (and stored in `sync_state`) on every connection.
- The desktop requests (but does not require at the TLS layer) a client
  certificate. On every route except `POST /v1/pair` the desktop computes the
  SHA-256 of the presented client certificate and looks it up in `devices`:
  missing or unknown -> `401 unknownDevice`; known but revoked -> `403 revoked`.
  (Doing this at the application layer lets the phone receive a proper error
  envelope.) `POST /v1/pair` accepts a connection with no known client cert.
- The desktop listener runs whenever the app is open, locked or not. While the
  desktop is **locked** (database key not in memory) it can authenticate
  devices but cannot read the database, so: `POST /v1/hello` answers normally
  with `desktopState: "locked"` (section 3.2); `POST /v1/txns` is spooled
  (section 3.3, HTTP 202); `POST /v1/pair`, `GET /v1/changes` and
  `GET /v1/reference` answer `503 locked`. Authentication is unchanged while
  locked: an unknown or revoked client cert gets `401 unknownDevice` /
  `403 revoked` exactly as when unlocked. (Implementation note: this requires
  the pinned-cert allowlist, with device ids, to live outside the encrypted
  database, e.g. a small file the desktop rewrites on pair/revoke.)
- All routes are under `/v1/`. Request and response bodies are
  `application/json`. `GET` routes have no body.
- Timestamps `serverTime`, `txnAt`, `receivedAt`, `confirmedAt` are epoch
  milliseconds (UTC). `txnDate` is a local calendar date `YYYY-MM-DD` in India
  time (IST, UTC+05:30), derived on the phone. The desktop matches on `txnDate`.

## 2. Pairing and discovery

### 2.1 QR payload

Shown by the desktop, desktop unlocked, after the user picks a company. The QR encodes this JSON object as a UTF-8 string:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| v | integer | yes | QR payload version; `1`. |
| desktopName | string | yes | Display name of the desktop (machine name). |
| addrs | string[] | yes | Every LAN IP address of the desktop (IPv4 dotted or IPv6 literal without brackets). At least one. |
| port | integer | yes | TCP port of the HTTPS listener. |
| certSha256 | string | yes | Pin of the desktop certificate (section 1). |
| token | string | yes | One-time pairing token: 128 random bits as 32 lowercase hex characters. Valid 5 minutes, single use. |

Example: `{"v":1,"desktopName":"ACCOUNTS-PC","addrs":["192.168.1.20","192.168.1.34"],"port":47650,"certSha256":"<64 hex>","token":"9f4c2a7e5b1d83606c7a2e4f1b9d0a35"}`

### 2.2 mDNS

Service type `_tallybridge._tcp` (domain `local.`), instance name = `desktopName`,
port = listener port. TXT records:

| Key | Value |
| --- | --- |
| v | `1` (protocol integer) |
| fp | First 8 bytes of `certSha256` as 16 lowercase hex characters. The phone picks the service whose `fp` matches its stored pin. |

Address fallback order on the phone: last address that worked, mDNS result,
addresses from the QR, address typed in Settings. mDNS is a hint only; the pin
is what authenticates.

## 3. Routes

| Route | Auth | Purpose |
| --- | --- | --- |
| POST /v1/pair | pairing token | Enrol a device. |
| POST /v1/hello | client cert | Version handshake, device status, current `seq`. Safe to repeat. |
| POST /v1/txns | client cert | Push up to 200 transactions. |
| GET /v1/changes?since=n | client cert | Desktop-owned state of this device's transactions. |
| GET /v1/reference?since=n | client cert | Accounts, categories, companies, similar-entry examples. |

A sync run is: hello, push in pages, changes (until `hasMore` is false),
reference (until `hasMore` is false); stop at the first failure. If hello says
`desktopState: "locked"` the phone still pushes (the rows are spooled), then
skips changes and reference and shows "Desktop is locked, will apply when
unlocked". A `503 locked` from changes/reference/pair means "try later".

### 3.1 POST /v1/pair

Request:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| protocol | integer | yes | Protocol the phone speaks (`1`). |
| token | string | yes | Token from the QR. |
| deviceName | string | yes | Human label, e.g. "Kishan's Pixel 8". 1 to 80 chars. |
| appVersion | string | yes | Semantic version of the app. |
| certDerBase64 | string | yes | The phone's self-signed client certificate, DER, standard base64. The desktop computes the pin itself and stores it in `devices.cert_sha256`. The TLS client cert presented in the handshake, if any, MUST be the same certificate. |

Response 200:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| protocol | integer | yes | Desktop protocol (`1`). |
| deviceId | string (UUID) | yes | Id assigned to this device. |
| desktopName | string | yes | Echo of the QR value. |
| company | object `{guid, name}` | yes | The company chosen at pairing (Tally company GUID). |
| minAppVersion | string | yes | Lowest app version the desktop accepts. |
| serverTime | integer | yes | Epoch ms. |

Errors: `tokenInvalid`, `tokenExpired`, `tokenUsed`, `rateLimited`,
`protocolMismatch`, `badRequest`, `locked`. A used token is consumed on the first
successful pair and never reusable.

### 3.2 POST /v1/hello

Request:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| protocol | integer | yes | Protocol the phone speaks. |
| appVersion | string | yes | App version. |
| rulesVersion | string | yes | Version of the bundled SMS rule set (for display and support). |
| deviceName | string | no | Current label; desktop updates `devices.name`. |
| smsBodySync | boolean | no | Whether this phone sends raw SMS bodies. Informational; the desktop does not rely on it. |

Response 200:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| protocol | integer | yes | Desktop protocol. |
| minAppVersion | string | yes | Lowest accepted app version. |
| deviceId | string (UUID) | yes | This device's id. |
| desktopState | string | yes | `unlocked` or `locked`. |
| deviceStatus | string | yes | `active` (a revoked device gets `403 revoked` instead, so this is always `active`). |
| desktopName | string | yes | |
| company | object `{guid, name}` | when unlocked | Absent when locked (read from the database). |
| seq | integer | when unlocked | Current desktop change sequence. **Absent when locked** (the sequence lives in the database); the phone keeps its stored cursors and must not treat absence as a reset. |
| serverTime | integer | yes | Epoch ms, for display only; no logic may depend on clock agreement. |
| txnSources | array of string | no | The `facts.source` values this desktop accepts, e.g. `["sms","manual","mail"]`. Sent whether locked or not. **Absent from older desktops**, which accept only `sms` and `manual`: the phone MUST treat a missing list as `["sms","manual"]` and keep rows of any other source queued (not refused, not errors) until a hello lists it. A row with a source the desktop doesn't accept makes the whole `POST /v1/txns` page fail with `400`. |
| inputFields | array of string | no | The optional Input fields this desktop reads beyond the original set, e.g. `["people", "place", "parts"]`. Sent whether locked or not. **Absent from older desktops**, which would quietly drop such a field: the phone MUST leave out every Input field the list doesn't name. When a hello first lists a field, the phone sends a new `rev` of each unpushed, confirmed payment that has it, so nothing entered earlier is lost. |

If `request.protocol != desktop protocol`, or `appVersion < minAppVersion`:
`426 protocolMismatch`.

### 3.3 POST /v1/txns

Request `{ "txns": [Txn, ...], "accounts": [AccountProposal, ...] }`. `txns`
has 1 to 200 elements; more is `400 badRequest`. `accounts` is optional (absent
= empty) and carries the phone's account-binding proposals (below). The device
is identified by its client certificate, not by a body field.

Two outcomes, by desktop state:

- **Unlocked:** `200` with per-row acks (below).
- **Locked:** the desktop checks only the JSON shape and the 200 cap
  (`400 badRequest` otherwise), seals the raw request body into an on-disk
  spool and answers `202 Accepted` with `{"status": "spooled", "spooledCount": n}`
  (`n` = number of txns in the request). There is no per-row ack: the rows are
  delivered but **not applied**. `accounts` rides in the spooled body like
  everything else; its `accountAcks` are never delivered in this path. On the
  next unlock the desktop replays the spool in arrival order through the normal
  processing below (idempotent by uuid+rev), then deletes it. If the spool would exceed its cap (64 MB total)
  the answer is `507 spoolFull` and nothing from that request is stored.

Phone delivery state per txn: `pending` (rev > everything the desktop has
confirmed or spooled), `spooled` (a 202 covered this rev), `applied`.
`synced_rev` advances **only** on an applied confirmation: an `accepted` or
`stale` ack, or (for spooled rows, whose acks are never delivered) a `/v1/changes`
entry whose `receivedRev` covers the rev. A 202 records `spooled_rev = rev` so
the same rev is not re-sent needlessly; the row shows "delivered, waiting for
desktop unlock". A row is re-sent when `rev > spooled_rev`, or when the phone
has seen no `receivedRev` for it after the desktop reports `unlocked` and a
reasonable time has passed; re-sending is always harmless.

Txn:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| uuid | string (UUIDv4) | yes | Phone-generated identity of the transaction, stable forever. |
| rev | integer >= 1 | yes | Phone's revision counter for the row. Bumped on every change to `input` or to `facts` (re-parse); 1 on creation. |
| facts | Facts | yes | Parsed facts. Sent with every push (the row is sent whole). |
| input | Input | yes | User input, owned by the phone. |

Facts (written by the phone's parser, never edited by the user):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| source | string | yes | `sms`, `manual` or `mail` (a bank's payment alert mail, read for the phone; only to a desktop whose hello lists it, section 3.2). A row the phone folded from an SMS and a mail for one payment says `sms` and carries both `sms` and `mail`. |
| institution | string | nullable | Bank/issuer display name from the SMS rule (or the mail's bank); null for manual. |
| accountTail | string | nullable | Last 4 (or more) digits of the account/card; null for manual cash. |
| accountKind | string | yes | `bank`, `creditCard`, `debitCard`, `prepaid`, `wallet`, `upi`, `unknown`. |
| amountPaise | integer > 0 | yes | Absolute amount, paise (hundredths of `currency` when it isn't INR). |
| direction | string | yes | `cr` (money in) or `dr` (money out). |
| directionSource | string | no | How `direction` was decided: `table` (listed `transactionType` or income flag, or the user for manual rows), `keyword` (inferred from exactly one side's keywords in the SMS body), `fallback` (no or conflicting keywords, `dr` assumed). Default `table` when absent. Section 9. |
| currency | string | no | ISO 4217; default `INR`. A non-INR row is matched to the statement's INR line as below ("Another currency"). |
| txnDate | string | yes | Local calendar date `YYYY-MM-DD`. |
| txnAt | integer | yes | Epoch ms of the transaction (SMS-stated time if parsed, else SMS received time, else entry time). |
| counterpartyRaw | string | nullable | Counterparty text as extracted (engine field `pos`). |
| merchantKey | string | yes | Output of the merchant-key function (section 8). |
| reference | string | nullable | UTR / RRN / cheque number from the SMS (engine field `network_reference_id`). |
| refType | string | nullable | Engine's `network_reference_type` (e.g. `upi`, `imps`, `neft`); free text, informational. |
| balancePaise | integer | nullable | Balance after the transaction, if the SMS stated one. Signed. |
| patternUid | string | nullable | Engine pattern id that parsed the SMS. |
| sms | object | no | Raw SMS. Present only if the per-device switch allows it (default on). Absent/null for manual rows. |
| mail | object | no | The bank alert mail, for `mail` rows and folded rows. Absent otherwise. |
| fx | object | no | Only on a non-INR row: the phone's INR estimate at a reference rate. Added 2026-12-30; an older desktop ignores it. |

`facts.sms`: `{ "sender": string, "body": string, "receivedAt": integer }`.

`facts.mail`: `{ "sender": string, "subject": string, "receivedAt": integer,
"messageId"?: string, "body"?: string }`. `sender` is the From address,
`receivedAt` epoch ms. `messageId` is the mail's `Message-ID` header, so a copy
of one alert in two mailboxes is recognisable. `body` is plain text, present
only if the per-device body switch allows it, and at most **4,096 characters**:
the phone truncates; a longer body makes the desktop reject that row only
(`rejected`, `invalidField`).

A `mail` row is matched exactly like an `sms` row (binding by institution and
tail, then reference, amount and date). It waits for the statement like any
other phone row; nothing is created in the Daybook before the statement is
imported. A later rev that changes `source` (the phone folding an SMS into a
mail row: `mail` -> `sms`, `facts.sms` added) is a matcher-facts change: the
link is released and matching re-runs.

`facts.fx`: `{ "inrPaise": integer > 0, "rateDate": "YYYY-MM-DD" }`: the
foreign amount at the reference rate published for `rateDate` (from Sources,
on or before `txnDate`). It is an estimate, never what the card was charged.
The phone sends the row again (bumping `rev`) when the estimate first arrives
or changes; a change of `currency` or `fx` is a matcher-facts change.

**Another currency.** A non-INR row never equals the statement's INR line, so
the desktop looks among the account's entries on the same side dated from one
day before to five days after `txnDate`: an entry whose narration prints the
currency code beside the foreign amount (`USD 14.99`) is the match; else, with
`facts.fx`, the one entry within −3 % … +6 % of `inrPaise` (the card network's
rate plus the bank's markup sit a little above the reference rate). Two that
fit are a tie (`tie`); none waits for the statement (`awaitingStatement`)
until it covers those five days, then `foreignCurrency` (the user links it by hand).
The bank's separate markup and GST lines are not matched to the row.

Facts are written only by the phone's parser, never by the user, but they may
change when the phone re-parses a stored SMS (e.g. after an app update ships
fixed rules). The phone then bumps `rev` like any other change. On an accepted
rev whose `facts` differ from the stored ones, the desktop **always replaces
the stored facts**, but releases the link and re-matches **only when a fact the
matcher reads changed**: the account (`institution`, `accountTail`,
`accountKind`), `amountPaise`, `txnDate`, `direction`, or `reference`. A change
to any other fact (counterparty, merchantKey, balance, sms, patternUid,
directionSource, ...) leaves the link in place. Releasing a link removes the
mobile enrichment (`metadata.expense` where `source = "mobile"`, and
`metadata.mobile`) but never undoes a slot the user already reviewed on
Classify Bank. If the linked entry is pushed, the push is `locked` /
`voucherPushed` and nothing changes, facts included.

AccountProposal (top-level `accounts` element; one per distinct account in the
request, keyed by `accountKind:accountTail`):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| accountKey | string | yes | `accountKind + ":" + accountTail`, e.g. `creditCard:4321`. Must equal the two fields below. |
| institution | string | nullable | Issuer display name, as in the txns' `facts.institution`. |
| accountKind | string | yes | accountKind enum (section 7). |
| accountTail | string | yes | Last 4 or more digits. |
| proposedLedgerGuid | string | yes | The Tally ledger GUID the phone proposes for this account. |

The desktop **auto-accepts** a proposal (creating a `mobile_accounts` binding
with `source = "phone"`) only when all of these hold: no binding exists for
the account yet; the ledger exists and belongs to the device's company; and the
ledger's cached bank account number agrees with `accountTail` on at least 4
trailing digits (the same mask-aware rule as `ingest::entity`). Anything else
goes to the Devices work list as a pending binding for the user to resolve; the
phone's rows for that account stay `unbound` until then. A proposal never
changes an existing binding.

Without a proposal the desktop **auto-binds** an account when exactly one bank /
bank-OD / add-on-card ledger fits its tail (account number on 4+ trailing digits,
or the tail in the ledger's name): in the device's own company, else, when no
ledger of that company fits at all, in exactly one other company, and there
only on the account number with the bank's name in the ledger's name (a
name-only fit could be a relative's card with the same last four). A joint
account is a ledger only in its primary holder's company, so another holder's
phone binds there (since 2026-12-30; the binding stays keyed by the device's
company). The desktop's work list offers every company's ledgers too.

Processing order within a request: `accounts` first,
then `txns`, so a row can match in the same request that binds its account.

Input (owned by the phone; the desktop treats it as read-only):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| reviewState | string | yes | `needsDetails`, `autoFilled`, `confirmed`, `notExpense`. |
| givenName | string | nullable | What the user calls it ("Swiggy dinner"). |
| categoryId | integer | nullable | Desktop category id (from `/v1/reference`). Mutually exclusive with `proposedCategory`. |
| proposedCategory | string | nullable | Name of a new category created on the phone. The desktop creates it (or reuses a case-insensitive match) and returns its id in the ack. |
| onBehalfOf | string | nullable | Tally company GUID the spend was made on behalf of. Must be a company in `/v1/reference` `companies`. Never an intercompany pair. |
| notes | string | nullable | Free text. |
| tags | string[] | yes | May be empty. |
| kind | string | nullable | `expense`, `income`, `ownTransfer`, `cashWithdrawal`, `notMine`. |
| receiptType | string | no | For money received (`direction` `cr`): `income` or `settlement` (a refund, split, reimbursement or cashback that offsets spending). Absent or null when not chosen or not a receipt. When `settlement`, `categoryId`/`proposedCategory` name the expense category it offsets. |
| settlementReason | string | no | With `receiptType` `settlement`: `refund`, `split`, `reimbursement`, `cashback`, `other`. Free text, informational; receivers MUST tolerate other values. |
| deleted | boolean | yes | Phone-side soft delete. |
| deletedReason | string | nullable | Reason, when `deleted` is true. |
| people | People | no | Who the payment was with or for (see *People* below). Sent only to a desktop whose hello lists `people` in `inputFields`. Absent or null: nobody was asked or said. |
| place | Place | no | The family place the payment was for (see *Place* below). Sent only to a desktop whose hello lists `place` in `inputFields`. Absent or null: no place. |
| parts | Part[] | no | The payment is borne by two sides (see *Parts* below). Sent only to a desktop whose hello lists `parts` in `inputFields`. Absent or null: not shared. |

People (`input.people`):

```json
"people": {
  "with": [
    { "name": "Asha", "company": null },
    { "name": "Ravi", "company": "<Tally company GUID>" }
  ],
  "for": "ride"
}
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| with | Person[] | yes | Who was there besides the payer (never listed). Empty = the person said they were alone ("Just me"). At most 10, no repeats (case ignored). |
| with[].name | string | yes | As typed or picked: one line, trimmed, at most 60 characters. |
| with[].company | string | nullable | The Tally company GUID when the person is a family member with a company in `/v1/reference` `companies`, picked from that list on the phone. Null for anyone else; never guessed from the name. A GUID that isn't one of the desktop's companies is treated as a name only. |
| for | string | no | Why they were asked: `ride`, `split` or `other`. The desktop reads these words; anything else counts as `other`. |

- **Not a split amount, not `onBehalfOf`.** `people` says who was there, not
  who owes what (shares stay with Splitwise), and doesn't make a payment
  someone else's. The desktop only feeds it to its own classifier as a hint;
  it never raises a proposal from it on its own.
- **A bad value never refuses the page.** More than 10 names, a name over 60
  characters, a blank or multi-line name, or a value of the wrong shape: the
  desktop drops the `people` field, keeps the row (acked as usual) and logs
  that it did so, without the names.
- **Identity.** The desktop keys a person on `company` first, then the name
  with case and spacing ignored.
- **Privacy.** Names stay on the desktop: never in logs, error texts or usage
  statistics, and not offered as a narration field (narrations go into Tally).

Place (`input.place`):

```json
"place": { "id": "<place id>", "revision": 3, "name": "Nani's house", "noSplits": false }
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| id | string | yes | The place's id in the family's shared list of named places. What the desktop learns from, so a renamed place keeps what was learned. At most 64 characters, no spaces. |
| revision | integer | yes | The place's revision (1 or more). Per id the desktop keeps the name and `noSplits` of the highest revision it has seen, and shows that name on unpushed entries carrying the place. |
| name | string | yes | One line, trimmed, at most 60 characters. For display only. |
| noSplits | boolean | no | The place's "no splits here" switch at that revision. Absent = false. |

- **Set only from a place the person picked, or the place an order's details
  named.** Never guessed from a location; a withdrawn order detail takes its
  place off; a deleted place becomes null on unpushed payments.
- **Only a name travels.** Never an address, a route, a location or an order
  id: the desktop has no field for them.
- **A bad value never refuses the page.** A missing id, a missing revision or one below 1, a
  name over 60 characters, a blank or multi-line name, or a value of the wrong
  shape: the desktop drops the `place` field, keeps the row and logs that it
  did so, without the name.
- **Only a confirmed row names a place.** The desktop takes a place's name
  and revision only from a confirmed, not-deleted row, and relabels only
  entries that aren't in Tally (nor linked to one that is).
- **Privacy.** Like `people`: a hint for the desktop's own classifier only
  (no proposal of its own), never in logs, error texts or usage statistics,
  and not a narration field.

Parts (`input.parts`):

```json
"parts": [
  { "amountPaise": 60000, "category": "Groceries", "onBehalfOf": "<Tally company GUID>" },
  { "amountPaise": 40000, "category": "Snacks", "onBehalfOf": null }
]
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| amountPaise | integer | yes | This side's share, above 0. The two add up to `facts.amountPaise`. |
| category | string | nullable | The category's **name** as the phone shows it, one line, at most 60 characters. |
| onBehalfOf | string | nullable | Who bears this part: a company in `/v1/reference` `companies`. Null: the person who paid. |

- **Exactly two parts**, on a payment (`direction` `dr`) in rupees.
- **The top-level fields describe the payer's own part.** `onBehalfOf` is null
  and `categoryId` / `proposedCategory` is the category of the part with no
  `onBehalfOf`, so the whole payment never reads as someone else's.
- **Without `parts` in `inputFields`** the phone leaves the field out and says
  the share in `notes`.
- **Only a proposal.** From a confirmed row the desktop proposes a split of the
  matched entry, the other side's part cross-posted to their company; the
  person completes and saves it there. Nothing is proposed when the entry's
  amount differs from the parts' sum, or its company isn't linked to the other
  one.
- **A bad value never refuses the page.** Another number of parts, an amount of
  0 or less, a sum that differs, a blank, multi-line or over-long category, or
  a value of the wrong shape: the desktop drops the `parts` field, keeps the
  row and logs that it did so, without the values. A company that isn't one of
  the desktop's drops all the parts.

**Only phone-confirmed input counts.** `reviewState` is the sole signal of
confirmation; there is no separate flag. The desktop writes phone input into a
ledger entry's `metadata.expense` / `metadata.mobile` **only when
`reviewState` is `confirmed`**. Values with `autoFilled` (pre-filled by the
phone's merchant memory, still awaiting the user's review) and `needsDetails`
are sent and stored in `mobile_txns.input` but are **not applied** to any
entry. `notExpense` and `deleted: true` are also never applied; see the
idempotency section for their effect on an earlier application.

Response 200 (desktop unlocked):

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| acks | Ack[] | yes | One per request element, same order. |
| accountAcks | AccountAck[] | yes | One per request `accounts` element, same order; empty when the request had none. |
| seq | integer | yes | Desktop sequence after processing this page. |
| serverTime | integer | yes | Epoch ms. |

Ack:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| uuid | string | yes | |
| rev | integer | yes | Highest rev the desktop now holds for this uuid (equals the request rev for `accepted`; may be higher for `stale`). |
| status | string | yes | `accepted`, `stale`, `locked`, `rejected`. |
| reason | string | nullable | Machine reason. Null for `accepted`. For `stale`: `alreadyHaveRev`. For `locked`: `voucherPushed`. For `rejected`: one of `invalidField`, `unknownCategory`, `unknownCompany`, `unknownLedger`, `uuidConflict`, `deviceMismatch`. |
| message | string | nullable | Human text for logs and the Needs-attention list. |
| categoryId | integer | nullable | For `accepted` rows whose input carried `proposedCategory`: the id assigned. Otherwise null. |

AccountAck:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| accountKey | string | yes | Echo of the proposal's key. |
| status | string | yes | `bound` (proposal auto-accepted, binding created); `pendingReview` (not auto-acceptable, sent to the desktop work list); `alreadyBound` (a binding already exists and is kept; `ledgerGuid` is the existing one); `rejected` (proposal malformed, ignored). |
| ledgerGuid | string | nullable | The ledger now bound (`bound`, `alreadyBound`); null otherwise. |
| reason | string | nullable | Null for `bound` and `alreadyBound`. For `pendingReview`: `tailMismatch` (the ledger's bank account number disagrees with, or does not show, 4 trailing digits of the tail), `ledgerNotInCompany`, `unknownLedger`. For `rejected`: `invalidField` (bad enum, `accountKey` not matching kind:tail, missing field). |

The phone treats `bound` / `alreadyBound` as final (the binding also arrives in
`/v1/reference` `accounts`), `pendingReview` as "waiting for the desktop user"
and `rejected` as a bug to surface. It stops re-proposing an account once it
has any ack other than `rejected`.

Response 202 (desktop locked): `{ "status": "spooled", "spooledCount": integer }`.
See `fixtures/txns.response.spooled.json`.

Phone behaviour per status: `accepted` and `stale` -> set `synced_rev` to
max(row rev, ack rev). `locked` -> set `synced_rev = rev`, mark the row
read-only (state also arrives in `/v1/changes`). `rejected` -> do not resend
until the row changes (a rev bump) and show it under Needs attention.

### 3.4 GET /v1/changes?since=n

`since` is a desktop change sequence (`seq`), not a time. First call uses
`since=0`. Returns desktop-owned state of **this device's** transactions whose
`seq > since`, ascending by `seq`, at most 200 per page.

Response 200:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| changes | Change[] | yes | |
| nextSince | integer | yes | The `seq` to pass next. If `changes` is empty, equals the request `since`. |
| hasMore | boolean | yes | True if another page exists. The phone repeats until false. |
| serverTime | integer | yes | |

Change:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| uuid | string | yes | |
| seq | integer | yes | Sequence at which this state was stamped. |
| matchStatus | string | yes | `unbound`, `pending`, `ambiguous`, `matched`, `unmatched`, `duplicate`, `ignored`. |
| matchReason | string | nullable | Why not matched. One of `awaitingStatement`, `noCandidate`, `tie`, `foreignCurrency`, `noBankSide`, `accountUnbound`, `voided`, `dismissed` (the desktop user dismissed it), `rejected` (a spooled row refused on replay, e.g. unknown category; no per-row ack exists in that path, so the phone shows it under Needs attention and must change the row, bumping `rev`, to resend); null when matched. Free to extend, phone shows unknown values generically. |
| entryRef | object | nullable | Present when `matchStatus` is `matched`: `{ entryId: int, date: "YYYY-MM-DD", amountPaise: int, direction: "cr"/"dr", accountTail: string/null, ledgerName: string }`. `entryId` is opaque. No balances and no other companies' data ever. |
| locked | boolean | yes | True when the matched entry has a Tally voucher; the phone shows the row read-only. |
| receivedRev | integer | yes | Highest `rev` of this uuid the desktop has processed into `mobile_txns` (spool replayed). The phone advances `synced_rev` to this. |
| appliedRev | integer | nullable | The `rev` whose confirmed input the desktop last wrote to the entry. |
| ledgerGuid | string | nullable | The bound ledger for this account, if resolved. |
| duplicateOf | string | nullable | uuid of the earlier (this or another device's) transaction this is a duplicate of, when `matchStatus` is `duplicate`. |
| cardFees | object | no | Only when `matched` and the desktop linked the card's fee lines to the entry (a foreign-currency or DCC markup and the GST on it, billed as lines of their own a few days later): `{ markupPaise: int, gstPaise: int, rateBps: int }`, all positive; `rateBps` = the markup's rate on the entry (175 = 1.75 %). What the payment cost in all = `entryRef.amountPaise + markupPaise + gstPaise`. The row is re-stamped when fee lines are linked, deleted or restored, so absent on a later change = no fees linked now. Added 2026-12-30; an older desktop never sends it. |
| cardRefund | object | no | Only when `matched` and the desktop linked card refunds to the entry (the purchase): `{ refundPaise: int, markupPaise: int, gstPaise: int }`, all positive; `markupPaise` / `gstPaise` = the markup and the GST on it credited back with the refund (0 when not). What the payment cost after them = `entryRef.amountPaise + cardFees.markupPaise + cardFees.gstPaise − refundPaise − markupPaise − gstPaise`. Each purchase is refunded once: a refund paid in two parts reports only the first. The row is re-stamped when refunds are linked, deleted or restored, so absent on a later change = no refund linked now. Added 2026-12-30; an older desktop never sends it. |

`matchStatus` meanings: `unbound` the account tail has no ledger yet; `pending`
bound but no entry yet (statement not imported, or window not covered);
`ambiguous` several equally good candidates (needs desktop work list);
`matched` linked to a statement entry; `unmatched` statement coverage extends
past the window and nothing matched; `duplicate` same spend reported by another
device, or by the same device once as an SMS and once as a mail (desktop
fallback for rows the phone did not fold: same match ledger, amount and
direction, and the same reference — on the same device also a masked
reference whose visible last 4+ digits end the other's full reference — or
`txnAt` within 2 minutes; when nothing qualifies, a same-device SMS/mail pair
on the same IST day is taken only when it is the only candidate (mail alerts
can arrive late); among several candidates a reference match wins, then the
nearest `txnAt`, then the earlier arrival; each original absorbs at most one
row of the other source from its own device; two rows of the same source from
one device are never duplicates. A row whose input is `confirmed` (and not
deleted) comes before every unconfirmed one: a confirmed row that arrives later
becomes the original, and the earlier unconfirmed copy (and every copy that
pointed at it) turns `duplicate` of it, letting go of its entry. So a joint
account's quiet backup from a non-manager phone folds into the manager's
answered copy whichever arrives first, unless the backup's entry was already
pushed to Tally (then the backup stays the original). Since 2026-12-30; two confirmed copies
still keep the earlier, so confirm details on one row); `ignored` not for matching (`notExpense`, deleted, or cash/manual with
no bank side).

### 3.5 GET /v1/reference?since=n

Same sequence as `/v1/changes`. Scoped to the device's company. Returns rows
with `seq > since`, ascending across all sections, **at most 500 rows in total
per page**. Capped content: examples cover at most the 2,000 most recent
merchant keys, up to 3 per key. Never contains ledger balances or other
companies' entries.

Response 200:

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| accounts | Account[] | yes | Bindings from the desktop's `mobile_accounts`. |
| categories | Category[] | yes | |
| companies | Company[] | yes | Companies selectable for on-behalf-of. |
| examples | Example[] | yes | Details other paired phones of the same company confirmed. |
| nextSince | integer | yes | Highest `seq` in this page (or `since` if empty). |
| hasMore | boolean | yes | |
| serverTime | integer | yes | |

Account: `seq` int; `id` int; `institution` string; `tail` string; `kind`
accountKind; `ledgerGuid` string; `ledgerName` string; `source` `auto` | `phone` |
`desktop`; `deleted` boolean (tombstone: remove locally).

Category: `seq` int; `id` int; `name` string; `archived` boolean.

Company: `seq` int; `guid` string; `name` string; `deleted` boolean.

Example (all required, `givenName`/`categoryId`/`onBehalfOf` nullable): `seq`
int; `merchantKey` string; `givenName`; `categoryId`; `onBehalfOf`; `tags`
string[]; `accountTail` string nullable; `amountPaise` int; `confirmedAt` epoch
ms. Only confirmed inputs are served. Notes are never included.

## 4. Errors

Every non-2xx response carries the envelope:

```json
{ "error": { "code": "locked", "message": "human readable" } }
```

`code` is a stable machine identifier; `message` is for logs and display. An
error object MAY carry extra fields for specific codes (listed below).

| code | HTTP | Meaning | Extra fields |
| --- | --- | --- | --- |
| locked | 503 | Desktop is locked and the route needs the database: `/v1/pair`, `/v1/changes`, `/v1/reference`. (`/v1/hello` and `/v1/txns` never return it.) Phone shows "Desktop is locked" and retries later. Sent with a `Retry-After: 30` header. | none |
| spoolFull | 507 | Locked desktop's spool is at its 64 MB cap; nothing from this request was stored. Phone keeps the rows `pending` and retries later. | none |
| unknownDevice | 401 | No client cert or its hash is not a paired device. Phone should re-pair. | none |
| revoked | 403 | Device was revoked on the desktop. Phone shows "Revoked", stops syncing, keeps local data. | none |
| protocolMismatch | 426 | Protocol or app version not supported. | `minAppVersion` (string), `desktopProtocol` (int) |
| badRequest | 400 | Malformed JSON, missing field, bad enum, batch over 200, bad `since`. | `field` (string, optional) |
| tokenInvalid | 403 | Pairing token unknown. | none |
| tokenExpired | 410 | Pairing token older than 5 minutes. | none |
| tokenUsed | 409 | Pairing token already consumed. | none |
| rateLimited | 429 | Too many failed `/v1/pair` attempts (suggested: 5 per minute per source address). | `retryAfterSeconds` (int) |
| internal | 500 | Unexpected desktop error. Retry with backoff. | none |

Precedence: `protocolMismatch` (where the request carries a protocol), then
authentication (`unknownDevice`, `revoked`; identical while locked), then
`locked` (for the routes that need the database), then request validation, then
`spoolFull`. Per-row problems in
`/v1/txns` are never HTTP errors; they are ack statuses (unlocked path only).

## 5. Idempotency and conflicts

- Single writer per field: phone writes `facts` (its parser) and `input` (its user); desktop
  writes match state and the account bindings (the phone only proposes). Nothing has two writers, so there is no merge and no
  clock comparison. Each txn has one integer `rev`, bumped by the phone on
  every change to its facts or input.
- The desktop keeps, per `uuid`, the highest `rev` it has accepted. A push
  with `rev` greater than stored is `accepted` and replaces the stored input and facts (facts: see the re-match rule in section 3.3).
  `rev` lower than or equal to stored is `stale`: acknowledged, ignored, and the
  ack reports the stored `rev`. If a request contains the same `uuid` twice,
  they are processed in order of `rev`; the lower is `stale`.
- A `uuid` belongs to the device that first pushed it. Another device pushing
  the same uuid gets `rejected` / `uuidConflict`.
- If the matched entry has a Tally voucher (`tally_voucher_id` set), the push is
  `locked` / `voucherPushed` and nothing changes.
- Re-pushing the same page is always safe, including a page already spooled.
- Spool replay on unlock uses the same rules; rows refused at replay are visible
  only through `/v1/changes` (`matchReason: "rejected"`).
- Matching depends on `facts` only (the account, `amountPaise`, `txnDate`,
  `direction`, `reference`; section 3.3); enrichment depends on `input`.
  When `facts.directionSource` is `fallback` the matcher tries the stated
  direction first and then the opposite one. A row is
  matched and linked whatever its `reviewState`, so the phone can show the
  match badge before the user has added details.
- Effect of `reviewState`/`deleted` on a linked entry: confirmed input is
  (re)written for each newer accepted rev, never after the entry is pushed. If
  a later rev turns the row back to `needsDetails`/`autoFilled`, the link stays
  and the desktop removes only the mobile-written enrichment
  (`metadata.expense` fields where `metadata.expense.source = "mobile"`, and
  `metadata.mobile`). If a later rev makes it `notExpense` or `deleted: true`,
  the desktop also releases the link (entry not pushed) and reports `ignored`
  in `/v1/changes`. An expense report's own `metadata.expense` is never
  overwritten or removed.
- Cursors: `seq` is one monotonic counter on the desktop, stamped on every row
  the phone can pull. The phone stores the last `nextSince` per route only after
  it has fully processed the page.

## 6. Paging

- `POST /v1/txns`: at most 200 txns per request; the phone sends pages in order.
- `GET /v1/changes`: at most 200 changes per page. `GET /v1/reference`: at most
  500 rows per page.
- Both GETs return `nextSince` and `hasMore`; the phone loops until `hasMore`
  is false, passing `nextSince` as the next `since`.

## 7. Enums

| Enum | Values |
| --- | --- |
| direction | `cr`, `dr` |
| directionSource | `table`, `keyword`, `fallback` |
| account ack status | `bound`, `pendingReview`, `alreadyBound`, `rejected` |
| reviewState | `needsDetails`, `autoFilled`, `confirmed`, `notExpense` |
| kind | `expense`, `income`, `ownTransfer`, `cashWithdrawal`, `notMine` |
| receiptType | `income`, `settlement` |
| matchStatus | `unbound`, `pending`, `ambiguous`, `matched`, `unmatched`, `duplicate`, `ignored` |
| accountKind | `bank`, `creditCard`, `debitCard`, `prepaid`, `wallet`, `upi`, `unknown` |
| source (txn) | `sms`, `manual`, `mail` |
| source (account binding) | `auto`, `phone`, `desktop` |
| ack status | `accepted`, `stale`, `locked`, `rejected` |
| delivery state (phone-local) | `pending`, `spooled`, `applied` |
| desktopState | `unlocked`, `locked` |
| deviceStatus | `active` |

Receivers MUST reject an unknown enum value in a request with `badRequest`
(or `rejected`/`invalidField` for a row in `/v1/txns`). Phones MUST tolerate an
unknown value in a response.

## 8. Merchant key (phone-side, fixture-tested)

`facts.merchantKey` is produced by a pure function of `counterpartyRaw`
(nullable), `accountKind` and `accountTail`. The desktop does not recompute it.
Reference vectors: `merchant_key_cases.json`. Algorithm:

1. `s` = text (null -> empty); upper-case (locale-independent); collapse runs of
   whitespace to one space; trim.
2. If `s` contains `@` and no whitespace it is a UPI address: result is the part
   before the first `@`, kept as is (no further stripping; a phone-number VPA
   stays a digit run). Go to step 5.
3. Otherwise repeat until nothing changes:
   a. strip trailing separators and punctuation `[\s\-_/*#:.,]`;
   b. strip a trailing digit run of 6 or more (with separators before it);
   c. strip a trailing country token `IN` or `IND`;
   d. strip one trailing city: NAVI MUMBAI, NEW DELHI, MUMBAI, DELHI, BANGALORE,
      BENGALURU, GURGAON, GURUGRAM, NOIDA, HYDERABAD, PUNE, CHENNAI, KOLKATA,
      AHMEDABAD, JAIPUR, THANE. The city is stripped only when it is the
      **last token(s)** and **at least one other token remains**: `DOMINOS
      MUMBAI` -> `DOMINOS`, but `DELHI DARBAR`, a lone `MUMBAI` and
      `MUMBAI TIFFIN CENTRE` keep their city. Try the longest city phrase that
      ends the text; if it would leave nothing, strip no city at all (so a
      lone `NEW DELHI` is not reduced to `NEW`);
   e. strip one trailing company-suffix token: PVT, LTD, PRIVATE, LIMITED, INDIA.
4. Collapse whitespace; trim.
5. If the result is empty the key is `accountKind + ":" + accountTail`, with
   `unknown` for a missing accountKind and `none` for a missing accountTail
   (e.g. `debitCard:4321`, so ATM withdrawals group per account). Fallback keys
   keep the camelCase accountKind and so can never collide with a normal
   (upper-case) key.

Known limitation: no brand mapping. `BUNDL TECHNOLOGIES PVT LTD` (Swiggy's
legal entity) normalises to `BUNDL TECHNOLOGIES`, **not** `SWIGGY`. That is
expected; the user maps it once and merchant memory handles it.

## 9. Direction (phone-side, fixture-tested)

`facts.direction` is derived from the engine's `ParsedExpenseMessage.transactionType`
and `flags["income"]` by `direction_table.json`, which also carries test cases.

1. A **listed** `transactionType` maps through the table: `credit` -> `cr`,
   `balance` -> not a transaction (never pushed), others (including
   `credit_atm`, a cash withdrawal on a credit card, `cash` (a "cash transaction" debit, set only by a transaction_type_rule), and `default`) -> `dr`.
   `flags["income"] == true` overrides a transaction to `cr`. Result
   `directionSource: "table"`.
2. A **null or unlisted** `transactionType` (and no income flag) is never
   silently `dr`. The phone infers from the SMS body with the keyword lists in
   `direction_table.json` `inference` (case-insensitive whole-word match; cr:
   credited, received, deposited, refund, refunded, reversal; dr: debited,
   withdrawn, spent, paid):
   - only cr keywords -> `cr`, `directionSource: "keyword"`;
   - only dr keywords -> `dr`, `directionSource: "keyword"`;
   - neither, or both sides present -> `dr`, `directionSource: "fallback"`.
     The row also goes to the phone's review queue with a direction toggle.
     Toggling it is a user fix: the phone then sets `directionSource: "table"`
     (the stated direction is now authoritative) and bumps `rev`.
3. Manual rows state the direction themselves: `directionSource: "table"`.

`directionSource` is optional on the wire (default `table`); the desktop stores
it and, for `fallback`, the matcher tries the stated direction first and then
the opposite one. A change of `directionSource` alone does not release a link
(section 3.3); a change of `direction` does.

## 10. Field ownership

| Data | Writer | Reader / notes |
| --- | --- | --- |
| facts (amount, direction, directionSource, dates, account tail/kind, institution, reference, counterparty, merchantKey, sms) | Phone (parser; re-parse bumps rev) | Desktop read-only; stored in `mobile_txns`; shown in RowDetail |
| input (givenName, category, onBehalfOf, notes, tags, kind, receiptType, settlementReason, reviewState, deleted) | Phone, bumping `rev` | Desktop read-only. Applied to `metadata.expense`/`metadata.mobile` only when `reviewState = confirmed` |
| matchStatus, matchReason, entryRef, locked, appliedRev, duplicateOf | Desktop | Phone read-only (via `/v1/changes`) |
| Account binding (institution+tail+kind -> ledger) | Desktop is the store; the phone MAY propose via the `POST /v1/txns` top-level `accounts` array (not via facts) | Auto-accepted only if none exists, the ledger is in the device's company and its bank account number agrees on 4+ trailing digits; otherwise the Devices work list. Result in `accountAcks`; synced down in `/v1/reference` `accounts` |
| Categories | Desktop manages; phone MAY add via `input.proposedCategory` (auto-accepted) | Synced down in `/v1/reference` `categories` |
| Companies | Desktop (Tally) | Synced down, read-only on phone |
| Merchant memory / similar entries | Phones write (via confirmed input); desktop stores and redistributes | `/v1/reference` `examples`; latest confirmed entry per key wins |
| Device record, tokens, certs | Desktop | n/a |

## 11. Versioning

- Protocol version is the integer `1`. It is carried in `/v1/pair` and
  `/v1/hello` requests and responses, in the mDNS TXT `v`, and in the URL
  prefix.
- Backward-compatible changes (new optional fields, new `matchReason` values,
  new error `code`s the phone treats as generic) do not bump it. Breaking
  changes bump the integer and the URL prefix.
- `minAppVersion` is the lowest app version the desktop serves. On mismatch of
  either the protocol integer or the app version the desktop answers
  `426 protocolMismatch` with `minAppVersion` and `desktopProtocol`, and the
  phone shows "update the app".
- **Change (person removed).** A device's person and its company are the same
  thing, so `person` is gone from the `/v1/pair` and `/v1/hello` responses
  (the desktop derives the add-on card holder from the company name). The
  field was never in the QR or in requests. Phones must stop reading it;
  desktops ignore a stray `person` in any request body. Not a version bump
  (the field was only ever read for display).
- **Change (`inputFields`, `people`).** The hello response lists the optional
  Input fields the desktop reads (`inputFields`); `input.people` is the first.
  A phone sends such a field only when listed. Not a version bump (new
  optional fields).
- **Change (`place`).** `inputFields` gains `place` and `input.place` is
  added (a family place's id, revision, name and no-splits switch). Not a
  version bump.
- **Change (`parts`).** `inputFields` gains `parts` and `input.parts` is added
  (a payment borne by two sides, each with its amount, category and company).
  Not a version bump.

## 12. Fixtures

`fixtures/` holds one request/response example per route plus the two error
envelopes. They are normative examples; both repos replay them in tests. The
`certDerBase64` in `pair.request.json` is a placeholder blob, not a parseable
certificate.
