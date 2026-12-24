import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { CreateStockItemModal, type StockItemSeed } from "../../components/CreateStockItemModal";
import { useDialogs } from "../../components/dialogs";
import {
  caStockMappings,
  confirmCaStock,
  createCaVouchers,
  fetchLedgers,
  fetchStockItems,
  ignoreCorporateAction,
  listCorporateActions,
  refetchCaStock,
  setCaAction,
  setCaStockTickers,
  setCaHolding,
  unignoreCorporateAction,
} from "../../lib/ipc";
import { filterByRoles, ROLE } from "../../lib/groupRoles";
import type {
  CaActionInputs,
  CaActionRow,
  CaHoldingInputs,
  CaHoldingRow,
  CaKind,
  CaStatus,
  CaStockMapping,
  LedgerList,
  TallyMasterRef,
} from "../../lib/types";
import { formatRate, formatRupees } from "../trades/format";
import { CaFetchButton } from "./CaFetchButton";
import { PageHeader } from "../../components/PageHeader";
import { Segmented } from "../../components/Segmented";
import {
  bpsInput,
  entitlement,
  fmtDate,
  isOptionalKind,
  KIND_LABEL,
  KINDS,
  LEDGER_LABEL,
  MAPPING_LABEL,
  parseCount,
  parsePercentBps,
  parseRupees,
  rateInput,
  ratioPhrase,
  STATUS_LABEL,
  STATUS_PILL,
} from "./caFormat";
import { companyName } from "../../lib/companies";
import { loadMasterList, masterEmptyText } from "../../lib/masterLists";

/** The inbox's three buckets (+ all); each row's own pill keeps the exact status. */
type Filter = "todo" | "done" | "skipped" | "all";

const FILTERS: { id: Filter; label: string; title: string }[] = [
  { id: "todo", label: "To do", title: "Needs input · Ready · Vouchers created (1)" },
  { id: "done", label: "Done", title: "Pushed to Tally (2)" },
  { id: "skipped", label: "Skipped", title: "Not taken up · Not held · Ignored (3)" },
  { id: "all", label: "All", title: "Everything fetched (4)" },
];

const BUCKET: Record<CaStatus, Filter> = {
  needsInput: "todo",
  ready: "todo",
  created: "todo",
  pushed: "done",
  declined: "skipped",
  notHeld: "skipped",
  ignored: "skipped",
};

const matches = (f: Filter, a: CaActionRow) => f === "all" || BUCKET[a.status] === f;

/** The group roles each kind's holding-ledger picker draws from (Settings →
 *  Tally groups; an unset role offers every ledger). */
const LEDGER_ROLES: Partial<Record<string, string[]>> = {
  bonus: [ROLE.capital],
  buyback: [ROLE.broker, ROLE.bank, ROLE.bankOd],
};

/** Per-company Tally masters for the pickers, loaded on demand — ledgers kept
 *  whole with their roles (filtered per picker), stock items narrowed to the
 *  Shares / ETF groups. */
function useMasters() {
  const [ledgerLists, setLedgerLists] = useState<Record<string, LedgerList>>({});
  // Shares / ETF stock items per company (GUID): `items` valued by name (the
  // action-level default spans companies), `itemRefs` valued by GUID.
  const [items, setItems] = useState<Record<string, ComboOption[]>>({});
  const [itemRefs, setItemRefs] = useState<Record<string, ComboOption[]>>({});
  // Why a company's stock-item list came back empty (shown in the picker).
  const [itemWarnings, setItemWarnings] = useState<Record<string, string | null>>({});
  const loading = useRef(new Set<string>());
  const load = (company: string, refresh = false) => {
    const key = `${company}`;
    if (!refresh && (loading.current.has(key) || ledgerLists[company])) return;
    loading.current.add(key);
    fetchLedgers(company, false, refresh)
      .then((l) => setLedgerLists((m) => ({ ...m, [company]: l })))
      .catch(() => {});
    loadMasterList(fetchStockItems(company, refresh)).then((l) => {
      const shown = filterByRoles(l.items, [ROLE.shares, ROLE.etf], l.activeRoles);
      setItems((m) => ({ ...m, [company]: shown.map((x) => ({ value: x.name, label: x.name })) }));
      setItemRefs((m) => ({ ...m, [company]: shown.map((x) => ({ value: x.guid, label: x.name })) }));
      setItemWarnings((m) => ({ ...m, [company]: l.items.length ? null : l.warning }));
    });
  };
  /** A company's ledger options for a picker drawing on `roles`. */
  const ledgers = (company: string, roles: string[] = []): ComboOption[] => {
    const l = ledgerLists[company];
    if (!l) return [];
    return filterByRoles(l.ledgers, roles, l.activeRoles).map((x) => ({ value: x.guid, label: x.name, hint: x.parent }));
  };
  /** A stock-item picker's empty text for a company (Tally's warning). */
  const itemsEmptyText = (company: string, optionCount: number) =>
    masterEmptyText(optionCount, itemWarnings[company], "No stock items cached — refresh (Ctrl+R)");
  return { ledgers, items, itemRefs, itemsEmptyText, load };
}

