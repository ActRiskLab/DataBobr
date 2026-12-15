//! Per-session SQLite persistence for embedded Data Discovery Agent sessions.

use super::models::{AgentSession, AgentSessionSummary};
use crate::shared_canvas::current_rdp_session_id;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::path::{Path, PathBuf};

pub fn resolve_agent_db_path(data_dir: &Path, session_id: u32) -> PathBuf {
    data_dir
        .join("cache")
        .join(format!("session-{session_id}"))
        .join("agent_sessions.sqlite")
}

pub fn active_agent_db_path(data_dir: &Path) -> PathBuf {
    resolve_agent_db_path(data_dir, current_rdp_session_id())
}

pub async fn open_pool(db_path: &Path) -> Result<SqlitePool, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create agent session directory {}: {e}",
                parent.display()
            )
        })?;
    }

    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);

    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .map_err(|e| format!("Failed to open agent sessions SQLite DB: {e}"))?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS agent_sessions (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            connection_id TEXT,
            updated_at TEXT NOT NULL,
            state_json TEXT NOT NULL
        );
        "#,
    )
    .execute(&pool)
    .await
    .map_err(|e| format!("Failed to initialize agent_sessions schema: {e}"))?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_sessions_updated ON agent_sessions(updated_at DESC);",
    )
    .execute(&pool)
    .await
    .map_err(|e| format!("Failed to initialize agent_sessions index: {e}"))?;

    Ok(pool)
}

pub async fn save_session(pool: &SqlitePool, session: &AgentSession) -> Result<(), String> {
    let state_json =
        serde_json::to_string(session).map_err(|e| format!("Failed to serialize session: {e}"))?;
    // Persist llm_history alongside state_json inside a wrapper so skip_serializing on AgentSession
    // does not drop internal LLM message history when reloading from SQLite.
    let stored = serde_json::json!({
        "session": serde_json::from_str::<serde_json::Value>(&state_json).unwrap_or(serde_json::Value::Null),
        "llmHistory": session.llm_history,
    });
    let payload = serde_json::to_string(&stored)
        .map_err(|e| format!("Failed to serialize stored session envelope: {e}"))?;

    sqlx::query(
        r#"
        INSERT INTO agent_sessions (id, title, connection_id, updated_at, state_json)
        VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(id) DO UPDATE SET
            title = excluded.title,
            connection_id = excluded.connection_id,
            updated_at = excluded.updated_at,
            state_json = excluded.state_json
        "#,
    )
    .bind(&session.id)
    .bind(&session.title)
    .bind(&session.connection_id)
    .bind(&session.updated_at)
    .bind(payload)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to save agent session: {e}"))?;
    Ok(())
}

fn decode_session(raw: &str) -> Result<AgentSession, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Corrupt agent session JSON: {e}"))?;
    if let Some(inner) = val.get("session") {
        let mut session: AgentSession = serde_json::from_value(inner.clone())
            .map_err(|e| format!("Failed to decode agent session: {e}"))?;
        if let Some(history) = val.get("llmHistory") {
            session.llm_history = serde_json::from_value(history.clone()).unwrap_or_default();
        }
        return Ok(session);
    }
    serde_json::from_value(val).map_err(|e| format!("Failed to decode agent session: {e}"))
}

pub async fn get_session(pool: &SqlitePool, id: &str) -> Result<Option<AgentSession>, String> {
    let row = sqlx::query("SELECT state_json FROM agent_sessions WHERE id = ?1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("Failed to read agent session: {e}"))?;

    match row {
        Some(r) => {
            let raw: String = r
                .try_get("state_json")
                .map_err(|e| format!("Missing state_json: {e}"))?;
            Ok(Some(decode_session(&raw)?))
        }
        None => Ok(None),
    }
}

pub async fn list_sessions(
    pool: &SqlitePool,
    connection_id: Option<&str>,
) -> Result<Vec<AgentSessionSummary>, String> {
    let rows = if let Some(conn_id) = connection_id.filter(|s| !s.trim().is_empty()) {
        sqlx::query(
            "SELECT state_json FROM agent_sessions WHERE connection_id = ?1 OR connection_id IS NULL ORDER BY updated_at DESC LIMIT 50",
        )
        .bind(conn_id)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query("SELECT state_json FROM agent_sessions ORDER BY updated_at DESC LIMIT 50")
            .fetch_all(pool)
            .await
    }
    .map_err(|e| format!("Failed to list agent sessions: {e}"))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if let Ok(raw) = row.try_get::<String, _>("state_json") {
            if let Ok(session) = decode_session(&raw) {
                out.push(session.summary());
            }
        }
    }
    Ok(out)
}

pub async fn delete_session(pool: &SqlitePool, id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM agent_sessions WHERE id = ?1")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| format!("Failed to delete agent session: {e}"))?;
    Ok(())
}
