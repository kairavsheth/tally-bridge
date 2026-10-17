// Visual builder for one filter clause: field → (key) → op → value, with a
// value editor matched to the field. Produces the same Clause the typed query
// bar emits, so the two interaction modes share one contract.
import { useEffect, useState } from "preact/hooks";
import { Modal } from "../../components/Modal";
import type { EntryFilterContext } from "../../lib/types";
import { clauseChipLabel, type Clause } from "./filterQuery";

const COMPARE_OPS: [string, string][] = [
  ["eq", "="],
  ["gt", ">"],
  ["ge", "≥"],
  ["lt", "<"],
  ["le", "≤"],
  ["ne", "≠"],
];
const TEXT_OPS: [string, string][] = [
  ["contains", "contains"],
  ["eq", "equals"],
];

function opsFor(field: string): [string, string][] {
  if (field === "date" || field === "amount") return COMPARE_OPS;
  if (field === "ledger" || field === "statement" || field === "expense") return TEXT_OPS;
  return []; // company / type / status — eq only, no selector
}

function defaultOpFor(field: string): string {
  if (field === "ledger" || field === "statement" || field === "expense") return "contains";
  return "eq";
}

export function FilterBuilderModal({
  open,
  ctx,
  onAdd,
  onClose,
}: {
  open: boolean;
  ctx: EntryFilterContext | null;
  onAdd: (c: Clause) => void;
  onClose: () => void;
}) {
  const [field, setField] = useState("company");
  const [key, setKey] = useState("");
  const [op, setOp] = useState("eq");
  const [value, setValue] = useState("");
  const [negate, setNegate] = useState(false);

  useEffect(() => {
    if (open) {
      setField("company");
      setKey("");
      setOp("eq");
      setValue("");
      setNegate(false);
    }
  }, [open]);

  if (!ctx) return null;

  const changeField = (f: string) => {
    setField(f);
    setOp(defaultOpFor(f));
    setValue("");
    setKey(
      f === "statement" ? ctx.statementKeys[0] ?? "" : f === "expense" ? ctx.expenseKeys[0] ?? "" : ""
    );
  };

  const needsKey = field === "statement" || field === "expense";
  const ops = opsFor(field);
  const canAdd = value.trim() !== "" && (!needsKey || !!key);

  const submit = () => {
    if (!canAdd) return;
    onAdd({ field, op, key: needsKey ? key : null, value: value.trim(), negate });
    onClose();
  };

  const setV = (e: Event) => setValue((e.target as HTMLInputElement | HTMLSelectElement).value);

  const valueEditor = () => {
    switch (field) {
      case "date":
        return <input type="date" value={value} onInput={setV} autoFocus />;
      case "amount":
        return <input type="number" step="0.01" placeholder="₹ amount" value={value} onInput={setV} autoFocus />;
      case "company":
        return (
          <select value={value} onChange={setV} autoFocus>
            <option value="">— select company —</option>
            {ctx.companies.map((c) => (
              <option key={c.guid} value={c.guid}>{c.name}</option>
            ))}
          </select>
        );
      case "type":
        return (
          <select value={value} onChange={setV} autoFocus>
            <option value="">— select type —</option>
            {ctx.types.map((t) => (
              <option key={t} value={t}>{t}</option>
            ))}
          </select>
        );
      case "status":
        return (
          <select value={value} onChange={setV} autoFocus>
            <option value="">— select status —</option>
            {ctx.statuses.map((s) => (
              <option key={s} value={s}>{s}</option>
            ))}
          </select>
        );
      case "ledger":
        return (
          <>
            <input list="builder-ledgers" value={value} onInput={setV} placeholder="ledger name" autoFocus />
            <datalist id="builder-ledgers">
              {ctx.ledgers.map((l) => (
                <option key={l.guid} value={l.name} />
              ))}
            </datalist>
          </>
        );
      case "expense": {
        const vals = (ctx.expenseValues as unknown as Record<string, string[]>)[key] ?? [];
        return (
          <>
            <input list="builder-expvals" value={value} onInput={setV} placeholder="value" autoFocus />
            <datalist id="builder-expvals">
              {vals.map((v) => (
                <option key={v} value={v} />
              ))}
            </datalist>
          </>
        );
      }
      default: // statement
        return <input type="text" value={value} onInput={setV} placeholder="value" autoFocus />;
    }
  };

  const preview: Clause = { field, op, key: needsKey ? key : null, value: value.trim() || "…", negate };

  return (
    <Modal
      open={open}
      title="Add filter"
      onCancel={onClose}
      footer={
        <>
          <button class="ghost" onClick={onClose}>Cancel</button>
          <button class="primary" disabled={!canAdd} onClick={submit}>Add filter</button>
        </>
      }
    >
      <div class="filter-builder">
        <label class="fb-row">
          <span>Field</span>
          <select value={field} onChange={(e) => changeField((e.target as HTMLSelectElement).value)}>
            {ctx.fields.map((f) => (
              <option key={f} value={f}>{f}</option>
            ))}
          </select>
        </label>

        {needsKey && (
          <label class="fb-row">
            <span>Key</span>
            <select value={key} onChange={(e) => setKey((e.target as HTMLSelectElement).value)}>
              {(field === "statement" ? ctx.statementKeys : ctx.expenseKeys).map((k) => (
                <option key={k} value={k}>{k}</option>
              ))}
            </select>
          </label>
        )}

        {ops.length > 0 && (
          <label class="fb-row">
            <span>Condition</span>
            <select value={op} onChange={(e) => setOp((e.target as HTMLSelectElement).value)}>
              {ops.map(([o, label]) => (
                <option key={o} value={o}>{label}</option>
              ))}
            </select>
          </label>
        )}

        <label class="fb-row">
          <span>Value</span>
          {valueEditor()}
        </label>

        <label class="fb-row fb-negate">
          <input type="checkbox" checked={negate} onChange={(e) => setNegate((e.target as HTMLInputElement).checked)} />
          <span>Exclude (NOT)</span>
        </label>

        <div class="fb-preview">
          Adds: <span class="query-chip">{clauseChipLabel(preview)}</span>
        </div>
      </div>
    </Modal>
  );
}
