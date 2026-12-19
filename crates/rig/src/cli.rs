use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use rig_core::{ColorMode, IconMode};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliColor {
    Auto,
    Always,
    Never,
}

impl From<CliColor> for ColorMode {
    fn from(value: CliColor) -> Self {
        match value {
            CliColor::Auto => Self::Auto,
            CliColor::Always => Self::Always,
            CliColor::Never => Self::Never,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliIcons {
    Auto,
    Ascii,
    Unicode,
    Nerd,
}

impl From<CliIcons> for IconMode {
    fn from(value: CliIcons) -> Self {
        match value {
            CliIcons::Auto => Self::Auto,
            CliIcons::Ascii => Self::Ascii,
            CliIcons::Unicode => Self::Unicode,
            CliIcons::Nerd => Self::Nerd,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run an arbitrary command inside the unified PTY + VT exec screen (M1 verification)
    Exec {
        /// Forward keyboard input directly to the PTY from start
        #[arg(long)]
        interactive: bool,
        /// Command and arguments to execute
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
}

/// rig v2 — cross-distro package manager TUI
#[derive(Debug, Parser)]
#[command(
    name = "rig",
    version,
    about = "Fast, honest cross-distro package manager TUI"
)]
pub struct Cli {
    /// Color output mode
    #[arg(long, value_enum)]
    pub color: Option<CliColor>,

    /// Icon glyph set (`nerd` requires a patched font)
    #[arg(long, value_enum)]
    pub icons: Option<CliIcons>,

    /// Override configured theme (tokyo-night, catppuccin-mocha, gruvbox-dark, nord, rose-pine, kanagawa-wave, terminal)
    #[arg(long)]
    pub theme: Option<String>,

    /// Disable spinners and animations
    #[arg(long)]
    pub reduced_motion: bool,

    /// Path to config.toml
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Print detected/registered backend status and exit
    #[arg(long)]
    pub backends: bool,

    /// Internal askpass socket client invoked by SUDO_ASKPASS
    #[arg(long, hide = true)]
    pub askpass_client: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}
