// Bank › Phone transactions: the daily work with what the paired phones send
// (moved out of Settings › Mobile devices, which keeps pairing and revoking).
// Accounts to bind sit on top; below, every phone transaction by state — the
// tied / unmatched ones to resolve, the ones waiting for their statement, the
// matched ones (with the entry they enriched) and the dismissed ones. A row
// opens a drawer with the SMS and the actions.
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Drawer } from "../../components/Drawer";
import { PageHeader } from "../../components/PageHeader";
import { TxnRef } from "../../components/TxnRef";
import { useDialogs } from "../../components/dialogs";
import { companyName } from "../../lib/companies";
import { formatDate, formatDateTime } from "../../lib/format";
import {
  mobileDevices,
  mobileDismissTxn,
  mobileLinkManual,
  mobileMatchWorkList,
  mobileTxnCandidates,
  mobileTxnList,
  mobileUnboundAccounts,
} from "../../lib/ipc";
import type { EntryRef, MobileDevice, MobileMatchItem, MobileTxnRow, MobileUnboundAccount } from "../../lib/types";
import type { QueryItem as BankQueryItem } from "../bank/filterQuery";
import { companyHue } from "../bank/transactionType";
import { REASON_LABELS, WorkList, fmtMoney, relativeTime } from "./DevicesView";

type Tab = "needs" | "waiting" | "matched" | "dismissed" | "all";

const TABS: { id: Tab; label: string; statuses: string[] | null }[] = [
  { id: "needs", label: "Needs you", statuses: ["ambiguous", "unmatched"] },
  { id: "waiting", label: "Waiting for statement", statuses: ["pending", "unbound"] },
  { id: "matched", label: "Matched", statuses: ["matched"] },
  { id: "dismissed", label: "Dismissed", statuses: ["ignored", "duplicate"] },
  { id: "all", label: "All", statuses: null },
];

const STATUS: Record<string, { label: string; pill: string }> = {
  ambiguous: { label: "Tied", pill: "pill pill-conflict" },
  unmatched: { label: "No statement row", pill: "pill pill-conflict" },
  pending: { label: "Waiting", pill: "pill pill-fund" },
  unbound: { label: "Account not bound", pill: "pill pill-fund" },
  matched: { label: "Matched", pill: "pill pill-contra" },
  ignored: { label: "Dismissed", pill: "pill pill-soft" },
  duplicate: { label: "Duplicate", pill: "pill pill-soft" },
};

/** No sync for this long: warn on the device strip. */
const STALE_MS = 3 * 86_400_000;

