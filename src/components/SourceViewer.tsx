// Renders an original source document (kept, encrypted, in the DB) inside the
// app: PDFs in the webview's built-in viewer via a blob URL; XML/CSV/text as
// preformatted text. Reusable by any review screen — the caller supplies the
// loader. Nothing is fetched until the component mounts (callers render it
// only when its collapsible section is expanded).
import { useEffect, useState } from "preact/hooks";

export interface SourceDoc {
  bytes: ArrayBuffer;
  /** Lowercase extension: pdf | xml | csv | xlsx | … */
  ext: string;
  fileName: string;
}

const TEXT_EXTS = new Set(["xml", "csv", "txt", "md", "tsv", "json"]);

export function SourceViewer({ load }: { load: () => Promise<SourceDoc> }) {
  const [doc, setDoc] = useState<SourceDoc | null>(null);
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    let made: string | null = null;
    setDoc(null);
    setUrl(null);
    setError(null);
    load()
      .then((d) => {
        if (cancelled) return;
        setDoc(d);
        if (d.ext === "pdf") {
          made = URL.createObjectURL(new Blob([d.bytes], { type: "application/pdf" }));
          setUrl(made);
        }
      })
      .catch((e) => !cancelled && setError(String(e)));
    return () => {
      cancelled = true;
      if (made) URL.revokeObjectURL(made);
    };
  }, [load]);

  if (error) return <p class="error">{error}</p>;
  if (!doc) return <p class="hints">Loading document…</p>;
  if (doc.ext === "pdf" && url) {
    return <iframe class="source-frame" src={url} title={doc.fileName} />;
  }
  if (TEXT_EXTS.has(doc.ext)) {
    const text = new TextDecoder("utf-8").decode(doc.bytes);
    return <pre class="source-text">{text}</pre>;
  }
  return (
    <p class="hints">
      {doc.fileName} is a .{doc.ext} workbook ({Math.round(doc.bytes.byteLength / 1024)} KB) — it
      can't be previewed in the app; its parsed rows are shown above.
    </p>
  );
}
