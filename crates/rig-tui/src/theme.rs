use ratatui_core::style::{Color, Modifier, Style};
use rig_core::{ColorMode, IconMode, ThemeId};

/// Detected terminal color depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    Monochrome,
    Ansi16,
    Xterm256,
    Truecolor,
}

/// Pure environment snapshot passed in from `rig` binary so `rig-tui` avoids `std::env`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColorEnv {
    pub cli_color: ColorMode,
    pub config_color: ColorMode,
    pub clicolor_force: Option<String>,
    pub no_color: Option<String>,
    pub clicolor: Option<String>,
    pub term: Option<String>,
    pub colorterm: Option<String>,
}

/// Color-mode precedence (`DESIGN.md` §3.1):
/// CLI `--color` > config `color` > `CLICOLOR_FORCE` > `NO_COLOR` > `TERM=dumb`/unset > `CLICOLOR=0` > auto-detect.
#[must_use]
pub fn detect_color_depth(env: &ColorEnv) -> ColorDepth {
    let forced = match env.cli_color {
        ColorMode::Never => return ColorDepth::Monochrome,
        ColorMode::Always => true,
        ColorMode::Auto => match env.config_color {
            ColorMode::Never => return ColorDepth::Monochrome,
            ColorMode::Always => true,
            ColorMode::Auto => false,
        },
    };

    if !forced {
        let force_env = env
            .clicolor_force
            .as_deref()
            .is_some_and(|v| !v.is_empty() && v != "0");
        if !force_env {
            if env.no_color.as_deref().is_some_and(|v| !v.is_empty()) {
                return ColorDepth::Monochrome;
            }
            match env.term.as_deref() {
                None | Some("") | Some("dumb") => return ColorDepth::Monochrome,
                _ => {}
            }
            if env.clicolor.as_deref() == Some("0") {
                return ColorDepth::Monochrome;
            }
        }
    }

    if let Some(ct) = env.colorterm.as_deref() {
        let lower = ct.to_ascii_lowercase();
        if lower == "truecolor" || lower == "24bit" {
            return ColorDepth::Truecolor;
        }
    }

    if let Some(term) = env.term.as_deref()
        && (term.contains("256color") || term.contains("direct"))
    {
        return ColorDepth::Xterm256;
    }

    ColorDepth::Ansi16
}

/// Conservative icon set (`nerd` is explicit opt-in only per `DESIGN.md` §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconSet {
    pub kind: IconMode,
    pub installed: &'static str,
    pub upgradable: &'static str,
    pub warning: &'static str,
    pub failed: &'static str,
    pub locked: &'static str,
    pub pending: &'static str,
    pub selected_marker: &'static str,
    pub bar_chars: [&'static str; 8],
    pub spark_chars: [&'static str; 8],
    pub spinner_frames: &'static [&'static str],
    pub reduced_motion_busy: &'static str,
}

const ASCII_SPINNER: &[&str] = &["|", "/", "-", "\\"];
const UNICODE_SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl IconSet {
    pub const ASCII: Self = Self {
        kind: IconMode::Ascii,
        installed: "+",
        upgradable: "^",
        warning: "!",
        failed: "x",
        locked: "*",
        pending: "o",
        selected_marker: ">",
        bar_chars: ["#", "#", "#", "#", "#", "#", "#", "#"],
        spark_chars: [".", "_", "-", ":", "=", "+", "*", "#"],
        spinner_frames: ASCII_SPINNER,
        reduced_motion_busy: "[busy]",
    };

    pub const UNICODE: Self = Self {
        kind: IconMode::Unicode,
        installed: "✓",
        upgradable: "↑",
        warning: "▲",
        failed: "✗",
        locked: "●",
        pending: "○",
        selected_marker: "▸",
        bar_chars: ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"],
        spark_chars: ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"],
        spinner_frames: UNICODE_SPINNER,
        reduced_motion_busy: "[busy]",
    };

    pub const NERD: Self = Self {
        kind: IconMode::Nerd,
        installed: "󰄬",
        upgradable: "󰚰",
        warning: "",
        failed: "󰅖",
        locked: "",
        pending: "○",
        selected_marker: "▸",
        bar_chars: ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"],
        spark_chars: ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"],
        spinner_frames: UNICODE_SPINNER,
        reduced_motion_busy: "[busy]",
    };
}

/// Auto-detect chooses strictly between `Ascii` and `Unicode`; `Nerd` requires explicit opt-in.
#[must_use]
pub fn detect_icon_mode(
    mode: IconMode,
    term: Option<&str>,
    lc_all: Option<&str>,
    lang: Option<&str>,
) -> IconSet {
    match mode {
        IconMode::Ascii => IconSet::ASCII,
        IconMode::Unicode => IconSet::UNICODE,
        IconMode::Nerd => IconSet::NERD,
        IconMode::Auto => {
            if matches!(term, Some("linux" | "dumb") | None) {
                return IconSet::ASCII;
            }
            let locale = lc_all.or(lang).unwrap_or("");
            let upper = locale.to_ascii_uppercase();
            if upper.contains("UTF-8") || upper.contains("UTF8") {
                IconSet::UNICODE
            } else {
                IconSet::ASCII
            }
        }
    }
}

/// Truecolor RGB paired with hand-pinned collision-free `xterm-256` index (`DESIGN.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor {
    pub rgb: (u8, u8, u8),
    pub x256: u8,
}

impl ThemeColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, x256: u8) -> Self {
        Self {
            rgb: (r, g, b),
            x256,
        }
    }

    #[must_use]
    pub const fn to_color(self, depth: ColorDepth) -> Color {
        match depth {
            ColorDepth::Truecolor => Color::Rgb(self.rgb.0, self.rgb.1, self.rgb.2),
            ColorDepth::Xterm256 => Color::Indexed(self.x256),
            ColorDepth::Ansi16 | ColorDepth::Monochrome => Color::Reset,
        }
    }
}

