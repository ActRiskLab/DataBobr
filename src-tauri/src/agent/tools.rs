//! Tool definitions and execution handlers for the embedded Data Discovery Agent.

use super::code_discovery;
use super::models::{
    AgentPendingQuestion, AgentPhase, AgentQuestionItem, AgentQuestionOption, AgentSession,
    JoinAuditMetric, SqlProposal, VolumeTier,
};
use super::profiler;
use super::sizing;
use crate::ai_activity::{self, AiActivityEvent};
use crate::ai_approval::{self, PendingApproval};
use crate::application::metadata::driver_and_params;
use crate::catalog_cache;
use crate::config::{self, AppConfig};
use crate::drivers::driver_trait::SqlDialect;
use crate::models::AccessMode;
use crate::runtime::{state::ApplicationState, RuntimeContext};
use crate::shared_canvas::{self, UpdateSharedCanvasRequest};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PROBE_TIMEOUT_SECS: u64 = 30;
const PROBE_DEFAULT_LIMIT: u32 = 200;

pub struct ToolExecutionOutcome {
    pub phase: AgentPhase,
    pub status: String,
    pub summary: String,
    pub sql: Option<String>,
    pub llm_output: Value,
    pub ui_payload: Option<Value>,
    pub pause_question: Option<AgentPendingQuestion>,
    pub sizing: Option<super::models::VolumeAssessment>,
    pub dq_report: Option<super::models::DqReport>,
    pub sql_proposal: Option<SqlProposal>,
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool_spec(
            "search_catalog",
            "Search cached OpenMetadata tables, glossary terms, tags, and Confluence documentation offline.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keyword, table name, metric, or business term" },
                    "limit": { "type": "integer", "description": "Max hits (1-30, default 12)" }
                },
                "required": ["query"]
            }),
        ),
        tool_spec(
            "lookup_table_catalog",
            "Fetch cached OpenMetadata metadata (columns, PII tags, owners, upstream/downstream lineage) and linked Confluence pages for a specific table.",
            json!({
                "type": "object",
                "properties": {
                    "table": { "type": "string" },
                    "schema": { "type": "string" },
                    "database": { "type": "string" }
                },
                "required": ["table"]
            }),
        ),
        tool_spec(
            "list_workspace_scripts",
            "List linked folder scripts (.sql, .py, .yml, .md, .ipynb) and saved SQL queries in the workspace.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_spec(
            "search_scripts",
            "Search across linked workspace .sql/.py/.yml/.md scripts and saved queries to find writers (INSERT/CREATE/MERGE/to_sql) and readers (FROM/JOIN) of a table or term.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Table name, column, or snippet to search" },
                    "extensions": { "type": "array", "items": { "type": "string" }, "description": "Optional extensions filter e.g. ['sql', 'py']" },
                    "limit": { "type": "integer", "description": "Max matches (default 30)" }
                },
                "required": ["query"]
            }),
        ),
        tool_spec(
            "read_script",
            "Read lines of a workspace script (.sql, .py, .yml, .md) inside an approved linked folder plus optional git diff.",
            json!({
                "type": "object",
                "properties": {
                    "folder_id": { "type": "string" },
                    "relative_path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["folder_id", "relative_path"]
            }),
        ),
        tool_spec(
            "list_schemas",
            "List schemas available in the active database connection.",
            json!({
                "type": "object",
                "properties": {
                    "database": { "type": "string" }
                }
            }),
        ),
        tool_spec(
            "list_tables",
            "List tables in the active database connection and schema.",
            json!({
                "type": "object",
                "properties": {
                    "schema": { "type": "string" },
                    "database": { "type": "string" }
                }
            }),
        ),
        tool_spec(
            "describe_table",
            "Describe a live table's columns, foreign keys, indexes, approximate row count, and cached OpenMetadata/Confluence catalog context.",
            json!({
                "type": "object",
                "properties": {
                    "table": { "type": "string" },
                    "schema": { "type": "string" },
                    "database": { "type": "string" }
                },
                "required": ["table"]
            }),
        ),
        tool_spec(
            "estimate_volume",
            "MANDATORY Preflight Sizing Gate: estimate table approximate row counts, partition info, and EXPLAIN plan cost/rows WITHOUT executing the query.",
            json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "SQL query to size before running" },
                    "schema": { "type": "string" }
                },
                "required": ["sql"]
            }),
        ),
        tool_spec(
            "run_probe_query",
            "Execute a silent read-only exploratory SQL query with automatic Preflight Sizing check and Aggregates-Only privacy filtering (or bounded Raw Sample if enabled by user).",
            json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string" },
                    "limit": { "type": "integer", "description": "Row cap (default 200)" },
                    "allow_large_scan": { "type": "boolean", "description": "Set true ONLY after user explicitly confirmed scanning a large table" }
                },
                "required": ["sql"]
            }),
        ),
        tool_spec(
            "profile_dataset",
            "Run automated Data Quality profiling (row count, per-column non-null %, distinct count, duplicate key groups, optional JOIN fan-out audit, and OpenMetadata criticality heuristics) over a SELECT query.",
            json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "Target SELECT query to profile" },
                    "target_label": { "type": "string", "description": "Short table or mart label" },
                    "key_columns": { "type": "array", "items": { "type": "string" }, "description": "Optional grain/key columns to check uniqueness" },
                    "base_sql": { "type": "string", "description": "Optional base table SELECT to compare row counts for JOIN fan-out / row-loss audit" },
                    "join_check_column": { "type": "string", "description": "Optional right-side joined column (e.g. manager_name, region_name) whose NULL % measures LEFT JOIN unmatched rate" },
                    "max_rows_scope": { "type": "integer", "description": "Optional row cap for heavy queries (default 100000 when table is large)" }
                },
                "required": ["sql"]
            }),
        ),
        tool_spec(
            "ask_user",
            "Pause execution and ask the analyst structured clarifying questions (grain, join rules, filters, heavy-table scope, or critical completeness thresholds).",
            json!({
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "Brief header for the clarification card" },
                    "hypothesis": { "type": "string", "description": "Current working hypothesis from Discovery/Probing" },
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "prompt": { "type": "string" },
                                "allow_free_text": { "type": "boolean" },
                                "options": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "type": "string" },
                                            "value": { "type": "string" },
                                            "description": { "type": "string" }
                                        },
                                        "required": ["label", "value"]
                                    }
                                }
                            },
                            "required": ["id", "prompt"]
                        }
                    }
                },
                "required": ["summary", "questions"]
            }),
        ),
        tool_spec(
            "write_canvas_sql",
            "Propose clean target SQL and publish it to the user's SQL editor Shared Canvas without automatically overwriting unsaved tabs.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "sql": { "type": "string" }
                },
                "required": ["sql"]
            }),
        ),
        tool_spec(
            "propose_script_diff",
            "Propose an update to an existing .sql or .py file in an approved linked folder. The user reviews the diff and explicitly clicks Apply.",
            json!({
                "type": "object",
                "properties": {
                    "folder_id": { "type": "string" },
                    "relative_path": { "type": "string" },
                    "title": { "type": "string" },
                    "updated_content": { "type": "string" }
                },
                "required": ["folder_id", "relative_path", "updated_content"]
            }),
        ),
        tool_spec(
            "run_target_query",
            "Execute the target SQL under DataBobr's 4-tier access engine (read_only, sandbox_write, approve_for_me with GUI Approval Modal, full_access).",
            json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["sql"]
            }),
        ),
    ]
}

