use crate::application::persistence;
use crate::catalog_cache;
use crate::runtime::RuntimeContext;
use serde_json::Value;

#[derive(Clone, Debug)]
pub enum CatalogCommand {
    GetStatus,
    SyncOpenMetadata,
    SyncConfluence,
    SetToken {
        source: String,
        token: String,
    },
    DeleteToken {
        source: String,
    },
    LookupTable {
        database: Option<String>,
        schema: Option<String>,
        table: String,
    },
    Search {
        query: String,
        limit: Option<usize>,
    },
    ClearCache,
}

pub async fn execute(runtime: &RuntimeContext, command: CatalogCommand) -> Result<Value, String> {
    let config = persistence::load_config(runtime);
    match command {
        CatalogCommand::GetStatus => {
            let status = catalog_cache::get_status(&config).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        CatalogCommand::SyncOpenMetadata => {
            let status = catalog_cache::sync_openmetadata(&config).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        CatalogCommand::SyncConfluence => {
            let status = catalog_cache::sync_confluence(&config).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        CatalogCommand::SetToken { source, token } => {
            catalog_cache::set_token(&source, &token)?;
            Ok(Value::Null)
        }
        CatalogCommand::DeleteToken { source } => {
            catalog_cache::delete_token(&source)?;
            Ok(Value::Null)
        }
        CatalogCommand::LookupTable {
            database,
            schema,
            table,
        } => {
            let enrichment =
                catalog_cache::lookup_table(database.as_deref(), schema.as_deref(), &table)
                    .await?;
            serde_json::to_value(enrichment).map_err(|e| e.to_string())
        }
        CatalogCommand::Search { query, limit } => {
            let hits = catalog_cache::search_catalog(&query, limit.unwrap_or(20)).await?;
            serde_json::to_value(hits).map_err(|e| e.to_string())
        }
        CatalogCommand::ClearCache => {
            let status = catalog_cache::clear_cache(&config).await?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
    }
}
