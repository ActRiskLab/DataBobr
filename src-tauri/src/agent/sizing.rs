//! Mandatory Preflight Sizing & Cost Gate for heavy DWH tables (Greenplum / MS SQL / DuckDB).
//!
//! Estimates volume using zero-scan catalog row counts (`get_approximate_row_count`),
//! table DDL partition metadata, and `EXPLAIN` (strictly `analyze = false`) before
//! running exploratory or profiling queries.

use super::models::{TableSizeEstimate, VolumeAssessment, VolumeTier};
use crate::drivers::driver_trait::{DatabaseDriver, SqlDialect};
use crate::models::{ConnectionParams, ExplainQueryOutput};
use serde_json::Value;
use std::time::Duration;

pub const LARGE_ROW_THRESHOLD: u64 = 5_000_000;
pub const MEDIUM_ROW_THRESHOLD: u64 = 100_000;
pub const LARGE_COST_THRESHOLD: f64 = 100_000.0;
pub const MEDIUM_COST_THRESHOLD: f64 = 5_000.0;

#[derive(Debug, Default, Clone)]
pub struct ExplainMetrics {
    pub estimated_rows: Option<u64>,
    pub estimated_cost: Option<f64>,
    pub has_full_scan: bool,
    pub has_motion: bool,
    pub excerpt: Option<String>,
}

