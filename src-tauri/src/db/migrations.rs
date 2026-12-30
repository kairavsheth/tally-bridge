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
    include_str!("sql/0006_entry_splits.sql"),
    include_str!("sql/0007_statement_gap_confirmations.sql"),
    include_str!("sql/0008_split_negative_lines.sql"),
    include_str!("sql/0009_mobile_places.sql"),
    include_str!("sql/0010_card_fee_links.sql"),
    include_str!("sql/0011_sources_docs.sql"),
    include_str!("sql/0012_card_refund_links.sql"),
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
