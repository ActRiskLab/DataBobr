//! Atlassian Confluence Server / Data Center REST API client and HTML-to-text parser.
//!
//! Fetches documented pages via `/rest/api/content/search`, converts Confluence
//! storage XHTML into plain searchable text, and extracts `schema.table` references.

use super::CachedConfluenceDoc;
use chrono::Utc;
use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;

pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Confluence URL is not configured".to_string());
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| format!("Invalid Confluence URL '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported Confluence URL scheme '{}'; only http/https are supported",
            parsed.scheme()
        ));
    }
    Ok(trimmed.to_string())
}

pub async fn fetch_confluence(
    base_url: &str,
    token: Option<&str>,
    spaces: &[String],
) -> Result<Vec<CachedConfluenceDoc>, String> {
    let normalized = normalize_base_url(base_url)?;
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to initialize Confluence HTTP client: {e}"))?;

    let cql = build_cql(spaces);
    let url = format!(
        "{normalized}/rest/api/content/search?cql={}&expand=body.storage,metadata.labels,space,version&limit=50",
        urlencoding::encode(&cql)
    );

    let mut req = client.get(&url);
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.bearer_auth(secret);
    }

    let response = req
        .send()
        .await
        .map_err(|e| format!("Confluence request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "Confluence returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(240).collect::<String>()
        ));
    }

    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse Confluence JSON response: {e}"))?;
    let now = Utc::now().to_rfc3339();
    Ok(parse_search_response(&payload, &normalized, &now))
}

fn build_cql(spaces: &[String]) -> String {
    let clean_spaces: Vec<String> = spaces
        .iter()
        .map(|s| s.trim().replace('"', ""))
        .filter(|s| !s.is_empty())
        .collect();
    if clean_spaces.is_empty() {
        "type=page".to_string()
    } else {
        let quoted: Vec<String> = clean_spaces.into_iter().map(|s| format!("\"{s}\"")).collect();
        format!("type=page AND space in ({})", quoted.join(","))
    }
}

pub fn parse_search_response(
    payload: &Value,
    base_url: &str,
    updated_at: &str,
) -> Vec<CachedConfluenceDoc> {
    let Some(results) = payload.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    let clean_base = base_url.trim_end_matches('/');

    results
        .iter()
        .filter_map(|item| {
            let page_id = item.get("id").and_then(Value::as_str)?.trim().to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled")
                .to_string();
            let space_key = item
                .pointer("/space/key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let webui = item
                .pointer("/_links/webui")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let url = if webui.starts_with("http://") || webui.starts_with("https://") {
                webui.to_string()
            } else if !webui.is_empty() {
                format!("{clean_base}{}", if webui.starts_with('/') { "" } else { "/" }) + webui
            } else {
                format!("{clean_base}/pages/viewpage.action?pageId={page_id}")
            };

            let raw_html = item
                .pointer("/body/storage/value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let plain_text = strip_html_to_text(raw_html);
            let labels = item
                .pointer("/metadata/labels/results")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            let table_refs = extract_table_references(&title, &plain_text, &labels);

            Some(CachedConfluenceDoc {
                page_id,
                space_key,
                title,
                url,
                plain_text,
                labels,
                table_refs,
                updated_at: updated_at.to_string(),
            })
        })
        .collect()
}

/// Converts Confluence XHTML storage markup into compact normalized plain text.
pub fn strip_html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut last_was_space = true;

    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            '>' => {
                in_tag = false;
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            c => {
                out.push(c);
                last_was_space = false;
            }
        }
    }

    decode_basic_entities(out.trim())
}

fn decode_basic_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Extracts `schema.table` style identifier pairs from Confluence title, body, or labels.
pub fn extract_table_references(title: &str, body: &str, labels: &[String]) -> Vec<String> {
    let mut refs = BTreeSet::new();
    for source in std::iter::once(title)
        .chain(std::iter::once(body))
        .chain(labels.iter().map(String::as_str))
    {
        for raw_token in source.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.') {
            let token = raw_token.trim_matches('.');
            let parts: Vec<&str> = token.split('.').collect();
            if parts.len() == 2 && is_sql_ident(parts[0]) && is_sql_ident(parts[1]) {
                refs.insert(token.to_ascii_lowercase());
            }
        }
    }
    refs.into_iter().collect()
}

fn is_sql_ident(part: &str) -> bool {
    let mut chars = part.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && part.len() >= 2
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
