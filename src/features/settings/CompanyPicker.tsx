import type { TallyCompany } from "../../lib/types";

/** Checkbox list of companies; the first checkbox autofocuses when asked. */
export function CompanyPicker(props: {
  companies: TallyCompany[];
  ticked: Set<string>;
  onToggle: (guid: string) => void;
  autoFocusFirst?: boolean;
  disabled?: boolean;
}) {
  return (
    <ul class="company-picker">
      {props.companies.map((c, i) => (
        <li key={c.guid}>
          <label>
            <input
              type="checkbox"
              checked={props.ticked.has(c.guid)}
              disabled={props.disabled}
              ref={(el) => {
                if (el && i === 0 && props.autoFocusFirst) el.focus();
              }}
              onChange={() => props.onToggle(c.guid)}
            />{" "}
            {c.name}
          </label>
        </li>
      ))}
    </ul>
  );
}

export function toggleIn(set: Set<string>, guid: string): Set<string> {
  const next = new Set(set);
  if (next.has(guid)) next.delete(guid);
  else next.add(guid);
  return next;
}
