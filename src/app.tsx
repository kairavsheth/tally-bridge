import { useEffect, useRef, useState } from "preact/hooks";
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
import { startSourcesMonitor } from "./lib/sourcesMonitor";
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
import { BankImportPage } from "./features/import/BankImportPage";
import { PassbookEntryView } from "./features/passbook/PassbookEntryView";
import { SplitwiseImportView } from "./features/splitwise/SplitwiseImportView";
import { AuditView } from "./features/audit/AuditView";
import { ReportsView } from "./features/reports/ReportsView";
import { ManualTradeEntryView } from "./features/trades/ManualTradeEntryView";
import { statementClause, type QueryItem as BankQueryItem } from "./features/bank/filterQuery";
import { TradeImportView } from "./features/trades/TradeImportView";
import { TradeClassifyView } from "./features/trades/TradeClassifyView";
import { CorporateActionsView } from "./features/corporateActions/CorporateActionsView";
import { ClassifyBankView } from "./features/bank/ClassifyBankView";
import { VouchersView } from "./features/vouchers/VouchersView";
import { TradeVouchersView } from "./features/vouchers/TradeVouchersView";
import { SettingsView, type SettingsSectionId } from "./features/settings/SettingsView";
import { HomeView } from "./features/home/HomeView";
import { StatementsView } from "./features/import/StatementsView";
import { PhoneTransactionsView } from "./features/mobile/PhoneTransactionsView";
import { refreshAttention, sectionBadges, startAttentionMonitor, useAttention } from "./lib/attention";
import { dismissUpdate, IS_TEST_BUILD, startUpdateMonitor, useUpdater } from "./lib/updater";

/** Pages of the four sections. */
type Screen =
  | "home"
  | "import"
  | "statements"
  | "phoneTxns"
  | "passbook"
  | "splitwise"
  | "bankClassify"
  | "vouchers"
  | "trades"
  | "manualTrades"
  | "tradeClassify"
  | "corporateActions"
  | "tradeVouchers"
  | "reports"
  | "audit"
  | "settings";

type SectionId = "home" | "bank" | "trades" | "reports" | "settings";

interface MenuItem {
  id: Screen;
  label: string;
  /** Access key letter (Alt+letter), jumps to the page from anywhere. */
  access: string;
  /** Extra Alt letters that also open the page (kept for muscle memory). */
  aliases?: string[];
  /** A short "parked" tag beside the label. */
  parked?: boolean;
  /** Key hints for the status bar while the page is open. */
  hint?: string;
}

interface Section {
  id: SectionId;
  label: string;
  /** Ctrl+<n> opens the section (its last-used page). */
  ctrl?: string;
  /** Letter shown on the collapsed icon rail. */
  icon: string;
  /** Alt letter that opens the section itself, if any. */
  access?: string;
  items: MenuItem[];
}