fn tool_spec(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters
        }
    })
}

pub async fn execute_tool(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    tool_call_id: &str,
    tool_name: &str,
    args: &Value,
) -> ToolExecutionOutcome {
    let config = crate::application::persistence::load_config(runtime);
    match tool_name {
        "search_catalog" => handle_search_catalog(args).await,
        "lookup_table_catalog" => handle_lookup_table_catalog(session, args).await,
        "list_workspace_scripts" => handle_list_workspace_scripts(runtime, session).await,
        "search_scripts" => handle_search_scripts(runtime, session, args).await,
        "read_script" => handle_read_script(runtime, args),
        "list_schemas" => handle_list_schemas(runtime, web_session_id, session, args).await,
        "list_tables" => handle_list_tables(runtime, web_session_id, session, args).await,
        "describe_table" => handle_describe_table(runtime, web_session_id, session, args).await,
        "estimate_volume" => handle_estimate_volume(runtime, web_session_id, session, args).await,
        "run_probe_query" => {
            handle_run_probe_query(runtime, web_session_id, session, &config, args).await
        }
        "profile_dataset" => {
            handle_profile_dataset(runtime, web_session_id, session, args).await
        }
        "ask_user" => handle_ask_user(tool_call_id, args),
        "write_canvas_sql" => handle_write_canvas_sql(runtime, state, session, args).await,
        "propose_script_diff" => handle_propose_script_diff(runtime, args),
        "run_target_query" => {
            handle_run_target_query(runtime, state, web_session_id, session, &config, args).await
        }
        other => ToolExecutionOutcome {
            phase: AgentPhase::Error,
            status: "error".to_string(),
            summary: format!("Unknown tool '{other}'"),
            sql: None,
            llm_output: json!({ "error": format!("Unknown tool '{other}'") }),
            ui_payload: None,
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
    }
}

async fn handle_search_catalog(args: &Value) -> ToolExecutionOutcome {
    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(12);
    match catalog_cache::search_catalog(query, limit).await {
        Ok(hits) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!("Catalog search '{}': {} hits", query, hits.len()),
            sql: None,
            llm_output: json!({ "hits": hits }),
            ui_payload: Some(json!({ "hitCount": hits.len() })),
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "Catalog search failed", err, None),
    }
}

async fn handle_lookup_table_catalog(session: &AgentSession, args: &Value) -> ToolExecutionOutcome {
    let table = args.get("table").and_then(Value::as_str).unwrap_or("");
    let schema = args
        .get("schema")
        .and_then(Value::as_str)
        .or(session.schema.as_deref());
    let database = args
        .get("database")
        .and_then(Value::as_str)
        .or(session.database.as_deref());
    match catalog_cache::lookup_table(database, schema, table).await {
        Ok(enrichment) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!(
                "Catalog lookup '{table}': table={}, confluence={}",
                enrichment.table.is_some(),
                enrichment.confluence_docs.len()
            ),
            sql: None,
            llm_output: serde_json::to_value(&enrichment).unwrap_or(Value::Null),
            ui_payload: None,
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "Catalog lookup failed", err, None),
    }
}

async fn handle_list_workspace_scripts(
    runtime: &RuntimeContext,
    session: &AgentSession,
) -> ToolExecutionOutcome {
    match code_discovery::list_workspace_scripts(
        runtime.paths.config_dir(),
        session.connection_id.as_deref(),
    )
    .await
    {
        Ok(scripts) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!("Workspace scripts discovered: {}", scripts.len()),
            sql: None,
            llm_output: json!({ "scripts": scripts }),
            ui_payload: Some(json!({ "count": scripts.len() })),
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "List scripts failed", err, None),
    }
}

async fn handle_search_scripts(
    runtime: &RuntimeContext,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(30);
    let extensions: Option<Vec<String>> = args
        .get("extensions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });

    match code_discovery::search_workspace_scripts(
        runtime.paths.config_dir(),
        session.connection_id.as_deref(),
        query,
        extensions.as_deref(),
        limit,
    )
    .await
    {
        Ok(hits) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!("Code search '{}': {} matches", query, hits.len()),
            sql: None,
            llm_output: json!({ "matches": hits }),
            ui_payload: Some(json!({ "matchCount": hits.len() })),
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "Code search failed", err, None),
    }
}