/// Complete WCAG 2.1 AA-verified semantic color specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub surface: ThemeColor,
    pub bg: ThemeColor,
    pub surface_alt: ThemeColor,
    pub selection_bg: ThemeColor,
    pub selection_fg: ThemeColor,
    pub text: ThemeColor,
    pub text_muted: ThemeColor,
    pub accent: ThemeColor,
    pub accent_alt: ThemeColor,
    pub success: ThemeColor,
    pub warning: ThemeColor,
    pub danger: ThemeColor,
    pub info: ThemeColor,
    pub border: ThemeColor,
    pub border_ui: ThemeColor,
    pub border_focus: ThemeColor,
    pub repo_core: ThemeColor,
    pub repo_extra: ThemeColor,
    pub repo_multilib: ThemeColor,
    pub repo_aur: ThemeColor,
    pub repo_thirdparty: ThemeColor,
}

pub const TOKYO_NIGHT: PaletteSpec = PaletteSpec {
    id: "tokyo-night",
    display_name: "Tokyo Night",
    surface: ThemeColor::new(0x16, 0x16, 0x1e, 233),
    bg: ThemeColor::new(0x1a, 0x1b, 0x26, 234),
    surface_alt: ThemeColor::new(0x29, 0x2e, 0x42, 236),
    selection_bg: ThemeColor::new(0x29, 0x2e, 0x42, 236),
    selection_fg: ThemeColor::new(0xc0, 0xca, 0xf5, 189),
    text: ThemeColor::new(0xc0, 0xca, 0xf5, 189),
    text_muted: ThemeColor::new(0x7b, 0x81, 0xa7, 103),
    accent: ThemeColor::new(0x7a, 0xa2, 0xf7, 111),
    accent_alt: ThemeColor::new(0xbb, 0x9a, 0xf7, 141),
    success: ThemeColor::new(0x73, 0xda, 0xca, 80),
    warning: ThemeColor::new(0xe0, 0xaf, 0x68, 179),
    danger: ThemeColor::new(0xf7, 0x76, 0x8e, 204),
    info: ThemeColor::new(0x7d, 0xcf, 0xff, 117),
    border: ThemeColor::new(0x3b, 0x42, 0x61, 238),
    border_ui: ThemeColor::new(0x5a, 0x65, 0x94, 242),
    border_focus: ThemeColor::new(0x7a, 0xa2, 0xf7, 111),
    repo_core: ThemeColor::new(0x7a, 0xa2, 0xf7, 111),
    repo_extra: ThemeColor::new(0x9e, 0xce, 0x6a, 150),
    repo_multilib: ThemeColor::new(0xff, 0x9e, 0x64, 216),
    repo_aur: ThemeColor::new(0xbb, 0x9a, 0xf7, 141),
    repo_thirdparty: ThemeColor::new(0x7d, 0xcf, 0xff, 117),
};

pub const CATPPUCCIN_MOCHA: PaletteSpec = PaletteSpec {
    id: "catppuccin-mocha",
    display_name: "Catppuccin Mocha",
    surface: ThemeColor::new(0x18, 0x18, 0x25, 234),
    bg: ThemeColor::new(0x1e, 0x1e, 0x2e, 235),
    surface_alt: ThemeColor::new(0x31, 0x32, 0x44, 237),
    selection_bg: ThemeColor::new(0x31, 0x32, 0x44, 237),
    selection_fg: ThemeColor::new(0xcd, 0xd6, 0xf4, 189),
    text: ThemeColor::new(0xcd, 0xd6, 0xf4, 189),
    text_muted: ThemeColor::new(0x93, 0x99, 0xb2, 146),
    accent: ThemeColor::new(0x89, 0xb4, 0xfa, 111),
    accent_alt: ThemeColor::new(0xcb, 0xa6, 0xf7, 183),
    success: ThemeColor::new(0x94, 0xe2, 0xd5, 116),
    warning: ThemeColor::new(0xf9, 0xe2, 0xaf, 222),
    danger: ThemeColor::new(0xf3, 0x8b, 0xa8, 211),
    info: ThemeColor::new(0x89, 0xb4, 0xfa, 111),
    border: ThemeColor::new(0x45, 0x47, 0x5a, 238),
    border_ui: ThemeColor::new(0x6c, 0x70, 0x86, 243),
    border_focus: ThemeColor::new(0xb4, 0xbe, 0xfe, 147),
    repo_core: ThemeColor::new(0x89, 0xb4, 0xfa, 111),
    repo_extra: ThemeColor::new(0xa6, 0xe3, 0xa1, 114),
    repo_multilib: ThemeColor::new(0xfa, 0xb3, 0x87, 216),
    repo_aur: ThemeColor::new(0xcb, 0xa6, 0xf7, 183),
    repo_thirdparty: ThemeColor::new(0x89, 0xdc, 0xeb, 116),
};

pub const GRUVBOX_DARK: PaletteSpec = PaletteSpec {
    id: "gruvbox-dark",
    display_name: "Gruvbox Dark",
    surface: ThemeColor::new(0x1d, 0x20, 0x21, 234),
    bg: ThemeColor::new(0x28, 0x28, 0x28, 235),
    surface_alt: ThemeColor::new(0x3c, 0x38, 0x36, 237),
    selection_bg: ThemeColor::new(0x3c, 0x38, 0x36, 237),
    selection_fg: ThemeColor::new(0xfb, 0xf1, 0xc7, 230),
    text: ThemeColor::new(0xeb, 0xdb, 0xb2, 187),
    text_muted: ThemeColor::new(0xa8, 0x99, 0x84, 137),
    accent: ThemeColor::new(0x88, 0xa9, 0x9c, 109),
    accent_alt: ThemeColor::new(0xd5, 0x8d, 0xa1, 181),
    success: ThemeColor::new(0xb8, 0xbb, 0x26, 142),
    warning: ThemeColor::new(0xfa, 0xbd, 0x2f, 214),
    danger: ThemeColor::new(0xfc, 0x7b, 0x6b, 209),
    info: ThemeColor::new(0x8e, 0xc0, 0x7c, 107),
    border: ThemeColor::new(0x50, 0x49, 0x45, 239),
    border_ui: ThemeColor::new(0x92, 0x83, 0x74, 244),
    border_focus: ThemeColor::new(0xfa, 0xbd, 0x2f, 214),
    repo_core: ThemeColor::new(0x88, 0xa9, 0x9c, 109),
    repo_extra: ThemeColor::new(0xb8, 0xbb, 0x26, 142),
    repo_multilib: ThemeColor::new(0xfe, 0x80, 0x19, 208),
    repo_aur: ThemeColor::new(0xd5, 0x8d, 0xa1, 181),
    repo_thirdparty: ThemeColor::new(0x8e, 0xc0, 0x7c, 107),
};