// The four sections, each listing its pages in workflow order (bring data in →
// review → push). Only the open section's pages show in the Gateway.
const SECTIONS: Section[] = [
  {
    id: "home",
    label: "Home",
    icon: "⌂",
    access: "h",
    items: [{ id: "home", label: "Home", access: "h", hint: "Tab / ↑↓ between items · Enter opens the filtered list" }],
  },
  {
    id: "bank",
    label: "Bank",
    ctrl: "1",
    icon: "B",
    items: [
      { id: "import", label: "Import statement", access: "s", hint: "Preview: ↑/↓ row · Space skip · Enter reason · Ctrl+Enter save a clean import" },
      { id: "statements", label: "Statements", access: "e", hint: "↑/↓ statement · Enter opens its entries in the Daybook" },
      { id: "passbook", label: "Passbook entry", access: "k" },
      { id: "splitwise", label: "Splitwise import", access: "w", hint: "Type a share to correct it · 0 leaves a row out · Review → saves like a statement" },
      { id: "bankClassify", label: "Daybook", access: "d", aliases: ["b"], hint: "↑/↓ row · Enter open · A accept · L ledger · N narration · Space select · Ctrl+Z undo · Esc close — in the entry: Enter ✓ row · Shift+Enter all · 1–9 chip · E edit" },
      { id: "phoneTxns", label: "Phone transactions", access: "o", hint: "↑/↓ transaction · Enter open · 1–5 tab · Esc close" },
      { id: "vouchers", label: "Push to Tally", access: "p" },
    ],
  },
  {
    id: "trades",
    label: "Trades",
    ctrl: "2",
    icon: "T",
    items: [
      { id: "trades", label: "Import trades", access: "t" },
      { id: "manualTrades", label: "Manual entry", access: "n" },
      { id: "tradeClassify", label: "Trade review", access: "r", aliases: ["c"] },
      {
        id: "corporateActions",
        label: "Corporate actions",
        access: "a",
        hint: "↑/↓ action · 1–4 show · M stock mapping · Ctrl+Enter create vouchers",
      },
      { id: "tradeVouchers", label: "Push to Tally", access: "u" },
    ],
  },
  {
    id: "reports",
    label: "Reports",
    ctrl: "3",
    icon: "R",
    items: [
      {
        id: "reports",
        label: "Trial balance",
        access: "y",
        hint: "↑/↓ row · Enter open group / ledger / entry · Esc back · B basis · V reviewed only · Ctrl+R re-read Tally",
      },
      { id: "audit", label: "Audit", access: "", parked: true },
    ],
  },
  {
    id: "settings",
    label: "Settings",
    ctrl: "4",
    icon: "⚙",
    access: "g",
    items: [{ id: "settings", label: "Settings", access: "g", hint: "↑/↓ section · Enter open · Esc back to the list" }],
  },
];

const MENU_ITEMS: MenuItem[] = SECTIONS.flatMap((g) => g.items);
const sectionOf = (s: Screen): Section => SECTIONS.find((g) => g.items.some((m) => m.id === s))!;
const pageOf = (s: Screen): MenuItem => MENU_ITEMS.find((m) => m.id === s)!;