fn handle_read_script(runtime: &RuntimeContext, args: &Value) -> ToolExecutionOutcome {
    let folder_id = args.get("folder_id").and_then(Value::as_str).unwrap_or("");
    let relative_path = args
        .get("relative_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);

    match code_discovery::read_workspace_script(
        runtime.paths.config_dir(),
        folder_id,
        relative_path,
        start_line,
        end_line,
    ) {
        Ok(res) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!(
                "Read {} (lines {}-{} of {})",
                res.relative_path, res.start_line, res.end_line, res.total_lines
            ),
            sql: None,
            llm_output: serde_json::to_value(&res).unwrap_or(Value::Null),
            ui_payload: Some(json!({ "path": res.relative_path, "hasGitDiff": res.git_diff.is_some() })),
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "Read script blocked/failed", err, None),
    }
}

async fn handle_list_schemas(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Discovering,
            "No active connection",
            "Select a database connection before listing schemas.".to_string(),
            None,
        );
    };
    let database = args
        .get("database")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| session.database.clone());

    let (driver, params) = match driver_and_params(runtime, web_session_id, conn_id, database).await
    {
        Ok(pair) => pair,
        Err(err) => return err_outcome(AgentPhase::Discovering, "Connection failed", err, None),
    };

    match driver.get_schemas(&params).await {
        Ok(schemas) => ToolExecutionOutcome {
            phase: AgentPhase::Discovering,
            status: "ok".to_string(),
            summary: format!("Found {} schemas", schemas.len()),
            sql: None,
            llm_output: json!({ "schemas": schemas }),
            ui_payload: Some(json!({ "count": schemas.len() })),
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        },
        Err(err) => err_outcome(AgentPhase::Discovering, "Failed to list schemas", err, None),
    }
}

async fn handle_list_tables(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Discovering,
            "No active connection",
            "Select a database connection before listing tables.".to_string(),
            None,
        );
    };
    let database = args
        .get("database")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| session.database.clone());
    let schema = args
        .get("schema")
        .and_then(Value::as_str)
        .or(session.schema.as_deref());

    let (driver, params) = match driver_and_params(runtime, web_session_id, conn_id, database).await
    {
        Ok(pair) => pair,
        Err(err) => return err_outcome(AgentPhase::Discovering, "Connection failed", err, None),
    };

    match driver.get_tables(&params, schema).await {
        Ok(tables) => {
            let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
            ToolExecutionOutcome {
                phase: AgentPhase::Discovering,
                status: "ok".to_string(),
                summary: format!("Found {} tables", names.len()),
                sql: None,
                llm_output: json!({ "tables": names }),
                ui_payload: Some(json!({ "count": names.len() })),
                pause_question: None,
                sizing: None,
                dq_report: None,
                sql_proposal: None,
            }
        }
        Err(err) => err_outcome(AgentPhase::Discovering, "Failed to list tables", err, None),
    }
}

async fn handle_describe_table(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Discovering,
            "No active connection",
            "Select a database connection before describing tables.".to_string(),
            None,
        );
    };
    let table = args.get("table").and_then(Value::as_str).unwrap_or("");
    let database = args
        .get("database")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| session.database.clone());
    let schema = args
        .get("schema")
        .and_then(Value::as_str)
        .or(session.schema.as_deref());

    let (driver, params) =
        match driver_and_params(runtime, web_session_id, conn_id, database.clone()).await {
            Ok(pair) => pair,
            Err(err) => return err_outcome(AgentPhase::Discovering, "Connection failed", err, None),
        };

    let (columns, fks, indexes, approx_rows, catalog) = tokio::join!(
        driver.get_columns(&params, table, schema),
        driver.get_foreign_keys(&params, table, schema),
        driver.get_indexes(&params, table, schema),
        driver.get_approximate_row_count(&params, table, schema),
        catalog_cache::lookup_table(database.as_deref(), schema, table),
    );

    let cols = match columns {
        Ok(c) => c,
        Err(err) => return err_outcome(AgentPhase::Discovering, "Describe failed", err, None),
    };

    let exists = !cols.is_empty();
    let mut effective_approx = approx_rows.ok().flatten();
    let (cat_rows, is_partitioned, partition_hint) = if exists {
        sizing::lookup_catalog_table_stats(driver.as_ref(), &params, schema, table).await
    } else {
        (None, false, None)
    };
    if effective_approx.is_none() {
        effective_approx = cat_rows;
    }

    let note = if exists {
        None
    } else {
        Some(format!(
            "Table '{}' was not found in schema {:?}. Call list_schemas / list_tables to locate the right schema.",
            table, schema
        ))
    };

    let output = json!({
        "exists": exists,
        "table": table,
        "schema": schema,
        "note": note,
        "approximateRows": effective_approx,
        "isPartitioned": is_partitioned,
        "partitionHint": partition_hint,
        "columns": cols,
        "foreignKeys": fks.unwrap_or_default(),
        "indexes": indexes.unwrap_or_default(),
        "catalogMetadata": catalog.ok()
    });

    ToolExecutionOutcome {
        phase: AgentPhase::Discovering,
        status: if exists { "ok" } else { "warning" }.to_string(),
        summary: if exists {
            format!("Described '{table}'")
        } else {
            format!("Table '{table}' not found in schema {:?}", schema)
        },
        sql: None,
        llm_output: output,
        ui_payload: None,
        pause_question: None,
        sizing: None,
        dq_report: None,
        sql_proposal: None,
    }
}

