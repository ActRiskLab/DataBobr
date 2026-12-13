use crate::models::{ConnectionGroup, ConnectionParams, ConnectionsFile, SavedConnection};
use once_cell::sync::Lazy;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

static CONNECTIONS_FILE_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

pub const ALLOW_PLAINTEXT_SECRETS_ENV: &str = "DATABOBR_ALLOW_PLAINTEXT_SECRETS";

/// Returns `true` only when `DATABOBR_ALLOW_PLAINTEXT_SECRETS=1` is explicitly
/// set in the environment.
pub fn allow_plaintext_secrets() -> bool {
    allow_plaintext_secrets_by(std::env::var(ALLOW_PLAINTEXT_SECRETS_ENV).ok().as_deref())
}

pub(crate) fn allow_plaintext_secrets_by(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

pub(crate) fn plaintext_secrets_disabled_error() -> String {
    format!(
        "Plaintext credential storage in config files is disabled. Enable keychain storage or \
         configure TABULARIS_SECRET_STORE=file (AES-GCM encrypted secrets.enc.json), or set \
         {ALLOW_PLAINTEXT_SECRETS_ENV}=1 to allow plaintext credentials."
    )
}

pub(crate) fn secret_store_unavailable_error(detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(detail) => format!(
            "Failed to save credentials to the OS keychain / secret store ({detail}). Plaintext \
             fallback is disabled; configure TABULARIS_SECRET_STORE=file to use AES-GCM encrypted \
             secrets.enc.json."
        ),
        None => "OS keychain / secret store is unavailable and plaintext fallback is disabled. \
                 Configure TABULARIS_SECRET_STORE=file to use AES-GCM encrypted secrets.enc.json."
            .to_string(),
    }
}

pub(crate) fn has_non_empty_plaintext_secret(params: &ConnectionParams) -> bool {
    let has_non_empty = |opt: &Option<String>| opt.as_deref().is_some_and(|v| !v.is_empty());
    has_non_empty(&params.password)
        || has_non_empty(&params.ssh_password)
        || has_non_empty(&params.ssh_key_passphrase)
        || has_non_empty(&params.connection_uri)
        || has_non_empty(&params.socks5_proxy_password)
}

fn connections_file_lock() -> std::sync::MutexGuard<'static, ()> {
    CONNECTIONS_FILE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Serializes the whole import merge, including deferred credential-profile
/// keychain writes and snapshot restore on failure, so recovery cannot clobber
/// a concurrent `connections.json` edit.
pub(crate) fn with_connections_file_exclusive<R>(
    operation: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    let _guard = connections_file_lock();
    operation()
}

/// Parses connections file content already read from disk. Supports both
/// the old format (a bare array of connections) and the new format (an
/// object with groups/tags). Split out from `load_connections_file` so a
/// caller that already has the file's content in hand (e.g. to compare
/// against a later read, as `connection_migrations` does) can parse it
/// without triggering a second `fs::read_to_string`.
pub fn parse_connections_file(content: &str) -> Result<ConnectionsFile, String> {
    // Try parsing as the new format first
    if let Ok(file) = serde_json::from_str::<ConnectionsFile>(content) {
        return Ok(file);
    }

    // Fall back to old format (array of connections)
    let connections: Vec<SavedConnection> = serde_json::from_str(content)
        .map_err(|_| "Failed to parse connections file".to_string())?;

    Ok(ConnectionsFile {
        groups: Vec::new(),
        connections,
        tags: Vec::new(),
        credential_profiles: Vec::new(),
    })
}

/// Load connections file (raw, no keychain reads).
/// Supports both old format (array of connections) and new format (with groups).
/// Use `load_connections` or `load_connections_with_passwords` when passwords are needed.
pub fn load_connections_file(path: &Path) -> Result<ConnectionsFile, String> {
    let _guard = connections_file_lock();
    read_connections_file(path)
}

/// Reads `connections.json` without acquiring [`CONNECTIONS_FILE_LOCK`].
/// Call only while the lock is already held (for example inside
/// [`with_connections_file_exclusive`]).
pub(crate) fn read_connections_file(path: &Path) -> Result<ConnectionsFile, String> {
    if !path.exists() {
        return Ok(ConnectionsFile::default());
    }
    let content = fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_connections_file(&content)
}

