//! Splitwise import persistence: after `confirm_import` saves a Splitwise
//! statement, each entry's Splitwise **category** is recorded as its expense
//! category (`metadata.expense`, `source: "splitwise"`), the same place an
//! expense report or a paired phone puts it — so the Daybook classifier
//! weighs it when proposing the expense head, and the `category:` filter
//! finds it.

use rusqlite::{params, Connection};

use crate::error::Result;
use crate::ingest::splitwise::{CATEGORY_COLUMN, HEADERS};

/// Enrich every active entry of the statement. Returns how many changed.
pub fn enrich_statement(conn: &Connection, statement_id: i64, file_hash: &str, file_name: &str) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT id, metadata FROM ledger_entries WHERE statement_id = ?1 AND deleted = 0",
    )?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([statement_id], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?
        .collect::<std::result::Result<_, _>>()?;
    let mut changed = 0;
    for (id, json) in rows {
        let mut meta: serde_json::Value = serde_json::from_str(&json).unwrap_or_else(|_| serde_json::json!({}));
        if !meta.is_object() {
            meta = serde_json::json!({});
        }
        // Never overwrite enrichment from elsewhere.
        if meta.get("expense").is_some_and(|e| !e.is_null()) {
            continue;
        }
        let raw: Vec<String> = meta
            .get("raw")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default();
        let category = raw.get(CATEGORY_COLUMN).map(|c| c.trim()).filter(|c| !c.is_empty());
        let columns: Vec<serde_json::Value> = HEADERS
            .iter()
            .zip(raw.iter())
            .map(|(k, v)| serde_json::json!({ "key": k, "value": v }))
            .collect();
        meta["expense"] = serde_json::json!({
            "category": category,
            "tags": null,
            "comment": null,
            "source": "splitwise",
            "fileHash": file_hash,
            "fileName": file_name,
            "columns": columns,
        });
        conn.execute("UPDATE ledger_entries SET metadata = ?2 WHERE id = ?1", params![id, meta.to_string()])?;
        changed += 1;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::store::tests::{bank_args, row};

    #[test]
    fn records_the_splitwise_category_as_the_expense_category() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let raw = |cat: &str| -> Vec<String> {
            vec!["01/12/2026", "Dinner", cat, "3000.00", "INR", "3000.00", "1000.00", "2000.00"]
                .into_iter()
                .map(String::from)
                .collect()
        };
        let mut args = bank_args(
            "sw",
            "Splitwise",
            "splitwise:abc",
            vec![
                crate::models::ConfirmRow { raw: raw("Dining out"), ..row(-100_000, "Dinner", "k1") },
                crate::models::ConfirmRow { raw: raw(""), ..row(-5_000, "Tip", "k2") },
            ],
        );
        args.headers = HEADERS.iter().map(|h| h.to_string()).collect();
        let saved = crate::db::store::save_import(&mut conn, &args, &[false, false]).unwrap();
        assert_eq!(enrich_statement(&conn, saved.statement_id, "splitwise:abc", "x.csv").unwrap(), 2);
        let cats: Vec<Option<String>> = conn
            .prepare("SELECT json_extract(metadata, '$.expense.category') FROM ledger_entries ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(cats, vec![Some("Dining out".to_string()), None]);
        let src: String = conn
            .query_row("SELECT json_extract(metadata, '$.expense.source') FROM ledger_entries LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(src, "splitwise");
        // A second run leaves enriched entries alone.
        assert_eq!(enrich_statement(&conn, saved.statement_id, "splitwise:abc", "x.csv").unwrap(), 0);
    }
}
