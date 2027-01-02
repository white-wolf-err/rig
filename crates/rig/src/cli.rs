use std::path::PathBuf;

use clap::{ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use rig_core::{ColorMode, IconMode};

use crate::cli_style::{
    clap_styles, fmt_brand_line, fmt_heading, fmt_help_example, style_help_prose,
};

/// Lightweight host capability summary used to tailor CLI `--help` text to the current distro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCliProfile {
    pub is_arch: bool,
    pub is_debian: bool,
    pub is_fedora: bool,
    pub has_flatpak: bool,
}

impl HostCliProfile {
    #[must_use]
    pub fn show_all_flag(self) -> bool {
        self.is_arch || self.has_flatpak
    }

    fn all_sources_phrase(self) -> &'static str {
        match (self.is_arch, self.has_flatpak) {
            (true, true) => "official repos, AUR, and Flatpak",
            (true, false) => "official repos and AUR",
            (false, true) => "official repos and Flatpak",
            (false, false) => "official repos",
        }
    }

    fn backend_choices(self) -> &'static str {
        match (
            self.is_arch,
            self.is_debian,
            self.is_fedora,
            self.has_flatpak,
        ) {
            (true, _, _, true) => "pacman, aur, flatpak",
            (true, _, _, false) => "pacman, aur",
            (false, true, _, true) => "apt, flatpak",
            (false, true, _, false) => "apt",
            (false, false, true, true) => "dnf, flatpak",
            (false, false, true, false) => "dnf",
            (false, false, false, true) => "flatpak",
            (false, false, false, false) => "detected system package manager",
        }
    }

    fn pkg_examples(self) -> &'static str {
        match (self.is_arch, self.has_flatpak) {
            (true, true) => "Packages (`name`, `repo/name`, `aur/name`, or Flatpak app ID)",
            (true, false) => "Packages (`name`, `repo/name`, or `aur/name`)",
            (false, true) => "Packages (`name`, `repo/name`, or Flatpak app ID)",
            (false, false) => "Packages (`name` or `repo/name`)",
        }
    }

    fn info_examples(self) -> &'static str {
        match (self.is_arch, self.has_flatpak) {
            (true, true) => "Package name, `repo/name`, `aur/name`, or Flatpak app ID",
            (true, false) => "Package name, `repo/name`, or `aur/name`",
            (false, true) => "Package name, `repo/name`, or Flatpak app ID",
            (false, false) => "Package name or `repo/name`",
        }
    }

    fn root_examples(self, styled: bool) -> String {
        let mut lines = vec![fmt_heading("Examples:", styled)];
        lines.push(fmt_help_example(
            "rig",
            "Open the interactive TUI",
            28,
            styled,
        ));
        lines.push(fmt_help_example(
            "rig search ripgrep",
            "Search official repositories",
            28,
            styled,
        ));
        if self.is_arch && self.has_flatpak {
            lines.push(fmt_help_example(
                "rig search --all browser",
                "Search official repos, AUR, and Flatpak",
                28,
                styled,
            ));
        } else if self.is_arch {
            lines.push(fmt_help_example(
                "rig search --all browser",
                "Search official repos and AUR",
                28,
                styled,
            ));
        } else if self.has_flatpak {
            lines.push(fmt_help_example(
                "rig search --all browser",
                "Search official repos and Flatpak",
                28,
                styled,
            ));
        }
        lines.push(fmt_help_example(
            "rig install figlet",
            "Preview plan and install a package",
            28,
            styled,
        ));
        lines.push(fmt_help_example(
            "rig update --dry-run",
            "Preview available upgrades",
            28,
            styled,
        ));
        lines.push(fmt_help_example(
            "rig status",
            "Show package counts, sizes, updates, and health",
            28,
            styled,
        ));
        lines.push(fmt_help_example(
            "rig doctor",
            "Diagnose backends, locks, caches, and terminal",
            28,
            styled,
        ));
        lines.join("\n")
    }
}

