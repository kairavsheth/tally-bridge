// In-app updates (Tauri updater plugin). The app asks the release feed set in
// `tauri.conf.json` (`plugins.updater.endpoints`) whether a newer signed build
// exists; installing downloads it, locks the database (closes it cleanly) and
// runs the installer, which restarts Tally Bridge on the new version.
//
// The only network call is to that feed: once shortly after launch and then
// every CHECK_INTERVAL_MS — unless the user turns automatic checks off
// (Settings › Updates, browser storage `app.autoUpdateCheck`) — and whenever
// they press "Check for updates". Nothing is downloaded without their click.

import { useEffect, useState } from "preact/hooks";
import { getVersion } from "@tauri-apps/api/app";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { lockDatabase } from "./ipc";

/**
 * A side-by-side test build (`npm run tauri build -- --config
 * src-tauri/tauri.test.conf.json`, docs/test-builds.md) never updates itself:
 * the release feed carries the real app, whose installer would replace it.
 */
export const IS_TEST_BUILD = import.meta.env.VITE_BUILD_CHANNEL === "test";

export const CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;
const FIRST_CHECK_DELAY_MS = 20 * 1000;
const AUTO_KEY = "app.autoUpdateCheck";
const DISMISSED_KEY = "app.updateDismissed";

export interface UpdaterState {
  /** This build's version. */
  current: string | null;
  /** A newer release, once a check found one. */
  update: Update | null;
  checking: boolean;
  /** Set when the last check ran (success or not). */
  lastChecked: Date | null;
  /** Download progress while installing: bytes so far / total (if known). */
  installing: { done: number; total: number | null; stage: "downloading" | "installing" } | null;
  error: string | null;
  /** Version whose banner the user dismissed. */
  dismissed: string | null;
}

let state: UpdaterState = {
  current: null,
  update: null,
  checking: false,
  lastChecked: null,
  installing: null,
  error: null,
  dismissed: readStorage(DISMISSED_KEY),
};
const listeners = new Set<() => void>();
let inFlight: Promise<void> | null = null;

function readStorage(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function update(patch: Partial<UpdaterState>) {
  state = { ...state, ...patch };
  listeners.forEach((l) => l());
}

export function autoCheckEnabled(): boolean {
  return readStorage(AUTO_KEY) !== "off";
}

export function setAutoCheck(on: boolean) {
  try {
    localStorage.setItem(AUTO_KEY, on ? "on" : "off");
  } catch {
    /* storage unavailable: keep the default */
  }
  listeners.forEach((l) => l());
}

/** Ask the release feed for a newer version (coalesces concurrent calls). */
export function checkForUpdate(): Promise<void> {
  if (IS_TEST_BUILD) return Promise.resolve();
  if (inFlight) return inFlight;
  if (state.installing) return Promise.resolve();
  update({ checking: true, error: null });
  inFlight = check()
    .then((u) => update({ update: u, error: null }))
    .catch((e) => update({ error: describe(e) }))
    .finally(() => {
      inFlight = null;
      update({ checking: false, lastChecked: new Date() });
    });
  return inFlight;
}

/** Download, close the database, install and restart. */
export async function installUpdate(): Promise<void> {
  const u = state.update;
  if (IS_TEST_BUILD || !u || state.installing) return;
  update({ installing: { done: 0, total: null, stage: "downloading" }, error: null });
  let locked = false;
  try {
    let done = 0;
    let total: number | null = null;
    await u.download((ev) => {
      if (ev.event === "Started") total = ev.data.contentLength ?? null;
      else if (ev.event === "Progress") done += ev.data.chunkLength;
      update({ installing: { done, total, stage: "downloading" } });
    });
    update({ installing: { done, total, stage: "installing" } });
    // Close the encrypted database before the installer replaces the app (on
    // Windows it exits the app as soon as install() starts).
    await lockDatabase().catch(() => undefined);
    locked = true;
    await u.install();
    // Windows never gets here (the installer restarts the app itself).
    await relaunch();
  } catch (e) {
    update({ installing: null, error: describe(e) });
    // The database is already locked: reload so the app shows the unlock
    // screen instead of failing every command (the error is shown again in
    // Settings › Updates after the next check).
    if (locked) window.location.reload();
  }
}

/** Hide the banner for this version (Settings › Updates still offers it). */
export function dismissUpdate() {
  const v = state.update?.version ?? null;
  try {
    if (v) localStorage.setItem(DISMISSED_KEY, v);
  } catch {
    /* ignore */
  }
  update({ dismissed: v });
}

function describe(e: unknown): string {
  const s = String(e);
  if (/signature/i.test(s)) return "The downloaded update isn't signed by Tally Bridge's release key, so it wasn't installed.";
  if (/error sending request|dns|connect|network|timed out/i.test(s)) return "Couldn't reach the update server — check the internet connection.";
  return s;
}

/** Start background checks (call once from the app shell); returns a stop function. */
export function startUpdateMonitor(): () => void {
  getVersion()
    .then((v) => update({ current: v }))
    .catch(() => undefined);
  if (IS_TEST_BUILD) return () => undefined;
  const tick = () => {
    if (autoCheckEnabled()) checkForUpdate();
  };
  const first = window.setTimeout(tick, FIRST_CHECK_DELAY_MS);
  const every = window.setInterval(tick, CHECK_INTERVAL_MS);
  return () => {
    window.clearTimeout(first);
    window.clearInterval(every);
  };
}

export function useUpdater(): UpdaterState {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return state;
}
