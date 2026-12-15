use super::*;
use crate::agent::llm_client::{LlmBackend, LlmTurnResponse};
use crate::agent::models::{LlmFunctionCall, LlmMessage, LlmToolCall};
use crate::agent::runner::{run_agent_turn, ToolExecutor};
use crate::agent::tools::ToolExecutionOutcome;
use crate::application::linked_folders::{link_folder, links_file_path};
use crate::drivers::driver_trait::SqlDialect;
use crate::models::{ExplainQueryOutput, QueryResult, RawExplainOutput};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use tokio::sync::watch;

#[test]
fn sizing_extracts_tables_and_detects_large_unbounded_scans() {
    let sql = r#"
        SELECT o.id, c.segment
        FROM analytics.fact_orders o
        LEFT JOIN "dwh"."dim_customers" c ON o.customer_id = c.id
    "#;
    let refs = sizing::extract_referenced_tables(sql);
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0], (Some("analytics".into()), "fact_orders".into()));
    assert_eq!(refs[1], (Some("dwh".into()), "dim_customers".into()));

    let explain = ExplainQueryOutput::Raw {
        raw: RawExplainOutput {
            engine: "postgres".into(),
            format: "text".into(),
            payload: "Gather Motion 16:1 (cost=0.00..250000.00 rows=12000000 width=48)\n  -> Seq Scan on fact_orders\n  -> Broadcast Motion 16:16".into(),
            original_query: sql.into(),
        },
    };
    let metrics = sizing::analyze_explain_output(&explain);
    assert_eq!(metrics.estimated_rows, Some(12_000_000));
    assert!(metrics.has_full_scan);
    assert!(metrics.has_motion);

    let tables = vec![models::TableSizeEstimate {
        table: "analytics.fact_orders".into(),
        approximate_rows: Some(15_000_000),
        is_partitioned: true,
        partition_hint: Some("PARTITION BY RANGE (report_dt)".into()),
    }];
    let assessment = sizing::classify_volume(tables, metrics, false, false);
    assert_eq!(assessment.tier, VolumeTier::Large);
    assert!(assessment.recommended_scope_hint.is_some());
    assert!(!assessment.warnings.is_empty());

    // Bounded small query classifies as Small.
    let small_explain = sizing::ExplainMetrics {
        estimated_rows: Some(500),
        estimated_cost: Some(42.0),
        has_full_scan: false,
        has_motion: false,
        excerpt: None,
    };
    let small = sizing::classify_volume(vec![], small_explain, true, true);
    assert_eq!(small.tier, VolumeTier::Small);
}

#[test]
fn profiler_withholds_raw_values_by_default_and_masks_pii_in_raw_mode() {
    let qr = QueryResult {
        columns: vec!["order_id".into(), "customer_email".into(), "amount".into()],
        rows: vec![
            vec![json!(101), json!("alice@secret.corp"), json!(250.5)],
            vec![json!(102), Value::Null, json!(99.0)],
        ],
        affected_rows: 0,
        truncated: false,
        pagination: None,
        additional_results: None,
        column_sources: None,
        fetch_time_ms: None,
        server_time_ms: None,
    };
    let mut pii = HashSet::new();
    pii.insert("customer_email".to_string());

    // Default Aggregates-Only mode MUST NOT leak raw cell strings.
    let agg = profiler::format_query_result_for_llm(&qr, false, &pii, &[]);
    let agg_text = agg.to_string();
    assert_eq!(agg["mode"], "aggregates_only");
    assert!(!agg_text.contains("alice@secret.corp"));
    assert!(agg.get("sampleRows").is_none());

    // Raw mode returns sample rows while still masking PII columns.
    let raw = profiler::format_query_result_for_llm(&qr, true, &pii, &[]);
    let raw_text = raw.to_string();
    assert_eq!(raw["mode"], "raw_sample");
    assert!(!raw_text.contains("alice@secret.corp"));
    assert_eq!(raw["sampleRows"][0][1], "[MASKED_PII]");
    assert_eq!(raw["sampleRows"][0][0], 101);
}

