use crate::application::catalog::{execute, CatalogCommand};
use crate::catalog_cache::{
    CatalogSearchHit, CatalogSourceStatus, CatalogStatus, TableCatalogEnrichment,
};
use crate::runtime::RuntimeContext;
use tauri::{AppHandle, Manager};

#[tauri::command]
pub async fn get_catalog_status(app: AppHandle) -> Result<CatalogStatus, String> {
    let value = execute(&app.state::<RuntimeContext>(), CatalogCommand::GetStatus).await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn sync_openmetadata_catalog(app: AppHandle) -> Result<CatalogSourceStatus, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::SyncOpenMetadata,
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn sync_confluence_catalog(app: AppHandle) -> Result<CatalogSourceStatus, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::SyncConfluence,
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn set_catalog_token(app: AppHandle, source: String, token: String) -> Result<(), String> {
    execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::SetToken { source, token },
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn delete_catalog_token(app: AppHandle, source: String) -> Result<(), String> {
    execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::DeleteToken { source },
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn lookup_catalog_table(
    app: AppHandle,
    database: Option<String>,
    schema: Option<String>,
    table: String,
) -> Result<TableCatalogEnrichment, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::LookupTable {
            database,
            schema,
            table,
        },
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn search_catalog(
    app: AppHandle,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<CatalogSearchHit>, String> {
    let value = execute(
        &app.state::<RuntimeContext>(),
        CatalogCommand::Search { query, limit },
    )
    .await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn clear_catalog_cache(app: AppHandle) -> Result<CatalogStatus, String> {
    let value = execute(&app.state::<RuntimeContext>(), CatalogCommand::ClearCache).await?;
    serde_json::from_value(value).map_err(|e| e.to_string())
}
