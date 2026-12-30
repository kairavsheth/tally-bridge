import { formatDate } from "../../lib/format";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import { Combobox } from "../../components/Combobox";
import { Drawer } from "../../components/Drawer";
import { TxnRef, txnRefText } from "../../components/TxnRef";
import { useDialogs } from "../../components/dialogs";
import {
  confirmImport,
  fetchCompanies,
  fetchLedgers,
  getEntry,
  importStatement,
  previewSourcesStatement,
  reevaluateBalance,
  suggestSourcesAccount,
  suggestStatementAccount,
} from "../../lib/ipc";
import type {
  ConfirmRow,
  ImportPreview,
  ImportSaveResult,
  LedgerEntryRow,
  OpeningAnchorPoint,
  PreviewRow,
  StatementAccountGuess,
  TallyCompany,
  TallyLedger,
} from "../../lib/types";

function formatAmount(paise: number): string {
  const v = (Math.abs(paise) / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  return `${v} ${paise < 0 ? "Dr" : "Cr"}`;
}

function formatRupees(paise: number | null): string {
  if (paise === null) return "—";
  return (paise / 100).toLocaleString("en-IN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/**
 * Credit-card statements round their printed closing/totals to whole rupees, so
 * a declared figure can differ from the exact paise sum by under a rupee. Treat
 * that sub-rupee gap as rounding rather than a mismatch. Mirrors the backend
 * `ingest::balance::ROUNDING_TOLERANCE_PAISE`.
 */
const ROUNDING_TOLERANCE_PAISE = 99;

interface Decision {
  skip: boolean;
  comment: string;
  /** User cleared the contra/fund-transfer tag to prevent linking. */
  clearTransfer: boolean;
}

interface Recon {
  statementOpening: number | null; // statement's own opening (before row 0)
  continuityOpening: number | null; // balance before the first kept row (offset by leading skips)
  hasLeadingSkips: boolean;
  computedClosing: number | null;
  hasSkips: boolean;
  sumDebits: number;
  sumCredits: number;
  flagged: Set<number>; // row indices whose running balance doesn't tally
  openingMismatch: boolean;
  closingMismatch: boolean;
  debitsMismatch: boolean;
  creditsMismatch: boolean;
  severe: boolean;
  messages: string[];
}

/** `onSaved` receives the saved statement's file hash (the app then opens
 *  Daybook filtered to it, as Import trades does for Classify trades);
 *  `embedded` hides the title (the Bank › Import statement page shows it). */
export function ImportView({
  onSaved,
  embedded,
  path,
  onPickMany,
  preset,
  mailed,
}: {
  onSaved?: (fileHash: string) => void;
  embedded?: boolean;
  /** Start on this file (the Bank › Import statement queue hands each one in). */
  path?: string | null;
  /** Several files picked at once: the page queues them (else the first is used). */
  onPickMany?: (paths: string[]) => void;
  /** Review an already-built preview instead of a file (Bank › Passbook
   *  entry): no file / account pickers, the same grid, checks and save. */
  preset?: { preview: ImportPreview; onBack: () => void };
  /** One account of a mailed statement from the queue (Sources' reading):
   *  the account is suggested from it, the same checks and save follow. */
  mailed?: { id: string; part: number; label: string };
} = {}) {
  const dialogs = useDialogs();
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [company, setCompany] = useState("");
  const [companyNote, setCompanyNote] = useState<string | null>(null);

  const [ledgers, setLedgers] = useState<TallyLedger[]>([]);
  const [ledgerGuid, setLedgerGuid] = useState("");
  const [ledgerNote, setLedgerNote] = useState<string | null>(null);

  const [filePath, setFilePath] = useState<string | null>(null);
  // What the file says about its company · bank ledger (suggested first;
  // the pickers stay editable, and the choice is taught at save).
  const [guess, setGuess] = useState<StatementAccountGuess | null>(null);
  const [guessing, setGuessing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [decisions, setDecisions] = useState<Decision[]>([]);
  const [saved, setSaved] = useState<ImportSaveResult | null>(null);
  const [drawer, setDrawer] = useState<{ title: string; entry: LedgerEntryRow | "loading" | "missing" } | null>(null);
  const [activeRow, setActiveRow] = useState(0);
  const [reevaluating, setReevaluating] = useState(false);
  const [reevalNote, setReevalNote] = useState<string | null>(null);

  // Where the expected opening should be anchored for the current skips: the
  // first KEPT row's date (Tally's balance as of the day before it), plus the
  // skipped rows on that same day ahead of it (a day split across two
  // downloads). Mirrors `commands::import::anchor_point`.
  const anchorFor = (rows: PreviewRow[], ds: Decision[]): OpeningAnchorPoint => {
    const skipped = (i: number) => ds[i]?.skip ?? rows[i].skip;
    const firstKept = rows.findIndex((_, i) => !skipped(i));
    if (firstKept < 0) {
      const fromDate = rows.reduce<string | null>((m, r) => (m && m <= r.txnDate ? m : r.txnDate), null);
      return { fromDate, leadingDuplicateNet: 0 };
    }
    const day = rows[firstKept].txnDate;
    let leadingDuplicateNet = 0;
    for (let i = 0; i < firstKept; i++) {
      if (skipped(i) && rows[i].txnDate >= day) leadingDuplicateNet += rows[i].amount;
    }
    return { fromDate: day, leadingDuplicateNet };
  };

  // Re-fetch the account's balance from Tally and recompute the expected opening
  // — for when the user fixed a historic entry in Tally and the mismatch is now
  // stale (`refreshLedgers`), or automatically when a Skip change moves the
  // first kept row. Updates the preview's reconciliation in place (keeps row
  // decisions).
  const reanchorSeq = useRef(0);
  const reevaluate = async (refreshLedgers = true) => {
    if (!preview) return;
    const anchor = anchorFor(preview.rows, decisions);
    const seq = ++reanchorSeq.current;
    setReevaluating(true);
    if (refreshLedgers) setReevalNote(null);
    setError(null);
    try {
      const r = await reevaluateBalance(preview.company, preview.bankLedgerGuid, anchor, refreshLedgers);
      if (seq !== reanchorSeq.current) return; // a newer re-anchor is on its way
      setPreview((p) =>
        p
          ? { ...p, openingAnchor: anchor, balanceCheck: { ...p.balanceCheck, expectedOpening: r.expectedOpening } }
          : p
      );
      if (refreshLedgers || r.warning) setReevalNote(r.warning ?? "Balances re-evaluated from Tally.");
    } catch (e) {
      if (seq === reanchorSeq.current) setError(String(e));
    } finally {
      if (seq === reanchorSeq.current) setReevaluating(false);
    }
  };

  // Skipping (or un-skipping) the leading rows moves the first kept row, and
  // with it the day Tally's balance is read for: re-anchor shortly after.
  const currentAnchor = preview ? anchorFor(preview.rows, decisions) : null;
  const anchorKey = currentAnchor ? `${currentAnchor.fromDate}|${currentAnchor.leadingDuplicateNet}` : "";
  const evaluatedKey = preview
    ? `${preview.openingAnchor.fromDate}|${preview.openingAnchor.leadingDuplicateNet}`
    : "";
  useEffect(() => {
    if (!preview || anchorKey === evaluatedKey || preview.delimiter === "splitwise") return;
    const t = setTimeout(() => void reevaluate(false), 400);
    return () => clearTimeout(t);
  }, [anchorKey, evaluatedKey]);

  const loadCompanies = async (refresh: boolean) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies);
      // Start blank; don't auto-select. Only clear a stale selection.
      if (company && !r.companies.some((c) => c.guid === company)) setCompany("");
      setCompanyNote(r.warning ?? (r.stale ? "cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };

  const loadLedgers = async (refresh: boolean) => {
    if (!company) {
      setLedgers([]);
      setLedgerGuid("");
      return;
    }
    try {
      const r = await fetchLedgers(company, true, refresh);
      setLedgers(r.ledgers);
      // Keep the chosen ledger only if it still exists; otherwise blank.
      setLedgerGuid((prev) => (r.ledgers.some((l) => l.guid === prev) ? prev : ""));
      setLedgerNote(r.warning ?? (r.stale ? "cached (stale)" : null));
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    loadCompanies(false);
  }, []);
  useEffect(() => {
    loadLedgers(false);
  }, [company]);

  const pickFile = async () => {
    const picked = await open({
      multiple: true,
      title: "Select bank statements",
      filters: [
        { name: "Statement exports", extensions: ["csv", "txt", "tsv", "xls", "xlsx"] },
        { name: "All files", extensions: ["*"] },
      ],
    });
    const paths = Array.isArray(picked) ? picked : typeof picked === "string" ? [picked] : [];
    if (!paths.length) return;
    if (paths.length > 1 && onPickMany) return onPickMany(paths);
    loadPath(paths[0]);
  };

  useEffect(() => {
    if (path) loadPath(path);
  }, [path]);

  useEffect(() => {
    if (mailed) loadMailed(mailed.id, mailed.part);
  }, [mailed?.id, mailed?.part]);

  /** A mailed statement: the file says which account when it can; else the
   *  mailbox owner's company is preselected (the ledger left to pick). */
  const loadMailed = async (id: string, part: number) => {
    setFilePath(`mailed:${id}#${part}`);
    setPreview(null);
    setSaved(null);
    setError(null);
    setGuess(null);
    setGuessing(true);
    try {
      const g = await suggestSourcesAccount(id, part);
      setGuess(g);
      const top = g.suggestions[0];
      if (top && g.sure) {
        setCompany(top.company);
        setLedgerGuid(top.ledgerGuid);
      } else if (g.memberCompany) {
        setCompany(g.memberCompany);
        const only = g.suggestions.filter((s) => s.company === g.memberCompany);
        setLedgerGuid(only.length === 1 ? only[0].ledgerGuid : "");
      } else if (top) {
        setCompany(top.company);
        setLedgerGuid("");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setGuessing(false);
    }
  };

  useEffect(() => {
    if (!preset) return;
    setPreview(preset.preview);
    setDecisions(preset.preview.rows.map((r) => ({ skip: r.skip, comment: "", clearTransfer: false })));
    setSaved(null);
    setActiveRow(0);
    // Land on the grid, ready for ↑/↓ / Space.
    setTimeout(() => document.getElementById("prow-0")?.focus(), 0);
  }, [preset?.preview]);

  const loadPath = async (selected: string) => {
    setFilePath(selected);
    setPreview(null);
    setSaved(null);
    setError(null);
    setGuess(null);
    setGuessing(true);
    try {
      const g = await suggestStatementAccount(selected);
      setGuess(g);
      const top = g.suggestions[0];
      if (top) {
        setCompany(top.company);
        setLedgerGuid(g.sure ? top.ledgerGuid : "");
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setGuessing(false);
    }
  };

  /** A company picked by hand: its best suggested ledger, else none. */
  const chooseCompany = (c: string) => {
    setCompany(c);
    const best = guess?.suggestions.find((s) => s.company === c);
    setLedgerGuid(best?.ledgerGuid ?? "");
  };
  const applySuggestion = (company: string, ledger: string) => {
    setCompany(company);
    setLedgerGuid(ledger);
  };

  const runPreview = async () => {
    if (!filePath || !company || !ledgerGuid) return;
    setBusy(true);
    setError(null);
    setPreview(null);
    setSaved(null);
    setDrawer(null);
    try {
      const p = mailed
        ? await previewSourcesStatement(mailed.id, mailed.part, company, ledgerGuid)
        : await importStatement(filePath, company, ledgerGuid);
      setPreview(p);
      setDecisions(p.rows.map((r) => ({ skip: r.skip, comment: "", clearTransfer: false })));
      setActiveRow(0);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  // No "Next" button: the preview runs automatically whenever the company,
  // bank ledger and file form a valid (and changed) combination.
  const lastKey = useRef("");
  useEffect(() => {
    if (!company || !ledgerGuid || !filePath) return;
    if (!ledgers.some((l) => l.guid === ledgerGuid)) return;
    const key = `${company} ${ledgerGuid} ${filePath}`;
    if (key === lastKey.current) return;
    lastKey.current = key;
    runPreview();
  }, [company, ledgerGuid, filePath, ledgers]);

  const setDecision = (i: number, patch: Partial<Decision>) => {
    setDecisions((d) => d.map((x, j) => (j === i ? { ...x, ...patch } : x)));
  };
  const toggleSkip = (i: number) =>
    setDecisions((d) => d.map((x, j) => (j === i ? { ...x, skip: !x.skip } : x)));

  const isDup = (i: number) =>
    !!preview &&
    (preview.rows[i].duplicateOf !== null || preview.rows[i].withinFileDuplicate);

  const originalRowIndex = (r: PreviewRow) =>
    preview ? preview.rows.findIndex((x) => x.dedupeKey === r.dedupeKey) : -1;

  const dupComment = (r: PreviewRow): string =>
    r.duplicateOf !== null
      ? `Duplicate of ${txnRefText(r.duplicateOf)}`
      : `Duplicate of row ${originalRowIndex(r) + 1} in this file`;

  // A manual comment is needed for: a non-duplicate skip (deletion), a kept
  // duplicate (override), or a kept row whose running balance doesn't tally.
  const needsManualComment = (i: number) => {
    const d = decisions[i];
    if (!d) return false;
    if (isDup(i) && d.skip) return false; // auto-generated
    if (!d.skip && !!recon && recon.flagged.has(i)) return true; // running mismatch
    return d.skip || (isDup(i) && !d.skip);
  };

  // Live, kept-rows-only reconciliation. Recomputes as Skip toggles change.
  const recon: Recon | null = useMemo(() => {
    if (!preview) return null;
    const rows = preview.rows;
    const bal = preview.balances;
    const expectedOpening = preview.balanceCheck.expectedOpening;

    // Statement opening (declared, else derived from the very first row).
    const statementOpening =
      bal.opening ??
      (rows[0] && rows[0].runningBalance !== null
        ? rows[0].runningBalance - rows[0].amount
        : null);

    // Continuity opening: the balance just before the first KEPT row. When
    // initial rows are skipped (already in Tally), Tally's balance reflects
    // them, so this is what Tally should match — the statement opening offset
    // by the leading skipped rows' amounts.
    const firstKeptIdx = rows.findIndex((_, i) => !decisions[i]?.skip);
    const firstKept = firstKeptIdx >= 0 ? rows[firstKeptIdx] : undefined;
    const hasLeadingSkips = firstKeptIdx > 0;
    let continuityOpening: number | null;
    if (firstKept && firstKept.runningBalance !== null) {
      continuityOpening = firstKept.runningBalance - firstKept.amount;
    } else if (statementOpening !== null && firstKeptIdx >= 0) {
      let leadingOffset = 0;
      for (let i = 0; i < firstKeptIdx; i++) leadingOffset += rows[i].amount;
      continuityOpening = statementOpening + leadingOffset;
    } else {
      continuityOpening = statementOpening;
    }

    let sumCredits = 0;
    let sumDebits = 0;
    let hasSkips = false;
    const flagged = new Set<number>();
    let prev = continuityOpening; // anchor = previous KEPT row's running balance

    rows.forEach((r, i) => {
      if (decisions[i]?.skip) {
        hasSkips = true;
        return; // skipped rows are excluded entirely
      }
      if (r.amount >= 0) sumCredits += r.amount;
      else sumDebits += -r.amount;
      if (r.runningBalance !== null && prev !== null && r.runningBalance !== prev + r.amount) {
        flagged.add(i);
      }
      prev = r.runningBalance !== null ? r.runningBalance : prev !== null ? prev + r.amount : null;
    });

    const net = sumCredits - sumDebits;
    // Closing of the imported set = continuing balance + net of kept rows.
    const computedClosing = continuityOpening !== null ? continuityOpening + net : null;

    // Tally continuity compares against the (offset) continuity opening.
    const openingMismatch =
      expectedOpening !== null && continuityOpening !== null && expectedOpening !== continuityOpening;
    // Declared totals / closing describe the statement as printed, so they are
    // only enforced when nothing is skipped. Credit-card statements round these
    // figures to whole rupees, so a sub-rupee gap is rounding, not a mismatch
    // (mirrors ingest::balance::ROUNDING_TOLERANCE_PAISE).
    const rounded = (a: number, b: number) => Math.abs(a - b) <= ROUNDING_TOLERANCE_PAISE;
    const closingMismatch =
      !hasSkips &&
      bal.closing !== null &&
      computedClosing !== null &&
      computedClosing !== bal.closing &&
      !rounded(computedClosing, bal.closing);
    const debitsMismatch =
      !hasSkips && bal.totalDebits !== null && bal.totalDebits !== sumDebits && !rounded(bal.totalDebits, sumDebits);
    const creditsMismatch =
      !hasSkips &&
      bal.totalCredits !== null &&
      bal.totalCredits !== sumCredits &&
      !rounded(bal.totalCredits, sumCredits);

    const messages: string[] = [];
    if (openingMismatch) messages.push("opening does not continue from Tally");
    if (closingMismatch) messages.push("closing ≠ opening + net");
    if (debitsMismatch) messages.push("declared debits ≠ summed");
    if (creditsMismatch) messages.push("declared credits ≠ summed");

    return {
      statementOpening,
      continuityOpening,
      hasLeadingSkips,
      computedClosing,
      hasSkips,
      sumDebits,
      sumCredits,
      flagged,
      openingMismatch,
      closingMismatch,
      debitsMismatch,
      creditsMismatch,
      // A broken running balance is handled per-row (comment required), not as
      // a global override.
      severe: openingMismatch || closingMismatch || debitsMismatch || creditsMismatch,
      messages,
    };
  }, [preview, decisions]);

  const commentMissing = useMemo(() => {
    if (!preview) return false;
    return preview.rows.some((_, i) => needsManualComment(i) && !decisions[i].comment.trim());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [preview, decisions, recon]);

  const severe = recon?.severe ?? false;
  const accountUnverified = !!preview && preview.entityMatch.status !== "matched";

  const openEntryDrawer = async (id: number, title: string) => {
    setDrawer({ title, entry: "loading" });
    try {
      const e = await getEntry(id);
      setDrawer({ title, entry: e ?? "missing" });
    } catch (e) {
      setError(String(e));
      setDrawer(null);
    }
  };

  const shownCount = preview ? preview.rows.length : 0;
  const focusRow = (idx: number) => {
    const clamped = Math.max(0, Math.min(shownCount - 1, idx));
    setActiveRow(clamped);
    document.getElementById(`prow-${clamped}`)?.focus();
  };
  const goToRow = (idx: number) => {
    document.getElementById(`prow-${idx}`)?.scrollIntoView({ block: "center" });
    focusRow(idx);
  };

  // Grid keyboard model: Up/Down move the selected row, Space toggles Skip,
  // Enter edits the reason, O opens the duplicate's original / contra. Tab is
  // left alone so it moves focus OUT of the grid (inner controls tabindex=-1).
  const onRowKey = (e: KeyboardEvent, i: number) => {
    if (e.target !== e.currentTarget) return; // typing inside the reason input
    switch (e.key) {
      case "ArrowDown":
        e.preventDefault();
        focusRow(i + 1);
        break;
      case "ArrowUp":
        e.preventDefault();
        focusRow(i - 1);
        break;
      case "Home":
        e.preventDefault();
        focusRow(0);
        break;
      case "End":
        e.preventDefault();
        focusRow(shownCount - 1);
        break;
      case " ":
      case "x":
        e.preventDefault();
        toggleSkip(i);
        break;
      case "Enter": {
        const el = document.getElementById(`reason-${i}`) as HTMLInputElement | null;
        if (el) {
          e.preventDefault();
          el.focus();
        }
        break;
      }
      case "o": {
        const r = preview!.rows[i];
        if (decisions[i]?.skip && r.duplicateOf !== null) {
          e.preventDefault();
          openEntryDrawer(r.duplicateOf.id, "Original transaction");
        } else if (decisions[i]?.skip && r.withinFileDuplicate) {
          e.preventDefault();
          goToRow(originalRowIndex(r));
        } else if (r.transfer?.partner) {
          e.preventDefault();
          openEntryDrawer(r.transfer.partner.id, "Transfer counterpart");
        }
        break;
      }
    }
  };

  const doSave = async (overrideComment: string | null) => {
    if (!preview) return;
    setBusy(true);
    setError(null);
    try {
      const rows: ConfirmRow[] = preview.rows.map((r, i) => {
        const d = decisions[i];
        const dup = isDup(i);
        const overrideDuplicate = dup && !d.skip;
        const balanceMismatch = !d.skip && !!recon && recon.flagged.has(i);
        let comment: string | null = null;
        if (dup && d.skip) comment = dupComment(r);
        else if (d.skip || overrideDuplicate || balanceMismatch) comment = d.comment;
        return {
          txnDate: r.txnDate,
          particulars: r.particulars,
          amount: r.amount,
          reference: r.reference,
          runningBalance: r.runningBalance,
          raw: r.raw,
          cardHolder: r.cardHolder ?? null,
          cardHolderCard: r.cardHolderCard ?? null,
          dedupeKey: r.dedupeKey,
          occurrenceIndex: r.occurrenceIndex,
          skip: d.skip,
          comment,
          overrideDuplicate,
          transfer: r.transfer
            ? {
                kind: r.transfer.kind,
                counterpartGuid: r.transfer.counterpartGuid,
                counterpartLedger: r.transfer.counterpartLedger,
                counterpartCompany: r.transfer.counterpartCompany,
                partnerId: r.transfer.partner?.id ?? null,
                cleared: d.clearTransfer,
              }
            : null,
        };
      });
      const result = await confirmImport({
        company: preview.company,
        bankLedgerGuid: preview.bankLedgerGuid,
        bankLedgerName: preview.bankLedgerName,
        fileName: preview.fileName,
        fileHash: preview.fileHash,
        entity: preview.entity,
        entityVerified: preview.entityMatch.status === "matched",
        balances: preview.balances,
        overrideBalance: overrideComment !== null,
        overrideComment,
        headers: preview.headers,
        periodFrom: preview.periodFrom,
        periodTo: preview.periodTo,
        suggestedLedgerGuid: guess?.suggestions[0]?.ledgerGuid ?? null,
        sourcesDocId: mailed?.id ?? null,
        rows,
      });
      setSaved(result);
      onSaved?.(preview.fileHash);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  // Save with friction: an unverified account needs a "have you checked?"
  // confirmation; a balance mismatch needs a typed override reason + a final
  // confirmation. Both gate the save before anything is persisted.
  const handleSave = async () => {
    if (!preview) return;

    if (preview.entityMatch.status !== "matched") {
      const ok = await dialogs.confirm({
        title: "Confirm account",
        message:
          `${preview.entityMatch.message}\n\n` +
          `Confirm that you have verified this statement belongs to ` +
          `“${preview.bankLedgerName}” before saving.`,
        confirmLabel: "Account checked — continue",
      });
      if (!ok) return;
    }

    let overrideComment: string | null = null;
    if (severe && recon) {
      const reason = await dialogs.prompt({
        title: "Override balance check",
        message: `Balances do not reconcile:\n  ${recon.messages.join("\n  ")}\n\nEnter a reason to override and import anyway:`,
        placeholder: "Reason for overriding…",
        required: true,
        danger: true,
        confirmLabel: "Override & Save",
      });
      if (reason === null) return; // cancelled
      overrideComment = reason;
    }

    await doSave(overrideComment);
  };

  // Ctrl+Enter saves a *clean* import straight from the preview: no flagged
  // running balance, no missing reason, no severe mismatch, the account
  // matched (so no confirmation or override prompt is skipped). Anything
  // else keeps the button and its friction.
  const flaggedCount = recon?.flagged.size ?? 0;
  const cleanBlocker: string | null = !preview
    ? "no preview"
    : preview.alreadyImported
      ? "this file is already imported"
      : accountUnverified
        ? "the account isn't matched"
        : severe
          ? "the balances don't reconcile"
          : flaggedCount > 0
            ? "some rows' running balance doesn't tally"
            : commentMissing
              ? "a flagged row needs a reason"
              : null;
  const saveRef = useRef<() => void>(() => {});
  saveRef.current = () => {
    if (!preview || saved || busy) return;
    if (cleanBlocker) {
      setError(`Ctrl+Enter saves only a clean import — ${cleanBlocker}. Use the save button.`);
      return;
    }
    doSave(null);
  };
  useEffect(() => {
    if (!preview || saved) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Enter" || !(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return;
      if (document.querySelector(".modal-overlay")) return; // a dialog owns the keys
      e.preventDefault();
      saveRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [preview, saved]);

  const fileName = mailed ? mailed.label : filePath ? filePath.split(/[\\/]/).pop() : null;
  const companyOptions = companies.map((c) => ({ value: c.guid, label: c.name }));
  const ledgerOptions = ledgers.map((l) => ({
    value: l.guid,
    label: l.name,
    hint: l.bankAccountNo,
  }));

  return (
    <section class="import-screen">
      {!embedded && <h2 class="screen-title">Import Bank Statement</h2>}

      {/* Inputs row — company, ledger, file side by side (wraps when narrow). */}
      {!preset && (
      <div class="import-inputs">
        <div class="field">
          <label>{mailed ? "Mailed statement" : "Statement file"}</label>
          {mailed ? (
            <span class="file-btn mailed-name" title="Read by Sources from the mail">
              {fileName}
            </span>
          ) : (
            <button type="button" class="file-btn" onClick={pickFile} autoFocus>
              {fileName ?? "Choose file…"}
            </button>
          )}
          {guessing && <span class="cache-note">Reading the account from the file…</span>}
        </div>

        <div class="field">
          <label for="company">Company</label>
          <div class="row-inline">
            <Combobox
              id="company"
              options={companyOptions}
              value={company}
              onChange={chooseCompany}
              onRefresh={() => loadCompanies(true)}
              placeholder="Type to filter companies…"
              emptyText="No companies — refresh"
            />
            <button type="button" tabIndex={-1} class="ghost" title="Refresh from Tally (Ctrl+R)" onClick={() => loadCompanies(true)}>
              ↻
            </button>
          </div>
          {companyNote && <span class="cache-note">{companyNote}</span>}
        </div>

        <div class="field">
          <label for="ledger">Bank / Bank-OD ledger</label>
          <div class="row-inline">
            <Combobox
              id="ledger"
              options={ledgerOptions}
              value={ledgerGuid}
              onChange={setLedgerGuid}
              onRefresh={() => loadLedgers(true)}
              placeholder="Type to filter ledgers…"
              emptyText="No bank ledgers cached — refresh"
            />
            <button type="button" tabIndex={-1} class="ghost" title="Refresh from Tally (Ctrl+R)" onClick={() => loadLedgers(true)}>
              ↻
            </button>
          </div>
          {ledgerNote && <span class="cache-note">{ledgerNote}</span>}
        </div>

      </div>
      )}

      {!preset && guess && filePath && (
        <AccountSuggestions guess={guess} company={company} ledger={ledgerGuid} onApply={applySuggestion} />
      )}

      {error && <p class="error">{error}</p>}
      {busy && <p class="placeholder">Reading statement…</p>}

      {preview && recon && (
        <>
          <BalanceBand
            preview={preview}
            recon={recon}
            onReevaluate={() => void reevaluate(true)}
            reevaluating={reevaluating}
            note={reevalNote}
            onPeriod={(periodFrom, periodTo) => setPreview((p) => (p ? { ...p, periodFrom, periodTo } : p))}
          />

          {preview.alreadyImported && (
            <p class="error">This exact file was already imported; saving again will be rejected.</p>
          )}

          {/* Pinned-header scrolling grid. */}
          <div class="grid-wrap">
            <table class="txn-table grid">
              <thead>
                <tr>
                  <th>Date</th>
                  <th>Particulars</th>
                  <th class="num">Amount</th>
                  <th class="num">Balance</th>
                  <th>Status</th>
                  <th>Skip</th>
                  <th>Reason</th>
                </tr>
              </thead>
              <tbody>
                {preview.rows.map((r, i) => {
                  const d = decisions[i] ?? { skip: r.skip, comment: "", clearTransfer: false };
                  const dup = r.duplicateOf !== null || r.withinFileDuplicate;
                  const overrideDuplicate = dup && !d.skip;
                  const balBad = !d.skip && recon.flagged.has(i);
                  // Flagged kept rows need a reason comment to be imported.
                  const editable = (d.skip && !dup) || overrideDuplicate || balBad;
                  return (
                    <tr
                      id={`prow-${i}`}
                      key={i}
                      tabIndex={i === activeRow ? 0 : -1}
                      class={rowClass(d.skip, i === activeRow, balBad)}
                      onFocus={() => setActiveRow(i)}
                      onKeyDown={(e) => onRowKey(e, i)}
                    >
                      <td>{formatDate(r.txnDate)}</td>
                      <td class="particulars">
                        {r.particulars}
                        {r.cardHolder && (
                          <span class="card-holder" title={r.cardHolderCard ? `Add-on card ${r.cardHolderCard}` : "Card holder"}>
                            {r.cardHolder}
                            {r.cardHolderCard && ` · ••${r.cardHolderCard.slice(-4)}`}
                          </span>
                        )}
                      </td>
                      <td class={r.amount < 0 ? "num amount-dr" : "num amount-cr"}>
                        {formatAmount(r.amount)}
                      </td>
                      <td
                        class={`num${d.skip ? " cell-muted" : ""}`}
                        title={balBad ? "Running balance does not tally" : ""}
                      >
                        {r.runningBalance !== null ? formatRupees(r.runningBalance) : "—"}
                      </td>
                      <td>
                        <StatusPill
                          r={r}
                          cleared={d.clearTransfer}
                          onViewPartner={() =>
                            openEntryDrawer(r.transfer!.partner!.id, "Transfer counterpart")
                          }
                          onToggleTag={
                            r.transfer
                              ? () => setDecision(i, { clearTransfer: !d.clearTransfer })
                              : undefined
                          }
                        />
                      </td>
                      <td class="center">
                        <input
                          type="checkbox"
                          tabIndex={-1}
                          checked={d.skip}
                          onChange={(e) =>
                            setDecision(i, { skip: (e.target as HTMLInputElement).checked })
                          }
                        />
                      </td>
                      <td>
                        {dup && d.skip ? (
                          <span class="dup-comment">
                            {dupComment(r)}{" "}
                            {r.duplicateOf !== null ? (
                              <button
                                tabIndex={-1}
                                class="link-btn"
                                onClick={() => openEntryDrawer(r.duplicateOf!.id, "Original transaction")}
                              >
                                view original
                              </button>
                            ) : (
                              <button tabIndex={-1} class="link-btn" onClick={() => goToRow(originalRowIndex(r))}>
                                go to row
                              </button>
                            )}
                          </span>
                        ) : editable ? (
                          <input
                            id={`reason-${i}`}
                            type="text"
                            tabIndex={-1}
                            class={d.comment.trim() ? "" : "needs-input"}
                            placeholder={
                              d.skip
                                ? "why deleted…"
                                : dup
                                ? "why import this duplicate…"
                                : "running balance doesn't tally — reason…"
                            }
                            value={d.comment}
                            onInput={(e) => setDecision(i, { comment: (e.target as HTMLInputElement).value })}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === "Escape") {
                                e.preventDefault();
                                document.getElementById(`prow-${i}`)?.focus();
                              }
                            }}
                          />
                        ) : null}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>

          {/* Bottom bar: legend (key), keyboard hints, warnings, save. */}
          <div class="import-footer">
            <Legend />
            <span class="hints">
              ↑/↓ move · Space skip · Enter reason · O view link · Tab leaves grid
              {!saved && !cleanBlocker && " · Ctrl+Enter save"}
            </span>
            <span class="footer-spacer" />
            {preset && !saved && (
              <button type="button" disabled={busy} onClick={preset.onBack}>
                ← Back to entry
              </button>
            )}
            {saved ? (
              <span class="success inline">
                Saved {saved.saved}, skipped {saved.skipped}
                {saved.merged > 0 && `, ${saved.merged} auto-linked`}, {saved.contraFlagged} contra
                {saved.fundTransferFlagged > 0 && ` + ${saved.fundTransferFlagged} fund transfer`} to
                review.
              </span>
            ) : (
              <>
                <div class="footer-warnings">
                  {accountUnverified && (
                    <span class="warn-text">
                      Account {preview.entityMatch.status} — you'll confirm on save
                    </span>
                  )}
                  {severe && (
                    <span class="warn-text">Balances don't reconcile — override required</span>
                  )}
                  {commentMissing && <span class="warn-text">Reason required on flagged rows</span>}
                </div>
                <button
                  class={severe ? "primary danger" : "primary"}
                  disabled={busy || commentMissing || preview.alreadyImported}
                  onClick={handleSave}
                  title={cleanBlocker ? undefined : "Ctrl+Enter"}
                >
                  {busy ? "Saving…" : severe ? "Override & Save" : "Confirm & Save"}
                </button>
              </>
            )}
          </div>
        </>
      )}

      <Drawer open={!!drawer} title={drawer?.title ?? ""} onClose={() => setDrawer(null)}>
        {drawer && <EntryDetail state={drawer.entry} />}
      </Drawer>
    </section>
  );
}

function rowClass(skip: boolean, active: boolean, mismatch: boolean): string {
  return [skip ? "row-skip" : "", mismatch ? "row-mismatch" : "", active ? "row-active" : ""]
    .filter(Boolean)
    .join(" ");
}

function StatusPill({
  r,
  cleared,
  onViewPartner,
  onToggleTag,
}: {
  r: PreviewRow;
  cleared: boolean;
  onViewPartner: () => void;
  onToggleTag?: () => void;
}) {
  if (r.duplicateOf !== null)
    return <span class="pill pill-dup" title="Already imported earlier — skipped">Duplicate</span>;
  if (r.withinFileDuplicate)
    return <span class="pill pill-dup" title="Repeats an earlier row in this file — skipped">Repeat</span>;

  const t = r.transfer;
  if (!t) return <span class="pill pill-new">New</span>;

  // Tag cleared by the user: treated as a normal transaction.
  if (cleared)
    return (
      <span class="status-cell">
        <span class="pill pill-new" title="Detection cleared — will import as a normal transaction">New</span>
        {onToggleTag && (
          <button tabIndex={-1} class="link-btn" onClick={onToggleTag} title={t.hint}>
            restore tag
          </button>
        )}
      </span>
    );

  const isCash = t.kind === "cashContra";
  const isContra = t.kind === "contra";
  // Cash is a contra against the company's Cash ledger (own money); pill it
  // like a contra. It never has a partner — it's confirmed in the Day Book.
  const cls = isCash || isContra ? "pill-contra" : "pill-fund";
  // A partner already imported means it will auto-merge/link on save.
  const label = isCash
    ? "Possible cash"
    : t.partner
    ? isContra
      ? "Contra"
      : "Fund transfer"
    : isContra
    ? "Possible contra"
    : "Possible fund transfer";
  return (
    <span class="status-cell">
      <span class={`pill ${cls}`} title={t.hint}>{label}</span>
      {t.partner && (
        <button tabIndex={-1} class="link-btn" onClick={onViewPartner} title={txnRefText(t.partner)}>
          ↔ {t.partner.ledgerName}
        </button>
      )}
      {onToggleTag && (
        <button tabIndex={-1} class="link-btn" onClick={onToggleTag} title="Clear the tag — import as a normal transaction">
          clear
        </button>
      )}
    </span>
  );
}

function EntryDetail({ state }: { state: LedgerEntryRow | "loading" | "missing" }) {
  if (state === "loading") return <p>Loading…</p>;
  if (state === "missing") return <p>Entry not found (it may have been removed).</p>;
  const e = state;
  const signed = e.amount * (e.debitLocked ? 1 : -1);
  return (
    <dl class="entry-detail">
      <dt>Entry</dt>
      <dd>#{e.id} {e.deleted && <span class="pill pill-dup">deleted</span>}</dd>
      <dt>Date</dt>
      <dd>{formatDate(e.entryDate)}</dd>
      <dt>Amount</dt>
      <dd class={signed < 0 ? "amount-dr" : "amount-cr"}>{formatAmount(signed)}</dd>
      <dt>Debit</dt>
      <dd>{e.debitLedgerName ?? "—"}</dd>
      <dt>Credit</dt>
      <dd>{e.creditLedgerName ?? "—"}</dd>
      <dt>Narration</dt>
      <dd>{e.narration}</dd>
      <dt>Status</dt>
      <dd>
        {e.status}
        {e.contraStatus !== "none" && ` · contra: ${e.contraStatus}`}
        {e.fundTransferStatus !== "none" && ` · fund transfer: ${e.fundTransferStatus}`}
      </dd>
      {(e.contraPartner || e.fundTransferPartner) && (
        <>
          <dt>Counterpart</dt>
          <dd><TxnRef r={(e.contraPartner ?? e.fundTransferPartner)!} /></dd>
        </>
      )}
      {e.runningBalance !== null && (
        <>
          <dt>Balance</dt>
          <dd>{formatRupees(e.runningBalance)}</dd>
        </>
      )}
      {e.deletedComment && (
        <>
          <dt>Comment</dt>
          <dd>{e.deletedComment}</dd>
        </>
      )}
      <dt>Statement</dt>
      <dd>#{e.statementId}</dd>
    </dl>
  );
}

function Legend() {
  return (
    <div class="legend">
      <span class="pill pill-new">New</span>
      <span class="pill pill-dup">Dup</span>
      <span class="pill pill-contra">Contra</span>
      <span class="pill pill-fund">Fund transfer</span>
      <span class="pill pill-soft">Maybe</span>
    </div>
  );
}

/** Balances band: chips for opening/closing/totals, red when they don't
 *  reconcile (kept-rows-only), plus the account-match indicator. */
function BalanceBand({
  preview,
  recon,
  onReevaluate,
  reevaluating,
  note,
  onPeriod,
}: {
  preview: ImportPreview;
  recon: Recon;
  onReevaluate: () => void;
  reevaluating: boolean;
  note: string | null;
  /** Correct the statement period (saved as the statement's coverage). */
  onPeriod: (from: string | null, to: string | null) => void;
}) {
  const b = preview.balances;
  const em = preview.entityMatch;

  const emClass =
    em.status === "matched" ? "bal-chip ok" : em.status === "mismatch" ? "bal-chip bad" : "bal-chip warn";

  const chip = (label: string, value: number | null, bad: boolean, expected?: number | null) =>
    value === null ? null : (
      <span class={bad ? "bal-chip bad" : "bal-chip"} title={bad ? "Does not reconcile" : ""}>
        {label}: <strong>{formatRupees(value)}</strong>
        {bad && expected != null && (
          <>
            {" "}
            (expected <strong>{formatRupees(expected)}</strong>, diff{" "}
            <strong>{formatRupees(value - expected)}</strong>)
          </>
        )}
      </span>
    );

  return (
    <div class="balance-band">
      <span class={emClass} title={em.message}>
        Account: <strong>{em.status}</strong>
      </span>
      <span
        class="bal-chip muted bal-period"
        title="Statement period — saved as this statement's coverage (widened to the imported rows). Blank = the rows' dates."
      >
        Period:{" "}
        <input
          type="date"
          value={preview.periodFrom ?? ""}
          onInput={(e) => onPeriod((e.target as HTMLInputElement).value || null, preview.periodTo)}
        />
        {" → "}
        <input
          type="date"
          value={preview.periodTo ?? ""}
          onInput={(e) => onPeriod(preview.periodFrom, (e.target as HTMLInputElement).value || null)}
        />
      </span>
      {recon.hasLeadingSkips
        ? chip(
            "Opening (after skipped)",
            recon.continuityOpening,
            recon.openingMismatch,
            preview.balanceCheck.expectedOpening,
          )
        : chip("Opening", recon.statementOpening, recon.openingMismatch, preview.balanceCheck.expectedOpening)}
      {chip("Closing", b.closing, recon.closingMismatch, recon.computedClosing)}
      {recon.hasSkips && chip("Imported closing", recon.computedClosing, false)}
      {chip("Debits", b.totalDebits, recon.debitsMismatch, recon.sumDebits)}
      {chip("Credits", b.totalCredits, recon.creditsMismatch, recon.sumCredits)}
      {b.debitCount !== null && <span class="bal-chip muted">Dr × {b.debitCount}</span>}
      {b.creditCount !== null && <span class="bal-chip muted">Cr × {b.creditCount}</span>}
      {recon.hasSkips && <span class="bal-chip muted">skipped rows excluded</span>}
      {recon.messages.length > 0 && <span class="bal-msg">{recon.messages.join("; ")}</span>}
      {preview.delimiter === "splitwise" ? (
        <span class="bal-chip muted" title="The Splitwise ledger also carries your bank entries, so there is no running balance to chain">
          Balances: checked against your Splitwise balance on the previous screen
        </span>
      ) : (
      <button
        class="ghost bal-reeval"
        disabled={reevaluating}
        onClick={onReevaluate}
        title="Re-fetch this account's balance from Tally and recompute (use after fixing a historic entry in Tally)"
      >
        {reevaluating ? "Re-evaluating…" : "↻ Re-evaluate from Tally"}
      </button>
      )}
      {note && <span class="bal-msg bal-reeval-note">{note}</span>}
    </div>
  );
}

/** What the file says about its account: the ranked company · ledger
 *  suggestions (click to use one). A correction is learned at save. */
function AccountSuggestions({
  guess,
  company,
  ledger,
  onApply,
}: {
  guess: StatementAccountGuess;
  company: string;
  ledger: string;
  onApply: (company: string, ledger: string) => void;
}) {
  const tail = guess.entity ? guess.entity.replace(/\s/g, "").slice(-4) : null;
  if (!guess.suggestions.length) {
    return (
      <p class="account-guess hints">
        {tail ? `Account ••${tail} in the file` : "No account number in the file"} — no matching ledger yet; choose the company
        and ledger (they are remembered for the next statement like this).
      </p>
    );
  }
  return (
    <div class="account-guess">
      <span class="hints">{tail ? `Account ••${tail} · ` : ""}suggested:</span>
      {guess.suggestions.slice(0, 4).map((s, i) => {
        const on = s.company === company && s.ledgerGuid === ledger;
        return (
          <button
            type="button"
            key={s.ledgerGuid}
            class={`chip${on ? " chip-keep" : ""}`}
            title={s.reason}
            onClick={() => onApply(s.company, s.ledgerGuid)}
          >
            <span class="chip-name">
              {s.ledgerName} · {s.companyName}
            </span>
            {i === 0 && guess.sure && <span class="badge badge-auto">best</span>}
          </button>
        );
      })}
    </div>
  );
}
