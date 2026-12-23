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

const fn default_true() -> bool {
    true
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
    pub aur_helper: AurHelperMode,
    pub aur_eager_preload: bool,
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
            aur_helper: AurHelperMode::Auto,
            aur_eager_preload: false,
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
    pub keys: BTreeMap<String, String>,
}

impl Config {
    pub fn clamp_invariants(&mut self) {
        self.general.scrollback_rows = self.general.scrollback_rows.clamp(1_000, 50_000);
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
}