#[test]
fn profiler_generates_dialect_sql_and_criticality_ideas() {
    let pg_sql = profiler::build_dq_profile_sql(
        "SELECT id, amount, promo_code FROM orders",
        Some(SqlDialect::Postgres),
        &["id".into(), "amount".into(), "promo_code".into()],
        Some(100_000),
    )
    .expect("pg dq sql");
    assert!(pg_sql.contains("LIMIT 100000"));
    assert!(pg_sql.contains("COUNT(\"id\")"));

    let mssql_sql = profiler::build_dq_profile_sql(
        "SELECT id, amount FROM dbo.orders",
        Some(SqlDialect::Mssql),
        &["id".into(), "amount".into()],
        Some(50_000),
    )
    .expect("mssql dq sql");
    assert!(mssql_sql.contains("TOP 50000"));
    assert!(mssql_sql.contains("COUNT([id])"));

    let report = profiler::build_dq_report(
        "orders".into(),
        1000,
        None,
        vec!["id".into()],
        Some(3),
        vec![
            ("id".into(), 980, Some(975)),
            ("promo_code".into(), 120, Some(15)),
        ],
        None,
        Some(JoinAuditMetric {
            base_rows: 800,
            result_rows: 1000,
            fan_out_ratio: 1.25,
            unmatched_pct: None,
            warnings: vec!["fan-out".into()],
        }),
    );
    assert_eq!(report.columns[0].suggested_criticality, "critical");
    assert_eq!(report.columns[1].suggested_criticality, "optional");
    assert!(report.criticality_ideas.len() >= 3);
}

#[test]
fn dq_report_handles_empty_result_without_false_null_alert() {
    let report = profiler::build_dq_report(
        "empty_check".to_string(),
        0,
        None,
        vec!["loan_id".to_string()],
        None,
        vec![("loan_id".to_string(), 0, Some(0))],
        None,
        None,
    );
    assert_eq!(report.columns[0].suggested_criticality, "optional");
    assert!(report.columns[0].rationale.contains("0 rows"));
    assert!(
        report.criticality_ideas.is_empty(),
        "0-row dataset must not emit false 100% null criticality alerts"
    );
}

#[test]
fn safe_distinct_dq_sql_casts_columns_to_text_for_postgres() {
    let sql = profiler::build_dq_profile_sql_safe_distinct(
        "SELECT account_id, raw_payload FROM core.customer_accounts",
        Some(SqlDialect::Postgres),
        &["account_id".to_string(), "raw_payload".to_string()],
        Some(1000),
    )
    .expect("safe distinct sql");
    assert!(sql.contains("COUNT(DISTINCT CAST(\"raw_payload\" AS TEXT))"));
    assert!(sql.contains("LIMIT 1000"));
}