pub const NORD: PaletteSpec = PaletteSpec {
    id: "nord",
    display_name: "Nord",
    surface: ThemeColor::new(0x3b, 0x42, 0x52, 238),
    bg: ThemeColor::new(0x2e, 0x34, 0x40, 236),
    surface_alt: ThemeColor::new(0x43, 0x4c, 0x5e, 239),
    selection_bg: ThemeColor::new(0x43, 0x4c, 0x5e, 239),
    selection_fg: ThemeColor::new(0xec, 0xef, 0xf4, 255),
    text: ThemeColor::new(0xd8, 0xde, 0xe9, 253),
    text_muted: ThemeColor::new(0xa5, 0xae, 0xbe, 146),
    accent: ThemeColor::new(0x8f, 0xc4, 0xd3, 152),
    accent_alt: ThemeColor::new(0xcd, 0xb4, 0xc8, 183),
    success: ThemeColor::new(0xab, 0xc3, 0x95, 151),
    warning: ThemeColor::new(0xeb, 0xcb, 0x8b, 222),
    danger: ThemeColor::new(0xdf, 0xb0, 0xb4, 217),
    info: ThemeColor::new(0xa7, 0xbe, 0xd4, 153),
    border: ThemeColor::new(0x4c, 0x56, 0x6a, 240),
    border_ui: ThemeColor::new(0x81, 0x8d, 0xa4, 109),
    border_focus: ThemeColor::new(0x88, 0xc0, 0xd0, 116),
    repo_core: ThemeColor::new(0xa7, 0xbe, 0xd4, 153),
    repo_extra: ThemeColor::new(0xab, 0xc3, 0x95, 151),
    repo_multilib: ThemeColor::new(0xe0, 0xb1, 0xa1, 216),
    repo_aur: ThemeColor::new(0xcd, 0xb4, 0xc8, 183),
    repo_thirdparty: ThemeColor::new(0x9a, 0xc3, 0xc2, 152),
};

pub const ROSE_PINE: PaletteSpec = PaletteSpec {
    id: "rose-pine",
    display_name: "Rosé Pine",
    surface: ThemeColor::new(0x1f, 0x1d, 0x2e, 235),
    bg: ThemeColor::new(0x19, 0x17, 0x24, 234),
    surface_alt: ThemeColor::new(0x26, 0x23, 0x3a, 236),
    selection_bg: ThemeColor::new(0x26, 0x23, 0x3a, 236),
    selection_fg: ThemeColor::new(0xe0, 0xde, 0xf4, 189),
    text: ThemeColor::new(0xe0, 0xde, 0xf4, 189),
    text_muted: ThemeColor::new(0x90, 0x8c, 0xaa, 146),
    accent: ThemeColor::new(0xc4, 0xa7, 0xe7, 183),
    accent_alt: ThemeColor::new(0xeb, 0xbc, 0xba, 181),
    success: ThemeColor::new(0x9c, 0xcf, 0xd8, 152),
    warning: ThemeColor::new(0xf6, 0xc1, 0x77, 222),
    danger: ThemeColor::new(0xeb, 0x6f, 0x92, 204),
    info: ThemeColor::new(0x3f, 0x96, 0xb8, 74),
    border: ThemeColor::new(0x6e, 0x6a, 0x86, 60),
    border_ui: ThemeColor::new(0x6e, 0x6a, 0x86, 243),
    border_focus: ThemeColor::new(0xc4, 0xa7, 0xe7, 183),
    repo_core: ThemeColor::new(0x3f, 0x96, 0xb8, 74),
    repo_extra: ThemeColor::new(0x9c, 0xcf, 0xd8, 152),
    repo_multilib: ThemeColor::new(0xf6, 0xc1, 0x77, 222),
    repo_aur: ThemeColor::new(0xc4, 0xa7, 0xe7, 183),
    repo_thirdparty: ThemeColor::new(0xeb, 0xbc, 0xba, 181),
};

pub const KANAGAWA_WAVE: PaletteSpec = PaletteSpec {
    id: "kanagawa-wave",
    display_name: "Kanagawa Wave",
    surface: ThemeColor::new(0x18, 0x18, 0x20, 234),
    bg: ThemeColor::new(0x1f, 0x1f, 0x28, 235),
    surface_alt: ThemeColor::new(0x2a, 0x2a, 0x37, 236),
    selection_bg: ThemeColor::new(0x22, 0x32, 0x49, 237),
    selection_fg: ThemeColor::new(0xdc, 0xd7, 0xba, 187),
    text: ThemeColor::new(0xdc, 0xd7, 0xba, 187),
    text_muted: ThemeColor::new(0x7d, 0x89, 0x89, 246),
    accent: ThemeColor::new(0x7e, 0x9c, 0xd8, 110),
    accent_alt: ThemeColor::new(0xa3, 0x90, 0xc1, 183),
    success: ThemeColor::new(0x98, 0xbb, 0x6c, 107),
    warning: ThemeColor::new(0xff, 0x9e, 0x3b, 215),
    danger: ThemeColor::new(0xff, 0x65, 0x69, 209),
    info: ThemeColor::new(0x7f, 0xb4, 0xca, 74),
    border: ThemeColor::new(0x54, 0x54, 0x6d, 59),
    border_ui: ThemeColor::new(0x67, 0x67, 0x85, 243),
    border_focus: ThemeColor::new(0x7e, 0x9c, 0xd8, 110),
    repo_core: ThemeColor::new(0x7e, 0x9c, 0xd8, 110),
    repo_extra: ThemeColor::new(0x98, 0xbb, 0x6c, 107),
    repo_multilib: ThemeColor::new(0xff, 0xa0, 0x66, 216),
    repo_aur: ThemeColor::new(0xa3, 0x90, 0xc1, 183),
    repo_thirdparty: ThemeColor::new(0x7f, 0xb4, 0xca, 74),
};

