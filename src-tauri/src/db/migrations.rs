//! Forward-only schema migrations.
//!
//! Each entry in `MIGRATIONS` runs inside a transaction exactly once, in
//! order. Never edit a shipped migration — append a new one.

use rusqlite::Connection;

use crate::error::Result;

const MIGRATIONS: &[&str] = &[
    include_str!("sql/0001_initial.sql"),
    include_str!("sql/0002_ledger_entries.sql"),
    include_str!("sql/0003_statement_balances.sql"),
    include_str!("sql/0004_tally_core.sql"),
    include_str!("sql/0005_intercompany_links.sql"),
    include_str!("sql/0006_expense_imports.sql"),
    include_str!("sql/0007_transfer_signatures.sql"),
    include_str!("sql/0008_cross_posting.sql"),
    include_str!("sql/0009_statement_headers.sql"),
    include_str!("sql/0010_trade_imports.sql"),
    include_str!("sql/0011_stock_godown_cache.sql"),
    include_str!("sql/0012_trade_voucher_log.sql"),
    include_str!("sql/0013_trade_charges_signed_amount.sql"),
    include_str!("sql/0014_trade_etf_ledger.sql"),
    include_str!("sql/0015_trade_capital_ledger.sql"),
    include_str!("sql/0016_trade_demerger.sql"),
    include_str!("sql/0017_trade_split.sql"),
    include_str!("sql/0018_trade_right_issue.sql"),
    include_str!("sql/0019_trade_capital_gains.sql"),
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
