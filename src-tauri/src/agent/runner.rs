//! Bounded multi-turn execution loop for the embedded Data Discovery Agent.

use super::llm_client::{system_prompt, LlmBackend};
use super::models::{
    AgentMessage, AgentPhase, AgentSession, AgentStreamEvent, AgentToolStep, LlmMessage,
    AGENT_EVENT_NAME,
};
use super::tools::{self, ToolExecutionOutcome};
use crate::runtime::events::RuntimeEvents;
use crate::runtime::{state::ApplicationState, RuntimeContext};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

pub const MAX_AGENT_STEPS: usize = 14;
const MAX_TOOL_OUTPUT_CHARS: usize = 16_000;
const MAX_LLM_HISTORY_CHARS: usize = 90_000;
const KEEP_RECENT_MESSAGES: usize = 10;

/// Compacts older verbose `role: "tool"` messages when total history size grows
/// past `max_total_chars`, preserving the system prompt (index 0) and the most
/// recent turns verbatim so long multi-round sessions stay within context limits.
pub(crate) fn compact_llm_history(history: &mut [LlmMessage], max_total_chars: usize) {
    let total_chars = |msgs: &[LlmMessage]| -> usize {
        msgs.iter()
            .map(|m| {
                m.content.as_deref().map_or(0, str::len)
                    + m.tool_calls
                        .as_ref()
                        .map_or(0, |tc| tc.iter().map(|c| c.function.arguments.len() + 32).sum())
            })
            .sum()
    };

    if total_chars(history) <= max_total_chars || history.len() <= KEEP_RECENT_MESSAGES + 1 {
        return;
    }

    let protected_from = history.len().saturating_sub(KEEP_RECENT_MESSAGES);
    for msg in &mut history[1..protected_from] {
        if msg.role == "tool" {
            if let Some(ref content) = msg.content {
                if content.chars().count() > 600 {
                    let prefix: String = content.chars().take(400).collect();
                    msg.content = Some(format!("{prefix}\n...[compacted earlier tool output]"));
                }
            }
        }
    }
}

fn truncate_tool_output(raw: String) -> String {
    if raw.chars().count() <= MAX_TOOL_OUTPUT_CHARS {
        return raw;
    }
    let prefix: String = raw.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
    format!("{prefix}\n...[truncated for context budget]")
}

fn upsert_sql_proposal(list: &mut Vec<super::models::SqlProposal>, proposal: super::models::SqlProposal) {
    if let Some(existing) = list.iter_mut().find(|item| {
        if proposal.target_kind == "linked_file" {
            item.target_kind == "linked_file"
                && item.folder_id == proposal.folder_id
                && item.relative_path == proposal.relative_path
        } else {
            item.target_kind == proposal.target_kind && item.title == proposal.title
        }
    }) {
        *existing = proposal;
    } else {
        if list.len() >= 8 {
            list.remove(0);
        }
        list.push(proposal);
    }
}

fn flush_cancelled_steps(session: &mut AgentSession, accumulated_steps: &mut Vec<AgentToolStep>) {
    if !accumulated_steps.is_empty() {
        session.messages.push(AgentMessage {
            id: Uuid::new_v4().to_string(),
            role: "system".to_string(),
            content: "Выполнение остановлено пользователем.".to_string(),
            created_at: Utc::now().to_rfc3339(),
            steps: std::mem::take(accumulated_steps),
        });
    }
}

