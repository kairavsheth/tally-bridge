// Split an entry across several counterpart ledgers (Daybook › entry ›
// "Split across ledgers…"). E.g. rent + deposit received together: one line
// to Rent Income, one to Tenant Deposit. A line can be **cross-posted**: it
// then goes through one of the company's intercompany links, and its share is
// booked in the other company against a head there (the single-entry
// cross-posting, per line). The backend re-validates everything
// (`db::split::set_split`): at least two lines, amounts adding up to the
// entry's, own-company external heads (or a link + a head in that company).
import { useEffect, useMemo, useState } from "preact/hooks";
import { Btn } from "../../components/Button";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { Modal } from "../../components/Modal";
import { companyName } from "../../lib/companies";
import { rupee } from "../../lib/format";
import { fetchLedgers, listIntercompanyLinks } from "../../lib/ipc";
import type { IntercompanyLink, LedgerEntryRow, SplitLine, SplitLineInput, SplitProposalLine } from "../../lib/types";

interface Draft {
  key: number;
  ledgerGuid: string;
  /** Rupees as typed. */
  amount: string;
  note: string;
  crossPost: boolean;
  pairGuid: string;
  headGuid: string;
  /** What the phone called this part ("Groceries · Company B"). */
  hint?: string;
}

/** One of the company's links, seen from its side. */
interface LinkSide {
  ownGuid: string;
  ownName: string;
  otherCompany: string;
  otherName: string;
}

/** "1,234.50" / "₹ 500" / "-1.25" → paise (null when not a non-zero
 *  amount). A negative line is a deduction netted inside the entry, e.g.
 *  stamp duty withheld from a redemption. */
export function parseRupees(s: string): number | null {
  const t = s.replace(/[₹,\s]/g, "").replace(/^[−–]/, "-");
  const m = /^(-?)(\d*)(?:\.(\d{0,2}))?$/.exec(t);
  if (!m || (!m[2] && !m[3])) return null;
  const paise = Number(m[2] || 0) * 100 + Number(((m[3] ?? "") + "00").slice(0, 2));
  if (paise === 0) return null;
  return m[1] ? -paise : paise;
}

const toRupees = (paise: number) => {
  const a = Math.abs(paise);
  return `${paise < 0 ? "-" : ""}${Math.floor(a / 100)}.${String(a % 100).padStart(2, "0")}`;
};

let nextKey = 1;
const blank = (amount = ""): Draft => ({ key: nextKey++, ledgerGuid: "", amount, note: "", crossPost: false, pairGuid: "", headGuid: "" });

const extOpts = (r: { ledgers: { guid: string; name: string; parent: string | null; isBank: boolean; isCash: boolean; linkGroup: unknown }[] }): ComboOption[] =>
  r.ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup == null).map((l) => ({ value: l.guid, label: l.name, hint: l.parent }));

