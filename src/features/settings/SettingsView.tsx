import { Fragment } from "preact";
import { IS_TEST_BUILD } from "../../lib/updater";
import { TestCompaniesSection } from "./TestCompaniesSection";
import "./settings.css";
import { DevicesView } from "../mobile/DevicesView";
import { useEffect, useRef, useState } from "preact/hooks";
import { CaSettingsSection } from "../corporateActions/CaSettingsSection";
import { GroupRolesSection } from "./GroupRolesSection";
import { TallyConnectionSection } from "./TallyConnectionSection";
import { UpdatesSection } from "./UpdatesSection";
import { UsageStatsSection } from "./UsageStatsSection";
import { SourcesSection } from "./SourcesSection";
import { BackupRecoverSection, DeleteAllDataSection } from "./DataSection";
import { TradeDefaultsSection } from "../trades/TradeDefaultsSection";
import { Combobox, type ComboOption } from "../../components/Combobox";
import { Segmented } from "../../components/Segmented";
import { open } from "@tauri-apps/plugin-dialog";
import {
  authStatus,
  daybookSeeds,
  deleteIntercompanyLink,
  importDaybookSeed,
  setAddonParentCard,
  removeDaybookSeed,
  enrollBackupKey,
  fetchCompanies,
  companyChoices,
  setBridgeCompanies,
  fetchLedgers,
  getSetting,
  listIntercompanyLinks,
  removeEnrolledKey,
  saveIntercompanyLink,
  setSetting,
  checkTradeTool,
} from "../../lib/ipc";
import type {
  AuthStatus,
  EnrolledKeyInfo,
  IntercompanyBalance,
  IntercompanyLink,
  LinkGroupKind,
  SeedInfo,
  TallyCompany,
  TallyLedger,
  TradeTool,
  TradeToolCheck,
} from "../../lib/types";
import { companyName } from "../../lib/companies";
import { useDialogs } from "../../components/dialogs";
import { CompanyPicker, toggleIn } from "./CompanyPicker";
import { requestTallyCheck } from "../../lib/tallyStatusMonitor";
import { formatRupees } from "../trades/format";
import {
  CHECK_INTERVAL_MS,
  requestIntercompanyCheck,
  scanAllIntercompanyLinks,
  useIntercompanyMonitor,
} from "../../lib/intercompanyMonitor";

function keyKindLabel(k: EnrolledKeyInfo): string {
  if (k.kind === "recoveryCode") return "Recovery code";
  if (k.kind === "devSecret") return "Device secret (insecure dev)";
  return k.role === "primary" ? "Passkey" : "Backup key";
}

