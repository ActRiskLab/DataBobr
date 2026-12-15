use crate::agent::{AgentSession, AgentSessionSummary};
use crate::application::agent::{execute, AgentCommand};
use crate::runtime::state::ApplicationState;
use crate::runtime::RuntimeContext;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tauri::{AppHandle, Manager};

#[tauri::command]
pub async fn agent_list_sessions(
    app: AppHandle,
    connection_id: Option<String>,
) -> Result<Vec<AgentSessionSummary>, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::ListSessions { connection_id },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_create_session(
    app: AppHandle,
    title: Option<String>,
    connection_id: Option<String>,
    connection_name: Option<String>,
    database: Option<String>,
    schema: Option<String>,
) -> Result<AgentSession, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::CreateSession {
            title,
            connection_id,
            connection_name,
            database,
            schema,
        },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_get_session(app: AppHandle, session_id: String) -> Result<AgentSession, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::GetSession { session_id },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_delete_session(app: AppHandle, session_id: String) -> Result<(), String> {
    execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::DeleteSession { session_id },
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn agent_send_message(
    app: AppHandle,
    session_id: String,
    content: String,
    connection_id: Option<String>,
    connection_name: Option<String>,
    database: Option<String>,
    schema: Option<String>,
) -> Result<AgentSession, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::SendMessage {
            session_id,
            content,
            connection_id,
            connection_name,
            database,
            schema,
        },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_answer_question(
    app: AppHandle,
    session_id: String,
    question_id: String,
    answers: HashMap<String, String>,
    free_text: Option<String>,
) -> Result<AgentSession, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::AnswerQuestion {
            session_id,
            question_id,
            answers,
            free_text,
        },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_cancel_run(app: AppHandle, session_id: String) -> Result<(), String> {
    execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::CancelRun { session_id },
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn agent_set_raw_data_mode(
    app: AppHandle,
    session_id: String,
    enabled: bool,
) -> Result<AgentSession, String> {
    let val = execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::SetRawDataMode {
            session_id,
            enabled,
        },
    )
    .await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn agent_apply_script_diff(
    app: AppHandle,
    folder_id: String,
    relative_path: String,
    expected_version: String,
    updated_content: String,
) -> Result<Value, String> {
    execute(
        &app.state::<RuntimeContext>(),
        &app.state::<Arc<ApplicationState>>(),
        None,
        AgentCommand::ApplyScriptDiff {
            folder_id,
            relative_path,
            expected_version,
            updated_content,
        },
    )
    .await
}