pub const BUILTIN_THEMES: [&str; 7] = [
    "terminal",
    "tokyo-night",
    "catppuccin-mocha",
    "gruvbox-dark",
    "nord",
    "rose-pine",
    "kanagawa-wave",
];

/// Resolved runtime theme ready for zero-allocation widget styling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub id: String,
    pub display_name: String,
    pub depth: ColorDepth,
    pub monochrome: bool,
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    pub selection_bg: Color,
    pub selection_fg: Color,
    pub selection_modifiers: Modifier,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_alt: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub info: Color,
    pub border: Color,
    pub border_ui: Color,
    pub border_focus: Color,
    pub focus_modifiers: Modifier,
    pub repo_core: Color,
    pub repo_extra: Color,
    pub repo_multilib: Color,
    pub repo_aur: Color,
    pub repo_thirdparty: Color,
}

impl ResolvedTheme {
    #[must_use]
    pub fn from_palette(palette: &PaletteSpec, depth: ColorDepth) -> Self {
        match depth {
            ColorDepth::Monochrome => Self::monochrome(),
            ColorDepth::Ansi16 => Self::ansi_terminal(),
            ColorDepth::Truecolor | ColorDepth::Xterm256 => Self {
                id: palette.id.to_owned(),
                display_name: palette.display_name.to_owned(),
                depth,
                monochrome: false,
                bg: palette.bg.to_color(depth),
                surface: palette.surface.to_color(depth),
                surface_alt: palette.surface_alt.to_color(depth),
                selection_bg: palette.selection_bg.to_color(depth),
                selection_fg: palette.selection_fg.to_color(depth),
                selection_modifiers: Modifier::BOLD,
                text: palette.text.to_color(depth),
                text_muted: palette.text_muted.to_color(depth),
                accent: palette.accent.to_color(depth),
                accent_alt: palette.accent_alt.to_color(depth),
                success: palette.success.to_color(depth),
                warning: palette.warning.to_color(depth),
                danger: palette.danger.to_color(depth),
                info: palette.info.to_color(depth),
                border: palette.border.to_color(depth),
                border_ui: palette.border_ui.to_color(depth),
                border_focus: palette.border_focus.to_color(depth),
                focus_modifiers: Modifier::empty(),
                repo_core: palette.repo_core.to_color(depth),
                repo_extra: palette.repo_extra.to_color(depth),
                repo_multilib: palette.repo_multilib.to_color(depth),
                repo_aur: palette.repo_aur.to_color(depth),
                repo_thirdparty: palette.repo_thirdparty.to_color(depth),
            },
        }
    }

    #[must_use]
    pub fn ansi_terminal() -> Self {
        Self {
            id: "terminal".to_owned(),
            display_name: "Terminal (ANSI-16)".to_owned(),
            depth: ColorDepth::Ansi16,
            monochrome: false,
            bg: Color::Reset,
            surface: Color::Reset,
            surface_alt: Color::Reset,
            selection_bg: Color::Reset,
            selection_fg: Color::Reset,
            selection_modifiers: Modifier::REVERSED | Modifier::BOLD,
            text: Color::Reset,
            text_muted: Color::DarkGray,
            accent: Color::Blue,
            accent_alt: Color::Magenta,
            success: Color::Green,
            warning: Color::Yellow,
            danger: Color::Red,
            info: Color::Cyan,
            border: Color::DarkGray,
            border_ui: Color::Gray,
            border_focus: Color::Blue,
            focus_modifiers: Modifier::BOLD,
            repo_core: Color::Blue,
            repo_extra: Color::Green,
            repo_multilib: Color::Yellow,
            repo_aur: Color::Magenta,
            repo_thirdparty: Color::Cyan,
        }
    }

    #[must_use]
    pub fn monochrome() -> Self {
        Self {
            id: "monochrome".to_owned(),
            display_name: "Monochrome (NO_COLOR)".to_owned(),
            depth: ColorDepth::Monochrome,
            monochrome: true,
            bg: Color::Reset,
            surface: Color::Reset,
            surface_alt: Color::Reset,
            selection_bg: Color::Reset,
            selection_fg: Color::Reset,
            selection_modifiers: Modifier::REVERSED | Modifier::BOLD,
            text: Color::Reset,
            text_muted: Color::Reset,
            accent: Color::Reset,
            accent_alt: Color::Reset,
            success: Color::Reset,
            warning: Color::Reset,
            danger: Color::Reset,
            info: Color::Reset,
            border: Color::Reset,
            border_ui: Color::Reset,
            border_focus: Color::Reset,
            focus_modifiers: Modifier::BOLD,
            repo_core: Color::Reset,
            repo_extra: Color::Reset,
            repo_multilib: Color::Reset,
            repo_aur: Color::Reset,
            repo_thirdparty: Color::Reset,
        }
    }

