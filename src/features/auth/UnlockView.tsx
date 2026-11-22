import { useEffect, useState } from "preact/hooks";
import {
  enrollBackupKey,
  listFidoDevices,
  setupDatabase,
  unlockDatabase,
} from "../../lib/ipc";
import type { AuthStatus, SetupResult } from "../../lib/types";
import { RestoreForm } from "../settings/DataSection";

/** Lock-screen card: recover the data from a backup file + its recovery code. */
function RestoreCard(props: {
  hasData: boolean;
  onAuthChanged: (status: AuthStatus) => void;
  onBack: () => void;
}) {
  return (
    <div class="lock-screen">
      <div class="lock-card">
        <h1>Tally Bridge</h1>
        <p>Recover data from a backup</p>
        <p class="small">
          Choose the <code>.tbbackup</code> file and type the recovery code of the data it holds.
          {props.hasData
            ? " The data now on this computer is replaced (kept aside, encrypted)."
            : ""}
        </p>
        <RestoreForm hasData={props.hasData} autoFocus onRestored={(r) => props.onAuthChanged(r.status)} />
        <button type="button" class="link-btn small" onClick={props.onBack}>
          Back
        </button>
      </div>
    </div>
  );
}

export function UnlockView(props: {
  status: AuthStatus;
  onAuthChanged: (status: AuthStatus) => void;
}) {
  return props.status.initialized ? (
    <UnlockScreen status={props.status} onAuthChanged={props.onAuthChanged} />
  ) : (
    <SetupWizard status={props.status} onAuthChanged={props.onAuthChanged} />
  );
}

