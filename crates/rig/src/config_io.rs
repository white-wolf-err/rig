use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use rig_core::{AurHelperMode, Config, MissingSourceKind};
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
            let unknown = find_unknown_config_keys(&raw);
            let warning = if unknown.is_empty() {
                None
            } else {
                Some(format!(
                    "Config ({}): unknown key(s): {}",
                    path.display(),
                    unknown.join(", ")
                ))
            };
            ConfigLoadOutcome {
                config: cfg,
                warning,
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

fn find_unknown_config_keys(raw: &str) -> Vec<String> {
    const KNOWN_ROOT: &[&str] = &["general", "search", "updates", "keys"];
    const KNOWN_GENERAL: &[&str] = &[
        "theme",
        "color",
        "icons",
        "reduced_motion",
        "privilege_escalator",
        "sudo_askpass_mode",
        "sudo_loop",
        "aur_helper",
        "aur_fetch_policy",
        "aur_eager_preload",
        "flatpak_fetch_policy",
        "flatpak_default_scope",
        "snap_fetch_policy",
        "cache_ttl_hours",
        "pkgbuild_review",
        "ignore_missing_aur_helper",
        "ignore_missing_flatpak",
        "terminal_progress",
        "terminal_osc52",
        "remove_flags",
        "default_exec_mode",
        "scrollback_rows",
        "show_terminal_pane",
        "omarchy_guard_bypass",
    ];
    const KNOWN_SEARCH: &[&str] = &["smart_case", "normalize_latin"];
    const KNOWN_UPDATES: &[&str] = &[
        "schedule",
        "notify",
        "refresh_cache",
        "guided_checklist",
        "background_warmup",
    ];

    let Ok(table) = toml::from_str::<toml::Table>(raw) else {
        return Vec::new();
    };
    let mut unknown = Vec::new();
    for (k, v) in &table {
        if !KNOWN_ROOT.contains(&k.as_str()) {
            unknown.push(k.clone());
            continue;
        }
        if k == "general"
            && let Some(sub) = v.as_table()
        {
            for sk in sub.keys() {
                if !KNOWN_GENERAL.contains(&sk.as_str()) {
                    unknown.push(format!("general.{sk}"));
                }
            }
        } else if k == "search"
            && let Some(sub) = v.as_table()
        {
            for sk in sub.keys() {
                if !KNOWN_SEARCH.contains(&sk.as_str()) {
                    unknown.push(format!("search.{sk}"));
                }
            }
        } else if k == "updates"
            && let Some(sub) = v.as_table()
        {
            for sk in sub.keys() {
                if !KNOWN_UPDATES.contains(&sk.as_str()) {
                    unknown.push(format!("updates.{sk}"));
                }
            }
        }
    }
    unknown.sort();
    unknown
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
    let escaped = theme_id.replace('\\', "\\\\").replace('"', "\\\"");
    save_general_setting(path, "theme", &format!("\"{escaped}\""))
}

/// Atomically persists `[general].aur_helper` (`auto`, `paru`, `yay`, or `none`).
pub fn save_aur_helper_preference(path: &Path, mode: AurHelperMode) -> Result<(), String> {
    save_general_setting(path, "aur_helper", &format!("\"{}\"", mode.as_str()))
}

/// Atomically persists ignore preference for a missing optional source (`aur_helper` or `flatpak`).
pub fn save_ignore_missing_source(
    path: &Path,
    kind: MissingSourceKind,
    ignore: bool,
) -> Result<(), String> {
    let key = match kind {
        MissingSourceKind::AurHelper => "ignore_missing_aur_helper",
        MissingSourceKind::Flatpak => "ignore_missing_flatpak",
    };
    save_general_setting(path, key, if ignore { "true" } else { "false" })
}

/// Atomically upserts one key inside `[general]` while preserving comments, CRLF, and root keys.
pub fn save_general_setting(path: &Path, key: &str, value_toml: &str) -> Result<(), String> {
    save_section_setting(path, "general", key, value_toml)
}

/// Atomically upserts one key inside `[search]` while preserving comments, CRLF, and root keys.
pub fn save_search_setting(path: &Path, key: &str, value_toml: &str) -> Result<(), String> {
    save_section_setting(path, "search", key, value_toml)
}

/// Atomically upserts one key inside `[updates]` while preserving comments, CRLF, and root keys.
pub fn save_updates_setting(path: &Path, key: &str, value_toml: &str) -> Result<(), String> {
    save_section_setting(path, "updates", key, value_toml)
}

/// Atomically upserts one key inside `[section]` while preserving comments, CRLF, and root keys.
pub fn save_section_setting(
    path: &Path,
    section: &str,
    key: &str,
    value_toml: &str,
) -> Result<(), String> {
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

    let updated = upsert_section_key(&existing, section, key, value_toml);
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

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn trailing_toml_comment(line: &str) -> &str {
    let code = strip_toml_comment(line);
    &line[code.len()..]
}

fn upsert_section_key(raw: &str, section: &str, key: &str, value_toml: &str) -> String {
    let section_header = format!("[{section}]");
    let new_line = format!("{key} = {value_toml}");
    if raw.trim().is_empty() {
        return format!("{section_header}\n{new_line}\n");
    }

    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = raw.lines().map(ToOwned::to_owned).collect();
    let mut section_start: Option<usize> = None;
    let mut section_end: usize = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        let code = strip_toml_comment(line).trim();
        if code.starts_with('[') && code.ends_with(']') {
            if section_start.is_some() {
                section_end = idx;
                break;
            }
            if code == section_header {
                section_start = Some(idx);
            }
        }
    }

    if let Some(start) = section_start {
        let mut replaced = false;
        for line in &mut lines[start + 1..section_end] {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix(key)
                && rest.trim_start().starts_with('=')
            {
                let indent_len = line.len() - trimmed.len();
                let comment = trailing_toml_comment(line);
                let suffix = if comment.is_empty() {
                    String::new()
                } else {
                    let code_tail = &strip_toml_comment(line);
                    let trailing_ws_len = code_tail.len() - code_tail.trim_end().len();
                    format!(
                        "{}{comment}",
                        &code_tail[code_tail.len() - trailing_ws_len..]
                    )
                };
                *line = format!("{}{new_line}{suffix}", &line[..indent_len]);
                replaced = true;
                break;
            }
        }
        if !replaced {
            lines.insert(start + 1, new_line);
        }
    } else {
        // Append at EOF so existing root-level keys are never re-parented into the section.
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(section_header);
        lines.push(new_line);
    }

    let mut out = lines.join(eol);
    out.push_str(eol);
    out
}

#[cfg(test)]
fn upsert_general_theme(raw: &str, theme_id: &str) -> String {
    let escaped = theme_id.replace('\\', "\\\\").replace('"', "\\\"");
    upsert_section_key(raw, "general", "theme", &format!("\"{escaped}\""))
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
    fn upsert_theme_preserves_comments_crlf_and_root_keys() {
        // Inline comment on theme key + comment on `[general]` header + CRLF preserved.
        let crlf =
            "[general] # header note\r\ntheme = \"nord\" # favorite\r\nreduced_motion = true\r\n";
        let updated = upsert_general_theme(crlf, "tokyo-night");
        assert_eq!(
            updated,
            "[general] # header note\r\ntheme = \"tokyo-night\" # favorite\r\nreduced_motion = true\r\n"
        );
        let parsed: Config = toml::from_str(&updated).unwrap();
        assert_eq!(parsed.general.theme, rig_core::ThemeId::TokyoNight);
        assert!(parsed.general.reduced_motion);

        // Absent `[general]` must not re-parent root-level keys.
        let with_root = "custom_root = \"kept\"\n\n[search]\nsmart_case = false\n";
        let appended = upsert_general_theme(with_root, "nord");
        assert!(appended.starts_with("custom_root = \"kept\"\n"));
        assert!(appended.ends_with("\n[general]\ntheme = \"nord\"\n"));
        let val: toml::Value = toml::from_str(&appended).unwrap();
        assert_eq!(val["custom_root"].as_str(), Some("kept"));
        assert_eq!(val["general"]["theme"].as_str(), Some("nord"));
        assert_eq!(val["search"]["smart_case"].as_bool(), Some(false));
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

    #[test]
    fn save_search_setting_updates_search_section_without_clobbering_general() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        save_general_setting(&path, "reduced_motion", "true").unwrap();
        save_search_setting(&path, "smart_case", "false").unwrap();
        save_search_setting(&path, "normalize_latin", "false").unwrap();
        let loaded = load_config(Some(&path));
        assert!(loaded.config.general.reduced_motion);
        assert!(!loaded.config.search.smart_case);
        assert!(!loaded.config.search.normalize_latin);
    }

    #[test]
    fn save_updates_setting_and_new_general_keys_produce_no_unknown_warnings() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        save_general_setting(&path, "sudo_loop", "true").unwrap();
        save_general_setting(&path, "aur_fetch_policy", "\"live\"").unwrap();
        save_general_setting(&path, "flatpak_fetch_policy", "\"cached\"").unwrap();
        save_general_setting(&path, "flatpak_default_scope", "\"system\"").unwrap();
        save_general_setting(&path, "snap_fetch_policy", "\"live\"").unwrap();
        save_general_setting(&path, "cache_ttl_hours", "48").unwrap();
        save_updates_setting(&path, "schedule", "\"weekly\"").unwrap();
        save_updates_setting(&path, "notify", "true").unwrap();
        save_updates_setting(&path, "refresh_cache", "true").unwrap();
        save_updates_setting(&path, "guided_checklist", "false").unwrap();
        save_updates_setting(&path, "background_warmup", "true").unwrap();

        let loaded = load_config(Some(&path));
        assert!(loaded.warning.is_none(), "unexpected: {:?}", loaded.warning);
        assert!(loaded.config.general.sudo_loop);
        assert_eq!(
            loaded.config.general.aur_fetch_policy,
            rig_core::FetchPolicy::Live
        );
        assert_eq!(
            loaded.config.general.flatpak_default_scope,
            rig_core::FlatpakDefaultScope::System
        );
        assert_eq!(
            loaded.config.general.snap_fetch_policy,
            rig_core::FetchPolicy::Live
        );
        assert_eq!(loaded.config.general.cache_ttl_hours, 48);
        assert_eq!(
            loaded.config.updates.schedule,
            rig_core::UpdateSchedule::Weekly
        );
        assert!(!loaded.config.updates.guided_checklist);
        assert!(loaded.config.updates.background_warmup);
    }

    #[test]
    fn legacy_v010_config_migrates_with_safe_defaults() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[general]\ntheme = \"nord\"\nreduced_motion = true\n",
        )
        .unwrap();
        let loaded = load_config(Some(&path));
        assert!(loaded.warning.is_none(), "unexpected: {:?}", loaded.warning);
        let cfg = loaded.config;
        assert_eq!(cfg.general.theme, rig_core::ThemeId::Nord);
        assert!(cfg.general.reduced_motion);
        assert!(!cfg.general.sudo_loop);
        assert_eq!(cfg.general.aur_fetch_policy, rig_core::FetchPolicy::Cached);
        assert_eq!(
            cfg.general.flatpak_fetch_policy,
            rig_core::FetchPolicy::Cached
        );
        assert_eq!(cfg.general.snap_fetch_policy, rig_core::FetchPolicy::Cached);
        assert_eq!(
            cfg.general.flatpak_default_scope,
            rig_core::FlatpakDefaultScope::User
        );
        assert_eq!(cfg.general.cache_ttl_hours, 24);
        assert_eq!(cfg.updates.schedule, rig_core::UpdateSchedule::Off);
        assert!(cfg.updates.notify);
        assert!(cfg.updates.refresh_cache);
        assert!(cfg.updates.guided_checklist);
        assert!(!cfg.updates.background_warmup);
    }
}
