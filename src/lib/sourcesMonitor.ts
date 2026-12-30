// Sources monitor: while the app is unlocked and paired with Sources, collect
// the mailed statements and contract notes at unlock and every
// SYNC_INTERVAL_MS. A failure is kept on the link (Settings shows it); the
// next round tries again. Settings' "Collect now" uses `requestSourcesSync`.

import { sourcesStatus, sourcesSync } from "./ipc";

export const SYNC_INTERVAL_MS = 15 * 60 * 1000;

let inFlight: Promise<void> | null = null;
const listeners = new Set<() => void>();

/** Called after each round (Settings and the Import screens refresh). */
export function onSourcesSynced(l: () => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function requestSourcesSync(): Promise<void> {
  if (!inFlight) {
    inFlight = (async () => {
      try {
        const s = await sourcesStatus();
        if (s.paired) await sourcesSync();
      } catch {
        // kept as the link's last error by the backend
      } finally {
        inFlight = null;
        listeners.forEach((l) => l());
      }
    })();
  }
  return inFlight;
}

/** Starts the rounds; returns the stop function (App calls it on lock). */
export function startSourcesMonitor(): () => void {
  requestSourcesSync();
  const timer = setInterval(requestSourcesSync, SYNC_INTERVAL_MS);
  return () => clearInterval(timer);
}
