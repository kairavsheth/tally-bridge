import { useEffect, useState } from "preact/hooks";
import { setTelemetryEnabled, telemetryStatus } from "../../lib/ipc";
import type { TelemetryStatus } from "../../lib/types";

/** Settings › Usage statistics: the off switch for anonymous usage events. */
export function UsageStatsSection() {
  const [status, setStatus] = useState<TelemetryStatus | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    telemetryStatus().then(setStatus).catch((e) => setError(String(e)));
  }, []);

  async function toggle(on: boolean) {
    setError(null);
    try {
      setStatus(await setTelemetryEnabled(on));
    } catch (e) {
      setError(String(e));
    }
  }

  return (
    <>
      <h2>Usage statistics</h2>
      <p class="small">
        Tally Bridge can send anonymous usage events (for example "a statement
        was imported, 40 rows" or "a push failed: Tally refused") so problems
        show up early. Only counts and fixed words are sent, under a random
        id for this install. Never names, amounts, account numbers,
        references, notes, ledger names or mail text.
      </p>
      {status && (
        <>
          <label class="small">
            <input
              type="checkbox"
              checked={status.enabled}
              onInput={(e) => toggle((e.target as HTMLInputElement).checked)}
            />{" "}
            Send anonymous usage statistics
          </label>
          {!status.keyConfigured && (
            <p class="cache-note">No statistics key is set, so nothing is sent.</p>
          )}
          {status.keyConfigured && !status.enabled && (
            <p class="cache-note">Turned off: nothing is sent.</p>
          )}
          {status.build === "test" && (
            <p class="cache-note">Test build: events are marked as test and kept apart.</p>
          )}
        </>
      )}
      {error && <p class="error">{error}</p>}
    </>
  );
}