    #[must_use]
    pub fn bg_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.bg)
    }

    #[must_use]
    pub fn surface_style(&self) -> Style {
        Style::default().fg(self.text).bg(self.surface)
    }

    #[must_use]
    pub fn muted_style(&self) -> Style {
        if self.monochrome {
            Style::default().fg(self.text).add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(self.text_muted)
        }
    }

    #[must_use]
    pub fn border_style(&self, focused: bool) -> Style {
        if focused {
            Style::default()
                .fg(self.border_focus)
                .add_modifier(self.focus_modifiers)
        } else {
            Style::default().fg(self.border)
        }
    }

    #[must_use]
    pub fn tab_style(&self, active: bool) -> Style {
        if active {
            if self.monochrome {
                Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default()
                    .fg(self.accent)
                    .bg(self.surface)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            }
        } else {
            Style::default().fg(self.text_muted).bg(self.surface)
        }
    }

    #[must_use]
    pub fn keycap_style(&self, active: bool) -> Style {
        Style::default()
            .fg(if active { self.accent } else { self.text })
            .add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn pill_style(&self, fg: Color) -> Style {
        Style::default().fg(fg).add_modifier(Modifier::BOLD)
    }

    #[must_use]
    pub fn selection_style(&self) -> Style {
        Style::default()
            .fg(self.selection_fg)
            .bg(self.selection_bg)
            .add_modifier(self.selection_modifiers)
    }

    #[must_use]
    pub fn repo_color(&self, repo: &str) -> Color {
        if self.monochrome {
            return Color::Reset;
        }
        let lower = repo.to_ascii_lowercase();
        if lower == "core" || lower.starts_with("cachyos-core") {
            self.repo_core
        } else if lower == "extra" || lower.starts_with("cachyos-extra") {
            self.repo_extra
        } else if lower == "multilib" || lower.starts_with("cachyos-multilib") {
            self.repo_multilib
        } else if lower == "aur" || lower == "local" {
            self.repo_aur
        } else {
            self.repo_thirdparty
        }
    }

    #[must_use]
    pub fn repo_badge_style(&self, repo: &str) -> Style {
        Style::default().fg(self.repo_color(repo))
    }
}

/// Owned hex-string theme override parsed externally (e.g., from TOML in `rig`).
/// Missing optional fields inherit from `base` (defaults to `TOKYO_NIGHT`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeOverride {
    pub id: String,
    pub display_name: Option<String>,
    pub base: Option<String>,
    pub surface: Option<String>,
    pub bg: Option<String>,
    pub surface_alt: Option<String>,
    pub selection_bg: Option<String>,
    pub selection_fg: Option<String>,
    pub text: Option<String>,
    pub text_muted: Option<String>,
    pub accent: Option<String>,
    pub accent_alt: Option<String>,
    pub success: Option<String>,
    pub warning: Option<String>,
    pub danger: Option<String>,
    pub info: Option<String>,
    pub border: Option<String>,
    pub border_ui: Option<String>,
    pub border_focus: Option<String>,
    pub repo_core: Option<String>,
    pub repo_extra: Option<String>,
    pub repo_multilib: Option<String>,
    pub repo_aur: Option<String>,
    pub repo_thirdparty: Option<String>,
}

/// Parses a `#RRGGBB` or `RRGGBB` hex color string into `(r, g, b)`.
pub fn parse_hex_rgb(raw: &str) -> Result<(u8, u8, u8), String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.is_ascii() {
        return Err(format!(
            "invalid hex color '{raw}' (expected #RRGGBB or RRGGBB)"
        ));
    }
    let r = u8::from_str_radix(&hex[0..2], 16)
        .map_err(|_| format!("invalid hex color '{raw}' (bad red channel)"))?;
    let g = u8::from_str_radix(&hex[2..4], 16)
        .map_err(|_| format!("invalid hex color '{raw}' (bad green channel)"))?;
    let b = u8::from_str_radix(&hex[4..6], 16)
        .map_err(|_| format!("invalid hex color '{raw}' (bad blue channel)"))?;
    Ok((r, g, b))
}

/// Maps an RGB triple to the nearest non-ANSI-16 `xterm-256` palette entry (16..=255).
#[must_use]
pub fn rgb_to_xterm256(r: u8, g: u8, b: u8) -> u8 {
    let cube_vals: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest_idx = |v: u8| -> usize {
        let mut best_i = 0usize;
        let mut best_d = u16::MAX;
        for (i, &cv) in cube_vals.iter().enumerate() {
            let d = v.abs_diff(cv) as u16;
            if d < best_d {
                best_d = d;
                best_i = i;
            }
        }
        best_i
    };
    let ri = nearest_idx(r);
    let gi = nearest_idx(g);
    let bi = nearest_idx(b);
    let cr = cube_vals[ri];
    let cg = cube_vals[gi];
    let cb = cube_vals[bi];
    let dist_sq = |a: (u8, u8, u8), c: (u8, u8, u8)| -> u32 {
        let dr = i32::from(a.0) - i32::from(c.0);
        let dg = i32::from(a.1) - i32::from(c.1);
        let db = i32::from(a.2) - i32::from(c.2);
        (dr * dr + dg * dg + db * db) as u32
    };
    let cube_code = (16 + 36 * ri + 6 * gi + bi) as u8;
    let cube_dist = dist_sq((r, g, b), (cr, cg, cb));

    let avg = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let gray_step = ((avg.saturating_sub(8) + 5) / 10).min(23) as u8;
    let gv = 8 + 10 * gray_step;
    let gray_dist = dist_sq((r, g, b), (gv, gv, gv));

    if gray_dist < cube_dist {
        232 + gray_step
    } else {
        cube_code
    }
}

/// Returns the built-in truecolor `PaletteSpec` matching `id`, if any.
#[must_use]
pub fn builtin_palette(id: &str) -> Option<&'static PaletteSpec> {
    match id.trim().to_ascii_lowercase().as_str() {
        "tokyo-night" | "tokyonight" => Some(&TOKYO_NIGHT),
        "catppuccin-mocha" | "catppuccin" => Some(&CATPPUCCIN_MOCHA),
        "gruvbox-dark" | "gruvbox" => Some(&GRUVBOX_DARK),
        "nord" => Some(&NORD),
        "rose-pine" | "rosepine" => Some(&ROSE_PINE),
        "kanagawa-wave" | "kanagawa" => Some(&KANAGAWA_WAVE),
        _ => None,
    }
}

fn parse_override_color(
    field: &str,
    value: Option<&str>,
    fallback: ThemeColor,
) -> Result<ThemeColor, String> {
    match value {
        None => Ok(fallback),
        Some(raw) => {
            let (r, g, b) = parse_hex_rgb(raw).map_err(|e| format!("theme.{field}: {e}"))?;
            Ok(ThemeColor::new(r, g, b, rgb_to_xterm256(r, g, b)))
        }
    }
}

