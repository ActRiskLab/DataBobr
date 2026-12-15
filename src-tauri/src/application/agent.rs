use crate::agent::code_discovery;
use crate::agent::llm_client::OpenAiCompatibleBackend;
use crate::agent::models::{AgentMessage, AgentPhase, AgentSession, LlmMessage};
use crate::agent::runner::{run_agent_turn, RuntimeToolExecutor};
use crate::agent::store;
use crate::runtime::{state::ApplicationState, RuntimeContext};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum AgentCommand {
    ListSessions {
        connection_id: Option<String>,
    },
    CreateSession {
        title: Option<String>,
        connection_id: Option<String>,
        connection_name: Option<String>,
        database: Option<String>,
        schema: Option<String>,
    },
    GetSession {
        session_id: String,
    },
    DeleteSession {
        session_id: String,
    },
    SendMessage {
        session_id: String,
        content: String,
        connection_id: Option<String>,
        connection_name: Option<String>,
        database: Option<String>,
        schema: Option<String>,
    },
    AnswerQuestion {
        session_id: String,
        question_id: String,
        answers: HashMap<String, String>,
        free_text: Option<String>,
    },
    CancelRun {
        session_id: String,
    },
    SetRawDataMode {
        session_id: String,
        enabled: bool,
    },
    ApplyScriptDiff {
        folder_id: String,
        relative_path: String,
        expected_version: String,
        updated_content: String,
    },
}

pub async fn execute(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    web_session_id: Option<Uuid>,
    command: AgentCommand,
) -> Result<Value, String> {
    let db_path = store::active_agent_db_path(runtime.paths.data_dir());

    match command {
        AgentCommand::ListSessions { connection_id } => {
            let pool = store::open_pool(&db_path).await?;
            let list = store::list_sessions(&pool, connection_id.as_deref()).await?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        AgentCommand::CreateSession {
            title,
            connection_id,
            connection_name,
            database,
            schema,
        } => {
            let pool = store::open_pool(&db_path).await?;
            let now = Utc::now().to_rfc3339();
            let session = AgentSession {
                id: Uuid::new_v4().to_string(),
                title: title
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "Новая сессия разведки".to_string()),
                connection_id,
                connection_name,
                database,
                schema,
                raw_data_mode: false,
                phase: AgentPhase::Idle,
                created_at: now.clone(),
                updated_at: now,
                messages: Vec::new(),
                pending_question: None,
                latest_sizing: None,
                latest_dq_report: None,
                latest_sql_proposal: None,
                sql_proposals: Vec::new(),
                llm_history: Vec::new(),
            };
            store::save_session(&pool, &session).await?;
            serde_json::to_value(session).map_err(|e| e.to_string())
        }
        AgentCommand::GetSession { session_id } => {
            let pool = store::open_pool(&db_path).await?;
            let session = store::get_session(&pool, &session_id)
                .await?
                .ok_or_else(|| format!("Agent session '{session_id}' not found"))?;
            serde_json::to_value(session).map_err(|e| e.to_string())
        }
        AgentCommand::DeleteSession { session_id } => {
            cancel_session(state, &session_id);
            let pool = store::open_pool(&db_path).await?;
            store::delete_session(&pool, &session_id).await?;
            Ok(Value::Null)
        }
        AgentCommand::CancelRun { session_id } => {
            cancel_session(state, &session_id);
            Ok(Value::Null)
        }
        AgentCommand::SetRawDataMode {
            session_id,
            enabled,
        } => {
            let pool = store::open_pool(&db_path).await?;
            let mut session = store::get_session(&pool, &session_id)
                .await?
                .ok_or_else(|| format!("Agent session '{session_id}' not found"))?;
            session.raw_data_mode = enabled;
            session.updated_at = Utc::now().to_rfc3339();
            store::save_session(&pool, &session).await?;
            serde_json::to_value(session).map_err(|e| e.to_string())
        }
        AgentCommand::ApplyScriptDiff {
            folder_id,
            relative_path,
            expected_version,
            updated_content,
        } => {
            let new_version = code_discovery::apply_workspace_script_update(
                runtime.paths.config_dir(),
                &folder_id,
                &relative_path,
                &expected_version,
                &updated_content,
            )?;
            Ok(json!({ "version": new_version }))
        }
        AgentCommand::SendMessage {
            session_id,
            content,
            connection_id,
            connection_name,
            database,
            schema,
        } => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("Message must not be empty".to_string());
            }
            let pool = store::open_pool(&db_path).await?;
            let mut session = store::get_session(&pool, &session_id)
                .await?
                .ok_or_else(|| format!("Agent session '{session_id}' not found"))?;

            if connection_id.is_some() {
                session.connection_id = connection_id;
            }
            if connection_name.is_some() {
                session.connection_name = connection_name;
            }
            if database.is_some() {
                session.database = database;
            }
            if schema.is_some() {
                session.schema = schema;
            }

            if session.messages.is_empty() {
                session.title = trimmed.chars().take(60).collect();
            }
            session.sql_proposals.clear();
            if let Some(pending) = session.pending_question.take() {
                if let Some(call_id) = pending.tool_call_id {
                    session.llm_history.push(LlmMessage {
                        role: "tool".to_string(),
                        content: Some(
                            json!({
                                "status": "answered_in_chat",
                                "userMessage": trimmed
                            })
                            .to_string(),
                        ),
                        tool_calls: None,
                        tool_call_id: Some(call_id),
                        name: Some("ask_user".to_string()),
                    });
                }
            }

            let user_msg = AgentMessage {
                id: Uuid::new_v4().to_string(),
                role: "user".to_string(),
                content: trimmed.to_string(),
                created_at: Utc::now().to_rfc3339(),
                steps: Vec::new(),
            };
            session.messages.push(user_msg);
            session.llm_history.push(LlmMessage {
                role: "user".to_string(),
                content: Some(trimmed.to_string()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
            });
            session.updated_at = Utc::now().to_rfc3339();
            store::save_session(&pool, &session).await?;

            run_and_persist(runtime, state, web_session_id, &pool, &mut session).await?;
            serde_json::to_value(session).map_err(|e| e.to_string())
        }
        AgentCommand::AnswerQuestion {
            session_id,
            question_id,
            answers,
            free_text,
        } => {
            let pool = store::open_pool(&db_path).await?;
            let mut session = store::get_session(&pool, &session_id)
                .await?
                .ok_or_else(|| format!("Agent session '{session_id}' not found"))?;

            let pending = session.pending_question.take();
            let tool_call_id = pending
                .as_ref()
                .filter(|q| q.question_id == question_id || question_id.is_empty())
                .and_then(|q| q.tool_call_id.clone());

            let answer_payload = json!({
                "questionId": question_id,
                "answers": answers,
                "freeText": free_text,
            });
            let mut summary_parts: Vec<String> = answers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            if let Some(ref extra) = free_text {
                if !extra.trim().is_empty() {
                    summary_parts.push(extra.trim().to_string());
                }
            }
            let readable = if summary_parts.is_empty() {
                "Ответ отправлен".to_string()
            } else {
                summary_parts.join("\n")
            };

            session.messages.push(AgentMessage {
                id: Uuid::new_v4().to_string(),
                role: "user".to_string(),
                content: readable,
                created_at: Utc::now().to_rfc3339(),
                steps: Vec::new(),
            });

            if let Some(call_id) = tool_call_id {
                session.llm_history.push(LlmMessage {
                    role: "tool".to_string(),
                    content: Some(answer_payload.to_string()),
                    tool_calls: None,
                    tool_call_id: Some(call_id),
                    name: Some("ask_user".to_string()),
                });
            } else {
                session.llm_history.push(LlmMessage {
                    role: "user".to_string(),
                    content: Some(answer_payload.to_string()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                });
            }
            session.updated_at = Utc::now().to_rfc3339();
            store::save_session(&pool, &session).await?;

            run_and_persist(runtime, state, web_session_id, &pool, &mut session).await?;
            serde_json::to_value(session).map_err(|e| e.to_string())
        }
    }
}

