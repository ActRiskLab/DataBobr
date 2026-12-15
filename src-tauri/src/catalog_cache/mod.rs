//! Corporate metadata catalog connectors (OpenMetadata & Confluence) backed by
//! a per-session local SQLite cache for offline / degraded resilience in
//! multi-user Windows RDP and air-gapped environments.

pub mod confluence;
pub mod openmetadata;
pub mod store;
#[cfg(test)]
mod tests;

use crate::ai_assistants::validate_air_gap_endpoint;
use crate::config::AppConfig;
use crate::plugins::registry::is_offline_mode;
use crate::runtime::secrets::{KeyringRuntimeSecrets, RuntimeSecrets};
use crate::shared_canvas::current_rdp_session_id;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const OPENMETADATA_TOKEN_ACCOUNT: &str = "catalog_openmetadata_token";
const CONFLUENCE_TOKEN_ACCOUNT: &str = "catalog_confluence_token";
const OPENMETADATA_TOKEN_ENV: &str = "DATABOBR_OPENMETADATA_TOKEN";
const CONFLUENCE_TOKEN_ENV: &str = "DATABOBR_CONFLUENCE_TOKEN";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSourceStatus {
    pub source: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub entry_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStatus {
    pub cache_path: String,
    pub session_id: u32,
    pub openmetadata: CatalogSourceStatus,
    pub confluence: CatalogSourceStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachedColumnMetadata {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachedTableMetadata {
    pub fqn: String,
    pub database_name: String,
    pub schema_name: String,
    pub table_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub owners: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub columns: Vec<CachedColumnMetadata>,
    #[serde(default)]
    pub upstream_fqns: Vec<String>,
    #[serde(default)]
    pub downstream_fqns: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachedGlossaryTerm {
    pub fqn: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub synonyms: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachedConfluenceDoc {
    pub page_id: String,
    pub space_key: String,
    pub title: String,
    pub url: String,
    pub plain_text: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub table_refs: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TableCatalogEnrichment {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<CachedTableMetadata>,
    #[serde(default)]
    pub glossary_terms: Vec<CachedGlossaryTerm>,
    #[serde(default)]
    pub confluence_docs: Vec<CachedConfluenceDoc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSearchHit {
    pub kind: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

pub fn resolve_session_cache_db_path(data_dir: &Path, session_id: u32) -> PathBuf {
    data_dir
        .join("cache")
        .join(format!("session-{session_id}"))
        .join("catalog_cache.sqlite")
}

pub fn active_cache_db_path() -> PathBuf {
    resolve_session_cache_db_path(
        &crate::paths::get_app_data_dir(),
        current_rdp_session_id(),
    )
}

fn token_account_and_env(source: &str) -> Result<(&'static str, &'static str), String> {
    match source.trim().to_ascii_lowercase().as_str() {
        "openmetadata" => Ok((OPENMETADATA_TOKEN_ACCOUNT, OPENMETADATA_TOKEN_ENV)),
        "confluence" => Ok((CONFLUENCE_TOKEN_ACCOUNT, CONFLUENCE_TOKEN_ENV)),
        other => Err(format!("Unsupported catalog source '{other}'")),
    }
}

pub fn resolve_token(source: &str) -> Result<Option<String>, String> {
    let (account, env_var) = token_account_and_env(source)?;
    if let Ok(env_val) = std::env::var(env_var) {
        let trimmed = env_val.trim().to_string();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed));
        }
    }
    KeyringRuntimeSecrets.get(account)
}

pub fn set_token(source: &str, token: &str) -> Result<(), String> {
    let (account, _) = token_account_and_env(source)?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return KeyringRuntimeSecrets.delete(account);
    }
    KeyringRuntimeSecrets.set(account, trimmed)
}

pub fn delete_token(source: &str) -> Result<(), String> {
    let (account, _) = token_account_and_env(source)?;
    KeyringRuntimeSecrets.delete(account)
}

pub async fn get_status(config: &AppConfig) -> Result<CatalogStatus, String> {
    let db_path = active_cache_db_path();
    let pool = store::open_pool(&db_path).await?;
    let om_configured = config
        .openmetadata_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let conf_configured = config
        .confluence_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    let openmetadata = store::get_source_status(&pool, "openmetadata", om_configured).await?;
    let confluence = store::get_source_status(&pool, "confluence", conf_configured).await?;

    Ok(CatalogStatus {
        cache_path: db_path.display().to_string(),
        session_id: current_rdp_session_id(),
        openmetadata,
        confluence,
    })
}

pub async fn sync_openmetadata(config: &AppConfig) -> Result<CatalogSourceStatus, String> {
    let db_path = active_cache_db_path();
    let pool = store::open_pool(&db_path).await?;

    let base_url = match config
        .openmetadata_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(url) => url,
        None => {
            store::record_sync_meta(
                &pool,
                "openmetadata",
                "unconfigured",
                None,
                Some("OpenMetadata URL is not configured"),
            )
            .await?;
            return store::get_source_status(&pool, "openmetadata", false).await;
        }
    };

    let allowed_hosts = config.ai_allowed_hosts.as_deref().unwrap_or(&[]);
    if let Err(err) = validate_air_gap_endpoint(base_url, is_offline_mode(), allowed_hosts) {
        store::record_sync_meta(&pool, "openmetadata", "degraded", None, Some(&err)).await?;
        return store::get_source_status(&pool, "openmetadata", true).await;
    }

    let token = resolve_token("openmetadata").ok().flatten();
    match openmetadata::fetch_openmetadata(
        base_url,
        token.as_deref(),
        config.openmetadata_service.as_deref(),
        config.openmetadata_database.as_deref(),
    )
    .await
    {
        Ok(payload) => {
            store::upsert_openmetadata_data(&pool, &payload.tables, &payload.glossary_terms)
                .await?;
            let now = Utc::now().to_rfc3339();
            store::record_sync_meta(&pool, "openmetadata", "synced", Some(&now), None).await?;
        }
        Err(err) => {
            // Preserve existing cached rows and transition status to degraded.
            store::record_sync_meta(&pool, "openmetadata", "degraded", None, Some(&err)).await?;
        }
    }

    store::get_source_status(&pool, "openmetadata", true).await
}

pub async fn sync_confluence(config: &AppConfig) -> Result<CatalogSourceStatus, String> {
    let db_path = active_cache_db_path();
    let pool = store::open_pool(&db_path).await?;

    let base_url = match config
        .confluence_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(url) => url,
        None => {
            store::record_sync_meta(
                &pool,
                "confluence",
                "unconfigured",
                None,
                Some("Confluence URL is not configured"),
            )
            .await?;
            return store::get_source_status(&pool, "confluence", false).await;
        }
    };

    let allowed_hosts = config.ai_allowed_hosts.as_deref().unwrap_or(&[]);
    if let Err(err) = validate_air_gap_endpoint(base_url, is_offline_mode(), allowed_hosts) {
        store::record_sync_meta(&pool, "confluence", "degraded", None, Some(&err)).await?;
        return store::get_source_status(&pool, "confluence", true).await;
    }

    let token = resolve_token("confluence").ok().flatten();
    let spaces = config.confluence_spaces.as_deref().unwrap_or(&[]);
    match confluence::fetch_confluence(base_url, token.as_deref(), spaces).await {
        Ok(docs) => {
            store::upsert_confluence_docs(&pool, &docs).await?;
            let now = Utc::now().to_rfc3339();
            store::record_sync_meta(&pool, "confluence", "synced", Some(&now), None).await?;
        }
        Err(err) => {
            store::record_sync_meta(&pool, "confluence", "degraded", None, Some(&err)).await?;
        }
    }

    store::get_source_status(&pool, "confluence", true).await
}

pub async fn lookup_table(
    database: Option<&str>,
    schema: Option<&str>,
    table: &str,
) -> Result<TableCatalogEnrichment, String> {
    let db_path = active_cache_db_path();
    if !db_path.exists() {
        return Ok(TableCatalogEnrichment {
            table: None,
            glossary_terms: Vec::new(),
            confluence_docs: Vec::new(),
        });
    }
    let pool = store::open_pool(&db_path).await?;
    store::lookup_table(&pool, database, schema, table).await
}

pub async fn search_catalog(query: &str, limit: usize) -> Result<Vec<CatalogSearchHit>, String> {
    let db_path = active_cache_db_path();
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let pool = store::open_pool(&db_path).await?;
    store::search_catalog(&pool, query, limit).await
}

pub async fn clear_cache(config: &AppConfig) -> Result<CatalogStatus, String> {
    let db_path = active_cache_db_path();
    if db_path.exists() {
        let pool = store::open_pool(&db_path).await?;
        store::clear_all(&pool).await?;
    }
    get_status(config).await
}
