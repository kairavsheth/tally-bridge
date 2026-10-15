// Recent + starred queries for the Classify Trades filter — the trade analogue of
// the Day Book's `savedQueries`. The generic ranking/identity helpers
// (`queryKey`, `savedSuggestions`, `isStarred`) are shared with the Day Book;
// only the persistence keys and the chip-label formatting differ (a query is
// just a committed list of chips, stored in the encrypted settings table).
import { getSetting, setSetting } from "../../lib/ipc";
import { isClause, type QueryItem } from "../classify/filterQuery";
import { queryKey, type SavedQuery } from "../classify/savedQueries";
import { tradeChipLabel } from "./tradeFilter";

export { queryKey, savedSuggestions, isStarred, type SavedQuery } from "../classify/savedQueries";

const RECENT_KEY = "trades.recentQueries";
const STARRED_KEY = "trades.starredQueries";
const RECENT_CAP = 12;

/** Human summary of a saved query for the dropdown. */
export function tradeSavedLabel(items: QueryItem[]): string {
  if (!items.length) return "everything";
  return items.map((it) => (isClause(it) ? tradeChipLabel(it) : `"${it.text}"`)).join("  ·  ");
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

export const loadRecentTrades = () => loadList(RECENT_KEY);
export const loadStarredTrades = () => loadList(STARRED_KEY);

/** Record a query as the most-recent (deduped, capped). Returns the new list. */
export async function recordRecentTrade(items: QueryItem[]): Promise<SavedQuery[]> {
  const key = queryKey(items);
  const list = (await loadRecentTrades()).filter((q) => queryKey(q.items) !== key);
  list.unshift({ items, ts: Date.now() });
  const capped = list.slice(0, RECENT_CAP);
  await saveList(RECENT_KEY, capped);
  return capped;
}

/** Toggle a query in the starred list. Returns the new starred list. */
export async function toggleStarTrade(items: QueryItem[]): Promise<SavedQuery[]> {
  const key = queryKey(items);
  const list = await loadStarredTrades();
  const idx = list.findIndex((q) => queryKey(q.items) === key);
  if (idx >= 0) list.splice(idx, 1);
  else list.unshift({ items, ts: Date.now(), starred: true });
  await saveList(STARRED_KEY, list);
  return list;
}

/** Remove a query from both the recent and starred lists. */
export async function removeSavedTrade(
  items: QueryItem[]
): Promise<{ recent: SavedQuery[]; starred: SavedQuery[] }> {
  const key = queryKey(items);
  const recent = (await loadRecentTrades()).filter((q) => queryKey(q.items) !== key);
  const starred = (await loadStarredTrades()).filter((q) => queryKey(q.items) !== key);
  await saveList(RECENT_KEY, recent);
  await saveList(STARRED_KEY, starred);
  return { recent, starred };
}
