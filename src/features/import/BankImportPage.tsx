import { useEffect, useState } from "preact/hooks";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { PageHeader } from "../../components/PageHeader";
import { ImportView } from "./ImportView";
import { MailedQueue } from "./MailedQueue";
import { sourcesStatementQueue } from "../../lib/ipc";
import type { SourcesQueueItem } from "../../lib/types";

/**
 * Bank › Import statement. (The expense-report import was removed: expenses
 * now come from the paired Kharcha phones.)
 *
 * Several files at once — picked together or dropped on the window — form a
 * queue: each file gets its own card and goes through the usual preview /
 * save one after another (each needs its own account check and balance
 * reconciliation). Once the queue is done the Daybook opens filtered to every
 * statement saved.
 */
const EXTENSIONS = ["csv", "txt", "tsv", "xls", "xlsx", "ods"];

type QueueState = "waiting" | "current" | "saved" | "skipped";
interface QueueItem {
  path: string;
  state: QueueState;
  hash?: string;
}

const baseName = (p: string) => p.split(/[\\/]/).pop() ?? p;

export function BankImportPage({
  onDone,
  onOpenStatements,
}: {
  /** The saved statements' file hashes (Daybook opens filtered to them). */
  onDone: (fileHashes: string[]) => void;
  onOpenStatements?: () => void;
}) {
  const [queue, setQueue] = useState<QueueItem[]>([]);
  const [single, setSingle] = useState<string | null>(null);
  const [over, setOver] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  // Mailed statements (Sources): the queue, the account under review, and
  // what was saved from it this visit (opened in the Daybook together).
  const [mailedItems, setMailedItems] = useState<SourcesQueueItem[]>([]);
  const [mailed, setMailed] = useState<{ id: string; part: number; label: string } | null>(null);
  const [mailedSaved, setMailedSaved] = useState<string[]>([]);
  const loadMailed = () =>
    sourcesStatementQueue()
      .then(setMailedItems)
      .catch(() => setMailedItems([]));
  useEffect(() => {
    void loadMailed();
  }, []);
  const reviewMailed = (it: SourcesQueueItem, part: number) => {
    setQueue([]);
    setSingle(null);
    const p = it.parts.find((x) => x.part === part);
    const tail = (p?.entity ?? "").replace(/\D/g, "").slice(-4);
    setMailed({ id: it.id, part, label: it.parts.length > 1 && tail ? `${it.fileName} · ····${tail}` : it.fileName });
  };

  const enqueue = (paths: string[]) => {
    const ok = paths.filter((p) => EXTENSIONS.includes(p.split(".").pop()?.toLowerCase() ?? ""));
    const dropped = paths.length - ok.length;
    setNote(dropped ? `${dropped} file${dropped === 1 ? "" : "s"} skipped — not a statement export (${EXTENSIONS.join(" / ")}).` : null);
    if (!ok.length) return;
    setMailed(null);
    if (ok.length === 1 && !queue.some((q) => q.state === "waiting" || q.state === "current")) {
      setQueue([]);
      setSingle(ok[0]);
      return;
    }
    setSingle(null);
    setQueue((q) => {
      const known = new Set(q.map((x) => x.path));
      const fresh = ok.filter((p) => !known.has(p)).map((path) => ({ path, state: "waiting" as QueueState }));
      const next = [...q, ...fresh];
      if (!next.some((x) => x.state === "current")) {
        const i = next.findIndex((x) => x.state === "waiting");
        if (i >= 0) next[i] = { ...next[i], state: "current" };
      }
      return next;
    });
  };

  // Files dropped anywhere on the window (Tauri hands over real paths).
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let live = true;
    try {
      getCurrentWebview()
        .onDragDropEvent((ev) => {
          const p = ev.payload;
          if (p.type === "over" || p.type === "enter") setOver(true);
          else if (p.type === "leave") setOver(false);
          else if (p.type === "drop") {
            setOver(false);
            enqueue(p.paths);
          }
        })
        .then((u) => (live ? (unlisten = u) : u()))
        .catch(() => {});
    } catch {
      /* not running inside Tauri (browser preview) */
    }
    return () => {
      live = false;
      unlisten?.();
    };
  }, [queue]);

  const current = queue.find((q) => q.state === "current") ?? null;

  /** Mark the current file and move to the next one; finish when none is left. */
  const advance = (state: "saved" | "skipped", hash?: string) => {
    const next = queue.map((q) => (q.state === "current" ? { ...q, state, hash } : q));
    const i = next.findIndex((q) => q.state === "waiting");
    if (i >= 0) {
      next[i] = { ...next[i], state: "current" };
      setQueue(next);
      return;
    }
    setQueue(next);
    const hashes = next.filter((q) => q.state === "saved" && q.hash).map((q) => q.hash!);
    if (hashes.length) onDone(hashes);
  };

  const savedHashes = queue.filter((q) => q.state === "saved" && q.hash).map((q) => q.hash!);

  return (
    <div class={over ? "page drop-over" : "page"}>
      <PageHeader
        title="Import statement"
        subtitle="Pick or drop one or more bank exports (csv / txt / xls / xlsx); each file's account is suggested from its number."
      >
        {onOpenStatements && (
          <button class="ghost" onClick={onOpenStatements} title="Every imported statement, its coverage, and voiding a wrong import">
            Statements…
          </button>
        )}
      </PageHeader>
      <MailedQueue
        items={mailedItems}
        current={mailed ? `${mailed.id}#${mailed.part}` : null}
        onReview={reviewMailed}
        onChanged={() => void loadMailed()}
      />
      {mailedSaved.length > 0 && (
        <p class="hints">
          {mailedSaved.length} mailed statement{mailedSaved.length === 1 ? "" : "s"} saved.{" "}
          <button class="link-btn" onClick={() => onDone(mailedSaved)}>
            Review {mailedSaved.length === 1 ? "it" : "them"} in the Daybook →
          </button>
        </p>
      )}
      {over && <div class="drop-hint">Drop the statement files to import them</div>}
      {note && <p class="hints">{note}</p>}
      {queue.length > 0 && (
        <div class="file-queue" aria-label="Files to import">
          {queue.map((q, i) => (
            <div key={q.path} class={`file-card ${q.state}`}>
              <span class="file-card-n">{i + 1}</span>
              <span class="file-card-name" title={q.path}>
                {baseName(q.path)}
              </span>
              <span class={`pill ${q.state === "saved" ? "pill-contra" : q.state === "current" ? "pill-fund" : q.state === "skipped" ? "pill-dup" : "pill-soft"}`}>
                {q.state === "current" ? "Reviewing" : q.state === "saved" ? "Saved" : q.state === "skipped" ? "Skipped" : "Waiting"}
              </span>
              {q.state === "current" && (
                <button class="link-btn" onClick={() => advance("skipped")} title="Leave this file for later">
                  Skip
                </button>
              )}
              {q.state === "waiting" && (
                <button class="link-btn" onClick={() => setQueue((all) => all.filter((x) => x.path !== q.path))} title="Remove from the queue">
                  ✕
                </button>
              )}
            </div>
          ))}
          {savedHashes.length > 0 && current && (
            <button class="link-btn" onClick={() => onDone(savedHashes)}>
              Stop here and review the {savedHashes.length} saved →
            </button>
          )}
        </div>
      )}
      {mailed && (
        <button class="link-btn" onClick={() => setMailed(null)} title="Leave this mailed statement in the queue">
          ← Leave it in the queue and pick a file instead
        </button>
      )}
      {mailed ? (
        <ImportView
          key={`mailed:${mailed.id}#${mailed.part}`}
          embedded
          mailed={mailed}
          onSaved={(h) => {
            setMailedSaved((s) => [...s, h]);
            setMailed(null);
            void loadMailed();
          }}
        />
      ) : current ? (
        <ImportView key={current.path} embedded path={current.path} onPickMany={enqueue} onSaved={(h) => advance("saved", h)} />
      ) : (
        <ImportView
          key={single ?? "blank"}
          embedded
          path={single}
          onPickMany={enqueue}
          onSaved={(h) => onDone([h])}
        />
      )}
    </div>
  );
}
