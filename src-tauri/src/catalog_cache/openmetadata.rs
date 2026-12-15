//! OpenMetadata REST API v1 client and response parser.
//!
//! Synchronizes table metadata, column descriptions/tags, upstream/downstream
//! lineage, and glossary terms into the local per-session SQLite cache.

use super::{CachedColumnMetadata, CachedGlossaryTerm, CachedTableMetadata};
use chrono::Utc;
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Default)]
pub struct OpenMetadataSyncPayload {
    pub tables: Vec<CachedTableMetadata>,
    pub glossary_terms: Vec<CachedGlossaryTerm>,
}

pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("OpenMetadata URL is not configured".to_string());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| format!("Invalid OpenMetadata URL '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported OpenMetadata URL scheme '{}'; only http/https are supported",
            parsed.scheme()
        ));
    }
    Ok(trimmed.to_string())
}

pub async fn fetch_openmetadata(
    base_url: &str,
    token: Option<&str>,
    service: Option<&str>,
    database: Option<&str>,
) -> Result<OpenMetadataSyncPayload, String> {
    let normalized = normalize_base_url(base_url)?;
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to initialize OpenMetadata HTTP client: {e}"))?;

    let mut tables_url = format!("{normalized}/api/v1/tables?fields=columns,tags,owners&limit=100");
    if let Some(svc) = service.map(str::trim).filter(|s| !s.is_empty()) {
        tables_url.push_str(&format!("&service={}", urlencoding::encode(svc)));
    }
    if let Some(db) = database.map(str::trim).filter(|s| !s.is_empty()) {
        tables_url.push_str(&format!("&database={}", urlencoding::encode(db)));
    }

    let tables_json = get_json(&client, &tables_url, token).await?;
    let now = Utc::now().to_rfc3339();
    let mut tables = parse_tables_response(&tables_json, &now);

    // Best-effort lineage fetch for up to 50 tables so sync stays responsive.
    for table in tables.iter_mut().take(50) {
        let lineage_url = format!(
            "{normalized}/api/v1/lineage/table/name/{}?upstreamDepth=1&downstreamDepth=1",
            urlencoding::encode(&table.fqn)
        );
        if let Ok(lineage_json) = get_json(&client, &lineage_url, token).await {
            let (upstream, downstream) = parse_lineage_response(&lineage_json, &table.fqn);
            table.upstream_fqns = upstream;
            table.downstream_fqns = downstream;
        }
    }

    let glossary_url = format!("{normalized}/api/v1/glossaryTerms?fields=tags&limit=100");
    let glossary_terms = match get_json(&client, &glossary_url, token).await {
        Ok(json) => parse_glossary_response(&json, &now),
        Err(_) => Vec::new(),
    };

    Ok(OpenMetadataSyncPayload {
        tables,
        glossary_terms,
    })
}

async fn get_json(client: &Client, url: &str, token: Option<&str>) -> Result<Value, String> {
    let mut req = client.get(url);
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.bearer_auth(secret);
    }
    let response = req
        .send()
        .await
        .map_err(|e| format!("OpenMetadata request failed: {e}"))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "OpenMetadata returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }

    response
        .json::<Value>()
        .await
        .map_err(|e| format!("Failed to parse OpenMetadata JSON response: {e}"))
}