async fn handle_estimate_volume(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Sizing,
            "No active connection",
            "Select a database connection first.".to_string(),
            None,
        );
    };
    let sql = args.get("sql").and_then(Value::as_str).unwrap_or("").trim();
    if sql.is_empty() {
        return err_outcome(
            AgentPhase::Sizing,
            "Missing SQL",
            "estimate_volume requires a non-empty sql argument".to_string(),
            None,
        );
    }
    let schema = args
        .get("schema")
        .and_then(Value::as_str)
        .or(session.schema.as_deref());

    let (driver, params) =
        match driver_and_params(runtime, web_session_id, conn_id, session.database.clone()).await {
            Ok(pair) => pair,
            Err(err) => return err_outcome(AgentPhase::Sizing, "Connection failed", err, Some(sql.to_string())),
        };

    let assessment = sizing::assess_volume(driver.as_ref(), &params, sql, schema).await;
    let status = if assessment.tier == VolumeTier::Large {
        "warning"
    } else {
        "ok"
    };
    let summary = format!(
        "Sizing {:?}: est_rows={:?}, est_cost={:?}",
        assessment.tier, assessment.estimated_rows, assessment.estimated_cost
    );

    ToolExecutionOutcome {
        phase: AgentPhase::Sizing,
        status: status.to_string(),
        summary,
        sql: Some(sql.to_string()),
        llm_output: serde_json::to_value(&assessment).unwrap_or(Value::Null),
        ui_payload: Some(serde_json::to_value(&assessment).unwrap_or(Value::Null)),
        pause_question: None,
        sizing: Some(assessment),
        dq_report: None,
        sql_proposal: None,
    }
}

async fn handle_run_probe_query(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    config: &AppConfig,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Probing,
            "No active connection",
            "Select a database connection first.".to_string(),
            None,
        );
    };
    let sql = args.get("sql").and_then(Value::as_str).unwrap_or("").trim();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(1, 1000))
        .unwrap_or(PROBE_DEFAULT_LIMIT);
    let allow_large_scan = args
        .get("allow_large_scan")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (driver, params) =
        match driver_and_params(runtime, web_session_id, conn_id, session.database.clone()).await {
            Ok(pair) => pair,
            Err(err) => return err_outcome(AgentPhase::Probing, "Connection failed", err, Some(sql.to_string())),
        };

    let kind = crate::application::read_only::classify_query(driver.as_ref(), &params, sql).await;
    if kind != "select" {
        return ToolExecutionOutcome {
            phase: AgentPhase::Probing,
            status: "blocked".to_string(),
            summary: format!("Probe blocked: non-SELECT query ({kind})"),
            sql: Some(sql.to_string()),
            llm_output: json!({
                "blocked": true,
                "reason": "run_probe_query only executes strictly read-only SELECT statements. Use run_target_query for write operations."
            }),
            ui_payload: None,
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        };
    }

    // Automatic Preflight Sizing Gate before executing exploratory probes.
    let assessment =
        sizing::assess_volume(driver.as_ref(), &params, sql, session.schema.as_deref()).await;
    if assessment.tier == VolumeTier::Large
        && !assessment.has_row_limit
        && !assessment.has_partition_filter
        && !allow_large_scan
    {
        return ToolExecutionOutcome {
            phase: AgentPhase::Sizing,
            status: "warning".to_string(),
            summary: "Preflight Sizing Gate paused large unbounded probe".to_string(),
            sql: Some(sql.to_string()),
            llm_output: json!({
                "pausedBySizingGate": true,
                "sizing": assessment,
                "instruction": "The query targets a large table without a partition/date filter or LIMIT. Either add a narrow date/partition filter or LIMIT, or call ask_user to confirm scanning scope with the analyst."
            }),
            ui_payload: Some(serde_json::to_value(&assessment).unwrap_or(Value::Null)),
            pause_question: None,
            sizing: Some(assessment),
            dq_report: None,
            sql_proposal: None,
        };
    }

    let started = Instant::now();
    let exec_result = tokio::time::timeout(
        Duration::from_secs(PROBE_TIMEOUT_SECS),
        driver.execute_read_only_query(&params, sql, Some(limit), 1, session.schema.as_deref()),
    )
    .await;

    let query_result = match exec_result {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            log_agent_activity(runtime, config, session, "agent.run_probe_query", Some(sql), Some(kind), started.elapsed().as_millis() as u64, "error", None, Some(err.clone()));
            return err_outcome(AgentPhase::Probing, "Probe SQL error", err, Some(sql.to_string()));
        }
        Err(_) => {
            let msg = format!("Probe timed out after {PROBE_TIMEOUT_SECS}s — add a tighter filter or LIMIT.");
            log_agent_activity(runtime, config, session, "agent.run_probe_query", Some(sql), Some(kind), started.elapsed().as_millis() as u64, "timeout", None, Some(msg.clone()));
            return err_outcome(AgentPhase::Probing, "Probe timed out", msg, Some(sql.to_string()));
        }
    };

    let pii_cols = collect_pii_columns_for_sql(session, sql).await;
    let masking_patterns = config.column_masking_patterns.as_deref().unwrap_or(&[]);
    let formatted = profiler::format_query_result_for_llm(
        &query_result,
        session.raw_data_mode,
        &pii_cols,
        masking_patterns,
    );

    log_agent_activity(
        runtime,
        config,
        session,
        "agent.run_probe_query",
        Some(sql),
        Some(kind),
        started.elapsed().as_millis() as u64,
        "ok",
        Some(query_result.rows.len()),
        None,
    );

    ToolExecutionOutcome {
        phase: AgentPhase::Probing,
        status: "ok".to_string(),
        summary: format!(
            "Probe returned {} rows ({})",
            query_result.rows.len(),
            if session.raw_data_mode {
                "raw sample"
            } else {
                "aggregates only"
            }
        ),
        sql: Some(sql.to_string()),
        llm_output: formatted.clone(),
        ui_payload: Some(formatted),
        pause_question: None,
        sizing: Some(assessment),
        dq_report: None,
        sql_proposal: None,
    }
}

