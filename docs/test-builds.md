# Side-by-side test builds

A test build of Tally Bridge, for example from the `llm-center` branch, can run
on the same PC as the installed app without touching the installed app's data,
and the installed app's updater never replaces it.

## Build

- **CI**: Actions › *Build & release* › *Run workflow*, then pick the branch.
  On any branch other than `main`, the workflow builds only the test variant and
  keeps the installers as a workflow artifact named `…-windows-test`. It never
  publishes a release. Only `main` publishes (see `release.yml`): the `release`
  job runs only on `main` and is the only job with write access and the
  updater signing secrets; the `test-build` job has read-only access and no
  secrets. A branch can edit `release.yml`, so the file alone can't stop a
  changed copy: **keep `TAURI_SIGNING_PRIVATE_KEY` and its password in a GitHub
  Environment limited to `main`** (Settings › Environments, deployment
  branches = `main`, and reference it with `environment:` on the `release`
  job). That repository setting is the owner's to make.
- **Locally**: `npm run tauri build -- --config src-tauri/tauri.test.conf.json`.

`src-tauri/tauri.test.conf.json` is merged over `tauri.conf.json`:

| | Installed app | Test build |
| --- | --- | --- |
| App id (`identifier`) | `com.tallybridge.app` | `com.tallybridge.test` |
| Data folder (Windows) | `%APPDATA%\com.tallybridge.app` | `%APPDATA%\com.tallybridge.test` |
| Name / install folder / Start-menu entry | Tally Bridge | Tally Bridge Test |
| Mobile sync port / mDNS name | 47563 (+10 fallbacks) / machine name | 47583 (+10) / machine name + " (test)" |
| Writes to Tally | every Bridge company | only companies marked as test companies |
| Updater | release feed | off: no endpoints, no updater artifacts, and the UI skips every check (`VITE_BUILD_CHANNEL=test`, `.env.test`) |

Everything the app keeps lives in the data folder, so the test build has its
own of each: the encrypted database, the vault (its own passkey enrolment), the
recovery code, the mobile-sync identity and spool, and the webview's storage.
The title bar says **TEST BUILD**.

## What it still shares, and what to watch

- **Tally itself.** Both builds talk to the same Tally (`localhost:9000` unless
  changed in Settings › Tally connection) and read every company the same way.
  **Writes are guarded**: the test build refuses every push, new stock item,
  ticker edit and ledger-link write unless the company is ticked under
  *Settings › Companies › Test companies* (none is at first, so it writes
  nothing). The guard fails closed: it is on from launch, before the database is
  unlocked, and a test-companies setting it can't read allows nothing. Tick
  only a dummy company or a copy of the books.
- **Phones.** Pairing is separate: a phone paired with the installed app isn't
  paired with the test build. Pair a test phone build (Kharcha's side-by-side
  app id) from the test build's Settings › Mobile devices. Both listeners can run
  together on their own ports (the test build starts at 47583, clear of the
  installed app's 47563–47573), so a test build started first never takes the
  installed app's port, and the phone finds its own desktop by the pinned
  certificate.
- **Starting data.** To test with real data, export a backup from the installed
  app (Settings › Back up & recover) and restore it in the test build with the
  recovery code. The restore only writes into the test build's own data folder.
  A restore keeps the old backup's sync identity out, so phones pair again.
- **Removing it.** Uninstall *Tally Bridge Test*, then delete
  `%APPDATA%\com.tallybridge.test`. The installed app is unaffected.
