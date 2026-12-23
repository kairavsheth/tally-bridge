//! Undo for the Daybook (Ctrl+Z).
//!
//! A generic, row-level undo journal kept in TEMP tables of the open
//! connection (the classic SQLite "automatic undo" technique): TEMP triggers
//! on every table write the *inverse* SQL of each row change into
//! `temp.undo_log` while an undoable action runs ([`record`]). One action —
//! a single decision, a type change, a delete, or a whole bulk action — is
//! one group; [`undo_last`] replays its inverse statements newest-first in
//! one transaction, so the data (entries, splits, mirrors, transfer
//! signatures, the learner's examples and verdicts, phone links …) is back
//! exactly as it was before the action, and what it taught is untaught.
//!
//! Nothing is written to Tally by a Daybook action, so undo is purely local.
//!
//! **Conflicts**: a row an action changed may be changed again by something
//! that is not undoable (a push, phone sync, an import …). Those writes are
//! noted in `temp.undo_touched`; undoing a group whose rows were touched after
//! it is refused rather than clobbering the later change.
//!
//! The journal lives in the connection, so locking the app (or restarting it)
//! starts a fresh, empty history. It keeps the last [`MAX_GROUPS`] actions.

use rusqlite::{params, Connection};

use crate::error::{Error, Result};

/// How many actions can be undone.
pub const MAX_GROUPS: i64 = 50;

/// What an undo reverted.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoResult {
    /// The action's label ("Accept", "Bulk: Set ledger", …).
    pub label: String,
    /// The bank entries it changed (to re-read on screen).
    pub entry_ids: Vec<i64>,
    /// Actions still undoable after this one.
    pub remaining: i64,
}

/// Create the journal tables and TEMP triggers on this connection. Called on
/// every open, after migrations (TEMP objects live only as long as the
/// connection).
pub fn install(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS undo_state (id INTEGER PRIMARY KEY CHECK (id = 1), active INTEGER NOT NULL, grp INTEGER);
         INSERT OR IGNORE INTO temp.undo_state (id, active, grp) VALUES (1, 0, NULL);
         CREATE TEMP TABLE IF NOT EXISTS undo_groups (grp INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS undo_log (seq INTEGER PRIMARY KEY AUTOINCREMENT, grp INTEGER NOT NULL, tbl TEXT NOT NULL, rid INTEGER NOT NULL, sql TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS temp.undo_log_grp ON undo_log (grp);
         CREATE INDEX IF NOT EXISTS temp.undo_log_row ON undo_log (tbl, rid);
         CREATE TEMP TABLE IF NOT EXISTS undo_touched (tbl TEXT NOT NULL, rid INTEGER NOT NULL, grp INTEGER NOT NULL);",
    )?;
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM main.sqlite_master WHERE type = 'table'
               AND name NOT LIKE 'sqlite_%' AND name <> 'schema_migrations' ORDER BY name",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for t in &tables {
        install_table(conn, t)?;
    }
    Ok(())
}

fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// A string literal for SQL text generated *inside* a trigger body.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn install_table(conn: &Connection, table: &str) -> Result<()> {
    // (name, declared type, pk position, hidden)
    let cols: Vec<(String, String, i64, i64)> = conn
        .prepare(&format!("PRAGMA main.table_xinfo({})", ident(table)))?
        .query_map([], |r| {
            Ok((
                r.get(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let cols: Vec<(String, String, i64)> = cols
        .into_iter()
        .filter(|c| c.3 == 0)
        .map(|c| (c.0, c.1, c.2))
        .collect();
    if cols.is_empty() {
        return Ok(());
    }
    // An INTEGER PRIMARY KEY column *is* the rowid: re-insert through it.
    let pks: Vec<&(String, String, i64)> = cols.iter().filter(|c| c.2 > 0).collect();
    let rowid_alias = pks.len() == 1 && pks[0].1.eq_ignore_ascii_case("INTEGER");

    let t = ident(table);
    let tl = |s: &str| lit(s); // literal inside the trigger
    let name = |kind: &str| ident(&format!("undo_{kind}_{table}"));
    let active = "(SELECT active FROM temp.undo_state WHERE id = 1)";
    let grp = "(SELECT grp FROM temp.undo_state WHERE id = 1)";
    let changed = cols
        .iter()
        .map(|(c, _, _)| format!("old.{0} IS NOT new.{0}", ident(c)))
        .collect::<Vec<_>>()
        .join(" OR ");

    // Inverse of an INSERT: delete the row.
    let ins = format!(
        "CREATE TEMP TRIGGER IF NOT EXISTS {n} AFTER INSERT ON main.{t} WHEN {active} = 1 BEGIN
           INSERT INTO undo_log (grp, tbl, rid, sql)
           VALUES ({grp}, {tbl}, new.rowid, {del} || new.rowid);
         END;",
        n = name("i"),
        tbl = tl(table),
        del = tl(&format!("DELETE FROM main.{t} WHERE rowid = ")),
    );
    // Inverse of an UPDATE: set every column back.
    let sets = cols
        .iter()
        .map(|(c, _, _)| {
            format!(
                "{} || quote(old.{})",
                tl(&format!("{} = ", ident(c))),
                ident(c)
            )
        })
        .collect::<Vec<_>>()
        .join(" || ', ' || ");
    let upd = format!(
        "CREATE TEMP TRIGGER IF NOT EXISTS {n} AFTER UPDATE ON main.{t} WHEN {active} = 1 AND ({changed}) BEGIN
           INSERT INTO undo_log (grp, tbl, rid, sql)
           VALUES ({grp}, {tbl}, old.rowid, {head} || {sets} || ' WHERE rowid = ' || new.rowid);
         END;",
        n = name("u"),
        tbl = tl(table),
        head = tl(&format!("UPDATE main.{t} SET ")),
    );
    // Inverse of a DELETE: insert the row back (same rowid).
    let (names, vals) = {
        let mut names: Vec<String> = Vec::new();
        let mut vals: Vec<String> = Vec::new();
        if !rowid_alias {
            names.push("rowid".into());
            vals.push("old.rowid".into());
        }
        for (c, _, _) in &cols {
            names.push(ident(c));
            vals.push(format!("quote(old.{})", ident(c)));
        }
        (names.join(", "), vals.join(" || ', ' || "))
    };
    let del = format!(
        "CREATE TEMP TRIGGER IF NOT EXISTS {n} BEFORE DELETE ON main.{t} WHEN {active} = 1 BEGIN
           INSERT INTO undo_log (grp, tbl, rid, sql)
           VALUES ({grp}, {tbl}, old.rowid, {head} || {vals} || ')');
         END;",
        n = name("d"),
        tbl = tl(table),
        head = tl(&format!("INSERT INTO main.{t} ({names}) VALUES (")),
    );
    // Outside an undoable action: note rows a later write changed, so an
    // undo never silently overwrites them.
    let touched = |kind: &str, when: &str, row: &str| {
        format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS {n} AFTER {kind} ON main.{t}
               WHEN {active} = 0 AND {when} EXISTS (SELECT 1 FROM temp.undo_log WHERE tbl = {tbl} AND rid = {row}.rowid) BEGIN
               INSERT INTO undo_touched (tbl, rid, grp) VALUES ({tbl}, {row}.rowid, (SELECT MAX(grp) FROM temp.undo_groups));
             END;",
            n = name(&format!("t{}", kind[..1].to_lowercase())),
            tbl = tl(table),
        )
    };
    conn.execute_batch(&ins)?;
    conn.execute_batch(&upd)?;
    conn.execute_batch(&del)?;
    conn.execute_batch(&touched("UPDATE", &format!("({changed}) AND"), "old"))?;
    conn.execute_batch(&touched("DELETE", "", "old"))?;
    Ok(())
}

/// Run `f` as one undoable action labelled `label`. Whatever it changed —
/// even when it fails part-way (a bulk action stopped by an error) — can be
/// reverted by [`undo_last`]. An action that changed nothing leaves no entry.
pub fn record<T>(
    conn: &mut Connection,
    label: &str,
    f: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    conn.execute(
        "INSERT INTO temp.undo_groups (label) VALUES (?1)",
        params![label],
    )?;
    let grp = conn.last_insert_rowid();
    conn.execute(
        "UPDATE temp.undo_state SET active = 1, grp = ?1 WHERE id = 1",
        params![grp],
    )?;
    let out = f(conn);
    conn.execute(
        "UPDATE temp.undo_state SET active = 0, grp = NULL WHERE id = 1",
        [],
    )?;
    let rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM temp.undo_log WHERE grp = ?1",
        [grp],
        |r| r.get(0),
    )?;
    if rows == 0 {
        conn.execute("DELETE FROM temp.undo_groups WHERE grp = ?1", [grp])?;
    } else {
        prune(conn)?;
    }
    out
}

fn prune(conn: &Connection) -> Result<()> {
    let keep_from: Option<i64> = conn
        .query_row(
            "SELECT grp FROM temp.undo_groups ORDER BY grp DESC LIMIT 1 OFFSET ?1",
            [MAX_GROUPS - 1],
            |r| r.get(0),
        )
        .ok();
    if let Some(min) = keep_from {
        conn.execute("DELETE FROM temp.undo_groups WHERE grp < ?1", [min])?;
        conn.execute("DELETE FROM temp.undo_log WHERE grp < ?1", [min])?;
        conn.execute("DELETE FROM temp.undo_touched WHERE grp < ?1", [min])?;
    }
    Ok(())
}

/// The label of the action Ctrl+Z would undo, if any.
pub fn peek(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT label FROM temp.undo_groups ORDER BY grp DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok())
}

/// Revert the latest undoable action. `None` when there is nothing to undo.
pub fn undo_last(conn: &mut Connection) -> Result<Option<UndoResult>> {
    let Some((grp, label)) = conn
        .query_row(
            "SELECT grp, label FROM temp.undo_groups ORDER BY grp DESC LIMIT 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .ok()
    else {
        return Ok(None);
    };
    let clash: i64 = conn.query_row(
        "SELECT COUNT(*) FROM temp.undo_touched t
          WHERE t.grp >= ?1 AND EXISTS (SELECT 1 FROM temp.undo_log l WHERE l.grp = ?1 AND l.tbl = t.tbl AND l.rid = t.rid)",
        [grp],
        |r| r.get(0),
    )?;
    if clash > 0 {
        return Err(Error::InvalidInput(format!(
            "Can't undo “{label}”: something changed those entries since (a push, a phone sync or an import). Undo is only for the latest changes."
        )));
    }
    let steps: Vec<(String, i64, String)> = conn
        .prepare("SELECT tbl, rid, sql FROM temp.undo_log WHERE grp = ?1 ORDER BY seq DESC")?
        .query_map([grp], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut entries: Vec<i64> = steps
        .iter()
        .filter(|s| s.0 == "ledger_entries")
        .map(|s| s.1)
        .collect();
    entries.sort_unstable();
    entries.dedup();

    // Replay with the triggers quiet (active = 2: neither journal nor touch).
    conn.execute(
        "UPDATE temp.undo_state SET active = 2, grp = NULL WHERE id = 1",
        [],
    )?;
    let replay = (|| -> Result<()> {
        let tx = conn.transaction()?;
        for (_, _, sql) in &steps {
            tx.execute_batch(sql)?;
        }
        tx.execute("DELETE FROM temp.undo_log WHERE grp = ?1", [grp])?;
        tx.execute("DELETE FROM temp.undo_groups WHERE grp = ?1", [grp])?;
        // Touches stay: a write after this action also came after every
        // older one, so it must keep blocking their undo (a push after two
        // actions blocks both, not just the newer).
        tx.commit()?;
        Ok(())
    })();
    conn.execute(
        "UPDATE temp.undo_state SET active = 0, grp = NULL WHERE id = 1",
        [],
    )?;
    replay.map_err(|e| Error::InvalidInput(format!("Couldn't undo “{label}”: {e}")))?;
    let remaining: i64 =
        conn.query_row("SELECT COUNT(*) FROM temp.undo_groups", [], |r| r.get(0))?;
    Ok(Some(UndoResult {
        label,
        entry_ids: entries,
        remaining,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE a (id INTEGER PRIMARY KEY, name TEXT, n INTEGER, b BLOB);
             CREATE TABLE s (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        install(&c).unwrap();
        c
    }

    fn dump(c: &Connection) -> Vec<String> {
        let mut out: Vec<String> = c
            .prepare("SELECT id || '|' || quote(name) || '|' || quote(n) || '|' || quote(b) FROM a ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        out.extend(
            c.prepare("SELECT rowid || key || '=' || quote(value) FROM s ORDER BY key")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|x| x.unwrap()),
        );
        out
    }

    #[test]
    fn undo_restores_inserts_updates_deletes() {
        let mut c = conn();
        c.execute_batch(
            "INSERT INTO a (name, n, b) VALUES ('it''s', 1, X'00ff'), ('x', NULL, NULL);
             INSERT INTO s VALUES ('k', 'v'), ('q', 'w');",
        )
        .unwrap();
        let before = dump(&c);
        record(&mut c, "Edit", |c| {
            c.execute_batch(
                "UPDATE a SET name = 'z', n = 5 WHERE id = 1;
                 DELETE FROM a WHERE id = 2;
                 INSERT INTO a (name) VALUES ('new');
                 UPDATE s SET value = 'changed' WHERE key = 'k';
                 DELETE FROM s WHERE key = 'q';
                 INSERT INTO s VALUES ('r', 't');",
            )?;
            Ok(())
        })
        .unwrap();
        assert_ne!(dump(&c), before);
        assert_eq!(peek(&c).unwrap().as_deref(), Some("Edit"));
        let r = undo_last(&mut c).unwrap().unwrap();
        assert_eq!(r.label, "Edit");
        assert_eq!(dump(&c), before);
        assert!(undo_last(&mut c).unwrap().is_none());
    }

    #[test]
    fn groups_undo_newest_first_and_noop_leaves_nothing() {
        let mut c = conn();
        c.execute("INSERT INTO a (name) VALUES ('one')", [])
            .unwrap();
        let s0 = dump(&c);
        record(&mut c, "First", |c| {
            Ok(c.execute("UPDATE a SET name = 'two'", [])?)
        })
        .unwrap();
        let s1 = dump(&c);
        record(&mut c, "Second", |c| {
            Ok(c.execute("UPDATE a SET name = 'three'", [])?)
        })
        .unwrap();
        // Writes nothing (same value): no group.
        record(&mut c, "Noop", |c| {
            Ok(c.execute("UPDATE a SET name = 'three'", [])?)
        })
        .unwrap();
        assert_eq!(undo_last(&mut c).unwrap().unwrap().label, "Second");
        assert_eq!(dump(&c), s1);
        assert_eq!(undo_last(&mut c).unwrap().unwrap().label, "First");
        assert_eq!(dump(&c), s0);
    }

    #[test]
    fn a_later_outside_change_blocks_the_undo() {
        let mut c = conn();
        c.execute("INSERT INTO a (name) VALUES ('one'), ('other')", [])
            .unwrap();
        record(&mut c, "Edit", |c| {
            Ok(c.execute("UPDATE a SET name = 'two' WHERE id = 1", [])?)
        })
        .unwrap();
        // A change to another row doesn't matter …
        c.execute("UPDATE a SET name = 'else' WHERE id = 2", [])
            .unwrap();
        // … one to the same row does.
        c.execute("UPDATE a SET n = 9 WHERE id = 1", []).unwrap();
        assert!(undo_last(&mut c).is_err());
        assert_eq!(dump(&c)[0], "1|'two'|9|NULL");
    }

    #[test]
    fn an_outside_change_keeps_blocking_older_actions_after_an_undo() {
        let mut c = conn();
        c.execute("INSERT INTO a (name) VALUES ('one'), ('other')", [])
            .unwrap();
        record(&mut c, "First", |c| {
            Ok(c.execute("UPDATE a SET name = 'two' WHERE id = 1", [])?)
        })
        .unwrap();
        record(&mut c, "Second", |c| {
            Ok(c.execute("UPDATE a SET name = 'else' WHERE id = 2", [])?)
        })
        .unwrap();
        // A push after both actions touches the first action's row.
        c.execute("UPDATE a SET n = 9 WHERE id = 1", []).unwrap();
        assert_eq!(undo_last(&mut c).unwrap().unwrap().label, "Second");
        assert!(undo_last(&mut c).is_err());
        assert_eq!(dump(&c)[0], "1|'two'|9|NULL");
    }

    #[test]
    fn a_failed_action_is_still_undoable() {
        let mut c = conn();
        c.execute("INSERT INTO a (name) VALUES ('one')", [])
            .unwrap();
        let s0 = dump(&c);
        let r: Result<()> = record(&mut c, "Bulk", |c| {
            c.execute("UPDATE a SET name = 'two'", [])?;
            Err(Error::InvalidInput("stopped".into()))
        });
        assert!(r.is_err());
        undo_last(&mut c).unwrap().unwrap();
        assert_eq!(dump(&c), s0);
    }

    #[test]
    fn history_is_capped() {
        let mut c = conn();
        c.execute("INSERT INTO a (n) VALUES (0)", []).unwrap();
        for i in 1..=(MAX_GROUPS + 5) {
            record(&mut c, &format!("#{i}"), |c| {
                Ok(c.execute("UPDATE a SET n = ?1", [i])?)
            })
            .unwrap();
        }
        let groups: i64 = c
            .query_row("SELECT COUNT(*) FROM temp.undo_groups", [], |r| r.get(0))
            .unwrap();
        assert_eq!(groups, MAX_GROUPS);
    }
}