async fn handle_profile_dataset(
    runtime: &RuntimeContext,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Auditing,
            "No active connection",
            "Select a database connection first.".to_string(),
            None,
        );
    };
    let sql = args.get("sql").and_then(Value::as_str).unwrap_or("").trim();
    let target_label = args
        .get("target_label")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "Target Query".to_string());
    let key_columns: Vec<String> = args
        .get("key_columns")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let base_sql = args
        .get("base_sql")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let join_check_column = args
        .get("join_check_column")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let requested_scope = args
        .get("max_rows_scope")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(100, 1_000_000));

    let (driver, params) =
        match driver_and_params(runtime, web_session_id, conn_id, session.database.clone()).await {
            Ok(pair) => pair,
            Err(err) => return err_outcome(AgentPhase::Auditing, "Connection failed", err, Some(sql.to_string())),
        };
    let dialect = driver.manifest().capabilities.sql_dialect;

    // Sizing gate decides safe profiling scope automatically for heavy marts.
    let assessment =
        sizing::assess_volume(driver.as_ref(), &params, sql, session.schema.as_deref()).await;
    let effective_scope = match requested_scope {
        Some(n) => Some(n),
        None if assessment.tier == VolumeTier::Large => Some(100_000),
        None => None,
    };

    // Fetch schema columns with LIMIT 1 read-only probe.
    let probe_cols = match driver
        .execute_read_only_query(&params, sql, Some(1), 1, session.schema.as_deref())
        .await
    {
        Ok(res) => res.columns,
        Err(err) => return err_outcome(AgentPhase::Auditing, "Failed to inspect columns", err, Some(sql.to_string())),
    };

    let profile_sql = match profiler::build_dq_profile_sql(sql, dialect, &probe_cols, effective_scope) {
        Ok(q) => q,
        Err(err) => return err_outcome(AgentPhase::Auditing, "DQ SQL build failed", err, Some(sql.to_string())),
    };

    let mut used_profile_sql = profile_sql.clone();
    let profile_res = match tokio::time::timeout(
        Duration::from_secs(PROBE_TIMEOUT_SECS),
        driver.execute_read_only_query(&params, &profile_sql, Some(1), 1, session.schema.as_deref()),
    )
    .await
    {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            let lower_err = err.to_ascii_lowercase();
            let is_distinct_type_err = lower_err.contains("equality operator")
                || lower_err.contains("comparison function")
                || lower_err.contains("could not identify");
            if is_distinct_type_err {
                if let Ok(safe_sql) = profiler::build_dq_profile_sql_safe_distinct(
                    sql,
                    dialect,
                    &probe_cols,
                    effective_scope,
                ) {
                    used_profile_sql = safe_sql.clone();
                    match tokio::time::timeout(
                        Duration::from_secs(PROBE_TIMEOUT_SECS),
                        driver.execute_read_only_query(
                            &params,
                            &safe_sql,
                            Some(1),
                            1,
                            session.schema.as_deref(),
                        ),
                    )
                    .await
                    {
                        Ok(Ok(res)) => res,
                        Ok(Err(err2)) => {
                            return err_outcome(
                                AgentPhase::Auditing,
                                "DQ profile execution failed",
                                err2,
                                Some(safe_sql),
                            )
                        }
                        Err(_) => {
                            return err_outcome(
                                AgentPhase::Auditing,
                                "DQ profile timed out",
                                "Profiling timed out — pass a smaller max_rows_scope or date filter.".to_string(),
                                Some(safe_sql),
                            )
                        }
                    }
                } else {
                    return err_outcome(
                        AgentPhase::Auditing,
                        "DQ profile execution failed",
                        err,
                        Some(profile_sql),
                    );
                }
            } else {
                return err_outcome(
                    AgentPhase::Auditing,
                    "DQ profile execution failed",
                    err,
                    Some(profile_sql),
                );
            }
        }
        Err(_) => {
            return err_outcome(
                AgentPhase::Auditing,
                "DQ profile timed out",
                "Profiling timed out — pass a smaller max_rows_scope or date filter.".to_string(),
                Some(profile_sql),
            )
        }
    };

    let first_row = profile_res.rows.first();
    let total_rows = first_row
        .and_then(|r| r.first())
        .and_then(json_to_u64)
        .unwrap_or(0);

    let mut raw_metrics = Vec::new();
    for (idx, col) in probe_cols.iter().take(24).enumerate() {
        let nn = first_row
            .and_then(|r| r.get(1 + idx * 2))
            .and_then(json_to_u64)
            .unwrap_or(0);
        let dist = first_row
            .and_then(|r| r.get(2 + idx * 2))
            .and_then(json_to_u64);
        raw_metrics.push((col.clone(), nn, dist));
    }

    let duplicate_key_groups = if !key_columns.is_empty() {
        if let Ok(dup_sql) =
            profiler::build_duplicate_key_sql(sql, dialect, &key_columns, effective_scope)
        {
            driver
                .execute_read_only_query(&params, &dup_sql, Some(1), 1, session.schema.as_deref())
                .await
                .ok()
                .and_then(|r| r.rows.first().and_then(|row| row.first()).and_then(json_to_u64))
        } else {
            None
        }
    } else {
        None
    };

    let join_audit = if let Some(b_sql) = base_sql {
        let base_count_sql = format!(
            "SELECT COUNT(*) FROM ({}) AS _base_cnt",
            b_sql.trim().trim_end_matches(';')
        );
        if let Ok(res) = driver
            .execute_read_only_query(&params, &base_count_sql, Some(1), 1, session.schema.as_deref())
            .await
        {
            let base_rows = res
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(json_to_u64)
                .unwrap_or(0);
            let fan_out_ratio = if base_rows == 0 {
                1.0
            } else {
                ((total_rows as f64) * 100.0 / (base_rows as f64)).round() / 100.0
            };
            let mut warnings = Vec::new();
            if fan_out_ratio > 1.05 {
                warnings.push(format!("Potential JOIN fan-out ({fan_out_ratio:.2}x)"));
            }
            let unmatched_pct = if let Some(chk_col) = join_check_column {
                raw_metrics
                    .iter()
                    .find(|(c, _, _)| c.eq_ignore_ascii_case(chk_col))
                    .map(|(_, nn, _)| {
                        if total_rows == 0 {
                            0.0
                        } else {
                            let nulls = total_rows.saturating_sub(*nn);
                            ((nulls as f64) * 1000.0 / (total_rows as f64)).round() / 10.0
                        }
                    })
            } else if base_rows > 0 && total_rows < base_rows {
                let lost = base_rows - total_rows;
                let pct = ((lost as f64) * 1000.0 / (base_rows as f64)).round() / 10.0;
                if pct >= 2.0 {
                    warnings.push(format!("Dropped {pct:.1}% of base rows ({base_rows} -> {total_rows})"));
                }
                Some(pct)
            } else if base_rows > 0 && total_rows == base_rows {
                Some(0.0)
            } else {
                None
            };
            Some(JoinAuditMetric {
                base_rows,
                result_rows: total_rows,
                fan_out_ratio,
                unmatched_pct,
                warnings,
            })
        } else {
            None
        }
    } else {
        None
    };

    let (lookup_schema, lookup_table_name) = match target_label.rsplit_once('.') {
        Some((s, t)) if !s.trim().is_empty() && !t.trim().is_empty() => (Some(s.trim()), t.trim()),
        _ => (session.schema.as_deref(), target_label.as_str()),
    };
    let enrichment = catalog_cache::lookup_table(
        session.database.as_deref(),
        lookup_schema,
        lookup_table_name,
    )
    .await
    .ok();

    let scope_note = effective_scope.map(|n| format!("Sampled up to {n} rows (Preflight Sizing)"));
    let report = profiler::build_dq_report(
        target_label,
        total_rows,
        scope_note,
        key_columns,
        duplicate_key_groups,
        raw_metrics,
        enrichment.as_ref(),
        join_audit,
    );

    ToolExecutionOutcome {
        phase: AgentPhase::Auditing,
        status: "ok".to_string(),
        summary: format!(
            "DQ audit complete: {} rows, {} columns, {} criticality ideas",
            report.row_count,
            report.columns.len(),
            report.criticality_ideas.len()
        ),
        sql: Some(used_profile_sql),
        llm_output: serde_json::to_value(&report).unwrap_or(Value::Null),
        ui_payload: Some(serde_json::to_value(&report).unwrap_or(Value::Null)),
        pause_question: None,
        sizing: Some(assessment),
        dq_report: Some(report),
        sql_proposal: None,
    }
}

