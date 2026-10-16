// One modal that applies several bulk actions together over the selection:
// set narration (@mention template), set external ledger, a type change
// (cross-post / convert-to-regular), and a lifecycle action (delete / restore).
// Each section is a toggle; only sections valid for *every* selected row are
// offered. For "select all matching", validity comes from the server-computed
// BulkAvailability and an all-matching apply confirms the count first.
import { useEffect, useMemo, useState } from "preact/hooks";
import type {
  BulkAvailability,
  IntercompanyLink,
  LedgerEntryRow,
  NarrationSegment,
  TallyLedger,
} from "../../lib/types";
import { Modal } from "../../components/Modal";
import { Combobox } from "../../components/Combobox";
import { useDialogs } from "../../components/dialogs";
import {
  bulkApplyNarrationTemplate,
  bulkConvertRegular,
  bulkCrossPost,
  bulkDeleteEntries,
  bulkRestore,
  bulkSetCounterpart,
  narrationFieldOptions,
} from "../../lib/ipc";
import { externalLedgers, isOpenEditable, isTyped, linkLabel, linksForCompany, otherCompany } from "./transactionType";
import { MentionInput } from "./MentionInput";
import { loadTemplates, normalizeSegments, removeTemplate, saveTemplate, templateLabel, type SavedTemplate } from "./narrationTemplates";
import { companyName } from "../../lib/companies";

/** Which bulk actions are valid for the whole selection. */
interface Caps {
  singleCompany: string | null;
  allOpenEditable: boolean;
  allNormalNonMirror: boolean;
  allTyped: boolean;
  anyActive: boolean;
  anyDeleted: boolean;
}

function capsFromSelected(rows: LedgerEntryRow[]): Caps {
  const companies = Array.from(new Set(rows.map((e) => e.company)));
  return {
    singleCompany: companies.length === 1 ? companies[0] : null,
    allOpenEditable: rows.length > 0 && rows.every(isOpenEditable),
    allNormalNonMirror:
      rows.length > 0 && rows.every((e) => e.entryType === "normal" && !e.isMirror && !e.deleted && !e.tallyVoucherId),
    allTyped: rows.length > 0 && rows.every((e) => isTyped(e) && !e.deleted && !e.tallyVoucherId),
    anyActive: rows.some((e) => !e.deleted),
    anyDeleted: rows.some((e) => e.deleted),
  };
}

function capsFromAvailability(a: BulkAvailability): Caps {
  return {
    singleCompany: a.companyCount === 1 ? a.singleCompany : null,
    allOpenEditable: a.allOpenEditable,
    allNormalNonMirror: a.allNormalNonMirror,
    allTyped: a.allTyped,
    anyActive: a.anyActive,
    anyDeleted: a.anyDeleted,
  };
}

type Life = "none" | "delete" | "restore";
type TypeChange = "none" | "crosspost" | "regular";

