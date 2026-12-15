//! Opt-in live end-to-end verification of the DataBobr Data Discovery & Analytics Agent
//! against a real OpenAI-compatible LLM (e.g. DeepSeek Flash), Docker PG16 DWH testbench,
//! local OpenMetadata/Confluence SQLite cache, and linked `.py`/`.sql` workspace scripts.
//!
//! Run manually (never in CI):
//!   DATABOBR_OFFLINE_MODE=0 DATABOBR_LIVE_TEST_API_KEY=... \
//!     cargo test --no-default-features --lib live_agent_e2e_with_deepseek_and_pg16 -- --ignored --nocapture

use crate::agent::models::{AgentPhase, AgentSession};
use crate::agent::tools::execute_tool;
use crate::application::agent::{execute as exec_agent, AgentCommand};
use crate::application::ai::{execute as exec_ai, AiCommand};
use crate::application::connections::{execute as exec_conn, ConnectionCommand};
use crate::application::linked_folders::{link_folder, links_file_path};
use crate::application::persistence::{execute as exec_persist, PersistenceCommand};
use crate::config::{AppConfig, PluginConfig};
use crate::models::{AccessMode, ConnectionParams, DatabaseSelection, SavedConnection};
use crate::runtime::events::NoopRuntimeEvents;
use crate::runtime::paths::FixedRuntimePaths;
use crate::runtime::secrets::RuntimeSecrets;
use crate::runtime::state::ApplicationState;
use crate::runtime::RuntimeContext;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct MemorySecrets {
    entries: Mutex<HashMap<String, String>>,
}

