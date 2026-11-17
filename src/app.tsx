import { useEffect, useState } from "preact/hooks";
import type { QueryItem } from "./features/trades/tradeFilter";
import { authStatus, fetchCompanies, lockDatabase } from "./lib/ipc";
import { useCompanyNames } from "./lib/companies";
import {
  clearScanNews,
  dismissIntercompanyAlert,
  mismatchSignature,
  startIntercompanyMonitor,
  useIntercompanyMonitor,
} from "./lib/intercompanyMonitor";
import {
  dismissLaunchedNotice,
  dismissMissingAlert,
  missingSignature,
  requestTallyCheck,
  startTallyMonitor,
  useTallyMonitor,
} from "./lib/tallyStatusMonitor";
import { CompanySetupView } from "./features/settings/CompanySetupView";
import type { AuthStatus } from "./lib/types";
import { UnlockView } from "./features/auth/UnlockView";
import { ImportView } from "./features/import/ImportView";
import { ExpenseImportView } from "./features/expense/ExpenseImportView";
import { TradeImportView } from "./features/trades/TradeImportView";
import { TradeClassifyView } from "./features/trades/TradeClassifyView";
import { CorporateActionsView } from "./features/corporateActions/CorporateActionsView";
import { ClassifyBankView } from "./features/bank/ClassifyBankView";
import { VouchersView } from "./features/vouchers/VouchersView";
import { TradeVouchersView } from "./features/vouchers/TradeVouchersView";
import { DevicesView } from "./features/mobile/DevicesView";
import { SettingsView } from "./features/settings/SettingsView";

type Screen =
  | "import"
  | "expense"
  | "trades"
  | "tradeClassify"
  | "corporateActions"
  | "bankClassify"
  | "vouchers"
  | "tradeVouchers"
  | "devices"
  | "settings";

interface MenuItem {
  id: Screen;
  label: string;
  access: string; // access key letter (Alt+letter)
}

interface MenuGroup {
  heading: string;
  items: MenuItem[];
}

// Gateway menu, grouped under Bank / Trades / Config headings.
const MENU: MenuGroup[] = [
  {
    heading: "Bank",
    items: [
      { id: "import", label: "Import Statement", access: "s" },
      { id: "expense", label: "Import Expense", access: "e" },
      { id: "bankClassify", label: "Classify Bank", access: "b" },
      { id: "vouchers", label: "Push to Tally", access: "p" },
    ],
  },
  {
    heading: "Trades",
    items: [
      { id: "trades", label: "Import Trades", access: "t" },
      { id: "tradeClassify", label: "Classify Trades", access: "c" },
      { id: "corporateActions", label: "Corporate Actions", access: "a" },
      { id: "tradeVouchers", label: "Push Trades to Tally", access: "u" },
    ],
  },
  {
    heading: "Config",
    items: [
      // Settings moves off "s" (now Import's) to "g" (settinGs).
      { id: "devices", label: "Devices", access: "m" },
      { id: "settings", label: "Settings", access: "g" },
    ],
  },
];

// Flat view of every menu item for keyboard lookup and current-screen labels.
const MENU_ITEMS: MenuItem[] = MENU.flatMap((g) => g.items);

/** Render a label with its access-key letter highlighted (first match). */
function withAccessKey(label: string, access: string) {
  const i = label.toLowerCase().indexOf(access.toLowerCase());
  if (i < 0) return <>{label}</>;
  return (
    <>
      {label.slice(0, i)}
      <span class="ak">{label[i]}</span>
      {label.slice(i + 1)}
    </>
  );
}

