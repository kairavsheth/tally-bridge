//! Forward-only schema migrations.
//!
//! Each entry in `MIGRATIONS` runs inside a transaction exactly once, in
//! order. Never edit a shipped migration — append a new one.

use rusqlite::Connection;

use crate::error::Result;

const MIGRATIONS: &[&str] = &[
    include_str!("sql/0001_schema.sql"),
    include_str!("sql/0002_learn_origin.sql"),
    include_str!("sql/0003_addon_parent_card.sql"),
    include_str!("sql/0004_mobile_sync.sql"),
    include_str!("sql/0005_trade_counterparty.sql"),
    include_str!("sql/0006_device_person.sql"),
];

pub fn apply(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))
        );",
    )?;

    let current: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;

    for (idx, sql) in MIGRATIONS.iter().enumerate() {
        let version = (idx + 1) as i64;
        if version <= current {
            continue;
        }
        conn.execute_batch(&format!(
            "BEGIN;\n{sql}\nINSERT INTO schema_migrations (version) VALUES ({version});\nCOMMIT;"
        ))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0006 applies on a database that already ran 0001-0005 and holds
    /// device / pairing-token rows with a person; the data survives.
    #[test]
    fn drops_person_columns_keeping_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT (datetime('now')));",
        )
        .unwrap();
        for (i, sql) in MIGRATIONS[..5].iter().enumerate() {
            conn.execute_batch(&format!(
                "BEGIN;\n{sql}\nINSERT INTO schema_migrations (version) VALUES ({});\nCOMMIT;",
                i + 1
            ))
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO devices (id, name, company, person, cert_sha256, paired_at, app_version, protocol)
               VALUES ('d1', 'Pixel', 'co-1', 'Kishan', 'abc', 1, '0.1.0', 1);
             INSERT INTO pairing_tokens (token_hash, company, person, expires_at) VALUES ('h', 'co-1', 'Kishan', 9);",
        )
        .unwrap();
        apply(&conn).unwrap();
        let has_person = |t: &str| -> bool {
            conn.prepare(&format!("PRAGMA table_info({t})"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .any(|c| c.unwrap() == "person")
        };
        assert!(!has_person("devices") && !has_person("pairing_tokens"));
        let (name, company): (String, String) = conn
            .query_row("SELECT name, company FROM devices WHERE id = 'd1'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((name.as_str(), company.as_str()), ("Pixel", "co-1"));
        let v: i64 = conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 6);
    }
}
