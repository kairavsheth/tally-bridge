import { formatDate } from "../../lib/format";
import { HelpToggle } from "../../components/Menu";
import { useEffect, useRef, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import { useDialogs } from "../../components/dialogs";
import { confirmTradeImport, importTradeFiles, onTradeImportProgress, sourcesContractQueue } from "../../lib/ipc";
import { MailedContractNotes } from "./MailedContractNotes";
import type {
  SourcesContractItem,
  TradeDuplicate,
  TradeImportFile,
  TradeImportGroup,
  TradeImportPreview,
  TradeImportProgress,
} from "../../lib/types";
import { formatRate, formatRupees } from "./format";
import { PageHeader } from "../../components/PageHeader";

const EXTENSIONS = ["pdf", "xml", "xlsx", "xls", "csv", "md"];

const STAGE_LABEL: Record<TradeImportProgress["stage"], string> = {
  reading: "Reading",
  converting: "Converting the PDF (docling)",
  parsing: "Parsing",
  aiFix: "Figures didn't add up — re-reading the note",
  checking: "Checking for duplicates",
};

/** Files are keyed by hash (or position when the file couldn't even be read). */
const fileKey = (f: TradeImportFile, i: number) => f.fileHash || `#${i}`;

/** The duplicate that still applies once removed files are taken out: an
 *  in-batch clash with a file the user removed no longer counts. */
function effectiveDuplicate(f: TradeImportFile, removedNames: Set<string>): TradeDuplicate | null {
  const d = f.duplicate;
  if (!d) return null;
  const inBatch = d.inBatch && !removedNames.has(d.inBatch) ? d.inBatch : null;
  const earlier = d.sameFile || d.contractNos.length > 0 || d.commonTrades > 0 || d.existingGroups.length > 0;
  if (!inBatch && !earlier) return null;
  return { ...d, inBatch };
}

/**
 * Import Trades: pick contract notes → (centered spinner while they parse,
 * reconcile and, if needed, go through the Claude Code fallback) → a
 * read-only preview: per file its contract notes and trades, with a Remove
 * per file. A file that can't be imported must be removed; a duplicate must
 * be removed or overwritten (with a reason). Import saves and opens Classify
 * Trades filtered to the new files.
 */
export function TradeImportView({
  onImported,
  onOpenCorporateActions,
  onOpenManualEntry,
}: {
  onImported: (importIds: number[]) => void;
  onOpenCorporateActions?: () => void;
  onOpenManualEntry?: () => void;
}) {
  const dialogs = useDialogs();
  const [preview, setPreview] = useState<TradeImportPreview | null>(null);
  const [parsing, setParsing] = useState(false);
  const [progress, setProgress] = useState<TradeImportProgress | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** Removed (cancelled) files, by key. */
  const [removed, setRemoved] = useState<Set<string>>(new Set());
  /** Duplicate files the user chose to overwrite: key → reason. */
  const [overwrite, setOverwrite] = useState<Record<string, string>>({});
  const pickBtn = useRef<HTMLButtonElement>(null);
  const importBtn = useRef<HTMLButtonElement>(null);

  /** Contract notes mailed to the family (Sources link), still to import. */
  const [mailed, setMailed] = useState<SourcesContractItem[]>([]);
  const loadMailed = () => sourcesContractQueue().then(setMailed, () => setMailed([]));

  useEffect(() => {
    pickBtn.current?.focus();
    void loadMailed();
  }, []);

  const pickFiles = async () => {
    const selected = await open({
      multiple: true,
      title: "Select contract notes",
      filters: [
        { name: "Contract notes", extensions: EXTENSIONS },
        { name: "All files", extensions: ["*"] },
      ],
    });
    const files = Array.isArray(selected) ? selected : typeof selected === "string" ? [selected] : [];
    if (files.length === 0) return;
    await runPreview(files, []);
  };

  const runPreview = async (files: string[], sourcesIds: string[]) => {
    setParsing(true);
    setPreview(null);
    setError(null);
    setProgress(null);
    setRemoved(new Set());
    setOverwrite({});
    const unlisten = await onTradeImportProgress(setProgress).catch(() => null);
    try {
      setPreview(await importTradeFiles(files, sourcesIds));
    } catch (e) {
      setError(String(e));
    } finally {
      unlisten?.();
      setParsing(false);
    }
  };

  const files = preview?.files ?? [];
  const kept = files.map((f, i) => ({ f, key: fileKey(f, i) })).filter(({ key }) => !removed.has(key));
  const removedNames = new Set(
    files.filter((f, i) => removed.has(fileKey(f, i))).map((f) => f.fileName)
  );
  const dupOf = (f: TradeImportFile) => effectiveDuplicate(f, removedNames);

  const failed = kept.filter(({ f }) => f.error);
  const unresolvedDups = kept.filter(({ f, key }) => !f.error && dupOf(f) && !overwrite[key]);
  const importable = kept.filter(({ f }) => !f.error);
  const groupCount = importable.reduce((s, { f }) => s + f.groups.length, 0);
  const tradeCount = importable.reduce((s, { f }) => s + f.groups.reduce((t, g) => t + g.trades.length, 0), 0);
  const blocked = failed.length > 0 || unresolvedDups.length > 0 || importable.length === 0;

  useEffect(() => {
    if (preview && !blocked) importBtn.current?.focus();
  }, [preview, blocked]);

  const remove = (key: string) => {
    setRemoved((r) => new Set(r).add(key));
    setOverwrite(({ [key]: _, ...rest }) => rest);
  };

  const askOverwrite = async (f: TradeImportFile, key: string, dup: TradeDuplicate) => {
    const n = dup.existingGroups.length;
    const reason = await dialogs.prompt({
      title: "Overwrite earlier import",
      message:
        `${f.fileName} duplicates ${n} contract note${n === 1 ? "" : "s"} already imported. ` +
        "Why should this file replace them? The reason is recorded on the deleted groups and on this import.",
      placeholder: "e.g. the earlier PDF was parsed with the wrong quantities",
      required: true,
      multiline: true,
      confirmLabel: "Continue…",
    });
    if (!reason?.trim()) return;
    const ok = await dialogs.confirm({
      title: "⚠ Critical: earlier trades will be deleted",
      message:
        `Importing ${f.fileName} will soft-delete ${n} earlier contract note${n === 1 ? "" : "s"} ` +
        `(${dup.existingGroups.map((g) => g.contractNo ?? g.tradeDate).join(", ")}) ` +
        "along with every assignment and review made on them. They can be restored from Classify " +
        "Trades (status: deleted), but this import would then be a duplicate. Continue?",
      confirmLabel: "Overwrite",
      danger: true,
    });
    if (ok) setOverwrite((o) => ({ ...o, [key]: reason.trim() }));
  };

  const doImport = async () => {
    if (blocked) return;
    setSaving(true);
    setError(null);
    try {
      const result = await confirmTradeImport({
        files: importable.map(({ f, key }) => ({ fileHash: f.fileHash, overwriteReason: overwrite[key] ?? null })),
      });
      onImported(result.importIds);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  if (parsing) {
    return (
      <section class="import-screen">
        <div class="trade-import-busy" role="status" aria-live="polite">
          <span class="big-spinner" />
          <div class="trade-import-busy-text">
            {progress && progress.stage !== "checking" ? (
              <>
                <strong>
                  File {progress.current} of {progress.total}
                </strong>
                <span>{progress.fileName}</span>
                <span class="muted">{STAGE_LABEL[progress.stage]}…</span>
              </>
            ) : (
              <strong>{progress ? STAGE_LABEL.checking : "Reading contract notes"}…</strong>
            )}
          </div>
        </div>
      </section>
    );
  }

  return (
    <section class="import-screen">
      <PageHeader
        title="Import trades"
        subtitle="Broker contract notes (pdf, xml, xlsx, xls, csv, md); each is reconciled before it is saved."
      />

      <div class="import-inputs">
        <div class="field">
          <label>Contract notes ({EXTENSIONS.join(", ")})</label>
          <button type="button" ref={pickBtn} class="file-btn" onClick={pickFiles} disabled={saving}>
            {preview ? "Choose different files…" : "Choose files…"}
          </button>
        </div>
      </div>

      {!preview && <MailedContractNotes items={mailed} onPreview={(ids) => void runPreview([], ids)} onChanged={() => void loadMailed()} />}

      {!preview && !error && (
        <div class="empty-state">
          <p>
            Import broker contract notes (PDF, XML or spreadsheet); every figure is checked before anything is saved.{" "}
            <HelpToggle>
              Each note is reconciled: trades against the pay-in / pay-out obligation, and charges against the net
              amount. A note that doesn't reconcile is re-read by an assistant and checked again; if it still doesn't
              add up it can't be imported. After import, Trade review opens on just these files.
            </HelpToggle>
          </p>
          <p class="next-steps">
            {onOpenCorporateActions && (
              <button type="button" class="link-btn" onClick={onOpenCorporateActions}>
                Corporate actions (bonus, split, buyback…) — fetched, not imported →
              </button>
            )}
            {onOpenManualEntry && (
              <button type="button" class="link-btn" onClick={onOpenManualEntry}>
                IPO allotments, off-market trades &amp; gifts — Manual entry →
              </button>
            )}
          </p>
        </div>
      )}
      {error && <p class="error">{error}</p>}

      {preview && (
        <>
          <div class="grid-wrap trade-grid">
            {files.map((f, i) => {
              const key = fileKey(f, i);
              if (removed.has(key)) return null;
              return (
                <FileCard
                  key={key}
                  file={f}
                  duplicate={f.error ? null : dupOf(f)}
                  overwriteReason={overwrite[key]}
                  onRemove={() => remove(key)}
                  onOverwrite={(dup) => askOverwrite(f, key, dup)}
                  onUndoOverwrite={() => setOverwrite(({ [key]: _, ...rest }) => rest)}
                />
              );
            })}
            {kept.length === 0 && <p class="placeholder">All files were removed — choose files to import.</p>}
          </div>

          <div class="import-footer">
            <div class="footer-warnings">
              {failed.length > 0 && (
                <span class="warn-text">
                  Remove {failed.length} file{failed.length > 1 ? "s" : ""} that can't be imported
                </span>
              )}
              {unresolvedDups.length > 0 && (
                <span class="warn-text">
                  {unresolvedDups.length} duplicate file{unresolvedDups.length > 1 ? "s" : ""} — remove or
                  overwrite
                </span>
              )}
            </div>
            <span class="footer-spacer" />
            <button ref={importBtn} class="primary" disabled={blocked || saving} onClick={doImport}>
              {saving
                ? "Importing…"
                : `Import ${importable.length} file${importable.length === 1 ? "" : "s"} · ${groupCount} contract note${groupCount === 1 ? "" : "s"} · ${tradeCount} trade${tradeCount === 1 ? "" : "s"}`}
            </button>
          </div>
        </>
      )}
    </section>
  );
}

function FileCard({
  file,
  duplicate,
  overwriteReason,
  onRemove,
  onOverwrite,
  onUndoOverwrite,
}: {
  file: TradeImportFile;
  duplicate: TradeDuplicate | null;
  overwriteReason: string | undefined;
  onRemove: () => void;
  onOverwrite: (dup: TradeDuplicate) => void;
  onUndoOverwrite: () => void;
}) {
  const trades = file.groups.reduce((s, g) => s + g.trades.length, 0);
  const status = file.error ? (
    <span class="pill pill-conflict">Can't import</span>
  ) : duplicate && !overwriteReason ? (
    <span class="pill pill-conflict">Duplicate</span>
  ) : duplicate ? (
    <span class="pill pill-dup">Overwrites earlier</span>
  ) : (
    <span class="pill pill-contra">Ready</span>
  );

  return (
    <div class={`trade-file${file.error || (duplicate && !overwriteReason) ? " trade-file-blocked" : ""}`}>
      <div class="trade-file-head">
        <strong>{file.fileName}</strong>
        <span class="pill pill-new">{file.format || "?"}</span>
        {file.broker && <span class="muted">{file.broker}</span>}
        <span class="muted">
          {file.groups.length} contract note{file.groups.length !== 1 ? "s" : ""} · {trades} trade
          {trades !== 1 ? "s" : ""}
        </span>
        {status}
        {file.aiCorrected && (
          <span class="pill pill-fund" title="The first reading didn't add up; a second, assisted reading did">
            corrected on a second reading
          </span>
        )}
        <span class="footer-spacer" />
        <button type="button" onClick={onRemove}>
          ✕ Remove
        </button>
      </div>

      {file.error && (
        <div class="error">
          <strong>{file.error}</strong>
          {file.issues.length > 0 && (
            <ul class="issue-list">
              {file.issues.map((m) => (
                <li key={m}>{m}</li>
              ))}
            </ul>
          )}
          {file.aiError && <p class="issue-note">Second reading failed: {file.aiError}</p>}
          {!file.issues.length && file.aiIssues.length > 0 && (
            <ul class="issue-list">
              {file.aiIssues.map((m) => (
                <li key={m}>{m}</li>
              ))}
            </ul>
          )}
        </div>
      )}

      {file.aiCorrected && (
        <details class="ai-note">
          <summary>
            Corrected on a second reading{file.aiNotes ? `: ${file.aiNotes}` : ""} — now reconciles
          </summary>
          <p class="muted">The automatic parse had these issues:</p>
          <ul class="issue-list">
            {file.aiIssues.map((m) => (
              <li key={m}>{m}</li>
            ))}
          </ul>
        </details>
      )}

      {duplicate && (
        <DuplicateNotice
          dup={duplicate}
          overwriteReason={overwriteReason}
          onRemove={onRemove}
          onOverwrite={() => onOverwrite(duplicate)}
          onUndo={onUndoOverwrite}
        />
      )}

      {file.groups.length > 0 && (
        <table class="txn-table grid">
          <thead>
            <tr>
              <th>Contract note</th>
              <th>Date</th>
              <th>Investor · demat</th>
              <th>Security</th>
              <th>Side</th>
              <th class="num">Qty</th>
              <th class="num">Rate</th>
              <th class="num">Amount</th>
            </tr>
          </thead>
          <tbody>
            {file.groups.map((g, gi) => (
              <GroupRows key={gi} group={g} />
            ))}
          </tbody>
        </table>
      )}
    </div>
  );
}

function DuplicateNotice({
  dup,
  overwriteReason,
  onRemove,
  onOverwrite,
  onUndo,
}: {
  dup: TradeDuplicate;
  overwriteReason: string | undefined;
  onRemove: () => void;
  onOverwrite: () => void;
  onUndo: () => void;
}) {
  const reasons: string[] = [];
  if (dup.sameFile) reasons.push("this exact file was imported before");
  if (dup.contractNos.length) reasons.push(`contract note ${dup.contractNos.join(", ")} already imported`);
  if (dup.commonTrades) reasons.push(`${dup.commonTrades} trade${dup.commonTrades > 1 ? "s" : ""} already imported`);

  return (
    <div class={overwriteReason ? "warning dup-notice" : "error dup-notice"}>
      {dup.inBatch && (
        <p>
          <strong>Duplicates {dup.inBatch}</strong> in this selection — remove one of the two.
        </p>
      )}
      {reasons.length > 0 && (
        <p>
          <strong>Already imported:</strong> {reasons.join("; ")}.
        </p>
      )}
      {dup.existingGroups.length > 0 && (
        <ul class="issue-list">
          {dup.existingGroups.map((g) => (
            <li key={g.groupId}>
              {g.contractNo ?? "no contract no"} · {formatDate(g.tradeDate)} · {g.investor} · {g.trades.length} trade
              {g.trades.length !== 1 ? "s" : ""} — from {g.fileName}, imported {g.importedAt.slice(0, 10)}
              {g.pushed && <strong> · pushed to Tally</strong>}
            </li>
          ))}
        </ul>
      )}
      {overwriteReason ? (
        <p>
          <strong>Will overwrite</strong> the earlier import — reason: “{overwriteReason}”{" "}
          <button type="button" class="link-btn" onClick={onUndo}>
            undo
          </button>
        </p>
      ) : (
        <div class="dup-actions">
          <button type="button" onClick={onRemove}>
            Remove this file
          </button>
          {!dup.inBatch && (
            <button
              type="button"
              class="danger-text"
              disabled={dup.pushed}
              title={dup.pushed ? "Already pushed to Tally — can't be overwritten" : undefined}
              onClick={onOverwrite}
            >
              Overwrite earlier import…
            </button>
          )}
          {dup.pushed && <span class="muted">already pushed to Tally — can't be overwritten</span>}
        </div>
      )}
    </div>
  );
}

/** One contract note: a summary row, then its trades. */
function GroupRows({ group: g }: { group: TradeImportGroup }) {
  const buys = g.trades.filter((t) => t.action === "buy").length;
  const sells = g.trades.length - buys;
  return (
    <>
      <tr class="trade-group-head">
        <td>{g.contractNo ?? "—"}</td>
        <td>{formatDate(g.tradeDate)}</td>
        <td>
          {g.investor || "—"}
          {g.demat && <span class="muted"> · {g.demat}</span>}
        </td>
        <td colSpan={2}>
          {buys > 0 && `${buys} buy${buys > 1 ? "s" : ""} ₹${formatRupees(g.buyValue)}`}
          {buys > 0 && sells > 0 && " · "}
          {sells > 0 && `${sells} sell${sells > 1 ? "s" : ""} ₹${formatRupees(g.sellValue)}`}
        </td>
        <td class="num" colSpan={2}>
          {g.chargeCount} charge{g.chargeCount !== 1 ? "s" : ""} ₹{formatRupees(g.chargesTotal)}
        </td>
        <td class="num" title="Net receivable / (payable) as printed">
          {g.netObligation !== null ? `net ₹${formatRupees(g.netObligation)}` : ""}
        </td>
      </tr>
      {g.trades.map((t, i) => (
        <tr key={i}>
          <td></td>
          <td></td>
          <td></td>
          <td class="particulars" title={t.securityName ?? t.symbol}>
            {t.symbol}
            {t.isin && <span class="muted"> {t.isin}</span>}
          </td>
          <td class={t.action === "sell" ? "amount-cr" : "amount-dr"}>{t.action}</td>
          <td class="num">{t.quantity}</td>
          <td class="num">{formatRate(t.rate)}</td>
          <td class={t.action === "sell" ? "num amount-cr" : "num amount-dr"}>{formatRupees(t.amount)}</td>
        </tr>
      ))}
    </>
  );
}
