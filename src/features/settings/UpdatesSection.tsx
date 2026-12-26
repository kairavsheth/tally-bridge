import { useState } from "preact/hooks";
import {
  autoCheckEnabled,
  checkForUpdate,
  installUpdate,
  IS_TEST_BUILD,
  setAutoCheck,
  useUpdater,
} from "../../lib/updater";
import { formatDate, formatDateTime } from "../../lib/format";
import { useDialogs } from "../../components/dialogs";

/** Settings › Updates: current version, check now, install, automatic checks. */
export function UpdatesSection() {
  const u = useUpdater();
  const { confirm } = useDialogs();
  const [auto, setAuto] = useState(autoCheckEnabled());

  const install = async () => {
    if (!u.update) return;
    const ok = await confirm({
      title: `Install Tally Bridge ${u.update.version}?`,
      message:
        "Tally Bridge will download the update, lock the database and restart on the new version. " +
        "Finish or save any open work first — you'll unlock again after the restart.",
      confirmLabel: "Install and restart",
    });
    if (ok) installUpdate();
  };

  if (IS_TEST_BUILD) {
    return (
      <p class="placeholder small">
        This is a <strong>test build</strong> of Tally Bridge ({u.current ?? "…"}). It keeps its own
        data, apart from the installed app, and never updates itself. Install a newer test build by
        hand.
      </p>
    );
  }

  return (
    <>
      <p class="placeholder small">
        You're on Tally Bridge <strong>{u.current ?? "…"}</strong>. Updates come from Tally Bridge's
        release page and are checked for a signature before they install; nothing is downloaded
        until you choose to install.
      </p>

      <div class="btn-row">
        <button autofocus disabled={u.checking || !!u.installing} onClick={() => checkForUpdate()}>
          {u.checking ? "Checking…" : "Check for updates"}
        </button>
        {u.update && (
          <button class="primary" disabled={!!u.installing} onClick={install}>
            Install {u.update.version} and restart
          </button>
        )}
      </div>

      {u.installing && (
        <p class="cache-note">
          {u.installing.stage === "installing"
            ? "Installing — Tally Bridge will restart…"
            : `Downloading… ${mb(u.installing.done)}${u.installing.total ? ` of ${mb(u.installing.total)}` : ""}`}
        </p>
      )}
      {!u.installing && u.update && (
        <div class="small">
          <strong>Version {u.update.version} is available</strong>
          {u.update.date && <> (released {formatDate(u.update.date.slice(0, 10))})</>}.
          {u.update.body && <pre class="small" style="white-space: pre-wrap">{u.update.body}</pre>}
        </div>
      )}
      {!u.update && !u.checking && u.lastChecked && !u.error && (
        <p class="cache-note">You're on the latest version (checked {formatDateTime(u.lastChecked.toISOString())}).</p>
      )}
      {u.error && <p class="error">{u.error}</p>}

      <label class="small">
        <input
          type="checkbox"
          checked={auto}
          onInput={(e) => {
            const on = (e.target as HTMLInputElement).checked;
            setAuto(on);
            setAutoCheck(on);
          }}
        />{" "}
        Check for updates automatically (shortly after start, then every 6 hours)
      </label>
    </>
  );
}

function mb(bytes: number): string {
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