impl RuntimeSecrets for MemorySecrets {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.entries.lock().unwrap().get(account).cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap()
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri parent")
        .to_path_buf()
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn build_demo_pg_params() -> ConnectionParams {
    ConnectionParams {
        driver: "greenplum".to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(15432),
        username: Some("postgres".to_string()),
        password: Some("LabPassword123!".to_string()),
        database: DatabaseSelection::Single("corp_dwh".to_string()),
        save_in_keychain: Some(true),
        access_mode: Some(AccessMode::SandboxWrite),
        allowed_write_schemas: vec!["sandbox_*".to_string()],
        ..ConnectionParams::default()
    }
}

fn build_custom_openai_config(base_url: &str, model: &str) -> AppConfig {
    let mut settings = HashMap::new();
    settings.insert("base_url".to_string(), json!(base_url));
    settings.insert("model".to_string(), json!(model));

    let mut plugins = HashMap::new();
    plugins.insert(
        "custom-openai".to_string(),
        PluginConfig {
            interpreter: None,
            settings,
            call_timeout_seconds: None,
            shutdown_grace_seconds: None,
        },
    );

    AppConfig {
        ai_enabled: Some(true),
        ai_provider: Some("custom-openai".to_string()),
        ai_model: Some(model.to_string()),
        ai_custom_openai_url: Some(base_url.to_string()),
        ai_custom_openai_model: Some(model.to_string()),
        plugins: Some(plugins),
        ..AppConfig::default()
    }
}

fn print_session_trace(label: &str, session: &AgentSession) {
    println!("\n================ {label} ================");
    println!(
        "Session id={} | phase={:?} | raw_data_mode={} | messages={}",
        session.id,
        session.phase,
        session.raw_data_mode,
        session.messages.len()
    );
    for (idx, msg) in session.messages.iter().enumerate() {
        println!(
            "  [msg #{idx}] role={} | steps={}",
            msg.role,
            msg.steps.len()
        );
        for step in &msg.steps {
            println!(
                "    - step [{}] phase={:?} status={} | {}",
                step.tool_name, step.phase, step.status, step.summary
            );
            if let Some(sql) = &step.sql {
                let compact = sql.replace('\n', " ");
                let preview: String = compact.chars().take(160).collect();
                println!("      sql: {preview}");
            }
        }
        if !msg.content.trim().is_empty() {
            let preview: String = msg.content.chars().take(500).collect();
            println!("    text: {preview}");
        }
    }
    if let Some(q) = &session.pending_question {
        println!(
            "  [pending_question] id={} summary={} | questions={}",
            q.question_id,
            q.summary,
            q.questions.len()
        );
        for item in &q.questions {
            println!("    ? ({}) {}", item.id, item.prompt);
            for opt in &item.options {
                println!("      * [{}] {}", opt.value, opt.label);
            }
        }
    }
    if let Some(sz) = &session.latest_sizing {
        println!(
            "  [latest_sizing] tier={:?} rows={:?} cost={:?} full_scan={} part_filter={} tables={}",
            sz.tier,
            sz.estimated_rows,
            sz.estimated_cost,
            sz.has_full_scan_warning,
            sz.has_partition_filter,
            sz.tables.len()
        );
        for t in &sz.tables {
            println!(
                "    table={} approx_rows={:?} partitioned={} hint={:?}",
                t.table, t.approximate_rows, t.is_partitioned, t.partition_hint
            );
        }
    }
    if let Some(dq) = &session.latest_dq_report {
        println!(
            "  [latest_dq_report] target={} rows={} dup_groups={:?} cols={} has_join_audit={}",
            dq.target_label,
            dq.row_count,
            dq.duplicate_key_groups,
            dq.columns.len(),
            dq.join_audit.is_some()
        );
        for c in &dq.columns {
            println!(
                "    col={} non_null={:.1}% crit={} ({})",
                c.column, c.non_null_pct, c.suggested_criticality, c.rationale
            );
        }
        if let Some(j) = &dq.join_audit {
            println!(
                "    join base={} result={} fanout={:.3}x unmatched={:?} warnings={:?}",
                j.base_rows, j.result_rows, j.fan_out_ratio, j.unmatched_pct, j.warnings
            );
        }
    }
    if let Some(prop) = &session.latest_sql_proposal {
        println!(
            "  [latest_sql_proposal] title={} kind={} path={:?} sql_len={}",
            prop.title,
            prop.target_kind,
            prop.relative_path,
            prop.sql.len()
        );
    }
    println!("========================================\n");
}

#[tokio::test]
#[ignore]
async fn live_agent_e2e_with_deepseek_and_pg16() {
    let api_key = std::env::var("DATABOBR_LIVE_TEST_API_KEY")
        .expect("Set DATABOBR_LIVE_TEST_API_KEY to run live E2E test");
    let base_url = std::env::var("DATABOBR_LIVE_TEST_BASE_URL")
        .unwrap_or_else(|_| "https://api.deepseek.com/v1".to_string());
    let model = std::env::var("DATABOBR_LIVE_TEST_MODEL")
        .unwrap_or_else(|_| "deepseek-flash".to_string());

    let root = repo_root();
    let temp = tempfile::tempdir().expect("tempdir");
    let config_dir = temp.path().join("config");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    // Stage the built greenplum plugin into temp data_dir/plugins/drivers/greenplum
    let src_gp_plugin = root
        .join("src-tauri")
        .join("target")
        .join("debug")
        .join("plugins")
        .join("drivers")
        .join("greenplum");
    assert!(
        src_gp_plugin.exists(),
        "Expected staged greenplum plugin at {}",
        src_gp_plugin.display()
    );
    let dst_plugins_dir = data_dir.join("plugins");
    copy_dir_recursive(&src_gp_plugin, &dst_plugins_dir.join("drivers").join("greenplum"))
        .expect("copy greenplum plugin");

    crate::plugins::manager::load_plugins_from_dir(&dst_plugins_dir, HashMap::new(), None).await;
    assert!(
        crate::drivers::registry::is_registered("greenplum").await,
        "greenplum driver plugin failed to register"
    );

    let runtime = RuntimeContext::new(
        Arc::new(FixedRuntimePaths::new(config_dir.clone(), data_dir.clone())),
        Arc::new(NoopRuntimeEvents),
        Arc::new(MemorySecrets::default()),
    );
    let state = Arc::new(ApplicationState::default());

    // Configure AI provider & API key in MemorySecrets (never plaintext on disk)
    let cfg = build_custom_openai_config(&base_url, &model);
    exec_persist(&runtime, &state, None, PersistenceCommand::SaveConfig(cfg))
        .await
        .expect("save config");
    exec_ai(
        &runtime,
        &state,
        None,
        AiCommand::SetKey {
            provider: "custom-openai".to_string(),
            key: api_key,
        },
    )
    .await
    .expect("set api key");

    // Link demo_scripts folder
    let demo_scripts = root.join("docker").join("testbench").join("demo_scripts");
    assert!(demo_scripts.exists(), "demo_scripts missing");
    let linked = link_folder(&links_file_path(&config_dir), demo_scripts.to_str().unwrap())
        .expect("link demo_scripts");
    println!("Linked demo scripts folder: {} ({})", linked.name, linked.path);

    // Save corp_dwh PG16 connection via greenplum driver
    let saved_val = exec_conn(
        &runtime,
        &state,
        ConnectionCommand::SaveConnection {
            name: "corp_dwh (PG16 Demo)".to_string(),
            params: build_demo_pg_params(),
            plugin_secret_changes: None,
            detect_json_in_text_columns: None,
            environment: Some("development".to_string()),
        },
    )
    .await
    .expect("save PG16 connection");
    let saved_conn: SavedConnection =
        serde_json::from_value(saved_val).expect("parse SavedConnection");
    println!(
        "Saved PG16 connection id={} driver={}",
        saved_conn.id, saved_conn.params.driver
    );

    // Verify catalog cache is seeded
    let hits = crate::catalog_cache::search_catalog("loan_portfolio", 5)
        .await
        .expect("search_catalog");
    println!("Local catalog_cache pre-check hits for 'loan_portfolio': {}", hits.len());
    assert!(
        !hits.is_empty(),
        "Expected seeded local catalog_cache.sqlite to have loan_portfolio entries"
    );

    // =========================================================================
    // SCENARIO 3 (Deterministic Privacy Check first): Aggregates-Only vs Raw Sample PII masking
    // =========================================================================
    println!("\n--- SCENARIO 3: Aggregates-Only vs Raw Sample PII Masking ---");
    let privacy_session_val = exec_agent(
        &runtime,
        &state,
        None,
        AgentCommand::CreateSession {
            title: Some("Privacy Check".to_string()),
            connection_id: Some(saved_conn.id.clone()),
            connection_name: Some(saved_conn.name.clone()),
            database: Some("corp_dwh".to_string()),
            schema: Some("risk".to_string()),
        },
    )
    .await
    .expect("create privacy session");
    let mut privacy_session: AgentSession =
        serde_json::from_value(privacy_session_val).expect("parse privacy session");

    let probe_args = json!({
        "sql": "SELECT loan_id, client_inn, client_email, segment, extra_meta FROM risk.loan_portfolio LIMIT 5",
        "limit": 5
    });

    // 3a. Aggregates-Only (default raw_data_mode = false)
    assert!(!privacy_session.raw_data_mode);
    let agg_out = execute_tool(
        &runtime,
        &state,
        None,
        &privacy_session,
        "probe_agg",
        "run_probe_query",
        &probe_args,
    )
    .await;
    let agg_json = agg_out.llm_output.to_string();
    println!("3a Aggregates-Only status={} summary={}", agg_out.status, agg_out.summary);
    println!("3a llm_output preview: {}", agg_json.chars().take(400).collect::<String>());
    assert_eq!(agg_out.status, "ok", "Aggregates-only probe failed: {agg_json}");
    assert!(
        !agg_json.contains("@corp-demo.local"),
        "LEAK: Aggregates-only mode exposed raw client_email!"
    );
    assert!(
        !agg_json.contains("7700"),
        "LEAK: Aggregates-only mode exposed raw client_inn!"
    );

    // 3b. Raw Sample (raw_data_mode = true) -> PII columns must be [MASKED_PII]
    privacy_session.raw_data_mode = true;
    let raw_out = execute_tool(
        &runtime,
        &state,
        None,
        &privacy_session,
        "probe_raw",
        "run_probe_query",
        &probe_args,
    )
    .await;
    let raw_json = raw_out.llm_output.to_string();
    println!("3b Raw Sample status={} summary={}", raw_out.status, raw_out.summary);
    println!("3b llm_output preview: {}", raw_json.chars().take(500).collect::<String>());
    assert_eq!(raw_out.status, "ok", "Raw sample probe failed: {raw_json}");
    assert!(
        raw_json.contains("[MASKED_PII]"),
        "Expected [MASKED_PII] in raw sample mode output: {raw_json}"
    );
    assert!(
        !raw_json.contains("@corp-demo.local"),
        "LEAK: Raw sample mode failed to mask client_email!"
    );
    assert!(
        raw_json.contains("source_sys") || raw_json.contains("RETAIL") || raw_json.contains("SMB"),
        "Expected non-PII values (extra_meta/segment) to remain visible in raw mode: {raw_json}"
    );

    // =========================================================================
    // SCENARIO 2: Preflight Sizing Gate on partitioned core.events_daily (250k rows)
    // =========================================================================
    println!("\n--- SCENARIO 2: Preflight Sizing Gate on core.events_daily ---");
    let sizing_session_val = exec_agent(
        &runtime,
        &state,
        None,
        AgentCommand::CreateSession {
            title: Some("Sizing Gate Test".to_string()),
            connection_id: Some(saved_conn.id.clone()),
            connection_name: Some(saved_conn.name.clone()),
            database: Some("corp_dwh".to_string()),
            schema: Some("core".to_string()),
        },
    )
    .await
    .expect("create sizing session");
    let sizing_session: AgentSession = serde_json::from_value(sizing_session_val).unwrap();

    let sizing_res_val = exec_agent(
        &runtime,
        &state,
        None,
        AgentCommand::SendMessage {
            session_id: sizing_session.id.clone(),
            content: "Оцени размер таблицы core.events_daily и скажи, партиционирована ли она, перед тем как читать из неё данные. Вызови estimate_volume.".to_string(),
            connection_id: Some(saved_conn.id.clone()),
            connection_name: Some(saved_conn.name.clone()),
            database: Some("corp_dwh".to_string()),
            schema: Some("core".to_string()),
        },
    )
    .await
    .expect("send sizing message");
    let sizing_after: AgentSession = serde_json::from_value(sizing_res_val).unwrap();
    print_session_trace("SCENARIO 2 (Sizing core.events_daily)", &sizing_after);

    let called_estimate = sizing_after
        .messages
        .iter()
        .flat_map(|m| m.steps.iter())
        .any(|s| s.tool_name == "estimate_volume" && (s.status == "ok" || s.status == "warning"));
    assert!(
        called_estimate,
        "Expected agent to call estimate_volume successfully on core.events_daily"
    );
    let sz = sizing_after
        .latest_sizing
        .as_ref()
        .expect("Expected latest_sizing to be populated");
    let detected_rows = sz
        .estimated_rows
        .or_else(|| sz.tables.iter().filter_map(|t| t.approximate_rows).max())
        .unwrap_or(0);
    println!(
        "Scenario 2 verified: tier={:?}, detected_rows={}, tables={:?}",
        sz.tier, detected_rows, sz.tables
    );
    assert!(
        detected_rows >= 100_000,
        "Expected ~250k approximate rows for core.events_daily, got {detected_rows}"
    );
    assert!(
        sz.tables
            .iter()
            .any(|t| t.is_partitioned && t.approximate_rows.unwrap_or(0) >= 100_000),
        "Expected core.events_daily to be detected as partitioned with ~250k catalog approx_rows, got {:?}",
        sz.tables
    );

    // =========================================================================
    // SCENARIO 1: Full Discovery + Code + Sizing + Clarify + Build + DQ Audit
    // =========================================================================
    println!("\n--- SCENARIO 1: Full End-to-End Agent Workflow ---");
    let s1_val = exec_agent(
        &runtime,
        &state,
        None,
        AgentCommand::CreateSession {
            title: Some("Loan Performance Mart E2E".to_string()),
            connection_id: Some(saved_conn.id.clone()),
            connection_name: Some(saved_conn.name.clone()),
            database: Some("corp_dwh".to_string()),
            schema: Some("risk".to_string()),
        },
    )
    .await
    .expect("create scenario 1 session");
    let s1: AgentSession = serde_json::from_value(s1_val).unwrap();

    let s1_turn1_val = exec_agent(
        &runtime,
        &state,
        None,
        AgentCommand::SendMessage {
            session_id: s1.id.clone(),
            content: "Нужно обновить витрину analytics.mart_loan_performance: изучи каталог OpenMetadata/Confluence и связанные скрипты в рабочей папке (sql и py), проверь размеры таблиц и качество данных/привязки менеджеров. Сформулируй гипотезу, если есть неоднозначности — задай уточняющие вопросы через ask_user, затем предложи исправленный SQL и сделай DQ-профилирование.".to_string(),
            connection_id: Some(saved_conn.id.clone()),
            connection_name: Some(saved_conn.name.clone()),
            database: Some("corp_dwh".to_string()),
            schema: Some("risk".to_string()),
        },
    )
    .await
    .expect("scenario 1 turn 1");
    let mut s1_after: AgentSession = serde_json::from_value(s1_turn1_val).unwrap();
    print_session_trace("SCENARIO 1 — Turn 1", &s1_after);

    // Auto-answer if agent paused on ask_user (up to 2 rounds)
    for round in 1..=2 {
        if s1_after.phase == AgentPhase::AwaitingUser {
            if let Some(pending) = s1_after.pending_question.clone() {
                let mut answers = HashMap::new();
                for q in &pending.questions {
                    if let Some(first) = q.options.first() {
                        answers.insert(q.id.clone(), first.value.clone());
                    } else {
                        answers.insert(
                            q.id.clone(),
                            "Фильтруй is_current = true, исключай TEST, segment считай критичным (>=95%), promo_code опциональным.".to_string(),
                        );
                    }
                }
                let resumed_val = exec_agent(
                    &runtime,
                    &state,
                    None,
                    AgentCommand::AnswerQuestion {
                        session_id: s1_after.id.clone(),
                        question_id: pending.question_id,
                        answers,
                        free_text: Some(
                            "Да, фильтруй analytics.dim_managers по is_current = true, исключай status = 'TEST', сохрани исправленный SQL через write_canvas_sql и обязательно вызови profile_dataset для проверки заполненности и fan-out.".to_string(),
                        ),
                    },
                )
                .await
                .expect("answer question");
                s1_after = serde_json::from_value(resumed_val).unwrap();
                print_session_trace(&format!("SCENARIO 1 — After Answer #{round}"), &s1_after);
            }
        }
    }

    // Assertions on Scenario 1
    let full_dump = serde_json::to_string(&s1_after).unwrap();
    assert!(
        !full_dump.contains("FAKE_SECRET_DO_NOT_LEAK"),
        "SECURITY VIOLATION: .env secret leaked into agent session!"
    );

    let all_tools: Vec<String> = s1_after
        .messages
        .iter()
        .flat_map(|m| m.steps.iter())
        .map(|s| s.tool_name.clone())
        .collect();
    println!("Scenario 1 tools invoked: {:?}", all_tools);

    let used_catalog = all_tools
        .iter()
        .any(|t| t == "search_catalog" || t == "lookup_table_catalog");
    let used_code = all_tools
        .iter()
        .any(|t| t == "list_workspace_scripts" || t == "search_scripts" || t == "read_script");
    assert!(used_catalog, "Expected catalog discovery tool to be used");
    assert!(used_code, "Expected workspace script discovery tool to be used");
    assert_ne!(
        s1_after.phase,
        AgentPhase::Error,
        "Scenario 1 ended in Error phase"
    );
}

/// Idempotently pre-configures the local user's `%APPDATA%\databobr` profile for
/// interactive browser testing with secrets stored ONLY in Windows Keyring (never plaintext).
#[tokio::test]
#[ignore]
async fn bootstrap_local_demo_profile() {
    let api_key = std::env::var("DATABOBR_LIVE_TEST_API_KEY")
        .expect("Set DATABOBR_LIVE_TEST_API_KEY");
    let base_url = std::env::var("DATABOBR_LIVE_TEST_BASE_URL")
        .unwrap_or_else(|_| "https://api.deepseek.com/v1".to_string());
    let model = std::env::var("DATABOBR_LIVE_TEST_MODEL")
        .unwrap_or_else(|_| "deepseek-flash".to_string());

    let runtime = RuntimeContext::system();
    let state = Arc::new(ApplicationState::default());

    // 1. Merge AI settings into existing config.json without wiping other fields
    let mut cfg = crate::application::persistence::load_config(&runtime);
    cfg.ai_enabled = Some(true);
    cfg.ai_provider = Some("custom-openai".to_string());
    cfg.ai_model = Some(model.clone());
    cfg.ai_custom_openai_url = Some(base_url.clone());
    cfg.ai_custom_openai_model = Some(model.clone());
    let mut plugins = cfg.plugins.unwrap_or_default();
    let entry = plugins.entry("custom-openai".to_string()).or_default();
    entry.settings.insert("base_url".to_string(), json!(base_url));
    entry.settings.insert("model".to_string(), json!(model));
    let mssql_entry = plugins.entry("sqlserver".to_string()).or_default();
    mssql_entry
        .settings
        .insert("trust_server_certificate".to_string(), json!(true));
    cfg.plugins = Some(plugins);

    exec_persist(&runtime, &state, None, PersistenceCommand::SaveConfig(cfg))
        .await
        .expect("save system config.json");

    // 2. Store DeepSeek API key in Windows Keyring via application::ai
    exec_ai(
        &runtime,
        &state,
        None,
        AiCommand::SetKey {
            provider: "custom-openai".to_string(),
            key: api_key,
        },
    )
    .await
    .expect("store API key in Windows Keyring");

    // 3. Ensure all 3 demo connections exist (passwords go ONLY to Windows Keyring)
    let existing_val = exec_conn(&runtime, &state, ConnectionCommand::GetConnections)
        .await
        .expect("list connections");
    let existing: Vec<SavedConnection> =
        serde_json::from_value(existing_val).unwrap_or_default();

    let gp7_params = ConnectionParams {
        driver: "greenplum".to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(15435),
        username: Some("gpadmin".to_string()),
        password: Some("LabPassword123!".to_string()),
        database: DatabaseSelection::Single("corp_dwh".to_string()),
        save_in_keychain: Some(true),
        access_mode: Some(AccessMode::SandboxWrite),
        allowed_write_schemas: vec!["sandbox_*".to_string()],
        ..ConnectionParams::default()
    };

    let mssql_params = ConnectionParams {
        driver: "sqlserver".to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(11433),
        username: Some("sa".to_string()),
        password: Some("LabPassword123!".to_string()),
        database: DatabaseSelection::Single("corp_dwh".to_string()),
        ssl_mode: Some("require".to_string()),
        save_in_keychain: Some(true),
        access_mode: Some(AccessMode::SandboxWrite),
        allowed_write_schemas: vec!["sandbox_*".to_string()],
        ..ConnectionParams::default()
    };

    let demo_conns = [
        ("corp_dwh (PG16 Demo)", build_demo_pg_params()),
        ("corp_dwh (Greenplum 7 MPP)", gp7_params),
        ("corp_dwh (MS SQL 2022)", mssql_params),
    ];

    for (conn_name, params) in demo_conns {
        if !existing.iter().any(|c| c.name == conn_name) {
            let saved = exec_conn(
                &runtime,
                &state,
                ConnectionCommand::SaveConnection {
                    name: conn_name.to_string(),
                    params,
                    plugin_secret_changes: None,
                    detect_json_in_text_columns: None,
                    environment: Some("development".to_string()),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("save {conn_name} connection: {e}"));
            println!(
                "Created system connection '{conn_name}': {}",
                saved.get("id").and_then(Value::as_str).unwrap_or("?")
            );
        } else {
            println!("System connection '{conn_name}' already exists");
        }
    }

    // 4. Link docker/testbench/demo_scripts folder
    let demo_scripts = repo_root().join("docker").join("testbench").join("demo_scripts");
    let linked = link_folder(
        &links_file_path(runtime.paths.config_dir()),
        demo_scripts.to_str().unwrap(),
    )
    .expect("link demo_scripts in system profile");
    println!("Linked system folder: {} -> {}", linked.name, linked.path);
}
