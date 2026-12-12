use crate::paths::{
    get_app_config_dir, get_app_data_dir, get_default_app_data_dir, get_plugins_dir,
    resolve_plugin_search_roots, unnested_app_dir,
};
use std::path::{Path, PathBuf};

#[test]
fn unnested_app_dir_strips_trailing_leaf_when_requested() {
    let dir = Path::new("/home/u/.local/share/tabularis/data");
    assert_eq!(
        unnested_app_dir(dir, true),
        Path::new("/home/u/.local/share/tabularis")
    );
}

#[test]
fn unnested_app_dir_keeps_path_when_not_stripping() {
    let dir = Path::new("/home/u/.local/share/tabularis");
    assert_eq!(unnested_app_dir(dir, false), dir.to_path_buf());
}

#[test]
fn unnested_app_dir_keeps_root_when_no_parent() {
    let dir = Path::new("/");
    assert_eq!(unnested_app_dir(dir, true), dir.to_path_buf());
}

#[test]
fn config_and_data_dirs_share_the_tabularis_folder_name() {
    assert_eq!(
        get_app_config_dir().file_name().and_then(|n| n.to_str()),
        Some("databobr")
    );
    assert_eq!(
        get_app_data_dir().file_name().and_then(|n| n.to_str()),
        Some("databobr")
    );
}

#[test]
fn get_plugins_dir_remains_default_app_data_plugins() {
    assert_eq!(
        get_plugins_dir(),
        get_default_app_data_dir().join("plugins")
    );
}

#[test]
fn resolve_plugin_search_roots_orders_bundled_custom_and_default() {
    let exe_dir = if cfg!(windows) {
        Path::new("C:\\Program Files\\DataBobr")
    } else {
        Path::new("/opt/databobr")
    };
    let custom_data = if cfg!(windows) {
        "D:\\DataBobrPortable"
    } else {
        "/srv/databobr-data"
    };
    let default_plugins = if cfg!(windows) {
        PathBuf::from("C:\\Users\\u\\AppData\\Roaming\\databobr\\plugins")
    } else {
        PathBuf::from("/home/u/.local/share/databobr/plugins")
    };

    let roots = resolve_plugin_search_roots(Some(exe_dir), Some(custom_data), default_plugins.clone());
    assert_eq!(
        roots,
        vec![
            exe_dir.join("plugins").join("drivers"),
            PathBuf::from(custom_data).join("plugins"),
            default_plugins,
        ]
    );
}

#[test]
fn resolve_plugin_search_roots_ignores_empty_or_relative_data_dir_and_deduplicates() {
    let exe_dir = if cfg!(windows) {
        Path::new("C:\\DataBobr")
    } else {
        Path::new("/opt/databobr")
    };
    let default_plugins = exe_dir.join("plugins").join("drivers");

    let roots = resolve_plugin_search_roots(Some(exe_dir), Some("relative/data"), default_plugins.clone());
    assert_eq!(roots, vec![default_plugins.clone()]);

    let roots_without_exe = resolve_plugin_search_roots(None, Some("   "), default_plugins.clone());
    assert_eq!(roots_without_exe, vec![default_plugins]);
}
