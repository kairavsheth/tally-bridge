//! Persistence for the assignment learner (`crate::learn`): remembered
//! decisions (`learn_examples`) and the classifier's per-slot verdicts
//! (`learn_assignments`). Domain-agnostic — callers pass the domain/field.

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;
use crate::learn::{self, Candidate, Example, Outcome, Scored, SparseVec};
use crate::models::SlotAssignment;

/// Remember one decision: add `outcome`'s reward to the (context, master)
/// pair, clamped to `[WEIGHT_MIN, WEIGHT_MAX]`.
#[allow(clippy::too_many_arguments)]
pub fn record(
    conn: &Connection,
    domain: &str,
    field: &str,
    company: Option<&str>,
    features: &SparseVec,
    label: &Candidate,
    outcome: Outcome,
    source_ref: Option<&str>,
) -> Result<()> {
    record_delta(
        conn,
        domain,
        field,
        company,
        features,
        label,
        outcome.reward(),
        outcome.as_str(),
        source_ref,
    )
}

/// Add an arbitrary signed `delta` to a (context, master) pair — `record`'s
/// primitive, also used to reverse a decision on undo (`outcome` = "undone").
#[allow(clippy::too_many_arguments)]
pub fn record_delta(
    conn: &Connection,
    domain: &str,
    field: &str,
    company: Option<&str>,
    features: &SparseVec,
    label: &Candidate,
    delta: f32,
    outcome: &str,
    source_ref: Option<&str>,
) -> Result<()> {
    if features.is_empty() || label.id.is_empty() {
        return Ok(());
    }
    let reward = delta.clamp(learn::WEIGHT_MIN, learn::WEIGHT_MAX);
    conn.execute(
        "INSERT INTO learn_examples
            (domain, field, company, feature_key, features, label_id, label_name,
             weight, last_outcome, source_ref)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (domain, field, company, origin, feature_key, label_id) DO UPDATE SET
            weight = max(?11, min(?12, weight + excluded.weight)),
            label_name = excluded.label_name,
            last_outcome = excluded.last_outcome,
            source_ref = excluded.source_ref,
            uses = uses + 1,
            updated_at = datetime('now')",
        params![
            domain,
            field,
            company.unwrap_or(""),
            features.key(),
            features.to_json(),
            label.id,
            label.name,
            reward,
            outcome,
            source_ref,
            learn::WEIGHT_MIN,
            learn::WEIGHT_MAX,
        ],
    )?;
    Ok(())
}

/// Seed knowledge (`origin` = `seed:<file hash>`, see
/// `docs/daybook-seed.md`): one example at a fixed reward, kept apart from the
/// user's own (`origin` 'user') so it can be replaced or removed alone.
#[allow(clippy::too_many_arguments)]
pub fn record_seed(
    conn: &Connection,
    domain: &str,
    field: &str,
    company: Option<&str>,
    features: &SparseVec,
    label: &Candidate,
    reward: f32,
    origin: &str,
) -> Result<()> {
    if features.is_empty() || label.id.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO learn_examples
            (domain, field, company, origin, feature_key, features, label_id, label_name,
             weight, last_outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'seed')
         ON CONFLICT (domain, field, company, origin, feature_key, label_id) DO UPDATE SET
            weight = max(?10, min(?11, weight + excluded.weight)),
            uses = uses + 1,
            updated_at = datetime('now')",
        params![
            domain,
            field,
            company.unwrap_or(""),
            origin,
            features.key(),
            features.to_json(),
            label.id,
            label.name,
            reward,
            learn::WEIGHT_MIN,
            learn::WEIGHT_MAX,
        ],
    )?;
    Ok(())
}

/// Drop every example of a domain's seeds (all seeds when `origin` is None).
pub fn remove_seed(conn: &Connection, domain: &str, origin: Option<&str>) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM learn_examples WHERE domain = ?1 AND origin LIKE 'seed:%' AND (?2 IS NULL OR origin = ?2)",
        params![domain, origin],
    )?)
}