/** Poll for connected security keys so the screen reacts to plug/unplug. */
function useFidoDevices(initial: string[]) {
  const [devices, setDevices] = useState(initial);
  useEffect(() => {
    let alive = true;
    const tick = () =>
      listFidoDevices()
        .then((d) => alive && setDevices(d))
        .catch(() => {});
    tick();
    const timer = setInterval(tick, 2000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, []);
  return devices;
}

function DeviceStatus(props: { devices: string[] }) {
  return props.devices.length > 0 ? (
    <p class="device-status ok small">Security key detected: {props.devices.join(", ")}</p>
  ) : (
    <p class="device-status small">Insert your security key…</p>
  );
}

// --- Unlock (vault exists) ---------------------------------------------------

function UnlockScreen(props: {
  status: AuthStatus;
  onAuthChanged: (status: AuthStatus) => void;
}) {
  const { status, onAuthChanged } = props;
  const devices = useFidoDevices(status.fidoDevices);
  const [pin, setPin] = useState("");
  const [useRecovery, setUseRecovery] = useState(false);
  const [recoveryCode, setRecoveryCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [restoring, setRestoring] = useState(false);

  const hasFidoKey = status.keys.some((k) => k.kind === "fido2");
  const hasPasskey = status.keys.some((k) => k.kind === "webauthn");
  const needsPin = status.keys.some((k) => k.kind === "fido2" && k.requiresPin);

  const unlock = async () => {
    setBusy(true);
    setError(null);
    try {
      const args = useRecovery
        ? { recoveryCode }
        : pin
          ? { pin }
          : {};
      onAuthChanged(await unlockDatabase(args));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  if (restoring)
    return <RestoreCard hasData onAuthChanged={onAuthChanged} onBack={() => setRestoring(false)} />;

  return (
    <div class="lock-screen">
      <form
        class="lock-card"
        onSubmit={(e) => {
          e.preventDefault();
          if (!busy) unlock();
        }}
      >
        <h1>Tally Bridge</h1>
        <p>Your data is encrypted at rest. Unlock to continue.</p>

        {useRecovery ? (
          <input
            class="text-input"
            type="text"
            autofocus
            placeholder="XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX"
            value={recoveryCode}
            onInput={(e) => setRecoveryCode((e.target as HTMLInputElement).value)}
          />
        ) : (
          <>
            {hasFidoKey && <DeviceStatus devices={devices} />}
            {needsPin && (
              <input
                class="text-input"
                type="password"
                autofocus
                placeholder="Security key PIN"
                value={pin}
                onInput={(e) => setPin((e.target as HTMLInputElement).value)}
              />
            )}
          </>
        )}

        <button class="primary" type="submit" disabled={busy || (useRecovery && !recoveryCode)}>
          {busy ? "Unlocking…" : "Unlock"}
        </button>
        {busy && !useRecovery && hasPasskey && (
          <p class="small">Follow the Windows security prompt.</p>
        )}
        {busy && !useRecovery && !hasPasskey && hasFidoKey && (
          <p class="small">Touch your security key when it blinks.</p>
        )}
        {error && <p class="error">{error}</p>}

        {(hasFidoKey || hasPasskey) && (
          <button
            type="button"
            class="link-btn small"
            onClick={() => {
              setUseRecovery(!useRecovery);
              setError(null);
            }}
          >
            {useRecovery ? "Use a security key instead" : "Lost your keys? Use the recovery code"}
          </button>
        )}
        <button type="button" class="link-btn small" onClick={() => setRestoring(true)}>
          Recover from a backup file…
        </button>
        {status.devMode && (
          <p class="warning small">
            Dev mode: this vault may be protected by the insecure device-local secret.
          </p>
        )}
      </form>
    </div>
  );
}

// --- First-run setup wizard --------------------------------------------------

type SetupStep = "create" | "recovery" | "backup";

function SetupWizard(props: {
  status: AuthStatus;
  onAuthChanged: (status: AuthStatus) => void;
}) {
  const { status, onAuthChanged } = props;
  const devices = useFidoDevices(status.fidoDevices);
  const [step, setStep] = useState<SetupStep>("create");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [pin, setPin] = useState("");
  const [result, setResult] = useState<SetupResult | null>(null);
  const [codeSaved, setCodeSaved] = useState(false);
  const [backupPin, setBackupPin] = useState("");
  const [restoring, setRestoring] = useState(false);

  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const r = await setupDatabase(pin ? { pin } : {});
      setResult(r);
      setStep("recovery");
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const addBackup = async () => {
    setBusy(true);
    setError(null);
    try {
      // The DB is already unlocked; hand the freshest status to the app.
      onAuthChanged(await enrollBackupKey(backupPin ? { pin: backupPin } : {}));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const finish = () => {
    if (result) onAuthChanged(result.status);
  };

  if (restoring)
    return <RestoreCard hasData={false} onAuthChanged={onAuthChanged} onBack={() => setRestoring(false)} />;

  return (
    <div class="lock-screen">
      <div class="lock-card">
        <h1>Tally Bridge</h1>

        {step === "create" && (
          <>
            <p>
              First run: your data will live in an encrypted database on this
              device, protected by a passkey.
            </p>
            {status.devMode ? (
              <p class="warning small">
                Dev mode: the vault will be protected by an INSECURE
                device-local secret instead of a passkey.
              </p>
            ) : status.platformPasskeys ? (
              <p class="small">
                Windows will ask where to save the passkey — Windows Hello,
                a password manager, your phone, or a security key. You may
                be prompted twice: once to create it, once to verify.
              </p>
            ) : (
              <>
                <DeviceStatus devices={devices} />
                <input
                  class="text-input"
                  type="password"
                  placeholder="Security key PIN (if the key has one)"
                  value={pin}
                  onInput={(e) => setPin((e.target as HTMLInputElement).value)}
                />
              </>
            )}
            <button
              class="primary"
              disabled={
                busy ||
                (!status.devMode && !status.platformPasskeys && devices.length === 0)
              }
              onClick={create}
            >
              {busy ? "Waiting for the passkey…" : "Create passkey & database"}
            </button>
            {!busy && (
              <button type="button" class="link-btn small" onClick={() => setRestoring(true)}>
                Moving from another computer? Recover from a backup…
              </button>
            )}
            {busy && !status.devMode && (
              <p class="small">
                {status.platformPasskeys
                  ? "Follow the Windows security prompt."
                  : "Touch your security key when it blinks."}
              </p>
            )}
          </>
        )}

        {step === "recovery" && result && (
          <>
            <p>
              Write down this recovery code and keep it somewhere safe. It is
              the only way to open your data if both keys are lost, and it
              will never be shown again.
            </p>
            <code class="recovery-code">{result.recoveryCode}</code>
            <label class="small">
              <input
                type="checkbox"
                checked={codeSaved}
                onInput={(e) => setCodeSaved((e.target as HTMLInputElement).checked)}
              />{" "}
              I have written down the recovery code
            </label>
            <button class="primary" disabled={!codeSaved} onClick={() => setStep("backup")}>
              Continue
            </button>
          </>
        )}

        {step === "backup" && (
          <>
            {status.platformPasskeys ? (
              <p>
                Recommended: add a backup, e.g. a USB security key or a
                second passkey provider — pick a different one than the
                primary in the Windows dialog.
              </p>
            ) : (
              <>
                <p>
                  Recommended: enroll a backup USB security key. Remove the
                  primary key, insert the backup key, then continue.
                </p>
                <DeviceStatus devices={devices} />
                <input
                  class="text-input"
                  type="password"
                  placeholder="Backup key PIN (if it has one)"
                  value={backupPin}
                  onInput={(e) => setBackupPin((e.target as HTMLInputElement).value)}
                />
              </>
            )}
            <div class="btn-row">
              <button
                class="primary"
                disabled={busy || (!status.platformPasskeys && devices.length === 0)}
                onClick={addBackup}
              >
                {busy ? "Waiting for the passkey…" : "Add backup key"}
              </button>
              <button type="button" class="link-btn" disabled={busy} onClick={finish}>
                Skip for now
              </button>
            </div>
            {busy && (
              <p class="small">
                {status.platformPasskeys
                  ? "Follow the Windows security prompt."
                  : "Touch your security key when it blinks."}
              </p>
            )}
            <p class="small placeholder">
              You can add or replace keys later under Settings.
            </p>
          </>
        )}

        {error && <p class="error">{error}</p>}
      </div>
    </div>
  );
}
