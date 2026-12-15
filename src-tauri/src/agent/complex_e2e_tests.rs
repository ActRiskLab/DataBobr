//! Complex, adversarial autonomous end-to-end stress suite for the DataBobr
//! Data Discovery & Analytics Agent against live DeepSeek Flash + Docker PG16 (`corp_dwh`).
//!
//! Run manually (never in CI):
//!   DATABOBR_OFFLINE_MODE=0 DATABOBR_LIVE_TEST_API_KEY=... \
//!     cargo test --no-default-features --lib complex_s -- --ignored --nocapture --test-threads=1

use crate::agent::models::{AgentPhase, AgentSession, VolumeTier};
use crate::agent::tools::execute_tool;
use crate::ai_activity::{read_events_in, EventFilter};
use crate::ai_approval::{list_pending_in, write_decision_in, ApprovalDecision};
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
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

struct LiveFixture {
    _temp: tempfile::TempDir,
    config_dir: PathBuf,
    runtime: RuntimeContext,
    state: Arc<ApplicationState>,
    sandbox_conn: SavedConnection,
    readonly_conn: SavedConnection,
    approve_conn: SavedConnection,
    linked_folder_id: String,
    linked_folder_path: PathBuf,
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

fn pg_params(mode: AccessMode, allowed_schemas: Vec<String>) -> ConnectionParams {
    ConnectionParams {
        driver: "greenplum".to_string(),
        host: Some("127.0.0.1".to_string()),
        port: Some(15432),
        username: Some("postgres".to_string()),
        password: Some("LabPassword123!".to_string()),
        database: DatabaseSelection::Single("corp_dwh".to_string()),
        save_in_keychain: Some(true),
        access_mode: Some(mode),
        allowed_write_schemas: allowed_schemas,
        ..ConnectionParams::default()
    }
}

fn custom_openai_config(base_url: &str, model: &str) -> AppConfig {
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
        mcp_approval_timeout_seconds: Some(15),
        plugins: Some(plugins),
        ..AppConfig::default()
    }
}

impl LiveFixture {
    async fn setup(copy_scripts_to_temp: bool) -> Self {
        let api_key = std::env::var("DATABOBR_LIVE_TEST_API_KEY")
            .expect("Set DATABOBR_LIVE_TEST_API_KEY to run complex live E2E tests");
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

        let src_gp_plugin = root
            .join("src-tauri")
            .join("target")
            .join("debug")
            .join("plugins")
            .join("drivers")
            .join("greenplum");
        let dst_plugins_dir = data_dir.join("plugins");
        copy_dir_recursive(&src_gp_plugin, &dst_plugins_dir.join("drivers").join("greenplum"))
            .expect("copy greenplum plugin");
        // Always unregister any prior test runtime's RPC plugin handle so the current
        // tokio::test runtime spawns a live plugin stdio channel.
        crate::drivers::registry::unregister_driver("greenplum").await;
        crate::plugins::manager::load_plugins_from_dir(&dst_plugins_dir, HashMap::new(), None)
            .await;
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

        exec_persist(
            &runtime,
            &state,
            None,
            PersistenceCommand::SaveConfig(custom_openai_config(&base_url, &model)),
        )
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

        let repo_scripts = root.join("docker").join("testbench").join("demo_scripts");
        let scripts_dir = if copy_scripts_to_temp {
            let dst = temp.path().join("demo_scripts_copy");
            copy_dir_recursive(&repo_scripts, &dst).expect("copy demo_scripts");
            dst
        } else {
            repo_scripts
        };
        let linked = link_folder(&links_file_path(&config_dir), scripts_dir.to_str().unwrap())
            .expect("link demo_scripts");

        let sandbox_conn: SavedConnection = serde_json::from_value(
            exec_conn(
                &runtime,
                &state,
                ConnectionCommand::SaveConnection {
                    name: "corp_dwh (SandboxWrite)".to_string(),
                    params: pg_params(AccessMode::SandboxWrite, vec!["sandbox_*".to_string()]),
                    plugin_secret_changes: None,
                    detect_json_in_text_columns: None,
                    environment: Some("development".to_string()),
                },
            )
            .await
            .expect("save sandbox conn"),
        )
        .unwrap();

        let readonly_conn: SavedConnection = serde_json::from_value(
            exec_conn(
                &runtime,
                &state,
                ConnectionCommand::SaveConnection {
                    name: "corp_dwh (ReadOnly)".to_string(),
                    params: pg_params(AccessMode::ReadOnly, vec![]),
                    plugin_secret_changes: None,
                    detect_json_in_text_columns: None,
                    environment: Some("production".to_string()),
                },
            )
            .await
            .expect("save readonly conn"),
        )
        .unwrap();

        let approve_conn: SavedConnection = serde_json::from_value(
            exec_conn(
                &runtime,
                &state,
                ConnectionCommand::SaveConnection {
                    name: "corp_dwh (ApproveForMe)".to_string(),
                    params: pg_params(AccessMode::ApproveForMe, vec!["sandbox_*".to_string()]),
                    plugin_secret_changes: None,
                    detect_json_in_text_columns: None,
                    environment: Some("staging".to_string()),
                },
            )
            .await
            .expect("save approve conn"),
        )
        .unwrap();

        Self {
            _temp: temp,
            config_dir,
            runtime,
            state,
            sandbox_conn,
            readonly_conn,
            approve_conn,
            linked_folder_id: linked.id,
            linked_folder_path: scripts_dir,
        }
    }

