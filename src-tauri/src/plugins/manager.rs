use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::PluginConfig;
use crate::drivers::driver_trait::{
    ConnectionFieldOverrides, DriverCapabilities, ExplainParserManifestEntry, PluginManifest,
    PluginSettingDefinition,
};
use crate::models::DataTypeInfo;
use crate::plugins::driver::RpcDriver;

/// Errors that occurred during startup plugin loading, to be fetched by the frontend.
static STARTUP_ERRORS: Lazy<Mutex<Vec<PluginLoadError>>> = Lazy::new(|| Mutex::new(Vec::new()));

/// Cap on `STARTUP_ERRORS`'s length. The GUI process drains it via
/// `get_plugin_startup_errors`, but the standalone MCP subprocess reruns
/// plugin loading on every registry-miss rescan (issue #783) and never
/// drains it — a plugin that can't load there (missing executable,
/// `min_runtime_version` too high) would otherwise get a new entry pushed on
/// every miss for the life of the subprocess.
pub(crate) const MAX_STARTUP_ERRORS: usize = 50;

/// Pushes `error` onto `errors`, evicting the oldest entry first once
/// `MAX_STARTUP_ERRORS` is reached, so a long-running process that never
/// drains the vec can't grow it without bound.
pub(crate) fn push_startup_error(errors: &mut Vec<PluginLoadError>, error: PluginLoadError) {
    if errors.len() >= MAX_STARTUP_ERRORS {
        errors.remove(0);
    }
    errors.push(error);
}

#[derive(Serialize, Clone)]
pub struct PluginLoadError {
    pub plugin_id: String,
    pub error: String,
}

pub fn get_plugin_startup_errors() -> Vec<PluginLoadError> {
    crate::application::plugins::get_plugin_startup_errors()
}

pub fn take_plugin_startup_errors() -> Vec<PluginLoadError> {
    let mut guard = STARTUP_ERRORS.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *guard)
}

#[derive(Serialize, Deserialize)]
pub struct ConfigManifest {
    /// Legacy field; the canonical schema uses `name` as the identity/slug.
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    /// The registry guarantees `version` in the manifest (`.tabularium`).
    pub version: String,
    pub description: String,
    /// First Tabularis release this plugin can run on, if it declares one.
    #[serde(default)]
    pub min_runtime_version: Option<String>,
    #[serde(default)]
    pub default_port: Option<u16>,
    #[serde(default)]
    pub capabilities: DriverCapabilities,
    #[serde(default)]
    pub data_types: Vec<DataTypeInfo>,
    /// Opt in to the get_connection_metadata RPC. Omitted by existing plugins.
    #[serde(default)]
    pub connection_metadata: bool,
    /// Absent for UI-only plugins that ship no driver executable.
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub default_username: Option<String>,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub icon: String,
    /// Registry manifest `engine` — surfaced so the connection catalogue can
    /// group locally-installed plugins.
    #[serde(default)]
    pub engine: Option<String>,
    /// Registry manifest `paradigms`, primary first.
    #[serde(default)]
    pub paradigms: Vec<String>,
    #[serde(default)]
    pub interpreter: Option<String>,
    #[serde(default)]
    pub settings: Vec<PluginSettingDefinition>,
    #[serde(default)]
    pub ui_extensions: Option<Vec<crate::drivers::driver_trait::UIExtensionEntry>>,
    #[serde(default)]
    pub explain_parsers: Option<Vec<ExplainParserManifestEntry>>,
    pub connection_fields: Option<ConnectionFieldOverrides>,
    /// Static type mappings for `map_inferred_type`. Keys are generic inferred
    /// types (e.g. `"DATETIME"`), values are driver-specific types (e.g. `"TIMESTAMP"`).
    #[serde(default)]
    pub type_mappings: HashMap<String, String>,
}

/// Driver ids owned by the built-in drivers. A plugin manifest claiming one
/// of these is always routed through `load_plugin_from_dir`'s explicit
/// refusal (never silently skipped by the registered-plugin fast path below)
/// so the collision is still surfaced as a logged `PluginLoadError`, not
/// swallowed because the built-in of the same id is already registered.
const BUILTIN_DRIVER_IDS: [&str; 2] = ["mysql", "sqlite"];