/// Repairs any assistant message whose `tool_calls` lack matching `role: "tool"`
/// responses before the next non-tool message (e.g. after cancellation, crash,
/// or a direct user chat message sent while `AwaitingUser`). Prevents OpenAI /
/// DeepSeek HTTP 400 errors on subsequent turns.
pub(crate) fn ensure_balanced_tool_history(history: &mut Vec<LlmMessage>) {
    let mut i = 0usize;
    while i < history.len() {
        let missing: Vec<(String, String)> = if history[i].role == "assistant" {
            if let Some(ref calls) = history[i].tool_calls {
                if !calls.is_empty() {
                    let mut answered = std::collections::HashSet::new();
                    let mut j = i + 1;
                    while j < history.len() && history[j].role == "tool" {
                        if let Some(ref id) = history[j].tool_call_id {
                            answered.insert(id.clone());
                        }
                        j += 1;
                    }
                    calls
                        .iter()
                        .filter(|c| !answered.contains(&c.id))
                        .map(|c| (c.id.clone(), c.function.name.clone()))
                        .collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        if !missing.is_empty() {
            let mut insert_at = i + 1;
            while insert_at < history.len() && history[insert_at].role == "tool" {
                insert_at += 1;
            }
            for (call_id, name) in missing {
                history.insert(
                    insert_at,
                    LlmMessage {
                        role: "tool".to_string(),
                        content: Some(json!({ "status": "skipped_or_cancelled" }).to_string()),
                        tool_calls: None,
                        tool_call_id: Some(call_id),
                        name: Some(name),
                    },
                );
                insert_at += 1;
            }
            i = insert_at;
        } else {
            i += 1;
        }
    }
}

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        session: &AgentSession,
        tool_call_id: &str,
        tool_name: &str,
        args: &Value,
    ) -> ToolExecutionOutcome;
}

pub struct RuntimeToolExecutor<'a> {
    pub runtime: &'a RuntimeContext,
    pub state: &'a ApplicationState,
    pub web_session_id: Option<Uuid>,
}

#[async_trait]
impl<'a> ToolExecutor for RuntimeToolExecutor<'a> {
    async fn execute(
        &self,
        session: &AgentSession,
        tool_call_id: &str,
        tool_name: &str,
        args: &Value,
    ) -> ToolExecutionOutcome {
        tools::execute_tool(
            self.runtime,
            self.state,
            self.web_session_id,
            session,
            tool_call_id,
            tool_name,
            args,
        )
        .await
    }
}

fn emit_event(events: Option<&dyn RuntimeEvents>, event: AgentStreamEvent) {
    if let Some(bus) = events {
        if let Ok(val) = serde_json::to_value(event) {
            let _ = bus.emit(AGENT_EVENT_NAME, val);
        }
    }
}