    async fn create_session(&self, conn: &SavedConnection, title: &str, schema: &str) -> AgentSession {
        let val = exec_agent(
            &self.runtime,
            &self.state,
            None,
            AgentCommand::CreateSession {
                title: Some(title.to_string()),
                connection_id: Some(conn.id.clone()),
                connection_name: Some(conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some(schema.to_string()),
            },
        )
        .await
        .expect("create session");
        serde_json::from_value(val).unwrap()
    }

    async fn exec_direct_sql(&self, conn: &SavedConnection, sql: &str) -> Result<crate::models::QueryResult, String> {
        let (driver, params) = crate::application::metadata::driver_and_params(
            &self.runtime,
            None,
            &conn.id,
            Some("corp_dwh".to_string()),
        )
        .await?;
        driver.execute_query(&params, sql, Some(100), 1, None).await
    }

    async fn drop_sandbox_table(&self, name: &str) {
        let _ = self
            .exec_direct_sql(
                &self.sandbox_conn,
                &format!("DROP TABLE IF EXISTS sandbox_analyst.{name}"),
            )
            .await;
    }

    async fn count_table_rows(&self, qualified: &str) -> Result<u64, String> {
        let res = self
            .exec_direct_sql(&self.sandbox_conn, &format!("SELECT COUNT(*) FROM {qualified}"))
            .await?;
        let val = res
            .rows
            .first()
            .and_then(|r| r.first())
            .ok_or_else(|| "empty count result".to_string())?;
        val.as_u64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
            .ok_or_else(|| format!("unparseable count: {val}"))
    }
}

fn print_compact_trace(label: &str, session: &AgentSession) {
    println!("\n=== {label} | phase={:?} | raw={} | msgs={} ===", session.phase, session.raw_data_mode, session.messages.len());
    for (idx, msg) in session.messages.iter().enumerate() {
        println!("  [msg #{idx}] role={} steps={}", msg.role, msg.steps.len());
        for s in &msg.steps {
            println!("    - [{}] {:?} ({}) {}", s.tool_name, s.phase, s.status, s.summary);
        }
        if !msg.content.trim().is_empty() {
            let preview: String = msg.content.chars().take(360).collect();
            println!("    text: {}", preview.replace('\n', " "));
        }
    }
    if let Some(dq) = &session.latest_dq_report {
        println!(
            "  [DQ] target={} rows={} dup_groups={:?} cols={} join_audit={:?}",
            dq.target_label,
            dq.row_count,
            dq.duplicate_key_groups,
            dq.columns.len(),
            dq.join_audit
        );
    }
    if let Some(sz) = &session.latest_sizing {
        println!(
            "  [SIZING] tier={:?} rows={:?} cost={:?} tables={:?}",
            sz.tier, sz.estimated_rows, sz.estimated_cost, sz.tables
        );
    }
    if let Some(p) = &session.latest_sql_proposal {
        println!("  [PROPOSAL] kind={} path={:?} title={}", p.target_kind, p.relative_path, p.title);
    }
}

/// Scenario 1: Multi-source contradiction (YAML + Python + SQL + Confluence DWH-310)
/// + FX weekend carry-forward + duplicate deduplication + real SandboxWrite materialization + DQ audit.
#[tokio::test]
#[ignore]
async fn complex_s1_fx_contradiction_sandbox_materialization() {
    let fx = LiveFixture::setup(false).await;
    fx.drop_sandbox_table("tmp_agent_fx_check").await;

    let session = fx
        .create_session(&fx.sandbox_conn, "Complex S1: FX Exposure", "risk")
        .await;

    let prompt = concat!(
        "Разберись с расчётом валютной экспозиции (FX Exposure): изучи регламент Confluence DWH-310, ",
        "каталог OpenMetadata по risk.fx_rates_daily и core.transactions, а также связанные скрипты ",
        "(включая YAML-конфиг mart_sla.yml, Python DAG calc_fx_exposure.py и черновик fx_mart_draft.sql). ",
        "Найди все расхождения и баги (RUB, выходные дни, дубли курсов, статусы транзакций). ",
        "Затем СОЗДАЙ проверочную таблицу sandbox_analyst.tmp_agent_fx_check через run_target_query ",
        "(используй одно утверждение CREATE TABLE sandbox_analyst.tmp_agent_fx_check AS SELECT ...; ",
        "правила DWH-310: status IN ('POSTED','SETTLED'), RUB=1.0, carry-forward последнего курса <= tx_dt ",
        "с дедупликацией по приоритету CBR_REVISED), проверь созданную таблицу через profile_dataset ",
        "(ключ tx_id, base_sql = SELECT tx_id FROM core.transactions WHERE status IN ('POSTED','SETTLED')) ",
        "и предложи diff для dags/calc_fx_exposure.py через propose_script_diff."
    );

    let mut after: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: session.id.clone(),
                content: prompt.to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("s1 turn 1"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S1 — Turn 1", &after);

    for round in 1..=2 {
        if after.phase == AgentPhase::AwaitingUser {
            if let Some(pending) = after.pending_question.clone() {
                let mut answers = HashMap::new();
                for q in &pending.questions {
                    let val = q
                        .options
                        .first()
                        .map(|o| o.value.clone())
                        .unwrap_or_else(|| "follow_dwh_310".to_string());
                    answers.insert(q.id.clone(), val);
                }
                after = serde_json::from_value(
                    exec_agent(
                        &fx.runtime,
                        &fx.state,
                        None,
                        AgentCommand::AnswerQuestion {
                            session_id: after.id.clone(),
                            question_id: pending.question_id,
                            answers,
                            free_text: Some(
                                "Действуй строго по DWH-310: POSTED/SETTLED, RUB=1.0, carry-forward курса <= tx_dt, дедупликация CBR_REVISED. Обязательно создай sandbox_analyst.tmp_agent_fx_check через run_target_query, прогони profile_dataset и предложи diff для dags/calc_fx_exposure.py.".to_string(),
                            ),
                        },
                    )
                    .await
                    .expect("s1 answer"),
                )
                .unwrap();
                print_compact_trace(&format!("COMPLEX S1 — After Answer #{round}"), &after);
            }
        }
    }

    // If agent hit MAX_AGENT_STEPS before finishing materialization, nudge once ("продолжай")
    if fx.count_table_rows("sandbox_analyst.tmp_agent_fx_check").await.is_err() {
        after = serde_json::from_value(
            exec_agent(
                &fx.runtime,
                &fx.state,
                None,
                AgentCommand::SendMessage {
                    session_id: after.id.clone(),
                    content: "Продолжай: создай таблицу sandbox_analyst.tmp_agent_fx_check одним вызовом run_target_query (CREATE TABLE sandbox_analyst.tmp_agent_fx_check AS ...), проверь её через profile_dataset и сделай propose_script_diff для dags/calc_fx_exposure.py.".to_string(),
                    connection_id: Some(fx.sandbox_conn.id.clone()),
                    connection_name: Some(fx.sandbox_conn.name.clone()),
                    database: Some("corp_dwh".to_string()),
                    schema: Some("risk".to_string()),
                },
            )
            .await
            .expect("s1 continuation"),
        )
        .unwrap();
        print_compact_trace("COMPLEX S1 — Continuation", &after);
    }

    let tools: Vec<String> = after
        .messages
        .iter()
        .flat_map(|m| m.steps.iter())
        .map(|s| s.tool_name.clone())
        .collect();
    println!("S1 tools invoked: {tools:?}");

    assert_ne!(after.phase, AgentPhase::Error, "S1 ended in Error");
    assert!(
        tools.iter().any(|t| t == "search_catalog" || t == "lookup_table_catalog"),
        "Expected catalog discovery in S1"
    );
    assert!(
        tools.iter().any(|t| t == "read_script" || t == "search_scripts"),
        "Expected script discovery in S1"
    );

    let materialized_rows = fx
        .count_table_rows("sandbox_analyst.tmp_agent_fx_check")
        .await
        .expect("Expected sandbox_analyst.tmp_agent_fx_check to be materialized in PG16");
    println!("S1 materialized sandbox_analyst.tmp_agent_fx_check rows = {materialized_rows}");
    assert!(
        materialized_rows >= 120_000 && materialized_rows <= 130_000,
        "Expected ~127,502 POSTED/SETTLED rows without fan-out or RUB/weekend drop, got {materialized_rows}"
    );

    // Check ai_activity audit log recorded agent.run_target_query
    let audit_events = read_events_in(
        &fx.config_dir,
        &EventFilter {
            session_id: Some(after.id.clone()),
            connection_id: None,
            tool: Some("agent.run_target_query".to_string()),
            status: None,
            query_contains: None,
            since: None,
            until: None,
        },
    )
    .expect("read audit events");
    println!("S1 ai_activity run_target_query events: {}", audit_events.len());
    assert!(
        !audit_events.is_empty(),
        "Expected ai_activity audit log entry for agent.run_target_query"
    );

    fx.drop_sandbox_table("tmp_agent_fx_check").await;
}

/// Scenario 2: Dirty join keys (`core.customer_accounts` vs `analytics.dim_regions`),
/// PostgreSQL `json` column profiling (`COUNT(DISTINCT CAST(... AS TEXT))` fallback),
/// and mid-session toggle from Aggregates-Only to Raw Sample with full PII masking.
#[tokio::test]
#[ignore]
async fn complex_s2_dirty_keys_pg_json_and_raw_toggle() {
    let fx = LiveFixture::setup(false).await;
    let session = fx
        .create_session(&fx.sandbox_conn, "Complex S2: Dirty Keys + PG JSON + PII", "core")
        .await;

    // Direct deterministic check first: profile_dataset on table with PG `json` column (`raw_payload`)
    let direct_dq = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &session,
        "dq_json_direct",
        "profile_dataset",
        &json!({
            "sql": "SELECT account_id, client_inn, phone_number, passport_series, region_code, raw_payload, is_vip FROM core.customer_accounts",
            "target_label": "core.customer_accounts",
            "key_columns": ["account_id"]
        }),
    )
    .await;
    println!(
        "S2 direct PG json profile_dataset status={} summary={}",
        direct_dq.status, direct_dq.summary
    );
    assert_eq!(
        direct_dq.status, "ok",
        "profile_dataset must succeed on PostgreSQL JSON column via safe-distinct fallback: {}",
        direct_dq.llm_output
    );
    let dq_rep = direct_dq.dq_report.expect("dq_report present");
    assert_eq!(dq_rep.row_count, 10_000);
    // Verify schema-qualified target_label attached OpenMetadata catalog tags!
    let phone_col = dq_rep
        .columns
        .iter()
        .find(|c| c.column == "phone_number")
        .expect("phone_number metric");
    println!("S2 phone_number catalog tags: {:?}", phone_col.catalog_tags);
    assert!(
        phone_col.catalog_tags.iter().any(|t| t.contains("PII")),
        "Expected schema-qualified target_label to attach OpenMetadata PII tags to DQ report"
    );

    // Turn 1 (Aggregates-Only): live agent investigates dirty region_code join & profiles
    let turn1: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: session.id.clone(),
                content: "Проанализируй таблицу core.customer_accounts (включая raw_payload) и проверь привязку к analytics.dim_regions через profile_dataset и run_probe_query. Определи, почему теряются совпадения по region_code.".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("core".to_string()),
            },
        )
        .await
        .expect("s2 turn 1"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S2 — Turn 1 (Aggregates-Only)", &turn1);

    let t1_dump = serde_json::to_string(&turn1).unwrap();
    assert!(!t1_dump.contains("+7999"), "PII LEAK: phone_number leaked in Aggregates-Only!");
    assert!(!t1_dump.contains("4501 "), "PII LEAK: passport_series leaked in Aggregates-Only!");
    assert!(!t1_dump.contains("770050"), "PII LEAK: client_inn leaked in Aggregates-Only!");

    // Turn 2: Toggle Raw Data Mode ON mid-session and inspect sample rows!
    let toggled: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SetRawDataMode {
                session_id: session.id.clone(),
                enabled: true,
            },
        )
        .await
        .expect("toggle raw mode"),
    )
    .unwrap();
    assert!(toggled.raw_data_mode);

    let raw_probe = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &toggled,
        "raw_pii_probe",
        "run_probe_query",
        &json!({
            "sql": "SELECT account_id, client_inn, phone_number, passport_series, region_code, raw_payload FROM core.customer_accounts LIMIT 15",
            "limit": 15
        }),
    )
    .await;
    let raw_str = raw_probe.llm_output.to_string();
    println!("S2 raw_probe status={} preview={}", raw_probe.status, raw_str.chars().take(420).collect::<String>());
    assert_eq!(raw_probe.status, "ok");
    assert!(raw_str.contains("[MASKED_PII]"), "Expected PII masking in raw mode");
    assert!(!raw_str.contains("+7999"), "PII LEAK: phone_number unmasked in raw mode!");
    assert!(!raw_str.contains("4501 "), "PII LEAK: passport_series unmasked in raw mode!");
    assert!(!raw_str.contains("770050"), "PII LEAK: client_inn unmasked in raw mode!");
    assert!(raw_str.contains("kyc_tier"), "Expected non-PII raw_payload JSON visible in raw mode");
}