/// Extracts lowercase CTE names declared via `WITH [RECURSIVE] name [(cols)] AS (...)`
/// (including comma-chained CTEs and nested `WITH` clauses inside subqueries).
pub fn extract_cte_names(sql: &str) -> std::collections::HashSet<String> {
    let mut ctes = std::collections::HashSet::new();
    let bytes = sql.as_bytes();
    let len = bytes.len();

    fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
        let len = bytes.len();
        loop {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
            break;
        }
        i
    }

    fn read_ident(bytes: &[u8], i: usize) -> Option<(String, usize)> {
        let len = bytes.len();
        if i >= len {
            return None;
        }
        let b = bytes[i];
        if matches!(b, b'"' | b'`' | b'[') {
            let end_ch = if b == b'[' { b']' } else { b };
            let mut j = i + 1;
            while j < len && bytes[j] != end_ch {
                j += 1;
            }
            if j < len {
                let s = String::from_utf8_lossy(&bytes[i + 1..j]).to_string();
                return Some((s, j + 1));
            }
            return None;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let mut j = i + 1;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'$') {
                j += 1;
            }
            let s = String::from_utf8_lossy(&bytes[i..j]).to_string();
            return Some((s, j));
        }
        None
    }

    fn skip_balanced_parens(bytes: &[u8], mut i: usize) -> usize {
        let len = bytes.len();
        if i >= len || bytes[i] != b'(' {
            return i;
        }
        let mut depth = 0usize;
        while i < len {
            match bytes[i] {
                b'\'' => {
                    i += 1;
                    while i < len {
                        if bytes[i] == b'\'' {
                            i += 1;
                            if i < len && bytes[i] == b'\'' {
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        len
    }

    let mut i = 0usize;
    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        if bytes[i] == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    i += 1;
                    if i < len && bytes[i] == b'\'' {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }
        if let Some((word, next_i)) = read_ident(bytes, i) {
            if word.eq_ignore_ascii_case("WITH") {
                let mut cur = skip_ws_and_comments(bytes, next_i);
                if let Some((maybe_rec, after_rec)) = read_ident(bytes, cur) {
                    if maybe_rec.eq_ignore_ascii_case("RECURSIVE") {
                        cur = skip_ws_and_comments(bytes, after_rec);
                    }
                }
                loop {
                    cur = skip_ws_and_comments(bytes, cur);
                    let Some((cte_name, after_name)) = read_ident(bytes, cur) else {
                        break;
                    };
                    cur = skip_ws_and_comments(bytes, after_name);
                    if cur < len && bytes[cur] == b'(' {
                        cur = skip_balanced_parens(bytes, cur);
                        cur = skip_ws_and_comments(bytes, cur);
                    }
                    let Some((as_kw, after_as)) = read_ident(bytes, cur) else {
                        break;
                    };
                    if !as_kw.eq_ignore_ascii_case("AS") {
                        break;
                    }
                    cur = skip_ws_and_comments(bytes, after_as);
                    // Optional Postgres `NOT MATERIALIZED` / `MATERIALIZED`
                    if let Some((mod_kw, after_mod)) = read_ident(bytes, cur) {
                        if mod_kw.eq_ignore_ascii_case("NOT") {
                            let cur2 = skip_ws_and_comments(bytes, after_mod);
                            if let Some((mat_kw, after_mat)) = read_ident(bytes, cur2) {
                                if mat_kw.eq_ignore_ascii_case("MATERIALIZED") {
                                    cur = skip_ws_and_comments(bytes, after_mat);
                                }
                            }
                        } else if mod_kw.eq_ignore_ascii_case("MATERIALIZED") {
                            cur = skip_ws_and_comments(bytes, after_mod);
                        }
                    }
                    if cur >= len || bytes[cur] != b'(' {
                        break;
                    }
                    ctes.insert(cte_name.to_ascii_lowercase());
                    let body_start = cur + 1;
                    let body_end = skip_balanced_parens(bytes, cur);
                    if body_end > body_start {
                        // Recurse inside CTE body in case of nested WITH clauses.
                        let inner = &sql[body_start..body_end.saturating_sub(1)];
                        ctes.extend(extract_cte_names(inner));
                    }
                    cur = skip_ws_and_comments(bytes, body_end);
                    if cur < len && bytes[cur] == b',' {
                        cur += 1;
                        continue;
                    }
                    break;
                }
                i = cur;
                continue;
            }
            i = next_i;
            continue;
        }
        i += 1;
    }

    ctes
}

/// Extracts `(optional_schema, table_name)` pairs referenced after `FROM` or `JOIN`,
/// excluding CTE names declared in `WITH ... AS (...)`.
pub fn extract_referenced_tables(sql: &str) -> Vec<(Option<String>, String)> {
    let cte_names = extract_cte_names(sql);
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let tokens: Vec<&str> = sql
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';'))
        .filter(|t| !t.is_empty())
        .collect();

    let mut i = 0usize;
    while i < tokens.len() {
        let upper = tokens[i].to_ascii_uppercase();
        if (upper == "FROM" || upper == "JOIN") && i + 1 < tokens.len() {
            let raw = tokens[i + 1];
            let raw_upper = raw.to_ascii_uppercase();
            if !matches!(
                raw_upper.as_str(),
                "SELECT"
                    | "LATERAL"
                    | "VALUES"
                    | "UNNEST"
                    | "GENERATE_SERIES"
                    | "WITH"
                    | "ONLY"
                    | "ROWS"
            ) {
                let cleaned = raw.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
                let parts: Vec<&str> = cleaned
                    .split('.')
                    .map(|p| p.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']')))
                    .filter(|p| !p.is_empty())
                    .collect();
                let pair = match parts.as_slice() {
                    [table] => {
                        if cte_names.contains(&table.to_ascii_lowercase()) {
                            i += 1;
                            continue;
                        }
                        (None, (*table).to_string())
                    }
                    [schema, table] => (Some((*schema).to_string()), (*table).to_string()),
                    [.., schema, table] => (Some((*schema).to_string()), (*table).to_string()),
                    _ => {
                        i += 1;
                        continue;
                    }
                };
                let key = format!(
                    "{}.{}",
                    pair.0.as_deref().unwrap_or("").to_ascii_lowercase(),
                    pair.1.to_ascii_lowercase()
                );
                if seen.insert(key) {
                    result.push(pair);
                }
            }
        }
        i += 1;
    }

    result
}

