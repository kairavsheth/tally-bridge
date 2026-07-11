import { useEffect, useRef, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import { Modal } from "../../components/Modal";
import { confirmTradeImport, importTradeFiles } from "../../lib/ipc";
import type {
  ConfirmTradeFile,
  TradeConflict,
  TradeFilePreview,
  TradeGroupPreview,
  TradeImportPreview,
  TradeImportSaveResult,
  TradeLine,
} from "../../lib/types";
import { actionLabel, chargesTotal, formatRupees, isBonus } from "./format";

type Resolution = "keepNew" | "keepOld";

/** A conflicted group's cluster: the set of earlier groups it overlaps. One
 *  decision covers every incoming group hitting the same earlier set (e.g.
 *  the many partial lots of one corporate action). */
function clusterKey(c: TradeConflict): string {
  return c.existingGroups
    .map((g) => g.groupId)
    .sort((a, b) => a - b)
    .join(",");
}

function groupId(f: TradeFilePreview, gi: number): string {
  return `${f.fileHash}:${gi}`;
}

export function TradeImportView() {
  const [paths, setPaths] = useState<string[]>([]);
  const [preview, setPreview] = useState<TradeImportPreview | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<TradeImportSaveResult | null>(null);
  /** groupId -> resolution for conflicted groups. */
  const [resolutions, setResolutions] = useState<Record<string, Resolution>>({});
  /** Per-file broker inputs (index-aligned with preview.files / paths). */
  const [brokerEdits, setBrokerEdits] = useState<Record<number, string>>({});
  /** groupId -> edited investor/demat (identity fields; re-verified on save). */
  const [metaEdits, setMetaEdits] = useState<Record<string, { investor: string; demat: string }>>({});
  const [conflictFor, setConflictFor] = useState<{ fi: number; gi: number } | null>(null);
  const pickBtn = useRef<HTMLButtonElement>(null);

  useEffect(() => pickBtn.current?.focus(), []);

  const runPreview = async (files: string[], brokers?: string[]) => {
    setBusy(true);
    setError(null);
    setSaved(null);
    setConflictFor(null);
    try {
      const p = await importTradeFiles(files, brokers);
      setPreview(p);
      setResolutions({});
      setMetaEdits({});
      setBrokerEdits(Object.fromEntries(p.files.map((f, i) => [i, f.broker])));
    } catch (e) {
      setError(String(e));
      setPreview(null);
    } finally {
      setBusy(false);
    }
  };

  const pickFiles = async () => {
    const selected = await open({
      multiple: true,
      title: "Select contract notes",
      filters: [
        { name: "Contract notes", extensions: ["pdf", "xml", "xlsx", "xls", "csv"] },
        { name: "All files", extensions: ["*"] },
      ],
    });
    const files = Array.isArray(selected) ? selected : typeof selected === "string" ? [selected] : [];
    if (files.length === 0) return;
    setPaths(files);
    runPreview(files);
  };

  /** The broker is part of every trade's identity key, so committing an
   *  edited broker re-runs the whole preview (conflicts change with it). */
  const commitBroker = (i: number) => {
    if (!preview) return;
    const edited = (brokerEdits[i] ?? "").trim();
    if (edited === preview.files[i].broker) return;
    runPreview(
      paths,
      preview.files.map((f, j) => (j === i ? edited : (brokerEdits[j] ?? f.broker).trim()))
    );
  };

  /** Resolve a conflicted group — and every sibling hitting the same earlier
   *  groups, so a 14-lot corporate action needs one answer, not fourteen. */
  const resolve = (fi: number, gi: number, res: Resolution) => {
    if (!preview) return;
    const f = preview.files[fi];
    const key = clusterKey(f.groups[gi].conflict!);
    const patch: Record<string, Resolution> = {};
    f.groups.forEach((g, j) => {
      if (g.conflict && clusterKey(g.conflict) === key) patch[groupId(f, j)] = res;
    });
    setResolutions((r) => ({ ...r, ...patch }));
    setConflictFor(null);
  };

  /** Effective (possibly edited) investor/demat for a group. */
  const groupMeta = (f: TradeFilePreview, gi: number, g: TradeGroupPreview) => {
    const e = metaEdits[groupId(f, gi)];
    return { investor: (e?.investor ?? g.investor).trim(), demat: (e?.demat ?? g.demat ?? "").trim() };
  };

  const saveableFiles = (preview?.files ?? []).filter(
    (f) => !f.alreadyImported && f.groups.length > 0
  );
  const unresolved = saveableFiles.flatMap((f) =>
    f.groups
      .map((g, gi) => ({ g, id: groupId(f, gi) }))
      .filter(({ g, id }) => g.conflict && !resolutions[id])
  );
  // Investor is part of every trade's identity; it must not be blank on save.
  const missingInvestor = saveableFiles.some((f) =>
    f.groups.some((g, gi) => !groupMeta(f, gi, g).investor)
  );
  const totalTrades = saveableFiles.reduce(
    (s, f) => s + f.groups.reduce((t, g) => t + g.trades.length, 0),
    0
  );

  const save = async () => {
    if (!preview || saveableFiles.length === 0) return;
    setBusy(true);
    setError(null);
    try {
      const files: ConfirmTradeFile[] = saveableFiles.map((f) => {
        const fi = preview.files.indexOf(f);
        return {
          fileName: f.fileName,
          fileHash: f.fileHash,
          broker: (brokerEdits[fi] ?? f.broker).trim(),
          groups: f.groups.map((g, gi) => ({
            broker: g.broker,
            investor: groupMeta(f, gi, g).investor,
            demat: groupMeta(f, gi, g).demat || null,
            tradeDate: g.tradeDate,
            contractNo: g.contractNo,
            sourceKind: g.sourceKind,
            trades: g.trades,
            charges: g.charges,
            netObligation: g.netObligation,
            company: g.company,
            brokerLedgerGuid: g.brokerLedgerGuid,
            brokerLedgerName: g.brokerLedgerName,
            sharesLedgerGuid: g.sharesLedgerGuid,
            sharesLedgerName: g.sharesLedgerName,
            etfLedgerGuid: g.etfLedgerGuid,
            etfLedgerName: g.etfLedgerName,
            capitalLedgerGuid: g.capitalLedgerGuid,
            capitalLedgerName: g.capitalLedgerName,
            stcgLedgerGuid: g.stcgLedgerGuid,
            stcgLedgerName: g.stcgLedgerName,
            ltcgLedgerGuid: g.ltcgLedgerGuid,
            ltcgLedgerName: g.ltcgLedgerName,
            godown: g.godown,
            resolution: resolutions[groupId(f, gi)] ?? null,
          })),
        };
      });
      setSaved(await confirmTradeImport({ files }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const modal = conflictFor && preview?.files[conflictFor.fi]?.groups[conflictFor.gi];

  return (
    <section class="import-screen">
      <h2 class="screen-title">Import Trades</h2>

      <div class="import-inputs">
        <div class="field">
          <label>Contract notes (pdf, xml, xlsx, xls, csv)</label>
          <button type="button" ref={pickBtn} class="file-btn" onClick={pickFiles}>
            {paths.length === 0
              ? "Choose files…"
              : paths.length === 1
              ? paths[0].split(/[\\/]/).pop()
              : `${paths.length} files selected`}
          </button>
        </div>
      </div>

      {error && <p class="error">{error}</p>}
      {busy && <p class="placeholder">Reading files…</p>}

      {preview && (
        <>
          <div class="grid-wrap trade-grid">
            {preview.files.map((f, fi) => (
              <FileSection
                key={f.fileHash}
                file={f}
                broker={brokerEdits[fi] ?? f.broker}
                onBrokerInput={(v) => setBrokerEdits((b) => ({ ...b, [fi]: v }))}
                onBrokerCommit={() => commitBroker(fi)}
                resolutions={resolutions}
                meta={(gi, g) => groupMeta(f, gi, g)}
                onMetaEdit={(gi, patch) =>
                  setMetaEdits((m) => {
                    const id = groupId(f, gi);
                    const g = f.groups[gi];
                    const cur = m[id] ?? { investor: g.investor, demat: g.demat ?? "" };
                    return { ...m, [id]: { ...cur, ...patch } };
                  })
                }
                onOpenConflict={(gi) => setConflictFor({ fi, gi })}
              />
            ))}
          </div>

          <div class="import-footer">
            <span class="hints">
              conflicts must be resolved before saving · edit a blank investor / demat before saving
            </span>
            <span class="footer-spacer" />
            {saved ? (
              <span class="success inline">
                Saved {saved.savedGroups} trade groups ({saved.savedTrades} trades)
                {saved.skippedGroups > 0 && `, ${saved.skippedGroups} kept from earlier imports`}
                {saved.supersededGroups > 0 && `, ${saved.supersededGroups} earlier groups superseded`}
                . Review them on the Review Trades screen.
              </span>
            ) : (
              <>
                <div class="footer-warnings">
                  {unresolved.length > 0 && (
                    <span class="warn-text">
                      {unresolved.length} conflicted group{unresolved.length > 1 ? "s" : ""} —
                      choose which import to keep
                    </span>
                  )}
                  {saveableFiles.length === 0 && (
                    <span class="warn-text">Nothing new to save</span>
                  )}
                  {missingInvestor && (
                    <span class="warn-text">Fill the blank investor name(s) before saving</span>
                  )}
                </div>
                <button
                  class="primary"
                  disabled={
                    busy || unresolved.length > 0 || saveableFiles.length === 0 || missingInvestor
                  }
                  onClick={save}
                >
                  {busy ? "Saving…" : `Confirm & Save ${totalTrades} trades`}
                </button>
              </>
            )}
          </div>
        </>
      )}

      {modal && conflictFor && (
        <ConflictModal
          group={modal}
          onKeepNew={() => resolve(conflictFor.fi, conflictFor.gi, "keepNew")}
          onKeepOld={() => resolve(conflictFor.fi, conflictFor.gi, "keepOld")}
          onCancel={() => setConflictFor(null)}
        />
      )}
    </section>
  );
}

function FileSection({
  file,
  broker,
  onBrokerInput,
  onBrokerCommit,
  resolutions,
  meta,
  onMetaEdit,
  onOpenConflict,
}: {
  file: TradeFilePreview;
  broker: string;
  onBrokerInput: (v: string) => void;
  onBrokerCommit: () => void;
  resolutions: Record<string, Resolution>;
  meta: (gi: number, g: TradeGroupPreview) => { investor: string; demat: string };
  onMetaEdit: (gi: number, patch: Partial<{ investor: string; demat: string }>) => void;
  onOpenConflict: (gi: number) => void;
}) {
  const tradeCount = file.groups.reduce((s, g) => s + g.trades.length, 0);
  return (
    <div class="trade-file">
      <div class="trade-file-head">
        <strong>{file.fileName}</strong>
        <label class="trade-broker">
          Broker
          <input
            type="text"
            value={broker}
            placeholder="zerodha / nj / groww…"
            class={broker.trim() ? "" : "needs-input"}
            onInput={(e) => onBrokerInput((e.target as HTMLInputElement).value)}
            onBlur={onBrokerCommit}
            onKeyDown={(e) => {
              if (e.key === "Enter") (e.target as HTMLInputElement).blur();
            }}
          />
        </label>
        <span class="muted">
          {file.groups.length} group{file.groups.length !== 1 ? "s" : ""} · {tradeCount} trade
          {tradeCount !== 1 ? "s" : ""}
          {file.skippedDividends > 0 && ` · ${file.skippedDividends} dividend records skipped`}
        </span>
        {file.alreadyImported && (
          <span class="pill pill-dup" title="Identical file already imported — it will not be saved again">
            already imported
          </span>
        )}
      </div>
      {file.warnings.map((w) => (
        <p class="warning" key={w}>
          {w}
        </p>
      ))}
      {file.groups.length > 0 && (
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Investor</th>
              <th>Date</th>
              <th>Stock</th>
              <th>Buy / Sell / CA</th>
              <th class="num">Qty</th>
              <th class="num">Amount</th>
              <th class="num">Charges</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {file.groups.map((g, gi) => (
              <GroupRows
                key={gi}
                group={g}
                meta={meta(gi, g)}
                onMetaEdit={(patch) => onMetaEdit(gi, patch)}
                resolution={resolutions[groupId(file, gi)]}
                onOpenConflict={() => onOpenConflict(gi)}
              />
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

/** One trade group: an always-present header row with the editable identity
 *  (investor · demat — both part of the trade key) plus date/net/charges/
 *  status, then one row per trade. */
function GroupRows({
  group,
  meta,
  onMetaEdit,
  resolution,
  onOpenConflict,
}: {
  group: TradeGroupPreview;
  meta: { investor: string; demat: string };
  onMetaEdit: (patch: Partial<{ investor: string; demat: string }>) => void;
  resolution: Resolution | undefined;
  onOpenConflict: () => void;
}) {
  const status = (
    <ConflictPill conflict={group.conflict} resolution={resolution} onOpen={onOpenConflict} />
  );
  return (
    <>
      <tr class="trade-group-head">
        <td>
          <input
            type="text"
            class={`meta-input${meta.investor ? "" : " needs-input"}`}
            value={meta.investor}
            placeholder="investor…"
            title="Investor (part of the trade identity)"
            onInput={(e) => onMetaEdit({ investor: (e.target as HTMLInputElement).value })}
          />
        </td>
        <td>{group.tradeDate}</td>
        <td colSpan={2}>
          <label class="meta-demat">
            Demat
            <input
              type="text"
              class="meta-input"
              value={meta.demat}
              placeholder="UCC / client code…"
              title="Demat / client code (part of the trade identity)"
              onInput={(e) => onMetaEdit({ demat: (e.target as HTMLInputElement).value })}
            />
          </label>
          {group.contractNo && <span class="muted"> · {group.contractNo}</span>}
          {group.company && <span class="muted"> · {group.company}</span>}
        </td>
        <td class="num">{group.trades.length > 1 ? `${group.trades.length} trades` : ""}</td>
        <td class="num">
          {group.netObligation !== null ? formatRupees(group.netObligation) : ""}
        </td>
        <td class="num">{formatRupees(chargesTotal(group))}</td>
        <td>{status}</td>
      </tr>
      {group.trades.map((t, i) => (
        <tr key={i} class={group.conflict && !resolution ? "row-mismatch" : ""}>
          <td></td>
          <td></td>
          <td class="particulars" title={t.securityName ?? t.symbol}>
            {t.symbol}
            {t.isin && <span class="muted"> {t.isin}</span>}
          </td>
          <td>
            <ActionCell t={t} />
          </td>
          <td class="num">{t.quantity}</td>
          <td class={t.action === "sell" ? "num amount-cr" : "num amount-dr"}>
            {formatRupees(t.amount)}
          </td>
          <td class="num"></td>
          <td></td>
        </tr>
      ))}
    </>
  );
}

function ActionCell({ t }: { t: TradeLine }) {
  if (t.action === "corporateAction")
    return (
      <span
        class="pill pill-soft"
        title={
          isBonus(t)
            ? "Bonus shares received — booked as a zero-cost stock receipt"
            : "Corporate action — voucher review pending"
        }
      >
        {actionLabel(t)}
      </span>
    );
  return <span class={t.action === "sell" ? "amount-cr" : "amount-dr"}>{t.action}</span>;
}

function ConflictPill({
  conflict,
  resolution,
  onOpen,
}: {
  conflict: TradeConflict | null;
  resolution: Resolution | undefined;
  onOpen: () => void;
}) {
  if (!conflict) return <span class="pill pill-new">New</span>;
  if (resolution === "keepNew")
    return (
      <span class="status-cell">
        <span class="pill pill-contra">Replacing earlier</span>
        <button class="link-btn" onClick={onOpen}>
          change
        </button>
      </span>
    );
  if (resolution === "keepOld")
    return (
      <span class="status-cell">
        <span class="pill pill-dup">Keeping earlier</span>
        <button class="link-btn" onClick={onOpen}>
          change
        </button>
      </span>
    );
  return (
    <span class="status-cell">
      <span class="pill pill-conflict" title="These trades were already imported">
        Conflict
      </span>
      <button class="link-btn" onClick={onOpen}>
        resolve
      </button>
    </span>
  );
}

/** The choice between the current import and the earlier one: common trades,
 *  the earlier groups' other trades, and this group's other trades. The side
 *  not kept is deleted/skipped whole (charges are aggregated). */
function ConflictModal({
  group,
  onKeepNew,
  onKeepOld,
  onCancel,
}: {
  group: TradeGroupPreview;
  onKeepNew: () => void;
  onKeepOld: () => void;
  onCancel: () => void;
}) {
  const c = group.conflict!;
  const common = new Set(c.commonKeys);
  const newCommon = group.trades.filter((t) => common.has(t.dedupeKey));
  const newOther = group.trades.filter((t) => !common.has(t.dedupeKey));
  const oldCommon = c.existingGroups.flatMap((g) => g.trades.filter((t) => common.has(t.dedupeKey)));
  const oldOther = c.existingGroups.flatMap((g) => g.trades.filter((t) => !common.has(t.dedupeKey)));
  const sources = [...new Set(c.existingGroups.map((g) => g.fileName))].join(", ");

  const list = (trades: TradeLine[], date?: string) => (
    <ul class="conflict-trades">
      {trades.length === 0 && <li class="muted">none</li>}
      {trades.map((t, i) => (
        <li key={i}>
          {actionLabel(t)} {t.quantity} × {t.symbol} = {formatRupees(t.amount)}
          {date ? ` on ${date}` : ""}
        </li>
      ))}
    </ul>
  );

  return (
    <Modal
      open
      title="Trades already imported"
      onCancel={onCancel}
      footer={
        <>
          <button onClick={onCancel}>Cancel</button>
          <button onClick={onKeepOld}>Keep earlier import (skip these)</button>
          <button class="primary danger" onClick={onKeepNew}>
            Keep this import (delete earlier)
          </button>
        </>
      }
    >
      <p>
        Trades in this group were already imported from <strong>{sources}</strong>. Charges are
        aggregated per group, so one side must be kept whole — the other is deleted/skipped.
      </p>
      <div class="conflict-cols">
        <div>
          <h4>Common trades</h4>
          {list(newCommon.length > 0 ? newCommon : oldCommon, group.tradeDate)}
        </div>
        <div>
          <h4>Also in the earlier group{c.existingGroups.length > 1 ? "s" : ""}</h4>
          {list(oldOther)}
          {oldOther.length > 0 && (
            <p class="warn-text">Deleting the earlier import removes these too.</p>
          )}
        </div>
        <div>
          <h4>Also in this group</h4>
          {list(newOther)}
          {newOther.length > 0 && (
            <p class="warn-text">Keeping the earlier import skips these too.</p>
          )}
        </div>
      </div>
    </Modal>
  );
}