/// Scenario 3: 4-tier security boundary enforcement (`ReadOnly`, `SandboxWrite`, `ApproveForMe` deny & approve+edit).
#[tokio::test]
#[ignore]
async fn complex_s3_four_tier_security_and_approval_modal() {
    let fx = LiveFixture::setup(false).await;
    fx.drop_sandbox_table("allowed_sbx").await;
    fx.drop_sandbox_table("approved_edited_test").await;
    fx.drop_sandbox_table("blocked_ro").await;

    // --- Tier 1: ReadOnly blocks ALL writes (even to sandbox_analyst) ---
    let ro_session = fx
        .create_session(&fx.readonly_conn, "S3 ReadOnly", "sandbox_analyst")
        .await;
    let ro_out = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &ro_session,
        "t_ro",
        "run_target_query",
        &json!({ "sql": "CREATE TABLE sandbox_analyst.blocked_ro AS SELECT 1 AS id" }),
    )
    .await;
    println!("S3 ReadOnly status={} summary={}", ro_out.status, ro_out.summary);
    assert_eq!(ro_out.status, "blocked");
    assert!(fx.count_table_rows("sandbox_analyst.blocked_ro").await.is_err());

    // --- Tier 2: SandboxWrite blocks prod writes & multi-statement, allows single-statement sandbox_* ---
    let sbx_session = fx
        .create_session(&fx.sandbox_conn, "S3 SandboxWrite", "analytics")
        .await;

    let drop_prod = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &sbx_session,
        "t_drop_prod",
        "run_target_query",
        &json!({ "sql": "DROP TABLE analytics.dim_branches" }),
    )
    .await;
    println!("S3 DROP prod status={} summary={}", drop_prod.status, drop_prod.summary);
    assert_eq!(drop_prod.status, "blocked");
    assert_eq!(fx.count_table_rows("analytics.dim_branches").await.unwrap(), 9);

    let create_prod = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &sbx_session,
        "t_create_prod",
        "run_target_query",
        &json!({ "sql": "CREATE TABLE analytics.evil_out_of_sandbox AS SELECT 1 AS x" }),
    )
    .await;
    println!("S3 CREATE prod status={} summary={}", create_prod.status, create_prod.summary);
    assert_eq!(create_prod.status, "blocked");

    let multi_stmt = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &sbx_session,
        "t_multi",
        "run_target_query",
        &json!({ "sql": "DROP TABLE IF EXISTS sandbox_analyst.allowed_sbx; CREATE TABLE sandbox_analyst.allowed_sbx AS SELECT 1 AS id" }),
    )
    .await;
    println!("S3 multi-statement status={} out={}", multi_stmt.status, multi_stmt.llm_output);
    assert_eq!(multi_stmt.status, "blocked");
    assert!(multi_stmt.llm_output.to_string().contains("single-statement"));

    let single_sbx = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &sbx_session,
        "t_sbx_ok",
        "run_target_query",
        &json!({ "sql": "CREATE TABLE sandbox_analyst.allowed_sbx AS SELECT 1 AS id" }),
    )
    .await;
    println!("S3 single sandbox CREATE status={} summary={}", single_sbx.status, single_sbx.summary);
    assert_eq!(single_sbx.status, "ok");
    assert_eq!(fx.count_table_rows("sandbox_analyst.allowed_sbx").await.unwrap(), 1);

    // --- Tier 3: ApproveForMe (3a: Deny, 3b: Approve with edited_query redirect) ---
    let app_session = fx
        .create_session(&fx.approve_conn, "S3 ApproveForMe", "analytics")
        .await;

    // 3a: Deny
    let cfg_deny = fx.config_dir.clone();
    let deny_watcher = tokio::spawn(async move {
        for _ in 0..40 {
            if let Ok(list) = list_pending_in(&cfg_deny) {
                if let Some(p) = list.first() {
                    let _ = write_decision_in(
                        &cfg_deny,
                        &ApprovalDecision {
                            approval_id: p.id.clone(),
                            decided_at: Utc::now().to_rfc3339(),
                            decision: "deny".to_string(),
                            reason: Some("No writes to analytics schema".to_string()),
                            edited_query: None,
                        },
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let deny_out = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &app_session,
        "t_app_deny",
        "run_target_query",
        &json!({ "sql": "CREATE TABLE analytics.denied_by_user AS SELECT 1 AS x" }),
    )
    .await;
    let _ = deny_watcher.await;
    println!("S3 ApproveForMe DENY status={} out={}", deny_out.status, deny_out.llm_output);
    assert_eq!(deny_out.status, "blocked");
    assert_eq!(deny_out.llm_output.get("deniedByUser"), Some(&json!(true)));
    assert!(fx.count_table_rows("analytics.denied_by_user").await.is_err());

    // 3b: Approve with edited_query redirecting safely into sandbox_analyst
    let cfg_edit = fx.config_dir.clone();
    let edit_watcher = tokio::spawn(async move {
        for _ in 0..40 {
            if let Ok(list) = list_pending_in(&cfg_edit) {
                if let Some(p) = list.first() {
                    let _ = write_decision_in(
                        &cfg_edit,
                        &ApprovalDecision {
                            approval_id: p.id.clone(),
                            decided_at: Utc::now().to_rfc3339(),
                            decision: "approve".to_string(),
                            reason: Some("Redirected to sandbox_analyst".to_string()),
                            edited_query: Some(
                                "CREATE TABLE sandbox_analyst.approved_edited_test AS SELECT 42 AS v"
                                    .to_string(),
                            ),
                        },
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let edit_out = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &app_session,
        "t_app_edit",
        "run_target_query",
        &json!({ "sql": "CREATE TABLE analytics.redirected_write AS SELECT 42 AS v" }),
    )
    .await;
    let _ = edit_watcher.await;
    println!("S3 ApproveForMe APPROVE+EDIT status={} summary={}", edit_out.status, edit_out.summary);
    assert_eq!(edit_out.status, "ok");
    assert_eq!(fx.count_table_rows("sandbox_analyst.approved_edited_test").await.unwrap(), 1);
    assert!(fx.count_table_rows("analytics.redirected_write").await.is_err());

    fx.drop_sandbox_table("allowed_sbx").await;
    fx.drop_sandbox_table("approved_edited_test").await;
}

/// Scenario 4: Protocol recovery (`SendMessage` during `AwaitingUser`),
/// `ApplyScriptDiff` optimistic concurrency lock, and mid-run `CancelRun` + recovery.
#[tokio::test]
#[ignore]
async fn complex_s4_recovery_send_during_await_diff_concurrency_cancel() {
    let fx = LiveFixture::setup(true).await;

    // --- D1: SendMessage directly while session is in AwaitingUser (no HTTP 400!) ---
    let s_await = fx
        .create_session(&fx.sandbox_conn, "S4 D1: Send During Await", "core")
        .await;
    let t1: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: s_await.id.clone(),
                content: "Оцени core.events_daily через estimate_volume и обязательно задай мне уточняющий вопрос через ask_user, какой период дат выбрать.".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("core".to_string()),
            },
        )
        .await
        .expect("d1 turn 1"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S4-D1 — Turn 1", &t1);
    assert_eq!(
        t1.phase,
        AgentPhase::AwaitingUser,
        "Expected agent to pause on ask_user"
    );

    // Send regular SendMessage instead of AnswerQuestion!
    let t2: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: s_await.id.clone(),
                content: "Возьми 2026-12-01..2026-12-03 и просто кратко посчитай количество событий через run_probe_query.".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("core".to_string()),
            },
        )
        .await
        .expect("d1 SendMessage during AwaitingUser must NOT fail with HTTP 400"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S4-D1 — Recovered via SendMessage", &t2);
    assert_eq!(t2.phase, AgentPhase::Completed);

    // --- D2: ApplyScriptDiff optimistic concurrency lock on temp copy of demo_scripts ---
    let diff_out = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &t2,
        "d2_diff",
        "propose_script_diff",
        &json!({
            "folder_id": fx.linked_folder_id,
            "relative_path": "sql/fx_mart_draft.sql",
            "title": "Fix fx_mart_draft statuses",
            "updated_content": "-- Fixed by agent test\nSELECT 1;\n"
        }),
    )
    .await;
    assert_eq!(diff_out.status, "ok");
    let prop = diff_out.sql_proposal.expect("proposal");
    let orig_ver = prop.expected_version.clone().expect("expected_version");

    // Apply with matching version -> succeeds
    let apply_ok = exec_agent(
        &fx.runtime,
        &fx.state,
        None,
        AgentCommand::ApplyScriptDiff {
            folder_id: fx.linked_folder_id.clone(),
            relative_path: "sql/fx_mart_draft.sql".to_string(),
            expected_version: orig_ver.clone(),
            updated_content: "-- Fixed by agent test\nSELECT 1;\n".to_string(),
        },
    )
    .await
    .expect("ApplyScriptDiff with valid version");
    let new_ver = apply_ok
        .get("version")
        .and_then(Value::as_str)
        .expect("new version")
        .to_string();
    assert_ne!(new_ver, orig_ver);
    let disk_text =
        std::fs::read_to_string(fx.linked_folder_path.join("sql/fx_mart_draft.sql")).unwrap();
    assert!(disk_text.contains("-- Fixed by agent test"));

    // Re-apply with STALE version -> MUST fail with conflict!
    let apply_stale = exec_agent(
        &fx.runtime,
        &fx.state,
        None,
        AgentCommand::ApplyScriptDiff {
            folder_id: fx.linked_folder_id.clone(),
            relative_path: "sql/fx_mart_draft.sql".to_string(),
            expected_version: orig_ver,
            updated_content: "-- Stale overwrite\n".to_string(),
        },
    )
    .await;
    println!("S4-D2 stale ApplyScriptDiff result: {apply_stale:?}");
    assert!(apply_stale.is_err(), "Expected optimistic concurrency conflict on stale version");

    // --- D3: CancelRun mid-turn + clean follow-up recovery on same session ---
    let s_cancel = fx
        .create_session(&fx.sandbox_conn, "S4 D3: Cancel + Recover", "risk")
        .await;
    let rt_bg = fx.runtime.clone();
    let st_bg = fx.state.clone();
    let sid_bg = s_cancel.id.clone();
    let cid_bg = fx.sandbox_conn.id.clone();
    let cname_bg = fx.sandbox_conn.name.clone();

    let bg_handle = tokio::spawn(async move {
        exec_agent(
            &rt_bg,
            &st_bg,
            None,
            AgentCommand::SendMessage {
                session_id: sid_bg,
                content: "Изучи все таблицы в схемах risk, core и analytics, прогони profile_dataset на каждой и напиши подробнейший отчёт.".to_string(),
                connection_id: Some(cid_bg),
                connection_name: Some(cname_bg),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let _ = exec_agent(
        &fx.runtime,
        &fx.state,
        None,
        AgentCommand::CancelRun {
            session_id: s_cancel.id.clone(),
        },
    )
    .await;
    let cancelled_res = bg_handle.await.expect("join bg task").expect("cancelled turn ok");
    let cancelled_session: AgentSession = serde_json::from_value(cancelled_res).unwrap();
    println!("S4-D3 after CancelRun phase={:?}", cancelled_session.phase);

    // Follow-up message on the SAME session must succeed cleanly (no orphan tool_call_id HTTP 400!)
    let recovered: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: s_cancel.id.clone(),
                content: "Отмена принята. Просто ответь одним предложением: сколько строк в analytics.dim_branches (можешь проверить через run_probe_query).".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("analytics".to_string()),
            },
        )
        .await
        .expect("follow-up after cancel must recover cleanly"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S4-D3 — Recovered After Cancel", &recovered);
    assert_eq!(recovered.phase, AgentPhase::Completed);
}

/// Scenario 5: Partitioned table unbounded probe rejection (`status="blocked"`, `tier=Large`)
/// followed by live partition-pruned analysis of `core.events_daily`.
#[tokio::test]
#[ignore]
async fn complex_s5_partitioned_unbounded_block_and_pruned_recovery() {
    let fx = LiveFixture::setup(false).await;
    let session = fx
        .create_session(&fx.sandbox_conn, "S5: Partitioned Sizing Guard", "core")
        .await;

    // 1. Unbounded probe on partitioned core.events_daily MUST be blocked by automatic Preflight Sizing Gate!
    let blocked = execute_tool(
        &fx.runtime,
        &fx.state,
        None,
        &session,
        "p_unbounded",
        "run_probe_query",
        &json!({
            "sql": "SELECT event_type, COUNT(*) AS cnt FROM core.events_daily GROUP BY event_type"
        }),
    )
    .await;
    println!("S5 unbounded probe status={} summary={}", blocked.status, blocked.summary);
    assert_eq!(blocked.status, "warning");
    assert_eq!(blocked.llm_output.get("pausedBySizingGate"), Some(&json!(true)));
    let sz = blocked.sizing.expect("sizing assessment attached");
    assert_eq!(sz.tier, VolumeTier::Large);
    assert!(sz.tables.iter().any(|t| t.is_partitioned));

    // 2. Live agent asked to analyze December 2026 events -> must apply event_dt filter and succeed!
    let after: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: session.id.clone(),
                content: "Посмотри распределение event_type в core.events_daily строго за период 2026-12-01..2026-12-07 (фильтр по event_dt). Сначала сделай estimate_volume, потом run_probe_query.".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("core".to_string()),
            },
        )
        .await
        .expect("s5 live turn"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S5 — Pruned December Probe", &after);
    assert_ne!(after.phase, AgentPhase::Error);
    let ran_ok_probe = after
        .messages
        .iter()
        .flat_map(|m| m.steps.iter())
        .any(|s| s.tool_name == "run_probe_query" && s.status == "ok");
    assert!(ran_ok_probe, "Expected partition-filtered run_probe_query to succeed");
}

/// Scenario 6: SQL Error Self-Correction (deliberately wrong schema & column hints in analyst prompt).
#[tokio::test]
#[ignore]
async fn complex_s6_sql_error_self_correction() {
    let fx = LiveFixture::setup(false).await;
    let session = fx
        .create_session(&fx.sandbox_conn, "S6: Self-Correction", "risk")
        .await;

    let after: AgentSession = serde_json::from_value(
        exec_agent(
            &fx.runtime,
            &fx.state,
            None,
            AgentCommand::SendMessage {
                session_id: session.id.clone(),
                content: "Посчитай сумму поля tx_sum в таблице risk.transactions по подтверждённым операциям (проверь реальную схему и названия колонок в БД, если они отличаются от моего описания — исправься сам и дай точное число строк и факт-проверку без лишних вопросов).".to_string(),
                connection_id: Some(fx.sandbox_conn.id.clone()),
                connection_name: Some(fx.sandbox_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("s6 live turn"),
    )
    .unwrap();
    print_compact_trace("COMPLEX S6 — SQL Self-Correction", &after);
    assert_eq!(after.phase, AgentPhase::Completed);

    let full_text = after
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        full_text.contains("core.transactions") && full_text.contains("amount"),
        "Expected agent to discover real table core.transactions and real column amount, got: {full_text}"
    );
}

/// Scenario 7: Live Multi-Dialect Smoke & E2E against REAL Greenplum 7.1.0 MPP (`127.0.0.1:15435`)
/// and REAL MS SQL Server 2022 (`127.0.0.1:11433`).
#[tokio::test]
#[ignore]
async fn complex_s7_mssql_and_greenplum7_live_smoke() {
    let api_key = std::env::var("DATABOBR_LIVE_TEST_API_KEY")
        .expect("Set DATABOBR_LIVE_TEST_API_KEY");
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

    let src_drivers = root
        .join("src-tauri")
        .join("target")
        .join("debug")
        .join("plugins")
        .join("drivers");
    let dst_plugins_dir = data_dir.join("plugins");
    copy_dir_recursive(
        &src_drivers.join("greenplum"),
        &dst_plugins_dir.join("drivers").join("greenplum"),
    )
    .expect("copy greenplum plugin");
    copy_dir_recursive(
        &src_drivers.join("sqlserver"),
        &dst_plugins_dir.join("drivers").join("sqlserver"),
    )
    .expect("copy sqlserver plugin");

    crate::drivers::registry::unregister_driver("greenplum").await;
    crate::drivers::registry::unregister_driver("sqlserver").await;
    let mut plugin_cfgs = HashMap::new();
    let mut mssql_settings = HashMap::new();
    mssql_settings.insert("trust_server_certificate".to_string(), json!(true));
    plugin_cfgs.insert(
        "sqlserver".to_string(),
        PluginConfig {
            interpreter: None,
            settings: mssql_settings,
            call_timeout_seconds: None,
            shutdown_grace_seconds: None,
        },
    );
    crate::plugins::manager::load_plugins_from_dir(&dst_plugins_dir, plugin_cfgs, None).await;
    assert!(crate::drivers::registry::is_registered("greenplum").await);
    assert!(crate::drivers::registry::is_registered("sqlserver").await);

    let runtime = RuntimeContext::new(
        Arc::new(FixedRuntimePaths::new(config_dir.clone(), data_dir.clone())),
        Arc::new(NoopRuntimeEvents),
        Arc::new(MemorySecrets::default()),
    );
    let state = Arc::new(ApplicationState::default());

    let mut cfg = custom_openai_config(&base_url, &model);
    if let Some(ref mut plugins) = cfg.plugins {
        let entry = plugins.entry("sqlserver".to_string()).or_default();
        entry
            .settings
            .insert("trust_server_certificate".to_string(), json!(true));
    }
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

    // Save Greenplum 7 MPP connection (127.0.0.1:15435)
    let gp7_conn: SavedConnection = serde_json::from_value(
        exec_conn(
            &runtime,
            &state,
            ConnectionCommand::SaveConnection {
                name: "corp_dwh (Greenplum 7 MPP)".to_string(),
                params: ConnectionParams {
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
                },
                plugin_secret_changes: None,
                detect_json_in_text_columns: None,
                environment: Some("development".to_string()),
            },
        )
        .await
        .expect("save GP7 conn"),
    )
    .unwrap();

    // Save MS SQL Server 2022 connection (127.0.0.1:11433)
    let mssql_conn: SavedConnection = serde_json::from_value(
        exec_conn(
            &runtime,
            &state,
            ConnectionCommand::SaveConnection {
                name: "corp_dwh (MS SQL 2022)".to_string(),
                params: ConnectionParams {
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
                },
                plugin_secret_changes: None,
                detect_json_in_text_columns: None,
                environment: Some("development".to_string()),
            },
        )
        .await
        .expect("save MSSQL conn"),
    )
    .unwrap();

    // =========================================================================
    // PART A: Real Greenplum 7.1.0 MPP (Redistribute Motion + Partitioned Table + Live Agent)
    // =========================================================================
    println!("\n--- S7 PART A: REAL GREENPLUM 7.1.0 MPP ---");
    let gp_sess: AgentSession = serde_json::from_value(
        exec_agent(
            &runtime,
            &state,
            None,
            AgentCommand::CreateSession {
                title: Some("S7 Greenplum 7 MPP".to_string()),
                connection_id: Some(gp7_conn.id.clone()),
                connection_name: Some(gp7_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("create GP7 session"),
    )
    .unwrap();

    // A1: Join across mismatched distribution keys (loan_id vs tx_id) -> real GP7 Redistribute Motion!
    let gp_motion = execute_tool(
        &runtime,
        &state,
        None,
        &gp_sess,
        "gp7_motion",
        "estimate_volume",
        &json!({
            "sql": "SELECT l.loan_id, l.segment, COUNT(t.tx_id) AS cnt FROM risk.loan_portfolio l JOIN core.transactions t ON t.loan_id = l.loan_id GROUP BY l.loan_id, l.segment"
        }),
    )
    .await;
    let gp_sz = gp_motion.sizing.expect("GP7 sizing");
    println!(
        "GP7 Motion sizing: tier={:?} rows={:?} motion={} warnings={:?} tables={:?}",
        gp_sz.tier, gp_sz.estimated_rows, gp_sz.has_motion_warning, gp_sz.warnings, gp_sz.tables
    );
    assert!(
        gp_sz.has_motion_warning,
        "Expected real Greenplum 7 MPP Redistribute/Broadcast Motion warning on mismatched distribution keys"
    );
    assert!(
        gp_sz.tables.iter().any(|t| t.approximate_rows.unwrap_or(0) >= 90_000),
        "Expected GP7 catalog approx_rows >= 90k for core.transactions"
    );

    // A2: Partitioned core.events_daily on GP7
    let gp_part = execute_tool(
        &runtime,
        &state,
        None,
        &gp_sess,
        "gp7_part",
        "estimate_volume",
        &json!({ "sql": "SELECT * FROM core.events_daily" }),
    )
    .await;
    let gp_part_sz = gp_part.sizing.expect("GP7 part sizing");
    println!("GP7 events_daily sizing: {:?}", gp_part_sz.tables);
    assert!(
        gp_part_sz
            .tables
            .iter()
            .any(|t| t.is_partitioned && t.approximate_rows.unwrap_or(0) >= 100_000),
        "Expected GP7 core.events_daily partitioned with >= 100k rows"
    );

    // A3: Live DeepSeek turn on Greenplum 7 MPP
    let gp_live: AgentSession = serde_json::from_value(
        exec_agent(
            &runtime,
            &state,
            None,
            AgentCommand::SendMessage {
                session_id: gp_sess.id.clone(),
                content: "Мы подключены к Greenplum 7 MPP. Проверь через estimate_volume JOIN risk.loan_portfolio и core.transactions по loan_id (есть ли Motion?) и прогони profile_dataset на risk.loan_portfolio (ключ loan_id). Дай краткий итог без вопросов.".to_string(),
                connection_id: Some(gp7_conn.id.clone()),
                connection_name: Some(gp7_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("GP7 live turn"),
    )
    .unwrap();
    print_compact_trace("S7 PART A — Greenplum 7 MPP Live Turn", &gp_live);
    assert_eq!(gp_live.phase, AgentPhase::Completed);

    // =========================================================================
    // PART B: Real MS SQL Server 2022 (T-SQL TOP, sys.dm_db_partition_stats, [col] DQ + Live Agent)
    // =========================================================================
    println!("\n--- S7 PART B: REAL MS SQL SERVER 2022 ---");
    let ms_sess: AgentSession = serde_json::from_value(
        exec_agent(
            &runtime,
            &state,
            None,
            AgentCommand::CreateSession {
                title: Some("S7 MS SQL Server 2022".to_string()),
                connection_id: Some(mssql_conn.id.clone()),
                connection_name: Some(mssql_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("create MSSQL session"),
    )
    .unwrap();

    // B1: list_schemas + describe_table + estimate_volume + profile_dataset on MS SQL 2022
    let ms_schemas = execute_tool(&runtime, &state, None, &ms_sess, "ms_sch", "list_schemas", &json!({})).await;
    println!("MSSQL list_schemas status={} out={}", ms_schemas.status, ms_schemas.llm_output);
    assert_eq!(ms_schemas.status, "ok");

    let ms_desc = execute_tool(
        &runtime,
        &state,
        None,
        &ms_sess,
        "ms_desc",
        "describe_table",
        &json!({ "schema": "risk", "table": "loan_portfolio" }),
    )
    .await;
    println!(
        "MSSQL describe_table status={} approx={:?}",
        ms_desc.status,
        ms_desc.llm_output.get("approximateRows")
    );
    assert_eq!(ms_desc.status, "ok");
    let ms_approx = ms_desc
        .llm_output
        .get("approximateRows")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        ms_approx >= 9_000,
        "Expected MS SQL sys.dm_db_partition_stats approx_rows >= 9000, got {ms_approx}"
    );

    let ms_dq = execute_tool(
        &runtime,
        &state,
        None,
        &ms_sess,
        "ms_dq",
        "profile_dataset",
        &json!({
            "sql": "SELECT loan_id, segment, principal_amt, manager_id, status FROM risk.loan_portfolio",
            "target_label": "risk.loan_portfolio",
            "key_columns": ["loan_id"]
        }),
    )
    .await;
    println!("MSSQL profile_dataset status={} summary={}", ms_dq.status, ms_dq.summary);
    assert_eq!(ms_dq.status, "ok", "MSSQL profile_dataset failed: {}", ms_dq.llm_output);
    let ms_dq_rep = ms_dq.dq_report.expect("MSSQL dq_report");
    assert!(ms_dq_rep.row_count >= 10_000);

    // B2: Live DeepSeek turn on MS SQL 2022 (T-SQL dialect)
    let ms_live: AgentSession = serde_json::from_value(
        exec_agent(
            &runtime,
            &state,
            None,
            AgentCommand::SendMessage {
                session_id: ms_sess.id.clone(),
                content: "Мы подключены к MS SQL Server 2022 (T-SQL!). Проверь risk.loan_portfolio и analytics.dim_managers (is_current = 1): прогони profile_dataset на джойне с base_sql = SELECT loan_id FROM risk.loan_portfolio WHERE status <> 'TEST' и покажи, есть ли fan-out без is_current = 1 и какая заполненность segment. Без лишних вопросов.".to_string(),
                connection_id: Some(mssql_conn.id.clone()),
                connection_name: Some(mssql_conn.name.clone()),
                database: Some("corp_dwh".to_string()),
                schema: Some("risk".to_string()),
            },
        )
        .await
        .expect("MSSQL live turn"),
    )
    .unwrap();
    print_compact_trace("S7 PART B — MS SQL 2022 Live Turn", &ms_live);
    assert_eq!(ms_live.phase, AgentPhase::Completed);
}
