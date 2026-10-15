import { render } from "preact";
import { App } from "./app";
import { DialogProvider } from "./components/dialogs";
import { SourceWindow } from "./features/trades/SourceWindow";
import "./style.css";

// A popped-out source-document window loads this same bundle with a query.
const params = new URLSearchParams(window.location.search);
const sourceGroup = params.get("view") === "source" ? Number(params.get("group")) : NaN;

render(
  Number.isFinite(sourceGroup) ? (
    <SourceWindow groupId={sourceGroup} title={params.get("title") ?? "Source document"} />
  ) : (
    <DialogProvider>
      <App />
    </DialogProvider>
  ),
  document.getElementById("root")!
);
