use anyhow::{Result, ensure};
use clap::ValueEnum;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    Transcript,
    Glossary,
    Dictionary,
    Ontology,
}

pub struct Blackboard {
    db: Connection,
    kind: StoreKind,
}

pub fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

impl Blackboard {
    pub fn open(path: &Path, kind: StoreKind) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE actions (
                id INTEGER PRIMARY KEY, attachment TEXT NOT NULL, tool TEXT NOT NULL,
                arguments TEXT NOT NULL, dispatched_ms INTEGER NOT NULL
             );
             CREATE TABLE outcomes (
                action_id INTEGER PRIMARY KEY REFERENCES actions(id),
                success INTEGER NOT NULL, result TEXT NOT NULL, recorded_ms INTEGER NOT NULL
             );
             CREATE TABLE observations (
                action_id INTEGER PRIMARY KEY REFERENCES actions(id),
                record_key TEXT UNIQUE NOT NULL, representation TEXT NOT NULL
             );",
        )?;
        Ok(Self { db, kind })
    }

    pub fn dispatch(&self, attachment: &str, tool: &str, args: &Value) -> Result<i64> {
        self.db.execute(
            "INSERT INTO actions (attachment, tool, arguments, dispatched_ms) VALUES (?1, ?2, ?3, ?4)",
            params![attachment, tool, args.to_string(), timestamp()],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn finish(&self, id: i64, success: bool, result: &Value) -> Result<()> {
        self.db.execute(
            "INSERT INTO outcomes VALUES (?1, ?2, ?3, ?4)",
            params![id, success, result.to_string(), timestamp()],
        )?;
        Ok(())
    }

    pub fn observe(&self, id: i64, subject: &str, statement: &str) -> Result<()> {
        let key = format!("observation-{id}");
        let representation = match self.kind {
            StoreKind::Transcript => json!(format!("Action {id} observed {subject}. {statement}")),
            StoreKind::Glossary => json!({"term": subject, "definition": statement, "action": id}),
            StoreKind::Dictionary => json!({
                "key": key, "subject": subject, "statement": statement, "actionRef": id
            }),
            StoreKind::Ontology => json!({
                "id": key, "type": "Observation", "properties": {"subject": subject, "statement": statement},
                "relationships": [{"type": "OBSERVED_IN", "target": {"type": "Action", "id": id}}]
            }),
        };
        self.db.execute(
            "INSERT INTO observations VALUES (?1, ?2, ?3)",
            params![id, key, representation.to_string()],
        )?;
        Ok(())
    }

    pub fn search(&self, query: &str) -> Result<Vec<Value>> {
        ensure!(query.len() <= 256, "query is too long");
        let mut statement = self.db.prepare(
            "SELECT representation FROM observations
             WHERE instr(lower(representation), lower(?1)) > 0 ORDER BY action_id DESC LIMIT 10",
        )?;
        let values = statement
            .query_map([query], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        values
            .iter()
            .map(|value| Ok(serde_json::from_str(value)?))
            .collect()
    }

    pub fn checkpoint(&self) -> Result<()> {
        self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_is_visible_to_another_connection_before_outcome() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("run.sqlite");
        let board = Blackboard::open(&path, StoreKind::Transcript).unwrap();
        let id = board
            .dispatch("attachment-1", "place_fixture_marker", &json!({}))
            .unwrap();
        let reader = Connection::open(&path).unwrap();
        let unresolved = || {
            reader
                .query_row(
                    "SELECT count(*) FROM actions
                 LEFT JOIN outcomes ON actions.id=outcomes.action_id
                 WHERE actions.id=?1 AND outcomes.action_id IS NULL",
                    [id],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        assert_eq!(unresolved(), 1);
        board
            .finish(id, false, &json!({"error": "fixture error"}))
            .unwrap();
        assert_eq!(unresolved(), 0);
        assert!(board.finish(id, true, &json!({})).is_err());
    }

    #[test]
    fn search_is_case_insensitive_bounded_and_returns_latest_first() {
        let temp = tempfile::tempdir().unwrap();
        let board =
            Blackboard::open(&temp.path().join("run.sqlite"), StoreKind::Dictionary).unwrap();
        for _ in 0..12 {
            let id = board
                .dispatch("attachment-1", "place_fixture_marker", &json!({}))
                .unwrap();
            board
                .observe(id, "Fixture Marker", "Observation recorded")
                .unwrap();
        }
        let matches = board.search("fIXTURE markER").unwrap();
        assert_eq!(matches.len(), 10);
        assert_eq!(matches[0]["actionRef"], 12);
        assert_eq!(matches[9]["actionRef"], 3);
        assert!(board.search("no such marker").unwrap().is_empty());
        assert!(board.search(&"x".repeat(257)).is_err());
    }
}