/** Render a label with its access-key letter highlighted (first match). */
function withAccessKey(label: string, access: string) {
  const i = access ? label.toLowerCase().indexOf(access.toLowerCase()) : -1;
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
  const [screen, setScreen] = useState<Screen>("home");
  // The page last used in each section (Ctrl+<n> / a section click reopens it).
  const [lastPage, setLastPage] = useState<Record<SectionId, Screen>>({
    home: "home",
    bank: "import",
    trades: "trades",
    reports: "reports",
    settings: "settings",
  });
  /** Settings' open section (deep links: alerts → Intercompany, Alt+M → devices). */
  const [settingsSection, setSettingsSection] = useState<SettingsSectionId | undefined>(undefined);
  // Bumped with each hand-off so Classify Trades / Daybook remount on the new filter.
  const [tradeClassifyOpen, setTradeClassifyOpen] = useState<{ items: QueryItem[]; n: number } | null>(
    null
  );
  const [daybookOpen, setDaybookOpen] = useState<{ items: BankQueryItem[]; n: number } | null>(null);
  const [phoneTab, setPhoneTab] = useState<{ tab?: string; n: number }>({ n: 0 });
  // The Gateway collapses to an icon rail (remembered per viewer).
  const [railed, setRailed] = useState<boolean>(() => {
    try {
      return localStorage.getItem("app.gatewayRail") === "1";
    } catch {
      return false;
    }
  });
  const toggleRail = () =>
    setRailed((r) => {
      try {
        localStorage.setItem("app.gatewayRail", r ? "0" : "1");
      } catch {
        /* storage unavailable */
      }
      return !r;
    });

  const show = (s: Screen) => {
    setScreen(s);
    setLastPage((m) => ({ ...m, [sectionOf(s).id]: s }));
  };

  /** Import trades → Classify trades, filtered to the just-imported files. */
  const openImportedTrades = (importIds: number[]) => {
    setTradeClassifyOpen((o) => ({
      n: (o?.n ?? 0) + 1,
      items: importIds.map((id) => ({ field: "import", op: "eq", key: null, value: String(id), negate: false })),
    }));
    show("tradeClassify");
  };

  /** Import statement → Daybook, filtered to the just-saved statement. */
  const openImportedStatement = (fileHash: string) => openDaybook([statementClause(fileHash)]);

  /** Any hand-off into the Daybook with a filter (Home, Push, Statements…). */
  const openDaybook = (items: BankQueryItem[]) => {
    setDaybookOpen((o) => ({ n: (o?.n ?? 0) + 1, items }));
    show("bankClassify");
  };
  const openTradeReview = (items: QueryItem[]) => {
    setTradeClassifyOpen((o) => ({ n: (o?.n ?? 0) + 1, items }));
    show("tradeClassify");
  };
  const openPhone = (tab?: string) => {
    setPhoneTab((p) => ({ tab, n: p.n + 1 }));
    show("phoneTxns");
  };

  const go = (s: Screen) => {
    // A switch from the menu opens Classify trades / Daybook on their default query.
    setTradeClassifyOpen(null);
    setDaybookOpen(null);
    show(s);
  };
  const goSection = (id: SectionId) => (id === "settings" ? goSettings() : go(lastPage[id]));
  const goSettings = (section?: SettingsSectionId) => {
    setSettingsSection(section);
    go("settings");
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

  // Mailed statements and contract notes from Sources (when paired).
  useEffect(() => {
    if (auth?.unlocked) return startSourcesMonitor();
  }, [auth?.unlocked]);

  // "What needs attention" counts (Home + section badges): re-read on every
  // screen switch and every 2 minutes.
  const att = useAttention();
  useEffect(() => {
    if (auth?.unlocked && companiesReady) return startAttentionMonitor();
  }, [auth?.unlocked, companiesReady]);
  useEffect(() => {
    if (auth?.unlocked && companiesReady) refreshAttention();
  }, [screen]);
  const badges = sectionBadges(att);

  // Updates: a quiet check shortly after launch, then every 6 hours (unless
  // turned off in Settings › Updates); a newer release raises the strip below.
  const upd = useUpdater();
  useEffect(() => startUpdateMonitor(), []);
  const showUpdate = !!upd.update && upd.update.version !== upd.dismissed && !upd.installing;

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

  // Keys: Ctrl+1…4 open a section; Alt+<letter> jumps to a page (Tally-style
  // access keys, kept across the regrouping); Alt+L locks.
  const onKeyDown = (e: KeyboardEvent) => {
    if (!auth?.unlocked || !companiesReady) return; // unlock / setup screens own the keys
    if (e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey) {
      const sec = SECTIONS.find((g) => g.ctrl === e.key);
      if (sec) {
        e.preventDefault();
        goSection(sec.id);
      }
      return;
    }
    if (!e.altKey) return;
    const k = e.key.toLowerCase();
    if (k === "l") {
      e.preventDefault();
      lock();
      return;
    }
    if (k === "m") {
      e.preventDefault();
      goSettings("devices");
      return;
    }
    const target = MENU_ITEMS.find((m) => m.access && (m.access === k || m.aliases?.includes(k)));
    if (target) {
      e.preventDefault();
      if (target.id === "settings") setSettingsSection(undefined);
      go(target.id);
    }
  };

  // Listen on the window, not the app div: a key must work even when focus
  // fell back to <body> (e.g. a screen whose focused control unmounted).
  const keyHandler = useRef(onKeyDown);
  keyHandler.current = onKeyDown;
  useEffect(() => {
    const h = (e: KeyboardEvent) => keyHandler.current(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  /** Gateway: ↑/↓ moves between its buttons (Tab still leaves for the page). */
  const onGatewayKey = (e: KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const nav = e.currentTarget as HTMLElement;
    const buttons = [...nav.querySelectorAll<HTMLButtonElement>("button")];
    const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (i < 0) return;
    e.preventDefault();
    buttons[Math.max(0, Math.min(buttons.length - 1, i + (e.key === "ArrowDown" ? 1 : -1)))].focus();
  };

  if (!auth) return null; // checking lock state
  if (!auth.unlocked) return <UnlockView status={auth} onAuthChanged={setAuth} />;

  if (companiesReady === null) return null; // checking company setup
  if (!companiesReady)
    return <CompanySetupView onDone={() => setCompaniesReady(true)} onLock={lock} />;

  const current = pageOf(screen);
  const currentSection = sectionOf(screen);

  return (
    <div class="tally-app" tabindex={-1}>
      <header class="titlebar">
        <span class="title-brand">TALLY&nbsp;BRIDGE{IS_TEST_BUILD && <span class="title-test"> · TEST BUILD</span>}</span>
        <span class="title-sep">
          {currentSection.items.length > 1 ? `${currentSection.label} › ${current.label}` : current.label}
        </span>
        <span
          class={`title-tally ${tUnreachable ? "down" : tStatus ? "up" : ""}`}
          title={tStatus ? tStatus.endpoint : "Checking Tally…"}
        >
          ● Tally {tUnreachable ? "offline" : tStatus ? "connected" : "…"}
        </span>
        {ic.report && ic.report.mismatches > 0 && (
          <button
            class="title-alert"
            onClick={() => goSettings("intercompany")}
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
          <button class="link-btn" onClick={() => goSettings("intercompany")}>
            Review
          </button>
          <button class="link-btn" onClick={dismissIntercompanyAlert} title="Hide until the mismatch changes">
            Dismiss
          </button>
        </div>
      )}
      {showUpdate && upd.update && (
        <div class="app-alert info" role="status">
          <span>Tally Bridge {upd.update.version} is available (you have {upd.current ?? "an older version"}).</span>
          <button class="link-btn" onClick={() => goSettings("updates")}>
            Review and install
          </button>
          <button class="link-btn" onClick={dismissUpdate} title="Hide until the next version">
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
          <button class="link-btn" onClick={() => goSettings("intercompany")}>
            View
          </button>
          <button class="link-btn" onClick={clearScanNews}>
            Dismiss
          </button>
        </div>
      )}

      <div class="tally-body">
        <nav class={railed ? "gateway railed" : "gateway"} aria-label="Gateway menu" onKeyDown={onGatewayKey}>
          <button
            class="gateway-rail-toggle"
            onClick={toggleRail}
            title={railed ? "Show the full menu" : "Collapse the menu to icons"}
            aria-label={railed ? "Show the full menu" : "Collapse the menu"}
          >
            {railed ? "»" : "« Collapse"}
          </button>
          {SECTIONS.map((g) => {
            const open = g.id === currentSection.id;
            const single = g.items.length === 1;
            const badge =
              g.id === "bank" ? badges.bank : g.id === "trades" ? badges.trades : g.id === "settings" ? (ic.report?.mismatches ?? 0) : 0;
            const keys = [g.ctrl ? `Ctrl+${g.ctrl}` : "", g.access ? `Alt+${g.access.toUpperCase()}` : ""].filter(Boolean).join(" · ");
            return (
              <div class={open ? "gateway-section open" : "gateway-section"} key={g.id}>
                <button
                  class={open ? "gateway-sec active" : "gateway-sec"}
                  aria-expanded={single ? undefined : open}
                  aria-current={single && open ? "page" : undefined}
                  onClick={() => goSection(g.id)}
                  title={`${g.label}${keys ? ` (${keys})` : ""}${badge ? ` — ${badge} to do` : ""}`}
                >
                  {railed ? (
                    <span class="gateway-icon">{g.icon}</span>
                  ) : (
                    <span>{g.access ? withAccessKey(g.label, g.access) : g.label}</span>
                  )}
                  {badge > 0 && <span class="gateway-badge">{badge > 999 ? "999+" : badge}</span>}
                  {!railed && g.ctrl && <kbd class="gateway-kbd">Ctrl+{g.ctrl}</kbd>}
                </button>
                {open && !single && (
                  <div class="gateway-pages">
                    {g.items.map((m) => (
                      <button
                        key={m.id}
                        class={screen === m.id ? "gateway-item active" : "gateway-item"}
                        aria-current={screen === m.id ? "page" : undefined}
                        onClick={() => go(m.id)}
                        title={railed ? `${m.label}${m.access ? ` (Alt+${m.access.toUpperCase()})` : ""}` : undefined}
                      >
                        {railed ? (
                          <span class="gateway-icon small">{m.label.slice(0, 2)}</span>
                        ) : (
                          <>
                            <span>{withAccessKey(m.label, m.access)}</span>
                            {m.parked && <span class="gateway-tag">parked</span>}
                          </>
                        )}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            );
          })}
          {!railed && <p class="gateway-help">Ctrl+1–4 switch section · Alt+letter jumps to a page</p>}
        </nav>

        {/*
          Switching screen remounts the view, so each screen focuses its first
          control on mount to keep the keyboard flow going.
        */}
        <main class={screen === "settings" ? "content content-fill" : "content"}>
          {screen === "home" && (
            <HomeView
              nav={{
                daybook: openDaybook,
                statements: () => go("statements"),
                phone: openPhone,
                push: () => go("vouchers"),
                trades: openTradeReview,
                corporateActions: () => go("corporateActions"),
                importStatement: () => go("import"),
                importTrades: () => go("trades"),
              }}
            />
          )}
          {screen === "import" && (
            <BankImportPage onDone={(hashes) => openDaybook(hashes.map(statementClause))} onOpenStatements={() => go("statements")} />
          )}
          {screen === "statements" && <StatementsView onOpenEntries={(hash) => openImportedStatement(hash)} onImport={() => go("import")} />}
          {screen === "phoneTxns" && (
            <PhoneTransactionsView
              key={phoneTab.n}
              initialTab={phoneTab.tab}
              onOpenSettings={() => goSettings("devices")}
              onOpenDaybook={openDaybook}
            />
          )}
          {screen === "passbook" && <PassbookEntryView onSaved={openImportedStatement} />}
          {screen === "splitwise" && <SplitwiseImportView onSaved={openImportedStatement} />}
          {screen === "bankClassify" && (
            <ClassifyBankView key={daybookOpen?.n ?? 0} initialItems={daybookOpen?.items} />
          )}
          {screen === "vouchers" && <VouchersView onOpenDaybook={openDaybook} onOpenStatements={() => go("statements")} />}
          {screen === "trades" && (
            <TradeImportView
              onImported={openImportedTrades}
              onOpenCorporateActions={() => go("corporateActions")}
              onOpenManualEntry={() => go("manualTrades")}
            />
          )}
          {screen === "manualTrades" && (
            <ManualTradeEntryView onOpenClassify={() => go("tradeClassify")} onOpenPush={() => go("tradeVouchers")} />
          )}
          {screen === "tradeClassify" && (
            <TradeClassifyView key={tradeClassifyOpen?.n ?? 0} initialItems={tradeClassifyOpen?.items} />
          )}
          {screen === "corporateActions" && <CorporateActionsView onOpenPush={() => go("tradeVouchers")} />}
          {screen === "tradeVouchers" && <TradeVouchersView />}
          {screen === "reports" && <ReportsView onOpenDaybook={openDaybook} />}
          {screen === "audit" && <AuditView />}
          {screen === "settings" && <SettingsView section={settingsSection} onSection={setSettingsSection} onOpenPhoneTxns={openPhone} />}
        </main>
      </div>

      <footer class="fkey-bar">
        {current.hint && <span class="status-hint">{current.hint}</span>}
        <span class="fkey-spacer" />
        <span class="statusbar">Alt+H home · Alt+L lock</span>
      </footer>
    </div>
  );
}
