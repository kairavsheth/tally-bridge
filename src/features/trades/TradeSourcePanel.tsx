// The original document behind a trade group, or a way to attach it for older
// imports (must be byte-identical to the imported file). Used in the Classify
// Trades source column and in its pop-out window.
import { useCallback, useEffect, useState } from "preact/hooks";
import { open } from "@tauri-apps/plugin-dialog";
import { SourceViewer, type SourceDoc } from "../../components/SourceViewer";
import { attachTradeSource, tradeSource, tradeSourceInfo } from "../../lib/ipc";
import type { TradeSourceInfo } from "../../lib/types";

export function TradeSourcePanel({ groupId }: { groupId: number }) {
  const [info, setInfo] = useState<TradeSourceInfo | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setInfo(null);
    setError(null);
    tradeSourceInfo(groupId).then(setInfo).catch((e) => setError(String(e)));
  }, [groupId]);

  const load = useCallback(async (): Promise<SourceDoc> => {
    const bytes = await tradeSource(groupId);
    return { bytes, ext: info?.fileExt ?? "", fileName: info?.fileName ?? "" };
  }, [groupId, info?.fileExt, info?.fileName]);

  const attach = async () => {
    const picked = await open({ multiple: false, title: `Locate ${info?.fileName ?? "the original file"}` });
    if (typeof picked !== "string") return;
    try {
      setInfo(await attachTradeSource(groupId, picked));
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  if (error) return <p class="error">{error}</p>;
  if (!info) return <p class="hints">Loading…</p>;
  if (!info.available) {
    return (
      <div class="source-missing">
        <span class="hints">
          The original of {info.fileName} wasn't kept (imported before documents were stored).
        </span>
        <button onClick={attach}>Attach the file…</button>
      </div>
    );
  }
  return <SourceViewer load={load} />;
}