fn restyle_command_tree(cmd: clap::Command, styled: bool, is_root: bool) -> clap::Command {
    let about = cmd
        .get_about()
        .map(|s| style_help_prose(&s.to_string(), styled));
    let long_about = cmd
        .get_long_about()
        .map(|s| style_help_prose(&s.to_string(), styled));
    let mut out = cmd;
    if let Some(a) = about {
        out = out.about(a);
    }
    if let Some(la) = long_about {
        out = out.long_about(la);
    }
    if !is_root {
        out = out.disable_help_flag(true).arg(
            clap::Arg::new("help")
                .short('h')
                .long("help")
                .action(clap::ArgAction::Help)
                .help("Print help"),
        );
    }
    let arg_ids: Vec<clap::Id> = out.get_arguments().map(|a| a.get_id().clone()).collect();
    for id in arg_ids {
        out = out.mut_arg(id, |a| {
            let h = a
                .get_help()
                .map(|s| style_help_prose(&s.to_string(), styled));
            let lh = a
                .get_long_help()
                .map(|s| style_help_prose(&s.to_string(), styled));
            let mut next = a;
            if let Some(h) = h {
                next = next.help(h);
            }
            if let Some(lh) = lh {
                next = next.long_help(lh);
            }
            next
        });
    }
    let sub_names: Vec<String> = out
        .get_subcommands()
        .map(|s| s.get_name().to_owned())
        .collect();
    for name in sub_names {
        out = out.mut_subcommand(name, |sc| restyle_command_tree(sc, styled, false));
    }
    out
}