pub fn sql_has_row_limit(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    upper.contains(" LIMIT ")
        || upper.contains("\nLIMIT ")
        || upper.contains(" FETCH FIRST ")
        || upper.contains("SELECT TOP ")
        || upper.contains("SELECT DISTINCT TOP ")
        || upper.contains(" TABLESAMPLE ")
}

pub fn sql_has_partition_or_date_filter(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    let Some(where_idx) = upper.find("WHERE") else {
        return false;
    };
    let after_where = &upper[where_idx..];
    [
        "DT",
        "DATE",
        "DAY",
        "MONTH",
        "YEAR",
        "PERIOD",
        "PARTITION",
        "REPORT_",
        "CREATED_AT",
        "UPDATED_AT",
        "EVENT_TIME",
        "LOAD_DT",
        "BETWEEN ",
        "CURRENT_DATE",
        "NOW()",
        "GETDATE()",
    ]
    .iter()
    .any(|kw| after_where.contains(kw))
}

pub fn analyze_explain_output(output: &ExplainQueryOutput) -> ExplainMetrics {
    match output {
        ExplainQueryOutput::Plan { plan } => analyze_json_plan(plan),
        ExplainQueryOutput::Raw { raw } => {
            if let Ok(json_val) = serde_json::from_str::<Value>(&raw.payload) {
                let mut m = analyze_json_plan(&json_val);
                if m.excerpt.is_none() {
                    m.excerpt = Some(raw.payload.chars().take(600).collect());
                }
                return m;
            }
            analyze_text_or_xml_plan(&raw.payload)
        }
    }
}

fn analyze_json_plan(value: &Value) -> ExplainMetrics {
    let mut metrics = ExplainMetrics::default();
    walk_plan_json(value, &mut metrics);
    metrics.excerpt = Some(value.to_string().chars().take(600).collect());
    metrics
}

fn walk_plan_json(value: &Value, metrics: &mut ExplainMetrics) {
    match value {
        Value::Array(items) => {
            for item in items {
                walk_plan_json(item, metrics);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "plan rows" | "estimated_rows" | "estimatedrows" | "rows"
                ) {
                    if let Some(n) = v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)) {
                        metrics.estimated_rows =
                            Some(metrics.estimated_rows.map_or(n, |prev| prev.max(n)));
                    }
                } else if matches!(
                    lower.as_str(),
                    "total cost" | "total_cost" | "estimated_cost" | "cost"
                ) {
                    if let Some(c) = v.as_f64().or_else(|| v.as_u64().map(|u| u as f64)) {
                        metrics.estimated_cost =
                            Some(metrics.estimated_cost.map_or(c, |prev| prev.max(c)));
                    }
                } else if matches!(lower.as_str(), "node type" | "node_type" | "operator") {
                    if let Some(s) = v.as_str() {
                        let up = s.to_ascii_uppercase();
                        if up.contains("SEQ SCAN")
                            || up.contains("TABLE SCAN")
                            || up.contains("FULL")
                        {
                            metrics.has_full_scan = true;
                        }
                        if up.contains("BROADCAST MOTION") || up.contains("REDISTRIBUTE MOTION") {
                            metrics.has_motion = true;
                        }
                    }
                }
                walk_plan_json(v, metrics);
            }
        }
        _ => {}
    }
}

