import { useEffect, useRef, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { Modal } from "../../components/Modal";
import { useDialogs } from "../../components/dialogs";
import { useCompanyNames } from "../../lib/companies";
import { formatDay } from "../../lib/format";
import {
  fetchCompanies,
  fetchLedgers,
  mobileBindAccount,
  mobileDevices,
  mobileMatchWorkList,
  mobilePairStart,
  mobilePairStatus,
  mobileRevokeDevice,
  mobileSyncStatus,
  mobileUnboundAccounts,
} from "../../lib/ipc";
import type {
  MobileDevice,
  MobileMatchItem,
  MobilePairStart,
  MobileSyncStatus,
  MobileUnboundAccount,
  TallyCompany,
  TallyLedger,
} from "../../lib/types";

const POLL_MS = 2000;

export const KIND_LABELS: Record<string, string> = {
  bank: "Bank account",
  creditCard: "Credit card",
  debitCard: "Debit card",
  prepaid: "Prepaid card",
  wallet: "Wallet",
  upi: "UPI",
  unknown: "Account",
};

/** "just now", "5 min ago", "3 h ago", "2 d ago", else the date. */
export function relativeTime(ms: number | null, now = Date.now()): string {
  if (ms == null) return "never";
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 30 * 86400) return `${Math.floor(s / 86400)} d ago`;
  return formatDay(ms);
}

