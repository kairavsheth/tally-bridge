import { useEffect, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import {
  fetchCompanies,
  fetchLedgers,
  setTradeDeductibleDefault,
  setTradeRoutineLedger,
  tradeDeductibleDefaults,
  tradeRoutineLedgers,
} from "../../lib/ipc";
import { filterByRoles } from "../../lib/groupRoles";
import type { DeductibleDefault, RoutineLedger, TallyCompany, TallyLedger } from "../../lib/types";
import { companyName } from "../../lib/companies";

/**
 * Settings → Trade defaults: the per-company default ledgers (Shares / ETF /
 * STCG / LTCG / capitalise-deductible / dividend income — applied to every
 * unpushed group without review) and the global deductible-from-capital-gains
 * default per charge kind. Backed by the `trades.routineLedgers` /
 * `trades.deductibleDefaults` settings.
 */
export function TradeDefaultsSection() {
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const report = (msg: string) => {
    setError(null);
    setNote(msg);
  };
  const fail = (e: unknown) => {
    setNote(null);
    setError(String(e));
  };

  return (
    <>
      <h3>Trade defaults</h3>
      <DefaultLedgers onChanged={report} onError={fail} />
      <DeductibleDefaults onChanged={report} onError={fail} />
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}

/** A company's default ledgers — set once, every unpushed group of the
 *  company uses them without review (a slot already reviewed keeps its value). */
function DefaultLedgers({
  onChanged,
  onError,
}: {
  onChanged: (message: string) => void;
  onError: (e: unknown) => void;
}) {
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [ledgers, setLedgers] = useState<TallyLedger[]>([]);
  const [activeRoles, setActiveRoles] = useState<string[]>([]);
  const [rows, setRows] = useState<RoutineLedger[] | null>(null);
  const [busy, setBusy] = useState(false);

  const loadCompanies = (refresh = false) =>
    fetchCompanies(refresh)
      .then((r) => {
        setCompanies(r.companies);
        if (!company && r.companies.length === 1) setCompany(r.companies[0].guid);
      })
      .catch(onError);
  const loadLedgers = (refresh = false) =>
    fetchLedgers(company, false, refresh)
      .then((l) => {
        setLedgers(l.ledgers);
        setActiveRoles(l.activeRoles);
      })
      .catch(onError);
  const loadRows = () => tradeRoutineLedgers(company).then(setRows).catch(onError);

  useEffect(() => {
    loadCompanies();
  }, []);
  useEffect(() => {
    setRows(null);
    setLedgers([]);
    if (!company) return;
    loadLedgers();
    loadRows();
  }, [company]);

  const set = async (r: RoutineLedger, id: string) => {
    const name = ledgers.find((l) => l.guid === id)?.name ?? null;
    setBusy(true);
    try {
      const n = await setTradeRoutineLedger(company, r.field, id || null, id ? name : null);
      await loadRows();
      onChanged(
        id
          ? `Default ${r.label.toLowerCase()} for ${companyName(company)}: ${name} (${n} group${n === 1 ? "" : "s"} updated).`
          : `Default ${r.label.toLowerCase()} cleared — those slots are classified normally again.`
      );
    } catch (e) {
      onError(e);
    } finally {
      setBusy(false);
    }
  };

  const companyOptions: ComboOption[] = companies.map((c) => ({ value: c.guid, label: c.name }));
  const optionsOf = (r: RoutineLedger): ComboOption[] =>
    filterByRoles(ledgers, r.roles ?? [], activeRoles).map((l) => ({ value: l.guid, label: l.name }));

  return (
    <>
      <h4>Default ledgers</h4>
      <p class="placeholder small">
        Set once per company — every unpushed trade group uses these without review, and Classify Trades lists
        the ones a group used. A group whose slot you already reviewed keeps your choice.
      </p>
      <div class="import-inputs">
        <div class="field">
          <label>Company</label>
          <Combobox
            options={companyOptions}
            value={company}
            onChange={setCompany}
            onRefresh={() => loadCompanies(true)}
            placeholder="Choose a company"
            emptyText="No companies cached — Ctrl+R to refresh"
          />
        </div>
      </div>
      {company && rows && (
        <div class="routine-body">
          {rows.map((r) => {
            const options = optionsOf(r);
            return (
              <div class="slot-row" key={r.field}>
                <div class="slot-label">{r.label}</div>
                <div class="slot-value">
                  <Combobox
                    options={
                      r.ledgerId && !options.some((o) => o.value === r.ledgerId)
                        ? [{ value: r.ledgerId, label: r.ledgerName ?? r.ledgerId, hint: "not in Tally" }, ...options]
                        : options
                    }
                    value={r.ledgerId ?? ""}
                    onChange={(v) => set(r, v)}
                    onRefresh={() => loadLedgers(true)}
                    placeholder="Not set — classified per group"
                    disabled={busy}
                    emptyText="No ledgers cached — Ctrl+R to refresh"
                  />
                  {r.ledgerId && (
                    <button
                      type="button"
                      class="ghost"
                      disabled={busy}
                      onClick={() => set(r, "")}
                      title="Stop using a default ledger"
                    >
                      Clear
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}

/** Deductible-from-capital-gains defaults per charge kind — global (a tax
 *  rule, not a company choice). A change applies to every unpushed charge of
 *  that kind not set by hand. */
function DeductibleDefaults({
  onChanged,
  onError,
}: {
  onChanged: (message: string) => void;
  onError: (e: unknown) => void;
}) {
  const [rows, setRows] = useState<DeductibleDefault[] | null>(null);
  const [busy, setBusy] = useState(false);
  const load = () => tradeDeductibleDefaults().then(setRows).catch(onError);
  useEffect(() => {
    load();
  }, []);

  const set = async (r: DeductibleDefault, deductible: boolean | null) => {
    setBusy(true);
    try {
      const n = await setTradeDeductibleDefault(r.kind, deductible);
      await load();
      onChanged(`${r.label}: ${n} unpushed charge${n === 1 ? "" : "s"} updated.`);
    } catch (e) {
      onError(e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <h4>Deductible charges · all companies</h4>
      <p class="placeholder small">
        Which charge kinds are deductible from capital gains by default. A charge you ticked by hand keeps your
        choice.
      </p>
      <div class="deductible-grid">
        {(rows ?? []).map((r) => (
          <div class="deductible-item" key={r.kind}>
            <label>
              <input
                type="checkbox"
                checked={r.deductible}
                disabled={busy}
                onChange={(e) => set(r, (e.target as HTMLInputElement).checked)}
              />{" "}
              {r.label}
            </label>
            {r.customised && (
              <button type="button" class="ghost" disabled={busy} onClick={() => set(r, null)} title="Back to the built-in rule">
                reset
              </button>
            )}
          </div>
        ))}
      </div>
    </>
  );
}
