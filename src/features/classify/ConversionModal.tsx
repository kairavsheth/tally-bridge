// A friction-ful transaction-type conversion, launched from the row ⋮ menu.
// Confirms the change AND collects the link target (opposite entry / linked
// pair / external head) in the same modal. One `mode` per invocation:
//   contra        → pick same-company opposite (+ reason)        → merge/convert
//   fundTransfer  → pick other-company opposite + linked pair    → link/convert
//   crossPosting  → linked pair + external head (other company)  → convert
//   regular       → confirm: clears the link (removes any mirror)
//   pair          → change the linked family-loan / add-on pair (both sides)
import { useEffect, useMemo, useState } from "preact/hooks";
import type { IntercompanyLink, LedgerEntryRow, TallyLedger } from "../../lib/types";
import { Modal } from "../../components/Modal";
import { Combobox } from "../../components/Combobox";
import { OppositePicker } from "./OppositePicker";
import {
  clearTransferTag,
  convertToCashContra,
  convertToContra,
  convertToCrossPosting,
  convertToTransfer,
  linkFundTransfer,
  mergeContra,
  setTransferPair,
} from "../../lib/ipc";
import {
  cashLedgers,
  externalLedgers,
  isPotential,
  linkLabel,
  linksForCompany,
  otherCompany,
} from "./transactionType";
import { companyName } from "../../lib/companies";

export type ConversionMode = "contra" | "fundTransfer" | "crossPosting" | "regular";

const TITLES: Record<ConversionMode, string> = {
  contra: "Convert to contra",
  fundTransfer: "Convert to transfer",
  crossPosting: "Convert to cross-posting",
  regular: "Convert to a normal transaction",
};

