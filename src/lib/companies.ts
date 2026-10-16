// Company names by GUID — the one place the UI turns a stored company (always
// a GUID) into a label. Filled from every company list the backend returns
// (`fetchCompanies` feeds it automatically); a GUID never seen shows as-is.

import { useEffect, useState } from "preact/hooks";
import type { TallyCompany } from "./types";

const names = new Map<string, string>();
const listeners = new Set<() => void>();

/** Record company names (GUID → current name). */
export function rememberCompanies(companies: TallyCompany[]): void {
  let changed = false;
  for (const c of companies) {
    if (c.guid && names.get(c.guid) !== c.name) {
      names.set(c.guid, c.name);
      changed = true;
    }
  }
  if (changed) listeners.forEach((l) => l());
}

/** The display name of a stored company GUID. */
export function companyName(guid: string | null | undefined): string {
  if (!guid) return "";
  return names.get(guid) ?? guid;
}

/** Re-render when company names arrive; returns `companyName`. */
export function useCompanyNames(): (guid: string | null | undefined) => string {
  const [, bump] = useState(0);
  useEffect(() => {
    const l = () => bump((n) => n + 1);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return companyName;
}