export function PhoneTransactionsView({
  initialTab,
  onOpenSettings,
  onOpenDaybook,
}: {
  initialTab?: string;
  onOpenSettings: () => void;
  onOpenDaybook: (items: BankQueryItem[]) => void;
}) {
  const { prompt } = useDialogs();
  const [tab, setTab] = useState<Tab>((TABS.find((t) => t.id === initialTab)?.id ?? "needs") as Tab);
  const [rows, setRows] = useState<MobileTxnRow[] | null>(null);
  const [work, setWork] = useState<MobileMatchItem[]>([]);
  const [unbound, setUnbound] = useState<MobileUnboundAccount[]>([]);
  const [devices, setDevices] = useState<MobileDevice[]>([]);
  const [open, setOpen] = useState<string | null>(null);
  const [active, setActive] = useState(0);
  const [candidates, setCandidates] = useState<EntryRef[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const bodyRef = useRef<HTMLTableSectionElement>(null);

  const load = async () => {
    try {
      const [r, w, u, d] = await Promise.all([mobileTxnList(), mobileMatchWorkList(), mobileUnboundAccounts(), mobileDevices()]);
      setRows(r);
      setWork(w);
      setUnbound(u);
      setDevices(d);
      setError(null);
    } catch (e) {
      setError(String(e));
      setRows((r) => r ?? []);
    }
  };
  useEffect(() => {
    load();
    const t = setInterval(load, 30_000);
    return () => clearInterval(t);
  }, []);

  const workBy = useMemo(() => new Map(work.map((w) => [w.uuid, w])), [work]);
  const countOf = (t: (typeof TABS)[number]) => (rows ?? []).filter((r) => !t.statuses || t.statuses.includes(r.status)).length;
  const cur = TABS.find((t) => t.id === tab)!;
  const shown = (rows ?? []).filter((r) => !cur.statuses || cur.statuses.includes(r.status));
  const sel = open ? (rows ?? []).find((r) => r.uuid === open) ?? null : null;

  useEffect(() => {
    setCandidates(null);
  }, [open]);
  const focusRow = (i: number) =>
    requestAnimationFrame(() => bodyRef.current?.querySelector<HTMLElement>(`[data-row="${i}"]`)?.focus());
  useEffect(() => {
    setActive(0);
    if (rows) focusRow(0);
  }, [tab, rows === null]);

  const run = async (f: () => Promise<void>, msg: string) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      setNotice(msg);
      setOpen(null);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const findCandidates = async (uuid: string) => {
    try {
      setCandidates(await mobileTxnCandidates(uuid));
    } catch (e) {
      setError(String(e));
    }
  };

  const dismiss = async (r: MobileTxnRow) => {
    const comment = await prompt({
      title: "Dismiss transaction",
      message: `${payee(r)} · ${fmtMoney(r.amount, r.currency)} · ${formatDate(r.entryDate)} leaves the work list and stays unlinked. Why?`,
      placeholder: "e.g. cash refund, not on this statement",
      confirmLabel: "Dismiss",
      required: true,
    });
    if (comment == null) return;
    run(() => mobileDismissTxn(r.uuid, comment.trim()), "Dismissed.");
  };

  const link = (r: MobileTxnRow, e: EntryRef) => run(() => mobileLinkManual(r.uuid, e.id), "Linked — the entry now carries the phone's details.");

  const openEntry = (e: EntryRef) =>
    onOpenDaybook([
      { field: "date", op: "eq", key: null, value: e.entryDate, negate: false },
      { field: "amount", op: "eq", key: null, value: (e.amount / 100).toFixed(2), negate: false },
      { field: "company", op: "eq", key: null, value: e.company, negate: false },
    ]);

  const onKey = (e: KeyboardEvent) => {
    const t = e.target as HTMLElement;
    if (t.closest("input, textarea, select")) return;
    if (/^[1-5]$/.test(e.key) && !e.altKey && !e.ctrlKey) {
      e.preventDefault();
      setTab(TABS[Number(e.key) - 1].id);
      return;
    }
    const row = t.closest<HTMLElement>("[data-row]");
    if (!row) return;
    const i = Number(row.dataset.row);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const n = Math.max(0, Math.min(shown.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)));
      setActive(n);
      focusRow(n);
    } else if (e.key === "Enter") {
      e.preventDefault();
      setOpen(shown[i]?.uuid ?? null);
    }
  };

  const activeDevices = devices.filter((d) => !d.revoked);

  return (
    <div class="page phone-page" onKeyDown={onKey}>
      <PageHeader title="Phone transactions" subtitle="What the paired phones sent, matched to statement entries.">
        <button class="ghost" onClick={load} title="Refresh">
          ↻
        </button>
        <button class="ghost" onClick={onOpenSettings} title="Pair or revoke phones">
          Manage phones…
        </button>
      </PageHeader>

      <div class="device-strip">
        {activeDevices.length === 0 && (
          <span class="hints">
            No phones paired. <button class="link-btn" onClick={onOpenSettings}>Pair a phone →</button>
          </span>
        )}
        {activeDevices.map((d) => {
          const stale = !d.lastSyncAt || Date.now() - d.lastSyncAt > STALE_MS;
          return (
            <span key={d.id} class={stale ? "device-chip stale" : "device-chip"} title={d.lastAddr ? `last from ${d.lastAddr}` : undefined}>
              📱 {d.name} · {companyName(d.company)} · synced {relativeTime(d.lastSyncAt)}
              {stale && " ⚠"}
            </span>
          );
        })}
      </div>

      {error && <p class="error">{error}</p>}
      {notice && <p class="success">{notice}</p>}

      {unbound.length > 0 && (
        <section class="bind-block">
          <h3>Accounts to bind ({unbound.length})</h3>
          <p class="hints">A phone reported an account Tally Bridge can't place yet. Bind it to its ledger and its transactions start matching.</p>
          <WorkList work={unbound} onBound={() => { setNotice("Bound — its transactions are matching now."); load(); }} onError={setError} />
        </section>
      )}

      <div class="tabs" role="tablist">
        {TABS.map((t, i) => (
          <button
            key={t.id}
            role="tab"
            aria-selected={t.id === tab}
            class={t.id === tab ? "tab active" : "tab"}
            onClick={() => setTab(t.id)}
            title={`${t.label} (${i + 1})`}
          >
            {t.label} <span class="tab-count">{rows ? countOf(t) : "…"}</span>
          </button>
        ))}
      </div>

      {rows === null ? (
        <p class="placeholder">Loading…</p>
      ) : shown.length === 0 ? (
        <p class="placeholder">{tab === "needs" ? "✓ Nothing needs you." : "Nothing here."}</p>
      ) : (
        <table class="txn-table phone-table">
          <thead>
            <tr>
              <th>Date</th>
              <th>Payee</th>
              <th>Company</th>
              <th class="num">Amount</th>
              <th>Account</th>
              <th>Status</th>
              <th>Statement entry</th>
            </tr>
          </thead>
          <tbody ref={bodyRef}>
            {shown.map((r, i) => {
              const st = STATUS[r.status] ?? { label: r.status, pill: "pill pill-soft" };
              const why = r.reason && REASON_LABELS[r.reason];
              return (
                <tr
                  key={r.uuid}
                  data-row={i}
                  tabIndex={i === active ? 0 : -1}
                  class={r.uuid === open ? "active" : undefined}
                  onFocus={() => setActive(i)}
                  onClick={() => setOpen(r.uuid)}
                >
                  <td>{formatDate(r.entryDate)}</td>
                  <td>
                    <div class="payee">{payee(r)}</div>
                    {r.givenName && r.counterparty && r.givenName !== r.counterparty && <div class="hints mono-small">{r.counterparty}</div>}
                  </td>
                  <td>
                    <span class="company-chip" style={`--hue:${companyHue(r.company)}`}>
                      {companyName(r.company)}
                    </span>
                  </td>
                  <td class={`num ${r.deposit ? "amt-cr" : "amt-dr"}`}>
                    {r.deposit ? "+" : "−"}
                    {fmtMoney(r.amount, r.currency)}
                    {r.currency !== "INR" && <div class="hints">foreign currency</div>}
                  </td>
                  <td>
                    {r.ledgerName ?? r.institution ?? "?"}
                    {r.accountTail ? ` ····${r.accountTail}` : ""}
                  </td>
                  <td>
                    <span class={st.pill} title={why || undefined}>
                      {st.label}
                    </span>
                  </td>
                  <td>{r.matchedEntry ? <TxnRef r={r.matchedEntry} /> : <span class="hints">{why ?? "—"}</span>}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}

      <Drawer open={!!sel} title={sel ? `${payee(sel)} · ${fmtMoney(sel.amount, sel.currency)}` : ""} onClose={() => setOpen(null)}>
        {sel && (
          <div class="phone-drawer">
            <p>
              <span class={STATUS[sel.status]?.pill ?? "pill pill-soft"}>{STATUS[sel.status]?.label ?? sel.status}</span>{" "}
              {sel.reason && REASON_LABELS[sel.reason] && <span class="hints">{REASON_LABELS[sel.reason]}</span>}
            </p>
            <dl class="kv">
              <dt>Date</dt>
              <dd>{formatDateTime(sel.txnAt)}</dd>
              <dt>Amount</dt>
              <dd class={sel.deposit ? "amt-cr" : "amt-dr"}>
                {sel.deposit ? "Received " : "Paid "}
                {fmtMoney(sel.amount, sel.currency)}
              </dd>
              <dt>Account</dt>
              <dd>
                {sel.ledgerName ?? sel.institution ?? "?"}
                {sel.accountTail ? ` ····${sel.accountTail}` : ""} · {companyName(sel.company)}
              </dd>
              <dt>Phone</dt>
              <dd>{sel.deviceName}</dd>
              {sel.givenName && (
                <>
                  <dt>Named on phone</dt>
                  <dd>{sel.givenName}</dd>
                </>
              )}
              {sel.notes && (
                <>
                  <dt>Notes</dt>
                  <dd>{sel.notes}</dd>
                </>
              )}
              {sel.reference && (
                <>
                  <dt>Reference</dt>
                  <dd class="mono-small">{sel.reference}</dd>
                </>
              )}
              {sel.dismissedComment && (
                <>
                  <dt>Dismissed because</dt>
                  <dd>{sel.dismissedComment}</dd>
                </>
              )}
            </dl>
            {sel.sms && (
              <blockquote class="sms-block">
                {sel.smsSender && <div class="hints">From {sel.smsSender}</div>}
                {sel.sms}
              </blockquote>
            )}
            {sel.mail && (
              <blockquote class="sms-block">
                <div class="hints">
                  Mail from {sel.mail.sender} · {sel.mail.subject}
                </div>
                {sel.mail.body ?? "(the phone didn't send the mail's text)"}
              </blockquote>
            )}

            {sel.matchedEntry && (
              <div class="drawer-section">
                <h4>Linked statement entry</h4>
                <TxnRef r={sel.matchedEntry} />{" "}
                <button class="link-btn" onClick={() => openEntry(sel.matchedEntry!)}>
                  Open in Daybook →
                </button>
              </div>
            )}

            {sel.status === "ambiguous" && (
              <div class="drawer-section">
                <h4>Which entry is it?</h4>
                <p class="hints">Several statement rows fit this transaction.</p>
                {(workBy.get(sel.uuid)?.candidates ?? []).map((e) => (
                  <div key={e.id} class="candidate-row">
                    <TxnRef r={e} />
                    <button class="primary" disabled={busy} onClick={() => link(sel, e)}>
                      Link this
                    </button>
                  </div>
                ))}
              </div>
            )}

            {sel.status === "unmatched" && (
              <div class="drawer-section">
                <h4>Link by hand</h4>
                {candidates === null ? (
                  <button class="ghost" onClick={() => findCandidates(sel.uuid)}>
                    Show statement entries within 7 days…
                  </button>
                ) : candidates.length === 0 ? (
                  <p class="hints">No free entries on this account within 7 days. Import the statement, or dismiss it.</p>
                ) : (
                  candidates.map((e) => (
                    <div key={e.id} class="candidate-row">
                      <TxnRef r={e} />
                      <button class="primary" disabled={busy} onClick={() => link(sel, e)}>
                        Link this
                      </button>
                    </div>
                  ))
                )}
              </div>
            )}

            {(sel.status === "ambiguous" || sel.status === "unmatched") && (
              <div class="drawer-foot">
                <button class="ghost" disabled={busy} onClick={() => dismiss(sel)} title="Leave it unlinked (reason required)">
                  Dismiss…
                </button>
              </div>
            )}
            {(sel.status === "pending" || sel.status === "unbound") && (
              <p class="hints">
                {sel.status === "unbound"
                  ? "Its account isn't bound to a ledger yet — bind it above."
                  : "It links automatically once the statement covering this date is imported."}
              </p>
            )}
          </div>
        )}
      </Drawer>
    </div>
  );
}

const payee = (r: MobileTxnRow) => r.givenName || r.counterparty || "Unnamed transaction";
