import { useEffect, useState } from "preact/hooks";
import { caOverview, fetchCorporateActions, onCaFetchProgress } from "../../lib/ipc";
import type { CaFetchProgress, CaFetchResult, CaOverview } from "../../lib/types";
import { fmtDate } from "./caFormat";

const STAGE: Record<CaFetchProgress["stage"], string> = {
  tally: "Reading holdings + tickers from Tally",
  api: "Fetching corporate actions",
  holdings: "Working out who was entitled",
};

/**
 * "Fetch corporate actions" — for every security held since the last fetch,
 * pulls its corporate actions from the market-data API (rotating the
 * configured keys). Errors (every key out for the day, the API unreachable,
 * no key configured) are shown right here, where the fetch was attempted.
 */
export function CaFetchButton({
  onFetched,
  onOpen,
  compact = false,
}: {
  onFetched?: (r: CaFetchResult) => void;
  /** Open the Corporate Actions screen (shown after a fetch). */
  onOpen?: () => void;
  compact?: boolean;
}) {
  const [overview, setOverview] = useState<CaOverview | null>(null);
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState<CaFetchProgress | null>(null);
  const [result, setResult] = useState<CaFetchResult | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = () => caOverview().then(setOverview).catch(() => setOverview(null));
  useEffect(() => {
    refresh();
  }, []);

  const run = async () => {
    setBusy(true);
    setError(null);
    setResult(null);
    setProgress(null);
    const unlisten = await onCaFetchProgress(setProgress).catch(() => null);
    try {
      const r = await fetchCorporateActions();
      setResult(r);
      onFetched?.(r);
    } catch (e) {
      setError(String(e));
    } finally {
      unlisten?.();
      setBusy(false);
      setProgress(null);
      refresh();
    }
  };

  const noKeys = overview !== null && overview.keys.length === 0;

  return (
    <div class={compact ? "ca-fetch ca-fetch-compact" : "ca-fetch"}>
      <div class="ca-fetch-row">
        <button
          type="button"
          onClick={run}
          disabled={busy}
          title={noKeys ? "NSE securities need nothing. BSE-only securities need a free BharatStock API key (Settings › Corporate actions API)." : undefined}
        >
          {busy ? "Fetching…" : "⟳ Fetch corporate actions"}
        </button>
        {busy && progress && (
          <span class="muted" role="status" aria-live="polite">
            {STAGE[progress.stage]} · {progress.current}/{progress.total} · {progress.label}
          </span>
        )}
        {!busy && overview && (
          <span class="muted">
            {overview.lastRun ? `holdings since ${fmtDate(overview.lastRun)}` : `first fetch from ${fmtDate(overview.initialFrom)}`}
            {overview.keys.length > 0 && (
              <span title="BharatStock API requests (BSE-only securities)">
                {" · "}
                {overview.remainingRequests} BSE lookups left today
              </span>
            )}
            {overview.needsInput > 0 && (
              <>
                {" · "}
                <strong>{overview.needsInput} need input</strong>
              </>
            )}
            {overview.ready > 0 && ` · ${overview.ready} ready`}
          </span>
        )}
        {onOpen && (
          <button type="button" class="link-btn" onClick={onOpen}>
            Open Corporate Actions →
          </button>
        )}
      </div>
      {error && <p class="error">Corporate actions: {error}</p>}
      {result && (
        <div class={result.error ? "error" : result.complete ? "ca-fetch-ok" : "warning"}>
          {result.error && (
            <p>
              <strong>Stopped early: {result.error}.</strong> What was fetched is kept; fetch again later to
              continue.
            </p>
          )}
          <p>
            {result.securities} securit{result.securities === 1 ? "y" : "ies"} held across {result.companies}{" "}
            compan{result.companies === 1 ? "y" : "ies"} · {result.fetched} fetched · {result.newActions} new
            action{result.newActions === 1 ? "" : "s"}
            {result.updatedActions > 0 && `, ${result.updatedActions} rechecked`} · {result.requests} request
            {result.requests === 1 ? "" : "s"} used, {result.remainingRequests} left today
          </p>
          {result.mappingIssues > 0 && (
            <p>
              {result.mappingIssues} held stock item{result.mappingIssues === 1 ? "" : "s"} couldn't be matched
              to the API (no ticker, a ticker to fix or a name to confirm) — see Corporate Actions → Stock mapping.
            </p>
          )}
          {result.warnings.length > 0 && (
            <ul class="issue-list">
              {result.warnings.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}
