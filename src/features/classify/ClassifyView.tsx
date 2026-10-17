import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  bulkDeleteEntries,
  clearEntryCounterpart,
  confirmCashContra,
  entryFilterContext,
  fetchLedgers,
  getEntry,
  listIntercompanyLinks,
  queryEntries,
  queryEntryIds,
  restoreEntry,
  voidStatement,
  setEntryCounterpart,
  setEntryNarration,
  setTransferPair,
} from "../../lib/ipc";
import { Combobox } from "../../components/Combobox";
import { useDialogs } from "../../components/dialogs";
import type {
  BulkAvailability,
  EntryFilterContext,
  IntercompanyLink,
  LedgerEntryRow,
  TallyLedger,
} from "../../lib/types";
import { QueryBar } from "./QueryBar";
import { RowDetail } from "./RowDetail";
import { RowMenu } from "./RowMenu";
import { ConversionModal, type ConversionMode } from "./ConversionModal";
import { BulkActionBar } from "./BulkActionBar";
import { implicitDateDefaultLabel, itemsToQuery, type QueryItem } from "./filterQuery";
import { PAGE_SIZE, shouldFetchMoreFromScroll } from "./pagination";
import {
  cashLedgers,
  companyHue,
  detectedType,
  detectionLabel,
  externalLedgers,
  ledgerCellRole,
  isCashContraPotential,
  isPosted,
  isPotential,
  linkOwnLedger,
  linksForCompany,
  otherCompany,
  typeBadgeClass,
  typeLabel,
  typeRowClass,
} from "./transactionType";
import {
  loadRecent,
  loadStarred,
  recordRecent,
  removeSaved,
  toggleStar,
  type SavedQuery,
} from "./savedQueries";
import { companyName } from "../../lib/companies";

