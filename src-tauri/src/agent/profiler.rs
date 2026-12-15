//! Dialect-aware Data Quality (DQ) profiler and Aggregates-vs-Raw privacy filter.
//!
//! By default (`raw_data_mode == false`), NO raw cell values ever leave the host
//! to the LLM: only column-level aggregate statistics are returned. When the user
//! explicitly activates Raw Data mode, bounded sample rows are returned with
//! OpenMetadata PII-tagged and masked columns redacted.

use super::models::{ColumnQualityMetric, DqReport, JoinAuditMetric};
use crate::catalog_cache::TableCatalogEnrichment;
use crate::drivers::driver_trait::SqlDialect;
use crate::models::QueryResult;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const MAX_RAW_SAMPLE_ROWS: usize = 20;
const MAX_RAW_CELL_CHARS: usize = 160;
const MAX_PROFILE_COLUMNS: usize = 24;

pub fn is_pii_column(
    column: &str,
    pii_columns: &HashSet<String>,
    masking_patterns: &[String],
) -> bool {
    let lower = column.trim().to_ascii_lowercase();
    if pii_columns.contains(&lower) {
        return true;
    }
    masking_patterns.iter().any(|pat| {
        let p = pat.trim().to_ascii_lowercase();
        !p.is_empty() && lower.contains(&p)
    })
}

