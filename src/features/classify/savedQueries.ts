// Recent and starred Day Book queries. A "query" is just the committed list of
// chips (clauses + free text). We persist them in the encrypted settings table
// (via get/set_setting) so saved filters live alongside the rest of the data at
// rest. Pure helpers (key/label/ranking) are separated from the I/O so they're
// easy to reason about.
import { getSetting, setSetting } from "../../lib/ipc";
import { clauseChipLabel, isClause, type QueryItem } from "./filterQuery";

export interface SavedQuery {
  items: QueryItem[];
  /** Epoch millis of last use (recents) or when starred. */
  ts: number;
  /** Set on entries coming from the starred list. */
  starred?: boolean;
}

const RECENT_KEY = "daybook.recentQueries";
const STARRED_KEY = "daybook.starredQueries";
const RECENT_CAP = 12;

/** Stable, order-independent identity for a committed query. */
export function queryKey(items: QueryItem[]): string {
  return items.map(serializeItem).sort().join("");
}

function serializeItem(it: QueryItem): string {
  return isClause(it)
    ? `c:${it.field}|${it.key ?? ""}|${it.op}|${it.value}|${it.negate ? 1 : 0}`
    : `t:${it.text}`;
}

/** Human summary of a saved query for the dropdown. */
export function savedLabel(items: QueryItem[]): string {
  if (!items.length) return "everything";
  return items.map((it) => (isClause(it) ? clauseChipLabel(it) : `"${it.text}"`)).join("  ·  ");
}

async function loadList(key: string): Promise<SavedQuery[]> {
  try {
    const raw = await getSetting(key);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as SavedQuery[]) : [];
  } catch {
    return [];
  }
}

const saveList = (key: string, list: SavedQuery[]) => setSetting(key, JSON.stringify(list));

export const loadRecent = () => loadList(RECENT_KEY);
export const loadStarred = () => loadList(STARRED_KEY);

/** Record a query as the most-recent (deduped, capped). Returns the new list. */
export async function recordRecent(items: QueryItem[]): Promise<SavedQuery[]> {
  const key = queryKey(items);
  const list = (await loadRecent()).filter((q) => queryKey(q.items) !== key);
  list.unshift({ items, ts: Date.now() });
  const capped = list.slice(0, RECENT_CAP);
  await saveList(RECENT_KEY, capped);
  return capped;
}

/** Toggle a query in the starred list. Returns the new starred list. */
export async function toggleStar(items: QueryItem[]): Promise<SavedQuery[]> {
  const key = queryKey(items);
  const list = await loadStarred();
  const idx = list.findIndex((q) => queryKey(q.items) === key);
  if (idx >= 0) list.splice(idx, 1);
  else list.unshift({ items, ts: Date.now(), starred: true });
  await saveList(STARRED_KEY, list);
  return list;
}

export function isStarred(items: QueryItem[], starred: SavedQuery[]): boolean {
  const key = queryKey(items);
  return starred.some((q) => queryKey(q.items) === key);
}

/** Remove a query from both the recent and starred lists. */
export async function removeSaved(
  items: QueryItem[]
): Promise<{ recent: SavedQuery[]; starred: SavedQuery[] }> {
  const key = queryKey(items);
  const recent = (await loadRecent()).filter((q) => queryKey(q.items) !== key);
  const starred = (await loadStarred()).filter((q) => queryKey(q.items) !== key);
  await saveList(RECENT_KEY, recent);
  await saveList(STARRED_KEY, starred);
  return { recent, starred };
}

/**
 * Suggestions for the current (committed) query: the union of starred + recent
 * (starred flagged, deduped), excluding the exact current query. Saved queries
 * that *extend* the current chips are ranked first (so a partial selection
 * surfaces the fuller saved query), then starred, then most-recent.
 */
export function savedSuggestions(
  current: QueryItem[],
  recent: SavedQuery[],
  starred: SavedQuery[]
): SavedQuery[] {
  const curKey = queryKey(current);
  const byKey = new Map<string, SavedQuery>();
  for (const q of starred) byKey.set(queryKey(q.items), { ...q, starred: true });
  for (const q of recent) {
    const k = queryKey(q.items);
    if (!byKey.has(k)) byKey.set(k, { ...q, starred: false });
  }

  const currentKeys = new Set(current.map(serializeItem));
  const isSuperset = (q: SavedQuery) => {
    const qk = new Set(q.items.map(serializeItem));
    for (const c of currentKeys) if (!qk.has(c)) return false;
    return q.items.length > current.length;
  };

  return [...byKey.values()]
    .filter((q) => queryKey(q.items) !== curKey)
    .sort((a, b) => {
      const sup = Number(isSuperset(b)) - Number(isSuperset(a));
      if (sup) return sup;
      const star = Number(!!b.starred) - Number(!!a.starred);
      if (star) return star;
      return b.ts - a.ts;
    });
}

/** The same recent / starred lists under another screen's keys (Classify
 *  Bank keeps its own: `classifyBank.recentQueries` / `.starredQueries`). */
export function savedQueryStore(prefix: string) {
  const recentKey = `${prefix}.recentQueries`;
  const starredKey = `${prefix}.starredQueries`;
  return {
    loadRecent: () => loadList(recentKey),
    loadStarred: () => loadList(starredKey),
    async recordRecent(items: QueryItem[]): Promise<SavedQuery[]> {
      const key = queryKey(items);
      const list = (await loadList(recentKey)).filter((q) => queryKey(q.items) !== key);
      list.unshift({ items, ts: Date.now() });
      const capped = list.slice(0, RECENT_CAP);
      await saveList(recentKey, capped);
      return capped;
    },
    async toggleStar(items: QueryItem[]): Promise<SavedQuery[]> {
      const key = queryKey(items);
      const list = await loadList(starredKey);
      const idx = list.findIndex((q) => queryKey(q.items) === key);
      if (idx >= 0) list.splice(idx, 1);
      else list.unshift({ items, ts: Date.now(), starred: true });
      await saveList(starredKey, list);
      return list;
    },
    async removeSaved(items: QueryItem[]): Promise<{ recent: SavedQuery[]; starred: SavedQuery[] }> {
      const key = queryKey(items);
      const recent = (await loadList(recentKey)).filter((q) => queryKey(q.items) !== key);
      const starred = (await loadList(starredKey)).filter((q) => queryKey(q.items) !== key);
      await saveList(recentKey, recent);
      await saveList(starredKey, starred);
      return { recent, starred };
    },
  };
}