/// Builds the clap `Command` with help text tailored to the current distro (hiding AUR on
/// non-Arch hosts, hiding Flatpak wording when absent, and hiding internal `exec`).
#[must_use]
pub fn build_cli_command(
    profile: HostCliProfile,
    color_choice: ColorChoice,
    styled_help: bool,
) -> clap::Command {
    let sources = profile.all_sources_phrase();
    let backend_help = format!(
        "Limit execution to one backend ({})",
        profile.backend_choices()
    );
    let all_root_help = format!("Open TUI across {sources} (live search)");
    let all_search_help = format!("Search {sources} together");
    let all_list_help = match (profile.is_arch, profile.has_flatpak) {
        (true, true) => "Include official repos, installed AUR packages, and installed Flatpaks",
        (true, false) => "Include official repos and installed AUR packages",
        (false, true) => "Include official repos and installed Flatpaks",
        (false, false) => "Include all available sources",
    };
    let all_info_help = format!("Look up in {sources} together");
    let all_install_help = format!("Query {sources} together and pick the match");
    let all_remove_help = format!("Match across {sources}");
    let all_update_help = format!("Upgrade {sources}");
    let search_about = if profile.show_all_flag() {
        if profile.is_arch {
            format!("Search packages (add `--aur` for AUR, or `--all` for {sources})")
        } else {
            format!("Search packages (add `--all` for {sources})")
        }
    } else {
        "Search packages".to_owned()
    };
    let info_about = format!("Show details for a package ({})", profile.info_examples());
    let install_arg_help = format!("{} to install", profile.pkg_examples());
    let info_arg_help = profile.info_examples().to_owned();
    let hide_aur = !profile.is_arch;
    let hide_flatpak = !profile.has_flatpak;
    let hide_all = !profile.show_all_flag();

    let mut cmd = Cli::command()
        .color(color_choice)
        .styles(clap_styles())
        .disable_help_flag(true)
        .disable_version_flag(true)
        .help_template("{before-help}{usage-heading} {usage}\n\n{all-args}{after-help}")
        .before_help(fmt_brand_line(styled_help))
        .after_help(profile.root_examples(styled_help))
        .mut_arg("aur", |a| a.hide(hide_aur).help_heading("Source Scope"))
        .mut_arg("official", |a| {
            a.hide(hide_aur).help_heading("Source Scope")
        })
        .mut_arg("aur_helper", |a| {
            a.hide(hide_aur).help_heading("Source Scope")
        })
        .mut_arg("all", |a| {
            a.hide(hide_all)
                .help(all_root_help)
                .help_heading("Source Scope")
        })
        .mut_arg("backend", |a| {
            a.help(backend_help).help_heading("Source Scope")
        })
        .mut_arg("color", |a| a.help_heading("Display"))
        .mut_arg("icons", |a| a.help_heading("Display"))
        .mut_arg("theme", |a| a.help_heading("Display"))
        .mut_arg("reduced_motion", |a| a.help_heading("Display"))
        .mut_arg("config", |a| a.help_heading("Config & Info"))
        .mut_arg("backends", |a| a.help_heading("Config & Info"))
        .mut_arg("json", |a| a.help_heading("Config & Info"))
        .arg(
            clap::Arg::new("help")
                .short('h')
                .long("help")
                .action(clap::ArgAction::Help)
                .help("Print help")
                .help_heading("Config & Info"),
        )
        .arg(
            clap::Arg::new("version")
                .short('V')
                .long("version")
                .action(clap::ArgAction::Version)
                .help("Print version")
                .help_heading("Config & Info"),
        );

    cmd = cmd.mut_subcommand("search", |sc| {
        sc.about(search_about)
            .mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_search_help))
    });
    cmd = cmd.mut_subcommand("list", |sc| {
        sc.mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_list_help))
    });
    cmd = cmd.mut_subcommand("info", |sc| {
        sc.about(info_about)
            .mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_info_help))
            .mut_arg("package", |a| a.help(info_arg_help))
    });
    cmd = cmd.mut_subcommand("install", |sc| {
        sc.mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_install_help))
            .mut_arg("packages", |a| a.help(install_arg_help))
    });
    cmd = cmd.mut_subcommand("remove", |sc| {
        sc.mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_remove_help))
    });
    cmd = cmd.mut_subcommand("update", |sc| {
        sc.mut_arg("aur", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("all", |a| a.hide(hide_all).help(all_update_help))
    });
    let config_about = if profile.is_arch {
        "Inspect, initialize, check, or edit `config.toml` (and choose AUR helper)"
    } else {
        "Inspect, initialize, check, or edit `config.toml`"
    };
    cmd = cmd.mut_subcommand("config", |sc| {
        sc.about(config_about)
            .mut_subcommand("aur-helper", |sub| sub.hide(hide_aur))
    });
    let clean_about = match (profile.is_arch, profile.has_flatpak) {
        (true, true) => {
            "Clean package cache, uninstalled archives, orphans, AUR build dirs, Flatpak unused, and rig caches"
        }
        (true, false) => {
            "Clean package cache, uninstalled archives, orphans, AUR build dirs, and rig caches"
        }
        (false, true) => "Clean package cache, orphans, Flatpak unused, and rig caches",
        (false, false) => "Clean package cache, orphans, and rig caches",
    };
    cmd = cmd.mut_subcommand("clean", |sc| {
        sc.about(clean_about)
            .mut_arg("uninstalled", |a| a.hide(hide_aur))
            .mut_arg("aur_cache", |a| a.hide(hide_aur))
            .mut_arg("flatpak", |a| a.hide(hide_flatpak))
            .mut_arg("keep", |a| a.hide(hide_aur))
    });
    cmd = cmd.mut_subcommand("export", |sc| {
        sc.mut_arg("no_aur", |a| a.hide(hide_aur))
            .mut_arg("no_flatpak", |a| a.hide(hide_flatpak))
    });
    restyle_command_tree(cmd, styled_help, true)
}