pub fn parse_tables_response(payload: &Value, updated_at: &str) -> Vec<CachedTableMetadata> {
    let Some(items) = payload.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| {
            let fqn = item
                .get("fullyQualifiedName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            let table_name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fqn.rsplit('.').next().unwrap_or(&fqn))
                .to_string();

            let (parsed_db, parsed_schema) = split_db_and_schema(&fqn);
            let database_name = item
                .pointer("/database/name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(parsed_db);
            let schema_name = item
                .pointer("/databaseSchema/name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(parsed_schema);

            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let owners = extract_names(item.get("owners"));
            let tags = extract_tags(item.get("tags"));
            let columns = item
                .get("columns")
                .and_then(Value::as_array)
                .map(|cols| {
                    cols.iter()
                        .filter_map(|col| {
                            let name = col
                                .get("name")
                                .and_then(Value::as_str)?
                                .trim()
                                .to_string();
                            Some(CachedColumnMetadata {
                                name,
                                data_type: col
                                    .get("dataTypeDisplay")
                                    .or_else(|| col.get("dataType"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                description: col
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string),
                                tags: extract_tags(col.get("tags")),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            Some(CachedTableMetadata {
                fqn,
                database_name,
                schema_name,
                table_name,
                description,
                owners,
                tags,
                columns,
                upstream_fqns: Vec::new(),
                downstream_fqns: Vec::new(),
                updated_at: updated_at.to_string(),
            })
        })
        .collect()
}

pub fn parse_lineage_response(payload: &Value, entity_fqn: &str) -> (Vec<String>, Vec<String>) {
    let mut id_to_fqn = std::collections::HashMap::<String, String>::new();
    let mut entity_id: Option<String> = None;

    if let Some(entity) = payload.get("entity") {
        if let (Some(id), Some(fqn)) = (
            entity.get("id").and_then(Value::as_str),
            entity.get("fullyQualifiedName").and_then(Value::as_str),
        ) {
            id_to_fqn.insert(id.to_string(), fqn.to_string());
            entity_id = Some(id.to_string());
        }
    }

    if let Some(nodes) = payload.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            if let (Some(id), Some(fqn)) = (
                node.get("id").and_then(Value::as_str),
                node.get("fullyQualifiedName").and_then(Value::as_str),
            ) {
                id_to_fqn.insert(id.to_string(), fqn.to_string());
                if fqn.eq_ignore_ascii_case(entity_fqn) {
                    entity_id = Some(id.to_string());
                }
            }
        }
    }

    let Some(target_id) = entity_id else {
        return (Vec::new(), Vec::new());
    };

    let mut upstream = Vec::new();
    let mut downstream = Vec::new();

    if let Some(edges) = payload.get("upstreamEdges").and_then(Value::as_array) {
        for edge in edges {
            if edge.get("toEntity").and_then(Value::as_str) == Some(target_id.as_str()) {
                if let Some(from_id) = edge.get("fromEntity").and_then(Value::as_str) {
                    if let Some(fqn) = id_to_fqn.get(from_id) {
                        if !upstream.contains(fqn) {
                            upstream.push(fqn.clone());
                        }
                    }
                }
            }
        }
    }

    if let Some(edges) = payload.get("downstreamEdges").and_then(Value::as_array) {
        for edge in edges {
            if edge.get("fromEntity").and_then(Value::as_str) == Some(target_id.as_str()) {
                if let Some(to_id) = edge.get("toEntity").and_then(Value::as_str) {
                    if let Some(fqn) = id_to_fqn.get(to_id) {
                        if !downstream.contains(fqn) {
                            downstream.push(fqn.clone());
                        }
                    }
                }
            }
        }
    }

    (upstream, downstream)
}

pub fn parse_glossary_response(payload: &Value, updated_at: &str) -> Vec<CachedGlossaryTerm> {
    let Some(items) = payload.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| {
            let name = item
                .get("name")
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            let fqn = item
                .get("fullyQualifiedName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&name)
                .to_string();
            let synonyms = item
                .get("synonyms")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            Some(CachedGlossaryTerm {
                fqn,
                name,
                display_name: item
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                synonyms,
                tags: extract_tags(item.get("tags")),
                updated_at: updated_at.to_string(),
            })
        })
        .collect()
}

fn split_db_and_schema(fqn: &str) -> (String, String) {
    let parts: Vec<&str> = fqn.split('.').collect();
    if parts.len() >= 4 {
        (
            parts[parts.len() - 3].to_string(),
            parts[parts.len() - 2].to_string(),
        )
    } else if parts.len() == 3 {
        (parts[0].to_string(), parts[1].to_string())
    } else if parts.len() == 2 {
        (String::new(), parts[0].to_string())
    } else {
        (String::new(), String::new())
    }
}

fn extract_names(value: Option<&Value>) -> Vec<String> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.get("displayName")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn extract_tags(value: Option<&Value>) -> Vec<String> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.get("tagFQN")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect()
}