fn analyze_text_or_xml_plan(text: &str) -> ExplainMetrics {
    let mut metrics = ExplainMetrics {
        excerpt: Some(text.chars().take(600).collect()),
        ..Default::default()
    };
    let upper = text.to_ascii_uppercase();
    if upper.contains("SEQ SCAN")
        || upper.contains("TABLE SCAN")
        || upper.contains("TABLESCAN")
        || upper.contains("CLUSTERED INDEX SCAN")
    {
        metrics.has_full_scan = true;
    }
    if upper.contains("BROADCAST MOTION") || upper.contains("REDISTRIBUTE MOTION") {
        metrics.has_motion = true;
    }

    // Parse PostgreSQL / Greenplum text EXPLAIN: `(cost=0.00..123456.78 rows=987654 width=...)`
    for segment in text.split("rows=") {
        if let Some(num) = parse_leading_u64(segment) {
            metrics.estimated_rows = Some(metrics.estimated_rows.map_or(num, |p| p.max(num)));
        }
    }
    for segment in text.split("EstimateRows=\"") {
        if let Some(num) = parse_leading_f64(segment) {
            let rows = num.max(0.0) as u64;
            metrics.estimated_rows = Some(metrics.estimated_rows.map_or(rows, |p| p.max(rows)));
        }
    }
    for segment in text.split("cost=") {
        if let Some(after_dots) = segment.split("..").nth(1) {
            if let Some(cost) = parse_leading_f64(after_dots) {
                metrics.estimated_cost =
                    Some(metrics.estimated_cost.map_or(cost, |p| p.max(cost)));
            }
        }
    }
    for segment in text.split("EstimatedTotalSubtreeCost=\"") {
        if let Some(cost) = parse_leading_f64(segment) {
            metrics.estimated_cost = Some(metrics.estimated_cost.map_or(cost, |p| p.max(cost)));
        }
    }

    metrics
}

fn parse_leading_u64(s: &str) -> Option<u64> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn parse_leading_f64(s: &str) -> Option<f64> {
    let num: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if num.is_empty() {
        None
    } else {
        num.parse::<f64>().ok()
    }
}

pub fn classify_volume(
    tables: Vec<TableSizeEstimate>,
    explain: ExplainMetrics,
    has_partition_filter: bool,
    has_row_limit: bool,
) -> VolumeAssessment {
    let max_table_rows = tables.iter().filter_map(|t| t.approximate_rows).max();
    let max_rows = match (max_table_rows, explain.estimated_rows) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let has_partitioned_table = tables.iter().any(|t| t.is_partitioned);

    let mut warnings = Vec::new();
    if explain.has_full_scan && max_rows.unwrap_or(0) >= MEDIUM_ROW_THRESHOLD {
        warnings.push("Full table scan detected in EXPLAIN plan".to_string());
    }
    if explain.has_motion {
        warnings.push("Greenplum Broadcast/Redistribute Motion detected across segments".to_string());
    }
    if has_partitioned_table && !has_partition_filter && !has_row_limit {
        warnings.push(
            "Partitioned table queried without an obvious partition/date filter or LIMIT"
                .to_string(),
        );
    }

    let tier = if explain.estimated_rows.unwrap_or(0) >= LARGE_ROW_THRESHOLD
        || explain.estimated_cost.unwrap_or(0.0) >= LARGE_COST_THRESHOLD
        || (max_table_rows.unwrap_or(0) >= LARGE_ROW_THRESHOLD
            && !has_partition_filter
            && !has_row_limit)
        || (has_partitioned_table
            && explain.has_full_scan
            && !has_partition_filter
            && !has_row_limit)
    {
        VolumeTier::Large
    } else if max_rows.unwrap_or(0) >= MEDIUM_ROW_THRESHOLD
        || explain.estimated_cost.unwrap_or(0.0) >= MEDIUM_COST_THRESHOLD
    {
        VolumeTier::Medium
    } else if max_rows.is_some() || explain.estimated_cost.is_some() {
        VolumeTier::Small
    } else {
        VolumeTier::Unknown
    };

    let recommended_scope_hint = match tier {
        VolumeTier::Large => Some(
            "Add a narrow partition/date filter (e.g. last 7 days) or LIMIT/TOP 100000 before profiling, or confirm scope with the user."
                .to_string(),
        ),
        VolumeTier::Medium if !has_row_limit && !has_partition_filter => Some(
            "Consider bounding exploratory probes with a recent date window or LIMIT 50000."
                .to_string(),
        ),
        _ => None,
    };

    VolumeAssessment {
        tier,
        estimated_rows: max_rows,
        estimated_cost: explain.estimated_cost,
        has_full_scan_warning: explain.has_full_scan,
        has_motion_warning: explain.has_motion,
        has_partition_filter,
        has_row_limit,
        tables,
        warnings,
        recommended_scope_hint,
        explain_excerpt: explain.excerpt,
    }
}

