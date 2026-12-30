import { useEffect, useState } from "preact/hooks";
import { useDialogs } from "../../components/dialogs";
import { sourcesPair, sourcesStatus, sourcesUnpair } from "../../lib/ipc";
import { formatDateTime } from "../../lib/format";
import { onSourcesSynced, requestSourcesSync } from "../../lib/sourcesMonitor";
import type { SourcesStatus } from "../../lib/types";

/** Settings › Mailed statements: pair with Sources, see what was collected. */
export function SourcesSection() {
  const dialogs = useDialogs();
  const [status, setStatus] = useState<SourcesStatus | null>(null);
  const [text, setText] = useState("");
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const reload = () => sourcesStatus().then(setStatus).catch((e) => setError(String(e)));
  useEffect(() => {
    reload();
    return onSourcesSynced(reload);
  }, []);

  async function run(f: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
      reload();
    }
  }

  const pair = () =>
    run(async () => {
      setStatus(await sourcesPair(text, label));
      setText("");
      await requestSourcesSync();
    });

  async function unpair() {
    const ok = await dialogs.confirm({
      title: "Unpair from Sources?",
      message: "Tally Bridge stops collecting mailed files. Files already collected stay here.",
      confirmLabel: "Unpair",
      danger: true,
    });
    if (!ok) return;
    await run(async () => {
      try {
        await sourcesUnpair(false);
      } catch (e) {
        const anyway = await dialogs.confirm({
          title: "Sources can't be reached",
          message: `${e}\n\nForget the link on this PC anyway? Remove it at Sources later with moneyctl remove-bridge.`,
          confirmLabel: "Forget it here",
          danger: true,
        });
        if (anyway) await sourcesUnpair(true);
      }
    });
  }

  return (
    <>
      <h2>Mailed statements</h2>
      <p class="small">
        Sources reads the family's mail and keeps the bank statements and broker
        contract notes it finds. Paired, Tally Bridge collects them every 15
        minutes and queues them on Import statement and Import trades, where you
        check each one before anything is saved.
      </p>
      {status && !status.paired && (
        <>
          <p class="small">
            On the Sources server run <code>moneyctl pair-bridge -household ID -url https://…</code> and
            paste the line it prints. It works once, for 10 minutes.
          </p>
          <label class="small">
            Pairing text
            <textarea
              rows={3}
              value={text}
              autoFocus
              placeholder='{"kind":"sources-bridge",…}'
              onInput={(e) => setText((e.target as HTMLTextAreaElement).value)}
            />
          </label>
          <label class="small">
            This PC's name at Sources
            <input
              value={label}
              placeholder="Tally Bridge"
              maxLength={100}
              onInput={(e) => setLabel((e.target as HTMLInputElement).value)}
            />
          </label>
          <button class="primary" disabled={busy || !text.trim()} onClick={pair}>
            Pair
          </button>
        </>
      )}
      {status?.paired && (
        <>
          <p class="small">
            Paired with <strong>{status.url}</strong> as “{status.label}” on {formatDateTime((status.pairedAt ?? 0) * 1000)}.
          </p>
          <p class="small">
            {status.lastSyncAt ? `Last collected ${formatDateTime(status.lastSyncAt * 1000)}.` : "Not collected yet."}{" "}
            Waiting for you: {status.counts.statementsNew} statement{status.counts.statementsNew === 1 ? "" : "s"},{" "}
            {status.counts.contractNotesNew} contract note{status.counts.contractNotesNew === 1 ? "" : "s"}
            {status.counts.locked > 0 && `; ${status.counts.locked} still locked at Sources`}
            {status.counts.unfetched > 0 && `; ${status.counts.unfetched} not fetched yet (tried again later)`}.
          </p>
          {status.lastError && <p class="error">Last try failed: {status.lastError}</p>}
          <button disabled={busy} autoFocus onClick={() => run(requestSourcesSync)}>
            ↻ Collect now
          </button>{" "}
          <button class="danger" disabled={busy} onClick={unpair}>
            Unpair…
          </button>
        </>
      )}
      {error && <p class="error">{error}</p>}
    </>
  );
}
