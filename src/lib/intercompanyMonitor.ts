// Intercompany balance monitor — runs while the app is unlocked: the
// first-run scan of every company combination for links Tally already
// records, then a balance check of every link now, every CHECK_INTERVAL_MS,
// and whenever something asks (`requestIntercompanyCheck` — after a push or a
// link change). The latest report is shared with the app shell (alert banner)
// and Settings through `useIntercompanyMonitor`.

import { useEffect, useState } from "preact/hooks";
import { checkIntercompanyBalances, getSetting, lastIntercompanyBalanceCheck, scanIntercompanyLinks } from "./ipc";
import type { IntercompanyBalanceReport, IntercompanyScan } from "./types";

/** How often the balances are re-checked while unlocked. */
export const CHECK_INTERVAL_MS = 15 * 60 * 1000;
/** Mirror of `commands::intercompany::SCANNED_AT_KEY`. */
const SCANNED_AT_KEY = "intercompany.scannedAt";

export interface MonitorState {
  report: IntercompanyBalanceReport | null;
  /** The first-run scan's result, while it is news. */
  scan: IntercompanyScan | null;
  checking: boolean;
  error: string | null;
  /** Mismatch signature the user dismissed the banner for. */
  dismissed: string | null;
}

let state: MonitorState = {
  report: null,
  scan: null,
  checking: false,
  error: null,
  dismissed: null,
};
const listeners = new Set<() => void>();
let inFlight: Promise<void> | null = null;

function update(patch: Partial<MonitorState>) {
  state = { ...state, ...patch };
  listeners.forEach((l) => l());
}

/** Identifies the current set of mismatches — a new or changed one re-alerts
 *  after a dismissal. */
export function mismatchSignature(report: IntercompanyBalanceReport | null): string {
  if (!report) return "";
  return report.balances
    .filter((b) => b.status === "mismatch")
    .map((b) => `${b.linkId}:${b.difference}`)
    .join(",");
}

/** Check every link's balances now (coalesces concurrent requests). */
export function requestIntercompanyCheck(): Promise<void> {
  if (inFlight) return inFlight;
  update({ checking: true });
  inFlight = checkIntercompanyBalances()
    .then((report) => update({ report, error: null }))
    .catch((e) => update({ error: String(e) }))
    .finally(() => {
      inFlight = null;
      update({ checking: false });
    });
  return inFlight;
}

/** Scan every company combination for links recorded in Tally, then re-check. */
export async function scanAllIntercompanyLinks(): Promise<IntercompanyScan> {
  const scan = await scanIntercompanyLinks();
  update({ scan });
  await requestIntercompanyCheck();
  return scan;
}

export function dismissIntercompanyAlert() {
  update({ dismissed: mismatchSignature(state.report) });
}

export function clearScanNews() {
  update({ scan: null });
}

/** Start monitoring (call once the DB is unlocked); returns the stop function. */
export function startIntercompanyMonitor(): () => void {
  let stopped = false;
  (async () => {
    try {
      const last = await lastIntercompanyBalanceCheck();
      if (!stopped && last && !state.report) update({ report: last });
      if ((await getSetting(SCANNED_AT_KEY)) === null) {
        const scan = await scanIntercompanyLinks();
        if (!stopped && (scan.discovered.length > 0 || scan.warnings.length > 0)) update({ scan });
      }
    } catch (e) {
      if (!stopped) update({ error: String(e) });
    }
    if (!stopped) await requestIntercompanyCheck();
  })();
  const timer = window.setInterval(() => requestIntercompanyCheck(), CHECK_INTERVAL_MS);
  return () => {
    stopped = true;
    window.clearInterval(timer);
  };
}

/** Re-render on monitor changes; returns the current state. */
export function useIntercompanyMonitor(): MonitorState {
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
