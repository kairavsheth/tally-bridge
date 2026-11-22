import "./settings.css";
import { useState } from "preact/hooks";
import { open, save } from "@tauri-apps/plugin-dialog";
import { deleteAllData, exportBackup, restoreBackup } from "../../lib/ipc";
import type { RestoreResult } from "../../lib/types";
import { useDialogs } from "../../components/dialogs";
import { formatDateTime } from "../../lib/format";

/** What the user types to delete everything (checked again by the backend). */
export const DELETE_PHRASE = "DELETE ALL DATA";
const BACKUP_FILTERS = [{ name: "Tally Bridge backup", extensions: ["tbbackup"] }];

function fileSize(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function todayStamp(): string {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/** Settings › Data › Back up & recover. */
export function BackupRecoverSection() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState<string | null>(null);

  const backup = async () => {
    setError(null);
    setSaved(null);
    const path = await save({
      title: "Save a Tally Bridge backup",
      defaultPath: `tally-bridge-${todayStamp()}.tbbackup`,
      filters: BACKUP_FILTERS,
    });
    if (!path) return;
    setBusy(true);
    try {
      const r = await exportBackup(path);
      setSaved(`Saved ${fileSize(r.sizeBytes)} to ${r.path}`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <h4>Back up</h4>
      <p class="placeholder small">
        Saves everything (the encrypted database and its key vault) into one <code>.tbbackup</code> file. The
        file stays encrypted: it opens only with your <strong>recovery code</strong>, so keep the two apart —
        e.g. the backup on a USB drive or cloud folder, the code on paper.
      </p>
      <div class="btn-row">
        <button class="primary" disabled={busy} onClick={backup} autofocus>
          {busy ? "Saving…" : "Save a backup…"}
        </button>
      </div>
      {saved && <p class="small">{saved}</p>}
      {error && <p class="error">{error}</p>}

      <h4>Recover data (using the recovery code)</h4>
      <p class="placeholder small">
        Replace the data on this computer with a backup — after a reinstall, on a new computer, or to go back
        to an earlier backup. You need the recovery code that was shown when the backup's data was first set
        up. The current data is kept aside (still encrypted) in the app's data folder, not deleted.
      </p>
      {/* Reload so every screen and monitor starts over on the restored data. */}
      <RestoreForm hasData onRestored={() => window.location.reload()} />
    </>
  );
}

/**
 * Pick a backup, type its recovery code, restore. Shared by Settings and the
 * lock / first-run screens. `hasData` = this computer already has a vault, so
 * the restore replaces it (red confirm).
 */
export function RestoreForm(props: {
  hasData: boolean;
  onRestored: (r: RestoreResult) => void;
  autoFocus?: boolean;
}) {
  const dialogs = useDialogs();
  const [path, setPath] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const pick = async () => {
    setError(null);
    const p = await open({ multiple: false, title: "Choose a Tally Bridge backup", filters: BACKUP_FILTERS });
    if (typeof p === "string") setPath(p);
  };

  const restore = async () => {
    if (!path || !code.trim()) return;
    if (props.hasData) {
      const ok = await dialogs.confirm({
        title: "Replace the data on this computer?",
        message:
          "Everything currently in Tally Bridge on this computer is replaced by the backup. Work done since the backup was made is not in it. The current data is moved aside (encrypted), not deleted.",
        confirmLabel: "Replace with backup",
        danger: true,
      });
      if (!ok) return;
    }
    setBusy(true);
    setError(null);
    try {
      const r = await restoreBackup({ path, recoveryCode: code, replaceExisting: props.hasData });
      const notes = [`Restored the backup made ${formatDateTime(r.backupCreatedAt)}.`];
      if (r.deviceKeyRebound) notes.push("This computer can now unlock it without the recovery code.");
      if (r.phonesNeedPairing) notes.push("Pair your phones again (Settings › Mobile devices).");
      if (r.previousData) notes.push(`The previous data was kept in ${r.previousData}.`);
      await dialogs.confirm({ title: "Data recovered", message: notes.join(" "), confirmLabel: "OK", alert: true });
      props.onRestored(r);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      class="settings-form restore-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) restore();
      }}
    >
      <div class="btn-row">
        <button type="button" disabled={busy} onClick={pick} autofocus={props.autoFocus}>
          {path ? "Choose another file…" : "Choose backup file…"}
        </button>
        {path && <span class="small restore-path" title={path}>{path}</span>}
      </div>
      <input
        class="text-input"
        type="text"
        spellcheck={false}
        autocomplete="off"
        placeholder="Recovery code: XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX"
        value={code}
        onInput={(e) => setCode((e.target as HTMLInputElement).value)}
      />
      <button class={props.hasData ? "primary danger" : "primary"} type="submit" disabled={busy || !path || !code.trim()}>
        {busy ? "Recovering…" : "Recover data"}
      </button>
      {error && <p class="error">{error}</p>}
    </form>
  );
}

/** Settings › Data › Delete all data. */
export function DeleteAllDataSection(props: { onBackup?: () => void }) {
  const dialogs = useDialogs();
  const [typed, setTyped] = useState("");
  const [understood, setUnderstood] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const armed = understood && typed.trim() === DELETE_PHRASE;

  const wipe = async () => {
    if (!armed) return;
    const ok = await dialogs.confirm({
      title: "Delete all data permanently?",
      message:
        "This is the last step. Every statement, entry, trade, setting, paired phone and key on this computer is erased, and Tally Bridge starts over at first-run setup. This cannot be undone. (Nothing in Tally itself is touched.)",
      confirmLabel: "Delete everything",
      cancelLabel: "Keep my data",
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      await deleteAllData(typed);
      // Start the whole frontend over: the app opens on first-run setup.
      window.location.reload();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };

  return (
    <>
      <p class="warning">
        Permanently erases <strong>all</strong> Tally Bridge data on this computer: imported statements and
        entries, classifications and what the classifier learned, trades and corporate actions, settings, paired
        phones (they must be paired again), and the security keys and recovery code. Vouchers already pushed to
        Tally stay in Tally.
      </p>
      <p class="placeholder small">
        Without a backup this cannot be undone.{" "}
        {props.onBackup && (
          <button type="button" class="link-btn" onClick={props.onBackup}>
            Save a backup first
          </button>
        )}
      </p>
      <div class="settings-form">
        <label class="small">
          <input
            type="checkbox"
            checked={understood}
            autofocus
            onInput={(e) => setUnderstood((e.target as HTMLInputElement).checked)}
          />{" "}
          I understand all data on this computer will be erased
        </label>
        <label class="small" for="delete-phrase">
          Type <code>{DELETE_PHRASE}</code> to confirm
        </label>
        <input
          id="delete-phrase"
          class="text-input"
          type="text"
          spellcheck={false}
          autocomplete="off"
          placeholder={DELETE_PHRASE}
          value={typed}
          onInput={(e) => setTyped((e.target as HTMLInputElement).value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              wipe();
            }
          }}
        />
        <button class="primary danger" disabled={busy || !armed} onClick={wipe}>
          {busy ? "Deleting…" : "Delete all data"}
        </button>
      </div>
      {error && <p class="error">{error}</p>}
    </>
  );
}
