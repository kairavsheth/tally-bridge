import type { TallyMasterList } from "./types";

/**
 * A stock-item / godown list as a picker needs it. A failed fetch becomes an
 * empty list carrying the error as its warning, so the picker can say why it
 * is empty instead of a bare "no items".
 */
export async function loadMasterList(p: Promise<TallyMasterList>): Promise<TallyMasterList> {
  try {
    return await p;
  } catch (e) {
    return { items: [], activeRoles: [], stale: true, fromCache: true, fetchedAt: null, warning: String(e) };
  }
}

/**
 * The `emptyText` for a picker over a master list: Tally's warning when the
 * list itself is empty (Tally sent back nothing, or couldn't be reached), else
 * the default "No matches" for a filter that matched nothing.
 */
export function masterEmptyText(
  optionCount: number,
  warning: string | null | undefined,
  fallback: string
): string | undefined {
  if (optionCount > 0) return undefined;
  return warning || fallback;
}