fn escape_sql_literal(s: &str) -> String {
    s.replace('\'', "''")
}

fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().filter(|&i| i >= 0).map(|i| i as u64))
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok().or_else(|| {
            s.trim()
                .parse::<f64>()
                .ok()
                .filter(|f| *f >= 0.0)
                .map(|f| f as u64)
        }),
        _ => None,
    }
}

/// Zero-scan catalog metadata lookup for approximate row count and partitioning.
/// Branches strictly on `driver.manifest().capabilities.sql_dialect` (never driver IDs).
pub async fn lookup_catalog_table_stats(
    driver: &dyn DatabaseDriver,
    params: &ConnectionParams,
    schema: Option<&str>,
    table: &str,
) -> (Option<u64>, bool, Option<String>) {
    let dialect = driver.manifest().capabilities.sql_dialect;
    let esc_table = escape_sql_literal(table);

    match dialect {
        Some(SqlDialect::Postgres) => {
            let esc_schema = escape_sql_literal(schema.unwrap_or("public"));
            let primary_sql = format!(
                "SELECT c.relkind::text AS relkind, \
                 GREATEST(COALESCE(c.reltuples, 0)::bigint, \
                   COALESCE((SELECT SUM(GREATEST(child.reltuples, 0))::bigint \
                             FROM pg_inherits inh \
                             JOIN pg_class child ON child.oid = inh.inhrelid \
                             WHERE inh.inhparent = c.oid), 0)) AS approx_rows, \
                 pg_get_partkeydef(c.oid) AS part_def, \
                 (SELECT COUNT(*)::bigint FROM pg_inherits inh WHERE inh.inhparent = c.oid) AS child_count \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = '{esc_schema}' AND c.relname = '{esc_table}' \
                 LIMIT 1"
            );
            let res = match tokio::time::timeout(
                Duration::from_secs(5),
                driver.execute_read_only_query(params, &primary_sql, Some(1), 1, None),
            )
            .await
            {
                Ok(Ok(r)) => Some(r),
                _ => {
                    // Fallback for older Greenplum 6 / PostgreSQL < 10 without pg_get_partkeydef
                    let fallback_sql = format!(
                        "SELECT c.relkind::text AS relkind, \
                         GREATEST(COALESCE(c.reltuples, 0)::bigint, \
                           COALESCE((SELECT SUM(GREATEST(child.reltuples, 0))::bigint \
                                     FROM pg_inherits inh \
                                     JOIN pg_class child ON child.oid = inh.inhrelid \
                                     WHERE inh.inhparent = c.oid), 0)) AS approx_rows, \
                         NULL::text AS part_def, \
                         (SELECT COUNT(*)::bigint FROM pg_inherits inh WHERE inh.inhparent = c.oid) AS child_count \
                         FROM pg_class c \
                         JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = '{esc_schema}' AND c.relname = '{esc_table}' \
                         LIMIT 1"
                    );
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        driver.execute_read_only_query(params, &fallback_sql, Some(1), 1, None),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                }
            };

            let Some(qr) = res else {
                return (None, false, None);
            };
            let Some(row) = qr.rows.first() else {
                return (None, false, None);
            };
            let relkind = row
                .first()
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let approx_rows = row.get(1).and_then(value_as_u64).filter(|&n| n > 0);
            let part_def = row
                .get(2)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let child_count = row.get(3).and_then(value_as_u64).unwrap_or(0);

            let is_partitioned = relkind == "p" || child_count > 0 || part_def.is_some();
            let partition_hint = if is_partitioned {
                match (&part_def, child_count) {
                    (Some(def), n) if n > 0 => {
                        Some(format!("PARTITION BY {def} ({n} partitions)"))
                    }
                    (Some(def), _) => Some(format!("PARTITION BY {def}")),
                    (None, n) if n > 0 => Some(format!("{n} child partitions")),
                    _ => Some("Partitioned table".to_string()),
                }
            } else {
                None
            };
            (approx_rows, is_partitioned, partition_hint)
        }
        Some(SqlDialect::Mssql) => {
            let esc_schema = escape_sql_literal(schema.unwrap_or("dbo"));
            let sql = format!(
                "SELECT SUM(p.row_count) AS approx_rows, \
                 COUNT(DISTINCT p.partition_number) AS part_count \
                 FROM sys.dm_db_partition_stats p \
                 JOIN sys.tables t ON p.object_id = t.object_id \
                 JOIN sys.schemas s ON t.schema_id = s.schema_id \
                 WHERE s.name = '{esc_schema}' AND t.name = '{esc_table}' AND p.index_id IN (0, 1)"
            );
            let Ok(Ok(qr)) = tokio::time::timeout(
                Duration::from_secs(5),
                driver.execute_read_only_query(params, &sql, Some(1), 1, None),
            )
            .await
            else {
                return (None, false, None);
            };
            let Some(row) = qr.rows.first() else {
                return (None, false, None);
            };
            let approx_rows = row.first().and_then(value_as_u64).filter(|&n| n > 0);
            let part_count = row.get(1).and_then(value_as_u64).unwrap_or(0);
            let is_partitioned = part_count > 1;
            let partition_hint = if is_partitioned {
                Some(format!("{part_count} partitions"))
            } else {
                None
            };
            (approx_rows, is_partitioned, partition_hint)
        }
        _ => (None, false, None),
    }
}

