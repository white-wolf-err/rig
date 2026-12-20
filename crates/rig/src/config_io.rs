use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use rig_core::Config;
use rig_tui::ThemeOverride;
use serde::Deserialize;
use tempfile::Builder;

const MAX_THEME_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub struct ConfigLoadOutcome {
    pub config: Config,
    pub warning: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawThemeFile {
    display_name: Option<String>,
    base: Option<String>,
    surface: Option<String>,
    bg: Option<String>,
    surface_alt: Option<String>,
    selection_bg: Option<String>,
    selection_fg: Option<String>,
    text: Option<String>,
    text_muted: Option<String>,
    accent: Option<String>,
    accent_alt: Option<String>,
    success: Option<String>,
    warning: Option<String>,
    danger: Option<String>,
    info: Option<String>,
    border: Option<String>,
    border_ui: Option<String>,
    border_focus: Option<String>,
    repo_core: Option<String>,
    repo_extra: Option<String>,
    repo_multilib: Option<String>,
    repo_aur: Option<String>,
    repo_thirdparty: Option<String>,
}

/// Loads `config.toml` if it exists; config parse errors never crash the app (Brief §9).
#[must_use]
pub fn load_config(path: Option<&Path>) -> ConfigLoadOutcome {
    let Some(path) = path else {
        return ConfigLoadOutcome {
            config: Config::default(),
            warning: None,
        };
    };

    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ConfigLoadOutcome {
                config: Config::default(),
                warning: None,
            };
        }
        Err(err) => {
            return ConfigLoadOutcome {
                config: Config::default(),
                warning: Some(format!("Config read failed ({}): {err}", path.display())),
            };
        }
    };

    match toml::from_str::<Config>(&raw) {
        Ok(mut cfg) => {
            cfg.clamp_invariants();
            ConfigLoadOutcome {
                config: cfg,
                warning: None,
            }
        }
        Err(err) => ConfigLoadOutcome {
            config: Config::default(),
            warning: Some(format!(
                "Invalid config ({}): using defaults ({err})",
                path.display()
            )),
        },
    }
}

/// Loads optional custom theme TOML files from `$XDG_CONFIG_HOME/rig/themes/*.toml`.
/// Errors never crash the app; invalid files are skipped with warnings.
#[must_use]
pub fn load_custom_themes(themes_dir: Option<&Path>) -> (Vec<ThemeOverride>, Vec<String>) {
    let Some(dir) = themes_dir else {
        return (Vec::new(), Vec::new());
    };
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), Vec::new());
        }
        Err(err) => {
            return (
                Vec::new(),
                vec![format!(
                    "Custom themes dir read failed ({}): {err}",
                    dir.display()
                )],
            );
        }
    };

    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("toml") {
            paths.push(p);
        }
    }
    paths.sort();

    let mut overrides = Vec::new();
    let mut warnings = Vec::new();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(err) => {
                warnings.push(format!("Theme stat failed ({}): {err}", path.display()));
                continue;
            }
        };
        if !meta.is_file() || meta.len() > MAX_THEME_FILE_BYTES {
            warnings.push(format!(
                "Skipped theme '{}' (not a regular file <= 64 KiB)",
                path.display()
            ));
            continue;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                warnings.push(format!("Theme read failed ({}): {err}", path.display()));
                continue;
            }
        };
        match toml::from_str::<RawThemeFile>(&raw) {
            Ok(t) => overrides.push(ThemeOverride {
                id: stem.to_owned(),
                display_name: t.display_name,
                base: t.base,
                surface: t.surface,
                bg: t.bg,
                surface_alt: t.surface_alt,
                selection_bg: t.selection_bg,
                selection_fg: t.selection_fg,
                text: t.text,
                text_muted: t.text_muted,
                accent: t.accent,
                accent_alt: t.accent_alt,
                success: t.success,
                warning: t.warning,
                danger: t.danger,
                info: t.info,
                border: t.border,
                border_ui: t.border_ui,
                border_focus: t.border_focus,
                repo_core: t.repo_core,
                repo_extra: t.repo_extra,
                repo_multilib: t.repo_multilib,
                repo_aur: t.repo_aur,
                repo_thirdparty: t.repo_thirdparty,
            }),
            Err(err) => warnings.push(format!("Invalid theme '{}': {err}", path.display())),
        }
    }
    (overrides, warnings)
}