function formatAmount(paise: number): string {
  return (Math.abs(paise) / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

const COL_COUNT = 11; // for the detail row's colSpan

/** Worth saving to history? Skip the empty (implicit-default) query. */
function isRecordableQuery(items: QueryItem[]): boolean {
  return items.length > 0;
}

const EMPTY_AVAIL: BulkAvailability = {
  companyCount: 0,
  singleCompany: null,
  allOpenEditable: false,
  allNormalNonMirror: false,
  allTyped: false,
  anyDeleted: false,
  anyActive: false,
  anyPosted: false,
};

// Keyboard-first Day Book grid: type-coloured roving-tabindex rows, checkbox
// selection (with "select all matching"), inline narration/ledger editing, a ⋮
// menu for type conversions + delete/restore, and an inline expandable detail
// that nests the linked counter-entry. Selection and per-row editing are
// mutually exclusive.
export function ClassifyView() {
  const dialogs = useDialogs();
  const [items, setItems] = useState<QueryItem[]>([]);
  const [ctx, setCtx] = useState<EntryFilterContext | null>(null);
  const [entries, setEntries] = useState<LedgerEntryRow[]>([]);
  const [total, setTotal] = useState(0);
  const [avail, setAvail] = useState<BulkAvailability>(EMPTY_AVAIL);
  const [loading, setLoading] = useState(false);
  const loadingRef = useRef(false);
  const scrollRef = useRef<HTMLDivElement>(null);
  const [ledgersByCompany, setLedgersByCompany] = useState<Record<string, TallyLedger[]>>({});
  const ledgersRequested = useRef<Set<string>>(new Set());
  const [links, setLinks] = useState<IntercompanyLink[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Selection + roving focus + the inline-expanded row + the conversion modal.
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [matchAll, setMatchAll] = useState(false);
  const [activeIdx, setActiveIdx] = useState(0);
  const [expandedId, setExpandedId] = useState<number | null>(null);
  // The linked counter-entry (transfer / cross-posting) of the expanded row,
  // rendered as a nested row above its metadata.
  const [expandedPartner, setExpandedPartner] = useState<LedgerEntryRow | null>(null);
  const [convert, setConvert] = useState<{ entry: LedgerEntryRow; mode: ConversionMode } | null>(null);
  const rowEls = useRef<(HTMLTableRowElement | null)[]>([]);

  const selectionActive = matchAll || selected.size > 0;
  const effectiveCount = matchAll ? total : selected.size;

  // Saved/recent queries.
  const [recent, setRecent] = useState<SavedQuery[]>([]);
  const [starred, setStarred] = useState<SavedQuery[]>([]);
  const itemsRef = useRef(items);
  itemsRef.current = items;
  const recordTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    loadRecent().then(setRecent).catch(() => {});
    loadStarred().then(setStarred).catch(() => {});
    listIntercompanyLinks().then(setLinks).catch(() => {});
    return () => {
      if (recordTimer.current) clearTimeout(recordTimer.current);
    };
  }, []);

  const clearRecordTimer = () => {
    if (recordTimer.current) clearTimeout(recordTimer.current);
    recordTimer.current = null;
  };
  const onInputBlur = () => {
    clearRecordTimer();
    recordTimer.current = setTimeout(() => {
      if (isRecordableQuery(itemsRef.current)) recordRecent(itemsRef.current).then(setRecent).catch(() => {});
    }, 5000);
  };

  useEffect(() => {
    entryFilterContext()
      .then(setCtx)
      .catch((e) => setError(String(e)));
  }, []);

  const ensureLedgers = useCallback((company: string) => {
    if (!company || ledgersRequested.current.has(company)) return;
    ledgersRequested.current.add(company);
    fetchLedgers(company, false, false)
      .then((r) => setLedgersByCompany((m) => ({ ...m, [company]: r.ledgers })))
      .catch(() => {});
  }, []);

  const fetchPage = async (offset: number, limit: number, mode: "replace" | "append") => {
    if (loadingRef.current) return;
    loadingRef.current = true;
    setLoading(true);
    try {
      const page = await queryEntries(itemsToQuery(items, { limit, offset }));
      setTotal(page.total);
      setAvail(page.availability);
      setEntries((prev) => (mode === "append" ? [...prev, ...page.rows] : page.rows));
    } catch (e) {
      setError(String(e));
    } finally {
      loadingRef.current = false;
      setLoading(false);
    }
  };

  // Re-run from the top (debounced) whenever the filter changes. Reset selection.
  useEffect(() => {
    setSelected(new Set());
    setMatchAll(false);
    setExpandedId(null);
    const h = setTimeout(() => fetchPage(0, PAGE_SIZE, "replace"), 250);
    return () => clearTimeout(h);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [items]);

  // Keep the loaded window after a mutation (don't jump back to one page).
  const reload = () => fetchPage(0, Math.max(PAGE_SIZE, entries.length), "replace");

  const onScroll = () => {
    const el = scrollRef.current;
    if (el && shouldFetchMoreFromScroll(el, entries.length, total, loadingRef.current)) {
      fetchPage(entries.length, PAGE_SIZE, "append");
    }
  };

  useEffect(() => {
    for (const c of new Set(entries.map((e) => e.company))) ensureLedgers(c);
  }, [entries, ensureLedgers]);

  useEffect(() => {
    setActiveIdx((i) => Math.min(Math.max(0, i), Math.max(0, entries.length - 1)));
    setSelected((s) => {
      const ids = new Set(entries.map((e) => e.id));
      const next = new Set([...s].filter((id) => ids.has(id)));
      return next.size === s.size ? s : next;
    });
  }, [entries]);

  useEffect(() => {
    rowEls.current[activeIdx]?.focus({ preventScroll: false });
  }, [activeIdx]);

  // Load the expanded row's linked counter-entry (and its company's ledgers,
  // for the inline external editor on the nested row).
  useEffect(() => {
    setExpandedPartner(null);
    if (expandedId == null) return;
    const e = entries.find((x) => x.id === expandedId);
    // Include the contra partner (the superseded, merged-away entry) so the
    // expanded view can show both merged transactions' metadata.
    const pid =
      e?.fundTransferPartner?.id ?? e?.crossPostPartner?.id ?? e?.contraPartner?.id ?? null;
    if (pid == null) return;
    let live = true;
    getEntry(pid)
      .then((p) => {
        if (!live) return;
        setExpandedPartner(p);
        if (p) ensureLedgers(p.company);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [expandedId, entries, ensureLedgers]);

  const wrap = async (p: Promise<unknown>) => {
    setError(null);
    try {
      await p;
      await reload();
    } catch (e) {
      setError(String(e));
    }
  };

  const toggleSelect = (id: number) => {
    setMatchAll(false);
    setExpandedId(null);
    setSelected((s) => {
      const next = new Set(s);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const allLoadedSelected = entries.length > 0 && selected.size === entries.length;
  const toggleSelectAll = () => {
    setExpandedId(null);
    if (selectionActive) {
      setSelected(new Set());
      setMatchAll(false);
    } else {
      setSelected(new Set(entries.map((e) => e.id)));
    }
  };
  const clearSelection = () => {
    setSelected(new Set());
    setMatchAll(false);
  };

  const resolveIds = async (): Promise<number[]> =>
    matchAll ? queryEntryIds(itemsToQuery(items)) : [...selected];

  const deleteOne = async (e: LedgerEntryRow) => {
    const comment = await dialogs.prompt({
      title: "Delete transaction",
      message: "Soft-deletes this entry. Reason (required):",
      required: true,
      danger: true,
      confirmLabel: "Delete",
    });
    if (comment) wrap(bulkDeleteEntries([e.id], comment));
  };

  const voidOne = async (e: LedgerEntryRow) => {
    const comment = await dialogs.prompt({
      title: "Void whole statement",
      message:
        "Soft-deletes every transaction imported from this entry's statement file and lets the " +
        "file be imported again (e.g. against the right account). Refused if any of them is " +
        "already pushed to Tally. Reason (required):",
      required: true,
      danger: true,
      confirmLabel: "Void statement",
    });
    if (comment) wrap(voidStatement(e.statementId, comment));
  };

  const toggleExpand = (id: number) => {
    if (selectionActive) return; // editing disabled while selecting
    setExpandedId((cur) => (cur === id ? null : id));
  };

  // Grid keyboard map (roving tabindex). Ignored while typing in a field.
  const onGridKey = (ev: KeyboardEvent) => {
    const tag = (ev.target as HTMLElement).tagName;
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
    if (!entries.length) return;
    const e = entries[activeIdx];
    switch (ev.key) {
      case "ArrowDown": {
        ev.preventDefault();
        const ni = Math.min(entries.length - 1, activeIdx + 1);
        setActiveIdx(ni);
        if (ev.shiftKey) toggleSelect(entries[ni].id);
        break;
      }
      case "ArrowUp": {
        ev.preventDefault();
        const ni = Math.max(0, activeIdx - 1);
        setActiveIdx(ni);
        if (ev.shiftKey) toggleSelect(entries[ni].id);
        break;
      }
      case " ":
        ev.preventDefault();
        if (e) toggleSelect(e.id);
        break;
      case "a":
        ev.preventDefault();
        toggleSelectAll();
        break;
      case "Enter":
      case "e":
        ev.preventDefault();
        if (e) toggleExpand(e.id);
        break;
      case "Delete":
      case "Backspace":
        ev.preventDefault();
        if (e && !e.deleted && !selectionActive && !isPosted(e)) void deleteOne(e);
        break;
      case "Escape":
        if (selectionActive) {
          ev.preventDefault();
          clearSelection();
        } else if (expandedId != null) {
          ev.preventDefault();
          setExpandedId(null);
        }
        break;
    }
  };

  return (
    <section class="daybook">
      <h2>Day Book</h2>

      <div class="daybook-filter">
        <QueryBar
          items={items}
          onItemsChange={setItems}
          ctx={ctx}
          recent={recent}
          starred={starred}
          onApplySaved={setItems}
          onToggleStar={(it) => toggleStar(it).then(setStarred).catch(() => {})}
          onRemoveSaved={(it) =>
            removeSaved(it)
              .then(({ recent: r, starred: s }) => {
                setRecent(r);
                setStarred(s);
              })
              .catch(() => {})
          }
          onInputFocus={clearRecordTimer}
          onInputBlur={onInputBlur}
        />
        <span class="daybook-count">
          {loading && <span class="daybook-spinner" aria-label="Loading" />}
          Showing {entries.length} of {total}
          {total === 1 ? " match" : " matches"}
          {implicitDateDefaultLabel(items) && (
            <span class="daybook-default"> · {implicitDateDefaultLabel(items)} (default)</span>
          )}
        </span>
      </div>

      {loading && <div class="daybook-loading" aria-hidden="true" />}
      {error && <p class="error">{error}</p>}
      {notice && <p class="cache-note">{notice}</p>}
      {!entries.length && !loading && (
        <p class="placeholder">
          {items.length ? "No transactions match this filter." : "No transactions yet."}
        </p>
      )}

      {selectionActive && (
        <BulkActionBar
          count={effectiveCount}
          matchAll={matchAll}
          selectedEntries={entries.filter((e) => selected.has(e.id))}
          availability={avail}
          resolveIds={resolveIds}
          ledgersByCompany={ledgersByCompany}
          ensureLedgers={ensureLedgers}
          links={links}
          onDone={(msg) => {
            setNotice(msg);
            clearSelection();
            reload();
          }}
          onError={setError}
          onClear={clearSelection}
        />
      )}

      {entries.length > 0 && (
        <div class="daybook-scroll" ref={scrollRef} onScroll={onScroll}>
          {allLoadedSelected && !matchAll && total > entries.length && (
            <div class="select-all-banner">
              All {entries.length} loaded transactions selected.{" "}
              <button class="link-btn" onClick={() => setMatchAll(true)}>
                Select all {total} matching
              </button>
            </div>
          )}
          {matchAll && (
            <div class="select-all-banner">
              All {total} matching transactions selected.{" "}
              <button class="link-btn" onClick={clearSelection}>
                Clear selection
              </button>
            </div>
          )}

          <table class="txn-table daybook-grid" onKeyDown={onGridKey}>
            <thead>
              <tr>
                <th class="col-sel">
                  <input
                    type="checkbox"
                    checked={matchAll || allLoadedSelected}
                    onChange={toggleSelectAll}
                    aria-label="Select all loaded"
                  />
                </th>
                <th class="col-exp"></th>
                <th>Date</th>
                <th>Company</th>
                <th>Debit ledger</th>
                <th>Credit ledger</th>
                <th>Type</th>
                <th class="num">Amount</th>
                <th class="col-narr">Narration</th>
                <th>Status</th>
                <th class="col-menu"></th>
              </tr>
            </thead>
            <tbody>
              {entries.map((e, i) => {
                const posted = isPosted(e);
                return (
                  <>
                    <tr
                      key={e.id}
                      ref={(el) => {
                        rowEls.current[i] = el;
                      }}
                      tabIndex={i === activeIdx ? 0 : -1}
                      class={`grid-row ${typeRowClass(e.entryType)}${i === activeIdx ? " active" : ""}${
                        selected.has(e.id) || matchAll ? " selected" : ""
                      }${e.deleted ? " row-skip" : ""}${posted ? " row-posted" : ""}${
                        isPotential(e) ? " row-potential" : ""
                      }${expandedId === e.id ? " expanded" : ""}`}
                      onFocus={() => setActiveIdx(i)}
                      onClick={() => setActiveIdx(i)}
                    >
                      <td class="col-sel">
                        <input
                          type="checkbox"
                          checked={selected.has(e.id) || matchAll}
                          disabled={matchAll}
                          onClick={(ev) => ev.stopPropagation()}
                          onChange={() => toggleSelect(e.id)}
                          aria-label="Select row"
                        />
                      </td>
                      <td class="col-exp">
                        <button
                          class="exp-toggle"
                          disabled={selectionActive}
                          title={selectionActive ? "Clear selection to edit rows" : "Expand / collapse"}
                          onClick={(ev) => {
                            ev.stopPropagation();
                            toggleExpand(e.id);
                          }}
                        >
                          {expandedId === e.id ? "▾" : "▸"}
                        </button>
                      </td>
                      <td class="small">{e.entryDate}</td>
                      <td>
                        <span class="company-chip" style={`--hue:${companyHue(e.company)}`}>
                          {companyName(e.company)}
                        </span>
                      </td>
                      <LedgerCell
                        entry={e}
                        side="debit"
                        editable={!posted && !selectionActive}
                        ledgers={ledgersByCompany[e.company] ?? []}
                        links={links}
                        onChanged={reload}
                        onError={setError}
                      />
                      <LedgerCell
                        entry={e}
                        side="credit"
                        editable={!posted && !selectionActive}
                        ledgers={ledgersByCompany[e.company] ?? []}
                        links={links}
                        onChanged={reload}
                        onError={setError}
                      />
                      <td>
                        <span class={`badge ${typeBadgeClass(e.entryType)}`}>{typeLabel(e.entryType)}</span>
                        {e.entryType === "crossPosting" && (
                          <span
                            class="badge badge-soft"
                            title={e.isMirror ? "Booked here (target)" : "Occurred here (source)"}
                          >
                            {e.isMirror ? "target" : "source"}
                          </span>
                        )}
                        {isPotential(e) && <span class="badge badge-dup">potential</span>}
                        {(() => {
                          const p = e.contraPartner ?? e.fundTransferPartner ?? e.crossPostPartner;
                          // Show the masked tail only when the counterpart has a
                          // real account (a cross-posting source points at the
                          // generated mirror, which has none — so nothing shown).
                          return p && p.accountTail ? (
                            <span class="partner-tail" title={p.ledgerName}>
                              ↔ ····{p.accountTail}
                            </span>
                          ) : null;
                        })()}
                        {/* Show the original detection whenever the current type
                            differs from it (cleared to normal, or re-typed to
                            something else) — but not when it still matches. A
                            cashContra detection counts as a contra, so a pending
                            or confirmed cash contra shows no "was" chip. */}
                        {e.transferDetection &&
                          detectedType(e.transferDetection.kind) !== e.entryType && (
                            <span class="badge badge-soft" title="Originally auto-detected — type since changed">
                              was {detectionLabel(e.transferDetection.kind)}
                            </span>
                          )}
                      </td>
                      <td class="num">{formatAmount(e.amount)}</td>
                      <NarrationCell
                        entry={e}
                        editable={!posted && !selectionActive}
                        onChanged={reload}
                        onError={setError}
                      />
                      <td>
                        <span class={`badge ${e.status === "valid" ? "badge-ok" : "badge-dup"}`}>
                          {e.status}
                        </span>
                        {posted && (
                          <span class="badge badge-voucher" title="Pushed to Tally — read-only">
                            Voucher #{e.tallyVoucherId}
                          </span>
                        )}
                        {e.overridden && (
                          <span
                            class="badge badge-override"
                            title={e.overrideComment ?? "Imported with an override"}
                          >
                            override
                          </span>
                        )}
                        {e.statementOverridden && (
                          <span
                            class="badge badge-override"
                            title="Statement imported despite a balance mismatch — expand for the reason"
                          >
                            balance override
                          </span>
                        )}
                        {e.deleted && <span class="badge badge-del">deleted</span>}
                      </td>
                      <td class="col-menu">
                        <RowMenu
                          entry={e}
                          disabled={selectionActive || posted}
                          onConvert={(mode) => setConvert({ entry: e, mode })}
                          onDelete={() => void deleteOne(e)}
                          onRestore={() => wrap(restoreEntry(e.id))}
                          onVoidStatement={() => void voidOne(e)}
                        />
                      </td>
                    </tr>
                    {/* The editable nested row is for transfer / cross-posting
                        (two active entries); a merged contra is one record, so
                        its partner appears only as metadata in RowDetail below. */}
                    {expandedId === e.id && !selectionActive && expandedPartner &&
                      (e.fundTransferPartner || e.crossPostPartner) && (
                      <tr class={`grid-row linked-row ${typeRowClass(expandedPartner.entryType)}`} key={`l-${e.id}`}>
                        <td class="col-sel"></td>
                        <td class="col-exp linked-arrow" title="Linked transaction">↳</td>
                        <td class="small"></td>
                        <td>
                          <span class="company-chip" style={`--hue:${companyHue(expandedPartner.company)}`}>
                            {companyName(expandedPartner.company)}
                          </span>
                        </td>
                        <LedgerCell
                          entry={expandedPartner}
                          side="debit"
                          editable={!isPosted(expandedPartner)}
                          ledgers={ledgersByCompany[expandedPartner.company] ?? []}
                          links={links}
                          onChanged={reload}
                          onError={setError}
                        />
                        <LedgerCell
                          entry={expandedPartner}
                          side="credit"
                          editable={!isPosted(expandedPartner)}
                          ledgers={ledgersByCompany[expandedPartner.company] ?? []}
                          links={links}
                          onChanged={reload}
                          onError={setError}
                        />
                        {/* Type / amount / narration / status are the same as
                            the primary row, so they're left blank here. */}
                        <td></td>
                        <td class="num"></td>
                        <td class="cell-narration"></td>
                        <td></td>
                        <td class="col-menu"></td>
                      </tr>
                    )}
                    {expandedId === e.id && !selectionActive && (
                      <tr class="detail-row" key={`d-${e.id}`}>
                        <td></td>
                        <td colSpan={COL_COUNT - 1}>
                          <RowDetail entry={e} partner={expandedPartner} onError={setError} />
                        </td>
                      </tr>
                    )}
                  </>
                );
              })}
            </tbody>
          </table>
          {entries.length < total && (
            <p class="daybook-more">
              {loading ? "Loading more…" : `Scroll for more (${total - entries.length} left)`}
            </p>
          )}
        </div>
      )}

      {entries.length > 0 && (
        <div class="daybook-hints">
          <span><kbd>↑</kbd><kbd>↓</kbd> move</span>
          <span><kbd>Space</kbd> select</span>
          <span><kbd>Shift</kbd>+<kbd>↑↓</kbd> range</span>
          <span><kbd>a</kbd> select page</span>
          <span><kbd>Enter</kbd>/<kbd>e</kbd> expand</span>
          <span><kbd>Del</kbd> delete</span>
          <span><kbd>Esc</kbd> clear</span>
          <span class="hint-sep">edit narration &amp; ledger inline · convert via ⋮</span>
        </div>
      )}

      {convert && (
        <ConversionModal
          entry={convert.entry}
          mode={convert.mode}
          ledgersByCompany={ledgersByCompany}
          ensureLedgers={ensureLedgers}
          links={links}
          onDone={reload}
          onClose={() => setConvert(null)}
          onError={setError}
        />
      )}
    </section>
  );
}

/** A Debit/Credit ledger cell. Locked/typed sides render as text. The open
 *  (unlocked) side is inline-editable: a **linked-pair** dropdown for a
 *  transfer / cross-posting source (selecting updates both entries), otherwise
 *  an external-ledger picker with a Clear. */
function LedgerCell({
  entry,
  side,
  editable,
  ledgers,
  links,
  onChanged,
  onError,
}: {
  entry: LedgerEntryRow;
  side: "debit" | "credit";
  editable: boolean;
  ledgers: TallyLedger[];
  links: IntercompanyLink[];
  onChanged: () => void;
  onError: (e: string) => void;
}) {
  const locked = side === "debit" ? entry.debitLocked : entry.creditLocked;
  const name = side === "debit" ? entry.debitLedgerName : entry.creditLedgerName;
  const guid = side === "debit" ? entry.debitLedgerGuid : entry.creditLedgerGuid;
  const role = ledgerCellRole(entry, side, links);
  const [draft, setDraft] = useState(guid ?? "");
  useEffect(() => setDraft(guid ?? ""), [entry.id, guid]);

  // Linked family-loan/add-on pair ledger: an inline dropdown of the company's
  // linked ledgers; selecting one re-pairs **both** entries (`setTransferPair`).
  // Editable on either side of a transfer and on both sides' pairs of a
  // cross-posting.
  if (editable && role === "pair") {
    const partnerCompany = (entry.fundTransferPartner ?? entry.crossPostPartner)?.company ?? null;
    const pairLinks = linksForCompany(links, entry.company).filter(
      (l) => !partnerCompany || otherCompany(l, entry.company) === partnerCompany
    );
    const currentLink = pairLinks.find((l) => linkOwnLedger(l, entry.company).guid === guid);
    const commitPair = (linkId: string) => {
      const id = Number(linkId);
      if (Number.isFinite(id)) setTransferPair(entry.id, id).then(onChanged).catch((e) => onError(String(e)));
    };
    return (
      <td class="cell-ledger cell-ledger-edit">
        <div class="cell-edit">
          <Combobox
            options={pairLinks.map((l) => ({
              value: String(l.id),
              label: linkOwnLedger(l, entry.company).name,
              hint: companyName(otherCompany(l, entry.company)),
            }))}
            value={currentLink ? String(currentLink.id) : ""}
            onChange={commitPair}
            placeholder="Linked ledger…"
            emptyText="No intercompany links — create one in Settings"
          />
        </div>
      </td>
    );
  }

  // Freely-chosen external head (normal open side, or a cross-posting mirror's).
  if (editable && role === "external") {
    const external = externalLedgers(ledgers);
    const commit = (g: string) => {
      setDraft(g);
      const led = external.find((l) => l.guid === g);
      if (led) setEntryCounterpart(entry.id, led.guid, led.name).then(onChanged).catch((e) => onError(String(e)));
    };
    const clear = () => {
      setDraft("");
      clearEntryCounterpart(entry.id).then(onChanged).catch((e) => onError(String(e)));
    };
    return (
      <td class="cell-ledger cell-ledger-edit">
        <div class="cell-edit">
          <Combobox
            options={external.map((l) => ({ value: l.guid, label: l.name }))}
            value={draft}
            onChange={commit}
            placeholder="External ledger…"
            emptyText="No external ledgers"
          />
          {draft && (
            <button class="cell-clear" title="Clear ledger (back to blank)" onClick={clear}>
              ×
            </button>
          )}
        </div>
      </td>
    );
  }

  // A confirmed cash contra's open side: an inline dropdown of the company's
  // Cash-in-Hand ledgers (auto-filled on confirm when there is only one; blank
  // and incomplete when there are several). The cash side never locks.
  if (editable && role === "cash") {
    const cash = cashLedgers(ledgers);
    const commit = (g: string) => {
      setDraft(g);
      const led = cash.find((l) => l.guid === g);
      if (led) setEntryCounterpart(entry.id, led.guid, led.name).then(onChanged).catch((e) => onError(String(e)));
    };
    const clear = () => {
      setDraft("");
      clearEntryCounterpart(entry.id).then(onChanged).catch((e) => onError(String(e)));
    };
    return (
      <td class="cell-ledger cell-ledger-edit">
        <div class="cell-edit">
          <Combobox
            options={cash.map((l) => ({ value: l.guid, label: l.name }))}
            value={draft}
            onChange={commit}
            placeholder="Cash ledger…"
            emptyText="No Cash-in-Hand ledger in this company"
          />
          {draft && (
            <button class="cell-clear" title="Clear cash ledger (back to blank)" onClick={clear}>
              ×
            </button>
          )}
        </div>
      </td>
    );
  }

  // A pending (potential) cash withdrawal/deposit: a one-click confirm that
  // shifts it from a potential contra to a cash contra. The cash ledger is then
  // picked from the inline dropdown above (auto-filled when there's only one).
  if (editable && !locked && isCashContraPotential(entry)) {
    return (
      <td class="cell-ledger cell-ledger-edit">
        <button
          class="cash-confirm-btn"
          title="Confirm this is a cash withdrawal/deposit (contra against Cash)"
          onClick={() =>
            confirmCashContra(entry.id).then(onChanged).catch((e) => onError(String(e)))
          }
        >
          Confirm cash
        </button>
      </td>
    );
  }

  // Locked bank side or otherwise read-only.
  return (
    <td class="cell-ledger small">
      <span class={locked ? "locked" : ""}>
        {name ?? "—"}
      </span>
    </td>
  );
}

/** Inline narration: editable input (commit on blur) unless posted/selecting;
 *  a blank narration shows the preserved statement narration as ghost text. */
function NarrationCell({
  entry,
  editable,
  onChanged,
  onError,
}: {
  entry: LedgerEntryRow;
  editable: boolean;
  onChanged: () => void;
  onError: (e: string) => void;
}) {
  const [value, setValue] = useState(entry.narration);
  useEffect(() => setValue(entry.narration), [entry.id, entry.narration]);

  if (!editable) {
    return (
      <td class="cell-narration">
        {entry.narration ? entry.narration : <span class="narration-ghost">{entry.statementNarration ?? "—"}</span>}
      </td>
    );
  }
  return (
    <td class="cell-narration">
      <input
        class="cell-input narration"
        value={value}
        placeholder={entry.statementNarration ?? ""}
        onClick={(ev) => ev.stopPropagation()}
        onInput={(ev) => setValue((ev.target as HTMLInputElement).value)}
        onBlur={() => {
          if (value !== entry.narration)
            setEntryNarration(entry.id, value).then(onChanged).catch((e) => onError(String(e)));
        }}
      />
    </td>
  );
}