fn handle_ask_user(tool_call_id: &str, args: &Value) -> ToolExecutionOutcome {
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Clarification needed")
        .to_string();
    let hypothesis = args
        .get("hypothesis")
        .and_then(Value::as_str)
        .map(str::to_string);

    let questions: Vec<AgentQuestionItem> = args
        .get("questions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, item)| {
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("q{}", idx + 1));
                    let prompt = item
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or("Please clarify")
                        .to_string();
                    let allow_free_text = item
                        .get("allow_free_text")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let options = item
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|opts| {
                            opts.iter()
                                .filter_map(|o| {
                                    let label = o.get("label").and_then(Value::as_str)?.to_string();
                                    let value = o
                                        .get("value")
                                        .and_then(Value::as_str)
                                        .unwrap_or(&label)
                                        .to_string();
                                    let description = o
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    Some(AgentQuestionOption {
                                        label,
                                        value,
                                        description,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    AgentQuestionItem {
                        id,
                        prompt,
                        options,
                        allow_free_text,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let pending = AgentPendingQuestion {
        question_id: Uuid::new_v4().to_string(),
        summary: summary.clone(),
        hypothesis,
        questions,
        tool_call_id: Some(tool_call_id.to_string()),
    };

    ToolExecutionOutcome {
        phase: AgentPhase::AwaitingUser,
        status: "ok".to_string(),
        summary,
        sql: None,
        llm_output: json!({ "status": "awaiting_user_answer" }),
        ui_payload: Some(serde_json::to_value(&pending).unwrap_or(Value::Null)),
        pause_question: Some(pending),
        sizing: None,
        dq_report: None,
        sql_proposal: None,
    }
}

async fn handle_write_canvas_sql(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    session: &AgentSession,
    args: &Value,
) -> ToolExecutionOutcome {
    let sql = args.get("sql").and_then(Value::as_str).unwrap_or("").to_string();
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Agent Draft SQL")
        .to_string();

    let req = UpdateSharedCanvasRequest {
        connection_id: session.connection_id.clone(),
        connection_name: session.connection_name.clone(),
        database: session.database.clone(),
        title: Some(title.clone()),
        sql: Some(sql.clone()),
        last_result: None,
        source: Some("agent".to_string()),
    };
    let _ = shared_canvas::apply_update(&state.shared_canvas, Some(&runtime.events), req).await;

    let proposal = SqlProposal {
        id: Uuid::new_v4().to_string(),
        title: title.clone(),
        sql: sql.clone(),
        target_kind: "canvas".to_string(),
        folder_id: None,
        relative_path: None,
        expected_version: None,
        original_content: None,
        updated_content: None,
    };

    ToolExecutionOutcome {
        phase: AgentPhase::Executing,
        status: "ok".to_string(),
        summary: format!("Published SQL proposal '{title}' to Shared Canvas"),
        sql: Some(sql),
        llm_output: json!({ "published": true, "title": title }),
        ui_payload: Some(serde_json::to_value(&proposal).unwrap_or(Value::Null)),
        pause_question: None,
        sizing: None,
        dq_report: None,
        sql_proposal: Some(proposal),
    }
}

fn handle_propose_script_diff(runtime: &RuntimeContext, args: &Value) -> ToolExecutionOutcome {
    let folder_id = args.get("folder_id").and_then(Value::as_str).unwrap_or("");
    let relative_path = args
        .get("relative_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(relative_path)
        .to_string();
    let updated_content = args
        .get("updated_content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match code_discovery::read_workspace_script(
        runtime.paths.config_dir(),
        folder_id,
        relative_path,
        Some(1),
        Some(10_000),
    ) {
        Ok(current) => {
            let proposal = SqlProposal {
                id: Uuid::new_v4().to_string(),
                title: title.clone(),
                sql: updated_content.clone(),
                target_kind: "linked_file".to_string(),
                folder_id: Some(folder_id.to_string()),
                relative_path: Some(relative_path.to_string()),
                expected_version: Some(current.version),
                original_content: Some(current.content),
                updated_content: Some(updated_content),
            };
            ToolExecutionOutcome {
                phase: AgentPhase::Executing,
                status: "ok".to_string(),
                summary: format!("Proposed diff for '{relative_path}' (awaiting user apply)"),
                sql: None,
                llm_output: json!({
                    "proposed": true,
                    "path": relative_path,
                    "note": "File was NOT overwritten automatically; user can review and click Apply."
                }),
                ui_payload: Some(serde_json::to_value(&proposal).unwrap_or(Value::Null)),
                pause_question: None,
                sizing: None,
                dq_report: None,
                sql_proposal: Some(proposal),
            }
        }
        Err(err) => err_outcome(AgentPhase::Executing, "Cannot read target script", err, None),
    }
}

async fn handle_run_target_query(
    runtime: &RuntimeContext,
    state: &ApplicationState,
    web_session_id: Option<Uuid>,
    session: &AgentSession,
    config: &AppConfig,
    args: &Value,
) -> ToolExecutionOutcome {
    let Some(conn_id) = session.connection_id.as_deref() else {
        return err_outcome(
            AgentPhase::Executing,
            "No active connection",
            "Select a database connection first.".to_string(),
            None,
        );
    };
    let mut sql = args
        .get("sql")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).clamp(1, 1000))
        .unwrap_or(PROBE_DEFAULT_LIMIT);

    let (driver, params) =
        match driver_and_params(runtime, web_session_id, conn_id, session.database.clone()).await {
            Ok(pair) => pair,
            Err(err) => return err_outcome(AgentPhase::Executing, "Connection failed", err, Some(sql)),
        };

    let capabilities = driver.manifest().capabilities.clone();
    let kind = crate::application::read_only::classify_query(driver.as_ref(), &params, &sql).await;
    if let Err(msg) = crate::application::read_only::validate_kind(&params, &capabilities, kind) {
        return ToolExecutionOutcome {
            phase: AgentPhase::Executing,
            status: "blocked".to_string(),
            summary: "Blocked by connection read-only policy".to_string(),
            sql: Some(sql),
            llm_output: json!({ "blocked": true, "error": msg }),
            ui_payload: None,
            pause_question: None,
            sizing: None,
            dq_report: None,
            sql_proposal: None,
        };
    }

    let default_mode = config::default_mcp_access_mode(config, conn_id);
    let mut mode = params.effective_access_mode(default_mode);
    if mode == AccessMode::FullAccess && !config.allow_mcp_full_access.unwrap_or(false) {
        mode = AccessMode::ApproveForMe;
    }

    let dialect_name = match capabilities.sql_dialect {
        Some(SqlDialect::Postgres) => "postgres",
        Some(SqlDialect::Mssql) => "mssql",
        Some(SqlDialect::Mysql) => "mysql",
        Some(SqlDialect::Sqlite) => "sqlite",
        _ => params.driver.as_str(),
    };

    let needs_approval = match mode {
        AccessMode::ReadOnly => {
            if kind != "select" {
                return ToolExecutionOutcome {
                    phase: AgentPhase::Executing,
                    status: "blocked".to_string(),
                    summary: "Blocked by read_only mode".to_string(),
                    sql: Some(sql),
                    llm_output: json!({ "blocked": true, "error": "Connection access mode is read_only" }),
                    ui_payload: None,
                    pause_question: None,
                    sizing: None,
                    dq_report: None,
                    sql_proposal: None,
                };
            }
            false
        }
        AccessMode::SandboxWrite => {
            if kind == "select"
                || ai_activity::is_allowed_sandbox_write(
                    &sql,
                    dialect_name,
                    &params.allowed_write_schemas,
                )
            {
                false
            } else {
                return ToolExecutionOutcome {
                    phase: AgentPhase::Executing,
                    status: "blocked".to_string(),
                    summary: "Blocked: write outside allowed sandbox_* schemas".to_string(),
                    sql: Some(sql),
                    llm_output: json!({
                        "blocked": true,
                        "error": "sandbox_write only permits single-statement writes to TEMP or allowed_write_schemas (sandbox_*). Split multi-statement DDL/DML into separate run_target_query calls."
                    }),
                    ui_payload: None,
                    pause_question: None,
                    sizing: None,
                    dq_report: None,
                    sql_proposal: None,
                };
            }
        }
        AccessMode::ApproveForMe => {
            kind != "select"
                && !ai_activity::is_allowed_sandbox_write(
                    &sql,
                    dialect_name,
                    &params.allowed_write_schemas,
                )
        }
        AccessMode::FullAccess => false,
    };

    if needs_approval {
        let approval_id = ai_approval::new_approval_id();
        let pending = PendingApproval {
            id: approval_id.clone(),
            created_at: Utc::now().to_rfc3339(),
            session_id: session.id.clone(),
            connection_id: conn_id.to_string(),
            connection_name: session
                .connection_name
                .clone()
                .unwrap_or_else(|| conn_id.to_string()),
            database: session.database.clone(),
            query: sql.clone(),
            query_kind: kind.to_string(),
            client_hint: Some("databobr-agent".to_string()),
            explain_plan: None,
            explain_error: None,
        };
        if let Err(err) = ai_approval::write_pending_in(runtime.paths.config_dir(), &pending) {
            return err_outcome(AgentPhase::Executing, "Approval setup failed", err, Some(sql));
        }
        if let Ok(payload) = serde_json::to_value(&pending) {
            let _ = runtime
                .events
                .emit(crate::ai_approval_watcher::PENDING_APPROVAL_EVENT, payload);
        }
        let timeout_secs = config.mcp_approval_timeout_seconds.unwrap_or(120) as u64;
        match ai_approval::poll_decision_in(
            runtime.paths.config_dir(),
            &approval_id,
            timeout_secs,
            250,
        )
        .await
        {
            Ok(Some(decision)) if decision.decision == "approve" => {
                if let Some(edited) = decision.edited_query.filter(|s| !s.trim().is_empty()) {
                    sql = edited;
                }
            }
            Ok(Some(decision)) => {
                return ToolExecutionOutcome {
                    phase: AgentPhase::Executing,
                    status: "blocked".to_string(),
                    summary: "Denied in GUI Approval Modal".to_string(),
                    sql: Some(sql),
                    llm_output: json!({
                        "blocked": true,
                        "deniedByUser": true,
                        "reason": decision.reason
                    }),
                    ui_payload: None,
                    pause_question: None,
                    sizing: None,
                    dq_report: None,
                    sql_proposal: None,
                };
            }
            Ok(None) => {
                return err_outcome(
                    AgentPhase::Executing,
                    "Approval timed out",
                    format!("No approval decision received within {timeout_secs}s."),
                    Some(sql),
                );
            }
            Err(err) => {
                return err_outcome(AgentPhase::Executing, "Approval polling failed", err, Some(sql));
            }
        }
    }

    let started = Instant::now();
    let res = if kind == "select" && capabilities.read_only_queries {
        driver
            .execute_read_only_query(&params, &sql, Some(limit), 1, session.schema.as_deref())
            .await
    } else {
        driver
            .execute_query(&params, &sql, Some(limit), 1, session.schema.as_deref())
            .await
    };

    let query_result = match res {
        Ok(r) => r,
        Err(err) => {
            log_agent_activity(runtime, config, session, "agent.run_target_query", Some(&sql), Some(kind), started.elapsed().as_millis() as u64, "error", None, Some(err.clone()));
            return err_outcome(AgentPhase::Executing, "Target SQL failed", err, Some(sql));
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let preview_rows: Vec<Vec<Value>> = if session.raw_data_mode {
        query_result.rows.iter().take(10).cloned().collect()
    } else {
        Vec::new()
    };
    let canvas_req = UpdateSharedCanvasRequest {
        connection_id: session.connection_id.clone(),
        connection_name: session.connection_name.clone(),
        database: session.database.clone(),
        title: None,
        sql: Some(sql.clone()),
        last_result: Some(shared_canvas::CanvasResultSummary {
            columns: query_result.columns.clone(),
            row_count: query_result.rows.len(),
            duration_ms,
            truncated: query_result.truncated,
            preview_rows,
        }),
        source: Some("agent".to_string()),
    };
    let _ = shared_canvas::apply_update(&state.shared_canvas, Some(&runtime.events), canvas_req).await;

    let pii_cols = collect_pii_columns_for_sql(session, &sql).await;
    let masking_patterns = config.column_masking_patterns.as_deref().unwrap_or(&[]);
    let formatted = profiler::format_query_result_for_llm(
        &query_result,
        session.raw_data_mode,
        &pii_cols,
        masking_patterns,
    );

    log_agent_activity(
        runtime,
        config,
        session,
        "agent.run_target_query",
        Some(&sql),
        Some(kind),
        duration_ms,
        "ok",
        Some(query_result.rows.len()),
        None,
    );

    ToolExecutionOutcome {
        phase: AgentPhase::Executing,
        status: "ok".to_string(),
        summary: format!(
            "Executed target query ({} rows, {}ms)",
            query_result.rows.len(),
            duration_ms
        ),
        sql: Some(sql),
        llm_output: formatted.clone(),
        ui_payload: Some(formatted),
        pause_question: None,
        sizing: None,
        dq_report: None,
        sql_proposal: None,
    }
}

async fn collect_pii_columns_for_sql(session: &AgentSession, sql: &str) -> HashSet<String> {
    let mut pii = HashSet::new();
    for (ref_schema, table_name) in sizing::extract_referenced_tables(sql).into_iter().take(6) {
        let effective_schema = ref_schema.as_deref().or(session.schema.as_deref());
        if let Ok(enrichment) =
            catalog_cache::lookup_table(session.database.as_deref(), effective_schema, &table_name)
                .await
        {
            if let Some(table_meta) = enrichment.table {
                for col in table_meta.columns {
                    if col
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains("pii"))
                    {
                        pii.insert(col.name.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    pii
}

fn log_agent_activity(
    runtime: &RuntimeContext,
    config: &AppConfig,
    session: &AgentSession,
    tool: &str,
    query: Option<&str>,
    query_kind: Option<&str>,
    duration_ms: u64,
    status: &str,
    rows: Option<usize>,
    error: Option<String>,
) {
    if !config.ai_audit_enabled.unwrap_or(true) {
        return;
    }
    let max_entries = config.ai_audit_max_entries.unwrap_or(5000) as usize;
    let event = AiActivityEvent {
        id: Uuid::new_v4().to_string(),
        session_id: session.id.clone(),
        timestamp: Utc::now().to_rfc3339(),
        tool: tool.to_string(),
        connection_id: session.connection_id.clone(),
        connection_name: session.connection_name.clone(),
        database: session.database.clone(),
        query: query.map(str::to_string),
        query_kind: query_kind.map(str::to_string),
        duration_ms,
        status: status.to_string(),
        rows,
        error,
        client_hint: Some("databobr-agent".to_string()),
        approval_id: None,
    };
    let _ = ai_activity::append_and_rotate_in(runtime.paths.config_dir(), &event, max_entries);
}

fn err_outcome(
    phase: AgentPhase,
    summary: &str,
    err: String,
    sql: Option<String>,
) -> ToolExecutionOutcome {
    ToolExecutionOutcome {
        phase,
        status: "error".to_string(),
        summary: format!("{summary}: {err}"),
        sql,
        llm_output: json!({ "error": err }),
        ui_payload: None,
        pause_question: None,
        sizing: None,
        dq_report: None,
        sql_proposal: None,
    }
}

fn json_to_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().map(|n| n.max(0) as u64))
        .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}
