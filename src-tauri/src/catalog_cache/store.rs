//! Local SQLite persistence for per-session corporate catalog metadata
//! (OpenMetadata tables, lineage, glossary terms, and Confluence pages).

use super::{
    CachedColumnMetadata, CachedConfluenceDoc, CachedGlossaryTerm, CachedTableMetadata,
    CatalogSearchHit, CatalogSourceStatus, TableCatalogEnrichment,
};
use serde_json;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::path::Path;

pub async fn open_pool(db_path: &Path) -> Result<SqlitePool, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create catalog cache directory {}: {e}",
                parent.display()
            )
        })?;
    }

    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);

    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .map_err(|e| format!("Failed to open catalog SQLite cache: {e}"))?;

    init_schema(&pool).await?;
    Ok(pool)
}

async fn init_schema(pool: &SqlitePool) -> Result<(), String> {
    let ddl_statements = [
        r#"
        CREATE TABLE IF NOT EXISTS om_table_cache (
            fqn TEXT PRIMARY KEY,
            database_name TEXT NOT NULL DEFAULT '',
            schema_name TEXT NOT NULL DEFAULT '',
            table_name TEXT NOT NULL,
            description TEXT,
            owners_json TEXT NOT NULL DEFAULT '[]',
            tags_json TEXT NOT NULL DEFAULT '[]',
            columns_json TEXT NOT NULL DEFAULT '[]',
            upstream_json TEXT NOT NULL DEFAULT '[]',
            downstream_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        "#,
        r#"
        CREATE INDEX IF NOT EXISTS idx_om_table_lookup
            ON om_table_cache(LOWER(table_name), LOWER(schema_name), LOWER(database_name));
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS om_glossary_terms (
            fqn TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            display_name TEXT,
            description TEXT,
            synonyms_json TEXT NOT NULL DEFAULT '[]',
            tags_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS confluence_docs_cache (
            page_id TEXT PRIMARY KEY,
            space_key TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            url TEXT NOT NULL,
            plain_text TEXT NOT NULL,
            labels_json TEXT NOT NULL DEFAULT '[]',
            table_refs_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS catalog_sync_meta (
            source TEXT PRIMARY KEY,
            status TEXT NOT NULL,
            last_synced_at TEXT,
            last_error TEXT
        );
        "#,
    ];

    for sql in ddl_statements {
        sqlx::query(sql)
            .execute(pool)
            .await
            .map_err(|e| format!("Failed to initialize catalog cache schema: {e}"))?;
    }
    Ok(())
}

pub async fn record_sync_meta(
    pool: &SqlitePool,
    source: &str,
    status: &str,
    last_synced_at: Option<&str>,
    last_error: Option<&str>,
) -> Result<(), String> {
    sqlx::query(
        r#"
        INSERT INTO catalog_sync_meta (source, status, last_synced_at, last_error)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(source) DO UPDATE SET
            status = excluded.status,
            last_synced_at = COALESCE(excluded.last_synced_at, catalog_sync_meta.last_synced_at),
            last_error = excluded.last_error
        "#,
    )
    .bind(source)
    .bind(status)
    .bind(last_synced_at)
    .bind(last_error)
    .execute(pool)
    .await
    .map_err(|e| format!("Failed to record catalog sync metadata: {e}"))?;
    Ok(())
}

pub async fn get_source_status(
    pool: &SqlitePool,
    source: &str,
    configured: bool,
) -> Result<CatalogSourceStatus, String> {
    let entry_count = match source {
        "openmetadata" => {
            let table_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM om_table_cache")
                .fetch_one(pool)
                .await
                .unwrap_or(0);
            let glossary_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM om_glossary_terms")
                .fetch_one(pool)
                .await
                .unwrap_or(0);
            table_count + glossary_count
        }
        "confluence" => sqlx::query_scalar("SELECT COUNT(*) FROM confluence_docs_cache")
            .fetch_one(pool)
            .await
            .unwrap_or(0),
        _ => 0,
    };

    let meta_row = sqlx::query(
        "SELECT status, last_synced_at, last_error FROM catalog_sync_meta WHERE source = ?1",
    )
    .bind(source)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("Failed to read catalog sync status: {e}"))?;

    if let Some(row) = meta_row {
        let status: String = row.try_get("status").unwrap_or_else(|_| "idle".to_string());
        let last_synced_at: Option<String> = row.try_get("last_synced_at").ok().flatten();
        let last_error: Option<String> = row.try_get("last_error").ok().flatten();
        Ok(CatalogSourceStatus {
            source: source.to_string(),
            status,
            last_synced_at,
            last_error,
            entry_count,
        })
    } else {
        Ok(CatalogSourceStatus {
            source: source.to_string(),
            status: if configured {
                "idle".to_string()
            } else {
                "unconfigured".to_string()
            },
            last_synced_at: None,
            last_error: None,
            entry_count,
        })
    }
}

pub async fn upsert_openmetadata_data(
    pool: &SqlitePool,
    tables: &[CachedTableMetadata],
    terms: &[CachedGlossaryTerm],
) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start OpenMetadata cache transaction: {e}"))?;

    for table in tables {
        let owners_json = serde_json::to_string(&table.owners).unwrap_or_else(|_| "[]".into());
        let tags_json = serde_json::to_string(&table.tags).unwrap_or_else(|_| "[]".into());
        let columns_json = serde_json::to_string(&table.columns).unwrap_or_else(|_| "[]".into());
        let upstream_json =
            serde_json::to_string(&table.upstream_fqns).unwrap_or_else(|_| "[]".into());
        let downstream_json =
            serde_json::to_string(&table.downstream_fqns).unwrap_or_else(|_| "[]".into());

        sqlx::query(
            r#"
            INSERT INTO om_table_cache (
                fqn, database_name, schema_name, table_name, description,
                owners_json, tags_json, columns_json, upstream_json, downstream_json, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(fqn) DO UPDATE SET
                database_name = excluded.database_name,
                schema_name = excluded.schema_name,
                table_name = excluded.table_name,
                description = excluded.description,
                owners_json = excluded.owners_json,
                tags_json = excluded.tags_json,
                columns_json = excluded.columns_json,
                upstream_json = excluded.upstream_json,
                downstream_json = excluded.downstream_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&table.fqn)
        .bind(&table.database_name)
        .bind(&table.schema_name)
        .bind(&table.table_name)
        .bind(&table.description)
        .bind(owners_json)
        .bind(tags_json)
        .bind(columns_json)
        .bind(upstream_json)
        .bind(downstream_json)
        .bind(&table.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to cache OpenMetadata table '{}': {e}", table.fqn))?;
    }

    for term in terms {
        let synonyms_json = serde_json::to_string(&term.synonyms).unwrap_or_else(|_| "[]".into());
        let tags_json = serde_json::to_string(&term.tags).unwrap_or_else(|_| "[]".into());

        sqlx::query(
            r#"
            INSERT INTO om_glossary_terms (
                fqn, name, display_name, description, synonyms_json, tags_json, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(fqn) DO UPDATE SET
                name = excluded.name,
                display_name = excluded.display_name,
                description = excluded.description,
                synonyms_json = excluded.synonyms_json,
                tags_json = excluded.tags_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&term.fqn)
        .bind(&term.name)
        .bind(&term.display_name)
        .bind(&term.description)
        .bind(synonyms_json)
        .bind(tags_json)
        .bind(&term.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to cache glossary term '{}': {e}", term.fqn))?;
    }

    tx.commit()
        .await
        .map_err(|e| format!("Failed to commit OpenMetadata cache transaction: {e}"))?;
    Ok(())
}

pub async fn upsert_confluence_docs(
    pool: &SqlitePool,
    docs: &[CachedConfluenceDoc],
) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start Confluence cache transaction: {e}"))?;

    for doc in docs {
        let labels_json = serde_json::to_string(&doc.labels).unwrap_or_else(|_| "[]".into());
        let table_refs_json =
            serde_json::to_string(&doc.table_refs).unwrap_or_else(|_| "[]".into());

        sqlx::query(
            r#"
            INSERT INTO confluence_docs_cache (
                page_id, space_key, title, url, plain_text, labels_json, table_refs_json, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(page_id) DO UPDATE SET
                space_key = excluded.space_key,
                title = excluded.title,
                url = excluded.url,
                plain_text = excluded.plain_text,
                labels_json = excluded.labels_json,
                table_refs_json = excluded.table_refs_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&doc.page_id)
        .bind(&doc.space_key)
        .bind(&doc.title)
        .bind(&doc.url)
        .bind(&doc.plain_text)
        .bind(labels_json)
        .bind(table_refs_json)
        .bind(&doc.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to cache Confluence page '{}': {e}", doc.page_id))?;
    }

    tx.commit()
        .await
        .map_err(|e| format!("Failed to commit Confluence cache transaction: {e}"))?;
    Ok(())
}

fn decode_table_row(row: &sqlx::sqlite::SqliteRow) -> CachedTableMetadata {
    let owners_json: String = row.try_get("owners_json").unwrap_or_else(|_| "[]".into());
    let tags_json: String = row.try_get("tags_json").unwrap_or_else(|_| "[]".into());
    let columns_json: String = row.try_get("columns_json").unwrap_or_else(|_| "[]".into());
    let upstream_json: String = row.try_get("upstream_json").unwrap_or_else(|_| "[]".into());
    let downstream_json: String = row
        .try_get("downstream_json")
        .unwrap_or_else(|_| "[]".into());

    CachedTableMetadata {
        fqn: row.try_get("fqn").unwrap_or_default(),
        database_name: row.try_get("database_name").unwrap_or_default(),
        schema_name: row.try_get("schema_name").unwrap_or_default(),
        table_name: row.try_get("table_name").unwrap_or_default(),
        description: row.try_get("description").ok().flatten(),
        owners: serde_json::from_str(&owners_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        columns: serde_json::from_str::<Vec<CachedColumnMetadata>>(&columns_json)
            .unwrap_or_default(),
        upstream_fqns: serde_json::from_str(&upstream_json).unwrap_or_default(),
        downstream_fqns: serde_json::from_str(&downstream_json).unwrap_or_default(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    }
}

fn decode_glossary_row(row: &sqlx::sqlite::SqliteRow) -> CachedGlossaryTerm {
    let synonyms_json: String = row.try_get("synonyms_json").unwrap_or_else(|_| "[]".into());
    let tags_json: String = row.try_get("tags_json").unwrap_or_else(|_| "[]".into());

    CachedGlossaryTerm {
        fqn: row.try_get("fqn").unwrap_or_default(),
        name: row.try_get("name").unwrap_or_default(),
        display_name: row.try_get("display_name").ok().flatten(),
        description: row.try_get("description").ok().flatten(),
        synonyms: serde_json::from_str(&synonyms_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    }
}

fn decode_confluence_row(row: &sqlx::sqlite::SqliteRow) -> CachedConfluenceDoc {
    let labels_json: String = row.try_get("labels_json").unwrap_or_else(|_| "[]".into());
    let table_refs_json: String = row
        .try_get("table_refs_json")
        .unwrap_or_else(|_| "[]".into());

    CachedConfluenceDoc {
        page_id: row.try_get("page_id").unwrap_or_default(),
        space_key: row.try_get("space_key").unwrap_or_default(),
        title: row.try_get("title").unwrap_or_default(),
        url: row.try_get("url").unwrap_or_default(),
        plain_text: row.try_get("plain_text").unwrap_or_default(),
        labels: serde_json::from_str(&labels_json).unwrap_or_default(),
        table_refs: serde_json::from_str(&table_refs_json).unwrap_or_default(),
        updated_at: row.try_get("updated_at").unwrap_or_default(),
    }
}

pub async fn lookup_table(
    pool: &SqlitePool,
    database: Option<&str>,
    schema: Option<&str>,
    table: &str,
) -> Result<TableCatalogEnrichment, String> {
    let rows = sqlx::query(
        r#"
        SELECT fqn, database_name, schema_name, table_name, description,
               owners_json, tags_json, columns_json, upstream_json, downstream_json, updated_at
        FROM om_table_cache
        WHERE LOWER(table_name) = LOWER(?1)
        ORDER BY updated_at DESC
        "#,
    )
    .bind(table.trim())
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to query cached table metadata: {e}"))?;

    let candidates: Vec<CachedTableMetadata> = rows.iter().map(decode_table_row).collect();
    let best_table = select_best_table_match(&candidates, database, schema);

    let qualified = match schema.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!("{s}.{table}"),
        None => table.to_string(),
    };

    let like_table = format!("%{}%", table.trim().to_ascii_lowercase());
    let like_qualified = format!("%{}%", qualified.to_ascii_lowercase());

    let doc_rows = sqlx::query(
        r#"
        SELECT page_id, space_key, title, url, plain_text, labels_json, table_refs_json, updated_at
        FROM confluence_docs_cache
        WHERE LOWER(table_refs_json) LIKE ?1
           OR LOWER(table_refs_json) LIKE ?2
           OR LOWER(title) LIKE ?1
           OR LOWER(plain_text) LIKE ?2
        ORDER BY updated_at DESC
        LIMIT 8
        "#,
    )
    .bind(&like_table)
    .bind(&like_qualified)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to query cached Confluence docs: {e}"))?;

    let confluence_docs: Vec<CachedConfluenceDoc> =
        doc_rows.iter().map(decode_confluence_row).collect();

    let term_rows = sqlx::query(
        r#"
        SELECT fqn, name, display_name, description, synonyms_json, tags_json, updated_at
        FROM om_glossary_terms
        WHERE LOWER(name) LIKE ?1
           OR LOWER(COALESCE(display_name, '')) LIKE ?1
           OR LOWER(COALESCE(description, '')) LIKE ?1
        ORDER BY name ASC
        LIMIT 8
        "#,
    )
    .bind(&like_table)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to query cached glossary terms: {e}"))?;

    let glossary_terms: Vec<CachedGlossaryTerm> =
        term_rows.iter().map(decode_glossary_row).collect();

    Ok(TableCatalogEnrichment {
        table: best_table,
        glossary_terms,
        confluence_docs,
    })
}

fn select_best_table_match(
    candidates: &[CachedTableMetadata],
    database: Option<&str>,
    schema: Option<&str>,
) -> Option<CachedTableMetadata> {
    let target_db = database
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let target_schema = schema
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    candidates
        .iter()
        .max_by_key(|item| {
            let mut score = 1i32;
            if let Some(ref s) = target_schema {
                if item.schema_name.to_ascii_lowercase() == *s {
                    score += 10;
                }
            }
            if let Some(ref d) = target_db {
                if item.database_name.to_ascii_lowercase() == *d {
                    score += 10;
                }
            }
            score
        })
        .cloned()
}

pub async fn search_catalog(
    pool: &SqlitePool,
    query: &str,
    limit: usize,
) -> Result<Vec<CatalogSearchHit>, String> {
    let trimmed = query.trim();
    let cap = limit.clamp(1, 50) as i64;
    let pattern = if trimmed.is_empty() {
        "%".to_string()
    } else {
        format!("%{}%", trimmed.to_ascii_lowercase())
    };

    let mut hits = Vec::new();

    let table_rows = sqlx::query(
        r#"
        SELECT fqn, database_name, schema_name, table_name, description,
               owners_json, tags_json, columns_json, upstream_json, downstream_json, updated_at
        FROM om_table_cache
        WHERE LOWER(fqn) LIKE ?1
           OR LOWER(table_name) LIKE ?1
           OR LOWER(COALESCE(description, '')) LIKE ?1
           OR LOWER(tags_json) LIKE ?1
           OR LOWER(columns_json) LIKE ?1
        ORDER BY updated_at DESC
        LIMIT ?2
        "#,
    )
    .bind(&pattern)
    .bind(cap)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to search cached tables: {e}"))?;

    for row in &table_rows {
        let table = decode_table_row(row);
        hits.push(CatalogSearchHit {
            kind: "table".to_string(),
            title: table.fqn.clone(),
            subtitle: Some(format!(
                "{}.{}",
                if table.schema_name.is_empty() {
                    "-"
                } else {
                    &table.schema_name
                },
                table.table_name
            )),
            snippet: table.description,
            tags: table.tags,
            url: None,
        });
    }

    let term_rows = sqlx::query(
        r#"
        SELECT fqn, name, display_name, description, synonyms_json, tags_json, updated_at
        FROM om_glossary_terms
        WHERE LOWER(name) LIKE ?1
           OR LOWER(COALESCE(display_name, '')) LIKE ?1
           OR LOWER(COALESCE(description, '')) LIKE ?1
           OR LOWER(synonyms_json) LIKE ?1
           OR LOWER(tags_json) LIKE ?1
        ORDER BY name ASC
        LIMIT ?2
        "#,
    )
    .bind(&pattern)
    .bind(cap)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to search cached glossary terms: {e}"))?;

    for row in &term_rows {
        let term = decode_glossary_row(row);
        hits.push(CatalogSearchHit {
            kind: "glossary_term".to_string(),
            title: term.display_name.unwrap_or(term.name),
            subtitle: Some(term.fqn),
            snippet: term.description,
            tags: term.tags,
            url: None,
        });
    }

    let doc_rows = sqlx::query(
        r#"
        SELECT page_id, space_key, title, url, plain_text, labels_json, table_refs_json, updated_at
        FROM confluence_docs_cache
        WHERE LOWER(page_id) LIKE ?1
           OR LOWER(title) LIKE ?1
           OR LOWER(plain_text) LIKE ?1
           OR LOWER(labels_json) LIKE ?1
           OR LOWER(table_refs_json) LIKE ?1
        ORDER BY updated_at DESC
        LIMIT ?2
        "#,
    )
    .bind(&pattern)
    .bind(cap)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to search cached Confluence docs: {e}"))?;

    for row in &doc_rows {
        let doc = decode_confluence_row(row);
        hits.push(CatalogSearchHit {
            kind: "confluence_doc".to_string(),
            title: doc.title,
            subtitle: if doc.space_key.is_empty() {
                None
            } else {
                Some(doc.space_key)
            },
            snippet: Some(truncate_snippet(&doc.plain_text, 240)),
            tags: doc.labels,
            url: Some(doc.url),
        });
    }

    // Fallback: if a multi-word query got zero exact-phrase hits, match individual tokens
    // and rank by number of distinct query tokens matched.
    if hits.is_empty() && !trimmed.is_empty() {
        let tokens: Vec<String> = trimmed
            .split(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | '(' | ')' | '/'))
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| t.chars().count() >= 2)
            .collect();
        if tokens.len() > 1 {
            let mut scored: std::collections::HashMap<String, (usize, CatalogSearchHit)> =
                std::collections::HashMap::new();
            for token in tokens.iter().take(6) {
                let tok_pat = format!("%{token}%");
                if let Ok(rows) = sqlx::query(
                    r#"
                    SELECT fqn, database_name, schema_name, table_name, description,
                           owners_json, tags_json, columns_json, upstream_json, downstream_json, updated_at
                    FROM om_table_cache
                    WHERE LOWER(fqn) LIKE ?1 OR LOWER(table_name) LIKE ?1
                       OR LOWER(COALESCE(description, '')) LIKE ?1 OR LOWER(columns_json) LIKE ?1
                    LIMIT ?2
                    "#,
                )
                .bind(&tok_pat)
                .bind(cap)
                .fetch_all(pool)
                .await
                {
                    for row in &rows {
                        let table = decode_table_row(row);
                        let key = format!("table:{}", table.fqn);
                        scored
                            .entry(key)
                            .and_modify(|(s, _)| *s += 1)
                            .or_insert_with(|| {
                                (
                                    1,
                                    CatalogSearchHit {
                                        kind: "table".to_string(),
                                        title: table.fqn.clone(),
                                        subtitle: Some(format!(
                                            "{}.{}",
                                            if table.schema_name.is_empty() {
                                                "-"
                                            } else {
                                                &table.schema_name
                                            },
                                            table.table_name
                                        )),
                                        snippet: table.description,
                                        tags: table.tags,
                                        url: None,
                                    },
                                )
                            });
                    }
                }
                if let Ok(rows) = sqlx::query(
                    r#"
                    SELECT page_id, space_key, title, url, plain_text, labels_json, table_refs_json, updated_at
                    FROM confluence_docs_cache
                    WHERE LOWER(page_id) LIKE ?1 OR LOWER(title) LIKE ?1
                       OR LOWER(plain_text) LIKE ?1 OR LOWER(labels_json) LIKE ?1
                       OR LOWER(table_refs_json) LIKE ?1
                    LIMIT ?2
                    "#,
                )
                .bind(&tok_pat)
                .bind(cap)
                .fetch_all(pool)
                .await
                {
                    for row in &rows {
                        let doc = decode_confluence_row(row);
                        let key = format!("doc:{}", doc.page_id);
                        scored
                            .entry(key)
                            .and_modify(|(s, _)| *s += 1)
                            .or_insert_with(|| {
                                (
                                    1,
                                    CatalogSearchHit {
                                        kind: "confluence_doc".to_string(),
                                        title: doc.title,
                                        subtitle: if doc.space_key.is_empty() {
                                            None
                                        } else {
                                            Some(doc.space_key)
                                        },
                                        snippet: Some(truncate_snippet(&doc.plain_text, 240)),
                                        tags: doc.labels,
                                        url: Some(doc.url),
                                    },
                                )
                            });
                    }
                }
            }
            let mut ranked: Vec<(usize, CatalogSearchHit)> = scored.into_values().collect();
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
            hits.extend(ranked.into_iter().map(|(_, hit)| hit));
        }
    }

    hits.truncate(limit.clamp(1, 50));
    Ok(hits)
}

pub async fn clear_all(pool: &SqlitePool) -> Result<(), String> {
    for sql in [
        "DELETE FROM om_table_cache",
        "DELETE FROM om_glossary_terms",
        "DELETE FROM confluence_docs_cache",
        "DELETE FROM catalog_sync_meta",
    ] {
        sqlx::query(sql)
            .execute(pool)
            .await
            .map_err(|e| format!("Failed to clear catalog cache: {e}"))?;
    }
    Ok(())
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
