// Infinite-scroll paging for the Day Book grid. Pure + UI-agnostic so the
// reworked (virtualized) grid can reuse the same logic — it only needs to
// report how far the user has scrolled in rows and how many rows are loaded.

/** Rows fetched per page. */
export const PAGE_SIZE = 100;

/**
 * Start fetching the next page once the user is within this many rows of the
 * loaded end. With PAGE_SIZE 100 this means "fetch the next 100 after scrolling
 * past row 50 of the latest batch".
 */
export const PREFETCH_ROWS = 50;

export interface ScrollState {
  /** 0-based index of the last visible row in the loaded list. */
  lastVisibleRow: number;
  /** Rows currently loaded into the list. */
  loadedCount: number;
  /** Total rows matching the filter (from the page result). */
  total: number;
  /** A fetch is already in flight — don't start another. */
  loading: boolean;
}

/** Whether the next page should be fetched now, given the scroll position. */
export function shouldFetchMore({ lastVisibleRow, loadedCount, total, loading }: ScrollState): boolean {
  if (loading) return false;
  if (loadedCount >= total) return false; // everything is already loaded
  return lastVisibleRow >= loadedCount - PREFETCH_ROWS;
}

export interface ScrollMetrics {
  scrollTop: number;
  clientHeight: number;
  scrollHeight: number;
}

/**
 * Estimate the index of the last visible row from a scroll container's
 * metrics, using the average row height (scrollHeight / loadedCount). Robust to
 * variable row heights and needs no per-row measurement.
 */
export function lastVisibleRowFromScroll(m: ScrollMetrics, loadedCount: number): number {
  if (loadedCount <= 0 || m.scrollHeight <= 0) return 0;
  const avgRow = m.scrollHeight / loadedCount;
  const idx = Math.floor((m.scrollTop + m.clientHeight) / avgRow);
  return Math.min(loadedCount - 1, Math.max(0, idx));
}

/**
 * Convenience: given a scroll container and the current load state, decide
 * whether to prefetch. Wraps the two helpers above for the common DOM case.
 */
export function shouldFetchMoreFromScroll(
  m: ScrollMetrics,
  loadedCount: number,
  total: number,
  loading: boolean
): boolean {
  return shouldFetchMore({
    lastVisibleRow: lastVisibleRowFromScroll(m, loadedCount),
    loadedCount,
    total,
    loading,
  });
}