export function SplitEditor({
  entry,
  lines,
  proposal = [],
  onSave,
  onRemove,
  onCancel,
}: {
  entry: LedgerEntryRow;
  /** The current split (empty when the entry isn't split yet). */
  lines: SplitLine[];
  /** The phone's parts, to start a new split from. */
  proposal?: SplitProposalLine[];
  onSave: (lines: SplitLineInput[]) => Promise<boolean>;
  /** Present when the entry is split: undo it. */
  onRemove?: () => Promise<boolean>;
  onCancel: () => void;
}) {
  const [drafts, setDrafts] = useState<Draft[]>(() =>
    lines.length
      ? lines.map((l) => ({
          key: nextKey++,
          ledgerGuid: l.linkId != null ? "" : l.ledgerGuid,
          amount: toRupees(l.amount),
          note: l.note,
          crossPost: l.linkId != null,
          pairGuid: l.linkId != null ? l.ledgerGuid : "",
          headGuid: l.headGuid ?? "",
        }))
      : proposal.length
        ? proposal.map((p) => ({
            ...blank(toRupees(p.amount)),
            ledgerGuid: p.ledgerGuid ?? "",
            crossPost: p.company != null,
            pairGuid: p.pairGuid ?? "",
            headGuid: p.headGuid ?? "",
            hint: [p.category, p.company && companyName(p.company)].filter(Boolean).join(" · "),
          }))
        : [blank(), blank()]
  );
  const [own, setOwn] = useState<ComboOption[]>([]);
  const [targets, setTargets] = useState<Record<string, ComboOption[]>>({});
  const [links, setLinks] = useState<LinkSide[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    fetchLedgers(entry.company, false, false)
      .then((r) => setOwn(extOpts(r)))
      .catch((e) => setError(String(e)));
    listIntercompanyLinks()
      .then((ls: IntercompanyLink[]) =>
        setLinks(
          ls.flatMap((k): LinkSide[] =>
            k.companyA === entry.company
              ? [{ ownGuid: k.ledgerAGuid, ownName: k.ledgerAName, otherCompany: k.companyB, otherName: k.ledgerBName }]
              : k.companyB === entry.company
                ? [{ ownGuid: k.ledgerBGuid, ownName: k.ledgerBName, otherCompany: k.companyA, otherName: k.ledgerAName }]
                : []
          )
        )
      )
      .catch(() => setLinks([]));
  }, [entry.company]);

  const linkOf = (pair: string) => links.find((l) => l.ownGuid === pair);
  // The other companies' heads, loaded once a line goes through their link.
  useEffect(() => {
    for (const d of drafts) {
      const c = linkOf(d.pairGuid)?.otherCompany;
      if (c && !(c in targets)) {
        setTargets((t) => ({ ...t, [c]: [] }));
        fetchLedgers(c, false, false)
          .then((r) => setTargets((t) => ({ ...t, [c]: extOpts(r) })))
          .catch((e) => setError(String(e)));
      }
    }
  }, [drafts, links]);

  const amounts = drafts.map((d) => parseRupees(d.amount));
  const allocated = amounts.reduce<number>((n, a) => n + (a ?? 0), 0);
  const remaining = entry.amount - allocated;

  const problem = useMemo((): string | null => {
    if (drafts.length < 2) return "Add at least two lines.";
    for (const [i, d] of drafts.entries()) {
      const n = i + 1;
      if (amounts[i] == null) return `Line ${n}: enter an amount.`;
      if (d.crossPost) {
        if (!d.pairGuid) return `Line ${n}: choose the linked company.`;
        if (!d.headGuid) return `Line ${n}: choose the ledger in ${companyName(linkOf(d.pairGuid)?.otherCompany ?? "")}.`;
      } else if (!d.ledgerGuid) return `Line ${n}: choose a ledger.`;
    }
    if (remaining !== 0) return remaining > 0 ? `${rupee(remaining)} still to allocate.` : `${rupee(-remaining)} over the entry's amount.`;
    return null;
  }, [drafts, amounts, remaining, links]);

  const set = (key: number, patch: Partial<Draft>) => setDrafts((ds) => ds.map((d) => (d.key === key ? { ...d, ...patch } : d)));
  const add = () => setDrafts((ds) => [...ds, blank(remaining > 0 ? toRupees(remaining) : "")]);
  const remove = (key: number) => setDrafts((ds) => ds.filter((d) => d.key !== key));
  const fillRemainder = (key: number) => {
    const d = drafts.find((x) => x.key === key);
    const cur = (d && parseRupees(d.amount)) ?? 0;
    if (remaining + cur > 0) set(key, { amount: toRupees(remaining + cur) });
  };

  const save = async () => {
    if (problem) {
      setError(problem);
      return;
    }
    setBusy(true);
    setError(null);
    const out: SplitLineInput[] = drafts.map((d, i) => ({
      ledgerGuid: d.crossPost ? null : d.ledgerGuid,
      amount: amounts[i]!,
      note: d.note.trim(),
      crossPost: d.crossPost ? { pairGuid: d.pairGuid, headGuid: d.headGuid } : null,
    }));
    const ok = await onSave(out).catch((e) => {
      setError(String(e));
      return false;
    });
    setBusy(false);
    if (!ok) setError((e) => e ?? "Couldn't save the split.");
  };

  const unsplit = async () => {
    if (!onRemove) return;
    setBusy(true);
    await onRemove().catch((e) => setError(String(e)));
    setBusy(false);
  };

  const deposit = entry.debitLocked && !entry.creditLocked;
  const linkOptions: ComboOption[] = links.map((l) => ({
    value: l.ownGuid,
    label: `${companyName(l.otherCompany)}`,
    hint: `${l.ownName} ↔ ${l.otherName}`,
  }));

  return (
    <Modal
      open
      wide
      title="Split across ledgers"
      onCancel={onCancel}
      footer={
        <>
          {onRemove && (
            <Btn variant="danger" icon="undo" disabled={busy} onClick={unsplit} title="Book the entry to one ledger again">
              Remove split
            </Btn>
          )}
          <span class="footer-spacer" />
          <Btn icon="x" disabled={busy} onClick={onCancel}>
            Cancel
          </Btn>
          <Btn icon="save" variant="primary" kbd="Ctrl+Enter" disabled={busy || !!problem} onClick={save} title={problem ?? "Save the split"}>
            {busy ? "Saving…" : "Save split"}
          </Btn>
        </>
      }
    >
      <div
        class="split-editor"
        onKeyDown={(ev) => {
          if (ev.key === "Enter" && ev.ctrlKey) {
            ev.preventDefault();
            save();
          }
        }}
      >
        <p class="hints">
          {rupee(entry.amount)} {deposit ? "received" : "paid"} — book it to several ledgers. Cross-post a line to book its share
          in a linked company instead. A deduction (e.g. stamp duty withheld) is a negative line.
          {!lines.length && proposal.length > 0 && " Filled in from the phone: check each ledger, then save."}
        </p>
        <table class="split-table">
          <thead>
            <tr>
              <th>Ledger</th>
              <th class="num">Amount (₹)</th>
              <th>Note</th>
              <th title="Book this line in a linked company">Cross-post</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {drafts.map((d, i) => {
              const link = linkOf(d.pairGuid);
              return (
                <tr key={d.key}>
                  <td class="split-ledger">
                    {d.crossPost ? (
                      <div class="split-xpost">
                        <Combobox
                          options={linkOptions}
                          value={d.pairGuid}
                          onChange={(v) => set(d.key, { pairGuid: v, headGuid: "" })}
                          placeholder="Company…"
                          emptyText="No intercompany links — add one in Settings"
                        />
                        <Combobox
                          options={link ? targets[link.otherCompany] ?? [] : []}
                          value={d.headGuid}
                          disabled={!link}
                          onChange={(v) => set(d.key, { headGuid: v })}
                          placeholder={link ? `Ledger in ${companyName(link.otherCompany)}…` : "Choose the company first"}
                          emptyText="No ledgers cached for that company"
                        />
                      </div>
                    ) : (
                      <Combobox
                        options={own}
                        value={d.ledgerGuid}
                        autoFocus={i === 0 && !lines.length}
                        onChange={(v) => set(d.key, { ledgerGuid: v })}
                        placeholder="Choose ledger…"
                        emptyText="No ledgers cached — refresh from the entry"
                      />
                    )}
                    {d.hint && <div class="hints">📱 {d.hint}</div>}
                  </td>
                  <td class="num">
                    <input
                      type="text"
                      inputMode="decimal"
                      class={`slot-text split-amount${d.amount && amounts[i] == null ? " invalid" : ""}`}
                      value={d.amount}
                      placeholder="0.00"
                      onInput={(ev) => set(d.key, { amount: (ev.target as HTMLInputElement).value })}
                      onKeyDown={(ev) => {
                        if (ev.key === "=") {
                          ev.preventDefault();
                          fillRemainder(d.key);
                        }
                      }}
                      title="Press = to fill in what's left. A deduction is negative (e.g. -1.25)."
                    />
                  </td>
                  <td>
                    <input
                      type="text"
                      class="slot-text"
                      value={d.note}
                      placeholder={d.crossPost ? "Narration there (blank = the entry's)" : "Optional"}
                      onInput={(ev) => set(d.key, { note: (ev.target as HTMLInputElement).value })}
                    />
                  </td>
                  <td class="split-check">
                    <input
                      type="checkbox"
                      checked={d.crossPost}
                      disabled={!links.length}
                      title={links.length ? "Book this line in a linked company" : "No intercompany links for this company"}
                      onChange={() => set(d.key, { crossPost: !d.crossPost })}
                    />
                  </td>
                  <td>
                    <button class="icon-btn" title="Remove line" disabled={drafts.length <= 1} onClick={() => remove(d.key)}>
                      ✕
                    </button>
                  </td>
                </tr>
              );
            })}
          </tbody>
          <tfoot>
            <tr>
              <td>
                <button class="link-btn" onClick={add}>
                  + Add line
                </button>
              </td>
              <td class="num">
                <strong>{rupee(allocated)}</strong>
              </td>
              <td colSpan={3} class={remaining === 0 ? "success inline" : "hints"}>
                {remaining === 0 ? "Adds up ✓" : remaining > 0 ? `${rupee(remaining)} left` : `${rupee(-remaining)} over`}
              </td>
            </tr>
          </tfoot>
        </table>
        {error && <p class="error inline">{error}</p>}
      </div>
    </Modal>
  );
}
