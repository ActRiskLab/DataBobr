use super::*;
use crate::runtime::events::RuntimeEvents;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct RecordingEvents {
    emitted: Mutex<Vec<(String, Value)>>,
}

impl RuntimeEvents for RecordingEvents {
    fn emit(&self, event: &str, payload: Value) -> Result<(), String> {
        self.emitted
            .lock()
            .unwrap()
            .push((event.to_string(), payload));
        Ok(())
    }
}

#[test]
fn pipe_name_sanitizes_sid_and_includes_session_id() {
    let pipe = format_windows_pipe_name("S-1-5-21-100-200/evil\\name", 42);
    assert_eq!(pipe, r"\\.\pipe\databobr-S-1-5-21-100-200_evil_name-42-canvas");
    assert_eq!(sanitize_pipe_segment("   ///  "), "user");
}

#[test]
fn sid_bytes_format_standard_windows_sid() {
    // S-1-5-21-1001-1002
    let mut bytes = vec![1u8, 3u8, 0, 0, 0, 0, 0, 5];
    bytes.extend_from_slice(&21u32.to_le_bytes());
    bytes.extend_from_slice(&1001u32.to_le_bytes());
    bytes.extend_from_slice(&1002u32.to_le_bytes());

    assert_eq!(format_sid_bytes(&bytes).as_deref(), Some("S-1-5-21-1001-1002"));
    assert_eq!(format_sid_bytes(&[1, 2, 3]), None);
}

#[tokio::test]
async fn shared_canvas_pipe_round_trip_updates_state_and_emits_events() {
    let _temp = tempfile::tempdir().expect("tempdir");
    #[cfg(windows)]
    let pipe_name = format!(
        r"\\.\pipe\databobr-test-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    #[cfg(not(windows))]
    let pipe_name = _temp
        .path()
        .join(format!("canvas-{}.sock", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();

    let state = Arc::new(RwLock::new(SharedCanvasState::default()));
    let recorder = Arc::new(RecordingEvents::default());
    let events: Arc<dyn RuntimeEvents> = recorder.clone();

    let server_task = spawn_server(pipe_name.clone(), state.clone(), events);
    // Give the listener a brief moment to bind.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let ping = call_pipe(&pipe_name, "ping", json!({}))
        .await
        .expect("ping pipe");
    assert_eq!(ping["alive"], json!(true));
    assert_eq!(ping["pipeName"], json!(pipe_name));

    let set_resp = call_pipe(
        &pipe_name,
        "set_sql",
        json!({
            "connectionId": "gp-prod",
            "connectionName": "GP Prod",
            "database": "corp_dwh",
            "title": "Risk Query",
            "sql": "SELECT count(*) FROM risk.loan_portfolio;"
        }),
    )
    .await
    .expect("set_sql");
    assert_eq!(
        set_resp["sql"],
        json!("SELECT count(*) FROM risk.loan_portfolio;")
    );
    assert_eq!(set_resp["source"], json!("mcp"));

    let pub_resp = call_pipe(
        &pipe_name,
        "publish_result",
        json!({
            "lastResult": {
                "columns": ["count"],
                "rowCount": 1,
                "durationMs": 12,
                "truncated": false,
                "previewRows": [[42]]
            }
        }),
    )
    .await
    .expect("publish_result");
    assert_eq!(pub_resp["lastResult"]["rowCount"], json!(1));

    let fetched: SharedCanvasState = serde_json::from_value(
        call_pipe(&pipe_name, "get_state", json!({}))
            .await
            .expect("get_state"),
    )
    .expect("deserialize state");
    assert_eq!(fetched.connection_id.as_deref(), Some("gp-prod"));
    assert_eq!(fetched.sql, "SELECT count(*) FROM risk.loan_portfolio;");

    let emitted = recorder.emitted.lock().unwrap();
    assert!(emitted
        .iter()
        .any(|(evt, _)| evt == SHARED_CANVAS_UPDATED_EVENT));

    server_task.abort();
}
