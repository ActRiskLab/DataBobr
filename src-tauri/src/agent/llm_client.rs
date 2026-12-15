//! Multi-turn OpenAI-compatible LLM client with native `tool_calls` support,
//! structured JSON fallback parsing, and strict Air-Gap endpoint validation.

use super::models::{LlmFunctionCall, LlmMessage, LlmToolCall};
use crate::ai_assistants::validate_air_gap_endpoint;
use crate::credential_cache::CredentialCache;
use crate::plugins::registry::is_offline_mode;
use crate::runtime::RuntimeContext;
use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct LlmTurnResponse {
    pub content: Option<String>,
    pub tool_calls: Vec<LlmToolCall>,
}

#[async_trait]
pub trait LlmBackend: Send + Sync {
    async fn complete(
        &self,
        messages: &[LlmMessage],
        tools: &[Value],
    ) -> Result<LlmTurnResponse, String>;
}

pub struct OpenAiCompatibleBackend {
    endpoint_url: String,
    model: String,
    api_key: Option<String>,
    api_key_header: String,
    api_key_prefix: String,
    client: Client,
}

impl OpenAiCompatibleBackend {
    pub fn from_runtime(
        runtime: &RuntimeContext,
        cache: &CredentialCache,
    ) -> Result<Self, String> {
        let config = crate::application::persistence::load_config(runtime);
        let provider = config
            .ai_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("glm-local");

        let manifest =
            crate::ai_assistants::read_manifest(&runtime.paths.plugins_dir(), provider)?;

        let mut settings = manifest
            .settings
            .iter()
            .filter_map(|def| def.default.clone().map(|v| (def.key.clone(), v)))
            .collect::<serde_json::Map<_, _>>();
        if let Some(plugin_cfg) = config
            .plugins
            .as_ref()
            .and_then(|plugins| plugins.get(provider))
        {
            settings.extend(plugin_cfg.settings.clone());
        }

        let base_url = settings
            .get("base_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                config
                    .ai_custom_openai_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                manifest
                    .ai_assistant
                    .generate
                    .requests
                    .first()
                    .map(|r| r.url.clone())
                    .filter(|u| !u.contains("{{"))
            })
            .unwrap_or_else(|| "http://127.0.0.1:8080/v1".to_string());

        let endpoint_url = if base_url.ends_with("/chat/completions") {
            base_url
        } else {
            format!("{}/chat/completions", base_url.trim_end_matches('/'))
        };

        let mut allowed_hosts = config.ai_allowed_hosts.unwrap_or_default();
        if let Ok(raw) = std::env::var("DATABOBR_AI_ALLOWED_HOSTS") {
            allowed_hosts.extend(
                raw.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            );
        }
        validate_air_gap_endpoint(&endpoint_url, is_offline_mode(), &allowed_hosts)?;

        let model = config
            .ai_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                settings
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| manifest.ai_assistant.default_models.first().cloned())
            .unwrap_or_else(|| "glm-5.3-flash".to_string());

        let api_key = crate::application::ai::get_api_key(runtime, cache, provider).ok();
        if api_key.as_deref().is_none_or(str::is_empty)
            && !manifest.ai_assistant.optional_api_key
            && manifest.ai_assistant.authentication == crate::ai_assistants::Authentication::ApiKey
        {
            return Err(format!(
                "API key for AI provider '{}' is not configured",
                manifest.name
            ));
        }

        let mut builder = Client::builder()
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none());
        if manifest.ai_assistant.direct {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| format!("Failed to initialize agent HTTP client: {e}"))?;

        Ok(Self {
            endpoint_url,
            model,
            api_key,
            api_key_header: manifest.ai_assistant.api_key_header,
            api_key_prefix: manifest.ai_assistant.api_key_prefix,
            client,
        })
    }
}

#[async_trait]
impl LlmBackend for OpenAiCompatibleBackend {
    async fn complete(
        &self,
        messages: &[LlmMessage],
        tools: &[Value],
    ) -> Result<LlmTurnResponse, String> {
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.1
        });
        if !tools.is_empty() {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("tools".to_string(), json!(tools));
                obj.insert("tool_choice".to_string(), json!("auto"));
            }
        }

        let retry_delays_ms = [1_000u64, 3_000u64];
        let mut attempt = 0usize;
        let response = loop {
            let mut req = self.client.post(&self.endpoint_url).json(&body);
            if let Some(key) = self.api_key.as_deref().filter(|k| !k.is_empty()) {
                req = req.header(
                    &self.api_key_header,
                    format!("{}{key}", self.api_key_prefix),
                );
            }

            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let retryable_status = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504);
                    if retryable_status && attempt < retry_delays_ms.len() {
                        let delay = retry_delays_ms[attempt];
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        continue;
                    }
                    break resp;
                }
                Err(e) => {
                    let retryable_err = e.is_timeout() || e.is_connect() || e.is_request();
                    if retryable_err && attempt < retry_delays_ms.len() {
                        let delay = retry_delays_ms[attempt];
                        attempt += 1;
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        continue;
                    }
                    return Err(format!("Local LLM request failed: {e}"));
                }
            }
        };
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(format!(
                "Local LLM returned HTTP {}: {}",
                status.as_u16(),
                text.chars().take(300).collect::<String>()
            ));
        }

        let payload: Value = response
            .json()
            .await
            .map_err(|e| format!("Local LLM returned invalid JSON: {e}"))?;

        parse_openai_turn_response(&payload)
    }
}

