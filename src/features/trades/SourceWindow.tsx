// Root of a popped-out source-document window (`index.html?view=source&group=N`,
// opened from Classify Trades). It shares the backend, so it needs the database
// unlocked in the main window.
import { useEffect } from "preact/hooks";
import { TradeSourcePanel } from "./TradeSourcePanel";

export function SourceWindow({ groupId, title }: { groupId: number; title: string }) {
  useEffect(() => {
    document.title = title;
  }, [title]);
  return (
    <div class="source-window">
      <TradeSourcePanel groupId={groupId} />
    </div>
  );
}

/** Open a group's source document in its own window. */
export async function popOutSource(groupId: number, fileName: string) {
  const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
  const title = `Source — ${fileName}`;
  const url = `index.html?view=source&group=${groupId}&title=${encodeURIComponent(title)}`;
  const w = new WebviewWindow(`source-${groupId}-${Date.now()}`, { url, title, width: 900, height: 1000 });
  return new Promise<void>((resolve, reject) => {
    w.once("tauri://created", () => resolve());
    w.once("tauri://error", (e) => reject(new Error(String((e as { payload?: unknown }).payload ?? "could not open window"))));
  });
}
