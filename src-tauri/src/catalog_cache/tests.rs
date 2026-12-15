use super::*;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn resolve_session_cache_db_path_isolates_by_session_id() {
    let base = PathBuf::from(r"C:\Users\alice\AppData\Roaming\databobr");
    let s1 = resolve_session_cache_db_path(&base, 1);
    let s2 = resolve_session_cache_db_path(&base, 42);
    assert_ne!(s1, s2);
    assert!(s1.to_string_lossy().contains("session-1"));
    assert!(s2.to_string_lossy().contains("session-42"));
    assert!(s1.ends_with("catalog_cache.sqlite"));
}

#[test]
fn strip_html_and_extract_table_refs_handles_confluence_xhtml() {
    let html = "<p>Pipeline loads <strong>analytics.orders_daily</strong> and <code>dwh.dim_customers</code> &amp; updates KPIs.</p>";
    let plain = confluence::strip_html_to_text(html);
    assert!(plain.contains("analytics.orders_daily"));
    assert!(plain.contains("dwh.dim_customers"));
    assert!(plain.contains("& updates KPIs."));
    assert!(!plain.contains("<strong>"));

    let refs = confluence::extract_table_references("Orders Runbook", &plain, &["dwh.fact_orders".into()]);
    assert!(refs.contains(&"analytics.orders_daily".to_string()));
    assert!(refs.contains(&"dwh.dim_customers".to_string()));
    assert!(refs.contains(&"dwh.fact_orders".to_string()));
}

#[test]
fn parse_openmetadata_tables_lineage_and_glossary() {
    let tables_json = json!({
        "data": [
            {
                "fullyQualifiedName": "pg.analytics.public.orders",
                "name": "orders",
                "description": "Customer order header facts",
                "database": { "name": "analytics" },
                "databaseSchema": { "name": "public" },
                "owners": [{ "displayName": "Data Eng" }],
                "tags": [{ "tagFQN": "Tier.Tier1" }],
                "columns": [
                    {
                        "name": "customer_email",
                        "dataTypeDisplay": "varchar(255)",
                        "description": "Primary contact email",
                        "tags": [{ "tagFQN": "PII.Sensitive" }]
                    }
                ]
            }
        ]
    });

    let tables = openmetadata::parse_tables_response(&tables_json, "2026-12-14T00:00:00Z");
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].table_name, "orders");
    assert_eq!(tables[0].schema_name, "public");
    assert_eq!(tables[0].owners, vec!["Data Eng"]);
    assert_eq!(tables[0].columns[0].tags, vec!["PII.Sensitive"]);

    let lineage_json = json!({
        "entity": { "id": "t1", "fullyQualifiedName": "pg.analytics.public.orders" },
        "nodes": [
            { "id": "t0", "fullyQualifiedName": "pg.raw.staging.raw_orders" },
            { "id": "t2", "fullyQualifiedName": "pg.mart.bi.orders_summary" }
        ],
        "upstreamEdges": [{ "fromEntity": "t0", "toEntity": "t1" }],
        "downstreamEdges": [{ "fromEntity": "t1", "toEntity": "t2" }]
    });
    let (up, down) =
        openmetadata::parse_lineage_response(&lineage_json, "pg.analytics.public.orders");
    assert_eq!(up, vec!["pg.raw.staging.raw_orders"]);
    assert_eq!(down, vec!["pg.mart.bi.orders_summary"]);

    let glossary_json = json!({
        "data": [{
            "name": "GMV",
            "fullyQualifiedName": "Business.GMV",
            "displayName": "Gross Merchandise Value",
            "description": "Total order value before discounts",
            "synonyms": ["Gross Sales"],
            "tags": [{ "tagFQN": "Finance.KPI" }]
        }]
    });
    let terms = openmetadata::parse_glossary_response(&glossary_json, "2026-12-14T00:00:00Z");
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].name, "GMV");
    assert_eq!(terms[0].synonyms, vec!["Gross Sales"]);
}

#[tokio::test]
async fn sqlite_cache_supports_lookup_search_and_degraded_preservation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = resolve_session_cache_db_path(dir.path(), 7);
    let pool = store::open_pool(&db_path).await.expect("open pool");

    let table = CachedTableMetadata {
        fqn: "gp.prod.analytics.orders".to_string(),
        database_name: "prod".to_string(),
        schema_name: "analytics".to_string(),
        table_name: "orders".to_string(),
        description: Some("Core e-commerce orders fact table".to_string()),
        owners: vec!["RevOps".to_string()],
        tags: vec!["Tier.Tier1".to_string()],
        columns: vec![CachedColumnMetadata {
            name: "order_total".to_string(),
            data_type: Some("numeric(12,2)".to_string()),
            description: Some("Net order amount in RUB".to_string()),
            tags: vec![],
        }],
        upstream_fqns: vec!["gp.prod.raw.orders".to_string()],
        downstream_fqns: vec!["gp.prod.mart.daily_gmv".to_string()],
        updated_at: "2026-12-14T00:00:00Z".to_string(),
    };
    let doc = CachedConfluenceDoc {
        page_id: "12345".to_string(),
        space_key: "DWH".to_string(),
        title: "analytics.orders Runbook".to_string(),
        url: "https://confluence.corp/pages/12345".to_string(),
        plain_text: "SLA 07:00 MSK for analytics.orders refresh".to_string(),
        labels: vec!["runbook".to_string()],
        table_refs: vec!["analytics.orders".to_string()],
        updated_at: "2026-12-14T00:00:00Z".to_string(),
    };

    store::upsert_openmetadata_data(&pool, &[table], &[])
        .await
        .expect("upsert table");
    store::upsert_confluence_docs(&pool, &[doc])
        .await
        .expect("upsert doc");
    store::record_sync_meta(
        &pool,
        "openmetadata",
        "degraded",
        Some("2026-12-14T00:00:00Z"),
        Some("Connection refused"),
    )
    .await
    .expect("record degraded meta");

    // Degraded state preserves cached rows and exposes lookup/search.
    let status = store::get_source_status(&pool, "openmetadata", true)
        .await
        .expect("status");
    assert_eq!(status.status, "degraded");
    assert_eq!(status.entry_count, 1);

    let enrichment = store::lookup_table(&pool, Some("prod"), Some("analytics"), "orders")
        .await
        .expect("lookup");
    assert_eq!(
        enrichment.table.as_ref().map(|t| t.fqn.as_str()),
        Some("gp.prod.analytics.orders")
    );
    assert_eq!(enrichment.confluence_docs.len(), 1);

    let hits = store::search_catalog(&pool, "SLA 07:00", 10)
        .await
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "confluence_doc");
}