function SecuritySection() {
  const [status, setStatus] = useState<AuthStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [label, setLabel] = useState("");
  const [pin, setPin] = useState("");
  /** Two-click removal: first click arms, second confirms. */
  const [armedRemoveId, setArmedRemoveId] = useState<string | null>(null);

  useEffect(() => {
    authStatus().then(setStatus).catch((e) => setError(String(e)));
  }, []);

  const addBackup = async () => {
    setBusy(true);
    setError(null);
    try {
      setStatus(
        await enrollBackupKey({
          label: label.trim() || undefined,
          pin: pin || undefined,
        })
      );
      setLabel("");
      setPin("");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: string) => {
    if (armedRemoveId !== id) {
      setArmedRemoveId(id);
      return;
    }
    setArmedRemoveId(null);
    setBusy(true);
    setError(null);
    try {
      setStatus(await removeEnrolledKey(id));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const deviceKeyCount =
    status?.keys.filter((k) => k.kind !== "recoveryCode").length ?? 0;

  return (
    <>
      {!status && !error && <p class="placeholder">Loading…</p>}
      {status && (
        <>
          <table class="txn-table">
            <thead>
              <tr>
                <th>Key</th>
                <th>Label</th>
                <th>PIN</th>
                <th>Enrolled</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {status.keys.map((k) => (
                <tr key={k.id}>
                  <td>{keyKindLabel(k)}</td>
                  <td>{k.label}</td>
                  <td>{k.kind === "fido2" ? (k.requiresPin ? "Required" : "—") : "—"}</td>
                  <td>{k.createdAt ? k.createdAt.slice(0, 10) : "—"}</td>
                  <td>
                    {k.kind !== "recoveryCode" && (
                      <button
                        class="link-btn"
                        disabled={busy || deviceKeyCount <= 1}
                        title={
                          deviceKeyCount <= 1
                            ? "Enroll another key before removing this one"
                            : undefined
                        }
                        onClick={() => remove(k.id)}
                      >
                        {armedRemoveId === k.id ? "Click again to confirm" : "Remove"}
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>

          <h4>Add a backup key</h4>
          <p class="placeholder small">
            {status.platformPasskeys
              ? "Windows will ask where to save the backup passkey — pick a " +
                "different authenticator than the primary (e.g. a USB " +
                "security key or another provider)."
              : "Insert only the new key (remove other security keys first), " +
                "then enroll it. Touch the key when it blinks."}
          </p>
          <div class="settings-form">
            <input
              class="text-input"
              type="text"
              placeholder="Label (e.g. Backup USB key)"
              value={label}
              onInput={(e) => setLabel((e.target as HTMLInputElement).value)}
            />
            {!status.platformPasskeys && (
              <input
                class="text-input"
                type="password"
                placeholder="Key PIN (if it has one)"
                value={pin}
                onInput={(e) => setPin((e.target as HTMLInputElement).value)}
              />
            )}
            <button class="primary" disabled={busy} onClick={addBackup}>
              {busy ? "Waiting for the passkey…" : "Enroll backup key"}
            </button>
          </div>
        </>
      )}
      {error && <p class="error">{error}</p>}
    </>
  );
}

/** The companies that are part of Tally Bridge: remove, or add from those open in Tally. */
function CompaniesSection() {
  const dialogs = useDialogs();
  const [bridge, setBridge] = useState<TallyCompany[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [loadingOpen, setLoadingOpen] = useState(false);
  const [candidates, setCandidates] = useState<TallyCompany[]>([]);
  const [warning, setWarning] = useState<string | null>(null);
  const [ticked, setTicked] = useState<Set<string>>(new Set());

  useEffect(() => {
    fetchCompanies(false)
      .then((l) => setBridge(l.companies))
      .catch((e) => setError(String(e)));
  }, []);

  const apply = async (next: TallyCompany[]) => {
    setBusy(true);
    setError(null);
    try {
      const l = await setBridgeCompanies(next);
      setBridge(l.companies);
      requestTallyCheck(false);
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const remove = async (c: TallyCompany) => {
    if (!bridge) return;
    const ok = await dialogs.confirm({
      title: `Remove ${c.name}?`,
      message:
        "Its imported data is kept, but the company is hidden from Tally Bridge and no longer fetched from Tally. You can add it back any time.",
      confirmLabel: "Remove",
      danger: true,
    });
    if (ok) await apply(bridge.filter((x) => x.guid !== c.guid));
  };

  const loadCandidates = async () => {
    setAdding(true);
    setLoadingOpen(true);
    setError(null);
    try {
      const c = await companyChoices();
      const have = new Set(c.bridge.map((b) => b.guid));
      const fresh = c.open.filter((o) => !have.has(o.guid));
      setCandidates(fresh);
      setWarning(c.warning);
      setTicked((t) => new Set([...t].filter((g) => fresh.some((f) => f.guid === g))));
    } catch (e) {
      setError(String(e));
    } finally {
      setLoadingOpen(false);
    }
  };

  const addSelected = async () => {
    if (!bridge) return;
    const add = candidates.filter((c) => ticked.has(c.guid));
    if (add.length === 0) return;
    if (await apply([...bridge, ...add])) {
      setAdding(false);
      setTicked(new Set());
      setCandidates([]);
    }
  };

  return (
    <>
      <p class="placeholder small">The companies that are part of Tally Bridge.</p>
      {!bridge && !error && <p class="placeholder">Loading…</p>}
      {bridge && (
        <ul class="company-list">
          {bridge.map((c) => (
            <li key={c.guid}>
              <span>{c.name}</span>
              <button
                disabled={busy || bridge.length <= 1}
                title={bridge.length <= 1 ? "Tally Bridge needs at least one company" : "Remove from Tally Bridge"}
                onClick={() => remove(c)}
              >
                Remove
              </button>
            </li>
          ))}
        </ul>
      )}
      {!adding && (
        <div class="btn-row">
          <button disabled={busy || !bridge} onClick={loadCandidates}>
            ＋ Add companies…
          </button>
        </div>
      )}
      {adding && (
        <div class="company-add">
          {loadingOpen && <p class="placeholder">Reading the companies open in Tally… (starting Tally if needed)</p>}
          {!loadingOpen && warning && <p class="error">{warning}</p>}
          {!loadingOpen && candidates.length === 0 && !warning && (
            <p class="placeholder small">
              Every company open in Tally is already in Tally Bridge — open another company in Tally, then
              refresh.
            </p>
          )}
          {!loadingOpen && candidates.length > 0 && (
            <CompanyPicker
              companies={candidates}
              ticked={ticked}
              onToggle={(g) => setTicked((t) => toggleIn(t, g))}
              autoFocusFirst
              disabled={busy}
            />
          )}
          <div class="btn-row">
            <button disabled={loadingOpen || busy} onClick={loadCandidates}>
              ↻ Refresh
            </button>
            <button class="primary" disabled={loadingOpen || busy || ticked.size === 0} onClick={addSelected}>
              {busy ? "Adding…" : "Add selected"}
            </button>
            <button
              disabled={busy}
              onClick={() => {
                setAdding(false);
                setTicked(new Set());
              }}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
      {error && <p class="error">{error}</p>}
    </>
  );
}

/** Settings keys for the PDF→Markdown converter (mirrors the Rust
 *  `trades::convert::CONVERTER_COMMAND_KEY` / `CONVERTER_ARGS_KEY`). Kept as
 *  two separate fields — not one string split on spaces — so the command can
 *  be a full path containing spaces (e.g. "C:\Program Files\...\docling.exe"). */
const PDF_CONVERTER_COMMAND_KEY = "trades.pdfConverterCommand";
const PDF_CONVERTER_ARGS_KEY = "trades.pdfConverterArgs";

/** Default converter shown out of the box when nothing has been saved yet —
 *  mirrors the Rust `trades::convert::DEFAULT_CONVERTER_COMMAND` / `_ARGS`. */
const DEFAULT_CONVERTER_COMMAND = "docling";
const DEFAULT_CONVERTER_ARGS = "{input} --output {output}";

/** The fully resolved command line an import runs (live, as typed) and a
 *  **Test** button that runs the tool with `--version`: found / version /
 *  error. Tests what is typed, saved or not. */
function ToolCheck({ tool, command, args, loaded }: { tool: TradeTool; command: string; args: string | null; loaded: boolean }) {
  const [line, setLine] = useState<TradeToolCheck | null>(null);
  const [test, setTest] = useState<TradeToolCheck | null>(null);
  const [testing, setTesting] = useState(false);

  useEffect(() => {
    if (!loaded) return;
    setTest(null);
    let live = true;
    const t = setTimeout(() => {
      checkTradeTool(tool, command, args, false)
        .then((c) => live && setLine(c))
        .catch(() => live && setLine(null));
    }, 200);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [tool, command, args, loaded]);

  const run = async () => {
    setTesting(true);
    setTest(null);
    try {
      setTest(await checkTradeTool(tool, command, args, true));
    } catch (e) {
      setTest({ commandLine: "", resolvedPath: null, found: false, version: null, error: String(e), tested: true });
    } finally {
      setTesting(false);
    }
  };

  return (
    <div class="tool-check">
      <div class="field">
        <label>Runs as</label>
        <code class="tool-check-line">{line?.commandLine || "— (disabled)"}</code>
        {line && line.commandLine && (
          <span class="hints small">
            {line.resolvedPath ? <>Found on PATH: <code>{line.resolvedPath}</code></> : "Not found on PATH — use the full path if the test fails."}
          </span>
        )}
      </div>
      <div class="btn-row">
        <button type="button" class="ghost" disabled={!loaded || testing || !command.trim()} onClick={run}>
          {testing ? "Testing…" : tool === "converter" ? "Test converter" : "Test Claude Code"}
        </button>
        {test && (
          <span class={test.error ? "error" : "cache-note"} role="status">
            {test.error
              ? `${test.found ? "Found, but: " : "Not found: "}${test.error}`
              : `✓ Found${test.version ? ` — ${test.version}` : ""}`}
          </span>
        )}
      </div>
    </div>
  );
}

/** The command + arguments run to turn a PDF contract note into Markdown.
 *  `{input}` is the source PDF; `{output}` (optional) is where the Markdown
 *  is expected — it defaults to the input's own location with the extension
 *  changed to `.md` (docling's own default), so most tools need no flags at
 *  all. No shell is involved — arguments are split on spaces, substituted,
 *  and passed straight to the command. */
function TradeConverterSection() {
  const [command, setCommand] = useState("");
  const [args, setArgs] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    Promise.all([getSetting(PDF_CONVERTER_COMMAND_KEY), getSetting(PDF_CONVERTER_ARGS_KEY)])
      .then(([c, a]) => {
        // Never configured yet → prefill the docling default so PDF import
        // works out of the box (saving persists it). An explicit empty string
        // is a deliberate "disable", so it's kept as-is.
        if (c === null) {
          setCommand(DEFAULT_CONVERTER_COMMAND);
          setArgs(DEFAULT_CONVERTER_ARGS);
        } else {
          setCommand(c);
          setArgs(a ?? "");
        }
      })
      .catch((e) => setError(String(e)))
      .finally(() => setLoaded(true));
  }, []);

  const save = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      await setSetting(PDF_CONVERTER_COMMAND_KEY, command.trim());
      await setSetting(PDF_CONVERTER_ARGS_KEY, args.trim());
      setNote("Saved.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <h3>Trade import — PDF converter</h3>
      <p class="placeholder small">
        PDF contract notes are converted to Markdown by an external tool (e.g.{" "}
        <a href="https://github.com/docling-project/docling" target="_blank" rel="noreferrer">
          docling
        </a>
        ) before import — install it separately and point to it here. Use <code>{"{input}"}</code>{" "}
        for the source PDF; leave arguments blank for plain <code>docling {"{input}"}</code>{" "}
        usage (writes the Markdown next to the PDF, which is all most tools need). Add{" "}
        <code>{"{output}"}</code> only if your tool needs an explicit <em>output directory</em>{" "}
        flag (e.g. <code>{"--output {output}"}</code>) — it resolves to the PDF's own folder, so
        the result lands in the same place either way. Leave the command blank to disable PDF
        import (<code>.xml</code>/<code>.xlsx</code> contract notes still work).
      </p>
      <p class="placeholder small">
        Command and arguments are separate fields (not split from one string), so a command path
        containing spaces works. If you get "program not found" here but the command works in a
        terminal, a GUI app usually can't see your shell's PATH — run <code>which docling</code>{" "}
        (or <code>where docling</code> on Windows) in a terminal and use that full path as the
        command instead.
      </p>
      <div class="import-inputs">
        <div class="field">
          <label for="pdf-conv-cmd">Command</label>
          <input
            id="pdf-conv-cmd"
            class="text-input mono"
            type="text"
            placeholder="docling  (or a full path, e.g. /Users/you/.local/bin/docling)"
            value={command}
            disabled={!loaded}
            onInput={(e) => setCommand((e.target as HTMLInputElement).value)}
          />
        </div>
        <div class="field">
          <label for="pdf-conv-args">Arguments</label>
          <input
            id="pdf-conv-args"
            class="text-input mono"
            type="text"
            placeholder="{input}"
            value={args}
            disabled={!loaded}
            onInput={(e) => setArgs((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>
      <ToolCheck tool="converter" command={command} args={args} loaded={loaded} />
      <div class="btn-row">
        <button class="primary" disabled={busy || !loaded} onClick={save}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}

/** Settings key + default of the Claude Code fallback command (mirrors the
 *  Rust `trades::ai_fix::AI_COMMAND_KEY` / `DEFAULT_AI_COMMAND`). */
const AI_FIX_COMMAND_KEY = "trades.aiFixCommand";
const DEFAULT_AI_FIX_COMMAND = "claude";

/** The Claude Code CLI used to correct contract notes that don't reconcile. */
function TradeAiFixSection() {
  const [command, setCommand] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getSetting(AI_FIX_COMMAND_KEY)
      .then((c) => setCommand(c ?? DEFAULT_AI_FIX_COMMAND))
      .catch((e) => setError(String(e)))
      .finally(() => setLoaded(true));
  }, []);

  const save = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      await setSetting(AI_FIX_COMMAND_KEY, command.trim());
      setNote("Saved.");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <h3>Trade import — Claude Code fallback</h3>
      <p class="placeholder small">
        Every contract note is reconciled after parsing. One that doesn't reconcile (or can't be
        parsed) is handed to the{" "}
        <a href="https://docs.claude.com/en/docs/claude-code/overview" target="_blank" rel="noreferrer">
          Claude Code
        </a>{" "}
        CLI (<code>claude -p --output-format json</code>, read-only tools) in an isolated temporary
        folder holding only that file, the extracted data and the reconciliation errors; its
        corrected extraction is reconciled again before it can be imported. Install Claude Code and
        sign in once in a terminal. Leave the command blank to disable the fallback (such files then
        can't be imported). Use a full path if the app can't find <code>claude</code> on its PATH.
      </p>
      <div class="import-inputs">
        <div class="field">
          <label for="ai-fix-cmd">Command</label>
          <input
            id="ai-fix-cmd"
            class="text-input mono"
            type="text"
            placeholder="claude  (or a full path)"
            value={command}
            disabled={!loaded}
            onInput={(e) => setCommand((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>
      <ToolCheck tool="aiFix" command={command} args={null} loaded={loaded} />
      <div class="btn-row">
        <button class="primary" disabled={busy || !loaded} onClick={save}>
          {busy ? "Saving…" : "Save"}
        </button>
      </div>
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}

function groupLabel(kind: LinkGroupKind): string {
  return kind === "familyLoan" ? "Family Loan" : kind === "addonCard" ? "Add-on Card" : "Income / expense";
}

/** What the Settings form links: a Family Loans / Add-on Cards pair (by
 *  group), or two ordinary income / expense heads (e.g. pocket money: the
 *  parent's expense ↔ the child's income). */
type LinkMode = "loan" | "head";

/** The ledgers a side may offer in a mode: pair-group ledgers, or ordinary
 *  heads (not bank, not cash, not already a pair ledger). */
function linkableIn(mode: LinkMode, ledgers: TallyLedger[]): TallyLedger[] {
  return mode === "loan"
    ? ledgers.filter((l) => l.linkGroup === "familyLoan" || l.linkGroup === "addonCard")
    : ledgers.filter((l) => !l.isBank && !l.isCash && l.linkGroup == null);
}

function ledgerOptions(ledgers: TallyLedger[]): ComboOption[] {
  return ledgers.map((l) => ({
    value: l.guid,
    label: l.name,
    hint: l.linkGroup ? groupLabel(l.linkGroup) : l.parent,
  }));
}

/** A Tally balance (negative = debit) as "1,000.00 Dr" / "Cr". */
function drCr(paise: number | null): string {
  if (paise === null) return "—";
  if (paise === 0) return "0.00";
  return `${formatRupees(Math.abs(paise))} ${paise < 0 ? "Dr" : "Cr"}`;
}

function balanceStatusLabel(b: IntercompanyBalance): string {
  switch (b.status) {
    case "matched":
      return b.projectedDifference
        ? `Tallies (pending entries would shift it by ${drCr(b.projectedDifference)})`
        : "Tallies";
    case "pendingPush":
      return `Differs by ${drCr(b.difference)} — tallies once pending entries are pushed`;
    case "mismatch":
      return `Mismatch: differs by ${drCr(b.difference)}`;
    case "unknown":
      return "Balance unavailable";
  }
}

function IntercompanyLinksSection() {
  const monitor = useIntercompanyMonitor();
  const balanceOf = new Map((monitor.report?.balances ?? []).map((b) => [b.linkId, b]));
  const [links, setLinks] = useState<IntercompanyLink[]>([]);
  const [companies, setCompanies] = useState<TallyCompany[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [mode, setMode] = useState<LinkMode>("loan");

  const [companyA, setCompanyA] = useState("");
  const [ledgersA, setLedgersA] = useState<TallyLedger[]>([]);
  const [ledgerAGuid, setLedgerAGuid] = useState("");

  const [companyB, setCompanyB] = useState("");
  const [ledgersB, setLedgersB] = useState<TallyLedger[]>([]);
  const [ledgerBGuid, setLedgerBGuid] = useState("");

  const loadLinks = async () => {
    try {
      setLinks(await listIntercompanyLinks());
    } catch (e) {
      setError(String(e));
    }
  };

  const loadCompanies = async (refresh: boolean) => {
    try {
      const r = await fetchCompanies(refresh);
      setCompanies(r.companies);
    } catch (e) {
      setError(String(e));
    }
  };

  // All ledgers (not just bank), narrowed client-side to the mode's kind.
  const loadLedgers = async (
    company: string,
    refresh: boolean,
    setLedgers: (l: TallyLedger[]) => void,
    setGuid: (fn: (prev: string) => string) => void
  ) => {
    if (!company) {
      setLedgers([]);
      setGuid(() => "");
      return;
    }
    try {
      const r = await fetchLedgers(company, false, refresh);
      setLedgers(r.ledgers);
      setGuid((prev) => (r.ledgers.some((l) => l.guid === prev) ? prev : ""));
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    loadLinks();
    loadCompanies(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    loadLedgers(companyA, false, setLedgersA, setLedgerAGuid);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [companyA]);
  useEffect(() => {
    loadLedgers(companyB, false, setLedgersB, setLedgerBGuid);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [companyB]);

  const companyOptions: ComboOption[] = companies.map((c) => ({ value: c.guid, label: c.name }));
  const choicesA = linkableIn(mode, ledgersA);
  const choicesB = linkableIn(mode, ledgersB);
  const ledgerA = choicesA.find((l) => l.guid === ledgerAGuid) ?? null;
  const ledgerB = choicesB.find((l) => l.guid === ledgerBGuid) ?? null;

  // A ledger already on a link can't be picked again; the two sides must be
  // of the same kind (Family Loans <-> Family Loans, Add-on Cards <->
  // Add-on Cards, a head <-> a head).
  const linkedGuids = new Set(links.flatMap((l) => [l.ledgerAGuid, l.ledgerBGuid]));
  const availableA = choicesA.filter(
    (l) => !linkedGuids.has(l.guid) && (!ledgerB || l.linkGroup === ledgerB.linkGroup)
  );
  const availableB = choicesB.filter(
    (l) => !linkedGuids.has(l.guid) && (!ledgerA || l.linkGroup === ledgerA.linkGroup)
  );

  // Switching between loans and heads drops picks the new mode doesn't offer.
  useEffect(() => {
    setLedgerAGuid("");
    setLedgerBGuid("");
  }, [mode]);

  // Changing side A can strand an already-picked side B in the other group;
  // drop it rather than leave a stale, no-longer-selectable value.
  useEffect(() => {
    if (ledgerA && ledgerB && ledgerA.linkGroup !== ledgerB.linkGroup) setLedgerBGuid("");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ledgerAGuid]);

  const canLink = !!(
    ledgerA &&
    ledgerB &&
    companyA &&
    companyB &&
    companyA !== companyB &&
    ledgerA.linkGroup === ledgerB.linkGroup
  );

  const link = async () => {
    if (!canLink || !ledgerA || !ledgerB) return;
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const result = await saveIntercompanyLink({
        companyA,
        ledgerAGuid: ledgerA.guid,
        ledgerAName: ledgerA.name,
        companyB,
        ledgerBGuid: ledgerB.guid,
        ledgerBName: ledgerB.name,
      });
      if (result.syncWarning) setNote(result.syncWarning);
      setLedgerAGuid("");
      setLedgerBGuid("");
      await loadLinks();
      requestIntercompanyCheck();
      await loadLedgers(companyA, true, setLedgersA, setLedgerAGuid);
      await loadLedgers(companyB, true, setLedgersB, setLedgerBGuid);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const unlink = async (id: number) => {
    setBusy(true);
    setError(null);
    try {
      await deleteIntercompanyLink(id);
      await loadLinks();
      requestIntercompanyCheck();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const scanAll = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const scan = await scanAllIntercompanyLinks();
      const found =
        scan.discovered.length > 0
          ? `Found ${scan.discovered.length} link(s) already set in Tally across ${scan.companiesScanned} companies.`
          : `No new links found across ${scan.companiesScanned} companies.`;
      setNote([found, ...scan.warnings].join(" "));
      await loadLinks();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <p class="placeholder small">
        Links a "Family Loans" or "Add-on Cards" ledger in one company to its
        counterpart in another — or two income / expense heads, when one
        company books as an expense what the other books as income (e.g.
        pocket money: the parent's expense, the child's income). A linked
        pair is what fund transfers and cross-postings book through, so a
        linked head is no longer offered as an ordinary ledger. Linking
        writes the LINKEDCOMPANY/LINKEDLEDGER custom fields to both ledgers
        in Tally. The two ledgers' balances must be equal and opposite; they
        are checked against Tally every {CHECK_INTERVAL_MS / 60000} minutes
        and after each push, and a mismatch raises an alert.
      </p>

      <Segmented
        label="What to link"
        value={mode}
        onChange={setMode}
        options={[
          { id: "loan", label: "Family loan / add-on card" },
          { id: "head", label: "Expense ↔ income" },
        ]}
      />

      <div class="intercompany-row">
        <Combobox
          options={companyOptions}
          value={companyA}
          onChange={setCompanyA}
          onRefresh={() => loadCompanies(true)}
          placeholder="Company A"
        />
        <Combobox
          options={ledgerOptions(availableA)}
          value={ledgerAGuid}
          onChange={setLedgerAGuid}
          onRefresh={() => loadLedgers(companyA, true, setLedgersA, setLedgerAGuid)}
          placeholder="Ledger A"
          disabled={!companyA}
          emptyText={mode === "loan" ? "No Family Loans / Add-on Cards ledgers" : "No unlinked income / expense ledgers"}
        />
        <span class="intercompany-arrow" aria-hidden="true">↔</span>
        <Combobox
          options={companyOptions}
          value={companyB}
          onChange={setCompanyB}
          onRefresh={() => loadCompanies(true)}
          placeholder="Company B"
        />
        <Combobox
          options={ledgerOptions(availableB)}
          value={ledgerBGuid}
          onChange={setLedgerBGuid}
          onRefresh={() => loadLedgers(companyB, true, setLedgersB, setLedgerBGuid)}
          placeholder="Ledger B"
          disabled={!companyB}
          emptyText={mode === "loan" ? "No Family Loans / Add-on Cards ledgers" : "No unlinked income / expense ledgers"}
        />
      </div>

      <div class="btn-row">
        <button class="primary" disabled={busy || !canLink} onClick={link}>
          {busy ? "Working…" : "Link"}
        </button>
        <button
          class="ghost"
          disabled={busy}
          onClick={scanAll}
          title="Scan every combination of companies for LINKEDCOMPANY/LINKEDLEDGER pairs already set in Tally but not tracked here"
        >
          Scan all companies for links
        </button>
        <button class="ghost" disabled={monitor.checking} onClick={() => requestIntercompanyCheck()}>
          {monitor.checking ? "Checking balances…" : "Check balances now"}
        </button>
      </div>
      {monitor.report && (
        <p class="cache-note">
          Balances last checked {new Date(monitor.report.checkedAt).toLocaleString("en-IN")}
          {monitor.report.mismatches > 0 ? ` — ${monitor.report.mismatches} mismatch(es).` : "."}
          {monitor.report.warnings.length > 0 && ` ${monitor.report.warnings.join(" ")}`}
        </p>
      )}
      {monitor.error && <p class="error">Balance check failed: {monitor.error}</p>}

      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}

      <table class="txn-table">
        <thead>
          <tr>
            <th>Company A</th>
            <th>Ledger A</th>
            <th>Group</th>
            <th>Company B</th>
            <th>Ledger B</th>
            <th>Group</th>
            <th>Synced</th>
            <th class="num">Balance A</th>
            <th class="num">Balance B</th>
            <th>Balances</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {links.length === 0 && (
            <tr>
              <td colSpan={11} class="placeholder">
                No links yet.
              </td>
            </tr>
          )}
          {links.map((l) => {
            const b = balanceOf.get(l.id);
            return (
              <Fragment key={l.id}>
              <tr>
                <td>{companyName(l.companyA)}</td>
                <td>{l.ledgerAName}</td>
                <td>{groupLabel(l.groupKindA)}</td>
                <td>{companyName(l.companyB)}</td>
                <td>{l.ledgerBName}</td>
                <td>{groupLabel(l.groupKindB)}</td>
                <td>{l.syncedToTally ? "Yes" : "No"}</td>
                <td class="num">{b ? drCr(b.balanceA) : "—"}</td>
                <td class="num">{b ? drCr(b.balanceB) : "—"}</td>
                <td class={b ? `ic-status-${b.status}` : undefined}>{b ? balanceStatusLabel(b) : "Not checked yet"}</td>
                <td>
                  <button class="link-btn" disabled={busy} onClick={() => unlink(l.id)}>
                    Unlink
                  </button>
                </td>
              </tr>
              {l.groupKindA === "addonCard" && (
                <AddonParentCardRow
                  link={l}
                  onSaved={(r) => {
                    setNote(r.syncWarning ?? "Parent card saved.");
                    loadLinks();
                  }}
                  onError={setError}
                />
              )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </>
  );
}

/** An add-on card link's second line: which side holds the add-on card (the
 *  child) and the parent card's ledger in the other company — the add-on
 *  holder's expense report then matches entries of the parent card's
 *  statement (by the statement's card-holder column). */
function AddonParentCardRow({
  link,
  onSaved,
  onError,
}: {
  link: IntercompanyLink;
  onSaved: (l: IntercompanyLink) => void;
  onError: (e: string) => void;
}) {
  const [child, setChild] = useState(link.childCompany ?? "");
  const [parent, setParent] = useState(link.parentCardGuid ?? "");
  const [cards, setCards] = useState<TallyLedger[]>([]);
  const [busy, setBusy] = useState(false);
  const other = child === link.companyA ? link.companyB : child === link.companyB ? link.companyA : "";
  useEffect(() => {
    if (!other) return setCards([]);
    let live = true;
    fetchLedgers(other, true, false)
      .then((r) => live && setCards(r.ledgers))
      .catch((e) => onError(String(e)));
    return () => {
      live = false;
    };
  }, [other]);
  const dirty = child !== (link.childCompany ?? "") || parent !== (link.parentCardGuid ?? "");
  const save = async () => {
    setBusy(true);
    try {
      onSaved(await setAddonParentCard(link.id, child || null, child ? parent || null : null));
    } catch (e) {
      onError(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <tr class="addon-parent-row">
      <td colSpan={11}>
        <span class="hints">Add-on card held in</span>{" "}
        <select
          value={child}
          disabled={busy}
          onChange={(e) => {
            setChild((e.target as HTMLSelectElement).value);
            setParent("");
          }}
        >
          <option value="">— not set —</option>
          <option value={link.companyA}>{companyName(link.companyA)} ({link.ledgerAName})</option>
          <option value={link.companyB}>{companyName(link.companyB)} ({link.ledgerBName})</option>
        </select>{" "}
        {other && (
          <>
            <span class="hints">parent card ledger in {companyName(other)}</span>{" "}
            <select value={parent} disabled={busy} onChange={(e) => setParent((e.target as HTMLSelectElement).value)}>
              <option value="">— choose —</option>
              {cards.map((c) => (
                <option key={c.guid} value={c.guid}>
                  {c.name}
                  {c.bankAccountNo ? ` (${c.bankAccountNo})` : ""}
                </option>
              ))}
            </select>{" "}
          </>
        )}
        {dirty && (
          <button class="link-btn" disabled={busy || (!!child && !parent)} onClick={save}>
            {busy ? "Saving…" : "Save"}
          </button>
        )}
        {!dirty && link.parentCardName && <span class="hints"> · saved ({link.parentCardName})</span>}
      </td>
    </tr>
  );
}

/** Bank classifier — starting knowledge imported from historical Tally
 *  vouchers (docs/daybook-seed.md). Seeds count half a human decision and
 *  can be removed without touching what you taught. */
function BankSeedSection() {
  const [seeds, setSeeds] = useState<SeedInfo[]>([]);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reload = () => daybookSeeds().then(setSeeds).catch((e) => setError(String(e)));
  useEffect(() => {
    reload();
  }, []);

  const importSeed = async () => {
    const path = await open({
      multiple: false,
      title: "Import a bank-classifier seed",
      filters: [{ name: "Seed", extensions: ["json"] }],
    });
    if (typeof path !== "string") return;
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const r = await importDaybookSeed(path);
      setNote(
        `Imported ${r.imported} of ${r.records} records (${r.examples} examples)` +
          (r.skipped ? ` — ${r.skipped} skipped: ${r.reasons.slice(0, 5).join("; ")}${r.reasons.length > 5 ? " …" : ""}` : ".")
      );
      await reload();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (origin: string | null) => {
    setBusy(true);
    setError(null);
    try {
      const n = await removeDaybookSeed(origin);
      setNote(`Removed ${n} seed example${n === 1 ? "" : "s"}.`);
      await reload();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <p class="placeholder small">
        Daybook learns from your reviews. To start with knowledge, import a seed of historical
        decisions extracted from Tally (a Claude Code CLI agent produces it — see{" "}
        <code>docs/daybook-seed.md</code>). Every ledger and company in it is checked against the
        masters cached here (refresh them first); unknown ones are skipped. A seed counts half a
        reviewed decision, and removing it leaves what you taught untouched. Re-importing the same
        file replaces it.
      </p>
      {seeds.length > 0 && (
        <ul class="seed-list">
          {seeds.map((s) => (
            <li key={s.origin}>
              <code>{s.origin}</code> · {s.examples} examples · {s.updatedAt}{" "}
              <button class="link-btn" disabled={busy} onClick={() => remove(s.origin)}>
                Remove
              </button>
            </li>
          ))}
        </ul>
      )}
      <div class="btn-row">
        <button class="primary" disabled={busy} onClick={importSeed}>
          {busy ? "Working…" : "Import seed…"}
        </button>
      </div>
      {note && <p class="cache-note">{note}</p>}
      {error && <p class="error">{error}</p>}
    </>
  );
}

export type SettingsSectionId =
  | "tally"
  | "companies"
  | "security"
  | "groups"
  | "intercompany"
  | "devices"
  | "bankSeed"
  | "sources"
  | "tradeDefaults"
  | "tradeImport"
  | "caApi"
  | "backup"
  | "deleteData"
  | "updates"
  | "usageStats";

export const SETTINGS_SECTIONS: {
  group: string;
  items: { id: SettingsSectionId; title: string; desc: string }[];
}[] = [
  {
    group: "General",
    items: [
      { id: "tally", title: "Tally connection", desc: "Where Tally's XML API listens. Applied as soon as you save." },
      { id: "companies", title: "Companies", desc: "Which Tally companies are part of Tally Bridge." },
      { id: "security", title: "Security & keys", desc: "Security keys that unlock the encrypted database, and backup enrolment." },
      { id: "updates", title: "Updates", desc: "Check for a newer version of Tally Bridge and install it." },
      { id: "usageStats", title: "Usage statistics", desc: "Counts of what Tally Bridge did, never what is in your books. Off unless a key is set." },
    ],
  },
  {
    group: "Tally masters",
    items: [
      { id: "groups", title: "Group roles", desc: "Tell Tally Bridge which Tally groups play which role." },
      { id: "intercompany", title: "Intercompany accounts", desc: "Link Family Loans, Add-on Cards and income / expense ledgers across companies." },
    ],
  },
  {
    group: "Bank",
    items: [
      { id: "devices", title: "Mobile devices", desc: "Phones paired to sync with this computer." },
      { id: "sources", title: "Mailed statements", desc: "Collect the statements and contract notes Sources finds in the family's mail." },
      { id: "bankSeed", title: "Classifier starting knowledge", desc: "Seed the bank classifier with historical decisions from Tally." },
    ],
  },
  {
    group: "Trades",
    items: [
      { id: "tradeDefaults", title: "Default ledgers & charges", desc: "Default ledgers and deductible charges used for trade vouchers." },
      { id: "tradeImport", title: "Contract-note import", desc: "PDF converter and the Claude Code fallback for contract notes." },
      { id: "caApi", title: "Corporate actions API", desc: "API key for fetching corporate actions." },
    ],
  },
  {
    group: "Data",
    items: [
      { id: "backup", title: "Back up & recover", desc: "Save an encrypted backup, or recover data from one with your recovery code." },
      { id: "deleteData", title: "Delete all data", desc: "Erase everything Tally Bridge stores on this computer and start over." },
    ],
  },
];

const ALL_ITEMS = SETTINGS_SECTIONS.flatMap((g) => g.items);
let lastSection: SettingsSectionId = "tally";

function renderSection(
  id: SettingsSectionId,
  onOpenPhoneTxns?: (tab?: string) => void,
  openSection?: (id: SettingsSectionId) => void,
) {
  switch (id) {
    case "backup": return <BackupRecoverSection />;
    case "deleteData": return <DeleteAllDataSection onBackup={() => openSection?.("backup")} />;
    case "tally": return <TallyConnectionSection heading={false} />;
    case "companies":
      return (
        <>
          <CompaniesSection />
          {IS_TEST_BUILD && <TestCompaniesSection />}
        </>
      );
    case "security": return <SecuritySection />;
    case "updates": return <UpdatesSection />;
    case "usageStats": return <UsageStatsSection />;
    case "groups": return <GroupRolesSection />;
    case "intercompany": return <IntercompanyLinksSection />;
    case "devices": return <DevicesView embedded onOpenPhoneTxns={onOpenPhoneTxns} />;
    case "bankSeed": return <BankSeedSection />;
    case "sources": return <SourcesSection />;
    case "tradeDefaults": return <TradeDefaultsSection />;
    case "tradeImport":
      return (
        <>
          <TradeConverterSection />
          <TradeAiFixSection />
        </>
      );
    case "caApi": return <CaSettingsSection />;
  }
}

export function SettingsView({
  section,
  onSection,
  onOpenPhoneTxns,
}: {
  section?: SettingsSectionId;
  onSection?: (s: SettingsSectionId) => void;
  onOpenPhoneTxns?: (tab?: string) => void;
}) {
  const [inner, setInner] = useState<SettingsSectionId>(lastSection);
  const active = section ?? inner;
  const ic = useIntercompanyMonitor();
  const icMismatches = ic.report?.mismatches ?? 0;
  const navRef = useRef<HTMLElement>(null);
  const paneRef = useRef<HTMLDivElement>(null);

  const focusItem = (id: SettingsSectionId) =>
    navRef.current?.querySelector<HTMLButtonElement>(`[data-sid="${id}"]`)?.focus();

  useEffect(() => {
    focusItem(active);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const open = (id: SettingsSectionId, focusPane: boolean) => {
    lastSection = id;
    setInner(id);
    onSection?.(id);
    if (focusPane) {
      setTimeout(() => {
        paneRef.current
          ?.querySelector<HTMLElement>(
            "input:not([disabled]),select:not([disabled]),textarea:not([disabled]),button:not([disabled]),[tabindex]:not([tabindex='-1'])",
          )
          ?.focus();
      }, 0);
    }
  };

  const onNavKey = (e: KeyboardEvent, id: SettingsSectionId) => {
    const i = ALL_ITEMS.findIndex((x) => x.id === id);
    let n = -1;
    if (e.key === "ArrowDown") n = Math.min(ALL_ITEMS.length - 1, i + 1);
    else if (e.key === "ArrowUp") n = Math.max(0, i - 1);
    else if (e.key === "Home") n = 0;
    else if (e.key === "End") n = ALL_ITEMS.length - 1;
    else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      open(id, true);
      return;
    } else return;
    e.preventDefault();
    // Selection follows focus (like a tab list), so the focused item and the
    // open section are never two different items.
    open(ALL_ITEMS[n].id, false);
    focusItem(ALL_ITEMS[n].id);
  };

  // A section opened from outside (an alert, Alt+M) moves the focus with it.
  useEffect(() => {
    if (!navRef.current?.contains(document.activeElement)) return;
    focusItem(active);
  }, [active]);

  const cur = ALL_ITEMS.find((x) => x.id === active) ?? ALL_ITEMS[0];

  return (
    <div class="settings-layout">
      <nav class="settings-nav" aria-label="Settings sections" ref={navRef}>
        {SETTINGS_SECTIONS.map((g) => (
          <div class="settings-nav-group" key={g.group}>
            <div class="settings-nav-heading">{g.group}</div>
            {g.items.map((it) => (
              <button
                type="button"
                key={it.id}
                data-sid={it.id}
                class={"settings-nav-item" + (it.id === cur.id ? " active" : "")}
                tabIndex={it.id === cur.id ? 0 : -1}
                aria-current={it.id === cur.id ? "page" : undefined}
                onClick={() => open(it.id, false)}
                onKeyDown={(e) => onNavKey(e as KeyboardEvent, it.id)}
              >
                {it.title}
                {it.id === "intercompany" && icMismatches > 0 && (
                  <span class="settings-nav-badge">⚠ {icMismatches}</span>
                )}
              </button>
            ))}
          </div>
        ))}
      </nav>
      <div
        class="settings-pane"
        ref={paneRef}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.stopPropagation();
            focusItem(cur.id);
          }
        }}
      >
        <div class="settings-pane-head">
          <h2>{cur.title}</h2>
          <p class="settings-pane-desc">{cur.desc}</p>
        </div>
        <div key={cur.id}>{renderSection(cur.id, onOpenPhoneTxns, (id) => open(id, true))}</div>
      </div>
    </div>
  );
}