pub async fn run_agent_turn(
    session: &mut AgentSession,
    backend: &dyn LlmBackend,
    executor: &dyn ToolExecutor,
    events: Option<&dyn RuntimeEvents>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    if session.llm_history.is_empty() {
        session.llm_history.push(LlmMessage {
            role: "system".to_string(),
            content: Some(system_prompt(session.raw_data_mode)),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        });
    } else if let Some(first) = session.llm_history.first_mut() {
        if first.role == "system" {
            first.content = Some(system_prompt(session.raw_data_mode));
        }
    }
    ensure_balanced_tool_history(&mut session.llm_history);
    compact_llm_history(&mut session.llm_history, MAX_LLM_HISTORY_CHARS);

    let tool_specs = tools::tool_definitions();
    let mut accumulated_steps: Vec<AgentToolStep> = Vec::new();

    session.phase = AgentPhase::Discovering;
    session.updated_at = Utc::now().to_rfc3339();
    emit_event(
        events,
        AgentStreamEvent {
            session_id: session.id.clone(),
            kind: "phase".to_string(),
            phase: session.phase,
            step: None,
            message: None,
            pending_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
            error: None,
        },
    );

    for _step_idx in 0..MAX_AGENT_STEPS {
        if *cancel_rx.borrow() {
            flush_cancelled_steps(session, &mut accumulated_steps);
            session.phase = AgentPhase::Cancelled;
            session.updated_at = Utc::now().to_rfc3339();
            emit_event(
                events,
                AgentStreamEvent {
                    session_id: session.id.clone(),
                    kind: "cancelled".to_string(),
                    phase: AgentPhase::Cancelled,
                    step: None,
                    message: None,
                    pending_question: None,
                    sizing: None,
                    dq_report: None,
                    sql_proposal: None,
                    error: None,
                },
            );
            return Ok(());
        }

        compact_llm_history(&mut session.llm_history, MAX_LLM_HISTORY_CHARS);
        let turn = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    flush_cancelled_steps(session, &mut accumulated_steps);
                    session.phase = AgentPhase::Cancelled;
                    session.updated_at = Utc::now().to_rfc3339();
                    return Ok(());
                }
                backend.complete(&session.llm_history, &tool_specs).await?
            }
            res = backend.complete(&session.llm_history, &tool_specs) => res?,
        };

        if turn.tool_calls.is_empty() {
            let text = turn
                .content
                .unwrap_or_else(|| "Готово.".to_string());
            session.llm_history.push(LlmMessage {
                role: "assistant".to_string(),
                content: Some(text.clone()),
                tool_calls: None,
                tool_call_id: None,
                name: None,
            });
            let msg = AgentMessage {
                id: Uuid::new_v4().to_string(),
                role: "assistant".to_string(),
                content: text,
                created_at: Utc::now().to_rfc3339(),
                steps: std::mem::take(&mut accumulated_steps),
            };
            session.messages.push(msg.clone());
            session.phase = AgentPhase::Completed;
            session.updated_at = Utc::now().to_rfc3339();
            emit_event(
                events,
                AgentStreamEvent {
                    session_id: session.id.clone(),
                    kind: "message".to_string(),
                    phase: AgentPhase::Completed,
                    step: None,
                    message: Some(msg),
                    pending_question: None,
                    sizing: session.latest_sizing.clone(),
                    dq_report: session.latest_dq_report.clone(),
                    sql_proposal: session.latest_sql_proposal.clone(),
                    error: None,
                },
            );
            return Ok(());
        }

        let assistant_msg_idx = session.llm_history.len();
        session.llm_history.push(LlmMessage {
            role: "assistant".to_string(),
            content: turn.content.clone(),
            tool_calls: Some(turn.tool_calls.clone()),
            tool_call_id: None,
            name: None,
        });

        for (call_idx, call) in turn.tool_calls.into_iter().enumerate() {
            if *cancel_rx.borrow() {
                flush_cancelled_steps(session, &mut accumulated_steps);
                session.phase = AgentPhase::Cancelled;
                session.updated_at = Utc::now().to_rfc3339();
                return Ok(());
            }

            let parsed_args: Value =
                serde_json::from_str(&call.function.arguments).unwrap_or_else(|_| json!({}));
            let started = Instant::now();
            let outcome = executor
                .execute(session, &call.id, &call.function.name, &parsed_args)
                .await;
            let duration_ms = started.elapsed().as_millis() as u64;

            let step = AgentToolStep {
                id: Uuid::new_v4().to_string(),
                tool_name: call.function.name.clone(),
                phase: outcome.phase,
                status: outcome.status.clone(),
                summary: outcome.summary.clone(),
                sql: outcome.sql.clone(),
                duration_ms,
                payload: outcome.ui_payload.clone(),
            };
            accumulated_steps.push(step.clone());

            if let Some(sizing) = outcome.sizing.clone() {
                session.latest_sizing = Some(sizing);
            }
            if let Some(dq) = outcome.dq_report.clone() {
                session.latest_dq_report = Some(dq);
            }
            if let Some(proposal) = outcome.sql_proposal.clone() {
                session.latest_sql_proposal = Some(proposal.clone());
                upsert_sql_proposal(&mut session.sql_proposals, proposal);
            }

            session.phase = outcome.phase;
            session.updated_at = Utc::now().to_rfc3339();

            emit_event(
                events,
                AgentStreamEvent {
                    session_id: session.id.clone(),
                    kind: "step".to_string(),
                    phase: outcome.phase,
                    step: Some(step),
                    message: None,
                    pending_question: outcome.pause_question.clone(),
                    sizing: outcome.sizing,
                    dq_report: outcome.dq_report,
                    sql_proposal: outcome.sql_proposal,
                    error: None,
                },
            );

            if let Some(question) = outcome.pause_question {
                // Trim any unexecuted sibling tool_calls after ask_user so llm_history stays protocol-valid.
                if let Some(assistant_msg) = session.llm_history.get_mut(assistant_msg_idx) {
                    if let Some(ref mut calls) = assistant_msg.tool_calls {
                        calls.truncate(call_idx + 1);
                    }
                }
                session.pending_question = Some(question.clone());
                session.phase = AgentPhase::AwaitingUser;
                let msg = AgentMessage {
                    id: Uuid::new_v4().to_string(),
                    role: "assistant".to_string(),
                    content: turn
                        .content
                        .clone()
                        .unwrap_or_else(|| question.summary.clone()),
                    created_at: Utc::now().to_rfc3339(),
                    steps: std::mem::take(&mut accumulated_steps),
                };
                session.messages.push(msg.clone());
                session.updated_at = Utc::now().to_rfc3339();
                emit_event(
                    events,
                    AgentStreamEvent {
                        session_id: session.id.clone(),
                        kind: "question".to_string(),
                        phase: AgentPhase::AwaitingUser,
                        step: None,
                        message: Some(msg),
                        pending_question: Some(question),
                        sizing: session.latest_sizing.clone(),
                        dq_report: session.latest_dq_report.clone(),
                        sql_proposal: session.latest_sql_proposal.clone(),
                        error: None,
                    },
                );
                return Ok(());
            }

            session.llm_history.push(LlmMessage {
                role: "tool".to_string(),
                content: Some(truncate_tool_output(outcome.llm_output.to_string())),
                tool_calls: None,
                tool_call_id: Some(call.id),
                name: Some(call.function.name),
            });
        }
    }

    // Step budget reached: give the LLM one final tool-free synthesis turn so the user
    // receives a complete summary of everything already discovered instead of a hard cutoff.
    let final_text = if !*cancel_rx.borrow() {
        let mut synth_history = session.llm_history.clone();
        synth_history.push(LlmMessage {
            role: "user".to_string(),
            content: Some(
                "Достигнут лимит вызовов инструментов за этот ход. Сформируй краткий итоговый ответ пользователю на основе уже собранных данных и выполненных проверок (без вызова новых инструментов)."
                    .to_string(),
            ),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        });
        match backend.complete(&synth_history, &[]).await {
            Ok(resp) => resp
                .content
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "Достигнут лимит шагов ({MAX_AGENT_STEPS}) за один ход. Напишите «продолжай», если нужно продолжить разведку."
                    )
                }),
            Err(_) => format!(
                "Достигнут лимит шагов ({MAX_AGENT_STEPS}) за один ход. Напишите «продолжай», если нужно продолжить разведку."
            ),
        }
    } else {
        format!(
            "Достигнут лимит шагов ({MAX_AGENT_STEPS}) за один ход. Напишите «продолжай», если нужно продолжить разведку."
        )
    };

    session.llm_history.push(LlmMessage {
        role: "assistant".to_string(),
        content: Some(final_text.clone()),
        tool_calls: None,
        tool_call_id: None,
        name: None,
    });

    let limit_msg = AgentMessage {
        id: Uuid::new_v4().to_string(),
        role: "assistant".to_string(),
        content: final_text,
        created_at: Utc::now().to_rfc3339(),
        steps: accumulated_steps,
    };
    session.messages.push(limit_msg.clone());
    session.phase = AgentPhase::Completed;
    session.updated_at = Utc::now().to_rfc3339();
    emit_event(
        events,
        AgentStreamEvent {
            session_id: session.id.clone(),
            kind: "message".to_string(),
            phase: AgentPhase::Completed,
            step: None,
            message: Some(limit_msg),
            pending_question: None,
            sizing: session.latest_sizing.clone(),
            dq_report: session.latest_dq_report.clone(),
            sql_proposal: session.latest_sql_proposal.clone(),
            error: None,
        },
    );
    Ok(())
}