#[test]
fn ensure_balanced_tool_history_repairs_orphan_tool_calls() {
    let mut history = vec![
        LlmMessage {
            role: "system".into(),
            content: Some("sys".into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        },
        LlmMessage {
            role: "assistant".into(),
            content: None,
            tool_calls: Some(vec![
                LlmToolCall {
                    id: "call_1".into(),
                    call_type: "function".into(),
                    function: LlmFunctionCall {
                        name: "describe_table".into(),
                        arguments: "{}".into(),
                    },
                },
                LlmToolCall {
                    id: "call_2".into(),
                    call_type: "function".into(),
                    function: LlmFunctionCall {
                        name: "ask_user".into(),
                        arguments: "{}".into(),
                    },
                },
            ]),
            tool_call_id: None,
            name: None,
        },
        LlmMessage {
            role: "tool".into(),
            content: Some("{\"ok\":true}".into()),
            tool_calls: None,
            tool_call_id: Some("call_1".into()),
            name: Some("describe_table".into()),
        },
        LlmMessage {
            role: "user".into(),
            content: Some("Продолжай".into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        },
    ];
    runner::ensure_balanced_tool_history(&mut history);
    assert_eq!(history.len(), 5);
    assert_eq!(history[3].role, "tool");
    assert_eq!(history[3].tool_call_id.as_deref(), Some("call_2"));
    assert_eq!(history[4].role, "user");
}

#[test]
fn sizing_excludes_cte_aliases_including_nested_with() {
    let sql = r#"
        WITH tx AS (
            SELECT loan_id, SUM(amount) AS amt FROM core.transactions GROUP BY loan_id
        ),
        fx_dedup(rate_dt, currency, rate_to_rub) AS (
            SELECT DISTINCT ON (rate_dt, currency) rate_dt, currency, rate_to_rub
            FROM risk.fx_rates_daily
        )
        SELECT l.loan_id, tx.amt
        FROM risk.loan_portfolio l
        LEFT JOIN tx ON tx.loan_id = l.loan_id
        LEFT JOIN fx_dedup ON fx_dedup.currency = 'USD'
    "#;
    let tables = sizing::extract_referenced_tables(sql);
    let names: Vec<String> = tables
        .iter()
        .map(|(s, t)| match s {
            Some(sc) => format!("{sc}.{t}"),
            None => t.clone(),
        })
        .collect();
    assert!(names.contains(&"core.transactions".to_string()));
    assert!(names.contains(&"risk.fx_rates_daily".to_string()));
    assert!(names.contains(&"risk.loan_portfolio".to_string()));
    assert!(!names.iter().any(|n| n == "tx" || n == "fx_dedup"));
}

#[test]
fn scalar_aggregates_emitted_for_single_row_numeric_only_and_withheld_for_pii_or_multi_row() {
    let pii: HashSet<String> = ["client_inn".to_string()].into_iter().collect();

    // 1-row pure numeric aggregate -> scalarAggregates emitted
    let agg_res = QueryResult {
        columns: vec!["total_rows".into(), "total_amount".into()],
        rows: vec![vec![json!(127502), json!("14500000.50")]],
        affected_rows: 0,
        truncated: false,
        pagination: None,
        additional_results: None,
        column_sources: None,
        fetch_time_ms: None,
        server_time_ms: None,
    };
    let out = profiler::format_query_result_for_llm(&agg_res, false, &pii, &[]);
    assert_eq!(out["scalarAggregates"]["total_rows"], json!(127502));
    assert_eq!(out["scalarAggregates"]["total_amount"], json!(14500000.5));

    // 1-row with PII / identifier column -> NO scalarAggregates
    let pii_res = QueryResult {
        columns: vec!["client_inn".into(), "total_rows".into()],
        rows: vec![vec![json!(7700123456i64), json!(1)]],
        affected_rows: 0,
        truncated: false,
        pagination: None,
        additional_results: None,
        column_sources: None,
        fetch_time_ms: None,
        server_time_ms: None,
    };
    let out_pii = profiler::format_query_result_for_llm(&pii_res, false, &pii, &[]);
    assert!(out_pii.get("scalarAggregates").is_none());

    // Multi-row GROUP BY -> NO scalarAggregates
    let multi_res = QueryResult {
        columns: vec!["status_cnt".into()],
        rows: vec![vec![json!(10)], vec![json!(20)]],
        affected_rows: 0,
        truncated: false,
        pagination: None,
        additional_results: None,
        column_sources: None,
        fetch_time_ms: None,
        server_time_ms: None,
    };
    let out_multi = profiler::format_query_result_for_llm(&multi_res, false, &pii, &[]);
    assert!(out_multi.get("scalarAggregates").is_none());
}

#[test]
fn compact_llm_history_shrinks_old_tool_outputs_preserving_system_and_recent() {
    let mut history = vec![LlmMessage {
        role: "system".into(),
        content: Some("system prompt".into()),
        tool_calls: None,
        tool_call_id: None,
        name: None,
    }];
    // Old huge tool output
    history.push(LlmMessage {
        role: "tool".into(),
        content: Some("x".repeat(5000)),
        tool_calls: None,
        tool_call_id: Some("old_1".into()),
        name: Some("run_probe_query".into()),
    });
    // 10 recent messages
    for i in 0..10 {
        history.push(LlmMessage {
            role: "tool".into(),
            content: Some(format!("recent_{i}_") + &"y".repeat(700)),
            tool_calls: None,
            tool_call_id: Some(format!("rec_{i}")),
            name: Some("run_probe_query".into()),
        });
    }

    runner::compact_llm_history(&mut history, 1000);
    assert_eq!(history[0].content.as_deref(), Some("system prompt"));
    assert!(
        history[1]
            .content
            .as_deref()
            .unwrap()
            .contains("[compacted earlier tool output]"),
        "Old verbose tool message must be compacted"
    );
    assert!(
        !history
            .last()
            .unwrap()
            .content
            .as_deref()
            .unwrap()
            .contains("[compacted"),
        "Recent tool messages must remain intact"
    );
}

#[tokio::test]
async fn code_discovery_searches_sql_and_python_and_blocks_secrets() {
    let cfg_dir = tempfile::tempdir().expect("cfg");
    let repo_dir = tempfile::tempdir().expect("repo");

    std::fs::write(
        repo_dir.path().join("load_orders.py"),
        "sql = \"\"\"INSERT INTO mart.orders_daily SELECT * FROM raw.orders\"\"\"\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.path().join("check.sql"),
        "SELECT COUNT(*) FROM mart.orders_daily;\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.path().join(".env"),
        "DB_PASSWORD=super_secret_mart.orders_daily\n",
    )
    .unwrap();

    let store_path = links_file_path(cfg_dir.path());
    let linked = link_folder(&store_path, &repo_dir.path().to_string_lossy()).expect("link folder");

    let hits = code_discovery::search_workspace_scripts(
        cfg_dir.path(),
        None,
        "mart.orders_daily",
        None,
        20,
    )
    .await
    .expect("search");
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().any(|h| h.path == "load_orders.py" && h.relation == "writer"));
    assert!(hits.iter().any(|h| h.path == "check.sql" && h.relation == "reader"));
    assert!(!hits.iter().any(|h| h.path.contains(".env")));

    // Secret read and path traversal must be rejected.
    assert!(code_discovery::read_workspace_script(cfg_dir.path(), &linked.id, ".env", None, None).is_err());
    assert!(code_discovery::read_workspace_script(cfg_dir.path(), &linked.id, "../outside.sql", None, None).is_err());

    let py = code_discovery::read_workspace_script(
        cfg_dir.path(),
        &linked.id,
        "load_orders.py",
        Some(1),
        Some(10),
    )
    .expect("read py");
    assert!(py.content.contains("INSERT INTO mart.orders_daily"));
}

struct MockLlm {
    turns: Mutex<VecDeque<LlmTurnResponse>>,
}

#[async_trait]
impl LlmBackend for MockLlm {
    async fn complete(
        &self,
        _messages: &[LlmMessage],
        _tools: &[Value],
    ) -> Result<LlmTurnResponse, String> {
        let mut guard = self.turns.lock().unwrap();
        guard
            .pop_front()
            .ok_or_else(|| "No more mock LLM turns".to_string())
    }
}

struct MockExecutor;

#[async_trait]
impl ToolExecutor for MockExecutor {
    async fn execute(
        &self,
        _session: &AgentSession,
        tool_call_id: &str,
        tool_name: &str,
        args: &Value,
    ) -> ToolExecutionOutcome {
        match tool_name {
            "estimate_volume" => ToolExecutionOutcome {
                phase: AgentPhase::Sizing,
                status: "warning".into(),
                summary: "Large table detected".into(),
                sql: args.get("sql").and_then(Value::as_str).map(str::to_string),
                llm_output: json!({ "tier": "large", "estimatedRows": 15000000 }),
                ui_payload: None,
                pause_question: None,
                sizing: Some(VolumeAssessment {
                    tier: VolumeTier::Large,
                    estimated_rows: Some(15_000_000),
                    estimated_cost: Some(200_000.0),
                    has_full_scan_warning: true,
                    has_motion_warning: false,
                    has_partition_filter: false,
                    has_row_limit: false,
                    tables: vec![],
                    warnings: vec!["Large table".into()],
                    recommended_scope_hint: Some("Filter by report_dt".into()),
                    explain_excerpt: None,
                }),
                dq_report: None,
                sql_proposal: None,
            },
            "ask_user" => ToolExecutionOutcome {
                phase: AgentPhase::AwaitingUser,
                status: "ok".into(),
                summary: "Clarify scope".into(),
                sql: None,
                llm_output: json!({ "status": "awaiting_user_answer" }),
                ui_payload: None,
                pause_question: Some(AgentPendingQuestion {
                    question_id: "q-1".into(),
                    summary: "Clarify date window".into(),
                    hypothesis: Some("fact_orders has 15M rows".into()),
                    questions: vec![],
                    tool_call_id: Some(tool_call_id.to_string()),
                }),
                sizing: None,
                dq_report: None,
                sql_proposal: None,
            },
            _ => ToolExecutionOutcome {
                phase: AgentPhase::Discovering,
                status: "ok".into(),
                summary: "ok".into(),
                sql: None,
                llm_output: json!({ "ok": true }),
                ui_payload: None,
                pause_question: None,
                sizing: None,
                dq_report: None,
                sql_proposal: None,
            },
        }
    }
}

#[tokio::test]
async fn runner_handles_sizing_ask_user_pause_resume_and_sqlite_persistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = store::resolve_agent_db_path(dir.path(), 5);
    let pool = store::open_pool(&db_path).await.expect("open pool");

    let mut session = AgentSession {
        id: "sess-1".into(),
        title: "Orders mart discovery".into(),
        connection_id: Some("conn-1".into()),
        connection_name: Some("Greenplum".into()),
        database: Some("analytics".into()),
        schema: Some("public".into()),
        raw_data_mode: false,
        phase: AgentPhase::Idle,
        created_at: "2026-12-15T00:00:00Z".into(),
        updated_at: "2026-12-15T00:00:00Z".into(),
        messages: vec![],
        pending_question: None,
        latest_sizing: None,
        latest_dq_report: None,
        latest_sql_proposal: None,
        sql_proposals: vec![],
        llm_history: vec![],
    };

    let mock_llm = MockLlm {
        turns: Mutex::new(VecDeque::from([
            LlmTurnResponse {
                content: None,
                tool_calls: vec![LlmToolCall {
                    id: "c1".into(),
                    call_type: "function".into(),
                    function: LlmFunctionCall {
                        name: "estimate_volume".into(),
                        arguments: json!({ "sql": "SELECT * FROM fact_orders" }).to_string(),
                    },
                }],
            },
            LlmTurnResponse {
                content: Some("Таблица большая, уточним период.".into()),
                tool_calls: vec![LlmToolCall {
                    id: "c2".into(),
                    call_type: "function".into(),
                    function: LlmFunctionCall {
                        name: "ask_user".into(),
                        arguments: json!({ "summary": "Период", "questions": [] }).to_string(),
                    },
                }],
            },
            LlmTurnResponse {
                content: Some("Отлично, беру последние 7 дней.".into()),
                tool_calls: vec![],
            },
        ])),
    };

    let (_tx, rx) = watch::channel(false);
    run_agent_turn(&mut session, &mock_llm, &MockExecutor, None, rx.clone())
        .await
        .expect("turn 1");
    assert_eq!(session.phase, AgentPhase::AwaitingUser);
    assert!(session.pending_question.is_some());
    assert_eq!(
        session.latest_sizing.as_ref().map(|s| s.tier),
        Some(VolumeTier::Large)
    );

    // Persist and reload from SQLite, then resume after user answers.
    store::save_session(&pool, &session).await.expect("save");
    let mut reloaded = store::get_session(&pool, "sess-1")
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(reloaded.phase, AgentPhase::AwaitingUser);
    assert!(!reloaded.llm_history.is_empty());

    let call_id = reloaded
        .pending_question
        .take()
        .and_then(|q| q.tool_call_id)
        .unwrap();
    reloaded.llm_history.push(LlmMessage {
        role: "tool".into(),
        content: Some(json!({ "answer": "Последние 7 дней" }).to_string()),
        tool_calls: None,
        tool_call_id: Some(call_id),
        name: Some("ask_user".into()),
    });

    run_agent_turn(&mut reloaded, &mock_llm, &MockExecutor, None, rx)
        .await
        .expect("turn 2");
    assert_eq!(reloaded.phase, AgentPhase::Completed);
    assert!(reloaded
        .messages
        .last()
        .unwrap()
        .content
        .contains("последние 7 дней"));
}
