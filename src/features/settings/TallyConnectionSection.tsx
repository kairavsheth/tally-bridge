import { useEffect, useState } from "preact/hooks";
import { getTallyConnection, setTallyConnection } from "../../lib/ipc";

/**
 * The Tally connection (host + port) editor — Settings → Tally connection and
 * the first-run "Choose your companies" step (where a wrong port is the usual
 * reason Tally "isn't running"). `onSaved` lets the caller re-check Tally with
 * the new endpoint; `heading` hides the title where the caller has its own.
 */
export function TallyConnectionSection(props: { onSaved?: () => void; heading?: boolean } = {}) {
  const [host, setHost] = useState("");
  const [port, setPort] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getTallyConnection()
      .then((c) => {
        setHost(c.host);
        setPort(c.port);
      })
      .catch((e) => setError(String(e)))
      .finally(() => setLoaded(true));
  }, []);

  const save = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      await setTallyConnection(host.trim(), port.trim());
      setNote("Saved.");
      props.onSaved?.();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {props.heading !== false && <h3>Tally connection</h3>}
      <p class="placeholder small">
        The local Tally XML API endpoint. Tally Prime / ERP 9 listens on{" "}
        <code>localhost:9000</code> by default — change the host/port only if Tally runs on
        another machine or a custom port (enable "Act as Server" in Tally's F1 → Settings →
        Connectivity). Leave a field blank to use its default.
      </p>
      <div class="import-inputs">
        <div class="field">
          <label for="tally-host">Host</label>
          <input
            id="tally-host"
            class="text-input mono"
            type="text"
            placeholder="localhost"
            value={host}
            disabled={!loaded}
            onInput={(e) => setHost((e.target as HTMLInputElement).value)}
            onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), save())}
          />
        </div>
        <div class="field">
          <label for="tally-port">Port</label>
          <input
            id="tally-port"
            class="text-input mono"
            type="text"
            placeholder="9000"
            value={port}
            disabled={!loaded}
            onInput={(e) => setPort((e.target as HTMLInputElement).value)}
            onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), save())}
          />
        </div>
      </div>
      <div class="btn-row">
        <button type="button" class="primary" disabled={busy || !loaded} onClick={save}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}
