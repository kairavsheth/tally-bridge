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
numbers, references, notes, ledger or company names, or mail / SMS text. Each
install has a random id (`telemetry.installId`, 32 hex characters, made only
once a key exists). Person profiles are off (`$process_person_profile: false`).
Every event carries `build` (`real` / `test`, from the app identifier) and
`app_version`, so test builds (see `docs/test-builds.md`) are kept apart.

| Event | Properties |
| --- | --- |
| `bridge_unlocked` | — |
| `bridge_rows_collected` | `source` (sms / manual / mail), `accepted`, `stale`, `locked`, `rejected` |
| `bridge_sync_failed` | `error_kind` |
| `bridge_statement_imported` | `kind` (file / passbook / splitwise), `rows`, `skipped` |
| `bridge_entry_reviewed` | `entry_kind` (normal / contra / cashContra / fundTransfer / crossPosting / split / other), `outcome` (accepted / changed) |
| `bridge_action_undone` | — |
| `bridge_push_done` | `kind` (bank / trade), `vouchers`, `failed` |
| `bridge_push_failed` | `kind`, `error_kind` |
| `$exception` | `$exception_type` = panic, the source file (path cleaned to `src/…`) and line |

`error_kind` is one of network / locked / refused / protocol / timeout / other.
The phone's events (`kharcha_*`) were agreed with the Kharcha side and are
sent by the phone itself.

## How it is sent

Events queue in memory (at most 500) and are posted to PostHog's `/batch/`
endpoint every 30 seconds; a failed post requeues them. A panic is captured
without blocking.