/// Formats a SQL `QueryResult` for LLM consumption.
///
/// - `raw_data_mode == false`: **Aggregates Only** — never emits raw cell strings.
/// - `raw_data_mode == true`: includes up to 20 sample rows with PII columns masked.
pub fn format_query_result_for_llm(
    result: &QueryResult,
    raw_data_mode: bool,
    pii_columns: &HashSet<String>,
    masking_patterns: &[String],
) -> Value {
    let row_count = result.rows.len() as u64;
    let mut column_summaries = Vec::with_capacity(result.columns.len());

    for (col_idx, col_name) in result.columns.iter().enumerate() {
        let mut non_null = 0u64;
        let mut empty_str = 0u64;
        let mut distinct_values: HashSet<String> = HashSet::new();
        let mut num_min: Option<f64> = None;
        let mut num_max: Option<f64> = None;
        let mut has_numeric = false;
        let mut has_string = false;
        let mut has_bool = false;
        let is_sensitive = is_pii_column(col_name, pii_columns, masking_patterns);

        for row in &result.rows {
            let Some(cell) = row.get(col_idx) else {
                continue;
            };
            match cell {
                Value::Null => {}
                Value::String(s) => {
                    non_null += 1;
                    if s.trim().is_empty() {
                        empty_str += 1;
                    }
                    has_string = true;
                    distinct_values.insert(s.clone());
                }
                Value::Number(n) => {
                    non_null += 1;
                    has_numeric = true;
                    if let Some(f) = n.as_f64() {
                        num_min = Some(num_min.map_or(f, |m| m.min(f)));
                        num_max = Some(num_max.map_or(f, |m| m.max(f)));
                    }
                    distinct_values.insert(n.to_string());
                }
                Value::Bool(b) => {
                    non_null += 1;
                    has_bool = true;
                    distinct_values.insert(if *b { "true" } else { "false" }.to_string());
                }
                other => {
                    non_null += 1;
                    distinct_values.insert(other.to_string());
                }
            }
        }

        let null_count = row_count.saturating_sub(non_null);
        let non_null_pct = if row_count == 0 {
            0.0
        } else {
            ((non_null as f64) * 10000.0 / (row_count as f64)).round() / 100.0
        };
        let inferred_type = if has_numeric && !has_string {
            "number"
        } else if has_bool && !has_string && !has_numeric {
            "boolean"
        } else if has_string {
            "string"
        } else {
            "unknown"
        };

        let mut summary = json!({
            "column": col_name,
            "nonNullCount": non_null,
            "nullCount": null_count,
            "nonNullPct": non_null_pct,
            "emptyStringCount": empty_str,
            "distinctInReturnedRows": distinct_values.len(),
            "inferredType": inferred_type,
            "piiFlagged": is_sensitive
        });
        if !is_sensitive && has_numeric {
            if let Some(obj) = summary.as_object_mut() {
                obj.insert("minNumeric".to_string(), json!(num_min));
                obj.insert("maxNumeric".to_string(), json!(num_max));
            }
        }
        column_summaries.push(summary);
    }

fn is_identifier_or_pii_like_column(col_name: &str) -> bool {
    let lower = col_name.trim().to_ascii_lowercase();
    lower == "id"
        || lower.ends_with("_id")
        || lower.ends_with("_inn")
        || lower.contains("inn")
        || lower.contains("phone")
        || lower.contains("email")
        || lower.contains("passport")
        || lower.contains("ssn")
        || lower.contains("card")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
}

fn is_aggregate_alias(col_name: &str) -> bool {
    let lower = col_name.trim().to_ascii_lowercase();
    [
        "count", "cnt", "sum", "avg", "min", "max", "total", "rows", "pct", "ratio", "rate",
        "amount", "amt", "diff", "null", "dup", "match", "unmatch", "orphan", "share", "missing",
        "clean", "dirty", "valid", "invalid", "rub", "usd", "cny", "eur",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn extract_scalar_aggregates(
    result: &QueryResult,
    pii_columns: &HashSet<String>,
    masking_patterns: &[String],
) -> Option<serde_json::Map<String, Value>> {
    if result.rows.len() != 1 || result.columns.is_empty() {
        return None;
    }
    let row = &result.rows[0];
    let mut map = serde_json::Map::new();
    let mut has_any_number = false;

    for (idx, col_name) in result.columns.iter().enumerate() {
        if is_pii_column(col_name, pii_columns, masking_patterns)
            || is_identifier_or_pii_like_column(col_name)
        {
            return None;
        }
        match row.get(idx) {
            Some(Value::Null) | None => {
                map.insert(col_name.clone(), Value::Null);
            }
            Some(Value::Number(n)) => {
                has_any_number = true;
                map.insert(col_name.clone(), Value::Number(n.clone()));
            }
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if is_aggregate_alias(col_name) {
                    if let Ok(parsed) = trimmed.parse::<f64>() {
                        if parsed.is_finite() {
                            has_any_number = true;
                            map.insert(col_name.clone(), json!(parsed));
                            continue;
                        }
                    }
                }
                return None;
            }
            _ => return None,
        }
    }

    if has_any_number {
        Some(map)
    } else {
        None
    }
}

    if !raw_data_mode {
        let mut out = json!({
            "mode": "aggregates_only",
            "rowCount": row_count,
            "affectedRows": result.affected_rows,
            "truncated": result.truncated,
            "columns": column_summaries,
            "note": "Raw row values are withheld by default (Aggregates Only). User can enable Raw Data mode in the Agent Panel if inspecting sample values is needed."
        });
        if let Some(scalars) = extract_scalar_aggregates(result, pii_columns, masking_patterns) {
            if let Some(obj) = out.as_object_mut() {
                obj.insert("scalarAggregates".to_string(), Value::Object(scalars));
            }
        }
        return out;
    }

    let sample_rows: Vec<Vec<Value>> = result
        .rows
        .iter()
        .take(MAX_RAW_SAMPLE_ROWS)
        .map(|row| {
            result
                .columns
                .iter()
                .enumerate()
                .map(|(idx, col_name)| {
                    if is_pii_column(col_name, pii_columns, masking_patterns) {
                        return Value::String("[MASKED_PII]".to_string());
                    }
                    match row.get(idx) {
                        Some(Value::String(s)) if s.chars().count() > MAX_RAW_CELL_CHARS => {
                            let mut t: String = s.chars().take(MAX_RAW_CELL_CHARS).collect();
                            t.push_str("...");
                            Value::String(t)
                        }
                        Some(v) => v.clone(),
                        None => Value::Null,
                    }
                })
                .collect()
        })
        .collect();

    json!({
        "mode": "raw_sample",
        "rowCount": row_count,
        "affectedRows": result.affected_rows,
        "truncated": result.truncated,
        "columns": column_summaries,
        "columnNames": result.columns,
        "sampleRows": sample_rows
    })
}

pub fn quote_ident(name: &str, dialect: Option<SqlDialect>) -> String {
    match dialect {
        Some(SqlDialect::Mssql) => format!("[{}]", name.replace(']', "]]")),
        Some(SqlDialect::Mysql) => format!("`{}`", name.replace('`', "``")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

/// Builds a bounded read-only DQ profiling SQL query over `source_sql`.
pub fn build_dq_profile_sql(
    source_sql: &str,
    dialect: Option<SqlDialect>,
    columns: &[String],
    max_rows_scope: Option<u32>,
) -> Result<String, String> {
    let trimmed = source_sql.trim().trim_end_matches(';');
    if trimmed.is_empty() {
        return Err("Source SQL for profiling must not be empty".to_string());
    }
    let scoped_cte = match (dialect, max_rows_scope) {
        (Some(SqlDialect::Mssql), Some(limit)) => {
            format!("SELECT TOP {limit} * FROM ({trimmed}) AS _dq_inner")
        }
        (_, Some(limit)) => format!("SELECT * FROM ({trimmed}) AS _dq_inner LIMIT {limit}"),
        (_, None) => trimmed.to_string(),
    };

    let mut select_exprs = vec!["COUNT(*) AS _total_rows".to_string()];
    for (idx, col) in columns.iter().take(MAX_PROFILE_COLUMNS).enumerate() {
        let q = quote_ident(col, dialect);
        select_exprs.push(format!("COUNT({q}) AS _nn_{idx}"));
        select_exprs.push(format!("COUNT(DISTINCT {q}) AS _dist_{idx}"));
    }

    Ok(format!(
        "WITH _agent_src AS ({scoped_cte}) SELECT {} FROM _agent_src",
        select_exprs.join(", ")
    ))
}

/// Fallback DQ profile SQL that casts columns to text before `COUNT(DISTINCT ...)`
/// so non-equality types (e.g. PostgreSQL `json`, `xml`, geometric types) profile cleanly.
pub fn build_dq_profile_sql_safe_distinct(
    source_sql: &str,
    dialect: Option<SqlDialect>,
    columns: &[String],
    max_rows_scope: Option<u32>,
) -> Result<String, String> {
    let trimmed = source_sql.trim().trim_end_matches(';');
    if trimmed.is_empty() {
        return Err("Source SQL for profiling must not be empty".to_string());
    }
    let scoped_cte = match (dialect, max_rows_scope) {
        (Some(SqlDialect::Mssql), Some(limit)) => {
            format!("SELECT TOP {limit} * FROM ({trimmed}) AS _dq_inner")
        }
        (_, Some(limit)) => format!("SELECT * FROM ({trimmed}) AS _dq_inner LIMIT {limit}"),
        (_, None) => trimmed.to_string(),
    };

    let mut select_exprs = vec!["COUNT(*) AS _total_rows".to_string()];
    for (idx, col) in columns.iter().take(MAX_PROFILE_COLUMNS).enumerate() {
        let q = quote_ident(col, dialect);
        select_exprs.push(format!("COUNT({q}) AS _nn_{idx}"));
        let distinct_expr = match dialect {
            Some(SqlDialect::Mssql) => format!("COUNT(DISTINCT CAST({q} AS NVARCHAR(MAX)))"),
            Some(SqlDialect::Mysql) => format!("COUNT(DISTINCT CAST({q} AS CHAR))"),
            _ => format!("COUNT(DISTINCT CAST({q} AS TEXT))"),
        };
        select_exprs.push(format!("{distinct_expr} AS _dist_{idx}"));
    }

    Ok(format!(
        "WITH _agent_src AS ({scoped_cte}) SELECT {} FROM _agent_src",
        select_exprs.join(", ")
    ))
}

pub fn build_duplicate_key_sql(
    source_sql: &str,
    dialect: Option<SqlDialect>,
    key_columns: &[String],
    max_rows_scope: Option<u32>,
) -> Result<String, String> {
    if key_columns.is_empty() {
        return Err("At least one key column is required".to_string());
    }
    let trimmed = source_sql.trim().trim_end_matches(';');
    let scoped_cte = match (dialect, max_rows_scope) {
        (Some(SqlDialect::Mssql), Some(limit)) => {
            format!("SELECT TOP {limit} * FROM ({trimmed}) AS _dq_inner")
        }
        (_, Some(limit)) => format!("SELECT * FROM ({trimmed}) AS _dq_inner LIMIT {limit}"),
        (_, None) => trimmed.to_string(),
    };
    let quoted_keys: Vec<String> = key_columns
        .iter()
        .map(|k| quote_ident(k, dialect))
        .collect();
    let group_list = quoted_keys.join(", ");
    Ok(format!(
        "WITH _agent_src AS ({scoped_cte}) SELECT COUNT(*) AS _dup_groups FROM (SELECT {group_list} FROM _agent_src GROUP BY {group_list} HAVING COUNT(*) > 1) AS _dups"
    ))
}

pub fn build_dq_report(
    target_label: String,
    row_count: u64,
    sampled_scope: Option<String>,
    key_columns: Vec<String>,
    duplicate_key_groups: Option<u64>,
    raw_metrics: Vec<(String, u64, Option<u64>)>,
    enrichment: Option<&TableCatalogEnrichment>,
    join_audit: Option<JoinAuditMetric>,
) -> DqReport {
    let key_set: HashSet<String> = key_columns
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .collect();

    let mut catalog_col_map: HashMap<String, (Option<String>, Vec<String>)> = HashMap::new();
    if let Some(table_meta) = enrichment.and_then(|e| e.table.as_ref()) {
        for col in &table_meta.columns {
            catalog_col_map.insert(
                col.name.to_ascii_lowercase(),
                (col.description.clone(), col.tags.clone()),
            );
        }
    }

    let mut columns = Vec::with_capacity(raw_metrics.len());
    let mut criticality_ideas = Vec::new();

    if let Some(dups) = duplicate_key_groups {
        if dups > 0 {
            criticality_ideas.push(format!(
                "Обнаружено {dups} групп дублей по ключу ({}) — уточнить grain или дедупликацию.",
                key_columns.join(", ")
            ));
        }
    }

    if let Some(ref ja) = join_audit {
        if ja.fan_out_ratio > 1.05 {
            criticality_ideas.push(format!(
                "JOIN увеличил число строк в {:.2}x ({} -> {}) — возможен fan-out / дублирование привязки.",
                ja.fan_out_ratio, ja.base_rows, ja.result_rows
            ));
        } else if ja.base_rows > 0 && ja.result_rows < ja.base_rows {
            let loss_pct =
                ((ja.base_rows - ja.result_rows) as f64) * 100.0 / (ja.base_rows as f64);
            if loss_pct >= 2.0 {
                criticality_ideas.push(format!(
                    "Потеряно {:.1}% строк относительно базового источника ({} -> {}) — проверить INNER vs LEFT JOIN.",
                    loss_pct, ja.base_rows, ja.result_rows
                ));
            }
        }
    }

    for (col_name, non_null_count, distinct_count) in raw_metrics {
        let null_count = row_count.saturating_sub(non_null_count);
        let non_null_pct = if row_count == 0 {
            0.0
        } else {
            ((non_null_count as f64) * 10000.0 / (row_count as f64)).round() / 100.0
        };
        let lower = col_name.to_ascii_lowercase();
        let (catalog_description, catalog_tags) = catalog_col_map
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| (None, Vec::new()));

        let is_key_like = key_set.contains(&lower)
            || lower == "id"
            || lower.ends_with("_id")
            || lower.ends_with("_key")
            || lower.ends_with("_dt")
            || lower.ends_with("_date");
        let is_metric_like = lower.contains("amount")
            || lower.contains("sum")
            || lower.contains("total")
            || lower.contains("price")
            || lower.contains("revenue")
            || lower.contains("gmv")
            || catalog_tags
                .iter()
                .any(|t| t.to_ascii_lowercase().contains("tier1") || t.to_ascii_lowercase().contains("kpi"));

        let (suggested_criticality, rationale) = if row_count == 0 {
            (
                "optional".to_string(),
                "Empty result set (0 rows)".to_string(),
            )
        } else if is_key_like {
            if non_null_pct < 99.5 {
                criticality_ideas.push(format!(
                    "Ключевое/привязочное поле `{col_name}` заполнено на {non_null_pct:.1}% — считать ли NULL критичным провалом привязки?"
                ));
                (
                    "critical".to_string(),
                    format!("Key/join column with {:.1}% nulls", 100.0 - non_null_pct),
                )
            } else {
                (
                    "critical".to_string(),
                    "Key/join identifier (high completeness)".to_string(),
                )
            }
        } else if is_metric_like && non_null_pct < 98.0 {
            criticality_ideas.push(format!(
                "Метрика `{col_name}` заполнена на {non_null_pct:.1}% — уточнить, допустимы ли NULL или требуется COALESCE / фильтр."
            ));
            (
                "critical".to_string(),
                format!("Metric/KPI field with {:.1}% completeness", non_null_pct),
            )
        } else if non_null_pct < 30.0 {
            (
                "optional".to_string(),
                format!("Sparse field ({non_null_pct:.1}% populated — likely optional)"),
            )
        } else if non_null_pct < 95.0 {
            criticality_ideas.push(format!(
                "Поле `{col_name}` заполнено на {non_null_pct:.1}% — важно ли оно для отчёта или допустимы пропуски?"
            ));
            (
                "review".to_string(),
                format!("Partial completeness ({non_null_pct:.1}%) — confirm threshold"),
            )
        } else {
            (
                "optional".to_string(),
                format!("Well-populated ({non_null_pct:.1}%)"),
            )
        };

        columns.push(ColumnQualityMetric {
            column: col_name,
            non_null_count,
            null_count,
            non_null_pct,
            empty_pct: None,
            distinct_count,
            min_value: None,
            max_value: None,
            catalog_description,
            catalog_tags,
            suggested_criticality,
            rationale,
        });
    }

    DqReport {
        target_label,
        row_count,
        sampled_scope,
        key_columns,
        duplicate_key_groups,
        columns,
        join_audit,
        criticality_ideas,
    }
}
