import { useDialogs } from "../../components/dialogs";
import { formatDateTime } from "../../lib/format";
import { sourcesDismiss } from "../../lib/ipc";
import type { SourcesContractItem } from "../../lib/types";

/**
 * Import trades' queue of mailed contract notes (Settings › Mailed
 * statements). A previewed note goes through exactly the checks of a file
 * picked by hand; it leaves the queue once imported (here or by hand), comes
 * back if its trades are deleted, and can be dismissed with a reason.
 */
export function MailedContractNotes({
  items,
  onPreview,
  onChanged,
}: {
  items: SourcesContractItem[];
  onPreview: (ids: string[]) => void;
  onChanged: () => void;
}) {
  const dialogs = useDialogs();
  if (!items.length) return null;
  const ready = items.filter((it) => it.hasFile);
  const dismiss = async (item: SourcesContractItem) => {
    const reason = await dialogs.prompt({
      title: "Dismiss mailed contract note",
      message: `${item.fileName} leaves the queue (it stays in Tally Bridge). Why?`,
      placeholder: "e.g. not a contract note, or imported from the broker's export",
      required: true,
    });
    if (reason === null) return;
    try {
      await sourcesDismiss(item.id, reason);
    } finally {
      onChanged();
    }
  };
  return (
    <section class="mailed-queue" aria-label="Mailed contract notes">
      <h3 class="mailed-title">
        Mailed contract notes <span class="pill pill-soft">{items.length}</span>
        {ready.length > 1 && (
          <button class="link-btn" onClick={() => onPreview(ready.map((it) => it.id))}>
            Preview all {ready.length}
          </button>
        )}
        <button class="link-btn" onClick={onChanged} title="Read the queue again">
          ↻
        </button>
      </h3>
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
            {it.status !== "locked" && !it.hasFile && (
              <span class="pill pill-soft" title={it.fileError ?? undefined}>
                Not downloaded yet
              </span>
            )}
            {it.hasFile && (
              <button class="link-btn" onClick={() => onPreview([it.id])}>
                Preview
              </button>
            )}
            <button class="link-btn" onClick={() => void dismiss(it)}>
              Dismiss…
            </button>
          </div>
          {it.problems.length > 0 && <p class="hints mailed-problems">{it.problems.join(" · ")}</p>}
          {it.fileError && <p class="hints">{it.fileError} — tried again at the next collection.</p>}
        </div>
      ))}
    </section>
  );
}
