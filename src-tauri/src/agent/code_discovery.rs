//! Safe Code Discovery across linked folders (`.sql`, `.py`, `.yml`, `.md`, `.ipynb`)
//! and saved queries, with secret-file filtering, canonical path containment,
//! and writer/reader classification for SQL & Python ETL pipelines.

use crate::application::linked_folders::{
    self, canonical_root, content_version, find_folder, is_agent_script_file_name,
    is_blocked_secret_path, links_file_path, load_links, resolve_existing,
    LINKED_FILE_CONFLICT_MODIFIED, LINKED_FILE_TOO_LARGE, LINKED_FILE_UNREADABLE,
    LINKED_FILE_WRITE_FAILED, LINKED_PATH_NOT_SQL_FILE, LINKED_PATH_OUTSIDE_ROOT,
    MAX_RELATIVE_DEPTH,
};
use crate::application::productivity::{self, atomic_write, ProductivityCommand, SavedQuery};
use crate::sql_file::MAX_SQL_FILE_BYTES;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_LISTED_SCRIPTS: usize = 300;
const MAX_SEARCH_FILES: usize = 2_000;
const MAX_READ_LINES: usize = 400;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceScriptEntry {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    pub path: String,
    pub extension: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScriptSearchHit {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    pub path: String,
    pub line_number: usize,
    pub relation: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScriptReadResult {
    pub folder_id: String,
    pub relative_path: String,
    pub version: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_diff: Option<String>,
}

pub fn classify_script_reference(line: &str) -> &'static str {
    let upper = line.to_ascii_uppercase();
    if upper.contains("INSERT INTO")
        || upper.contains("CREATE TABLE")
        || upper.contains("CREATE OR REPLACE")
        || upper.contains("MERGE INTO")
        || upper.contains("TRUNCATE ")
        || upper.contains("UPDATE ")
        || upper.contains("DELETE FROM")
        || upper.contains(".TO_SQL(")
        || upper.contains("SAVEASTABLE(")
    {
        "writer"
    } else if upper.contains("FROM ") || upper.contains("JOIN ") || upper.contains("READ_SQL") {
        "reader"
    } else {
        "reference"
    }
}

pub async fn list_workspace_scripts(
    config_dir: &Path,
    connection_id: Option<&str>,
) -> Result<Vec<WorkspaceScriptEntry>, String> {
    let mut entries = Vec::new();

    if let Some(conn_id) = connection_id.filter(|s| !s.trim().is_empty()) {
        if let Ok(val) = productivity::execute(
            config_dir,
            ProductivityCommand::GetSavedQueries {
                connection_id: conn_id.to_string(),
            },
        )
        .await
        {
            if let Ok(saved) = serde_json::from_value::<Vec<SavedQuery>>(val) {
                for query in saved.into_iter().take(100) {
                    entries.push(WorkspaceScriptEntry {
                        source: "saved_query".to_string(),
                        folder_id: None,
                        folder_name: None,
                        path: format!("{}:{}", query.id, query.name),
                        extension: "sql".to_string(),
                    });
                }
            }
        }
    }

    let store = links_file_path(config_dir);
    let folders = load_links(&store).unwrap_or_default();
    for folder in folders {
        let Ok(root) = canonical_root(&folder) else {
            continue;
        };
        collect_scripts_recursive(
            &root,
            &root,
            0,
            &folder.id,
            &folder.name,
            &mut entries,
            MAX_LISTED_SCRIPTS,
        );
        if entries.len() >= MAX_LISTED_SCRIPTS {
            break;
        }
    }

    Ok(entries)
}

fn collect_scripts_recursive(
    root: &Path,
    dir: &Path,
    depth: usize,
    folder_id: &str,
    folder_name: &str,
    out: &mut Vec<WorkspaceScriptEntry>,
    limit: usize,
) {
    if depth > MAX_RELATIVE_DEPTH || out.len() >= limit {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    children.sort();

    for path in children {
        if out.len() >= limit {
            return;
        }
        let rel = match path.strip_prefix(root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        if is_blocked_secret_path(rel) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_scripts_recursive(root, &path, depth + 1, folder_id, folder_name, out, limit);
        } else if meta.is_file() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !is_agent_script_file_name(name) {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            out.push(WorkspaceScriptEntry {
                source: "linked_folder".to_string(),
                folder_id: Some(folder_id.to_string()),
                folder_name: Some(folder_name.to_string()),
                path: rel.to_string_lossy().replace('\\', "/"),
                extension: ext,
            });
        }
    }
}

pub async fn search_workspace_scripts(
    config_dir: &Path,
    connection_id: Option<&str>,
    query: &str,
    extensions_filter: Option<&[String]>,
    limit: usize,
) -> Result<Vec<ScriptSearchHit>, String> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Err("Search query must not be empty".to_string());
    }
    let cap = limit.clamp(1, 100);
    let mut hits = Vec::new();

    if let Some(conn_id) = connection_id.filter(|s| !s.trim().is_empty()) {
        if let Ok(val) = productivity::execute(
            config_dir,
            ProductivityCommand::GetSavedQueries {
                connection_id: conn_id.to_string(),
            },
        )
        .await
        {
            if let Ok(saved) = serde_json::from_value::<Vec<SavedQuery>>(val) {
                for item in saved {
                    for (idx, line) in item.sql.lines().enumerate() {
                        if hits.len() >= cap {
                            break;
                        }
                        if line.to_ascii_lowercase().contains(&needle) {
                            hits.push(ScriptSearchHit {
                                source: "saved_query".to_string(),
                                folder_id: None,
                                folder_name: None,
                                path: format!("{}:{}", item.id, item.name),
                                line_number: idx + 1,
                                relation: classify_script_reference(line).to_string(),
                                snippet: truncate_line(line.trim(), 220),
                            });
                        }
                    }
                }
            }
        }
    }

    let store = links_file_path(config_dir);
    let folders = load_links(&store).unwrap_or_default();
    let mut files_scanned = 0usize;

    for folder in folders {
        if hits.len() >= cap || files_scanned >= MAX_SEARCH_FILES {
            break;
        }
        let Ok(root) = canonical_root(&folder) else {
            continue;
        };
        let mut scripts = Vec::new();
        collect_scripts_recursive(
            &root,
            &root,
            0,
            &folder.id,
            &folder.name,
            &mut scripts,
            MAX_SEARCH_FILES.saturating_sub(files_scanned),
        );
        for entry in scripts {
            if hits.len() >= cap || files_scanned >= MAX_SEARCH_FILES {
                break;
            }
            if let Some(allowed) = extensions_filter {
                if !allowed.is_empty()
                    && !allowed
                        .iter()
                        .any(|ext| ext.trim_start_matches('.').eq_ignore_ascii_case(&entry.extension))
                {
                    continue;
                }
            }
            files_scanned += 1;
            let Ok(file_path) = resolve_existing(&root, &entry.path) else {
                continue;
            };
            let Ok(meta) = fs::metadata(&file_path) else {
                continue;
            };
            if meta.len() > MAX_SQL_FILE_BYTES {
                continue;
            }
            let Ok(content) = fs::read_to_string(&file_path) else {
                continue;
            };
            for (idx, line) in content.lines().enumerate() {
                if hits.len() >= cap {
                    break;
                }
                if line.to_ascii_lowercase().contains(&needle) {
                    hits.push(ScriptSearchHit {
                        source: "linked_folder".to_string(),
                        folder_id: Some(folder.id.clone()),
                        folder_name: Some(folder.name.clone()),
                        path: entry.path.clone(),
                        line_number: idx + 1,
                        relation: classify_script_reference(line).to_string(),
                        snippet: truncate_line(line.trim(), 220),
                    });
                }
            }
        }
    }

    Ok(hits)
}

