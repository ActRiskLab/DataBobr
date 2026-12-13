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
        let dir_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned);
        let manifest_config = crate::plugins::installer::read_manifest::<ConfigManifest>(&path).ok();
        let resolved_id = manifest_config
            .as_ref()
            .map(|config| config.id.clone().unwrap_or_else(|| config.name.clone()));

        if let Some(enabled) = enabled_ids {
            let effective_id = resolved_id.as_deref().or(dir_name.as_deref());
            if let Some(id) = effective_id {
                if !enabled.iter().any(|entry| entry == id) {
                    log::info!("Skipping disabled plugin: {}", id);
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
        if let Some(ref plugin_id) = resolved_id {
            let already_registered = crate::drivers::registry::is_registered(plugin_id).await;
            if should_skip_rescan(plugin_id, already_registered) {
                continue;
            }
        }

        let plugin_config = resolved_id
            .as_deref()
            .and_then(|id| plugin_configs.get(id))
            .or_else(|| dir_name.as_deref().and_then(|name| plugin_configs.get(name)));

        let interpreter_override = plugin_config.and_then(|c| c.interpreter.clone());
        let settings = plugin_config
            .map(|c| c.settings.clone())
            .unwrap_or_default();

        if let Err(e) = load_plugin_from_dir(&path, interpreter_override, settings).await {
            log::error!("Failed to load plugin {:?}: {}", path, e);
            let plugin_id = resolved_id
                .or(dir_name)
                .unwrap_or_else(|| "unknown".to_string());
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

    let policy = default_plugin_hash_policy();
    let (exec_path, interpreter) = resolve_and_verify_plugin_executable_with_policy(
        path,
        &manifest.id,
        &executable,
        interpreter_override.or(config.interpreter),
        &policy,
    )?;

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

    let expected = hashes.get(plugin_id).ok_or_else(|| {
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

pub(crate) fn default_plugin_hash_policy() -> PluginHashPolicy {
    let manifest_env = std::env::var_os(PLUGIN_SHA256_MANIFEST_ENV)
        .map(|v| v.to_string_lossy().into_owned());
    let require_env = std::env::var_os(REQUIRE_PLUGIN_HASH_ENV)
        .map(|v| v.to_string_lossy().into_owned());
    let default_manifest =
        crate::paths::get_exe_plugins_dir().map(|dir| dir.join(DEFAULT_SHA256_MANIFEST_FILE));
    resolve_plugin_hash_policy(
        manifest_env.as_deref(),
        require_env.as_deref(),
        default_manifest,
    )
}

pub(crate) fn is_sha256_policy_active(policy: &PluginHashPolicy) -> bool {
    policy.require_hash
        || policy.manifest_explicitly_configured
        || policy.manifest_path.as_deref().is_some_and(|p| p.is_file())
}

pub(crate) fn resolve_and_verify_plugin_executable_with_policy(
    plugin_dir: &Path,
    plugin_id: &str,
    executable: &str,
    configured_interpreter: Option<String>,
    policy: &PluginHashPolicy,
) -> Result<(PathBuf, Option<String>), String> {
    let mut exec_path = plugin_dir.join(executable);
    if !exec_path.exists() {
        if cfg!(windows) {
            let with_exe = plugin_dir.join(format!("{}.exe", executable));
            if with_exe.exists() {
                exec_path = with_exe;
            } else {
                return Err(format!("Plugin executable not found: {:?}", exec_path));
            }
        } else {
            return Err(format!("Plugin executable not found: {:?}", exec_path));
        }
    }

    let canon_dir = std::fs::canonicalize(plugin_dir).map_err(|e| {
        format!(
            "Failed to canonicalize plugin directory {:?}: {}",
            plugin_dir, e
        )
    })?;
    let canon_exec = std::fs::canonicalize(&exec_path).map_err(|e| {
        format!(
            "Failed to canonicalize plugin executable {:?}: {}",
            exec_path, e
        )
    })?;
    if !canon_exec.starts_with(&canon_dir) {
        return Err(format!(
            "Plugin '{}' executable {:?} escapes plugin directory {:?}",
            plugin_id, canon_exec, canon_dir
        ));
    }

    let interpreter = configured_interpreter.or_else(|| {
        if canon_exec.extension().map(|e| e == "py").unwrap_or(false) {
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

    if interpreter.is_some() && is_sha256_policy_active(policy) {
        return Err(format!(
            "Plugin '{}' cannot use an interpreter override while SHA-256 verification policy is active",
            plugin_id
        ));
    }

    verify_plugin_executable_sha256_with_policy(plugin_id, &canon_exec, policy)?;
    Ok((canon_exec, interpreter))
}

#[allow(dead_code)]
pub(crate) fn verify_plugin_executable_sha256(
    plugin_id: &str,
    exec_path: &Path,
) -> Result<(), String> {
    let policy = default_plugin_hash_policy();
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
    fn sha256_verification_matches_strictly_by_plugin_id() {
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
        let err = verify_plugin_executable_sha256_with_policy(
            "postgres",
            &exec_path,
            &policy_by_filename,
        )
        .expect_err("filename-only manifest match must be rejected to prevent id spoofing");
        assert!(err.contains("no SHA-256 entry"));
    }

    #[test]
    fn executable_path_traversal_is_blocked() {
        let temp = tempfile::tempdir().unwrap();
        let plugin_dir = temp.path().join("my-plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let (outside_exec, hash) = write_sample_exec(temp.path(), "outside.exe", b"payload");
        let _ = outside_exec;
        let manifest_path = temp.path().join("plugins-sha256.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({ "my-plugin": hash }).to_string(),
        )
        .unwrap();
        let policy = resolve_plugin_hash_policy(Some(manifest_path.to_str().unwrap()), Some("1"), None);

        let err = resolve_and_verify_plugin_executable_with_policy(
            &plugin_dir,
            "my-plugin",
            "../outside.exe",
            None,
            &policy,
        )
        .expect_err("path traversal outside plugin dir must be rejected");
        assert!(err.contains("escapes plugin directory"));
    }

    #[test]
    fn interpreter_override_is_blocked_when_sha256_policy_active() {
        let temp = tempfile::tempdir().unwrap();
        let plugin_dir = temp.path().join("py-plugin");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let (_exec_path, hash) = write_sample_exec(&plugin_dir, "driver.py", b"print('hi')");
        let manifest_path = temp.path().join("plugins-sha256.json");
        std::fs::write(
            &manifest_path,
            serde_json::json!({ "py-plugin": hash }).to_string(),
        )
        .unwrap();
        let policy = resolve_plugin_hash_policy(Some(manifest_path.to_str().unwrap()), Some("1"), None);

        let err = resolve_and_verify_plugin_executable_with_policy(
            &plugin_dir,
            "py-plugin",
            "driver.py",
            None,
            &policy,
        )
        .expect_err(".py interpreter launch must be blocked when SHA-256 policy is active");
        assert!(err.contains("interpreter override"));

        let (_bin_exec, bin_hash) = write_sample_exec(&plugin_dir, "driver.exe", b"bin");
        std::fs::write(
            &manifest_path,
            serde_json::json!({ "bin-plugin": bin_hash }).to_string(),
        )
        .unwrap();
        let err_override = resolve_and_verify_plugin_executable_with_policy(
            &plugin_dir,
            "bin-plugin",
            "driver.exe",
            Some("cmd.exe".to_string()),
            &policy,
        )
        .expect_err("explicit interpreter override must be blocked when SHA-256 policy is active");
        assert!(err_override.contains("interpreter override"));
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