/// Re-scans installed plugins against the latest on-disk config and registers
/// any that are missing from the driver registry. Idempotent — plugins
/// already registered are skipped by `load_plugins_with_configs`, so this can
/// be called repeatedly without spawning duplicate driver processes.
///
/// Lets the standalone MCP subprocess self-heal a stale registry (issue
/// #783): unlike the GUI, which hot-registers a plugin the moment it's
/// installed/enabled via the Tauri command handling that action, the
/// subprocess has no way to observe plugin changes made in the other
/// process. Callers retry a registry lookup after this returns.
pub async fn reload_plugins_from_disk_config() {
    let app_config = crate::config::load_config_from_disk();
    let plugin_configs = app_config.plugins.unwrap_or_default();
    let enabled_ids = app_config.active_external_drivers;
    load_plugins_with_configs(plugin_configs, enabled_ids.as_deref()).await;
}

/// Variant of [`load_plugins`] that takes plugin configs directly. Used by the
/// standalone `--mcp` subprocess which has no Tauri `AppHandle` but needs to
/// register the same drivers so MCP tools can reach plugin-driven connections.
pub async fn load_plugins_with_configs(
    plugin_configs: HashMap<String, PluginConfig>,
    enabled_ids: Option<&[String]>,
) {
    // Migrate before resolving the shared directory so both the GUI and the
    // standalone MCP process discover plugins installed by older builds.
    crate::plugins::installer::migrate_legacy_plugins_dir();

    if let Err(e) = crate::plugins::installer::get_plugins_dir() {
        log::warn!("Could not prepare default plugins directory: {}", e);
    }

    let roots = crate::paths::get_plugin_search_roots();
    load_plugins_from_roots(&roots, plugin_configs, enabled_ids).await;
}

/// Load external drivers from a runtime-provided directory. When called with
/// the default system plugins root, also searches portable read-only roots
/// (`<exe_dir>/plugins/drivers/` and `<DATABOBR_DATA_DIR>/plugins/`).
///
/// Startup adapters resolve paths; plugin discovery and registration remain
/// platform-neutral and can therefore run without a Tauri `AppHandle`.
pub async fn load_plugins_from_dir(
    plugins_dir: &Path,
    plugin_configs: HashMap<String, PluginConfig>,
    enabled_ids: Option<&[String]>,
) {
    let roots = if plugins_dir == crate::paths::get_plugins_dir() {
        crate::paths::get_plugin_search_roots()
    } else {
        vec![plugins_dir.to_path_buf()]
    };
    load_plugins_from_roots(&roots, plugin_configs, enabled_ids).await;
}

/// Load external drivers across `roots` in precedence order.
pub async fn load_plugins_from_roots(
    roots: &[PathBuf],
    plugin_configs: HashMap<String, PluginConfig>,
    enabled_ids: Option<&[String]>,
) {
    let entries = match super::layout::driver_directories_in_roots(roots) {
        Ok(e) => e,
        Err(e) => {
            log::error!("Failed to read plugins directories: {}", e);
            return;
        }
    };

    for path in entries {
        if let Some(enabled) = enabled_ids {
            if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                if !enabled.iter().any(|id| id == dir_name) {
                    log::info!("Skipping disabled plugin: {}", dir_name);
                    continue;
                }
            }
        }

        // Skip plugins already registered (driver or UI-only manifest) so a
        // rescan — e.g. `reload_plugins_from_disk_config`'s lazy reload on a
        // registry miss — doesn't spawn a duplicate driver process for a
        // plugin it already loaded. Built-in ids are excluded: they are
        // always "already registered", so skipping them here would silently
        // swallow a plugin that claims one instead of routing it through
        // `load_plugin_from_dir`'s explicit collision refusal below.
        if let Ok(config) = crate::plugins::installer::read_manifest::<ConfigManifest>(&path) {
            let plugin_id = config.id.unwrap_or(config.name);
            let already_registered = crate::drivers::registry::is_registered(&plugin_id).await;
            if should_skip_rescan(&plugin_id, already_registered) {
                continue;
            }
        }

        let plugin_config = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|dir_name| plugin_configs.get(dir_name));

        let interpreter_override = plugin_config.and_then(|c| c.interpreter.clone());
        let settings = plugin_config
            .map(|c| c.settings.clone())
            .unwrap_or_default();

        if let Err(e) = load_plugin_from_dir(&path, interpreter_override, settings).await {
            log::error!("Failed to load plugin {:?}: {}", path, e);
            let plugin_id = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            if let Ok(mut guard) = STARTUP_ERRORS.lock() {
                push_startup_error(
                    &mut guard,
                    PluginLoadError {
                        plugin_id,
                        error: e,
                    },
                );
            }
        }
    }
}

