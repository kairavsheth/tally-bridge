# In-app updates

Tally Bridge checks for a newer version itself and installs it on request
(Settings › General › **Updates**, plus an info strip under the title bar when
one is available). Built on the Tauri updater plugin
(`tauri-plugin-updater` + `tauri-plugin-process`; frontend `src/lib/updater.ts`,
`src/features/settings/UpdatesSection.tsx`).

## How it works

- **Feed**: `plugins.updater.endpoints` in `src-tauri/tauri.conf.json` —
  `https://github.com/kairavsheth/tally-bridge/releases/latest/download/latest.json`
  — this repo's own latest release (the repo must be public so installed
  copies can read it).
- **When**: 20 s after launch and every 6 hours, unless the user unticks
  *Check for updates automatically* (browser storage `app.autoUpdateCheck`),
  and on *Check for updates*. That request is the only network traffic; nothing
  downloads until the user clicks *Install … and restart*.
- **Install**: download (progress shown) → `lock_database` (closes the
  encrypted DB cleanly) → run the installer in `passive` mode → the app restarts
  on the new version and asks to unlock. The updater uses the same installer kind
  the copy was installed with (`windows-x86_64-msi` / `-nsis` in `latest.json`).
- **Trust**: every update bundle is signed with the release key; the app only
  installs one whose signature matches `plugins.updater.pubkey`.

## One-time setup (before the first release with the updater)

1. **Signing key** — on your own machine (never commit it):
   ```sh
   npm run tauri signer generate -- -w ~/.tauri/tally-bridge-updater.key
   ```
   Pick a password. Keep the `.key` file and password safe (e.g. a password
   manager): **if the key is lost, installed copies can never auto-update again**
   — they'd need a manual reinstall.
2. Paste the **public** key (the contents of `tally-bridge-updater.key.pub`)
   into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`, replacing
   `REPLACE_WITH_UPDATER_PUBLIC_KEY`, and commit that.
3. Repo secrets (tally-bridge → Settings → Secrets and variables → Actions):
   - `TAURI_SIGNING_PRIVATE_KEY` — the contents of the private `.key` file
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` — its password

The workflow publishes with the built-in `GITHUB_TOKEN` (no extra token), and
fails with a clear message while the key or public key is missing.

## Shipping an update

Unchanged: bump the version in `tauri.conf.json`, `Cargo.toml` and
`package.json`, merge to `main`. The workflow publishes `v<version>` with the
installers, their `.sig` files and `latest.json` as a release of this repo; installed
copies see it at their next check.

**v1.0.0 has no updater**, so copies on 1.0.0 must install the first updater
release by hand once; every later version arrives in-app.
