import { useEffect, useState } from "preact/hooks";
import { fetchCompanies, setTestWriteCompanies, testWriteCompanies } from "../../lib/ipc";
import type { TallyCompany } from "../../lib/types";
import { useDialogs } from "../../components/dialogs";

/**
 * Test build only: the companies this build may write to in Tally. Every
 * other company is read-only here, so a push from the test build can't land in
 * real books. Mark only dummy companies.
 */
export function TestCompaniesSection() {
  const dialogs = useDialogs();
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [allowed, setAllowed] = useState<Set<string>>(new Set());
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    Promise.all([fetchCompanies(false), testWriteCompanies()])
      .then(([l, t]) => {
        setCompanies(l.companies);
        setAllowed(new Set(t.companies));
      })
      .catch((e) => setError(String(e)));
  }, []);

  const toggle = async (c: TallyCompany, on: boolean) => {
    if (on) {
      const ok = await dialogs.confirm({
        title: `Let the test build write to ${c.name}?`,
        message:
          "Pushes, stock items and ledger links from this test build will go into this company in Tally. Only mark a dummy company, never real books.",
        confirmLabel: "Mark as test company",
        danger: true,
      });
      if (!ok) return;
    }
    const next = new Set(allowed);
    if (on) next.add(c.guid);
    else next.delete(c.guid);
    try {
      const t = await setTestWriteCompanies([...next]);
      setAllowed(new Set(t.companies));
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <>
      <h3>Test companies</h3>
      <p class="placeholder small">
        This is the test build. It reads every company but only writes to Tally (pushes, new stock items,
        ledger links) for the companies ticked here.
      </p>
      {companies.map((c) => (
        <label key={c.guid} class="small" style={{ display: "block" }}>
          <input
            type="checkbox"
            checked={allowed.has(c.guid)}
            onInput={(e) => toggle(c, (e.target as HTMLInputElement).checked)}
          />{" "}
          {c.name}
        </label>
      ))}
      {error && <p class="error">{error}</p>}
    </>
  );
}