/// Parses CLI arguments using distro-aware, color-styled help text.
pub fn parse_cli(profile: HostCliProfile, color_choice: ColorChoice, styled_help: bool) -> Cli {
    let cmd = build_cli_command(profile, color_choice, styled_help);
    let matches = cmd.get_matches();
    Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Zsh,
    Bash,
    Fish,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommand {
    /// Print the active config.toml path
    Path,
    /// Write a documented default config.toml
    Init {
        /// Overwrite existing config.toml
        #[arg(long)]
        force: bool,
    },
    /// Validate config.toml and report unknown or invalid keys
    Check,
    /// Open config.toml in $VISUAL / $EDITOR
    Edit,
    /// Show or choose which AUR helper to use (`auto`, `paru`, `yay`, `none`)
    #[command(name = "aur-helper")]
    AurHelper {
        /// Helper preference to save (omit to show current status)
        mode: Option<String>,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum AppCommand {
    /// Install a local AppImage or tarball into ~/.local/share/rig/apps (user-only, no root)
    Install {
        /// Path to a local .AppImage or .tar.{gz,xz,zst,bz2} archive
        file: PathBuf,
        /// Override tracked app name/ID
        #[arg(long)]
        name: Option<String>,
        /// Override symlink name placed in ~/.local/bin/
        #[arg(long = "bin")]
        bin_name: Option<String>,
        /// Relative executable path inside an extracted tarball
        #[arg(long = "exec")]
        exec_rel: Option<String>,
        /// Explicit version label (recorded only when provided or present in filename)
        #[arg(long)]
        version_label: Option<String>,
        /// Skip creating a symlink in ~/.local/bin/
        #[arg(long)]
        no_link: bool,
        /// Skip writing a .desktop entry in ~/.local/share/applications/
        #[arg(long)]
        no_desktop: bool,
        /// Show the plan without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long)]
        yes: bool,
    },
    /// Replace a tracked AppImage or tarball with a newer local file (atomic swap with rollback)
    Update {
        /// Tracked app ID
        name: String,
        /// Path to the replacement .AppImage or tarball
        file: PathBuf,
        /// Relative executable path inside an extracted tarball
        #[arg(long = "exec")]
        exec_rel: Option<String>,
        /// Explicit version label
        #[arg(long)]
        version_label: Option<String>,
        /// Show the update plan without replacing anything
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long)]
        yes: bool,
    },
    /// List tracked AppImage and tarball apps
    List {
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Show metadata for one tracked local app
    Info {
        /// Tracked app ID
        name: String,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Verify checksums, executables, symlinks, and .desktop entries for tracked apps
    Verify {
        /// Optional single app ID (verifies all tracked apps when omitted)
        name: Option<String>,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Remove a tracked AppImage or tarball and its rig-managed symlink / .desktop entry
    Remove {
        /// Tracked app ID
        name: String,
        /// Preview what would be removed without deleting anything
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ScheduleCommand {
    /// Show current update-check cadence, timer state, and last notification
    Status,
    /// Enable scheduled update checks (defaults to weekly if currently off)
    Enable,
    /// Disable scheduled update checks and remove generated user timer units
    Disable,
    /// Set update-check cadence (`off`, `weekly`, `twice-weekly`, `daily`, or systemd OnCalendar)
    Set {
        /// Desired schedule cadence or quoted systemd OnCalendar expression
        cadence: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run a command inside rig's terminal screen (internal debugging command)
    #[command(hide = true)]
    Exec {
        /// Forward keyboard input directly to the command from start
        #[arg(long)]
        interactive: bool,
        /// Command and arguments to execute
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
    /// Search packages (add --aur for AUR, or --all for repo + AUR + Flatpak)
    Search {
        /// Search AUR packages via paru/yay
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Search Flatpak applications
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Search official repos, AUR, and Flatpak together
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Search text and optional filters (repo:, is:, size:)
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// List packages with optional filters (`--installed` like `pacman -Q`, `-i` like `-Qi`)
    List {
        /// Show installed AUR/foreign packages
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Show installed Flatpak applications
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Include official repos, installed AUR packages, and installed Flatpaks
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Only installed packages (like `pacman -Q`)
        #[arg(long)]
        installed: bool,
        /// Only upgradable packages
        #[arg(long)]
        updates: bool,
        /// Only orphan dependencies
        #[arg(long)]
        orphans: bool,
        /// Only explicitly installed packages
        #[arg(long)]
        explicit: bool,
        /// Only foreign / local packages
        #[arg(long)]
        foreign: bool,
        /// Print full package metadata blocks (like `pacman -Qi`)
        #[arg(short = 'i', long)]
        info: bool,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Show details for a package (`pkg`, `repo/pkg`, `aur/pkg`, or Flatpak ID)
    Info {
        /// Look up the package in AUR
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Look up the package in Flatpak
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Search official repos, AUR, and Flatpak together
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Package name, `repo/name`, `aur/name`, or Flatpak app ID
        package: String,
    },
    /// Install packages (shows a plan before making changes)
    Install {
        /// Install from AUR (no `aur/` prefix required)
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Install from Flatpak
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Query official repos, AUR, and Flatpak together and pick the match
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Show the plan without changing the system
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt (except for protected packages)
        #[arg(long)]
        yes: bool,
        /// Packages (`name`, `repo/name`, `aur/name`, or Flatpak app ID) to install
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Remove installed packages (protected packages require typing CONFIRM)
    Remove {
        /// Remove installed AUR/foreign packages
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Remove installed Flatpak applications
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Match across official repos, AUR, and Flatpak
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Show the plan without changing the system
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt (except for protected packages)
        #[arg(long)]
        yes: bool,
        /// Packages to remove
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Upgrade installed packages (shows a plan first)
    Update {
        /// Upgrade AUR packages only (`paru`/`yay -Sua`)
        #[arg(long, conflicts_with_all = ["all", "flatpak"])]
        aur: bool,
        /// Upgrade Flatpak applications only
        #[arg(long, conflicts_with_all = ["aur", "all"])]
        flatpak: bool,
        /// Upgrade official repos, AUR, and Flatpak
        #[arg(long, conflicts_with_all = ["aur", "flatpak"])]
        all: bool,
        /// Show the plan without changing the system
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt (except for protected packages)
        #[arg(long)]
        yes: bool,
    },
    /// Check for pending updates without root (optionally notify and warm user caches)
    CheckUpdates {
        /// Send a desktop notification when updates exist (respects schedule cooldown)
        #[arg(long)]
        notify: bool,
        /// Refresh user-owned `.rkyv` caches only (never runs `pacman -Sy`)
        #[arg(long)]
        refresh_cache: bool,
        /// Bypass schedule cooldown when `--notify` is set
        #[arg(long)]
        force: bool,
        /// Internal flag used by the generated systemd user service
        #[arg(long, hide = true)]
        from_timer: bool,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Manage opt-in scheduled update checks (`systemd --user` timer or cron snippet)
    Schedule {
        #[command(subcommand)]
        command: Option<ScheduleCommand>,
    },
    /// Detect OS, install optional helpers/backends, initialize config, and install shell completions
    Setup {
        /// Preview detected state and planned actions without making changes
        #[arg(long)]
        dry_run: bool,
        /// Apply all default setup actions without interactive prompts
        #[arg(long)]
        yes: bool,
    },
    /// Print shell completion script (`zsh`, `bash`, or `fish`)
    Completions {
        /// Target shell
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Show package counts, sizes, available updates, locks, cache size, and system metrics
    Status {
        /// Skip network update checks (fast local-only metrics)
        #[arg(long, alias = "no-updates")]
        offline: bool,
        /// List pending update package names under each source
        #[arg(long)]
        updates: bool,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Manually check for or apply a SHA-256 verified update from GitHub Releases
    SelfUpdate {
        /// Only check whether a newer release is available
        #[arg(long)]
        check: bool,
        /// Show the planned update without downloading or replacing the binary
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Diagnose backends, locks, privilege tools, cache, and terminal settings
    Doctor {
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Inspect, initialize, check, or edit config.toml (and choose AUR helper on Arch)
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Clean package cache and orphans (also supports rig caches, plus AUR/Flatpak where available)
    Clean {
        /// Clean native package cache
        #[arg(long)]
        cache: bool,
        /// Remove orphan dependencies
        #[arg(long)]
        orphans: bool,
        /// Remove cached archives for uninstalled packages (Arch `paccache -ruk0`)
        #[arg(long)]
        uninstalled: bool,
        /// Remove cloned AUR helper build directories (`~/.cache/paru/clone`, `~/.cache/yay`)
        #[arg(long)]
        aur_cache: bool,
        /// Remove unused Flatpak runtimes (`flatpak uninstall --unused`)
        #[arg(long)]
        flatpak: bool,
        /// Remove rig catalog caches (`*.rkyv`) and rotated `rig.log.1`
        #[arg(long)]
        rig_cache: bool,
        /// Run all safe cleanup categories applicable to this host
        #[arg(long)]
        all: bool,
        /// Number of recent versions per package to keep (Arch `paccache -k`)
        #[arg(long, default_value_t = 3)]
        keep: usize,
        /// Preview sizes and candidates without removing anything
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Manage user-installed AppImages and tarballs (`~/.local/share/rig/apps`)
    App {
        #[command(subcommand)]
        action: AppCommand,
    },
    /// List files installed by a package
    Files {
        /// Installed package name
        package: String,
    },
    /// Show which installed package owns a file path
    Owns {
        /// File path to query
        path: String,
    },
    /// Export installed packages (explicit-only JSON manifest by default; `--plain` for raw names)
    Export {
        /// Export only explicitly installed packages (default unless `--include-deps` is set)
        #[arg(long)]
        explicit: bool,
        /// Include dependencies alongside explicitly installed packages
        #[arg(long, alias = "deps", conflicts_with = "explicit")]
        include_deps: bool,
        /// Omit AUR / foreign packages from JSON export
        #[arg(long)]
        no_aur: bool,
        /// Omit Flatpak apps from JSON export
        #[arg(long)]
        no_flatpak: bool,
        /// Omit Snap packages from JSON export
        #[arg(long)]
        no_snap: bool,
        /// Omit tracked local AppImages and tarballs from JSON export
        #[arg(long)]
        no_local_apps: bool,
        /// Emit structured JSON manifest (default; accepted explicitly for scripts)
        #[arg(long, conflicts_with = "plain")]
        json: bool,
        /// Legacy plain-text output: sorted package names one per line
        #[arg(long, conflicts_with = "json")]
        plain: bool,
        /// Write export output atomically to a file instead of stdout
        #[arg(short = 'o', long = "output")]
        output: Option<PathBuf>,
        /// Ask interactively which package categories to include
        #[arg(short = 'i', long)]
        interactive: bool,
    },
    /// Show recent transactions recorded by rig
    History {
        /// Maximum entries to display
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Emit structured JSON output (`schema: 1`)
        #[arg(long)]
        json: bool,
    },
    /// Fast cache-only completion candidates (zero subprocess/network calls)
    #[command(name = "__complete", hide = true)]
    Complete {
        /// Completion context and optional flags/prefix
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// rig — fast cross-distro package manager TUI and CLI
#[derive(Debug, Parser)]
#[command(
    name = "rig",
    version,
    about = "Cross-distro package manager TUI & CLI"
)]
pub struct Cli {
    /// Open TUI focused on AUR packages (installed + live search)
    #[arg(long, conflicts_with_all = ["all", "official"])]
    pub aur: bool,

    /// Open TUI across official repos, AUR, and Flatpak (live search)
    #[arg(long, conflicts_with_all = ["aur", "official"])]
    pub all: bool,

    /// Open TUI with official repository packages only (skip AUR)
    #[arg(long, conflicts_with_all = ["aur", "all"])]
    pub official: bool,

    /// Color output mode
    #[arg(long, value_enum)]
    pub color: Option<CliColor>,

    /// Icon glyph set (`nerd` requires a patched font)
    #[arg(long, value_enum)]
    pub icons: Option<CliIcons>,

    /// Override configured theme (`tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`, `terminal`)
    #[arg(long)]
    pub theme: Option<String>,

    /// Limit execution to one backend (`pacman`, `aur`, `apt`, `dnf`, `flatpak`)
    #[arg(long, alias = "source")]
    pub backend: Option<String>,

    /// Disable spinners and animations
    #[arg(long)]
    pub reduced_motion: bool,

    /// Override AUR helper choice for this run (`auto`, `paru`, `yay`, or `none`)
    #[arg(long)]
    pub aur_helper: Option<String>,

    /// Path to config.toml
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Print detected backend status and exit
    #[arg(long)]
    pub backends: bool,

    /// Print structured JSON output where supported (e.g. with `--backends`)
    #[arg(long)]
    pub json: bool,

    /// Internal askpass socket client invoked by SUDO_ASKPASS
    #[arg(long, hide = true)]
    pub askpass_client: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_help(
        profile: HostCliProfile,
        sub: Option<&str>,
        color: ColorChoice,
        styled: bool,
    ) -> String {
        let mut cmd = build_cli_command(profile, color, styled);
        let rendered = if let Some(name) = sub {
            let sc = cmd.find_subcommand_mut(name).expect("subcommand");
            sc.render_help()
        } else {
            cmd.render_help()
        };
        if styled {
            rendered.ansi().to_string()
        } else {
            rendered.to_string()
        }
    }

    #[test]
    fn help_hides_aur_on_debian_and_fedora_and_hides_exec_everywhere() {
        let debian = HostCliProfile {
            is_arch: false,
            is_debian: true,
            is_fedora: false,
            has_flatpak: false,
        };
        for sub in [
            None,
            Some("search"),
            Some("list"),
            Some("info"),
            Some("install"),
            Some("remove"),
            Some("update"),
        ] {
            let h = render_help(debian, sub, ColorChoice::Never, false);
            assert!(
                !h.to_ascii_lowercase().contains("aur"),
                "Debian help for {sub:?} leaked AUR:\n{h}"
            );
            assert!(
                !h.contains("--official"),
                "Debian help for {sub:?} leaked --official:\n{h}"
            );
            assert!(
                !h.to_ascii_lowercase().contains("flatpak"),
                "Debian help without flatpak leaked Flatpak:\n{h}"
            );
            assert!(!h.contains("  exec "), "Root help leaked exec:\n{h}");
            assert!(
                !h.contains('`'),
                "Raw backtick leaked in help for {sub:?}:\n{h}"
            );
            assert!(
                !h.contains('\x1b'),
                "ANSI escape leaked in plain help for {sub:?}:\n{h}"
            );
        }

        let fedora_fp = HostCliProfile {
            is_arch: false,
            is_debian: false,
            is_fedora: true,
            has_flatpak: true,
        };
        let fed_install = render_help(fedora_fp, Some("install"), ColorChoice::Never, false);
        assert!(!fed_install.to_ascii_lowercase().contains("aur"));
        assert!(fed_install.contains("Flatpak"));
        assert!(fed_install.contains("--all"));

        let arch_fp = HostCliProfile {
            is_arch: true,
            is_debian: false,
            is_fedora: false,
            has_flatpak: true,
        };
        let arch_root = render_help(arch_fp, None, ColorChoice::Never, false);
        assert!(arch_root.contains("--aur"));
        assert!(arch_root.contains("--official"));
        assert!(arch_root.contains("--all"));
        assert!(arch_root.contains("Source Scope:"));
        assert!(arch_root.contains("Display:"));
        assert!(arch_root.contains("Config & Info:"));
        assert!(arch_root.contains("Examples:"));
        assert!(!arch_root.contains("  exec "));
        let arch_install = render_help(arch_fp, Some("install"), ColorChoice::Never, false);
        assert!(arch_install.contains("--aur"));
        assert!(arch_install.contains("--help"));
        assert!(arch_install.contains("Flatpak"));
        assert!(!arch_install.contains("Config & Info:"));
        assert_eq!(
            arch_install.matches("Options:").count(),
            1,
            "duplicate Options heading:\n{arch_install}"
        );

        let arch_styled = render_help(arch_fp, None, ColorChoice::Always, true);
        assert!(
            arch_styled.contains('\x1b'),
            "Styled help missing ANSI escapes"
        );
        assert!(
            !arch_styled.contains('`'),
            "Raw backtick leaked in styled help:\n{arch_styled}"
        );

        // Ensure `--help` actually triggers DisplayHelp on root and nested subcommands.
        for argv in [
            vec!["rig", "--help"],
            vec!["rig", "-h"],
            vec!["rig", "install", "--help"],
            vec!["rig", "install", "-h"],
            vec!["rig", "config", "--help"],
            vec!["rig", "config", "aur-helper", "--help"],
            vec!["rig", "status", "--help"],
            vec!["rig", "list", "--help"],
            vec!["rig", "--version"],
        ] {
            let err = build_cli_command(arch_fp, ColorChoice::Never, false)
                .try_get_matches_from(argv.clone())
                .expect_err("help/version should short-circuit");
            let expected = if argv.contains(&"--version") {
                clap::error::ErrorKind::DisplayVersion
            } else {
                clap::error::ErrorKind::DisplayHelp
            };
            assert_eq!(err.kind(), expected, "unexpected error for {argv:?}: {err}");
        }
    }
}