/// Whether `load_plugins_with_configs`'s rescan should skip loading a plugin
/// directory outright, given whether `plugin_id` is already registered.
/// Never skips a built-in id (issue #783 follow-up): those are always
/// "already registered" by the time any plugin is scanned, so skipping them
/// here would silently swallow a plugin that claims one instead of letting
/// `load_plugin_from_dir` refuse it explicitly and log a `PluginLoadError`.
pub(crate) fn should_skip_rescan(plugin_id: &str, already_registered: bool) -> bool {
    already_registered && !BUILTIN_DRIVER_IDS.contains(&plugin_id)
}

pub async fn load_plugin_from_dir(
    path: &Path,
    interpreter_override: Option<String>,
    settings: HashMap<String, serde_json::Value>,
) -> Result<(), String> {
    let config: ConfigManifest = crate::plugins::installer::read_manifest(path)?;

    // Refuse plugins that claim a built-in driver id. Registration is a plain
    // insert keyed by id, so otherwise a plugin with id "mysql"/"postgres"/
    // "sqlite" would shadow the built-in driver and receive existing
    // connections' resolved credentials.
    let plugin_id = config.id.clone().unwrap_or_else(|| config.name.clone());
    if BUILTIN_DRIVER_IDS.contains(&plugin_id.as_str()) {
        return Err(format!(
            "Plugin id '{}' collides with a built-in driver and was refused",
            plugin_id
        ));
    }

    // Refuse plugins that need host features this build does not have, so the
    // user sees one clear message instead of a runtime failure later.
    // Development builds load them anyway and queue a warning toast.
    crate::plugins::runtime_version::enforce_min_runtime_version(
        &plugin_id,
        config.min_runtime_version.as_deref(),
    )?;

    let manifest = PluginManifest {
        id: plugin_id,
        name: config.name,
        version: config.version,
        description: config.description,
        default_port: config.default_port,
        capabilities: config.capabilities,
        is_builtin: false,
        engine: config.engine,
        paradigms: config.paradigms,
        default_username: config.default_username.unwrap_or_default(),
        color: config.color,
        icon: config.icon,
        settings: config.settings,
        ui_extensions: config.ui_extensions,
        explain_parsers: config.explain_parsers,
        connection_fields: config.connection_fields,
        type_mappings: config.type_mappings,
        // External plugins are not deprecated in favour of another plugin;
        // `deprecated` is a built-in-only concept stamped at registration.
        deprecated: None,
    };

    // UI-only plugins (no executable) register only their manifest.
    let executable = match config.executable {
        Some(ref e) => e.clone(),
        None => {
            log::info!(
                "Plugin '{}' has no executable — loaded as UI-only plugin",
                manifest.id
            );
            crate::drivers::registry::register_manifest(manifest).await;
            return Ok(());
        }
    };

    let mut exec_path = path.join(&executable);
    if !exec_path.exists() {
        // On Windows, try appending .exe if the manifest omits it
        if cfg!(windows) {
            let with_exe = path.join(format!("{}.exe", executable));
            if with_exe.exists() {
                exec_path = with_exe;
            } else {
                return Err(format!("Plugin executable not found: {:?}", exec_path));
            }
        } else {
            return Err(format!("Plugin executable not found: {:?}", exec_path));
        }
    }

    let interpreter = interpreter_override.or(config.interpreter).or_else(|| {
        if exec_path.extension().map(|e| e == "py").unwrap_or(false) {
            #[cfg(windows)]
            {
                Some("python".to_string())
            }
            #[cfg(not(windows))]
            {
                Some("python3".to_string())
            }
        } else {
            None
        }
    });

    verify_plugin_executable_sha256(&manifest.id, &exec_path)?;

    let driver = RpcDriver::new(
        manifest,
        exec_path,
        interpreter,
        config.data_types,
        settings,
    )
    .await?
    .with_connection_metadata(config.connection_metadata);
    crate::drivers::registry::register_driver(driver).await;
    Ok(())
}

pub(crate) const PLUGIN_SHA256_MANIFEST_ENV: &str = "DATABOBR_PLUGIN_SHA256_MANIFEST";
pub(crate) const REQUIRE_PLUGIN_HASH_ENV: &str = "DATABOBR_REQUIRE_PLUGIN_HASH";
pub(crate) const DEFAULT_SHA256_MANIFEST_FILE: &str = "plugins-sha256.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginHashPolicy {
    pub(crate) manifest_path: Option<PathBuf>,
    pub(crate) manifest_explicitly_configured: bool,
    pub(crate) require_hash: bool,
}

