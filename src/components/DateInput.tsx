// A date field that always reads and types dd/mm/yyyy (the browser's own
// <input type=date> follows the OS locale, which on many machines means US
// month/day order). Typing accepts d/m/yyyy, d-m-yy and yyyy-mm-dd; the 📅
// button opens the native calendar for picking. Value in and out: ISO
// YYYY-MM-DD, or "" for none.
import { useEffect, useRef, useState } from "preact/hooks";

const pad = (n: number) => String(n).padStart(2, "0");

export function isoToDmy(iso: string): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso);
  return m ? `${m[3]}/${m[2]}/${m[1]}` : "";
}

/** "5/10/26", "05-10-2026", "2026-10-05" → "2026-10-05"; null when invalid. */
export function parseDmy(raw: string): string | null {
  const s = raw.trim();
  if (!s) return null;
  let y: number, m: number, d: number;
  const iso = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(s);
  const dmy = /^(\d{1,2})[/.\-\s](\d{1,2})[/.\-\s](\d{2}|\d{4})$/.exec(s);
  if (iso) [y, m, d] = [Number(iso[1]), Number(iso[2]), Number(iso[3])];
  else if (dmy) {
    [d, m, y] = [Number(dmy[1]), Number(dmy[2]), Number(dmy[3])];
    if (y < 100) y += 2000;
  } else return null;
  const dt = new Date(y, m - 1, d);
  if (dt.getFullYear() !== y || dt.getMonth() !== m - 1 || dt.getDate() !== d) return null;
  return `${y}-${pad(m)}-${pad(d)}`;
}

export function DateInput({
  value,
  onChange,
  inputRef,
  title,
  disabled,
  min,
  max,
}: {
  value: string;
  onChange: (iso: string) => void;
  inputRef?: { current: HTMLInputElement | null };
  title?: string;
  disabled?: boolean;
  min?: string;
  max?: string;
}) {
  const [text, setText] = useState(isoToDmy(value));
  const [bad, setBad] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  useEffect(() => {
    setText(isoToDmy(value));
    setBad(false);
  }, [value]);

  const commit = () => {
    if (!text.trim()) {
      setBad(false);
      if (value) onChange("");
      return;
    }
    const iso = parseDmy(text);
    if (!iso) return setBad(true);
    setBad(false);
    setText(isoToDmy(iso));
    if (iso !== value) onChange(iso);
  };

  return (
    <span class="date-input">
      <input
        ref={(el) => {
          if (inputRef) inputRef.current = el;
        }}
        type="text"
        inputMode="numeric"
        class={bad ? "text-input invalid" : "text-input"}
        placeholder="dd/mm/yyyy"
        value={text}
        disabled={disabled}
        title={bad ? "Type the date as dd/mm/yyyy" : title}
        aria-invalid={bad}
        onInput={(e) => setText((e.target as HTMLInputElement).value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
          }
        }}
      />
      <button
        type="button"
        class="icon-btn"
        tabIndex={-1}
        disabled={disabled}
        title="Pick from a calendar"
        onClick={() => {
          const p = picker.current;
          if (!p) return;
          try {
            p.showPicker();
          } catch {
            p.focus();
          }
        }}
      >
        📅
      </button>
      <input
        ref={picker}
        type="date"
        class="date-input-native"
        tabIndex={-1}
        aria-hidden="true"
        value={value}
        min={min}
        max={max}
        onChange={(e) => onChange((e.target as HTMLInputElement).value)}
      />
    </span>
  );
}
