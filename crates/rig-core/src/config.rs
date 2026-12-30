use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Active top-level TUI tabs (3 tabs in v2.0 per Brief §§2, 7.2, 11).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tab {
    #[default]
    Install,
    Remove,
    Updates,
}

impl Tab {
    pub const ALL: [Self; 3] = [Self::Install, Self::Remove, Self::Updates];

    #[must_use]
    pub const fn number(self) -> usize {
        match self {
            Self::Install => 1,
            Self::Remove => 2,
            Self::Updates => 3,
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Remove => "Remove",
            Self::Updates => "Updates",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Install => Self::Remove,
            Self::Remove => Self::Updates,
            Self::Updates => Self::Install,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Install => Self::Updates,
            Self::Remove => Self::Install,
            Self::Updates => Self::Remove,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeId {
    TokyoNight,
    CatppuccinMocha,
    GruvboxDark,
    Nord,
    RosePine,
    KanagawaWave,
    #[default]
    Terminal,
    #[serde(untagged)]
    Custom(String),
}

impl<'de> Deserialize<'de> for ThemeId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse(&raw))
    }
}

impl ThemeId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::TokyoNight => "tokyo-night",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::GruvboxDark => "gruvbox-dark",
            Self::Nord => "nord",
            Self::RosePine => "rose-pine",
            Self::KanagawaWave => "kanagawa-wave",
            Self::Terminal => "terminal",
            Self::Custom(name) => name.as_str(),
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tokyo-night" | "tokyonight" => Self::TokyoNight,
            "catppuccin-mocha" | "catppuccin" => Self::CatppuccinMocha,
            "gruvbox-dark" | "gruvbox" => Self::GruvboxDark,
            "nord" => Self::Nord,
            "rose-pine" | "rosepine" => Self::RosePine,
            "kanagawa-wave" | "kanagawa" => Self::KanagawaWave,
            "terminal" | "ansi" | "ansi-16" => Self::Terminal,
            other => Self::Custom(other.to_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconMode {
    #[default]
    Auto,
    Ascii,
    Unicode,
    Nerd,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EscalatorMode {
    #[default]
    Auto,
    Sudo,
    Doas,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskpassMode {
    #[default]
    Pty,
    Socket,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AurHelperMode {
    #[default]
    Auto,
    Paru,
    Yay,
    None,
}

impl AurHelperMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Paru, Self::Yay, Self::None];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Paru => "paru",
            Self::Yay => "yay",
            Self::None => "none",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "paru" => Some(Self::Paru),
            "yay" => Some(Self::Yay),
            "none" | "off" | "disabled" => Some(Self::None),
            _ => None,
        }
    }
}

/// Optional external package sources that rig can report as missing and offer to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissingSourceKind {
    AurHelper,
    Flatpak,
}

impl MissingSourceKind {
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::AurHelper => "AUR helper (paru/yay)",
            Self::Flatpak => "Flatpak",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FetchPolicy {
    #[default]
    Cached,
    Live,
}

impl FetchPolicy {
    pub const ALL: [Self; 2] = [Self::Cached, Self::Live];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cached => "cached",
            Self::Live => "live",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlatpakDefaultScope {
    #[default]
    User,
    System,
}

impl FlatpakDefaultScope {
    pub const ALL: [Self; 2] = [Self::User, Self::System];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    #[must_use]
    pub const fn to_pkg_scope(self) -> crate::identity::PkgScope {
        match self {
            Self::User => crate::identity::PkgScope::User,
            Self::System => crate::identity::PkgScope::System,
        }
    }
}

/// Update-check schedule cadence stored under `[updates].schedule` in `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateSchedule {
    #[default]
    Off,
    Daily,
    TwiceWeekly,
    Weekly,
    #[serde(untagged)]
    Custom(String),
}

impl<'de> Deserialize<'de> for UpdateSchedule {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse(&raw))
    }
}

impl UpdateSchedule {
    pub const PRESETS: [Self; 4] = [Self::Off, Self::Weekly, Self::TwiceWeekly, Self::Daily];

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Off => "off",
            Self::Daily => "daily",
            Self::TwiceWeekly => "twice-weekly",
            Self::Weekly => "weekly",
            Self::Custom(expr) => expr.as_str(),
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "" | "off" | "disabled" | "none" => Self::Off,
            "daily" => Self::Daily,
            "twice-weekly" | "twice_weekly" | "biweekly" => Self::TwiceWeekly,
            "weekly" => Self::Weekly,
            _ => Self::Custom(trimmed.to_owned()),
        }
    }
}

