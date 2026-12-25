# Side-by-side test builds

A test build of Tally Bridge, for example from the `llm-center` branch, can run
on the same PC as the installed app without touching the installed app's data,
and the installed app's updater never replaces it.

## Build

- **CI**: Actions › *Build & release* › *Run workflow*, then pick the branch.
  On any branch other than `main`, the workflow builds only the test variant and
  keeps the installers as a workflow artifact named `…-windows-test`. It never
  publishes a release. Only `main` publishes (see `release.yml`).
- **Locally**: `npm run tauri build -- --config src-tauri/tauri.test.conf.json`.

`src-tauri/tauri.test.conf.json` is merged over `tauri.conf.json`:

| | Installed app | Test build |
| --- | --- | --- |
| App id (`identifier`) | `com.tallybridge.app` | `com.tallybridge.test` |
| Data folder (Windows) | `%APPDATA%\com.tallybridge.app` | `%APPDATA%\com.tallybridge.test` |
| Name / install folder / Start-menu entry | Tally Bridge | Tally Bridge Test |
| Updater | release feed | off: no endpoints, no updater artifacts, and the UI skips every check (`VITE_BUILD_CHANNEL=test`, `.env.test`) |

Everything the app keeps lives in the data folder, so the test build has its
own of each: the encrypted database, the vault (its own passkey enrolment), the
recovery code, the mobile-sync identity and spool, and the webview's storage.
The title bar says **TEST BUILD**.

## What it still shares, and what to watch

- **Tally itself.** Both builds talk to the same Tally (`localhost:9000` unless
  changed in Settings › Tally connection). A push from the test build writes
  real vouchers into the real books. Point it at a copy of the company, or at
  a test company, before pushing anything, or don't push from it.
- **Phones.** Pairing is separate: a phone paired with the installed app isn't
  paired with the test build. Pair a test phone build (Kharcha's side-by-side
  app id) from the test build's Settings › Mobile devices. Both listeners can run
  together: the second one to start takes the next free port (47563 + up to 10),
  and the phone finds its own desktop by the pinned certificate.
- **Starting data.** To test with real data, export a backup from the installed
  app (Settings › Back up & recover) and restore it in the test build with the
  recovery code. The restore only writes into the test build's own data folder.
  A restore keeps the old backup's sync identity out, so phones pair again.
- **Removing it.** Uninstall *Tally Bridge Test*, then delete
  `%APPDATA%\com.tallybridge.test`. The installed app is unaffected.