/** "A", "A and B", "A, B and C". */
function joinNames(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

export function App() {
  const [screen, setScreen] = useState<Screen>("import");
  // Bumped with each hand-off so Classify Trades remounts on the new filter.
  const [tradeClassifyOpen, setTradeClassifyOpen] = useState<{ items: QueryItem[]; n: number } | null>(
    null
  );

  /** Import Trades → Classify Trades, filtered to the just-imported files. */
  const openImportedTrades = (importIds: number[]) => {
    setTradeClassifyOpen((o) => ({
      n: (o?.n ?? 0) + 1,
      items: importIds.map((id) => ({ field: "import", op: "eq", key: null, value: String(id), negate: false })),
    }));
    setScreen("tradeClassify");
  };

  const go = (s: Screen) => {
    // A screen switch from the menu opens Classify Trades on its default query.
    setTradeClassifyOpen(null);
    setScreen(s);
  };
  const [auth, setAuth] = useState<AuthStatus | null>(null);

  useEffect(() => {
    authStatus()
      .then(setAuth)
      .catch(() =>
        setAuth({
          initialized: false,
          unlocked: false,
          devMode: false,
          platformPasskeys: false,
          fidoDevices: [],
          keys: [],
        })
      );
  }, []);

  // Stored companies are GUIDs: load their names once unlocked (cached list;
  // every screen shows companies through `companyName`).
  useCompanyNames();
  // `companiesReady`: null = not known yet, false = none chosen (setup step).
  const [companiesReady, setCompaniesReady] = useState<boolean | null>(null);
  useEffect(() => {
    if (!auth?.unlocked) {
      setCompaniesReady(null);
      return;
    }
    fetchCompanies(false)
      .then((l) => setCompaniesReady(l.companies.length > 0))
      // Couldn't tell (e.g. Tally down): don't trap the user in setup.
      .catch(() => setCompaniesReady(true));
  }, [auth?.unlocked]);

  // Intercompany links: first-run scan of every company combination, then
  // periodic balance checks — a mismatch raises the alert banner below.
  const ic = useIntercompanyMonitor();
  useEffect(() => {
    if (auth?.unlocked && companiesReady) return startIntercompanyMonitor();
  }, [auth?.unlocked, companiesReady]);

  // Tally status: launch-check once, then re-check every 2 minutes / on focus.
  const tm = useTallyMonitor();
  useEffect(() => {
    if (auth?.unlocked && companiesReady) return startTallyMonitor();
  }, [auth?.unlocked, companiesReady]);
  const tStatus = tm.status;
  const tUnreachable = tStatus?.state === "unreachable";
  const tMissing = !tUnreachable && tStatus ? tStatus.missing : [];
  const showMissingAlert = tMissing.length > 0 && missingSignature(tStatus) !== tm.dismissedMissing;
  const showLaunched = tStatus?.state === "launched" && !tm.dismissedLaunched;
  const icSignature = mismatchSignature(ic.report);
  const showIcAlert = !!ic.report && ic.report.mismatches > 0 && icSignature !== ic.dismissed;

  const lock = async () => {
    try {
      setAuth(await lockDatabase());
    } catch {
      authStatus().then(setAuth);
    }
  };

  // Tally-style access keys: Alt+<letter> jumps to a screen, Alt+L locks.
  const onKeyDown = (e: KeyboardEvent) => {
    if (!e.altKey) return;
    const k = e.key.toLowerCase();
    if (k === "l") {
      e.preventDefault();
      lock();
      return;
    }
    const target = MENU_ITEMS.find((m) => m.access === k);
    if (target) {
      e.preventDefault();
      go(target.id);
    }
  };

  if (!auth) return null; // checking lock state
  if (!auth.unlocked) return <UnlockView status={auth} onAuthChanged={setAuth} />;

  if (companiesReady === null) return null; // checking company setup
  if (!companiesReady)
    return <CompanySetupView onDone={() => setCompaniesReady(true)} onLock={lock} />;

  const current = MENU_ITEMS.find((m) => m.id === screen);

  return (
    <div class="tally-app" onKeyDown={onKeyDown} tabindex={-1}>
      <header class="titlebar">
        <span class="title-brand">TALLY&nbsp;BRIDGE</span>
        <span class="title-sep">Gateway of Tally Bridge</span>
        {ic.report && ic.report.mismatches > 0 && (
          <button
            class="title-alert"
            onClick={() => go("settings")}
            title="Intercompany ledger balances don't tally — open Settings"
          >
            ⚠ {ic.report.mismatches} intercompany mismatch
            {ic.report.mismatches === 1 ? "" : "es"}
          </button>
        )}
        {tMissing.length > 0 && (
          <button
            class="title-alert"
            onClick={() => requestTallyCheck(true)}
            title="Some Tally Bridge companies aren't open in Tally — click to re-check"
          >
            ⚠ {tMissing.length} compan{tMissing.length === 1 ? "y" : "ies"} not open in Tally
          </button>
        )}
        <button class="title-lock" onClick={lock} title="Lock (Alt+L)">
          🔒 {withAccessKey("Lock", "l")}
        </button>
      </header>

      {tUnreachable && tStatus && (
        <div class="app-alert" role="alert">
          <span>⚠ Tally isn't available: {tStatus.message ?? "it could not be reached."}</span>
          <button class="link-btn" disabled={tm.checking} onClick={() => requestTallyCheck(true)}>
            {tm.checking ? "Checking…" : "Start Tally / Retry"}
          </button>
        </div>
      )}
      {!tUnreachable && showMissingAlert && (
        <div class="app-alert" role="alert">
          <span>
            ⚠ Open {joinNames(tMissing.map((c) => c.name))} in Tally —{" "}
            {tMissing.length === 1 ? "it is" : "they are"} part of Tally Bridge but not open in Tally.
          </span>
          <button class="link-btn" disabled={tm.checking} onClick={() => requestTallyCheck(true)}>
            {tm.checking ? "Checking…" : "Re-check"}
          </button>
          <button class="link-btn" onClick={dismissMissingAlert} title="Hide until the missing companies change">
            Dismiss
          </button>
        </div>
      )}
      {showLaunched && (
        <div class="app-alert info" role="status">
          <span>Tally wasn't running — started it.</span>
          <button class="link-btn" onClick={dismissLaunchedNotice}>
            Dismiss
          </button>
        </div>
      )}
      {showIcAlert && ic.report && (
        <div class="app-alert" role="alert">
          <span>
            ⚠ Intercompany balances don't tally:{" "}
            {ic.report.balances
              .filter((b) => b.status === "mismatch")
              .map((b) => `${b.ledgerAName} ↔ ${b.ledgerBName}`)
              .join(", ")}
          </span>
          <button class="link-btn" onClick={() => go("settings")}>
            Review
          </button>
          <button class="link-btn" onClick={dismissIntercompanyAlert} title="Hide until the mismatch changes">
            Dismiss
          </button>
        </div>
      )}
      {ic.scan && ic.scan.discovered.length > 0 && (
        <div class="app-alert info" role="status">
          <span>
            Found {ic.scan.discovered.length} intercompany link
            {ic.scan.discovered.length === 1 ? "" : "s"} already set in Tally and added them.
          </span>
          <button class="link-btn" onClick={() => go("settings")}>
            View
          </button>
          <button class="link-btn" onClick={clearScanNews}>
            Dismiss
          </button>
        </div>
      )}

      <div class="tally-body">
        <nav class="gateway" aria-label="Gateway menu">
          {MENU.map((g) => (
            <div class="gateway-group" key={g.heading}>
              <div class="gateway-head">{g.heading}</div>
              {g.items.map((m) => (
                <button
                  key={m.id}
                  class={screen === m.id ? "gateway-item active" : "gateway-item"}
                  onClick={() => go(m.id)}
                >
                  {withAccessKey(m.label, m.access)}
                </button>
              ))}
            </div>
          ))}
        </nav>

        {/*
          Switching screen (e.g. Alt+S) remounts the view, so each screen is
          responsible for focusing its first control on mount to keep the
          keyboard flow going — ImportView autofocuses its Company picker.
          When the other screens are built out, do the same there.
        */}
        <main class="content">
          {screen === "import" && <ImportView />}
          {screen === "expense" && <ExpenseImportView />}
          {screen === "trades" && (
            <TradeImportView onImported={openImportedTrades} onOpenCorporateActions={() => go("corporateActions")} />
          )}
          {screen === "corporateActions" && <CorporateActionsView onOpenPush={() => go("tradeVouchers")} />}
          {screen === "tradeClassify" && (
            <TradeClassifyView key={tradeClassifyOpen?.n ?? 0} initialItems={tradeClassifyOpen?.items} />
          )}
          {screen === "bankClassify" && <ClassifyBankView />}
          {screen === "vouchers" && <VouchersView />}
          {screen === "tradeVouchers" && <TradeVouchersView />}
          {screen === "devices" && <DevicesView />}
          {screen === "settings" && <SettingsView />}
        </main>
      </div>

      <footer class="fkey-bar">
        <span class="fkey-spacer" />
        <span class="statusbar">{current?.label}</span>
      </footer>
    </div>
  );
}
