import { useEffect, useRef, useState } from "preact/hooks";
import { companyChoices, setBridgeCompanies } from "../../lib/ipc";
import type { CompanyChoices } from "../../lib/types";
import { CompanyPicker, toggleIn } from "./CompanyPicker";
import { TallyConnectionSection } from "./TallyConnectionSection";

/** First-run step: pick which of the companies open in Tally belong to Tally Bridge. */
export function CompanySetupView(props: { onDone: () => void; onLock?: () => void }) {
  const [choices, setChoices] = useState<CompanyChoices | null>(null);
  const [loading, setLoading] = useState(true);
  const [ticked, setTicked] = useState<Set<string>>(new Set());
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const retryRef = useRef<HTMLButtonElement>(null);

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const c = await companyChoices();
      setChoices(c);
      const open = new Set(c.open.map((x) => x.guid));
      setTicked((t) => new Set([...t].filter((g) => open.has(g))));
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, []);

  useEffect(() => {
    if (!loading && (!choices || choices.open.length === 0)) retryRef.current?.focus();
  }, [loading]);

  const open = choices?.open ?? [];

  const proceed = async () => {
    if (ticked.size === 0 || saving) return;
    setSaving(true);
    setError(null);
    try {
      await setBridgeCompanies(open.filter((c) => ticked.has(c.guid)));
      props.onDone();
    } catch (e) {
      setError(String(e));
      setSaving(false);
    }
  };

  return (
    <div class="lock-screen">
      <form
        class="lock-card company-setup"
        onSubmit={(e) => {
          e.preventDefault();
          proceed();
        }}
      >
        <h1>Choose your companies</h1>
        <p class="small">
          Only the companies you tick here will be part of Tally Bridge. You can add more later in
          Settings → Companies.
        </p>
        {loading && <p class="placeholder">Reading the companies open in Tally… (starting Tally if needed)</p>}
        {!loading && choices?.warning && <p class="error">{choices.warning}</p>}
        {!loading && error && <p class="error">{error}</p>}
        {!loading && open.length > 0 && (
          <CompanyPicker
            companies={open}
            ticked={ticked}
            onToggle={(g) => setTicked((t) => toggleIn(t, g))}
            autoFocusFirst
            disabled={saving}
          />
        )}
        {!loading && open.length === 0 && !choices?.warning && (
          <p class="placeholder small">No companies are open in Tally. Open them in Tally, then refresh.</p>
        )}
        {!loading && open.length > 0 && (
          <p class="small">Missing one? Open it in Tally, then refresh the list.</p>
        )}
        <details class="setup-connection" open={!loading && !!choices?.warning}>
          <summary>Tally connection (address and port)</summary>
          <p class="small">
            Change these if Tally runs on another computer or a different port. Saving re-reads the
            companies from the new address.
          </p>
          <TallyConnectionSection heading={false} onSaved={load} />
        </details>
        <div class="btn-row">
          <button type="button" ref={retryRef} disabled={loading || saving} onClick={load}>
            {choices?.warning ? "↻ Retry" : "↻ Refresh list"}
          </button>
          <button class="primary" type="submit" disabled={loading || saving || ticked.size === 0}>
            {saving ? "Saving…" : "Continue"}
          </button>
          {props.onLock && (
            <button type="button" onClick={props.onLock}>
              🔒 Lock
            </button>
          )}
        </div>
      </form>
    </div>
  );
}
