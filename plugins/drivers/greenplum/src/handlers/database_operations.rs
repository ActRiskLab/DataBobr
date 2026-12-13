//! Native whole-database operations; mirrors the built-in PostgreSQL driver.
use crate::{
    client,
    models::{inner_params, ConnectionParams},
    rpc::{error_response, ok_response},
};
use serde_json::Value;

pub async fn database_operation(id: Value, request: &Value) -> Value {
    match execute(request).await {
        Ok(()) => ok_response(id, Value::Null),
        Err(error) => error_response(id, -32603, &error),
    }
}

async fn execute(request: &Value) -> Result<(), String> {
    let raw = inner_params(request);
    if raw.get("read_only").and_then(Value::as_bool) == Some(true) {
        return Err("Connection is read-only".into());
    }
    let original_params = ConnectionParams::from_value(raw);
    let mut params = original_params.clone();
    // A browsed target must override the database embedded in a legacy URI.
    // Retain the URI's endpoint and credentials, exactly as client.rs parses them.
    let uri_targets_database = if let Some(uri) = params
        .connection_string
        .as_deref()
        .filter(|uri| !uri.trim().is_empty())
    {
        let parsed: tokio_postgres::Config = uri
            .parse()
            .map_err(|error| format!("Invalid connection string: {error}"))?;
        params.host = parsed.get_hosts().first().and_then(|host| match host {
            tokio_postgres::config::Host::Tcp(host) => Some(host.clone()),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(_) => None,
        });
        params.port = parsed.get_ports().first().copied();
        params.username = parsed.get_user().map(str::to_string);
        params.password = parsed
            .get_password()
            .map(|password| String::from_utf8_lossy(password).into_owned());
        params.connection_string = None;
        parsed.get_dbname() == params.database.as_deref()
    } else {
        false
    };
    let database = params.database.as_deref().unwrap_or("");
    if database.is_empty()
        || database.contains('\0')
        || ["postgres", "template0", "template1"]
            .iter()
            .any(|name| database.eq_ignore_ascii_case(name))
    {
        return Err("Database is empty, invalid, or protected".into());
    }
    let operation = request
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("");
    let sql = match operation {
        "empty" => include_str!("database_empty.sql"),
        "truncate" => {
            let server_info = client::get_server_info(&params).await?;
            truncate_database_sql(server_info.server_version_num, server_info.is_greenplum)
        }
        "drop" => {
            if uri_targets_database {
                client::close_database_pool(&original_params)?;
            }
            client::close_database_pool(&params)?;
            let mut admin = params.clone();
            admin.database = Some("postgres".into());
            admin.startup_script = None;
            let client = client::oneshot_pool_client(&admin).await?;
            return client
                .batch_execute(&format!(
                    "DROP DATABASE \"{}\"",
                    database.replace('"', "\"\"")
                ))
                .await
                .map_err(|e| client::format_pg_error(&e));
        }
        _ => return Err("Unsupported database operation".into()),
    };
    let mut client = client::get_pool_client(&params).await?;
    let actual: String = client
        .query_typed_one("SELECT current_database()", &[])
        .await
        .map_err(|e| client::format_pg_error(&e))?
        .get(0);
    if actual != database {
        return Err("Connected database does not match the requested target".into());
    }
    let tx = client
        .transaction()
        .await
        .map_err(|e| client::format_pg_error(&e))?;
    tx.batch_execute(sql)
        .await
        .map_err(|e| client::format_pg_error(&e))?;
    tx.commit().await.map_err(|e| client::format_pg_error(&e))
}

const DATABASE_TRUNCATE_PRE_PG10_SQL: &str = r#"DO $tabularis$
DECLARE targets text;
BEGIN
    IF EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
               WHERE c.relkind='f' AND n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'gp_toolkit')) THEN
        RAISE EXCEPTION 'Database contains foreign tables; no data was changed';
    END IF;
    SELECT string_agg(format('%I.%I', n.nspname, c.relname), ', ' ORDER BY n.nspname, c.relname)
    INTO targets
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r'
      AND NOT EXISTS (SELECT 1 FROM pg_inherits i WHERE i.inhrelid = c.oid)
      AND n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'gp_toolkit');
    IF targets IS NOT NULL THEN
        EXECUTE 'TRUNCATE TABLE ' || targets || ' RESTART IDENTITY';
    END IF;
END
$tabularis$;"#;

const DATABASE_TRUNCATE_GP6_SQL: &str = r#"DO $tabularis$
DECLARE targets text;
BEGIN
    IF EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
               WHERE c.relkind='f' AND n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'gp_toolkit')) THEN
        RAISE EXCEPTION 'Database contains foreign tables; no data was changed';
    END IF;
    SELECT string_agg(format('%I.%I', n.nspname, c.relname), ', ' ORDER BY n.nspname, c.relname)
    INTO targets
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r'
      AND c.relstorage <> 'x'
      AND NOT EXISTS (SELECT 1 FROM pg_inherits i WHERE i.inhrelid = c.oid)
      AND n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'gp_toolkit');
    IF targets IS NOT NULL THEN
        EXECUTE 'TRUNCATE TABLE ' || targets || ' RESTART IDENTITY';
    END IF;
END
$tabularis$;"#;

/// Version-gate `NOT c.relispartition` (introduced in PostgreSQL 10 / Greenplum 7)
/// and Greenplum 6's `c.relstorage <> 'x'` so truncating a Greenplum 6
/// (PostgreSQL 9.4) or older PostgreSQL database avoids missing columns,
/// external tables, child partitions, and `gp_toolkit`.
pub(crate) fn truncate_database_sql(server_version_num: i32, is_greenplum: bool) -> &'static str {
    if server_version_num >= 100_000 {
        include_str!("database_truncate.sql")
    } else if is_greenplum {
        DATABASE_TRUNCATE_GP6_SQL
    } else {
        DATABASE_TRUNCATE_PRE_PG10_SQL
    }
}

#[cfg(test)]
mod tests {
    use super::truncate_database_sql;

    #[test]
    fn truncate_sql_gates_relispartition_and_gp6_relstorage() {
        let gp6 = truncate_database_sql(90_426, true);
        assert!(!gp6.contains("relispartition"));
        assert!(gp6.contains("c.relkind = 'r'"));
        assert!(gp6.contains("c.relstorage <> 'x'"));
        assert!(gp6.contains("gp_toolkit"));
        assert!(gp6.contains("pg_inherits"));

        let pg9 = truncate_database_sql(90_600, false);
        assert!(!pg9.contains("relispartition"));
        assert!(!pg9.contains("relstorage"));
        assert!(pg9.contains("gp_toolkit"));
        assert!(pg9.contains("pg_inherits"));

        let pg10 = truncate_database_sql(100_000, false);
        assert!(pg10.contains("NOT c.relispartition"));
        assert!(pg10.contains("gp_toolkit"));
        assert!(pg10.contains("pg_inherits"));

        let gp7 = truncate_database_sql(120_012, true);
        assert!(gp7.contains("NOT c.relispartition"));
        assert!(gp7.contains("gp_toolkit"));
    }
}