/**
 * Corporate Actions: what the market-data API reported for the securities
 * held (Import Trades → Fetch corporate actions), with the inputs each needs.
 * An action is shared by every company/godown that held the security before
 * its ex-date; its common inputs (ratio, cost %, new stock item, price) are
 * entered once, and rights/buybacks ask each holding whether it took part.
 * "Create vouchers" turns a finished action into trade groups pushed from
 * Push Trades to Tally.
 */
export function CorporateActionsView({ onOpenPush }: { onOpenPush?: () => void }) {
  const dialogs = useDialogs();
  // The inbox, or the Stock mapping list as a secondary view of the page.
  const [tab, setTab] = useState<"actions" | "mapping">("actions");
  const [actions, setActions] = useState<CaActionRow[] | null>(null);
  const [filter, setFilter] = useState<Filter>("todo");
  const [selected, setSelected] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const masters = useMasters();
  /** "Create stock item" from a picker: the seed + what to do with the result. */
  const [creating, setCreating] = useState<{ seed: StockItemSeed; apply: (item: TallyMasterRef) => void } | null>(null);
  const createItem: CreateItem = (company, typed, apply) =>
    setCreating({ seed: { company, typed: typed || null }, apply });

  const reload = () =>
    listCorporateActions()
      .then((rows) => {
        setActions(rows);
        setError(null);
      })
      .catch((e) => setError(String(e)));

  useEffect(() => {
    reload();
  }, []);

  const shown = useMemo(() => (actions ?? []).filter((a) => matches(filter, a)), [actions, filter]);
  const current = actions?.find((a) => a.id === selected) ?? null;

  // Keep a valid selection: the first shown action when nothing (visible) is selected.
  useEffect(() => {
    if (!actions) return;
    if (selected === null || !shown.some((a) => a.id === selected)) {
      setSelected(shown[0]?.id ?? null);
    }
  }, [actions, filter]);

  // Focus the list on mount (keyboard-first, like every screen).
  useEffect(() => {
    if (actions && tab === "actions") listRef.current?.focus();
  }, [actions === null, tab]);

  // Pickers for every company the selected action touches.
  useEffect(() => {
    current?.holdings.forEach((h) => masters.load(h.company));
  }, [current?.id]);

  const replace = (row: CaActionRow) => setActions((list) => (list ?? []).map((a) => (a.id === row.id ? row : a)));

  const run = async (p: Promise<CaActionRow>, ok?: string) => {
    setError(null);
    setNote(null);
    try {
      const row = await p;
      replace(row);
      if (ok) setNote(ok);
    } catch (e) {
      setError(String(e));
    }
  };

  const onListKey = (e: KeyboardEvent) => {
    if (!e.ctrlKey && !e.altKey && !e.metaKey) {
      const f = FILTERS[Number(e.key) - 1];
      if (f) {
        e.preventDefault();
        setFilter(f.id);
        return;
      }
      if (e.key.toLowerCase() === "m") {
        e.preventDefault();
        setTab("mapping");
        return;
      }
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const i = shown.findIndex((a) => a.id === selected);
    const next = shown[Math.max(0, Math.min(shown.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))];
    if (next) {
      setSelected(next.id);
      listRef.current?.querySelector(`[data-id="${next.id}"]`)?.scrollIntoView({ block: "nearest" });
    }
  };

  const counts = useMemo(() => {
    const c: Partial<Record<Filter, number>> = {};
    for (const f of FILTERS) c[f.id] = (actions ?? []).filter((a) => matches(f.id, a)).length;
    return c;
  }, [actions]);

  return (
    <section class="import-screen ca-screen">
      <PageHeader
        title={tab === "mapping" ? "Stock mapping" : "Corporate actions"}
        subtitle={
          tab === "mapping"
            ? "Which Tally stock item is which NSE / BSE ticker — the key the fetch uses."
            : "Bonus, split, demerger, merger, rights and buyback announcements for the securities held."
        }
      >
        {tab === "mapping" ? (
          <button type="button" onClick={() => setTab("actions")}>
            ← Back to actions
          </button>
        ) : (
          <>
            <button type="button" class="link-btn" onClick={() => setTab("mapping")} title="M">
              Stock mapping
            </button>
            <CaFetchButton compact onFetched={() => reload()} />
          </>
        )}
      </PageHeader>

      {error && <p class="error">{error}</p>}
      {note && (
        <p class="ca-note">
          {note}{" "}
          {onOpenPush && (
            <button type="button" class="link-btn" onClick={onOpenPush}>
              Open Push to Tally →
            </button>
          )}
        </p>
      )}

      {tab === "mapping" ? (
        <MappingTab />
      ) : (
        <>
          <Segmented
            label="Show"
            value={filter}
            onChange={setFilter}
            options={FILTERS.map((f) => ({ id: f.id, label: f.label, title: f.title, badge: counts[f.id] ?? 0 }))}
          />

          {actions === null ? (
            <p class="placeholder">Loading…</p>
          ) : actions.length === 0 ? (
            <p class="placeholder">
              Nothing fetched yet. Fetch corporate actions (top right) to check every security held — each
              Tally stock item is matched by its NSE / BSE ticker (see Stock mapping).
            </p>
          ) : (
            <div class="ca-layout">
              <div class="ca-list" tabIndex={0} ref={listRef} onKeyDown={onListKey} aria-label="Corporate actions">
                {shown.length === 0 && <p class="placeholder small">Nothing here.</p>}
                {shown.map((a) => (
                  <button
                    key={a.id}
                    data-id={a.id}
                    type="button"
                    tabIndex={-1}
                    class={a.id === selected ? "ca-item active" : "ca-item"}
                    onClick={() => setSelected(a.id)}
                  >
                    <span class="ca-item-head">
                      <strong>{a.symbol ?? a.security}</strong>
                      <span class="muted">{fmtDate(a.exDate ?? a.recordDate)}</span>
                      <span class="footer-spacer" />
                      <span class={STATUS_PILL[a.status]}>{STATUS_LABEL[a.status]}</span>
                    </span>
                    <span class="ca-item-sub">
                      <span class="pill pill-new">{KIND_LABEL[a.kind]}</span> {a.subject}
                    </span>
                    {a.holdings.length > 0 && (
                      <span class="muted ca-item-sub">
                        {a.holdings.length} holding{a.holdings.length === 1 ? "" : "s"} ·{" "}
                        {[...new Set(a.holdings.map((h) => h.company))].map(companyName).join(", ")}
                      </span>
                    )}
                  </button>
                ))}
              </div>
              <div class="ca-detail">
                {current ? (
                  <ActionDetail
                    key={current.id}
                    action={current}
                    masters={masters}
                    createItem={createItem}
                    onSaveAction={(kind, inputs) => run(setCaAction(current.id, kind, inputs))}
                    onSaveHolding={(h, participated, inputs) => run(setCaHolding(h.id, participated, inputs))}
                    onCreate={() =>
                      run(
                        createCaVouchers(current.id),
                        "Vouchers created — they're pushed (in date order with the trades) from Trades › Push to Tally."
                      )
                    }
                    onIgnore={async () => {
                      const comment = await dialogs.prompt({
                        title: "Ignore this corporate action",
                        message: `${current.symbol ?? current.security} — ${current.subject}. Why doesn't it need booking?`,
                        placeholder: "e.g. odd-lot buyback, not tendered by anyone",
                        required: true,
                      });
                      if (comment?.trim()) run(ignoreCorporateAction(current.id, comment.trim()));
                    }}
                    onUnignore={() => run(unignoreCorporateAction(current.id))}
                    onRefetch={async () => {
                      const from = await dialogs.prompt({
                        title: `Refetch ${current.symbol ?? current.security}`,
                        message:
                          "Fetch this security's corporate actions again from this date (YYYY-MM-DD) on the next fetch — e.g. when one was missed or an earlier trade was added.",
                        initial: current.exDate ?? "",
                        required: true,
                      });
                      if (!from?.trim()) return;
                      try {
                        await refetchCaStock(current.security, from.trim());
                        setNote(`${current.symbol ?? current.security} will be refetched from ${from.trim()} on the next fetch.`);
                      } catch (e) {
                        setError(String(e));
                      }
                    }}
                  />
                ) : (
                  <p class="placeholder">Select an action.</p>
                )}
              </div>
            </div>
          )}
        </>
      )}
      <CreateStockItemModal
        seed={creating?.seed ?? null}
        onCancel={() => setCreating(null)}
        onCreated={(item) => {
          const c = creating;
          setCreating(null);
          if (!c) return;
          masters.load(c.seed.company, true);
          c.apply(item);
          setNote(`Created “${item.name}” in ${companyName(c.seed.company)}.`);
        }}
      />
    </section>
  );
}

type Masters = ReturnType<typeof useMasters>;

/** Open the create-stock-item form for a company; `apply` receives the name. */
type CreateItem = (company: string, typed: string, apply: (item: TallyMasterRef) => void) => void;

function ActionDetail({
  action: a,
  masters,
  createItem,
  onSaveAction,
  onSaveHolding,
  onCreate,
  onIgnore,
  onUnignore,
  onRefetch,
}: {
  action: CaActionRow;
  masters: Masters;
  createItem: CreateItem;
  onSaveAction: (kind: CaKind, inputs: CaActionInputs) => void;
  onSaveHolding: (h: CaHoldingRow, participated: boolean | null, inputs: CaHoldingInputs) => void;
  onCreate: () => void;
  onIgnore: () => void;
  onUnignore: () => void;
  onRefetch: () => void;
}) {
  const locked = a.ignored || a.holdings.some((h) => h.pushed);
  const save = (patch: Partial<CaActionInputs>) => onSaveAction(a.kind, { ...a.inputs, ...patch });
  const phrase = ratioPhrase(a.kind);
  const s = a.suggested;
  const hasSuggestion =
    (s.ratioNew != null && (s.ratioNew !== a.inputs.ratioNew || s.ratioOld !== a.inputs.ratioOld)) ||
    (s.rate != null && s.rate !== a.inputs.rate);
  const firstCompany = a.holdings[0]?.company;
  const itemOptions = firstCompany ? masters.items[firstCompany] ?? [] : [];
  const canCreate = a.status === "ready" || a.status === "created";

  return (
    <div
      class="ca-detail-inner"
      onKeyDown={(e) => {
        // Ctrl+Enter: create the vouchers once the action is ready.
        if (e.key === "Enter" && e.ctrlKey && canCreate && !a.ignored && a.holdings.length > 0) {
          e.preventDefault();
          onCreate();
        }
      }}
    >
      <div class="ca-detail-head">
        <h3>
          {a.symbol ?? a.security}
          {a.companyName && <span class="muted"> · {a.companyName}</span>}
        </h3>
        <span class={STATUS_PILL[a.status]}>{STATUS_LABEL[a.status]}</span>
      </div>
      <p class="ca-subject">{a.subject}</p>
      <details class="ca-facts">
        <summary>
          Ex-date {fmtDate(a.exDate)}
          {a.recordDate && ` · record date ${fmtDate(a.recordDate)}`} · details
        </summary>
      <p class="muted small">
        {a.security}
        {a.isin && ` · ISIN ${a.isin}`} · ex-date {fmtDate(a.exDate)}
        {a.recordDate && ` · record date ${fmtDate(a.recordDate)}`}
        {(a.ratioFrom != null || a.ratioTo != null) && ` · API ratio ${a.ratioFrom ?? "?"} : ${a.ratioTo ?? "?"}`}
        {a.faceValue != null && ` · face value ₹${a.faceValue}`} · reported as “{a.actionType}”
      </p>
      </details>
      {a.ignored && <p class="warning">Ignored: {a.ignoreComment}</p>}

      <h4 class="ca-step">Terms</h4>
      <div class="ca-inputs">
        <label class="ca-field">
          <span>Kind</span>
          <select
            value={a.kind}
            disabled={locked}
            onChange={(e) => onSaveAction((e.target as HTMLSelectElement).value as CaKind, a.inputs)}
          >
            {KINDS.map((k) => (
              <option key={k} value={k}>
                {KIND_LABEL[k]}
              </option>
            ))}
          </select>
        </label>

        {phrase && (
          <div class="ca-field">
            <span>Ratio</span>
            <span class="ca-ratio">
              {phrase.lead && <span>{phrase.lead}</span>}
              {phrase.lead ? (
                <NumInput value={a.inputs.ratioOld} disabled={locked} onCommit={(v) => save({ ratioOld: v })} />
              ) : (
                <NumInput value={a.inputs.ratioNew} disabled={locked} onCommit={(v) => save({ ratioNew: v })} />
              )}
              <span>{phrase.mid}</span>
              {phrase.lead ? (
                <NumInput value={a.inputs.ratioNew} disabled={locked} onCommit={(v) => save({ ratioNew: v })} />
              ) : (
                <NumInput value={a.inputs.ratioOld} disabled={locked} onCommit={(v) => save({ ratioOld: v })} />
              )}
              {phrase.tail && <span>{phrase.tail}</span>}
            </span>
          </div>
        )}

        {a.kind === "demerger" && (
          <label class="ca-field">
            <span>Cost moving to the demerged company (%)</span>
            <TextInput
              value={bpsInput(a.inputs.costBps)}
              placeholder="e.g. 13.51 — from the company's cost-apportionment notice"
              disabled={locked}
              onCommit={(v) => save({ costBps: parsePercentBps(v) })}
            />
          </label>
        )}

        {(a.kind === "rights" || a.kind === "buyback") && (
          <label class="ca-field">
            <span>{a.kind === "rights" ? "Subscription price (₹ per share)" : "Buyback price (₹ per share)"}</span>
            <TextInput
              value={rateInput(a.inputs.rate)}
              placeholder="₹"
              disabled={locked}
              onCommit={(v) => save({ rate: parseRupees(v) })}
            />
          </label>
        )}

        {(a.kind === "demerger" || a.kind === "merger") && (
          <div class="ca-field">
            <span>{a.kind === "demerger" ? "Demerged company's stock item" : "Merged-into company's stock item"}</span>
            <Combobox
              options={withValue(itemOptions, a.inputs.newStockItem)}
              value={a.inputs.newStockItem ?? ""}
              disabled={locked}
              emptyText={firstCompany ? masters.itemsEmptyText(firstCompany, itemOptions.length) : undefined}
              placeholder="Tally stock item (with its NSE / BSE tickers)"
              onRefresh={() => firstCompany && masters.load(firstCompany, true)}
              onChange={(v) => save({ newStockItem: v || null })}
              createLabel={firstCompany ? "Create stock item" : undefined}
              onCreate={
                firstCompany
                  ? (typed) => createItem(firstCompany, typed, (item) => save({ newStockItem: item.name }))
                  : undefined
              }
            />
            {a.stockItemSuggestions.length > 0 && !locked && (
              <span class="chips">
                {a.stockItemSuggestions.map((n) => (
                  <button key={n} type="button" class="chip" onClick={() => save({ newStockItem: n })}>
                    {n}
                  </button>
                ))}
              </span>
            )}
          </div>
        )}

        {hasSuggestion && !locked && (
          <p class="ca-suggest">
            Suggested from the announcement:{" "}
            {s.ratioNew != null && s.ratioOld != null && (
              <button
                type="button"
                class="chip"
                onClick={() => save({ ratioNew: s.ratioNew, ratioOld: s.ratioOld })}
              >
                ratio {s.ratioNew} : {s.ratioOld}
              </button>
            )}{" "}
            {s.rate != null && (
              <button type="button" class="chip" onClick={() => save({ rate: s.rate })}>
                ₹{formatRate(s.rate)} per share
              </button>
            )}
            <span class="muted small"> — check it against the notice before using it.</span>
          </p>
        )}
      </div>

      <h4 class="ca-step">Holdings</h4>
      {a.holdings.length === 0 ? (
        <p class="placeholder small">
          No company held this security at the close before the ex-date — nothing to book.
        </p>
      ) : (
        <table class="txn-table grid ca-holdings">
          <thead>
            <tr>
              <th>Company · godown</th>
              <th>Stock item</th>
              <th class="num">Held</th>
              <th>Inputs</th>
              <th class="num">Voucher qty</th>
              <th>State</th>
            </tr>
          </thead>
          <tbody>
            {a.holdings.map((h) => (
              <HoldingRow
                key={`${h.id}:${JSON.stringify(h.inputs)}:${h.participated}`}
                action={a}
                h={h}
                masters={masters}
                createItem={createItem}
                disabled={a.ignored}
                onSave={(participated, inputs) => onSaveHolding(h, participated, inputs)}
              />
            ))}
          </tbody>
        </table>
      )}

      <div class="import-footer ca-actions">
        <details class="more-menu">
          <summary>More ▾</summary>
          <div class="more-menu-list">
            {a.ignored ? (
              <button type="button" onClick={onUnignore}>
                Un-ignore
              </button>
            ) : (
              <button type="button" onClick={onIgnore} disabled={a.holdings.some((h) => h.pushed)}>
                Ignore…
              </button>
            )}
            <button type="button" onClick={onRefetch}>
              Refetch this security from…
            </button>
          </div>
        </details>
        <span class="footer-spacer" />
        {!a.ignored && a.holdings.length > 0 && (
          <button class="primary" type="button" disabled={!canCreate} onClick={onCreate}>
            {a.status === "created" ? "Re-create vouchers" : "Create vouchers"} <kbd class="btn-kbd">Ctrl+Enter</kbd>
          </button>
        )}
      </div>
    </div>
  );
}

/** Make sure the current value shows even if the master list hasn't loaded it. */
function withValue(options: ComboOption[], value: string | null, label?: string | null): ComboOption[] {
  if (!value || options.some((o) => o.value === value)) return options;
  return [{ value, label: label ?? value }, ...options];
}

function HoldingRow({
  action: a,
  h,
  masters,
  createItem,
  disabled,
  onSave,
}: {
  action: CaActionRow;
  h: CaHoldingRow;
  masters: Masters;
  createItem: CreateItem;
  disabled: boolean;
  onSave: (participated: boolean | null, inputs: CaHoldingInputs) => void;
}) {
  const lock = disabled || h.pushed;
  const optional = isOptionalKind(a.kind);
  const taking = !optional || h.participated === true;
  const save = (patch: Partial<CaHoldingInputs>) => onSave(h.participated, { ...h.inputs, ...patch });
  const ledgerLabel = LEDGER_LABEL[a.kind];
  const ledgers = masters.ledgers(h.company, LEDGER_ROLES[a.kind]);
  const ledgerValue = h.inputs.ledgerGuid ?? "";
  const ent = entitlement(h.eligibleQty, a.inputs);
  const live = h.groupId != null && !h.groupDeleted;

  return (
    <tr class={h.missing.length ? "ca-row-missing" : ""}>
      <td>
        {companyName(h.company)}
        <div class="muted small">{h.godown}</div>
      </td>
      <td>
        {h.stockItem}
        {h.warning && (
          <div class="warn-text small" title={h.warning}>
            ⚠ {h.warning}
          </div>
        )}
      </td>
      <td class="num">{h.eligibleQty}</td>
      <td class="ca-hold-inputs">
        {optional && (
          <span class="ca-yesno">
            <span>{a.kind === "rights" ? "Subscribed?" : "Tendered & accepted?"}</span>
            <button
              type="button"
              class={h.participated === true ? "chip chip-current" : "chip"}
              disabled={lock}
              onClick={() => onSave(true, { ...h.inputs, qty: h.inputs.qty ?? (a.kind === "rights" ? ent : null) })}
            >
              Yes
            </button>
            <button
              type="button"
              class={h.participated === false ? "chip chip-current" : "chip"}
              disabled={lock}
              onClick={() => onSave(false, h.inputs)}
            >
              No
            </button>
          </span>
        )}
        {taking && (a.kind === "bonus" || a.kind === "demerger" || optional) && (
          <label class="ca-inline">
            <span>{optional ? (a.kind === "rights" ? "Shares subscribed" : "Shares accepted") : "Qty (override)"}</span>
            <NumInput
              value={h.inputs.qty}
              placeholder={ent != null ? (optional ? `entitled ${ent}` : String(ent)) : ""}
              disabled={lock}
              onCommit={(v) => save({ qty: v })}
            />
          </label>
        )}
        {taking && optional && (
          <label class="ca-inline">
            <span>Price (₹)</span>
            <TextInput
              value={rateInput(h.inputs.rate)}
              placeholder={a.inputs.rate != null ? rateInput(a.inputs.rate) : "₹"}
              disabled={lock}
              onCommit={(v) => save({ rate: parseRupees(v) })}
            />
          </label>
        )}
        {taking && ledgerLabel && (
          <div class="ca-inline">
            <span>{ledgerLabel}</span>
            <Combobox
              options={
                ledgerValue && !ledgers.some((o) => o.value === ledgerValue)
                  ? [{ value: ledgerValue, label: h.inputs.ledgerName ?? ledgerValue }, ...ledgers]
                  : ledgers
              }
              value={ledgerValue}
              disabled={lock}
              placeholder="Ledger"
              onRefresh={() => masters.load(h.company, true)}
              onChange={(v) => {
                const name = ledgers.find((o) => o.value === v)?.label ?? h.ledgerSuggestions.find((x) => x.id === v)?.name;
                save({ ledgerGuid: v || null, ledgerName: v ? name ?? null : null });
              }}
            />
            {!lock && h.ledgerSuggestions.length > 0 && (
              <span class="chips">
                {h.ledgerSuggestions
                  .filter((x) => x.id !== ledgerValue)
                  .slice(0, 3)
                  .map((x) => (
                    <button
                      key={x.id}
                      type="button"
                      class="chip"
                      title={x.reason}
                      onClick={() => save({ ledgerGuid: x.id, ledgerName: x.name })}
                    >
                      {x.name}
                    </button>
                  ))}
              </span>
            )}
          </div>
        )}
        {(a.kind === "demerger" || a.kind === "merger") && (
          <div class="ca-inline">
            <span>New stock item here</span>
            <Combobox
              options={withValue(
                masters.itemRefs[h.company] ?? [],
                h.inputs.newStockItemGuid ?? null,
                h.inputs.newStockItem
              )}
              value={h.inputs.newStockItemGuid ?? ""}
              disabled={lock}
              emptyText={masters.itemsEmptyText(h.company, masters.itemRefs[h.company]?.length ?? 0)}
              placeholder={a.inputs.newStockItem ?? "same as above"}
              onRefresh={() => masters.load(h.company, true)}
              onChange={(v) =>
                save({
                  newStockItemGuid: v || null,
                  newStockItem: v ? masters.itemRefs[h.company]?.find((o) => o.value === v)?.label ?? null : null,
                })
              }
              createLabel="Create stock item"
              onCreate={(typed) =>
                createItem(h.company, typed, (item) => save({ newStockItemGuid: item.guid, newStockItem: item.name }))
              }
            />
          </div>
        )}
      </td>
      <td class="num">
        {h.qty ?? "—"}
        {(a.kind === "rights" || a.kind === "buyback") && h.qty != null && (h.inputs.rate ?? a.inputs.rate) != null && (
          <div class="muted small">₹{formatRupees(Math.round((h.qty * (h.inputs.rate ?? a.inputs.rate ?? 0)) / 100))}</div>
        )}
      </td>
      <td>
        {h.pushed ? (
          <span class="pill pill-new">pushed</span>
        ) : live ? (
          <span class="pill pill-contra">voucher #{h.groupId}</span>
        ) : optional && h.participated === false ? (
          <span class="pill pill-soft">not taken up</span>
        ) : h.missing.length ? (
          <span class="warn-text small">needs {h.missing.join(", ")}</span>
        ) : (
          <span class="pill pill-dup">ready</span>
        )}
      </td>
    </tr>
  );
}

/** A text field that commits on blur / Enter (Esc restores). */
function TextInput({
  value,
  placeholder,
  disabled,
  onCommit,
}: {
  value: string;
  placeholder?: string;
  disabled?: boolean;
  onCommit: (v: string) => void;
}) {
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);
  const commit = () => {
    if (draft.trim() !== value.trim()) onCommit(draft);
  };
  return (
    <input
      class="text-input ca-input"
      type="text"
      value={draft}
      placeholder={placeholder}
      disabled={disabled}
      onInput={(e) => setDraft((e.target as HTMLInputElement).value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
        if (e.key === "Escape") setDraft(value);
      }}
    />
  );
}