/// Reserved `[updates]` configuration schema for guided updates, scheduled checks, and cache warm-up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    pub schedule: UpdateSchedule,
    #[serde(default = "default_true")]
    pub notify: bool,
    #[serde(default = "default_true")]
    pub refresh_cache: bool,
    #[serde(default = "default_true")]
    pub guided_checklist: bool,
    pub background_warmup: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            schedule: UpdateSchedule::Off,
            notify: true,
            refresh_cache: true,
            guided_checklist: true,
            background_warmup: false,
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_cache_ttl_hours() -> u32 {
    24
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecMode {
    #[default]
    NonInteractive,
    Interactive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub smart_case: bool,
    pub normalize_latin: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            smart_case: true,
            normalize_latin: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub theme: ThemeId,
    pub color: ColorMode,
    pub icons: IconMode,
    pub reduced_motion: bool,
    pub privilege_escalator: EscalatorMode,
    pub sudo_askpass_mode: AskpassMode,
    pub sudo_loop: bool,
    pub aur_helper: AurHelperMode,
    pub aur_fetch_policy: FetchPolicy,
    pub aur_eager_preload: bool,
    pub flatpak_fetch_policy: FetchPolicy,
    pub flatpak_default_scope: FlatpakDefaultScope,
    pub snap_fetch_policy: FetchPolicy,
    #[serde(default = "default_cache_ttl_hours")]
    pub cache_ttl_hours: u32,
    pub pkgbuild_review: bool,
    pub ignore_missing_aur_helper: bool,
    pub ignore_missing_flatpak: bool,
    #[serde(default = "default_true")]
    pub terminal_progress: bool,
    #[serde(default = "default_true")]
    pub terminal_osc52: bool,
    pub remove_flags: Vec<String>,
    pub default_exec_mode: ExecMode,
    pub scrollback_rows: usize,
    pub show_terminal_pane: bool,
    pub omarchy_guard_bypass: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            theme: ThemeId::Terminal,
            color: ColorMode::Auto,
            icons: IconMode::Auto,
            reduced_motion: false,
            privilege_escalator: EscalatorMode::Auto,
            sudo_askpass_mode: AskpassMode::Pty,
            sudo_loop: false,
            aur_helper: AurHelperMode::Auto,
            aur_fetch_policy: FetchPolicy::Cached,
            aur_eager_preload: false,
            flatpak_fetch_policy: FetchPolicy::Cached,
            flatpak_default_scope: FlatpakDefaultScope::User,
            snap_fetch_policy: FetchPolicy::Cached,
            cache_ttl_hours: 24,
            pkgbuild_review: false,
            ignore_missing_aur_helper: false,
            ignore_missing_flatpak: false,
            terminal_progress: true,
            terminal_osc52: true,
            remove_flags: Vec::new(),
            default_exec_mode: ExecMode::NonInteractive,
            scrollback_rows: 5_000,
            show_terminal_pane: true,
            omarchy_guard_bypass: false,
        }
    }
}

/// Persisted `$XDG_CONFIG_HOME/rig/config.toml` schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub search: SearchConfig,
    pub updates: UpdatesConfig,
    pub keys: BTreeMap<String, String>,
}

impl Config {
    pub fn clamp_invariants(&mut self) {
        self.general.scrollback_rows = self.general.scrollback_rows.clamp(1_000, 50_000);
        self.general.cache_ttl_hours = self.general.cache_ttl_hours.clamp(1, 720);
    }
}

#[cfg(test)]
mod tests {
    use serde::de::value::{Error as DeValueError, StrDeserializer};

    use super::*;

    #[test]
    fn theme_id_deserializes_aliases_and_case_variants_via_parse() {
        let parse_de = |s: &str| {
            ThemeId::deserialize(StrDeserializer::<DeValueError>::new(s))
                .expect("theme deserialize")
        };
        assert_eq!(parse_de("Tokyo-Night"), ThemeId::TokyoNight);
        assert_eq!(parse_de("tokyonight"), ThemeId::TokyoNight);
        assert_eq!(parse_de("ansi"), ThemeId::Terminal);
        assert_eq!(parse_de("terminal"), ThemeId::Terminal);
        assert_eq!(
            parse_de("my-custom"),
            ThemeId::Custom("my-custom".to_owned())
        );
    }

    #[test]
    fn update_schedule_and_cache_ttl_clamp_invariants() {
        assert_eq!(UpdateSchedule::parse("off"), UpdateSchedule::Off);
        assert_eq!(UpdateSchedule::parse("WEEKLY"), UpdateSchedule::Weekly);
        assert_eq!(
            UpdateSchedule::parse("twice_weekly"),
            UpdateSchedule::TwiceWeekly
        );
        assert_eq!(UpdateSchedule::parse("daily"), UpdateSchedule::Daily);
        assert_eq!(
            UpdateSchedule::parse("Mon *-*-* 09:00:00"),
            UpdateSchedule::Custom("Mon *-*-* 09:00:00".to_owned())
        );
        let mut cfg = Config::default();
        cfg.general.cache_ttl_hours = 0;
        cfg.clamp_invariants();
        assert_eq!(cfg.general.cache_ttl_hours, 1);
        cfg.general.cache_ttl_hours = 9_999;
        cfg.clamp_invariants();
        assert_eq!(cfg.general.cache_ttl_hours, 720);
        assert_eq!(
            FlatpakDefaultScope::User.to_pkg_scope(),
            crate::identity::PkgScope::User
        );
        assert_eq!(
            FlatpakDefaultScope::System.to_pkg_scope(),
            crate::identity::PkgScope::System
        );
    }
}
