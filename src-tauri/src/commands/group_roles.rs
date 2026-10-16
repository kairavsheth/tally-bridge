//! Settings → Tally groups: which Tally groups play which role (see
//! `group_roles`). Reads the cached group trees of every company (refreshing
//! them from Tally on request), saves the role → groups map and re-derives
//! every cached master's roles.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use tauri::State;

use crate::db::{cache, store};
use crate::error::{Error, Result};
use crate::group_roles::{self, GroupRoles, RoleKind, ROLES};
use crate::models::{GroupRoleRow, GroupRolesView, TallyGroupInfo};
use crate::state::AppState;

/// The roles, their configured groups and every known group. `refresh` (or an
/// empty group cache) re-reads every cached company's account and stock
/// groups from Tally first; failures are reported as warnings, not errors.
#[tauri::command]
pub async fn get_group_roles(state: State<'_, AppState>, refresh: bool) -> Result<GroupRolesView> {
    let (companies, have_groups) = {
        let guard = state.db.lock().unwrap();
        let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
        let (companies, _) = cache::read_companies(conn)?;
        let have = !cache::read_groups(conn, RoleKind::Ledger)?.is_empty();
        (companies, have)
    };
    let mut warnings = Vec::new();
    if refresh || !have_groups {
        for c in &companies {
            match state.tally.fetch_account_groups(&c.guid).await {
                Ok(g) => super::tally::write_cached_groups(state.inner(), &c.guid, RoleKind::Ledger, &g)?,
                Err(e) => warnings.push(format!("{}: couldn't read account groups ({e})", c.name)),
            }
            match state.tally.fetch_stock_groups(&c.guid).await {
                Ok(g) => super::tally::write_cached_groups(state.inner(), &c.guid, RoleKind::Stock, &g)?,
                Err(e) => warnings.push(format!("{}: couldn't read stock groups ({e})", c.name)),
            }
        }
    }
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    let mut view = build_view(conn)?;
    view.warnings = warnings;
    Ok(view)
}

/// Save the role → group-names map (unknown roles rejected; names trimmed and
/// de-duplicated; an empty list unsets the role) and re-derive every cached
/// ledger's and stock item's roles.
#[tauri::command]
pub async fn set_group_roles(
    state: State<'_, AppState>,
    roles: BTreeMap<String, Vec<String>>,
) -> Result<GroupRolesView> {
    let mut clean = BTreeMap::new();
    for (role, groups) in roles {
        if group_roles::role_def(&role).is_none() {
            return Err(Error::InvalidInput(format!("unknown group role {role:?}")));
        }
        let mut seen = BTreeSet::new();
        let groups: Vec<String> = groups
            .into_iter()
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty() && seen.insert(g.to_lowercase()))
            .collect();
        if !groups.is_empty() {
            clean.insert(role, groups);
        }
    }
    let guard = state.db.lock().unwrap();
    let conn = guard.as_ref().ok_or_else(|| Error::Auth("database is locked; unlock first".into()))?;
    store::set_setting(conn, group_roles::SETTING_KEY, &GroupRoles(clean).to_json())?;
    cache::reclassify(conn, None)?;
    build_view(conn)
}

/// Every known group of a kind across companies: the cached group trees plus
/// the masters' own parent groups (so the picker works even before a group
/// fetch has succeeded).
fn known_groups(conn: &Connection, kind: RoleKind) -> Result<Vec<TallyGroupInfo>> {
    let mut by_name: BTreeMap<String, TallyGroupInfo> = BTreeMap::new();
    let mut add = |company: String, name: String, parent: Option<String>| {
        let e = by_name.entry(name.to_lowercase()).or_insert_with(|| TallyGroupInfo {
            name: name.clone(),
            parent: None,
            companies: Vec::new(),
        });
        if e.parent.is_none() {
            e.parent = parent;
        }
        if !e.companies.contains(&company) {
            e.companies.push(company);
        }
    };
    for (company, name, parent) in cache::read_groups(conn, kind)? {
        add(company, name, parent);
    }
    let sql = match kind {
        RoleKind::Ledger => "SELECT DISTINCT company, parent FROM tally_ledgers WHERE parent IS NOT NULL AND parent <> ''",
        RoleKind::Stock => "SELECT DISTINCT company, parent FROM tally_stock_items WHERE parent IS NOT NULL AND parent <> ''",
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (company, parent) = row?;
        add(company, parent, None);
    }
    let mut out: Vec<TallyGroupInfo> = by_name.into_values().collect();
    for g in &mut out {
        g.companies.sort();
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    Ok(out)
}

fn build_view(conn: &Connection) -> Result<GroupRolesView> {
    let config = cache::load_group_roles(conn)?;
    let ledger_groups = known_groups(conn, RoleKind::Ledger)?;
    let stock_groups = known_groups(conn, RoleKind::Stock)?;
    let names = |v: &[TallyGroupInfo]| v.iter().map(|g| g.name.clone()).collect::<Vec<_>>();
    let (ledger_names, stock_names) = (names(&ledger_groups), names(&stock_groups));
    let roles = ROLES
        .iter()
        .map(|r| GroupRoleRow {
            key: r.key.into(),
            kind: r.kind.as_str().into(),
            label: r.label.into(),
            hint: r.hint.into(),
            groups: config.groups(r.key).to_vec(),
            has_fallback: r.fallback.is_some(),
            guessed: group_roles::guessed_groups(
                r.key,
                if r.kind == RoleKind::Ledger { &ledger_names } else { &stock_names },
            ),
        })
        .collect();
    Ok(GroupRolesView { roles, ledger_groups, stock_groups, warnings: Vec::new() })
}
