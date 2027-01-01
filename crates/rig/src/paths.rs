use std::fs;
use std::path::PathBuf;

use xdg::BaseDirectories;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_file: Option<PathBuf>,
    pub themes_dir: Option<PathBuf>,
    pub cache_file: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub lock_file: Option<PathBuf>,
}

#[must_use]
pub fn resolve_app_paths(explicit_config: Option<PathBuf>, distro_id: &str) -> AppPaths {
    let xdg = BaseDirectories::with_prefix("rig");
    let config_file = explicit_config.or_else(|| xdg.get_config_file("config.toml"));
    let themes_dir = xdg.get_config_home().map(|d| d.join("themes"));
    let cache_file = xdg
        .get_cache_home()
        .map(|d| d.join(format!("catalog-{distro_id}.rkyv")));
    let data_dir = xdg.get_data_home();
    let state_dir = xdg.get_state_home();
    let lock_file = xdg
        .get_runtime_file("rig.lock")
        .ok()
        .or_else(|| state_dir.as_ref().map(|d| d.join("rig.lock")));

    AppPaths {
        config_file,
        themes_dir,
        cache_file,
        data_dir,
        state_dir,
        lock_file,
    }
}

#[must_use]
pub fn detect_distro_id() -> String {
    let Ok(raw) = fs::read_to_string("/etc/os-release") else {
        return "linux".to_owned();
    };
    for line in raw.lines() {
        if let Some(id) = line.strip_prefix("ID=") {
            let trimmed = id.trim().trim_matches('"');
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    "linux".to_owned()
}