/// Validates a structured hex-string [`ThemeOverride`] and resolves it for `depth`.
/// Validates all provided hex strings even under `Monochrome`/`Ansi16` so config errors surface immediately.
pub fn resolve_custom_theme(
    spec: &ThemeOverride,
    depth: ColorDepth,
) -> Result<ResolvedTheme, String> {
    let id = spec.id.trim();
    if id.is_empty() {
        return Err("theme id must not be empty".to_owned());
    }
    let base = match spec.base.as_deref() {
        None => &TOKYO_NIGHT,
        Some(base_id) => builtin_palette(base_id)
            .ok_or_else(|| format!("unknown base theme '{base_id}' for custom theme '{id}'"))?,
    };
    let surface = parse_override_color("surface", spec.surface.as_deref(), base.surface)?;
    let bg = parse_override_color("bg", spec.bg.as_deref(), base.bg)?;
    let surface_alt =
        parse_override_color("surface_alt", spec.surface_alt.as_deref(), base.surface_alt)?;
    let selection_bg = parse_override_color(
        "selection_bg",
        spec.selection_bg.as_deref(),
        base.selection_bg,
    )?;
    let selection_fg = parse_override_color(
        "selection_fg",
        spec.selection_fg.as_deref(),
        base.selection_fg,
    )?;
    let text = parse_override_color("text", spec.text.as_deref(), base.text)?;
    let text_muted =
        parse_override_color("text_muted", spec.text_muted.as_deref(), base.text_muted)?;
    let accent = parse_override_color("accent", spec.accent.as_deref(), base.accent)?;
    let accent_alt =
        parse_override_color("accent_alt", spec.accent_alt.as_deref(), base.accent_alt)?;
    let success = parse_override_color("success", spec.success.as_deref(), base.success)?;
    let warning = parse_override_color("warning", spec.warning.as_deref(), base.warning)?;
    let danger = parse_override_color("danger", spec.danger.as_deref(), base.danger)?;
    let info = parse_override_color("info", spec.info.as_deref(), base.info)?;
    let border = parse_override_color("border", spec.border.as_deref(), base.border)?;
    let border_ui = parse_override_color("border_ui", spec.border_ui.as_deref(), base.border_ui)?;
    let border_focus = parse_override_color(
        "border_focus",
        spec.border_focus.as_deref(),
        base.border_focus,
    )?;
    let repo_core = parse_override_color("repo_core", spec.repo_core.as_deref(), base.repo_core)?;
    let repo_extra =
        parse_override_color("repo_extra", spec.repo_extra.as_deref(), base.repo_extra)?;
    let repo_multilib = parse_override_color(
        "repo_multilib",
        spec.repo_multilib.as_deref(),
        base.repo_multilib,
    )?;
    let repo_aur = parse_override_color("repo_aur", spec.repo_aur.as_deref(), base.repo_aur)?;
    let repo_thirdparty = parse_override_color(
        "repo_thirdparty",
        spec.repo_thirdparty.as_deref(),
        base.repo_thirdparty,
    )?;

    let display_name = spec
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);

    Ok(match depth {
        ColorDepth::Monochrome => ResolvedTheme::monochrome(),
        ColorDepth::Ansi16 => ResolvedTheme::ansi_terminal(),
        ColorDepth::Truecolor | ColorDepth::Xterm256 => ResolvedTheme {
            id: id.to_owned(),
            display_name: display_name.to_owned(),
            depth,
            monochrome: false,
            bg: bg.to_color(depth),
            surface: surface.to_color(depth),
            surface_alt: surface_alt.to_color(depth),
            selection_bg: selection_bg.to_color(depth),
            selection_fg: selection_fg.to_color(depth),
            selection_modifiers: Modifier::BOLD,
            text: text.to_color(depth),
            text_muted: text_muted.to_color(depth),
            accent: accent.to_color(depth),
            accent_alt: accent_alt.to_color(depth),
            success: success.to_color(depth),
            warning: warning.to_color(depth),
            danger: danger.to_color(depth),
            info: info.to_color(depth),
            border: border.to_color(depth),
            border_ui: border_ui.to_color(depth),
            border_focus: border_focus.to_color(depth),
            focus_modifiers: Modifier::empty(),
            repo_core: repo_core.to_color(depth),
            repo_extra: repo_extra.to_color(depth),
            repo_multilib: repo_multilib.to_color(depth),
            repo_aur: repo_aur.to_color(depth),
            repo_thirdparty: repo_thirdparty.to_color(depth),
        },
    })
}

/// Resolves a `ThemeId` + detected `ColorDepth` into a `ResolvedTheme`.
#[must_use]
pub fn resolve_theme(id: &ThemeId, depth: ColorDepth) -> ResolvedTheme {
    if depth == ColorDepth::Monochrome {
        return ResolvedTheme::monochrome();
    }
    match id {
        ThemeId::Terminal => ResolvedTheme::ansi_terminal(),
        ThemeId::TokyoNight => ResolvedTheme::from_palette(&TOKYO_NIGHT, depth),
        ThemeId::CatppuccinMocha => ResolvedTheme::from_palette(&CATPPUCCIN_MOCHA, depth),
        ThemeId::GruvboxDark => ResolvedTheme::from_palette(&GRUVBOX_DARK, depth),
        ThemeId::Nord => ResolvedTheme::from_palette(&NORD, depth),
        ThemeId::RosePine => ResolvedTheme::from_palette(&ROSE_PINE, depth),
        ThemeId::KanagawaWave => ResolvedTheme::from_palette(&KANAGAWA_WAVE, depth),
        ThemeId::Custom(name) => match name.as_str() {
            "tokyo-night" => ResolvedTheme::from_palette(&TOKYO_NIGHT, depth),
            "catppuccin-mocha" => ResolvedTheme::from_palette(&CATPPUCCIN_MOCHA, depth),
            "gruvbox-dark" => ResolvedTheme::from_palette(&GRUVBOX_DARK, depth),
            "nord" => ResolvedTheme::from_palette(&NORD, depth),
            "rose-pine" => ResolvedTheme::from_palette(&ROSE_PINE, depth),
            "kanagawa-wave" => ResolvedTheme::from_palette(&KANAGAWA_WAVE, depth),
            "terminal" => ResolvedTheme::ansi_terminal(),
            _ => ResolvedTheme::from_palette(&TOKYO_NIGHT, depth),
        },
    }
}

