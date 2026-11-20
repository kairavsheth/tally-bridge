// Tally status monitor — runs while the app is unlocked and companies are set
// up: one launching check at start (starts Tally if it isn't running), then a
// non-launching re-check every CHECK_INTERVAL_MS and on window focus. The
// latest status feeds the app shell's alert strips through `useTallyMonitor`.

import { useEffect, useState } from "preact/hooks";
import { tallyStatus } from "./ipc";
import type { TallyStatus } from "./types";

export const CHECK_INTERVAL_MS = 2 * 60 * 1000;

export interface TallyMonitorState {
  status: TallyStatus | null;
  checking: boolean;
  /** Only meaningful for the very first (launching) check. */
  launching: boolean;
  error: string | null;
  /** Missing-GUID signature the user dismissed the alert for. */
  dismissedMissing: string | null;
  /** The "started Tally" info strip was dismissed. */
  dismissedLaunched: boolean;
}

let state: TallyMonitorState = {
  status: null,
  checking: false,
  launching: false,
  error: null,
  dismissedMissing: null,
  dismissedLaunched: false,
};
const listeners = new Set<() => void>();
let inFlight: Promise<void> | null = null;

function update(patch: Partial<TallyMonitorState>) {
  state = { ...state, ...patch };
  listeners.forEach((l) => l());
}

/** Identifies the current set of missing companies. */
export function missingSignature(status: TallyStatus | null): string {
  if (!status) return "";
  return status.missing
    .map((c) => c.guid)
    .sort()
    .join(",");
}

/** Check Tally now (coalesces concurrent requests); `launch` starts Tally if needed. */
export function requestTallyCheck(launch: boolean): Promise<void> {
  // A launching check asked for while a background one runs goes after it,
  // so "Start Tally" is never swallowed by a quiet re-check.
  if (inFlight) return launch && !state.launching ? inFlight.then(() => requestTallyCheck(true)) : inFlight;
  update({ checking: true, launching: launch });
  inFlight = tallyStatus(launch)
    .then((status) => {
      const patch: Partial<TallyMonitorState> = { status, error: null };
      if (status.state === "launched") patch.dismissedLaunched = false;
      update(patch);
    })
    .catch((e) => update({ error: String(e) }))
    .finally(() => {
      inFlight = null;
      update({ checking: false, launching: false });
    });
  return inFlight;
}

export function dismissMissingAlert() {
  update({ dismissedMissing: missingSignature(state.status) });
}

export function dismissLaunchedNotice() {
  update({ dismissedLaunched: true });
}

/** Start monitoring; returns the stop function. */
export function startTallyMonitor(): () => void {
  requestTallyCheck(true);
  const timer = window.setInterval(() => requestTallyCheck(false), CHECK_INTERVAL_MS);
  const onFocus = () => {
    requestTallyCheck(false);
  };
  window.addEventListener("focus", onFocus);
  return () => {
    window.clearInterval(timer);
    window.removeEventListener("focus", onFocus);
  };
}

/** Re-render on monitor changes; returns the current state. */
export function useTallyMonitor(): TallyMonitorState {
  const [, bump] = useState(0);
  useEffect(() => {
    const l = () => bump((n) => n + 1);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return state;
}