function fmtCountdown(ms: number): string {
  const s = Math.max(0, Math.ceil(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** Fingerprint in groups of 8 hex characters. */
function groupedFingerprint(fp: string): string {
  return fp.match(/.{1,8}/g)?.join(" ") ?? fp;
}

/** Bank / bank-OD and add-on-card ledgers — the candidates for a phone account. */
function isAccountLedger(l: TallyLedger): boolean {
  return l.isBank || l.linkGroup === "addonCard";
}

export function DevicesView({
  embedded = false,
  onOpenPhoneTxns,
}: {
  embedded?: boolean;
  /** Open Bank › Phone transactions (on a tab: "needs" / "waiting" …). */
  onOpenPhoneTxns?: (tab?: string) => void;
} = {}) {
  const companyName = useCompanyNames();
  const { prompt, confirm } = useDialogs();
  const [status, setStatus] = useState<MobileSyncStatus | null>(null);
  const [devices, setDevices] = useState<MobileDevice[]>([]);
  const [work, setWork] = useState<MobileUnboundAccount[]>([]);
  const [matches, setMatches] = useState<MobileMatchItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [pairing, setPairing] = useState(false);

  const reload = async () => {
    try {
      const [s, d, w, m] = await Promise.all([
        mobileSyncStatus(),
        mobileDevices(),
        mobileUnboundAccounts(),
        mobileMatchWorkList(),
      ]);
      setStatus(s);
      setDevices(d);
      setWork(w);
      setMatches(m);
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoaded(true);
    }
  };

  useEffect(() => {
    // Company names for the chips come from the same list the pickers use.
    fetchCompanies(false).catch(() => {});
    reload();
    const t = setInterval(reload, 15000);
    return () => clearInterval(t);
  }, []);

  const revoke = async (d: MobileDevice) => {
    const reason = await prompt({
      title: "Revoke device",
      message: `${d.name} (${companyName(d.company)}) will be refused at its next sync. Its transactions already received stay. Why is it being revoked?`,
      placeholder: "e.g. phone lost, replaced",
      confirmLabel: "Continue",
      required: true,
    });
    if (reason == null) return;
    const ok = await confirm({
      title: "Revoke device?",
      message: `Revoke ${d.name}? It must be paired again to sync, and this cannot be undone.`,
      confirmLabel: "Revoke",
      danger: true,
    });
    if (!ok) return;
    try {
      await mobileRevokeDevice(d.id, reason.trim());
      await reload();
    } catch (e) {
      setError(String(e));
    }
  };

  const active = devices.filter((d) => !d.revoked);
  const revoked = devices.filter((d) => d.revoked);

  return (
    <section>
      {!embedded && <h2>Devices</h2>}

      <SyncStrip status={status} />

      {error && <p class="error">{error}</p>}

      <div class="btn-row" style="margin: 12px 0">
        <button class="primary" autoFocus onClick={() => setPairing(true)}>
          Pair new device
        </button>
        <button class="ghost" onClick={reload} title="Refresh">
          ↻
        </button>
      </div>

      <h3>Paired devices</h3>
      {!loaded && <p class="placeholder">Loading…</p>}
      {loaded && devices.length === 0 && (
        <p class="placeholder">No phones paired yet. Use “Pair new device” and scan the code with the txnTracker app.</p>
      )}
      {devices.length > 0 && (
        <table class="txn-table">
          <thead>
            <tr>
              <th>Device</th>
              <th>Company</th>
              <th>Paired</th>
              <th>Last sync</th>
              <th>Version</th>
              <th title="Waiting for the statement / to be matched">Pending</th>
              <th title="Account not bound to a ledger yet">Unbound</th>
              <th title="Statement imported but nothing matched">Unmatched</th>
              <th title="Several statement rows fit; needs a decision">Tied</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {[...active, ...revoked].map((d) => (
              <tr key={d.id} class={d.revoked ? "muted" : undefined}>
                <td>
                  {d.name}
                  {d.revoked && <span class="pill pill-dup" style="margin-left: 6px">Revoked</span>}
                </td>
                <td>
                  <span class="pill pill-soft">{companyName(d.company)}</span>
                </td>
                <td>{formatDay(d.pairedAt)}</td>
                <td title={d.lastAddr ? `from ${d.lastAddr}` : undefined}>{relativeTime(d.lastSyncAt)}</td>
                <td>
                  {d.appVersion ?? "—"}
                  {d.rulesVersion ? <span class="muted"> · rules {d.rulesVersion}</span> : null}
                </td>
                <td class="center">
                  <CountLink n={d.pendingCount} tab="waiting" open={onOpenPhoneTxns} />
                </td>
                <td class="center">
                  <CountLink n={d.unboundCount} tab="needs" open={onOpenPhoneTxns} />
                </td>
                <td class="center">
                  <CountLink n={d.unmatchedCount} tab="needs" open={onOpenPhoneTxns} />
                </td>
                <td class="center">
                  <CountLink n={d.ambiguousCount} tab="needs" open={onOpenPhoneTxns} />
                </td>
                <td>{!d.revoked && <button class="link-btn" onClick={() => revoke(d)}>Revoke…</button>}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {(work.length > 0 || matches.length > 0) && (
        <p class="app-alert info inline-alert">
          <span>
            {work.length > 0 && `${work.length} account${work.length === 1 ? "" : "s"} to bind`}
            {work.length > 0 && matches.length > 0 && " · "}
            {matches.length > 0 && `${matches.length} transaction${matches.length === 1 ? "" : "s"} to match`}
            {" "}— the daily work with phone transactions is under Bank › Phone transactions.
          </span>
          {onOpenPhoneTxns && (
            <button class="link-btn" onClick={() => onOpenPhoneTxns("needs")}>
              Open →
            </button>
          )}
        </p>
      )}

      <PairModal open={pairing} onClose={() => setPairing(false)} onPaired={reload} />
    </section>
  );
}

function SyncStrip({ status }: { status: MobileSyncStatus | null }) {
  if (!status) return null;
  if (!status.setUp) {
    return (
      <p class="placeholder">
        Mobile sync is not set up yet — pairing the first device creates this computer's identity and starts listening.
      </p>
    );
  }
  return (
    <p class="placeholder small">
      {status.listening ? (
        <>
          <span class="pill pill-contra">Listening</span> on port {status.port}
          {status.addresses.length > 0 ? ` · ${status.addresses.join(", ")}` : " · no LAN address found"}
        </>
      ) : (
        <>
          <span class="pill pill-dup">Not listening</span> — the listener could not start
          {status.port ? ` on port ${status.port}` : ""}
        </>
      )}
      {status.certFingerprint && (
        <span title={status.certFingerprint}> · fingerprint {groupedFingerprint(status.certFingerprint.slice(0, 16))}…</span>
      )}
      {!status.unlocked && " · locked: phones' pushes are held until you unlock"}
    </p>
  );
}

export function WorkList(props: {
  work: MobileUnboundAccount[];
  onBound: () => void;
  onError: (e: string) => void;
}) {
  // Candidate ledgers per company (cache first; ↻ in the picker re-reads Tally).
  const [ledgers, setLedgers] = useState<Record<string, TallyLedger[]>>({});
  const [choice, setChoice] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const requested = useRef(new Set<string>());

  const load = async (company: string, refresh: boolean) => {
    try {
      const r = await fetchLedgers(company, false, refresh);
      setLedgers((m) => ({ ...m, [company]: r.ledgers.filter(isAccountLedger) }));
    } catch (e) {
      props.onError(String(e));
    }
  };

  // Every company's: a joint account held by somebody else is a ledger only in
  // its primary holder's company.
  const [companies, setCompanies] = useState<string[]>([]);
  useEffect(() => {
    fetchCompanies(false)
      .then((l) => setCompanies(l.companies.map((c) => c.guid)))
      .catch((e) => props.onError(String(e)));
  }, []);
  useEffect(() => {
    for (const c of [...props.work.map((a) => a.company), ...companies]) {
      if (!requested.current.has(c)) {
        requested.current.add(c);
        load(c, false);
      }
    }
  }, [props.work, companies]);

  const key = (a: MobileUnboundAccount) => `${a.company}|${a.institution}|${a.kind}|${a.tail}`;

  const bind = async (a: MobileUnboundAccount) => {
    const guid = choice[key(a)] ?? a.proposedLedgerGuid ?? "";
    if (!guid) return;
    setBusy(key(a));
    try {
      await mobileBindAccount(a.company, a.institution, a.kind, a.tail, guid);
      props.onBound();
    } catch (e) {
      props.onError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const companyName = useCompanyNames();
  return (
    <table class="txn-table">
      <thead>
        <tr>
          <th>Account</th>
          <th>Company</th>
          <th>Waiting</th>
          <th>Proposed ledger</th>
          <th>Ledger</th>
          <th></th>
        </tr>
      </thead>
      <tbody>
        {props.work.map((a) => {
          const k = key(a);
          const own: ComboOption[] = (ledgers[a.company] ?? []).map((l) => ({
            value: l.guid,
            label: l.name,
            hint: l.bankAccountNo,
          }));
          const others: ComboOption[] = companies
            .filter((c) => c !== a.company)
            .flatMap((c) =>
              (ledgers[c] ?? []).map((l) => ({
                value: l.guid,
                label: l.name,
                hint: [companyName(c), l.bankAccountNo].filter(Boolean).join(" · "),
              })),
            );
          const options = [...own, ...others];
          const value = choice[k] ?? a.proposedLedgerGuid ?? "";
          return (
            <tr key={k}>
              <td>
                {KIND_LABELS[a.kind] ?? a.kind} ····{a.tail}
                {a.institution ? <span class="muted"> · {a.institution}</span> : null}
              </td>
              <td>
                <span class="pill pill-soft">{companyName(a.company)}</span>
              </td>
              <td class="center">{a.txnCount}</td>
              <td>{a.proposedLedgerName ?? (a.proposedLedgerGuid ? "(unknown ledger)" : "—")}</td>
              <td style="min-width: 240px">
                <Combobox
                  options={options}
                  value={value}
                  onChange={(v) => setChoice((c) => ({ ...c, [k]: v }))}
                  onRefresh={() => load(a.company, true)}
                  placeholder="Type to filter ledgers…"
                  emptyText="No bank / card ledgers cached — refresh"
                />
              </td>
              <td>
                <button class="primary" disabled={!value || busy === k} onClick={() => bind(a)}>
                  Bind
                </button>
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

export function fmtMoney(paise: number, currency: string): string {
  const n = (paise / 100).toLocaleString("en-IN", { minimumFractionDigits: 2, maximumFractionDigits: 2 });
  return currency === "INR" ? `₹${n}` : `${n} ${currency}`;
}

export const REASON_LABELS: Record<string, string> = {
  tie: "Several statement rows fit",
  noCandidate: "No statement row found",
  foreignCurrency: "Foreign currency — match by hand",
};

/** A device-table count that opens Bank › Phone transactions on its tab. */
function CountLink({ n, tab, open }: { n: number; tab: string; open?: (tab?: string) => void }) {
  if (!n || !open) return <>{n}</>;
  return (
    <button class="link-btn" onClick={() => open(tab)} title="Open in Bank › Phone transactions">
      {n}
    </button>
  );
}

function PairModal(props: { open: boolean; onClose: () => void; onPaired: () => void }) {
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [companyNote, setCompanyNote] = useState<string | null>(null);
  const [company, setCompany] = useState("");
  const [label, setLabel] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [started, setStarted] = useState<MobilePairStart | null>(null);
  const [now, setNow] = useState(Date.now());
  const done = useRef(false);
  const openRef = useRef(props.open);
  openRef.current = props.open;

  const loadCompanies = async (refresh: boolean) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies);
      setCompanyNote(r.warning ?? (r.stale ? "cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };

  // Fresh form each time the dialog opens.
  useEffect(() => {
    if (!props.open) {
      // Closed (cancelled or paired): drop the code so no poll outlives the dialog.
      done.current = true;
      setStarted(null);
      return;
    }
    setStarted(null);
    setError(null);
    setBusy(false);
    done.current = false;
    loadCompanies(false);
  }, [props.open]);

  // Countdown + status polling while a code is showing.
  useEffect(() => {
    if (!started || !props.open) return;
    let cancelled = false;
    const tick = setInterval(() => setNow(Date.now()), 1000);
    const poll = setInterval(async () => {
      if (done.current || cancelled) return;
      try {
        const s = await mobilePairStatus(started.pairingId);
        // The dialog may have closed while the request was in flight.
        if (cancelled || done.current || !openRef.current) return;
        if (s.status === "paired") {
          done.current = true;
          props.onClose();
          props.onPaired();
        } else if (s.status === "expired") {
          done.current = true;
          setNow(started.expiresAt + 1);
        }
      } catch {
        /* keep polling */
      }
    }, POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(tick);
      clearInterval(poll);
    };
  }, [started, props.open]);

  const start = async () => {
    if (!company) return setError("Choose the company this phone belongs to.");
    setBusy(true);
    setError(null);
    try {
      const s = await mobilePairStart(company, label.trim() || null);
      if (!openRef.current) return; // cancelled while the code was being made
      done.current = false;
      setNow(Date.now());
      setStarted(s);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const options: ComboOption[] = companies.map((c) => ({ value: c.guid, label: c.name }));
  const remaining = started ? started.expiresAt - now : 0;
  const expired = started != null && remaining <= 0;
  const onEnter = (e: KeyboardEvent) => {
    if (e.key === "Enter" && !started) {
      e.preventDefault();
      start();
    }
  };

  return (
    <Modal
      open={props.open}
      title="Pair new device"
      onCancel={props.onClose}
      footer={
        <>
          <button class="ghost" onClick={props.onClose}>
            {started ? "Close" : "Cancel"}
          </button>
          {!started && (
            <button class="primary" disabled={busy} onClick={start}>
              {busy ? "Starting…" : "Show QR code"}
            </button>
          )}
          {expired && (
            <button class="primary" onClick={() => setStarted(null)}>
              Start again
            </button>
          )}
        </>
      }
    >
      {!started && (
        <div class="settings-form" style="max-width: none" onKeyDown={onEnter}>
          <div class="field">
            <label for="pair-company">Company</label>
            <Combobox
              id="pair-company"
              options={options}
              value={company}
              onChange={setCompany}
              onRefresh={() => loadCompanies(true)}
              placeholder="Type to filter companies…"
              emptyText="No companies — refresh"
              autoFocus
            />
            {companyNote && <span class="cache-note">{companyNote}</span>}
          </div>
          <div class="field">
            <label for="pair-label">Device label (optional)</label>
            <input
              id="pair-label"
              class="text-input"
              type="text"
              value={label}
              onInput={(e) => setLabel((e.target as HTMLInputElement).value)}
            />
          </div>
          {error && <p class="error">{error}</p>}
        </div>
      )}
      {started && (
        <div style="text-align: center">
          <div
            style={`width: 260px; max-width: 100%; margin: 0 auto; ${expired ? "opacity: 0.25" : ""}`}
            // Server-rendered SVG from the backend's own QR encoder.
            dangerouslySetInnerHTML={{ __html: started.qrSvg }}
          />
          <p>
            {expired ? (
              <span class="error">This code has expired.</span>
            ) : (
              <>
                Scan with the txnTracker app. Expires in <strong>{fmtCountdown(remaining)}</strong>.
              </>
            )}
          </p>
          <p class="placeholder small">
            {started.addresses.join(", ")} · port {started.port}
          </p>
        </div>
      )}
    </Modal>
  );
}