/// Load connections list (raw, no keychain reads) — for listing UI.
pub fn load_connections(path: &Path) -> Result<Vec<SavedConnection>, String> {
    let file = load_connections_file(path)?;
    Ok(file.connections)
}

pub fn save_connections_file(path: &Path, file: &ConnectionsFile) -> Result<(), String> {
    let _guard = connections_file_lock();
    write_connections_file(path, file)
}

/// Writes `connections.json` without acquiring [`CONNECTIONS_FILE_LOCK`].
/// Call only while the lock is already held.
pub(crate) fn write_connections_file(path: &Path, file: &ConnectionsFile) -> Result<(), String> {
    write_connections_file_with_policy(path, file, allow_plaintext_secrets())
}

fn write_connections_file_with_policy(
    path: &Path,
    file: &ConnectionsFile,
    allow_plaintext: bool,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    // Create a copy to sanitize passwords before saving to JSON
    let mut connections_to_save = Vec::new();
    for conn in &file.connections {
        let mut c = conn.clone();
        c.params.normalize_saved_approval();
        for key in &c.plugin_secret_keys {
            c.params.extra.remove(key);
        }
        if c.params.save_in_keychain.unwrap_or(false) || c.params.credential_profile_id.is_some() {
            // Passwords live in the keychain (connection or shared profile), not JSON.
            c.params.password = None;
            if c.params.save_in_keychain.unwrap_or(false) {
                c.params.ssh_password = None;
                c.params.ssh_key_passphrase = None;
                c.params.connection_uri = None;
                c.params.socks5_proxy_password = None;
            }
        }
        if !allow_plaintext && has_non_empty_plaintext_secret(&c.params) {
            return Err(plaintext_secrets_disabled_error());
        }
        connections_to_save.push(c);
    }

    let to_save = ConnectionsFile {
        groups: file.groups.clone(),
        connections: connections_to_save,
        tags: file.tags.clone(),
        credential_profiles: file.credential_profiles.clone(),
    };

    let mut json = serde_json::to_value(&to_save).map_err(|e| e.to_string())?;
    preserve_unknown_fields(path, &mut json);
    let json = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?;
    atomic_private_write(path, json.as_bytes())
}

/// Writes `contents` so that, on Unix, the file is readable and writable only
/// by the current user (`0o600`). An existing file is tightened to that mode
/// as well. Other platforms fall back to a normal write.
pub fn write_private_file(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        // `mode` only applies when the file is created, so tighten an existing
        // file before the new contents land in it.
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| e.to_string())?;
        file.write_all(contents.as_ref()).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents).map_err(|e| e.to_string())
    }
}

/// Keeps connection secrets out of the config file after a successful keychain
/// write. Plaintext fallback is disabled unless `DATABOBR_ALLOW_PLAINTEXT_SECRETS=1`
/// is explicitly set; prefer [`try_apply_secret_persistence`] so failures abort
/// cleanly.
pub fn apply_secret_persistence(params: &mut ConnectionParams, keychain_stored: bool) {
    if params.credential_profile_id.is_some() {
        params.password = None;
    }
    if !params.save_in_keychain.unwrap_or(false) {
        return;
    }
    if keychain_stored {
        params.password = None;
        params.ssh_password = None;
        params.ssh_key_passphrase = None;
        params.socks5_proxy_password = None;
    } else if allow_plaintext_secrets() {
        params.save_in_keychain = Some(false);
    }
}

/// Fail-closed credential persistence gate for `ConnectionParams`.
///
/// Strips secrets once stored in the secret store. When `save_in_keychain` is
/// disabled while non-empty secrets are present, or when `keychain_stored` is
/// `false`, fails closed with a clear error advising `TABULARIS_SECRET_STORE=file`
/// unless `DATABOBR_ALLOW_PLAINTEXT_SECRETS=1` is set and `save_in_keychain` was
/// disabled.
pub fn try_apply_secret_persistence(
    params: &mut ConnectionParams,
    keychain_stored: bool,
) -> Result<(), String> {
    try_apply_secret_persistence_with_policy(params, keychain_stored, allow_plaintext_secrets())
}

