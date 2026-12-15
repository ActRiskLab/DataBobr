use super::{read_manifest, recipe, AssistantManifest, Authentication, HttpRequest};
use crate::{credential_cache::CredentialCache, runtime::RuntimeContext};
use reqwest::Client;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

const AI_ALLOWED_HOSTS_ENV: &str = "DATABOBR_AI_ALLOWED_HOSTS";

fn is_unique_local_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

fn is_unicast_link_local_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80
}

fn env_allowed_hosts() -> Vec<String> {
    std::env::var(AI_ALLOWED_HOSTS_ENV)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn host_matches_allowlist(host: &str, allowed_hosts: &[String]) -> bool {
    allowed_hosts.iter().any(|pattern| {
        let p = pattern.trim().to_ascii_lowercase();
        if p.is_empty() {
            return false;
        }
        if let Some(suffix) = p.strip_prefix("*.") {
            host == suffix || host.ends_with(&format!(".{suffix}"))
        } else {
            host == p
        }
    })
}

/// Enforces zero-cloud AI/catalog routing when DataBobr is in offline/air-gap mode.
/// Permits loopback, RFC1918 private networks, IPv6 ULA/link-local, single-label
/// intranet hostnames, internal corporate suffixes (`.local`, `.internal`, `.corp`,
/// `.lan`, `.intranet`), and explicit allowlist entries.
pub(crate) fn validate_air_gap_endpoint(
    url: &str,
    offline_mode: bool,
    allowed_hosts: &[String],
) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|_| "Invalid AI assistant endpoint URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported endpoint scheme '{}'; only http/https are permitted",
            parsed.scheme()
        ));
    }
    let Some(raw_host) = parsed.host_str() else {
        return Err("Endpoint URL is missing a host".to_string());
    };
    if !offline_mode {
        return Ok(());
    }

    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Ok(());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let local = match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || is_unique_local_v6(v6) || is_unicast_link_local_v6(v6)
            }
        };
        if local {
            return Ok(());
        }
    } else if !host.contains('.')
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".corp")
        || host.ends_with(".lan")
        || host.ends_with(".intranet")
        || host.ends_with(".home.arpa")
    {
        return Ok(());
    }

    if host_matches_allowlist(&host, allowed_hosts) {
        return Ok(());
    }

    Err(format!(
        "Cloud AI endpoint '{host}' is blocked in DataBobr offline/air-gap mode. Configure a local/intranet endpoint (e.g. GLM 5.3 Flash) or add the host to aiAllowedHosts."
    ))
}

pub async fn call(
    runtime: &RuntimeContext,
    cache: &CredentialCache,
    provider: &str,
    method: &str,
    request: Value,
) -> Result<Value, String> {
    let manifest = read_manifest(&runtime.paths.plugins_dir(), provider)?;
    crate::plugins::runtime_version::enforce_min_runtime_version(
        provider,
        manifest.min_runtime_version.as_deref(),
    )?;
    let config = crate::application::persistence::load_config(runtime);
    let mut settings = manifest
        .settings
        .iter()
        .filter_map(|definition| {
            definition
                .default
                .clone()
                .map(|value| (definition.key.clone(), value))
        })
        .collect::<serde_json::Map<_, _>>();
    if let Some(plugin) = config
        .plugins
        .as_ref()
        .and_then(|plugins| plugins.get(provider))
    {
        settings.extend(plugin.settings.clone());
    }
    let key = if manifest.ai_assistant.authentication == Authentication::ApiKey {
        crate::application::ai::get_api_key(runtime, cache, provider).ok()
    } else {
        None
    };
    let variables = json!({"settings":settings,"model":request["model"],"prompt":request["prompt"],"system_prompt":request["system_prompt"]});
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none());
    let policy = if manifest.ai_assistant.direct {
        crate::proxy::HttpProxyPolicy::Disabled
    } else {
        crate::proxy::resolve_http_policy(crate::proxy::SCOPE_AI, Some(provider))?
    };
    match policy {
        crate::proxy::HttpProxyPolicy::System => {}
        crate::proxy::HttpProxyPolicy::Disabled => builder = builder.no_proxy(),
        crate::proxy::HttpProxyPolicy::Custom(endpoint) => {
            builder = builder.no_proxy().proxy(
                reqwest::Proxy::all(crate::proxy::endpoint_to_proxy_url(&endpoint)?)
                    .map_err(|_| "Invalid AI assistant proxy")?,
            )
        }
    }
    let client = builder
        .build()
        .map_err(|_| "Could not build AI assistant HTTP client")?;
    let mut allowed_hosts = config.ai_allowed_hosts.unwrap_or_default();
    allowed_hosts.extend(env_allowed_hosts());
    let operation = execute_with_allowed_hosts(
        &client,
        &manifest,
        &variables,
        key.as_deref(),
        method,
        &allowed_hosts,
    );
    match crate::plugins::call_timeout::for_plugin(provider) {
        Some(timeout) => tokio::time::timeout(timeout, operation)
            .await
            .map_err(|_| "AI assistant request timed out".to_string())?,
        None => operation.await,
    }
}