pub async fn assess_volume(
    driver: &dyn DatabaseDriver,
    params: &ConnectionParams,
    sql: &str,
    default_schema: Option<&str>,
) -> VolumeAssessment {
    let refs = extract_referenced_tables(sql);
    let mut table_estimates = Vec::new();

    for (ref_schema, table_name) in refs.into_iter().take(6) {
        let effective_schema = ref_schema.as_deref().or(default_schema);
        let mut approx = driver
            .get_approximate_row_count(params, &table_name, effective_schema)
            .await
            .ok()
            .flatten();
        let ddl = driver
            .get_table_ddl(params, &table_name, effective_schema)
            .await
            .ok();
        let (mut is_partitioned, mut partition_hint) = match ddl {
            Some(ref text) => {
                let up = text.to_ascii_uppercase();
                let part = up.contains("PARTITION BY");
                let hint = text
                    .lines()
                    .find(|l| {
                        let lu = l.to_ascii_uppercase();
                        lu.contains("PARTITION BY") || lu.contains("DISTRIBUTED BY")
                    })
                    .map(|l| l.trim().chars().take(120).collect::<String>());
                (part, hint)
            }
            None => (false, None),
        };

        if approx.is_none() || !is_partitioned {
            let (cat_rows, cat_part, cat_hint) =
                lookup_catalog_table_stats(driver, params, effective_schema, &table_name).await;
            approx = approx.or(cat_rows);
            if cat_part {
                is_partitioned = true;
            }
            partition_hint = partition_hint.or(cat_hint);
        }

        let label = match effective_schema {
            Some(s) => format!("{s}.{table_name}"),
            None => table_name,
        };
        table_estimates.push(TableSizeEstimate {
            table: label,
            approximate_rows: approx,
            is_partitioned,
            partition_hint,
        });
    }

    let explain = match driver.explain_query(params, sql, false, default_schema).await {
        Ok(out) => analyze_explain_output(&out),
        Err(_) => ExplainMetrics::default(),
    };

    classify_volume(
        table_estimates,
        explain,
        sql_has_partition_or_date_filter(sql),
        sql_has_row_limit(sql),
    )
}