fn try_apply_secret_persistence_with_policy(
    params: &mut ConnectionParams,
    keychain_stored: bool,
    allow_plaintext: bool,
) -> Result<(), String> {
    if params.credential_profile_id.is_some() {
        params.password = None;
    }
    if !params.save_in_keychain.unwrap_or(false) {
        if !allow_plaintext && has_non_empty_plaintext_secret(params) {
            return Err(plaintext_secrets_disabled_error());
        }
        return Ok(());
    }
    if keychain_stored {
        params.password = None;
        params.ssh_password = None;
        params.ssh_key_passphrase = None;
        params.socks5_proxy_password = None;
        Ok(())
    } else {
        Err(secret_store_unavailable_error(None))
    }
}

/// Fields of `raw` the current binary's structs do not know: anything present
/// on disk but absent from the round-trip of the typed parse, which is exactly
/// what a save would have dropped. Aliases resolve to their renamed spelling
/// during the round-trip, so they never register as unknown.
fn unknown_fields<'a>(
    raw: &'a Map<String, Value>,
    roundtripped: &Value,
    aliases: &[&str],
) -> Vec<(&'a str, &'a Value)> {
    let Some(known) = roundtripped.as_object() else {
        return Vec::new();
    };
    raw.iter()
        .filter(|(key, _)| !known.contains_key(key.as_str()) && !aliases.contains(&key.as_str()))
        .map(|(key, value)| (key.as_str(), value))
        .collect()
}

/// Copies fields the current binary's structs do not know from the previous
/// on-disk content into the value about to be written, so a save no longer
/// silently drops them (#668: the GUI and an older `--mcp` binary are
/// independent writers of the same file). Matching is by connection id and
/// covers the top level, each connection, and each connection's params. Known
/// fields keep their in-memory value: something this save deliberately
/// dropped (an optional cleared, a connection deleted) is not resurrected.
/// The previous content is re-read here, not passed in, so whichever process
/// wrote last still wins for the fields it knows.
fn preserve_unknown_fields(path: &Path, next: &mut Value) {
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    let Ok(prev_raw) = serde_json::from_str::<Value>(&content) else {
        return;
    };
    let Ok(prev_typed) = parse_connections_file(&content) else {
        return;
    };
    let Ok(prev_roundtrip) = serde_json::to_value(&prev_typed) else {
        return;
    };

    // Connections to compare against: the new format stores them under
    // "connections", the old format is the bare array itself. The round-trip
    // of a typed parse is always the new format.
    let prev_conns_raw: &[Value] = match &prev_raw {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("connections")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        _ => &[],
    };
    let prev_rt_conns: &[Value] = prev_roundtrip
        .get("connections")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let raw_conn_by_id: HashMap<&str, &Value> = prev_conns_raw
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(|id| (id, c)))
        .collect();
    let rt_conn_by_id: HashMap<&str, &Value> = prev_rt_conns
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(|id| (id, c)))
        .collect();

    let Some(next_root) = next.as_object_mut() else {
        return;
    };

    if let Value::Object(prev_root) = &prev_raw {
        for (key, val) in unknown_fields(prev_root, &prev_roundtrip, &[]) {
            if !next_root.contains_key(key) {
                next_root.insert(key.to_string(), val.clone());
            }
        }
    }

    let Some(next_conns) = next_root
        .get_mut("connections")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for conn in next_conns.iter_mut() {
        let Some(obj) = conn.as_object_mut() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        let (Some(raw_conn), Some(rt_conn)) = (raw_conn_by_id.get(id), rt_conn_by_id.get(id))
        else {
            continue;
        };
        let Some(raw_conn) = raw_conn.as_object() else {
            continue;
        };
        for (key, val) in unknown_fields(raw_conn, rt_conn, &[]) {
            if !obj.contains_key(key) {
                obj.insert(key.to_string(), val.clone());
            }
        }
        if let (Some(raw_params), Some(next_params), Some(rt_params)) = (
            raw_conn.get("params").and_then(Value::as_object),
            obj.get_mut("params").and_then(Value::as_object_mut),
            rt_conn.get("params"),
        ) {
            for (key, val) in unknown_fields(
                raw_params,
                rt_params,
                &["connectionUri", "connectionUriInKeychain"],
            ) {
                if !next_params.contains_key(key) {
                    next_params.insert(key.to_string(), val.clone());
                }
            }
        }
    }
}

/// Legacy function for backward compatibility - saves using new format
pub fn save_connections(path: &Path, connections: &[SavedConnection]) -> Result<(), String> {
    // Load existing groups if any
    let existing = load_connections_file(path).unwrap_or_default();
    let file = ConnectionsFile {
        groups: existing.groups,
        connections: connections.to_vec(),
        tags: existing.tags,
        credential_profiles: existing.credential_profiles,
    };
    save_connections_file(path, &file)
}