/// The seeds of a domain: `(origin, examples, uses, last updated)`.
pub fn seeds(conn: &Connection, domain: &str) -> Result<Vec<(String, i64, i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT origin, COUNT(*), SUM(uses), MAX(updated_at) FROM learn_examples
         WHERE domain = ?1 AND origin LIKE 'seed:%' GROUP BY origin ORDER BY 4 DESC",
    )?;
    let rows = stmt.query_map([domain], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Every remembered decision for a field (all companies — an example from
/// another company can still transfer by name; see `learn::knn`).
pub fn examples(conn: &Connection, domain: &str, field: &str) -> Result<Vec<Example>> {
    let mut stmt = conn.prepare(
        "SELECT features, label_id, label_name, weight FROM learn_examples
         WHERE domain = ?1 AND field = ?2 AND weight <> 0",
    )?;
    let rows = stmt.query_map(params![domain, field], |r| {
        Ok(Example {
            features: SparseVec::from_json(&r.get::<_, String>(0)?),
            label_id: r.get(1)?,
            label_name: r.get(2)?,
            weight: r.get::<_, f64>(3)? as f32,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// A remembered decision with where it came from (the "similar past
/// decisions" panel): the example plus its company, origin (`user` /
/// `seed:<hash>`), the entity that last taught it, and how often.
#[derive(Debug, Clone)]
pub struct StoredExample {
    pub example: Example,
    pub company: String,
    pub origin: String,
    pub source_ref: Option<String>,
    pub uses: i64,
    pub updated_at: String,
}

/// `examples` with their provenance (same rows, same order of filtering).
pub fn stored_examples(conn: &Connection, domain: &str, field: &str) -> Result<Vec<StoredExample>> {
    let mut stmt = conn.prepare(
        "SELECT features, label_id, label_name, weight, company, origin, source_ref, uses, updated_at
         FROM learn_examples WHERE domain = ?1 AND field = ?2 AND weight <> 0",
    )?;
    let rows = stmt.query_map(params![domain, field], |r| {
        Ok(StoredExample {
            example: Example {
                features: SparseVec::from_json(&r.get::<_, String>(0)?),
                label_id: r.get(1)?,
                label_name: r.get(2)?,
                weight: r.get::<_, f64>(3)? as f32,
            },
            company: r.get(4)?,
            origin: r.get(5)?,
            source_ref: r.get(6)?,
            uses: r.get(7)?,
            updated_at: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Number of remembered decisions per domain (for the UI's "learned from N").
pub fn example_count(conn: &Connection, domain: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(uses), 0) FROM learn_examples WHERE domain = ?1",
        [domain],
        |r| r.get(0),
    )?)
}

/// Write (insert or replace) the classifier's verdict for one slot.
pub fn upsert_assignment(conn: &Connection, domain: &str, a: &SlotAssignment) -> Result<()> {
    conn.execute(
        "INSERT INTO learn_assignments
            (domain, entity_id, slot, field, label_id, label_name, state, confidence,
             suggestions, reason, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, datetime('now'))
         ON CONFLICT (domain, entity_id, slot) DO UPDATE SET
            field = excluded.field, label_id = excluded.label_id,
            label_name = excluded.label_name, state = excluded.state,
            confidence = excluded.confidence, suggestions = excluded.suggestions,
            reason = excluded.reason, updated_at = excluded.updated_at",
        params![
            domain,
            a.entity_id,
            a.slot,
            a.field,
            a.label_id,
            a.label_name,
            a.state,
            a.confidence as f64,
            serde_json::to_string(&a.suggestions).unwrap_or_else(|_| "[]".into()),
            a.reason,
        ],
    )?;
    Ok(())
}

/// Mark one slot as decided by a human (keeps the classifier's pick for
/// reference; a re-run never overwrites a reviewed slot). For adapters that
/// review without changing the stored verdict (the Day Book, later).
#[allow(dead_code)]
pub fn mark_reviewed(conn: &Connection, domain: &str, entity_id: i64, slot: &str) -> Result<()> {
    conn.execute(
        "UPDATE learn_assignments SET state = 'reviewed', updated_at = datetime('now')
         WHERE domain = ?1 AND entity_id = ?2 AND slot = ?3",
        params![domain, entity_id, slot],
    )?;
    Ok(())
}

/// One reward a human decision applied (kept on the slot for undo).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedReward {
    pub label_id: String,
    pub label_name: String,
    pub company: Option<String>,
    pub weight: f32,
}

/// Remember what a decision taught (context + rewards) on its slot.
pub fn set_slot_rewards(
    conn: &Connection,
    domain: &str,
    entity_id: i64,
    slot: &str,
    context: &SparseVec,
    rewards: &[AppliedReward],
) -> Result<()> {
    conn.execute(
        "UPDATE learn_assignments SET context = ?4, rewards = ?5
         WHERE domain = ?1 AND entity_id = ?2 AND slot = ?3",
        params![
            domain,
            entity_id,
            slot,
            context.to_json(),
            serde_json::to_string(rewards).unwrap_or_else(|_| "[]".into()),
        ],
    )?;
    Ok(())
}

/// The context + rewards a reviewed slot's decision applied.
pub fn slot_rewards(
    conn: &Connection,
    domain: &str,
    entity_id: i64,
    slot: &str,
) -> Result<Option<(SparseVec, Vec<AppliedReward>)>> {
    Ok(conn
        .query_row(
            "SELECT context, rewards FROM learn_assignments
             WHERE domain = ?1 AND entity_id = ?2 AND slot = ?3",
            params![domain, entity_id, slot],
            |r| {
                let ctx: Option<String> = r.get(0)?;
                let rewards: String = r.get(1)?;
                Ok((
                    ctx.map(|c| SparseVec::from_json(&c)).unwrap_or_default(),
                    serde_json::from_str(&rewards).unwrap_or_default(),
                ))
            },
        )
        .optional()?)
}

/// Drop one slot's verdict (it will be re-classified).
pub fn clear_assignment(conn: &Connection, domain: &str, entity_id: i64, slot: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM learn_assignments WHERE domain = ?1 AND entity_id = ?2 AND slot = ?3",
        params![domain, entity_id, slot],
    )?;
    Ok(())
}

/// Drop an entity's verdicts (e.g. after an advanced edit restructured it).
pub fn clear_assignments(conn: &Connection, domain: &str, entity_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM learn_assignments WHERE domain = ?1 AND entity_id = ?2",
        params![domain, entity_id],
    )?;
    Ok(())
}

pub fn assignment(
    conn: &Connection,
    domain: &str,
    entity_id: i64,
    slot: &str,
) -> Result<Option<SlotAssignment>> {
    Ok(conn
        .query_row(
            &format!("{SELECT} WHERE domain = ?1 AND entity_id = ?2 AND slot = ?3"),
            params![domain, entity_id, slot],
            row,
        )
        .optional()?)
}

/// Verdicts for the given entities (all of the domain's when `None`).
pub fn assignments(
    conn: &Connection,
    domain: &str,
    entity_ids: Option<&[i64]>,
) -> Result<Vec<SlotAssignment>> {
    let mut out = Vec::new();
    match entity_ids {
        None => {
            let mut stmt = conn.prepare(&format!("{SELECT} WHERE domain = ?1 ORDER BY entity_id, id"))?;
            for r in stmt.query_map([domain], row)? {
                out.push(r?);
            }
        }
        Some(ids) => {
            let mut stmt = conn.prepare(&format!(
                "{SELECT} WHERE domain = ?1 AND entity_id = ?2 ORDER BY id"
            ))?;
            for id in ids {
                for r in stmt.query_map(params![domain, id], row)? {
                    out.push(r?);
                }
            }
        }
    }
    Ok(out)
}

/// Entities of a domain that already have verdicts.
pub fn classified_entities(conn: &Connection, domain: &str) -> Result<Vec<i64>> {
    let mut stmt =
        conn.prepare("SELECT DISTINCT entity_id FROM learn_assignments WHERE domain = ?1")?;
    let ids = stmt.query_map([domain], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

const SELECT: &str = "SELECT entity_id, slot, field, label_id, label_name, state, confidence,
                             suggestions, reason, updated_at
                      FROM learn_assignments";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SlotAssignment> {
    let suggestions: String = r.get(7)?;
    Ok(SlotAssignment {
        entity_id: r.get(0)?,
        slot: r.get(1)?,
        field: r.get(2)?,
        label_id: r.get(3)?,
        label_name: r.get(4)?,
        state: r.get(5)?,
        confidence: r.get::<_, f64>(6)? as f32,
        suggestions: serde_json::from_str::<Vec<Scored>>(&suggestions).unwrap_or_default(),
        reason: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::FeatureBag;

    fn feats() -> SparseVec {
        let mut b = FeatureBag::new();
        b.cat("kind", "stt", 1.0);
        b.build()
    }

    #[test]
    fn repeated_decisions_fold_into_one_clamped_example() {
        let conn = crate::db::open_in_memory().unwrap();
        let stt = Candidate { id: "co-1".into(), name: "Exps - STT".into() };
        for _ in 0..10 {
            record(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, Outcome::Corrected, None)
                .unwrap();
        }
        let ex = examples(&conn, "trade", "chargeLedger").unwrap();
        assert_eq!(ex.len(), 1);
        assert_eq!(ex[0].weight, learn::WEIGHT_MAX);
        assert_eq!(example_count(&conn, "trade").unwrap(), 10);

        // Penalties pull it back down (and can go negative).
        for _ in 0..9 {
            record(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, Outcome::Rejected, None)
                .unwrap();
        }
        assert_eq!(examples(&conn, "trade", "chargeLedger").unwrap()[0].weight, learn::WEIGHT_MIN);
        assert!(examples(&conn, "trade", "brokerLedger").unwrap().is_empty());
    }

    #[test]
    fn a_decision_can_be_reversed_exactly() {
        let conn = crate::db::open_in_memory().unwrap();
        let stt = Candidate { id: "co-1".into(), name: "Exps - STT".into() };
        record(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, Outcome::Accepted, None).unwrap();
        record(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, Outcome::Corrected, None).unwrap();
        record_delta(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, -1.5, "undone", None).unwrap();
        assert_eq!(examples(&conn, "trade", "chargeLedger").unwrap()[0].weight, 1.0);
        record_delta(&conn, "trade", "chargeLedger", Some("Co"), &feats(), &stt, -1.0, "undone", None).unwrap();
        // A zero-weight example no longer votes.
        assert!(examples(&conn, "trade", "chargeLedger").unwrap().is_empty());
    }

    #[test]
    fn assignment_roundtrip_and_review() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = SlotAssignment {
            entity_id: 7,
            slot: "chargeLedger:3".into(),
            field: "chargeLedger".into(),
            label_id: Some("co-1".into()),
            label_name: Some("Exps - STT".into()),
            state: "auto".into(),
            confidence: 0.9,
            suggestions: vec![],
            reason: Some("name match".into()),
            updated_at: None,
        };
        upsert_assignment(&conn, "trade", &a).unwrap();
        upsert_assignment(&conn, "trade", &a).unwrap();
        let got = assignments(&conn, "trade", Some(&[7])).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, "auto");
        mark_reviewed(&conn, "trade", 7, "chargeLedger:3").unwrap();
        assert_eq!(assignment(&conn, "trade", 7, "chargeLedger:3").unwrap().unwrap().state, "reviewed");
        assert_eq!(classified_entities(&conn, "trade").unwrap(), vec![7]);
        clear_assignments(&conn, "trade", 7).unwrap();
        assert!(assignments(&conn, "trade", None).unwrap().is_empty());
    }
}