function NumInput({
  value,
  placeholder,
  disabled,
  onCommit,
}: {
  value: number | null;
  placeholder?: string;
  disabled?: boolean;
  onCommit: (v: number | null) => void;
}) {
  return (
    <span class="ca-num">
      <TextInput
        value={value == null ? "" : String(value)}
        placeholder={placeholder}
        disabled={disabled}
        onCommit={(v) => onCommit(parseCount(v))}
      />
    </span>
  );
}

// --- Stock mapping -----------------------------------------------------------

/** Parse "RELIANCE / RELIANCE"-style input into the two tickers. */
function splitTickers(v: string): { nse: string | null; bse: string | null } {
  const [nse, bse] = v.split("/").map((x) => x.trim().toUpperCase());
  return { nse: nse || null, bse: bse || null };
}

/** Rows that still need the user (skipped by the fetch until fixed). */
const needsYou = (m: CaStockMapping) => !["ok", "filled", "unlisted"].includes(m.status);

/**
 * How each stock item held since the last fetch correlates to the API: by the
 * NSE / BSE tickers in its Tally custom fields (TDL). A stock item without
 * them is skipped (name-matched suggestions offered); a ticker no longer
 * listed (renamed, merged away) is flagged with suggestions.
 */
function MappingTab() {
  const dialogs = useDialogs();
  const [rows, setRows] = useState<CaStockMapping[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const reload = () => caStockMappings().then(setRows).catch((e) => setError(String(e)));
  useEffect(() => {
    reload();
  }, []);

  const confirm = async (m: CaStockMapping, ok: boolean) => {
    if (!m.security) return;
    if (ok) {
      const yes = await dialogs.confirm({
        title: "Same security?",
        message: `Tally's “${m.stockItem}” (${m.security}) and the API's “${m.apiCompanyName}” (${m.apiSymbol}) have weakly matching names. Confirm they are the same security — its corporate actions will then be fetched and booked against this stock item.`,
        confirmLabel: "They're the same",
      });
      if (!yes) return;
    }
    try {
      await confirmCaStock(m.security, ok);
      reload();
    } catch (e) {
      setError(String(e));
    }
  };

  const saveTickers = async (m: CaStockMapping, nse: string | null, bse: string | null) => {
    setBusy(true);
    setError(null);
    try {
      setRows(await setCaStockTickers(m.company, m.stockItemGuid, nse, bse));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const editTickers = async (m: CaStockMapping) => {
    const v = await dialogs.prompt({
      title: `Tickers of ${m.stockItem}`,
      message:
        "NSE symbol / BSE symbol, e.g. “RELIANCE / RELIANCE” — leave a side blank if it isn't listed there. Saved into the stock item's fields in Tally.",
      initial: `${m.nse ?? ""} / ${m.bse ?? ""}`,
      required: true,
    });
    if (v == null) return;
    const t = splitTickers(v);
    await saveTickers(m, t.nse, t.bse);
  };

  const refetch = async (m: CaStockMapping | null) => {
    const from = await dialogs.prompt({
      title: m ? `Refetch ${m.security ?? m.stockItem}` : "Refetch everything",
      message: m
        ? "Fetch this security's corporate actions again from (YYYY-MM-DD), on the next fetch."
        : "Look at holdings and corporate actions again from (YYYY-MM-DD) for every security, on the next fetch. Uses more of today's requests.",
      initial: m?.lastExDate ?? "",
      required: true,
    });
    if (!from?.trim()) return;
    try {
      await refetchCaStock(m?.security ?? null, from.trim());
      reload();
    } catch (e) {
      setError(String(e));
    }
  };

  const issues = (rows ?? []).filter(needsYou).length;

  return (
    <div class="ca-mapping">
      <p class="placeholder small">
        Every stock item is matched to the market data by its <strong>NSE / BSE tickers</strong>, kept in two
        custom fields in Tally (load <code>tdl/TallyBridgeTickers.txt</code> once — see the comment at its top).
        A stock item without tickers is skipped — set them here (suggestions come from NSE's and BSE's own
        security lists by name) or directly in Tally. The API's company name is compared with yours; a ticker no
        longer listed (renamed or merged away) is flagged but still used. Rows that need you are skipped until
        fixed. The list covers stock held since the last fetch and refreshes on every fetch.
      </p>
      {error && <p class="error">{error}</p>}
      <div class="btn-row">
        <span class="muted">{rows ? `${rows.length} stock items · ${issues} need you` : "Loading…"}</span>
        <span class="footer-spacer" />
        <button type="button" onClick={() => refetch(null)}>
          Refetch everything from…
        </button>
      </div>
      {rows && rows.length > 0 && (
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Status</th>
              <th>Company</th>
              <th>Tally stock item</th>
              <th>NSE</th>
              <th>BSE</th>
              <th>API listing</th>
              <th>Detail</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {rows.map((m) => (
              <tr key={`${m.company}|${m.stockItemGuid}`}>
                <td>
                  <span
                    class={
                      needsYou(m) ? "pill pill-conflict" : m.status === "unlisted" ? "pill pill-dup" : "pill pill-contra"
                    }
                  >
                    {MAPPING_LABEL[m.status]}
                  </span>
                </td>
                <td>{companyName(m.company)}</td>
                <td>{m.stockItem}</td>
                <td class="mono">{m.nse ?? "—"}</td>
                <td class="mono">{m.bse ?? "—"}</td>
                <td>
                  {m.apiSymbol ? (
                    <>
                      {m.apiExchange}:{m.apiSymbol}
                      <div class="muted small">{m.apiCompanyName}</div>
                    </>
                  ) : (
                    "—"
                  )}
                </td>
                <td class="small">
                  {m.detail}
                  {m.isin && <div class="muted">ISIN {m.isin}</div>}
                  {m.lastExDate && <div class="muted">fetched through {fmtDate(m.lastExDate)}</div>}
                  {m.refetchFrom && <div class="muted">refetch from {fmtDate(m.refetchFrom)} pending</div>}
                  {m.suggestions.length > 0 && (
                    <span class="chips">
                      {m.suggestions.map((sg) => (
                        <button
                          key={sg.isin}
                          type="button"
                          class="chip"
                          disabled={busy}
                          title={`${sg.name} · ${sg.isin} (${sg.reason})`}
                          onClick={() => saveTickers(m, sg.nse, sg.bse)}
                        >
                          {sg.nse ?? "—"} / {sg.bse ?? "—"} · {sg.name}
                        </button>
                      ))}
                    </span>
                  )}
                </td>
                <td class="ca-map-actions">
                  <button type="button" class="link-btn" disabled={busy} onClick={() => editTickers(m)}>
                    set tickers…
                  </button>
                  {m.status === "needsConfirmation" && (
                    <button type="button" onClick={() => confirm(m, true)}>
                      Confirm match…
                    </button>
                  )}
                  {m.confirmed && (
                    <button type="button" class="link-btn" onClick={() => confirm(m, false)}>
                      un-confirm
                    </button>
                  )}
                  {m.security && !needsYou(m) && (
                    <button type="button" class="link-btn" onClick={() => refetch(m)}>
                      refetch from…
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}