pub fn load_groups(path: &Path) -> Result<Vec<ConnectionGroup>, String> {
    let file = load_connections_file(path)?;
    Ok(file.groups)
}

pub fn save_groups(path: &Path, groups: &[ConnectionGroup]) -> Result<(), String> {
    let mut file = load_connections_file(path).unwrap_or_default();
    file.groups = groups.to_vec();
    save_connections_file(path, &file)
}

/// Replace the connection snapshot only after the complete private file has
/// reached disk. A failed write must leave the previous snapshot readable.
fn atomic_private_write(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(contents).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

#[cfg(test)]
#[path = "persistence_atomic_tests.rs"]
mod tests;

#[cfg(test)]
mod fail_closed_tests {
    use super::*;

    fn conn_with_secrets(save_in_keychain: Option<bool>) -> SavedConnection {
        SavedConnection {
            id: "conn-fc".to_string(),
            name: "fc".to_string(),
            params: ConnectionParams {
                driver: "postgres".to_string(),
                password: Some("db-secret".to_string()),
                ssh_password: Some("ssh-secret".to_string()),
                save_in_keychain,
                ..ConnectionParams::default()
            },
            plugin_secret_keys: Vec::new(),
            group_id: None,
            sort_order: None,
            detect_json_in_text_columns: None,
            appearance: None,
            tag_ids: None,
            environment: None,
            managed: false,
        }
    }

    #[test]
    fn allow_plaintext_secrets_requires_exact_one() {
        assert!(!allow_plaintext_secrets_by(None));
        for disabled in ["", "0", "false", "no", "true", "yes"] {
            assert!(!allow_plaintext_secrets_by(Some(disabled)), "{disabled:?}");
        }
        assert!(allow_plaintext_secrets_by(Some("1")));
        assert!(allow_plaintext_secrets_by(Some(" 1 ")));
    }

    #[test]
    fn write_connections_file_rejects_plaintext_secrets_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        for flag in [Some(false), None] {
            let file = ConnectionsFile {
                connections: vec![conn_with_secrets(flag)],
                ..ConnectionsFile::default()
            };
            let err = write_connections_file_with_policy(&path, &file, false).unwrap_err();
            assert!(err.contains("TABULARIS_SECRET_STORE=file"));
            assert!(err.contains("secrets.enc.json"));
            assert!(!path.exists());
        }
    }

    #[test]
    fn write_connections_file_allows_empty_secrets_or_keychain_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");

        let keychain_file = ConnectionsFile {
            connections: vec![conn_with_secrets(Some(true))],
            ..ConnectionsFile::default()
        };
        write_connections_file_with_policy(&path, &keychain_file, false).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("db-secret"));
        assert!(!disk.contains("ssh-secret"));

        let mut no_secret = conn_with_secrets(Some(false));
        no_secret.params.password = None;
        no_secret.params.ssh_password = Some(String::new());
        let empty_file = ConnectionsFile {
            connections: vec![no_secret],
            ..ConnectionsFile::default()
        };
        write_connections_file_with_policy(&path, &empty_file, false).unwrap();
    }

    #[test]
    fn write_connections_file_allows_plaintext_only_when_opted_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let file = ConnectionsFile {
            connections: vec![conn_with_secrets(Some(false))],
            ..ConnectionsFile::default()
        };
        write_connections_file_with_policy(&path, &file, true).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(disk.contains("db-secret"));
        assert!(disk.contains("ssh-secret"));
    }

    #[test]
    fn try_apply_secret_persistence_fails_closed_on_missing_or_failed_store() {
        let mut params = conn_with_secrets(Some(true)).params;
        let err = try_apply_secret_persistence_with_policy(&mut params, false, false).unwrap_err();
        assert!(err.contains("TABULARIS_SECRET_STORE=file"));
        assert_eq!(params.save_in_keychain, Some(true));

        let mut disabled_params = conn_with_secrets(Some(false)).params;
        let err = try_apply_secret_persistence_with_policy(&mut disabled_params, false, false)
            .unwrap_err();
        assert!(err.contains("TABULARIS_SECRET_STORE=file"));
    }
}