fn is_truthy_env(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map_or(false, |v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub(crate) fn resolve_plugin_hash_policy(
    manifest_env: Option<&str>,
    require_hash_env: Option<&str>,
    default_manifest_path: Option<PathBuf>,
) -> PluginHashPolicy {
    let require_hash = is_truthy_env(require_hash_env);
    if let Some(raw) = manifest_env.map(str::trim).filter(|s| !s.is_empty()) {
        PluginHashPolicy {
            manifest_path: Some(PathBuf::from(raw)),
            manifest_explicitly_configured: true,
            require_hash,
        }
    } else {
        PluginHashPolicy {
            manifest_path: default_manifest_path,
            manifest_explicitly_configured: false,
            require_hash,
        }
    }
}

pub(crate) fn compute_file_sha256_hex(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("Failed to open plugin executable {:?} for hashing: {}", path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read plugin executable {:?} for hashing: {}", path, e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn verify_plugin_executable_sha256_with_policy(
    plugin_id: &str,
    exec_path: &Path,
    policy: &PluginHashPolicy,
) -> Result<(), String> {
    let manifest_path = match policy.manifest_path.as_deref() {
        Some(path) if path.is_file() => path,
        Some(path) if policy.require_hash || policy.manifest_explicitly_configured => {
            return Err(format!(
                "Plugin SHA-256 manifest not found at {:?} for plugin '{}'",
                path, plugin_id
            ));
        }
        Some(_) => return Ok(()),
        None if policy.require_hash => {
            return Err(format!(
                "Plugin '{}' blocked: {}=1 is set but no SHA-256 manifest path is available",
                plugin_id, REQUIRE_PLUGIN_HASH_ENV
            ));
        }
        None => return Ok(()),
    };

    let raw_manifest = std::fs::read_to_string(manifest_path).map_err(|e| {
        format!(
            "Failed to read plugin SHA-256 manifest {:?}: {}",
            manifest_path, e
        )
    })?;
    let hashes: HashMap<String, String> = serde_json::from_str(&raw_manifest).map_err(|e| {
        format!(
            "Failed to parse plugin SHA-256 manifest {:?}: {}",
            manifest_path, e
        )
    })?;

    let exec_filename = exec_path.file_name().and_then(|n| n.to_str());
    let expected = hashes
        .get(plugin_id)
        .or_else(|| exec_filename.and_then(|name| hashes.get(name)))
        .ok_or_else(|| {
            format!(
                "Plugin '{}' executable {:?} has no SHA-256 entry in {:?}",
                plugin_id, exec_path, manifest_path
            )
        })?;

    let actual = compute_file_sha256_hex(exec_path)?;
    let expected_normalized = expected.trim().to_ascii_lowercase();
    if actual != expected_normalized {
        return Err(format!(
            "SHA-256 mismatch for plugin '{}' ({:?}): expected {}, got {}",
            plugin_id, exec_path, expected_normalized, actual
        ));
    }

    log::info!(
        "Plugin '{}' executable SHA-256 verified ({})",
        plugin_id,
        actual
    );
    Ok(())
}

pub(crate) fn verify_plugin_executable_sha256(
    plugin_id: &str,
    exec_path: &Path,
) -> Result<(), String> {
    let manifest_env = std::env::var_os(PLUGIN_SHA256_MANIFEST_ENV)
        .map(|v| v.to_string_lossy().into_owned());
    let require_env = std::env::var_os(REQUIRE_PLUGIN_HASH_ENV)
        .map(|v| v.to_string_lossy().into_owned());
    let default_manifest =
        crate::paths::get_exe_plugins_dir().map(|dir| dir.join(DEFAULT_SHA256_MANIFEST_FILE));
    let policy = resolve_plugin_hash_policy(
        manifest_env.as_deref(),
        require_env.as_deref(),
        default_manifest,
    );
    verify_plugin_executable_sha256_with_policy(plugin_id, exec_path, &policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sample_exec(dir: &Path, filename: &str, bytes: &[u8]) -> (PathBuf, String) {
        let exec_path = dir.join(filename);
        std::fs::write(&exec_path, bytes).unwrap();
        let hash = compute_file_sha256_hex(&exec_path).unwrap();
        (exec_path, hash)
    }

    #[test]
    fn sha256_verification_passes_when_matched_by_plugin_id_or_filename() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, actual_hash) =
            write_sample_exec(temp.path(), "postgres-driver.exe", b"binary-payload");

        let by_id_manifest = temp.path().join("by-id.json");
        std::fs::write(
            &by_id_manifest,
            serde_json::json!({ "postgres": actual_hash }).to_string(),
        )
        .unwrap();
        let policy_by_id = resolve_plugin_hash_policy(
            Some(by_id_manifest.to_str().unwrap()),
            Some("1"),
            None,
        );
        assert!(verify_plugin_executable_sha256_with_policy(
            "postgres",
            &exec_path,
            &policy_by_id
        )
        .is_ok());

        let by_filename_manifest = temp.path().join("by-filename.json");
        std::fs::write(
            &by_filename_manifest,
            serde_json::json!({ "postgres-driver.exe": actual_hash.to_ascii_uppercase() }).to_string(),
        )
        .unwrap();
        let policy_by_filename =
            resolve_plugin_hash_policy(None, None, Some(by_filename_manifest));
        assert!(verify_plugin_executable_sha256_with_policy(
            "postgres",
            &exec_path,
            &policy_by_filename
        )
        .is_ok());
    }

    #[test]
    fn sha256_verification_fails_on_hash_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, _) = write_sample_exec(temp.path(), "driver.exe", b"real-binary");
        let manifest_path = temp.path().join("plugins-sha256.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({ "postgres": "0".repeat(64) }).to_string(),
        )
        .unwrap();

        let policy = resolve_plugin_hash_policy(None, None, Some(manifest_path));
        let err = verify_plugin_executable_sha256_with_policy("postgres", &exec_path, &policy)
            .expect_err("hash mismatch must fail closed");
        assert!(err.contains("SHA-256 mismatch"));
    }

    #[test]
    fn sha256_verification_fails_when_required_and_manifest_missing() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, _) = write_sample_exec(temp.path(), "driver.exe", b"binary");
        let missing_manifest = temp.path().join("does-not-exist.json");

        let policy_with_missing_default =
            resolve_plugin_hash_policy(None, Some("1"), Some(missing_manifest));
        let err = verify_plugin_executable_sha256_with_policy(
            "postgres",
            &exec_path,
            &policy_with_missing_default,
        )
        .expect_err("missing manifest when required must fail closed");
        assert!(err.contains("manifest not found"));

        let policy_without_path = resolve_plugin_hash_policy(None, Some("1"), None);
        let err = verify_plugin_executable_sha256_with_policy(
            "postgres",
            &exec_path,
            &policy_without_path,
        )
        .expect_err("missing manifest path when required must fail closed");
        assert!(err.contains(REQUIRE_PLUGIN_HASH_ENV));
    }

    #[test]
    fn sha256_verification_fails_when_plugin_missing_from_present_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, _) = write_sample_exec(temp.path(), "unknown-driver.exe", b"binary");
        let manifest_path = temp.path().join("plugins-sha256.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({ "other-plugin": "a".repeat(64) }).to_string(),
        )
        .unwrap();

        let policy = resolve_plugin_hash_policy(None, None, Some(manifest_path));
        let err = verify_plugin_executable_sha256_with_policy("unknown", &exec_path, &policy)
            .expect_err("unlisted executable must fail closed when manifest is present");
        assert!(err.contains("no SHA-256 entry"));
    }

    #[test]
    fn sha256_verification_skips_when_optional_and_default_manifest_absent() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, _) = write_sample_exec(temp.path(), "driver.exe", b"binary");
        let missing_default = temp.path().join("plugins-sha256.json");

        let policy = resolve_plugin_hash_policy(None, None, Some(missing_default));
        assert!(
            verify_plugin_executable_sha256_with_policy("postgres", &exec_path, &policy).is_ok()
        );
    }

    #[test]
    fn sha256_verification_fails_when_explicit_manifest_env_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let (exec_path, _) = write_sample_exec(temp.path(), "driver.exe", b"binary");
        let missing_explicit = temp.path().join("explicit-missing.json");

        let policy =
            resolve_plugin_hash_policy(Some(missing_explicit.to_str().unwrap()), None, None);
        let err = verify_plugin_executable_sha256_with_policy("postgres", &exec_path, &policy)
            .expect_err("explicitly configured missing manifest must fail closed");
        assert!(err.contains("manifest not found"));
    }
}
