//! Kind-first discovery. Installers always write under the kind directory;
//! flat bundles remain readable for manual and historical installations.
use super::installer::{has_manifest, read_manifest};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Folder aliases are independent of the manifest kind. New kinds keep their name.
pub(crate) fn kind_directory(kind: &str) -> &str {
    match kind {
        "theme" => "themes",
        "driver" => "drivers",
        other => other,
    }
}

/// Containers must never be mistaken for removable flat package bundles.
pub(crate) fn is_kind_directory(name: &str) -> bool {
    ["theme", "driver", "ai-assistant"]
        .iter()
        .any(|kind| kind_directory(kind) == name)
}

pub(crate) fn validate_driver_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("Invalid driver package identity".into());
    }
    Ok(())
}

pub(crate) fn driver_destination(root: &Path, id: &str) -> Result<PathBuf, String> {
    validate_driver_id(id)?;
    Ok(root.join(kind_directory("driver")).join(id))
}

/// Include corrupt driver manifests so startup can report them, but never
/// attempt to activate explicitly declarative/unsupported package kinds.
pub(crate) fn driver_candidates(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for parent in [root.join(kind_directory("driver")), root.to_path_buf()] {
        let entries = match fs::read_dir(&parent) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        let mut children = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if (parent == root && is_kind_directory(&entry.file_name().to_string_lossy()))
                || entry.file_name().to_string_lossy().starts_with('.')
                || !entry.file_type().map_err(|e| e.to_string())?.is_dir()
                || !has_manifest(&path)
            {
                continue;
            }
            if read_manifest::<serde_json::Value>(&path)
                .is_err_and(|e| e == super::package_kind::KIND_ERROR)
            {
                continue;
            }
            children.push(path);
        }
        children.sort();
        paths.extend(children);
    }
    Ok(paths)
}

pub(crate) fn driver_identity(path: &Path) -> Option<String> {
    let manifest = read_manifest::<serde_json::Value>(path).ok()?;
    manifest
        .get("id")
        .and_then(serde_json::Value::as_str)
        .or_else(|| manifest.get("name").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
}

pub(crate) fn driver_directories(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut seen = HashSet::new();
    Ok(driver_candidates(root)?
        .into_iter()
        .filter(|path| {
            let id = driver_identity(path)
                .unwrap_or_else(|| path.file_name().unwrap().to_string_lossy().into_owned());
            seen.insert(id)
        })
        .collect())
}

pub(crate) fn resolve_driver(root: &Path, id: &str) -> Result<PathBuf, String> {
    validate_driver_id(id)?;
    driver_directories(root)?
        .into_iter()
        .find(|path| driver_identity(path).as_deref() == Some(id))
        .ok_or_else(|| format!("Plugin '{}' is not installed", id))
}

/// Discover driver candidate directories across multiple roots in precedence
/// order, skipping roots that do not exist without creating them.
pub(crate) fn driver_candidates_in_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for root in roots {
        paths.extend(driver_candidates(root)?);
    }
    Ok(paths)
}

/// Discover unique driver directories across multiple roots in precedence order.
/// Earlier roots (e.g. bundled `<exe_dir>/plugins/drivers/`) take precedence over
/// later roots when the same driver id appears in more than one root.
pub(crate) fn driver_directories_in_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut seen = HashSet::new();
    Ok(driver_candidates_in_roots(roots)?
        .into_iter()
        .filter(|path| {
            let id = driver_identity(path)
                .unwrap_or_else(|| path.file_name().unwrap().to_string_lossy().into_owned());
            seen.insert(id)
        })
        .collect())
}

/// Resolve a driver by `id` across multiple roots in precedence order.
#[allow(dead_code)]
pub(crate) fn resolve_driver_in_roots(roots: &[PathBuf], id: &str) -> Result<PathBuf, String> {
    validate_driver_id(id)?;
    driver_directories_in_roots(roots)?
        .into_iter()
        .find(|path| driver_identity(path).as_deref() == Some(id))
        .ok_or_else(|| format!("Plugin '{}' is not installed", id))
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;

#[cfg(test)]
mod multi_root_tests {
    use super::*;
    use serde_json::json;

    fn write_bundle(root: &Path, relative: &str, id: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(&path).unwrap();
        let manifest = json!({
            "name": id,
            "kind": "driver",
            "version": "1.0.0",
            "description": "fixture"
        });
        fs::write(path.join(".tabularium"), manifest.to_string()).unwrap();
        path
    }

    #[test]
    fn portable_roots_discover_all_and_prefer_earlier_roots() {
        let temp = tempfile::tempdir().unwrap();
        let bundled = temp.path().join("exe/plugins/drivers");
        let custom = temp.path().join("custom-data/plugins");
        let default = temp.path().join("appdata/plugins");
        let missing = temp.path().join("missing-root");

        let bundled_pg = write_bundle(&bundled, "postgres", "postgres");
        let _shadowed_pg = write_bundle(&default, "drivers/postgres", "postgres");
        let custom_mongo = write_bundle(&custom, "drivers/mongodb", "mongodb");
        let default_redis = write_bundle(&default, "drivers/redis", "redis");

        let roots = vec![bundled, missing.clone(), custom, default];
        let discovered = driver_directories_in_roots(&roots).unwrap();

        assert_eq!(discovered, vec![bundled_pg.clone(), custom_mongo.clone(), default_redis.clone()]);
        assert_eq!(resolve_driver_in_roots(&roots, "postgres").unwrap(), bundled_pg);
        assert_eq!(resolve_driver_in_roots(&roots, "mongodb").unwrap(), custom_mongo);
        assert_eq!(resolve_driver_in_roots(&roots, "redis").unwrap(), default_redis);
        assert!(resolve_driver_in_roots(&roots, "../bad").is_err());
        assert!(!missing.exists());
    }
}