export function ConversionModal({
  entry,
  mode,
  ledgersByCompany,
  ensureLedgers,
  links,
  onDone,
  onClose,
  onError,
}: {
  entry: LedgerEntryRow;
  mode: ConversionMode;
  ledgersByCompany: Record<string, TallyLedger[]>;
  ensureLedgers: (company: string) => void;
  links: IntercompanyLink[];
  onDone: () => void;
  onClose: () => void;
  onError: (e: string) => void;
}) {
  const potential = isPotential(entry);
  const [partnerId, setPartnerId] = useState<number | null>(null);
  const [linkId, setLinkId] = useState("");
  const [extGuid, setExtGuid] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  // Within "contra": a bank↔bank contra (pick opposite) or a bank↔cash contra
  // (pick a Cash ledger). Cash is only offered for a manual conversion of an
  // untyped entry — a detected cash contra is confirmed inline in the grid.
  const cashLeds = useMemo(
    () => cashLedgers(ledgersByCompany[entry.company] ?? []),
    [ledgersByCompany, entry.company]
  );
  const cashAllowed = mode === "contra" && !potential && cashLeds.length > 0;
  const [contraKind, setContraKind] = useState<"bank" | "cash">("bank");
  const asCash = cashAllowed && contraKind === "cash";
  const soleCash = cashLeds.length === 1 ? cashLeds[0] : null;

  const myLinks = useMemo(() => linksForCompany(links, entry.company), [links, entry.company]);
  const selectedLink = myLinks.find((l) => String(l.id) === linkId) ?? null;
  const crossCompany = selectedLink ? otherCompany(selectedLink, entry.company) : null;
  useEffect(() => {
    if (crossCompany) ensureLedgers(crossCompany);
  }, [crossCompany, ensureLedgers]);
  const crossExternal = externalLedgers(crossCompany ? ledgersByCompany[crossCompany] ?? [] : []);

  const title = mode === "contra" && potential ? "Confirm contra"
    : mode === "fundTransfer" && potential ? "Confirm transfer"
    : TITLES[mode];

  // Whether the Confirm button is enabled for the current mode.
  const ready =
    mode === "regular" ? true
    : mode === "contra" ? (asCash ? true : partnerId != null && reason.trim().length > 0)
    : mode === "fundTransfer" ? partnerId != null && !!selectedLink
    : /* crossPosting */ !!selectedLink && !!extGuid;

  const submit = async () => {
    setBusy(true);
    try {
      if (mode === "regular") {
        await clearTransferTag(entry.id);
      } else if (mode === "contra") {
        if (asCash) {
          await convertToCashContra(entry.id);
        } else if (potential) await mergeContra(entry.id, partnerId!, reason.trim());
        else await convertToContra(entry.id, partnerId!, reason.trim());
      } else if (mode === "fundTransfer") {
        if (potential) {
          await linkFundTransfer(entry.id, partnerId!);
          await setTransferPair(entry.id, selectedLink!.id);
        } else {
          await convertToTransfer(entry.id, partnerId!, selectedLink!.id);
        }
      } else {
        const ext = crossExternal.find((l) => l.guid === extGuid)!;
        await convertToCrossPosting(entry.id, selectedLink!.id, ext.guid, ext.name);
      }
      onDone();
      onClose();
    } catch (e) {
      onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const pairPicker = (label: string) => (
    <label class="field">
      <span class="field-label">{label}</span>
      <Combobox
        options={myLinks.map((l) => ({
          value: String(l.id),
          label: linkLabel(l, entry.company),
          hint: companyName(otherCompany(l, entry.company)),
        }))}
        value={linkId}
        onChange={setLinkId}
        placeholder="Linked pair…"
        emptyText="No intercompany links — create one in Settings"
      />
    </label>
  );

  return (
    <Modal
      open
      title={title}
      onCancel={onClose}
      footer={
        <>
          <button class="ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <button class="primary" onClick={submit} disabled={busy || !ready}>
            {busy ? "Working…" : "Confirm"}
          </button>
        </>
      }
    >
      {mode === "regular" && (
        <p>
          This clears the contra / transfer / cross-posting link
          {entry.entryType === "crossPosting" ? " (the generated mirror is removed)" : ""}. The
          original auto-detection, if any, stays on record.
        </p>
      )}

      {mode === "contra" && (
        <>
          {cashAllowed && (
            <div class="seg-toggle">
              <button
                class={contraKind === "bank" ? "seg active" : "seg"}
                onClick={() => setContraKind("bank")}
              >
                Bank ↔ bank
              </button>
              <button
                class={contraKind === "cash" ? "seg active" : "seg"}
                onClick={() => setContraKind("cash")}
              >
                Cash (ATM / withdrawal / deposit)
              </button>
            </div>
          )}

          {asCash ? (
            <p class="placeholder small">
              A bank↔cash movement (contra against Cash). The cash side stays editable in the grid:
              {soleCash
                ? ` it's set to ${soleCash.name} automatically.`
                : " pick the Cash ledger from the dropdown in the row (there are several)."}
            </p>
          ) : (
            <>
              <p class="placeholder small">
                Both bank ledgers will be locked (narration stays editable). Pick the opposite entry
                (same date &amp; amount, same company, opposite direction).
              </p>
              <OppositePicker entryId={entry.id} kind="contra" value={partnerId} onChange={setPartnerId} />
              <label class="field">
                <span class="field-label">Reason</span>
                <input
                  class="text-input"
                  value={reason}
                  onInput={(e) => setReason((e.target as HTMLInputElement).value)}
                  placeholder="Why these two are a contra…"
                />
              </label>
            </>
          )}
        </>
      )}

      {mode === "fundTransfer" && (
        <>
          <p class="placeholder small">
            Pick the opposite entry in the other company, plus the linked family-loan / add-on pair
            that books each side.
          </p>
          <OppositePicker
            entryId={entry.id}
            kind="fundTransfer"
            value={partnerId}
            onChange={setPartnerId}
          />
          {pairPicker("Linked family-loan / add-on pair")}
        </>
      )}

      {mode === "crossPosting" && (
        <>
          <p class="placeholder small">
            Choose the linked pair (this sets the cross-posted company), then the external head it is
            booked under there. A mirror entry is generated in that company.
          </p>
          {pairPicker("Linked pair (sets the cross-posted company)")}
          <label class="field">
            <span class="field-label">External head{crossCompany ? ` in ${crossCompany}` : ""}</span>
            <Combobox
              options={crossExternal.map((l) => ({ value: l.guid, label: l.name }))}
              value={extGuid}
              onChange={setExtGuid}
              placeholder={crossCompany ? "External ledger…" : "Choose a pair first"}
              disabled={!crossCompany}
              emptyText="No external ledgers"
            />
          </label>
        </>
      )}
    </Modal>
  );
}