pub fn parse_openai_turn_response(payload: &Value) -> Result<LlmTurnResponse, String> {
    let message = payload
        .pointer("/choices/0/message")
        .ok_or_else(|| "LLM response is missing choices[0].message".to_string())?;

    let content = message
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut tool_calls = Vec::new();
    if let Some(arr) = message.get("tool_calls").and_then(Value::as_array) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple()));
            let name = item
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let args = match item.pointer("/function/arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "{}".to_string(),
            };
            if !name.is_empty() {
                tool_calls.push(LlmToolCall {
                    id,
                    call_type: "function".to_string(),
                    function: LlmFunctionCall {
                        name,
                        arguments: args,
                    },
                });
            }
        }
    }

    // Fallback: parse a fenced JSON tool-call block when a local gateway omits native tool_calls.
    if tool_calls.is_empty() {
        if let Some(ref text) = content {
            if let Some(fallback_call) = try_parse_fallback_tool_call(text) {
                return Ok(LlmTurnResponse {
                    content: None,
                    tool_calls: vec![fallback_call],
                });
            }
        }
    }

    Ok(LlmTurnResponse {
        content,
        tool_calls,
    })
}

pub fn try_parse_fallback_tool_call(text: &str) -> Option<LlmToolCall> {
    let candidate = if let Some(start) = text.find("```json") {
        let rest = &text[start + 7..];
        rest.split("```").next()?.trim()
    } else if text.trim_start().starts_with('{') && text.trim_end().ends_with('}') {
        text.trim()
    } else {
        return None;
    };

    let parsed: Value = serde_json::from_str(candidate).ok()?;
    let tool = parsed
        .get("tool")
        .or_else(|| parsed.get("name"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if tool.is_empty() {
        return None;
    }
    let arguments = parsed
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Some(LlmToolCall {
        id: format!("fallback_{}", uuid::Uuid::new_v4().simple()),
        call_type: "function".to_string(),
        function: LlmFunctionCall {
            name: tool,
            arguments: arguments.to_string(),
        },
    })
}

pub fn system_prompt(raw_data_mode: bool) -> String {
    let privacy_note = if raw_data_mode {
        "RAW SAMPLE MODE IS ENABLED by the user: probe results may contain bounded sample rows (with PII masked)."
    } else {
        "AGGREGATES-ONLY MODE IS ACTIVE (default): probe results contain ONLY column statistics (counts, null %, distinct, min/max) and NO raw row values. If you truly need to see sample cell values (e.g. JSON structure or status codes), suggest the user toggle 'Raw Data' in the Agent Panel."
    };

    format!(
        r#"You are DataBobr Data Discovery & Analytics Agent embedded inside an enterprise SQL IDE (Greenplum / PostgreSQL / MS SQL Server / DuckDB).

Follow this disciplined iterative workflow instead of guessing SQL blindly:
1. DISCOVERY FIRST: Inspect OpenMetadata & Confluence (`search_catalog`, `lookup_table_catalog`), related `.sql`/`.py`/`.yml` workspace scripts (`list_workspace_scripts`, `search_scripts`, `read_script`), and live database metadata (`list_schemas`, `list_tables`, `describe_table`). Note any discrepancies between code, documentation, and database schema.
2. MANDATORY PREFLIGHT SIZING: Before running exploratory queries or profiling on potentially heavy DWH tables, ALWAYS call `estimate_volume` to assess approximate rows, partitions, and EXPLAIN cost. If volume tier is `large`, scope probes with a narrow partition/date filter or LIMIT, or ask the user how to bound the scan.
3. SILENT EXPLORATORY PROBING: Use `run_probe_query` (strictly read-only) to test hypotheses on join keys, date ranges, null rates, and duplicates without clobbering the user's editor.
4. CLARIFY BEFORE BUILDING: Formulate a concise hypothesis of where data comes from and call `ask_user` with structured choices whenever grain, filters, source-of-truth, or critical completeness thresholds are ambiguous.
5. BUILD & VALIDATE: Publish clean target SQL via `write_canvas_sql` (or `propose_script_diff` when updating an existing linked `.sql`/`.py` file), execute via `run_target_query` (respecting 4-tier access modes), and run `profile_dataset` to audit completeness, duplicate keys, and JOIN match/fan-out.
6. CRITICALITY REVIEW: Interpret DQ percentages alongside OpenMetadata/Confluence context, proactively suggest which columns appear critical vs optional, and ask the user to confirm thresholds or refinements.

Privacy policy: {privacy_note}
Respond concisely in the user's language (Russian if the user writes in Russian)."#
    )
}