fn srgb_channel(c: u8) -> f64 {
    let v = f64::from(c) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn rel_luminance(rgb: (u8, u8, u8)) -> f64 {
    0.2126 * srgb_channel(rgb.0) + 0.7152 * srgb_channel(rgb.1) + 0.0722 * srgb_channel(rgb.2)
}

/// Computes the WCAG 2.2 luminance contrast ratio between two sRGB colors (`1.0..=21.0`).
#[must_use]
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let la = rel_luminance(a);
    let lb = rel_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Returns non-blocking WCAG 2.2 AA warnings for a resolved RGB theme (custom or built-in).
#[must_use]
pub fn theme_contrast_warnings(theme: &ResolvedTheme) -> Vec<String> {
    let mut warnings = Vec::new();
    let (Color::Rgb(br, bg, bb), Color::Rgb(sr, sg, sb)) = (theme.bg, theme.surface) else {
        return warnings;
    };
    let bg_rgb = (br, bg, bb);
    let surf_rgb = (sr, sg, sb);
    let text_checks = [
        ("text", theme.text, bg_rgb, "bg", 4.5),
        ("text", theme.text, surf_rgb, "surface", 4.5),
        ("text_muted", theme.text_muted, bg_rgb, "bg", 4.5),
        ("accent", theme.accent, bg_rgb, "bg", 4.5),
        ("warning", theme.warning, bg_rgb, "bg", 4.5),
        ("danger", theme.danger, bg_rgb, "bg", 4.5),
        ("border_focus", theme.border_focus, bg_rgb, "bg", 3.0),
    ];
    for (fg_name, fg_col, bg_val, bg_name, min_ratio) in text_checks {
        if let Color::Rgb(fr, fg, fb) = fg_col {
            let ratio = contrast_ratio((fr, fg, fb), bg_val);
            if ratio < min_ratio {
                warnings.push(format!(
                    "theme '{}': {fg_name} on {bg_name} contrast {ratio:.2}:1 < {min_ratio:.1}:1",
                    theme.id
                ));
            }
        }
    }
    if let (Color::Rgb(fr, fg, fb), Color::Rgb(sbr, sbg, sbb)) =
        (theme.selection_fg, theme.selection_bg)
    {
        let ratio = contrast_ratio((fr, fg, fb), (sbr, sbg, sbb));
        if ratio < 4.5 {
            warnings.push(format!(
                "theme '{}': selection_fg on selection_bg contrast {ratio:.2}:1 < 4.5:1",
                theme.id
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xterm256_rgb(idx: u8) -> (u8, u8, u8) {
        assert!(
            idx >= 16,
            "xterm-256 pinned colors must not rely on ANSI 0..15"
        );
        if idx < 232 {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let conv = |c: u8| if c == 0 { 0 } else { c * 40 + 55 };
            (conv(r), conv(g), conv(b))
        } else {
            let v = 8 + 10 * (idx - 232);
            (v, v, v)
        }
    }

    const ALL_TRUECOLOR_PALETTES: [PaletteSpec; 6] = [
        TOKYO_NIGHT,
        CATPPUCCIN_MOCHA,
        GRUVBOX_DARK,
        NORD,
        ROSE_PINE,
        KANAGAWA_WAVE,
    ];

    #[test]
    fn rt29_all_palettes_meet_wcag_aa_and_safe_xterm256_pinning() {
        for p in ALL_TRUECOLOR_PALETTES {
            // Check surface vs bg collision in 256-color mode
            assert_ne!(
                p.surface.x256, p.bg.x256,
                "{}: surface and bg collide on x256 {}",
                p.id, p.bg.x256
            );
            assert_ne!(
                p.bg.x256, p.surface_alt.x256,
                "{}: bg and surface_alt collide on x256 {}",
                p.id, p.bg.x256
            );
            assert_ne!(
                p.danger.x256, 196,
                "{}: danger must not snap to glaring x256 196",
                p.id
            );

            // Text / status / badge foreground roles >= 4.5:1 against bg, surface, and selection_bg
            let strict_fg = [
                ("text", p.text),
                ("accent", p.accent),
                ("accent_alt", p.accent_alt),
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
                ("info", p.info),
                ("selection_fg", p.selection_fg),
                ("repo_core", p.repo_core),
                ("repo_extra", p.repo_extra),
                ("repo_multilib", p.repo_multilib),
                ("repo_aur", p.repo_aur),
                ("repo_thirdparty", p.repo_thirdparty),
            ];
            for (role, fg) in strict_fg {
                for (bg_name, bg) in [
                    ("bg", p.bg),
                    ("surface", p.surface),
                    ("selection_bg", p.selection_bg),
                ] {
                    let ratio = contrast_ratio(fg.rgb, bg.rgb);
                    assert!(
                        ratio >= 4.5,
                        "{}: {role} on {bg_name} truecolor contrast {ratio:.2} < 4.5",
                        p.id
                    );

                    let ratio_256 = contrast_ratio(xterm256_rgb(fg.x256), xterm256_rgb(bg.x256));
                    assert!(
                        ratio_256 >= 4.5,
                        "{}: {role} on {bg_name} xterm-256 ({} on {}) contrast {ratio_256:.2} < 4.5",
                        p.id,
                        fg.x256,
                        bg.x256
                    );
                }
            }

            // Selected-row secondary text (desc/version/size) renders with `selection_fg` on `selection_bg`.
            let sel_text_ratio = contrast_ratio(p.selection_fg.rgb, p.selection_bg.rgb);
            assert!(
                sel_text_ratio >= 4.5,
                "{}: text_muted_on_sel (selection_fg on selection_bg) truecolor contrast {sel_text_ratio:.2} < 4.5",
                p.id
            );
            let sel_text_256 = contrast_ratio(
                xterm256_rgb(p.selection_fg.x256),
                xterm256_rgb(p.selection_bg.x256),
            );
            assert!(
                sel_text_256 >= 4.5,
                "{}: text_muted_on_sel (selection_fg on selection_bg) xterm-256 contrast {sel_text_256:.2} < 4.5",
                p.id
            );

            // Muted text >= 4.5:1 on bg and surface
            for (bg_name, bg) in [("bg", p.bg), ("surface", p.surface)] {
                let ratio = contrast_ratio(p.text_muted.rgb, bg.rgb);
                assert!(
                    ratio >= 4.5,
                    "{}: text_muted on {bg_name} truecolor contrast {ratio:.2} < 4.5",
                    p.id
                );
            }

            // Interactive UI boundaries >= 3.0:1 on bg and surface
            for (role, border) in [("border_ui", p.border_ui), ("border_focus", p.border_focus)] {
                for (bg_name, bg) in [("bg", p.bg), ("surface", p.surface)] {
                    let ratio = contrast_ratio(border.rgb, bg.rgb);
                    assert!(
                        ratio >= 3.0,
                        "{}: {role} on {bg_name} truecolor contrast {ratio:.2} < 3.0",
                        p.id
                    );
                }
            }
        }
    }

    #[test]
    fn rt29_color_precedence_and_no_color_monochrome() {
        let env_no_color = ColorEnv {
            no_color: Some("1".into()),
            colorterm: Some("truecolor".into()),
            term: Some("xterm-256color".into()),
            ..Default::default()
        };
        assert_eq!(detect_color_depth(&env_no_color), ColorDepth::Monochrome);

        let theme = resolve_theme(&ThemeId::TokyoNight, ColorDepth::Monochrome);
        assert!(theme.monochrome);
        assert_eq!(theme.bg, Color::Reset);
        assert_eq!(theme.text, Color::Reset);
        assert!(theme.selection_modifiers.contains(Modifier::REVERSED));

        let env_empty_no_color = ColorEnv {
            no_color: Some(String::new()),
            colorterm: Some("truecolor".into()),
            term: Some("xterm-256color".into()),
            ..Default::default()
        };
        assert_eq!(
            detect_color_depth(&env_empty_no_color),
            ColorDepth::Truecolor
        );

        let env_cli_override = ColorEnv {
            cli_color: ColorMode::Always,
            no_color: Some("1".into()),
            colorterm: Some("truecolor".into()),
            term: Some("xterm-256color".into()),
            ..Default::default()
        };
        assert_eq!(detect_color_depth(&env_cli_override), ColorDepth::Truecolor);
    }

    #[test]
    fn icon_auto_detect_never_guesses_nerd_font() {
        assert_eq!(
            detect_icon_mode(
                IconMode::Auto,
                Some("xterm-256color"),
                Some("en_US.UTF-8"),
                None
            )
            .kind,
            IconMode::Unicode
        );
        assert_eq!(
            detect_icon_mode(IconMode::Auto, Some("linux"), Some("en_US.UTF-8"), None).kind,
            IconMode::Ascii
        );
        assert_eq!(
            detect_icon_mode(IconMode::Auto, Some("xterm"), Some("C"), None).kind,
            IconMode::Ascii
        );
        assert_eq!(
            detect_icon_mode(IconMode::Nerd, Some("linux"), None, None).kind,
            IconMode::Nerd
        );
    }

    #[test]
    fn custom_theme_override_validates_hex_and_downgrades() {
        let spec = ThemeOverride {
            id: "my-custom".to_owned(),
            display_name: Some("My Custom".to_owned()),
            base: Some("nord".to_owned()),
            accent: Some("#ff5500".to_owned()),
            bg: Some("102030".to_owned()),
            ..Default::default()
        };
        let tc = resolve_custom_theme(&spec, ColorDepth::Truecolor).expect("valid custom theme");
        assert_eq!(tc.id, "my-custom");
        assert_eq!(tc.display_name, "My Custom");
        assert_eq!(tc.accent, Color::Rgb(0xff, 0x55, 0x00));
        assert_eq!(tc.bg, Color::Rgb(0x10, 0x20, 0x30));
        assert_eq!(tc.text, Color::Rgb(0xd8, 0xde, 0xe9)); // inherited from nord

        let x256 = resolve_custom_theme(&spec, ColorDepth::Xterm256).expect("valid x256");
        assert!(matches!(x256.accent, Color::Indexed(16..=255)));

        let mono = resolve_custom_theme(&spec, ColorDepth::Monochrome).expect("valid mono");
        assert!(mono.monochrome);

        let bad = ThemeOverride {
            id: "bad".to_owned(),
            accent: Some("#zzz".to_owned()),
            ..Default::default()
        };
        assert!(resolve_custom_theme(&bad, ColorDepth::Monochrome).is_err());

        let bad_base = ThemeOverride {
            id: "bad-base".to_owned(),
            base: Some("nonexistent".to_owned()),
            ..Default::default()
        };
        assert!(resolve_custom_theme(&bad_base, ColorDepth::Truecolor).is_err());

        let empty_id = ThemeOverride::default();
        assert!(resolve_custom_theme(&empty_id, ColorDepth::Truecolor).is_err());
    }

    #[test]
    fn custom_theme_contrast_warnings_flag_low_contrast_pairs() {
        let low = ThemeOverride {
            id: "low".to_owned(),
            bg: Some("#111111".to_owned()),
            surface: Some("#111111".to_owned()),
            text: Some("#222222".to_owned()),
            ..Default::default()
        };
        let resolved = resolve_custom_theme(&low, ColorDepth::Truecolor).expect("valid hex");
        let warnings = theme_contrast_warnings(&resolved);
        assert!(
            warnings.iter().any(|w| w.contains("text on bg")),
            "expected text contrast warning: {warnings:?}"
        );

        let tokyo = resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        assert!(
            theme_contrast_warnings(&tokyo).is_empty(),
            "built-in Tokyo Night should have zero contrast warnings"
        );
    }
}