/// Atomically persists `[general].theme` in `config.toml` while preserving unrelated settings/comments.
pub fn save_theme_preference(path: &Path, theme_id: &str) -> Result<(), String> {
    if theme_id.trim().is_empty() {
        return Err("theme id must not be empty".to_owned());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|err| format!("failed to create config dir '{}': {err}", parent.display()))?;

    let existing = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(format!("failed to read config '{}': {err}", path.display()));
        }
    };

    let updated = upsert_general_theme(&existing, theme_id);
    // Validate the generated TOML parses cleanly before replacing the user's file.
    toml::from_str::<Config>(&updated)
        .map_err(|err| format!("refusing to write invalid config TOML: {err}"))?;

    let mut tmp = Builder::new()
        .prefix(".config.toml.tmp.")
        .tempfile_in(parent)
        .map_err(|err| format!("failed to create temp config file: {err}"))?;
    tmp.write_all(updated.as_bytes())
        .map_err(|err| format!("failed to write temp config file: {err}"))?;
    tmp.as_file()
        .sync_all()
        .map_err(|err| format!("failed to sync temp config file: {err}"))?;
    tmp.persist(path).map_err(|err| {
        format!(
            "failed to replace config '{}': {}",
            path.display(),
            err.error
        )
    })?;
    if let Ok(dir_file) = File::open(parent) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

fn upsert_general_theme(raw: &str, theme_id: &str) -> String {
    let escaped = theme_id.replace('\\', "\\\\").replace('"', "\\\"");
    let new_line = format!("theme = \"{escaped}\"");
    if raw.trim().is_empty() {
        return format!("[general]\n{new_line}\n");
    }

    let mut lines: Vec<String> = raw.lines().map(ToOwned::to_owned).collect();
    let mut section_start: Option<usize> = None;
    let mut section_end: usize = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if section_start.is_some() {
                section_end = idx;
                break;
            }
            if trimmed == "[general]" {
                section_start = Some(idx);
            }
        }
    }

    if let Some(start) = section_start {
        for line in &mut lines[start + 1..section_end] {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("theme")
                && rest.trim_start().starts_with('=')
            {
                let indent_len = line.len() - trimmed.len();
                *line = format!("{}{new_line}", &line[..indent_len]);
                let mut out = lines.join("\n");
                out.push('\n');
                return out;
            }
        }
        lines.insert(start + 1, new_line);
    } else {
        lines.insert(0, "[general]".to_owned());
        lines.insert(1, new_line);
        lines.insert(2, String::new());
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn invalid_config_falls_back_to_defaults_with_warning() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "this is not valid toml = [[[").unwrap();

        let outcome = load_config(Some(&path));
        assert_eq!(outcome.config, Config::default());
        assert!(outcome.warning.is_some());
    }

    #[test]
    fn save_theme_preference_creates_and_updates_preserving_other_fields() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");

        save_theme_preference(&path, "tokyo-night").unwrap();
        let loaded = load_config(Some(&path));
        assert_eq!(loaded.config.general.theme, rig_core::ThemeId::TokyoNight);

        fs::write(
            &path,
            "# keep comment\n[general]\ntheme = \"nord\"\nreduced_motion = true\n\n[search]\nsmart_case = false\n",
        )
        .unwrap();
        save_theme_preference(&path, "gruvbox-dark").unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep comment"));
        assert!(raw.contains("reduced_motion = true"));
        let reloaded = load_config(Some(&path));
        assert_eq!(
            reloaded.config.general.theme,
            rig_core::ThemeId::GruvboxDark
        );
        assert!(reloaded.config.general.reduced_motion);
        assert!(!reloaded.config.search.smart_case);
    }

    #[test]
    fn load_custom_themes_parses_valid_and_reports_invalid() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("my-ocean.toml"),
            "display_name = \"My Ocean\"\nbase = \"tokyo-night\"\naccent = \"#00d4ff\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("broken.toml"), "accent = [[[bad").unwrap();

        let (themes, warnings) = load_custom_themes(Some(dir.path()));
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].id, "my-ocean");
        assert_eq!(themes[0].accent.as_deref(), Some("#00d4ff"));
        assert_eq!(warnings.len(), 1);
    }
}
