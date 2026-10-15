import { useEffect, useState } from "preact/hooks";
import { addCaApiKey, caOverview, removeCaApiKey, setCaInitialFrom } from "../../lib/ipc";
import type { CaOverview } from "../../lib/types";
import { fmtDate } from "./caFormat";

/**
 * Settings → Corporate actions: the BharatStock API keys (several free-tier
 * keys are cycled; each allows 25 requests a UTC day), today's usage, and how
 * far back the very first fetch looks.
 */
export function CaSettingsSection() {
  const [overview, setOverview] = useState<CaOverview | null>(null);
  const [newKey, setNewKey] = useState("");
  const [from, setFrom] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  useEffect(() => {
    caOverview()
      .then((o) => {
        setOverview(o);
        setFrom(o.initialFrom);
      })
      .catch((e) => setError(String(e)));
  }, []);

  const act = async (p: Promise<CaOverview>, ok: string) => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const o = await p;
      setOverview(o);
      setNote(ok);
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <h3>Corporate actions — BharatStock API</h3>
      <p class="placeholder small">
        Corporate actions (bonus, split, rights, buyback, demerger, merger) of every security held are fetched
        with the button on Import Trades — from NSE's own public feed for everything listed on NSE (no key
        needed), and from{" "}
        <a href="https://bharatstockapi.com/docs" target="_blank" rel="noreferrer">
          BharatStock
        </a>{" "}
        only for BSE-only stocks. For those, add one or more BharatStock API keys — requests rotate across them,
        each free key allowing {overview?.keys[0]?.limit ?? 25} a day (resets at midnight UTC). Keys are stored in
        the encrypted database and never shown in full. Stock items are matched by their NSE / BSE tickers, kept in
        two custom fields: load <code>tdl/TallyBridgeTickers.txt</code> into Tally and fill them on each stock
        item.
      </p>

      {overview && overview.keys.length > 0 && (
        <table class="txn-table grid ca-keys">
          <thead>
            <tr>
              <th>Key</th>
              <th class="num">Used today</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {overview.keys.map((k) => (
              <tr key={k.id}>
                <td class="mono">{k.masked}</td>
                <td class="num">
                  {k.usedToday} / {k.limit}
                  {k.exhausted && <span class="pill pill-soft"> out for today</span>}
                </td>
                <td>
                  <button
                    type="button"
                    class="link-btn"
                    disabled={busy}
                    onClick={() => act(removeCaApiKey(k.id), "Key removed.")}
                  >
                    remove
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {overview && (
        <p class="muted small">
          {overview.keys.length} key{overview.keys.length === 1 ? "" : "s"} · {overview.remainingRequests} request
          {overview.remainingRequests === 1 ? "" : "s"} left today
          {overview.lastRun && ` · last complete fetch ${fmtDate(overview.lastRun)}`}
        </p>
      )}

      <div class="import-inputs">
        <div class="field">
          <label for="ca-key">Add an API key</label>
          <input
            id="ca-key"
            class="text-input mono"
            type="password"
            autocomplete="off"
            placeholder="paste a key"
            value={newKey}
            onInput={(e) => setNewKey((e.target as HTMLInputElement).value)}
            onKeyDown={async (e) => {
              if (e.key === "Enter" && newKey.trim()) {
                if (await act(addCaApiKey(newKey), "Key added.")) setNewKey("");
              }
            }}
          />
        </div>
        <div class="field">
          <label for="ca-from">First fetch looks back to</label>
          <input
            id="ca-from"
            class="text-input"
            type="date"
            value={from}
            onInput={(e) => setFrom((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>
      <div class="btn-row">
        <button
          class="primary"
          disabled={busy || !newKey.trim()}
          onClick={async () => {
            if (await act(addCaApiKey(newKey), "Key added.")) setNewKey("");
          }}
        >
          Add key
        </button>
        <button
          disabled={busy || !from || from === overview?.initialFrom}
          onClick={() => act(setCaInitialFrom(from), "Saved — used until the first complete fetch.")}
        >
          Save start date
        </button>
      </div>
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}
