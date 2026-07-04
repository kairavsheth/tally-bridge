// Picks the opposite entry required to confirm a manual contra/transfer
// conversion: same date + amount + opposite direction. A lone match is
// auto-selected; zero candidates blocks the conversion with a message.
import { useEffect, useState } from "preact/hooks";
import type { EntryRef } from "../../lib/types";
import { transferCandidates } from "../../lib/ipc";
import { TxnRef } from "../../components/TxnRef";

export function OppositePicker({
  entryId,
  kind,
  value,
  onChange,
}: {
  entryId: number;
  /** "contra" (same company) | "fundTransfer" (other company) */
  kind: string;
  value: number | null;
  onChange: (id: number | null) => void;
}) {
  const [cands, setCands] = useState<EntryRef[] | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    setCands(null);
    setErr(null);
    transferCandidates(entryId, kind)
      .then((c) => {
        if (!live) return;
        setCands(c);
        if (c.length === 1) onChange(c[0].id); // auto-select the lone match
      })
      .catch((e) => live && setErr(String(e)));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entryId, kind]);

  if (err) return <p class="error">{err}</p>;
  if (!cands) return <p class="placeholder small">Finding the opposite transaction…</p>;
  if (cands.length === 0) {
    return (
      <p class="error">
        No matching opposite transaction (same date and amount, opposite direction
        {kind === "contra" ? ", same company" : ", another company"}) is imported yet.
      </p>
    );
  }
  return (
    <ul class="opposite-list">
      {cands.map((c) => (
        <li key={c.id}>
          <label class="opposite-row">
            <input
              type="radio"
              name={`opp-${entryId}`}
              checked={value === c.id}
              onChange={() => onChange(c.id)}
            />
            <TxnRef r={c} />
          </label>
        </li>
      ))}
    </ul>
  );
}
