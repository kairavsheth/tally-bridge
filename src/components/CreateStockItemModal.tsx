import { useEffect, useRef, useState } from "preact/hooks";
import { createStockItem, stockItemDraft } from "../lib/ipc";
import type { StockItemDraft, TallyMasterRef } from "../lib/types";
import { Modal } from "./Modal";
import { companyName } from "../lib/companies";

/** What the caller knows about the security the new stock item is for. */
export interface StockItemSeed {
  company: string;
  isin?: string | null;
  symbol?: string | null;
  securityName?: string | null;
  /** Text typed into the picker before choosing "Create…". */
  typed?: string | null;
}

/**
 * "Create stock item" — a new Tally stock item in the shape of the existing
 * investment items (Nos, batch-wise with a date of manufacture, the Shares /
 * ETF group) plus its NSE / BSE tickers, the fields corporate actions match
 * on. Prefilled from NSE's / BSE's security lists (by the trade's ISIN, else
 * its symbol, else the name); everything stays editable. On success the new
 * item is handed back so the caller can select it.
 */
export function CreateStockItemModal({
  seed,
  onCreated,
  onCancel,
}: {
  seed: StockItemSeed | null;
  onCreated: (item: TallyMasterRef) => void;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<StockItemDraft | null>(null);
  const [name, setName] = useState("");
  const [group, setGroup] = useState("");
  const [nse, setNse] = useState("");
  const [bse, setBse] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const nameRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!seed) return;
    setDraft(null);
    setError(null);
    stockItemDraft({
      company: seed.company,
      isinHint: seed.isin,
      symbol: seed.symbol,
      securityName: seed.securityName,
      typed: seed.typed,
    })
      .then((d) => {
        setDraft(d);
        setName(d.name);
        setGroup(d.group);
        setNse(d.nse ?? "");
        setBse(d.bse ?? "");
        setTimeout(() => nameRef.current?.focus(), 0);
      })
      .catch((e) => setError(String(e)));
  }, [seed]);

  const create = async () => {
    if (!seed) return;
    setBusy(true);
    setError(null);
    try {
      const item = await createStockItem(seed.company, name, group, nse.trim() || null, bse.trim() || null);
      onCreated(item);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const ready = !!name.trim() && !!group.trim() && !!(nse.trim() || bse.trim());

  return (
    <Modal
      open={!!seed}
      title={`Create stock item in ${companyName(seed?.company)}`}
      onCancel={onCancel}
      footer={
        <>
          <button type="button" onClick={onCancel} disabled={busy}>
            Cancel
          </button>
          <button type="button" class="primary" onClick={create} disabled={busy || !draft || !ready}>
            {busy ? "Creating…" : "Create in Tally"}
          </button>
        </>
      }
    >
      {!draft && !error && <p class="muted">Looking the security up in NSE's / BSE's lists…</p>}
      {draft && (
        <form
          class="create-item-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (ready && !busy) create();
          }}
        >
          <label class="ca-field">
            <span>Name</span>
            <input
              ref={nameRef}
              class="text-input"
              type="text"
              value={name}
              onInput={(e) => setName((e.target as HTMLInputElement).value)}
            />
          </label>
          <label class="ca-field">
            <span>Stock group</span>
            {draft.groups.length > 0 ? (
              <select value={group} onChange={(e) => setGroup((e.target as HTMLSelectElement).value)}>
                {!draft.groups.includes(group) && <option value={group}>{group}</option>}
                {draft.groups.map((g) => (
                  <option key={g} value={g}>
                    {g}
                  </option>
                ))}
              </select>
            ) : (
              <input
                class="text-input"
                type="text"
                value={group}
                onInput={(e) => setGroup((e.target as HTMLInputElement).value)}
              />
            )}
          </label>
          <div class="create-item-tickers">
            <label class="ca-field">
              <span>NSE symbol</span>
              <input
                class="text-input mono"
                type="text"
                value={nse}
                placeholder="e.g. RELIANCE"
                onInput={(e) => setNse((e.target as HTMLInputElement).value.toUpperCase())}
              />
            </label>
            <label class="ca-field">
              <span>BSE symbol</span>
              <input
                class="text-input mono"
                type="text"
                value={bse}
                placeholder="e.g. RELIANCE"
                onInput={(e) => setBse((e.target as HTMLInputElement).value.toUpperCase())}
              />
            </label>
          </div>
          <p class="muted small">
            {draft.source ? `Prefilled from ${draft.source}.` : "Not found in NSE's / BSE's lists — enter the tickers."}
            {draft.isin && ` ISIN ${draft.isin}.`} Created like your other investment items: Nos, batch-wise with a
            date of manufacture.
          </p>
          {draft.existing && (
            <p class="warning">“{draft.existing}” already exists in this company — pick it instead of creating a copy.</p>
          )}
          {draft.warnings.map((w) => (
            <p key={w} class="warning">
              {w}
            </p>
          ))}
          {!(nse.trim() || bse.trim()) && <p class="warn-text small">Enter the NSE and/or BSE symbol.</p>}
          <button type="submit" hidden />
        </form>
      )}
      {error && <p class="error">{error}</p>}
    </Modal>
  );
}
