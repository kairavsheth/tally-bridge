import { useDialogs } from "../../components/dialogs";
import { formatDate, formatDateTime } from "../../lib/format";
import { sourcesDismiss } from "../../lib/ipc";
import type { SourcesQueueItem } from "../../lib/types";

/** The masked tail of an account number as printed ("····2210"). */
const tail = (entity: string | null) => {
  const d = (entity ?? "").replace(/\D/g, "");
  return d ? `····${d.slice(-4)}` : "account";
};

/**
 * Import statement's queue of mailed statements: what Sources read from the
 * mail and this PC collected (Settings › Mailed statements). Each account is
 * reviewed exactly like a file picked by hand; a statement leaves the queue
 * once every account is saved, or when it is dismissed with a reason.
 */
export function MailedQueue({
  items,
  current,
  onReview,
  onChanged,
}: {
  items: SourcesQueueItem[];
  /** The account under review ("id#part"). */
  current: string | null;
  onReview: (item: SourcesQueueItem, part: number) => void;
  onChanged: () => void;
}) {
  const dialogs = useDialogs();
  const dismiss = async (item: SourcesQueueItem) => {
    const reason = await dialogs.prompt({
      title: "Dismiss mailed statement",
      message: `${item.fileName} leaves the queue (it stays in Tally Bridge). Why?`,
      placeholder: "e.g. imported from the bank's export instead",
      required: true,
    });
    if (reason === null) return;
    try {
      await sourcesDismiss(item.id, reason);
    } finally {
      onChanged();
    }
  };

  if (!items.length) return null;
  return (
    <section class="mailed-queue" aria-label="Mailed statements">
      <h3 class="mailed-title">
        Mailed statements <span class="pill pill-soft">{items.length}</span>
        <button class="link-btn" onClick={onChanged} title="Read the queue again">
          ↻
        </button>
      </h3>
      <p class="hints">
        The company is picked from the account number. When that doesn't settle it, the company of the person whose
        mailbox it came to is suggested — check it for a statement mailed to someone else.
      </p>
      {items.map((it) => (
        <div key={it.id} class="mailed-item">
          <div class="mailed-head">
            <span class="mailed-file" title={it.subject}>
              {it.fileName}
            </span>
            <span class="hints">
              {formatDateTime(it.mailedAt)}
              {it.memberName ? ` · ${it.memberName}'s mail` : ""}
              {it.from ? ` · ${it.from}` : ""}
            </span>
            {it.status === "locked" && (
              <span class="pill pill-soft" title="No saved password opens it yet; it comes again once one does">
                Waiting for its password
              </span>
            )}
            {it.status === "unreadable" && <span class="pill pill-dup">Doesn't add up</span>}
            <button class="link-btn" onClick={() => void dismiss(it)}>
              Dismiss…
            </button>
          </div>
          {it.problems.length > 0 && <p class="hints mailed-problems">{it.problems.join(" · ")}</p>}
          {it.readingError && <p class="error">{it.readingError}</p>}
          {it.status !== "locked" && !it.parts.length && !it.readingError && (
            <p class="hints">Sources couldn't read this statement: import the bank's export by hand, then dismiss this.</p>
          )}
          {it.parts.map((p) => {
            const key = `${it.id}#${p.part}`;
            return (
              <div key={key} class={`file-card ${current === key ? "current" : p.imported ? "saved" : ""}`}>
                <span class="file-card-name">
                  {tail(p.entity)} · {p.rows} row{p.rows === 1 ? "" : "s"}
                  {p.periodFrom ? ` · ${formatDate(p.periodFrom)} – ${formatDate(p.periodTo)}` : ""}
                </span>
                {p.imported ? (
                  <span class="pill pill-contra">Saved</span>
                ) : current === key ? (
                  <span class="pill pill-fund">Reviewing</span>
                ) : (
                  <button class="link-btn" onClick={() => onReview(it, p.part)}>
                    Review
                  </button>
                )}
              </div>
            );
          })}
        </div>
      ))}
    </section>
  );
}
