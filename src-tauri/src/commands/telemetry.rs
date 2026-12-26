//! Settings › Usage statistics (see `crate::telemetry`).

use serde::Serialize;
use tauri::State;

use crate::db::store;
use crate::error::{Error, Result};
use crate::state::AppState;
use crate::telemetry;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryStatus {
    /// The user's switch (default on).
    pub enabled: bool,
    /// A PostHog key exists (from the Sources link or this build). Without one
    /// nothing is ever sent, whatever the switch says.
    pub key_configured: bool,
    /// real | test
    pub build: &'static str,
}

#[tauri::command]
pub async fn telemetry_status(state: State<'_, AppState>) -> Result<TelemetryStatus> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    let s = telemetry::read_settings(conn)?;
    Ok(TelemetryStatus {
        enabled: s.enabled.unwrap_or(true),
        key_configured: telemetry::key_configured(&s),
        build: telemetry::build_kind(),
    })
}

#[tauri::command]
pub async fn set_telemetry_enabled(state: State<'_, AppState>, enabled: bool) -> Result<TelemetryStatus> {
    {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
        store::set_setting(conn, telemetry::ENABLED_KEY, if enabled { "true" } else { "false" })?;
        telemetry::configure(conn);
    }
    telemetry_status(state).await
}