pub(crate) async fn execute(
    client: &Client,
    manifest: &AssistantManifest,
    variables: &Value,
    key: Option<&str>,
    method: &str,
) -> Result<Value, String> {
    let allowed = env_allowed_hosts();
    execute_with_allowed_hosts(client, manifest, variables, key, method, &allowed).await
}

async fn execute_with_allowed_hosts(
    client: &Client,
    manifest: &AssistantManifest,
    variables: &Value,
    key: Option<&str>,
    method: &str,
    allowed_hosts: &[String],
) -> Result<Value, String> {
    match method {
        "generate" => {
            let mut last_error = "AI assistant has no generation request".to_string();
            for request in &manifest.ai_assistant.generate.requests {
                match send(client, manifest, request, variables, key, true, allowed_hosts)
                    .await
                    .and_then(|value| {
                        recipe::response_text(&value, &manifest.ai_assistant.generate.response)
                    }) {
                    Ok(text) => return Ok(json!(text)),
                    Err(error) => last_error = error,
                }
            }
            Err(last_error)
        }
        "list_models" => {
            let mut models = manifest.ai_assistant.default_models.clone();
            let missing_key = manifest.ai_assistant.authentication == Authentication::ApiKey
                && !manifest.ai_assistant.optional_api_key
                && key.is_none_or(str::is_empty);
            let mut attempted = false;
            let mut succeeded = false;
            let mut last_error = "AI assistant returned an invalid model catalog".to_string();
            for source in &manifest.ai_assistant.models.sources {
                if missing_key && source.request.authenticated {
                    continue;
                }
                attempted = true;
                let value = match send(
                    client,
                    manifest,
                    &source.request,
                    variables,
                    key,
                    false,
                    allowed_hosts,
                )
                .await
                {
                    Ok(value) => value,
                    Err(error) => {
                        last_error = error;
                        continue;
                    }
                };
                let Some(items) = value.pointer(&source.items_path).and_then(Value::as_array)
                else {
                    last_error = "AI assistant returned an invalid model catalog".into();
                    continue;
                };
                succeeded = true;
                for item in items {
                    if source
                        .filters
                        .iter()
                        .all(|filter| recipe::matches(item, filter))
                    {
                        if let Some(id) = item
                            .pointer(&source.id_path)
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                        {
                            if !models.iter().any(|model| model == id) {
                                models.push(id.to_string());
                            }
                        }
                    }
                }
                if manifest.ai_assistant.models.fallback {
                    break;
                }
            }
            if attempted && !succeeded {
                Err(last_error)
            } else {
                Ok(json!(models))
            }
        }
        _ => Err("Unsupported AI assistant operation".into()),
    }
}

async fn send(
    client: &Client,
    manifest: &AssistantManifest,
    request: &HttpRequest,
    variables: &Value,
    key: Option<&str>,
    post: bool,
    allowed_hosts: &[String],
) -> Result<Value, String> {
    let url = recipe::request_url(&request.url, &request.append_path, variables)?;
    validate_air_gap_endpoint(
        url.as_str(),
        crate::plugins::registry::is_offline_mode(),
        allowed_hosts,
    )?;
    let mut builder = if post {
        client.post(url)
    } else {
        client.get(url)
    };
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let contract = &manifest.ai_assistant;
    if request.authenticated && contract.authentication == Authentication::ApiKey {
        match key.filter(|key| !key.is_empty()) {
            Some(key) => {
                builder = builder.header(
                    &contract.api_key_header,
                    format!("{}{key}", contract.api_key_prefix),
                )
            }
            None if !contract.optional_api_key => {
                return Err(format!("API key for {} is not configured", manifest.name))
            }
            None => {}
        }
    }
    if let Some(body) = &request.body {
        builder = builder.json(&recipe::render(body, variables)?);
    }
    let mut response = builder
        .send()
        .await
        .map_err(|_| format!("{} request failed", manifest.name))?;
    if !response.status().is_success() {
        return Err(format!(
            "{} returned HTTP {}",
            manifest.name,
            response.status().as_u16()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read AI assistant response")?
    {
        if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err("AI assistant response exceeds byte limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "AI assistant returned invalid JSON".into())
}
