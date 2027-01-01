# Usage statistics (PostHog)

Tally Bridge can send anonymous usage events to PostHog. It sends **nothing**
unless a key is configured. No key is kept in this repository. A key comes from
the Sources link (setting `telemetry.posthogKey`, step 2 of the plan) or from
the build environment (`TALLY_BRIDGE_POSTHOG_KEY`, optional
`TALLY_BRIDGE_POSTHOG_HOST`). The user can switch it off in **Settings ›
Usage statistics** (`telemetry.enabled`). Switching it off clears anything still
queued.

## What is sent

Only event names, counts, durations, flags and words from a fixed list in the
code (`src-tauri/src/telemetry.rs`, `Value`). **Never** names, amounts, account
numbers, references, notes, ledger or company names, the people a payment
was with (`input.people`), the place it was for (`input.place`), how it was
shared (`input.parts`), or mail / SMS
text. Each
install has a random id (`telemetry.installId`, 32 hex characters, made only
once a key exists). Person profiles are off (`$process_person_profile: false`).
Every event carries `$geoip_disable: true`, so PostHog does no IP-based
location lookup. **The PostHog project must also have "Discard client IP
data" switched on** (Project settings), or PostHog still stores the sender's
IP; that setting belongs to the project's owner. Every event carries `build` (`real` / `test`, from the app identifier) and
`app_version`, so test builds (see `docs/test-builds.md`) are kept apart.

| Event | Properties |
| --- | --- |
| `bridge_unlocked` | — |
| `bridge_rows_collected` | `source` (sms / manual / mail), `accepted`, `stale`, `locked`, `rejected` |
| `bridge_sync_failed` | `error_kind` |
| `bridge_statement_imported` | `kind` (file / passbook / splitwise), `rows`, `skipped` |
| `bridge_entry_reviewed` | `entry_kind` (normal / contra / cashContra / fundTransfer / crossPosting / split / other), `outcome` (accepted / suggestion / changed) — one per entry, from every review path: the entry panel, bulk actions (per entry), a type change, a manual transfer link and a split |
| `bridge_action_undone` | — |
| `bridge_push_done` | `kind` (bank / trade), `vouchers`, `failed` |
| `bridge_push_failed` | `kind`, `error_kind` |
| `$exception` | `$exception_type` = panic, the source file (path cleaned to `src/…`) and line |

`outcome`: `accepted` = every value kept the classifier's own proposal (also
when picked as its chip), `suggestion` = at least one value is another of its
suggestion chips, `changed` = at least one value was picked or typed by hand
(a manual transfer link and a split are always `changed`).

`error_kind` is one of network / locked / refused / protocol / timeout / other.
The phone's events (`kharcha_*`) were agreed with the Kharcha side and are
sent by the phone itself.

## How it is sent

Events queue in memory (at most 500) and are posted to PostHog's `/batch/`
endpoint every 30 seconds. A network failure, a 429 or a 5xx requeues them; any
other 4xx (a bad or revoked key) drops the batch rather than re-posting it
forever. A panic is captured
without blocking.