export function BulkActionsModal({
  count,
  matchAll,
  selectedEntries,
  availability,
  resolveIds,
  ledgersByCompany,
  ensureLedgers,
  links,
  onDone,
  onClose,
  onError,
}: {
  count: number;
  matchAll: boolean;
  selectedEntries: LedgerEntryRow[];
  availability: BulkAvailability;
  resolveIds: () => Promise<number[]>;
  ledgersByCompany: Record<string, TallyLedger[]>;
  ensureLedgers: (company: string) => void;
  links: IntercompanyLink[];
  onDone: (msg: string) => void;
  onClose: () => void;
  onError: (e: string) => void;
}) {
  const dialogs = useDialogs();
  const caps = matchAll ? capsFromAvailability(availability) : capsFromSelected(selectedEntries);

  // Section toggles + their inputs.
  const [doNarr, setDoNarr] = useState(false);
  const [segments, setSegments] = useState<NarrationSegment[]>([]);
  const [fields, setFields] = useState<string[]>([]);
  const [templates, setTemplates] = useState<SavedTemplate[]>([]);

  const [doLedger, setDoLedger] = useState(false);
  const [ledgerGuid, setLedgerGuid] = useState("");

  const [typeChange, setTypeChange] = useState<TypeChange>("none");
  const [linkId, setLinkId] = useState("");
  const [extGuid, setExtGuid] = useState("");

  const [life, setLife] = useState<Life>("none");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    narrationFieldOptions().then(setFields).catch(() => {});
    loadTemplates().then(setTemplates).catch(() => {});
  }, []);

  const company = caps.singleCompany;
  const ownExternal = company ? externalLedgers(ledgersByCompany[company] ?? []) : [];
  const myLinks = company ? linksForCompany(links, company) : [];
  const selectedLink = myLinks.find((l) => String(l.id) === linkId) ?? null;
  const crossCompany = selectedLink && company ? otherCompany(selectedLink, company) : null;
  useEffect(() => {
    if (crossCompany) ensureLedgers(crossCompany);
  }, [crossCompany, ensureLedgers]);
  const crossExternal = externalLedgers(crossCompany ? ledgersByCompany[crossCompany] ?? [] : []);

  const segs = useMemo(() => normalizeSegments(segments), [segments]);

  // Is there at least one runnable, well-formed action?
  const ledgerReady = doLedger && !!ledgerGuid;
  const narrReady = doNarr && segs.length > 0;
  const xpostReady = typeChange === "crosspost" && !!selectedLink && !!extGuid;
  const regularReady = typeChange === "regular";
  const anyReady = ledgerReady || narrReady || xpostReady || regularReady || life !== "none";

  const run = async () => {
    if (matchAll) {
      const ok = await dialogs.confirm({
        title: `Apply to ${count} transactions?`,
        message: `These actions apply to all ${count} transactions matching the current filter (including ones not yet loaded). Inapplicable rows are skipped.`,
        confirmLabel: "Apply",
      });
      if (!ok) return;
    }
    setBusy(true);
    try {
      const ids = await resolveIds();
      const done: string[] = [];
      // Order: narration → ledger → type → lifecycle.
      if (narrReady) done.push(`narration ${await bulkApplyNarrationTemplate(ids, segs)}`);
      if (ledgerReady) {
        const led = ownExternal.find((l) => l.guid === ledgerGuid)!;
        done.push(`ledger ${await bulkSetCounterpart(ids, led.guid, led.name)}`);
      }
      if (xpostReady) {
        const ext = crossExternal.find((l) => l.guid === extGuid)!;
        done.push(`cross-posted ${await bulkCrossPost(ids, selectedLink!.id, ext.guid, ext.name)}`);
      } else if (regularReady) {
        done.push(`reverted ${await bulkConvertRegular(ids)}`);
      }
      if (life === "delete") {
        const reason = await dialogs.prompt({
          title: `Delete ${count} transaction${count === 1 ? "" : "s"}`,
          message: "Reason (applied to all):",
          required: true,
          danger: true,
          confirmLabel: "Delete",
        });
        if (reason) done.push(`deleted ${await bulkDeleteEntries(ids, reason)}`);
      } else if (life === "restore") {
        done.push(`restored ${await bulkRestore(ids)}`);
      }
      onDone(done.length ? `Applied — ${done.join(", ")}.` : "Nothing to apply.");
      onClose();
    } catch (e) {
      onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open
      title={`Bulk actions · ${count} selected${matchAll ? " (all matching)" : ""}`}
      onCancel={onClose}
      footer={
        <>
          <button class="ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <button class="primary" onClick={run} disabled={busy || !anyReady}>
            {busy ? "Applying…" : "Apply"}
          </button>
        </>
      }
    >
      <p class="placeholder small">Tick the actions to apply together. Only actions valid for every selected row are shown.</p>

      {/* Narration */}
      <div class="bulk-section">
        <label class="bulk-toggle">
          <input type="checkbox" checked={doNarr} onChange={(e) => setDoNarr((e.target as HTMLInputElement).checked)} />
          Set narration (@mention columns)
        </label>
        {doNarr && (
          <div class="bulk-section-body">
            <MentionInput fields={fields} value={segments} onChange={setSegments} placeholder="Narration — type, @ to merge a column…" />
            <div class="template-row">
              <button class="ghost" disabled={segs.length === 0} title="Save this template" onClick={() => saveTemplate(segments).then(setTemplates).catch(() => {})}>
                ☆ Save
              </button>
              {templates.map((t, i) => (
                <span class="template-pill" key={i}>
                  <button class="link-btn" onClick={() => setSegments(t.segments)}>
                    {templateLabel(t.segments)}
                  </button>
                  <button class="template-x" title="Remove" onClick={() => removeTemplate(t.segments).then(setTemplates).catch(() => {})}>
                    ✕
                  </button>
                </span>
              ))}
            </div>
          </div>
        )}
      </div>

      {/* Counterpart ledger */}
      {caps.allOpenEditable && company && (
        <div class="bulk-section">
          <label class="bulk-toggle">
            <input type="checkbox" checked={doLedger} onChange={(e) => setDoLedger((e.target as HTMLInputElement).checked)} />
            Set counterpart ledger (external)
          </label>
          {doLedger && (
            <div class="bulk-section-body">
              <Combobox
                options={ownExternal.map((l) => ({ value: l.guid, label: l.name }))}
                value={ledgerGuid}
                onChange={setLedgerGuid}
                placeholder="External ledger…"
                emptyText="No external ledgers"
              />
            </div>
          )}
        </div>
      )}

      {/* Type change */}
      {(caps.allNormalNonMirror || caps.allTyped) && (
        <div class="bulk-section">
          <span class="bulk-toggle-label">Change type</span>
          <div class="bulk-section-body">
            <label class="bulk-radio">
              <input type="radio" name="bulk-type" checked={typeChange === "none"} onChange={() => setTypeChange("none")} /> No change
            </label>
            {caps.allNormalNonMirror && company && (
              <label class="bulk-radio">
                <input type="radio" name="bulk-type" checked={typeChange === "crosspost"} onChange={() => setTypeChange("crosspost")} /> Cross-post
              </label>
            )}
            {caps.allTyped && (
              <label class="bulk-radio">
                <input type="radio" name="bulk-type" checked={typeChange === "regular"} onChange={() => setTypeChange("regular")} /> Convert to regular
              </label>
            )}
            {typeChange === "crosspost" && company && (
              <div class="bulk-xpost">
                <Combobox
                  options={myLinks.map((l) => ({ value: String(l.id), label: linkLabel(l, company), hint: companyName(otherCompany(l, company)) }))}
                  value={linkId}
                  onChange={setLinkId}
                  placeholder="Linked pair…"
                  emptyText="No intercompany links — create one in Settings"
                />
                <Combobox
                  options={crossExternal.map((l) => ({ value: l.guid, label: l.name }))}
                  value={extGuid}
                  onChange={setExtGuid}
                  placeholder={crossCompany ? `External head in ${crossCompany}` : "Choose a pair first"}
                  disabled={!crossCompany}
                  emptyText="No external ledgers"
                />
              </div>
            )}
          </div>
        </div>
      )}

      {/* Lifecycle */}
      {(caps.anyActive || caps.anyDeleted) && (
        <div class="bulk-section">
          <span class="bulk-toggle-label">Lifecycle</span>
          <div class="bulk-section-body">
            <label class="bulk-radio">
              <input type="radio" name="bulk-life" checked={life === "none"} onChange={() => setLife("none")} /> No change
            </label>
            {caps.anyActive && (
              <label class="bulk-radio">
                <input type="radio" name="bulk-life" checked={life === "delete"} onChange={() => setLife("delete")} /> Delete (reason)
              </label>
            )}
            {caps.anyDeleted && (
              <label class="bulk-radio">
                <input type="radio" name="bulk-life" checked={life === "restore"} onChange={() => setLife("restore")} /> Restore
              </label>
            )}
          </div>
        </div>
      )}
    </Modal>
  );
}