pub fn read_workspace_script(
    config_dir: &Path,
    folder_id: &str,
    relative_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<ScriptReadResult, String> {
    let store = links_file_path(config_dir);
    let folder = find_folder(&store, folder_id)?;
    let root = canonical_root(&folder)?;
    let rel_path = Path::new(relative_path);
    if is_blocked_secret_path(rel_path) {
        return Err("Reading secret or restricted files is blocked for the agent".to_string());
    }
    let file_name = rel_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !is_agent_script_file_name(file_name) {
        return Err(LINKED_PATH_NOT_SQL_FILE.to_string());
    }

    let resolved = resolve_existing(&root, relative_path)?;
    if !resolved.starts_with(&root) {
        return Err(LINKED_PATH_OUTSIDE_ROOT.to_string());
    }
    let meta = fs::metadata(&resolved).map_err(|_| LINKED_FILE_UNREADABLE.to_string())?;
    if meta.len() > MAX_SQL_FILE_BYTES {
        return Err(LINKED_FILE_TOO_LARGE.to_string());
    }
    let raw = fs::read_to_string(&resolved).map_err(|_| LINKED_FILE_UNREADABLE.to_string())?;
    let version = content_version(&raw);
    let all_lines: Vec<&str> = raw.lines().collect();
    let total_lines = all_lines.len();

    let start = start_line.unwrap_or(1).max(1);
    let end = end_line
        .unwrap_or(start.saturating_add(MAX_READ_LINES).saturating_sub(1))
        .min(start.saturating_add(MAX_READ_LINES).saturating_sub(1))
        .min(total_lines.max(1));

    let slice = if total_lines == 0 || start > total_lines {
        String::new()
    } else {
        all_lines[start - 1..end].join("\n")
    };

    let git_diff = best_effort_git_diff(&root, relative_path);

    Ok(ScriptReadResult {
        folder_id: folder_id.to_string(),
        relative_path: relative_path.to_string(),
        version,
        total_lines,
        start_line: start,
        end_line: end,
        content: slice,
        git_diff,
    })
}

pub fn apply_workspace_script_update(
    config_dir: &Path,
    folder_id: &str,
    relative_path: &str,
    expected_version: &str,
    new_content: &str,
) -> Result<String, String> {
    if new_content.len() as u64 > MAX_SQL_FILE_BYTES {
        return Err(LINKED_FILE_TOO_LARGE.to_string());
    }
    let store = links_file_path(config_dir);
    let folder = find_folder(&store, folder_id)?;
    let root = canonical_root(&folder)?;
    let rel_path = Path::new(relative_path);
    if is_blocked_secret_path(rel_path) {
        return Err("Modifying secret or restricted files is blocked".to_string());
    }
    let file_name = rel_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !is_agent_script_file_name(file_name) {
        return Err(LINKED_PATH_NOT_SQL_FILE.to_string());
    }
    let resolved = resolve_existing(&root, relative_path)?;
    let current = fs::read_to_string(&resolved).map_err(|_| LINKED_FILE_UNREADABLE.to_string())?;
    let current_version = content_version(&current);
    if !expected_version.is_empty() && current_version != expected_version {
        return Err(LINKED_FILE_CONFLICT_MODIFIED.to_string());
    }
    atomic_write(&resolved, new_content.as_bytes()).map_err(|_| LINKED_FILE_WRITE_FAILED.to_string())?;
    Ok(content_version(new_content))
}

fn best_effort_git_diff(root: &Path, relative_path: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["-C", &root.to_string_lossy(), "diff", "--", relative_path]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(truncate_line(&text, 4000))
    }
}

fn truncate_line(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

pub fn linked_folders_available(config_dir: &Path) -> usize {
    linked_folders::list_linked_folders(&links_file_path(config_dir))
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.available)
        .count()
}