async fn run_and_persist(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    web_session_id: Option<Uuid>,
    pool: &sqlx::SqlitePool,
    session: &mut AgentSession,
) -> Result<(), String> {
    let backend = OpenAiCompatibleBackend::from_runtime(runtime, &state.credential_cache)?;
    let (tx, rx) = watch::channel(false);
    {
        let mut map = state
            .agent_cancellations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = map.insert(session.id.clone(), tx) {
            let _ = prev.send(true);
        }
    }

    let executor = RuntimeToolExecutor {
        runtime,
        state,
        web_session_id,
    };

    let outcome = run_agent_turn(session, &backend, &executor, Some(runtime.events.as_ref()), rx).await;

    {
        let mut map = state
            .agent_cancellations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(&session.id);
    }

    if let Err(ref err) = outcome {
        session.phase = AgentPhase::Error;
        session.messages.push(AgentMessage {
            id: Uuid::new_v4().to_string(),
            role: "system".to_string(),
            content: format!("Ошибка агента: {err}"),
            created_at: Utc::now().to_rfc3339(),
            steps: Vec::new(),
        });
        session.updated_at = Utc::now().to_rfc3339();
    }

    let _ = store::save_session(pool, session).await;
    outcome
}

fn cancel_session(state: &ApplicationState, session_id: &str) {
    let tx = {
        let mut map = state
            .agent_cancellations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(session_id)
    };
    if let Some(tx) = tx {
        let _ = tx.send(true);
    }
}
