// A chip-based @mention input for building a narration template. Typing `@`
// opens a field menu (statement / expense columns); a chosen field becomes an
// inline chip. The value is fully controlled as NarrationSegment[] — the
// trailing editable text is just the last text segment, so the parent always
// holds the complete template (no hidden draft to flush).
import { useMemo, useRef, useState } from "preact/hooks";
import type { NarrationSegment } from "../../lib/types";

/** The trailing editable text (the last segment, if it is text). */
function trailingText(segs: NarrationSegment[]): string {
  const last = segs[segs.length - 1];
  return last && last.field == null ? last.text ?? "" : "";
}

/** Replace the trailing text segment (dropping it when empty). */
function setTrailingText(segs: NarrationSegment[], text: string): NarrationSegment[] {
  const out = [...segs];
  const last = out[out.length - 1];
  if (last && last.field == null) {
    if (text === "") out.pop();
    else out[out.length - 1] = { text };
  } else if (text !== "") {
    out.push({ text });
  }
  return out;
}

export function MentionInput({
  fields,
  value,
  onChange,
  placeholder,
}: {
  fields: string[];
  value: NarrationSegment[];
  onChange: (segs: NarrationSegment[]) => void;
  placeholder?: string;
}) {
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  const draft = trailingText(value);
  // Static head = every segment before the trailing (editable) text segment.
  const headSegs =
    value.length && value[value.length - 1].field == null ? value.slice(0, -1) : value;

  // The @-trigger: a trailing "@prefix" in the draft opens the field menu.
  const trigger = /(^|\s)@([\w-]*)$/.exec(draft);
  const prefix = trigger ? trigger[2].toLowerCase() : null;
  const matches = useMemo(
    () =>
      prefix === null
        ? []
        : fields.filter((f) => f.toLowerCase().includes(prefix)).slice(0, 8),
    [prefix, fields]
  );

  const insertField = (field: string) => {
    if (!trigger) return;
    const before = draft.slice(0, trigger.index + trigger[1].length); // text up to '@'
    let segs = setTrailingText(value, before);
    segs = [...segs, { field }];
    onChange(segs);
    setActive(0);
    inputRef.current?.focus();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (matches.length) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActive((a) => (a + 1) % matches.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActive((a) => (a <= 0 ? matches.length - 1 : a - 1));
        return;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        insertField(matches[active]);
        return;
      }
    }
    // Backspace at the start of an empty draft removes the last chip/segment.
    if (e.key === "Backspace" && draft === "" && value.length) {
      e.preventDefault();
      onChange(value.slice(0, -1));
    }
  };

  return (
    <div class="mention">
      <div class="mention-box" onMouseDown={(e) => {
        // Focus the input unless a chip's remove button was clicked.
        if (!(e.target as HTMLElement).closest(".mention-chip-x")) {
          e.preventDefault();
          inputRef.current?.focus();
        }
      }}>
        {headSegs.map((s, i) =>
          s.field != null ? (
            <span class="mention-chip" key={i}>
              @{s.field}
              <button
                class="mention-chip-x"
                tabIndex={-1}
                aria-label={`remove ${s.field}`}
                onClick={() => onChange(value.filter((_, j) => j !== i))}
              >
                ×
              </button>
            </span>
          ) : (
            <span class="mention-text" key={i}>
              {s.text}
            </span>
          )
        )}
        <input
          ref={inputRef}
          class="mention-input"
          value={draft}
          placeholder={value.length ? "" : placeholder ?? "Type, use @ to insert a field…"}
          onInput={(e) => {
            onChange(setTrailingText(value, (e.target as HTMLInputElement).value));
            setActive(0);
          }}
          onKeyDown={onKeyDown}
        />
      </div>
      {matches.length > 0 && (
        <ul class="mention-menu">
          {matches.map((f, i) => (
            <li
              key={f}
              class={i === active ? "active" : ""}
              onMouseDown={(e) => {
                e.preventDefault();
                insertField(f);
              }}
            >
              @{f}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
