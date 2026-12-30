//! Settings › Mailed statements: the Sources link (see `crate::sources`).
//! The database lock is never held across a network call.

use serde::Serialize;
use tauri::State;

use crate::error::{Error, Result};
use crate::sources::{self, client, DocCounts, Link};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesStatus {
    pub paired: bool,
    pub url: Option<String>,
    pub label: Option<String>,
    pub paired_at: Option<i64>,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub counts: DocCounts,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesSync {
    /// Feed items received (new or changed).
    pub received: usize,
    pub status: SourcesStatus,
}

fn with_db<T>(state: &AppState, f: impl FnOnce(&rusqlite::Connection) -> Result<T>) -> Result<T> {
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked".into()))?;
    f(conn)
}

fn status_of(conn: &rusqlite::Connection) -> Result<SourcesStatus> {
    let link = sources::read_link(conn)?;
    Ok(SourcesStatus {
        paired: link.is_some(),
        url: link.as_ref().map(|l| l.url.clone()),
        label: link.as_ref().map(|l| l.label.clone()),
        paired_at: link.as_ref().map(|l| l.paired_at),
        last_sync_at: link.as_ref().and_then(|l| l.last_sync_at),
        last_error: link.as_ref().and_then(|l| l.last_error.clone()),
        counts: sources::counts(conn)?,
    })
}

#[tauri::command]
pub async fn sources_status(state: State<'_, AppState>) -> Result<SourcesStatus> {
    with_db(&state, status_of)
}

/// Pairs with the text `moneyctl pair-bridge` printed, replacing any earlier link
/// (files already collected stay).
#[tauri::command]
pub async fn sources_pair(state: State<'_, AppState>, text: String, label: String) -> Result<SourcesStatus> {
    let p = sources::parse_pairing(&text)?;
    let label = label.trim();
    let label = if label.is_empty() { "Tally Bridge" } else { label };
    if label.chars().count() > 100 {
        return Err(Error::InvalidInput("the PC's name is too long".into()));
    }
    let link = client::pair(&p.url, &p.code, label).await?;
    with_db(&state, |c| {
        sources::write_link(c, &link)?;
        status_of(c)
    })
}

/// Unpairs at Sources, then forgets the link here. If Sources can't be reached the
/// link is kept, so the person can retry (or remove the PC with `moneyctl remove-bridge`).
#[tauri::command]
pub async fn sources_unpair(state: State<'_, AppState>, forget_anyway: bool) -> Result<SourcesStatus> {
    let Some(link) = with_db(&state, sources::read_link)? else {
        return with_db(&state, status_of);
    };
    match client::unpair(&link).await {
        Ok(()) => {}
        Err(_) if forget_anyway => {}
        // Sources already forgot this PC: nothing left to undo there.
        Err(Error::Sources(m)) if m.starts_with("Sources no longer knows") => {}
        Err(e) => return Err(e),
    }
    with_db(&state, |c| {
        sources::clear_link(c)?;
        status_of(c)
    })
}

/// Collects everything new or changed since the last time. Each page is stored
/// with its cursor, so an interrupted run resumes where it stopped.
#[tauri::command]
pub async fn sources_sync(state: State<'_, AppState>) -> Result<SourcesSync> {
    let Some(mut link) = with_db(&state, sources::read_link)? else {
        return Err(Error::InvalidInput("not paired with Sources: Settings › Mailed statements".into()));
    };
    let mut received = 0;
    let outcome = collect(&state, &mut link, &mut received).await;
    let now = chrono::Utc::now().timestamp();
    let status = with_db(&state, |c| {
        // Re-read: the link may have been replaced or removed meanwhile.
        if let Some(mut stored) = sources::read_link(c)? {
            if stored.pc_id == link.pc_id {
                stored.cursor = link.cursor.clone();
                match &outcome {
                    Ok(()) => {
                        stored.last_sync_at = Some(now);
                        stored.last_error = None;
                    }
                    Err(e) => stored.last_error = Some(e.to_string()),
                }
                sources::write_link(c, &stored)?;
            }
        }
        status_of(c)
    })?;
    outcome?;
    Ok(SourcesSync { received, status })
}

/// The longest run of pages one sync reads (20 files a page).
const MAX_PAGES: usize = 50;

async fn collect(state: &AppState, link: &mut Link, received: &mut usize) -> Result<()> {
    for _ in 0..MAX_PAGES {
        let page = client::docs(link, &link.cursor).await?;
        let mut files = Vec::with_capacity(page.items.len());
        for d in &page.items {
            files.push(if sources::wants_file(d) { Some(client::file(link, d).await?) } else { None });
        }
        let now = chrono::Utc::now().timestamp();
        with_db(state, |c| {
            let tx = c.unchecked_transaction()?;
            for (d, f) in page.items.iter().zip(&files) {
                sources::upsert_doc(&tx, d, f.as_deref(), now)?;
            }
            let mut stored = sources::read_link(&tx)?.filter(|s| s.pc_id == link.pc_id).ok_or_else(|| Error::Sources("the link changed while collecting".into()))?;
            stored.cursor = page.cursor.clone();
            sources::write_link(&tx, &stored)?;
            tx.commit()?;
            Ok(())
        })?;
        *received += page.items.len();
        link.cursor = page.cursor;
        if !page.more {
            return Ok(());
        }
    }
    Ok(())
}
