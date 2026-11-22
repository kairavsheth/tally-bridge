use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, State};

use crate::error::{Error, Result};
use crate::models::{
    AuthStatus, EnrollBackupArgs, EnrolledKeyInfo, SetupArgs, SetupResult, UnlockArgs,
};
use crate::state::AppState;
use crate::{auth, db};

const DB_FILE: &str = "tally-bridge.db";
const DEFAULT_PRIMARY_LABEL: &str = "Primary passkey";
const DEFAULT_BACKUP_LABEL: &str = "Backup USB key";

pub(crate) fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| Error::Auth(format!("no app data dir: {e}")))?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Native handle of the main window, for parenting the OS passkey dialog
/// (Windows). `None` elsewhere or if the window is gone.
fn parent_window(app: &AppHandle) -> Option<isize> {
    #[cfg(windows)]
    {
        app.webview_windows()
            .values()
            .next()
            .and_then(|w| w.hwnd().ok())
            .map(|h| h.0 as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        None
    }
}

fn status_for(dir: &Path, unlocked: bool) -> Result<AuthStatus> {
    let keys = auth::list_keys(dir)?
        .into_iter()
        .map(|k| EnrolledKeyInfo {
            id: k.id,
            label: k.label,
            kind: k.kind,
            role: k.role.as_str().to_string(),
            requires_pin: k.requires_pin,
            created_at: k.created_at,
        })
        .collect();
    Ok(AuthStatus {
        initialized: auth::is_initialized(dir),
        unlocked,
        dev_mode: auth::dev_mode(),
        platform_passkeys: auth::platform_passkeys_available(),
        fido_devices: auth::connected_fido_devices(),
        keys,
    })
}

/// FIDO2 ceremonies block for up to ~30s waiting for a touch; keep them
/// off the async worker threads.
async fn run_blocking<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| Error::Auth(format!("auth task failed: {e}")))?
}

fn label_or(label: Option<String>, default: &str) -> String {
    match label.map(|l| l.trim().to_string()) {
        Some(l) if !l.is_empty() => l,
        _ => default.to_string(),
    }
}

#[tauri::command]
pub async fn auth_status(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    let dir = data_dir(&app)?;
    let unlocked = state.db.lock().unwrap().is_some();
    status_for(&dir, unlocked)
}

/// Connected FIDO2 authenticators, for live "insert your key" hints.
#[tauri::command]
pub async fn list_fido_devices() -> Result<Vec<String>> {
    run_blocking(|| Ok(auth::connected_fido_devices())).await
}

/// First-run setup: enroll the connected security key as the primary
/// passkey, generate the recovery code, create the encrypted database,
/// and leave the app unlocked.
#[tauri::command]
pub async fn setup_database(
    app: AppHandle,
    state: State<'_, AppState>,
    args: Option<SetupArgs>,
) -> Result<SetupResult> {
    let dir = data_dir(&app)?;
    if auth::is_initialized(&dir) {
        return Err(Error::Auth("already set up — unlock instead".into()));
    }
    let args = args.unwrap_or_default();
    let label = label_or(args.label, DEFAULT_PRIMARY_LABEL);

    let parent = parent_window(&app);
    let outcome = {
        let dir = dir.clone();
        run_blocking(move || auth::initialize(&dir, &label, args.pin.as_deref(), parent)).await?
    };

    let conn = db::open_encrypted(&dir.join(DB_FILE), &outcome.master)?;
    crate::sync::install_connection(&state.db, &state.sync, &dir, conn);
    *state.master.lock().unwrap() = Some(outcome.master);
    super::tally::apply_tally_endpoint(state.inner())?;

    Ok(SetupResult { status: status_for(&dir, true)?, recovery_code: outcome.recovery_code })
}

/// Run the unlock ceremony (security key by default, recovery code when
/// provided) and open the database connection.
#[tauri::command]
pub async fn unlock_database(
    app: AppHandle,
    state: State<'_, AppState>,
    args: Option<UnlockArgs>,
) -> Result<AuthStatus> {
    let dir = data_dir(&app)?;
    if state.db.lock().unwrap().is_some() {
        return status_for(&dir, true);
    }
    if !auth::is_initialized(&dir) {
        return Err(Error::Auth("not set up yet — create the vault first".into()));
    }
    let args = args.unwrap_or_default();
    let opts = auth::UnlockOptions { pin: args.pin, recovery_code: args.recovery_code };

    let parent = parent_window(&app);
    let master = {
        let dir = dir.clone();
        run_blocking(move || auth::unlock(&dir, &opts, parent)).await?
    };

    let conn = db::open_encrypted(&dir.join(DB_FILE), &master)?;
    // Rewrites the sync allowlist and replays anything spooled while locked.
    crate::sync::install_connection(&state.db, &state.sync, &dir, conn);
    *state.master.lock().unwrap() = Some(master);
    super::tally::apply_tally_endpoint(state.inner())?;
    status_for(&dir, true)
}

/// Close the database connection and drop the key material.
#[tauri::command]
pub async fn lock_database(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    *state.db.lock().unwrap() = None;
    *state.master.lock().unwrap() = None;
    let dir = data_dir(&app)?;
    status_for(&dir, false)
}

/// Enroll the connected security key as a backup. Only available while
/// unlocked: wrapping a new copy of the master key needs the key itself.
#[tauri::command]
pub async fn enroll_backup_key(
    app: AppHandle,
    state: State<'_, AppState>,
    args: Option<EnrollBackupArgs>,
) -> Result<AuthStatus> {
    let dir = data_dir(&app)?;
    let master = state
        .master
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| Error::Auth("unlock the database before enrolling a backup key".into()))?;
    let args = args.unwrap_or_default();
    let label = label_or(args.label, DEFAULT_BACKUP_LABEL);

    let parent = parent_window(&app);
    {
        let dir = dir.clone();
        run_blocking(move || {
            auth::enroll_backup(&dir, &master, &label, args.pin.as_deref(), parent)
        })
        .await?;
    }
    status_for(&dir, true)
}

/// Remove an enrolled key (never the recovery code or the last security
/// key). Only available while unlocked.
#[tauri::command]
pub async fn remove_enrolled_key(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<AuthStatus> {
    if state.db.lock().unwrap().is_none() {
        return Err(Error::Auth("unlock the database before managing keys".into()));
    }
    let dir = data_dir(&app)?;
    auth::remove_key(&dir, &id)?;
    status_for(&dir, true)
}
