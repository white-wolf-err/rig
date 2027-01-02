use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use rig_backends::{CommandSpec, OsReleaseInfo, read_os_release};
use rig_core::{AskpassMode, BackendId, Config, FLATHUB_REPO_URL};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, detect_escalator, find_in_path, has_cached_credentials,
};

use crate::catalog_service::{
    print_recovery_hint, spawn_and_stream_pty_with_tail, wrap_command_with_privilege,
};
use crate::cli::{CompletionShell, ConfigCommand};
use crate::cli_style::{
    BOLD_CYAN, BOLD_GREEN, BOLD_WHITE, CYAN, DIM, Tone, eprintln_error, eprintln_note,
    eprintln_warning, fmt_dry_run_footer, fmt_heading, fmt_kv, fmt_ok_line, fmt_prompt, fmt_status,
    fmt_tip_line, paint, stderr_styled_with_no_color, stdout_styled_with_no_color,
};
use crate::multi_source::{completion_script, is_pkg_in_pacman_repo};
use crate::ops::run_cli_config;
use crate::paths::AppPaths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistroFamily {
    Arch,
    Debian,
    Fedora,
    OpenSuse,
    Alpine,
    Unknown,
}

impl DistroFamily {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Arch => "Arch",
            Self::Debian => "Debian/Ubuntu",
            Self::Fedora => "Fedora/RHEL",
            Self::OpenSuse => "openSUSE",
            Self::Alpine => "Alpine",
            Self::Unknown => "Linux (unknown)",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostProbe {
    pub distro_name: String,
    pub family: DistroFamily,
    pub has_pacman: bool,
    pub has_apt: bool,
    pub has_dnf: bool,
    pub has_zypper: bool,
    pub has_apk: bool,
    pub has_expac: bool,
    pub has_checkupdates: bool,
    pub has_curl: bool,
    pub has_gzip: bool,
    pub has_paru: bool,
    pub has_yay: bool,
    pub paru_in_repo: bool,
    pub yay_in_repo: bool,
    pub has_flatpak: bool,
    pub has_flathub_user: bool,
    pub config_exists: bool,
    pub config_path: Option<PathBuf>,
    pub shells: Vec<CompletionShell>,
    pub data_home: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcCompletionMatch {
    pub path: PathBuf,
    pub lines: Vec<(usize, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct SetupPlan {
    pub package_cmd: Option<CommandSpec>,
    pub package_labels: Vec<String>,
    pub manual_aur_note: Option<String>,
    pub add_flathub_user: bool,
    pub init_config: bool,
    /// `(shell, destination, overwrites_existing)`.
    pub completions: Vec<(CompletionShell, PathBuf, bool)>,
    pub completions_up_to_date: Vec<CompletionShell>,
    /// User-owned duplicate/older rig completion files that can be safely removed after prompting.
    pub duplicate_completions: Vec<(CompletionShell, PathBuf)>,
    /// System-owned duplicate completion files (reported as manual notes only).
    pub system_duplicate_completions: Vec<(CompletionShell, PathBuf)>,
    /// Legacy `rig completions` / `source .../_rig` lines found in shell rc files.
    pub legacy_rc_lines: Vec<RcCompletionMatch>,
    /// Stale zsh `zcompdump*` file older than `_rig` (regenerable cache).
    pub stale_zsh_compdump: Option<PathBuf>,
}

#[must_use]
pub fn detect_distro_family(
    os: &OsReleaseInfo,
    has_pacman: bool,
    has_apt: bool,
    has_dnf: bool,
    has_zypper: bool,
    has_apk: bool,
) -> DistroFamily {
    if os.matches_family("arch") || has_pacman {
        DistroFamily::Arch
    } else if os.matches_family("debian") || os.matches_family("ubuntu") || has_apt {
        DistroFamily::Debian
    } else if os.matches_family("fedora") || os.matches_family("rhel") || has_dnf {
        DistroFamily::Fedora
    } else if os.matches_family("suse") || os.matches_family("opensuse") || has_zypper {
        DistroFamily::OpenSuse
    } else if os.matches_family("alpine") || has_apk {
        DistroFamily::Alpine
    } else {
        DistroFamily::Unknown
    }
}

fn has_flathub_user_remote() -> bool {
    let Some(fp) = find_in_path("flatpak") else {
        return false;
    };
    let Ok(out) = Command::new(fp)
        .args(["remotes", "--user", "--columns=name"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
    else {
        return false;
    };
    out.status.success()
        && String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.trim() == "flathub")
}

fn resolve_data_home() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".local/share"))
}

fn completion_dest(data_home: &Path, shell: CompletionShell) -> PathBuf {
    match shell {
        CompletionShell::Zsh => data_home.join("zsh/site-functions/_rig"),
        CompletionShell::Bash => data_home.join("bash-completion/completions/rig"),
        CompletionShell::Fish => data_home.join("fish/vendor_completions.d/rig.fish"),
    }
}

fn shell_name(shell: CompletionShell) -> &'static str {
    match shell {
        CompletionShell::Zsh => "zsh",
        CompletionShell::Bash => "bash",
        CompletionShell::Fish => "fish",
    }
}

pub fn probe_host(app_paths: &AppPaths) -> HostProbe {
    let os = read_os_release(Path::new("/etc/os-release"));
    let has_pacman = find_in_path("pacman").is_some();
    let has_apt = find_in_path("apt-get").is_some();
    let has_dnf = find_in_path("dnf5").is_some() || find_in_path("dnf").is_some();
    let has_zypper = find_in_path("zypper").is_some();
    let has_apk = find_in_path("apk").is_some();
    let family = detect_distro_family(&os, has_pacman, has_apt, has_dnf, has_zypper, has_apk);

    let has_paru = find_in_path("paru").is_some();
    let has_yay = find_in_path("yay").is_some();
    let (paru_in_repo, yay_in_repo) = if family == DistroFamily::Arch && !has_paru && !has_yay {
        (is_pkg_in_pacman_repo("paru"), is_pkg_in_pacman_repo("yay"))
    } else {
        (false, false)
    };

    let has_flatpak = find_in_path("flatpak").is_some();
    let has_flathub_user = has_flatpak && has_flathub_user_remote();

    let mut shells = Vec::new();
    if find_in_path("zsh").is_some() {
        shells.push(CompletionShell::Zsh);
    }
    if find_in_path("bash").is_some() {
        shells.push(CompletionShell::Bash);
    }
    if find_in_path("fish").is_some() {
        shells.push(CompletionShell::Fish);
    }

    let config_path = app_paths.config_file.clone();
    let config_exists = config_path.as_ref().is_some_and(|p| p.is_file());
    let distro_name = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|raw| {
            raw.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim().trim_matches('"').to_owned())
                .filter(|v| !v.is_empty())
        })
        .or_else(|| (!os.id.is_empty()).then(|| os.id.clone()))
        .unwrap_or_else(|| family.as_str().to_owned());

    HostProbe {
        distro_name,
        family,
        has_pacman,
        has_apt,
        has_dnf,
        has_zypper,
        has_apk,
        has_expac: find_in_path("expac").is_some(),
        has_checkupdates: find_in_path("checkupdates").is_some(),
        has_curl: find_in_path("curl").is_some(),
        has_gzip: find_in_path("gzip").is_some(),
        has_paru,
        has_yay,
        paru_in_repo,
        yay_in_repo,
        has_flatpak,
        has_flathub_user,
        config_exists,
        config_path,
        shells,
        data_home: resolve_data_home(),
    }
}

fn is_rig_completion_file(shell: CompletionShell, path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    match shell {
        CompletionShell::Zsh => {
            content
                .lines()
                .next()
                .is_some_and(|l| l.trim() == "#compdef rig")
                || content.contains("rig __complete")
        }
        CompletionShell::Bash => {
            content.contains("_rig_completions") || content.contains("rig __complete")
        }
        CompletionShell::Fish => {
            content.contains("__rig_complete_args") || content.contains("rig __complete")
        }
    }
}

/// Strictly matches non-comment shell rc lines that load old `rig` completions dynamically
/// or source a completion script directly (never matching comments, aliases, or unrelated lines).
#[must_use]
pub fn is_legacy_rig_completion_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    if (trimmed.contains("eval ") || trimmed.contains("source ") || trimmed.contains("| source"))
        && (trimmed.contains("rig completions zsh")
            || trimmed.contains("rig completions bash")
            || trimmed.contains("rig completions fish"))
    {
        return true;
    }
    if (trimmed.starts_with("source ") || trimmed.starts_with(". "))
        && (trimmed.contains("site-functions/_rig")
            || trimmed.contains("completions/_rig")
            || trimmed.contains(".zfunc/_rig")
            || trimmed.contains("vendor_completions.d/rig.fish")
            || trimmed.contains("fish/completions/rig.fish")
            || trimmed.contains("bash-completion/completions/rig"))
    {
        return true;
    }
    false
}

fn scan_rc_file_for_legacy_lines(path: &Path) -> Option<RcCompletionMatch> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    let lines: Vec<(usize, String)> = content
        .lines()
        .enumerate()
        .filter(|(_, line)| is_legacy_rig_completion_line(line))
        .map(|(idx, line)| (idx + 1, line.to_owned()))
        .collect();
    (!lines.is_empty()).then(|| RcCompletionMatch {
        path: path.to_path_buf(),
        lines,
    })
}

fn scan_legacy_rc_lines(
    home: Option<&Path>,
    config_home: Option<&Path>,
    zdotdir: Option<&Path>,
) -> Vec<RcCompletionMatch> {
    let mut candidates = Vec::new();
    if let Some(dir) = zdotdir.or(home) {
        candidates.push(dir.join(".zshrc"));
    }
    if let Some(h) = home {
        candidates.push(h.join(".bashrc"));
        candidates.push(h.join(".bash_profile"));
    }
    if let Some(c) = config_home {
        candidates.push(c.join("fish/config.fish"));
    }
    let mut out = Vec::new();
    for path in candidates {
        if let Some(m) = scan_rc_file_for_legacy_lines(&path) {
            out.push(m);
        }
    }
    out
}

/// Atomically rewrites `path` omitting the exact 1-based line numbers in `remove_lines`,
/// preserving file permissions.
fn remove_lines_from_file_atomic(path: &Path, remove_lines: &[usize]) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to rewrite non-regular file or symlink",
        ));
    }
    let perms = meta.permissions();
    let content = fs::read_to_string(path)?;
    let had_trailing_nl = content.ends_with('\n');
    let kept: Vec<&str> = content
        .lines()
        .enumerate()
        .filter(|(idx, _)| !remove_lines.contains(&(idx + 1)))
        .map(|(_, line)| line)
        .collect();
    let mut updated = kept.join("\n");
    if had_trailing_nl && !updated.is_empty() {
        updated.push('\n');
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".rig-rc.")
        .tempfile_in(parent)?;
    tmp.as_file().set_permissions(perms)?;
    tmp.write_all(updated.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn is_under_user_roots(
    path: &Path,
    home: Option<&Path>,
    data_home: Option<&Path>,
    config_home: Option<&Path>,
) -> bool {
    [home, data_home, config_home]
        .into_iter()
        .flatten()
        .any(|root| path.starts_with(root))
}

#[must_use]
pub fn build_setup_plan(probe: &HostProbe) -> SetupPlan {
    let mut pkgs: Vec<String> = Vec::new();
    let mut manual_aur_note = None;

    match probe.family {
        DistroFamily::Arch if probe.has_pacman => {
            if !probe.has_expac {
                pkgs.push("expac".to_owned());
            }
            if !probe.has_checkupdates {
                pkgs.push("pacman-contrib".to_owned());
            }
            if !probe.has_curl {
                pkgs.push("curl".to_owned());
            }
            if !probe.has_gzip {
                pkgs.push("gzip".to_owned());
            }
            if !probe.has_flatpak {
                pkgs.push("flatpak".to_owned());
            }
            if !probe.has_paru && !probe.has_yay {
                if probe.paru_in_repo {
                    pkgs.push("paru".to_owned());
                } else if probe.yay_in_repo {
                    pkgs.push("yay".to_owned());
                } else {
                    manual_aur_note = Some(
                        "AUR helper (paru/yay) is not in your enabled official repos. Install manually (never piped to sh): git clone https://aur.archlinux.org/paru-bin.git && cd paru-bin && makepkg -si".to_owned(),
                    );
                }
            }
        }
        DistroFamily::Debian if probe.has_apt => {
            if !probe.has_flatpak {
                pkgs.push("flatpak".to_owned());
            }
            if !probe.has_curl {
                pkgs.push("curl".to_owned());
            }
            if !probe.has_gzip {
                pkgs.push("gzip".to_owned());
            }
        }
        DistroFamily::Fedora if probe.has_dnf => {
            if !probe.has_flatpak {
                pkgs.push("flatpak".to_owned());
            }
            if !probe.has_curl {
                pkgs.push("curl".to_owned());
            }
            if !probe.has_gzip {
                pkgs.push("gzip".to_owned());
            }
        }
        DistroFamily::OpenSuse if probe.has_zypper => {
            if !probe.has_flatpak {
                pkgs.push("flatpak".to_owned());
            }
            if !probe.has_curl {
                pkgs.push("curl".to_owned());
            }
            if !probe.has_gzip {
                pkgs.push("gzip".to_owned());
            }
        }
        DistroFamily::Alpine if probe.has_apk => {
            if !probe.has_flatpak {
                pkgs.push("flatpak".to_owned());
            }
            if !probe.has_curl {
                pkgs.push("curl".to_owned());
            }
            if !probe.has_gzip {
                pkgs.push("gzip".to_owned());
            }
        }
        _ => {}
    }

    let package_cmd = if pkgs.is_empty() {
        None
    } else {
        match probe.family {
            DistroFamily::Arch => {
                // Never run partial upgrades (`pacman -Sy <pkg>`).
                let mut args = vec![
                    "--noconfirm".to_owned(),
                    "-S".to_owned(),
                    "--needed".to_owned(),
                    "--".to_owned(),
                ];
                args.extend(pkgs.iter().cloned());
                Some(CommandSpec {
                    program: "pacman".to_owned(),
                    args,
                    env: Vec::new(),
                    needs_root: true,
                })
            }
            DistroFamily::Debian => {
                let mut args = vec!["install".to_owned(), "-y".to_owned(), "--".to_owned()];
                args.extend(pkgs.iter().cloned());
                Some(CommandSpec {
                    program: "apt-get".to_owned(),
                    args,
                    env: vec![("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned())],
                    needs_root: true,
                })
            }
            DistroFamily::Fedora => {
                let bin = if find_in_path("dnf5").is_some() {
                    "dnf5"
                } else {
                    "dnf"
                };
                let mut args = vec!["install".to_owned(), "-y".to_owned(), "--".to_owned()];
                args.extend(pkgs.iter().cloned());
                Some(CommandSpec {
                    program: bin.to_owned(),
                    args,
                    env: Vec::new(),
                    needs_root: true,
                })
            }
            DistroFamily::OpenSuse => {
                let mut args = vec![
                    "--non-interactive".to_owned(),
                    "install".to_owned(),
                    "--".to_owned(),
                ];
                args.extend(pkgs.iter().cloned());
                Some(CommandSpec {
                    program: "zypper".to_owned(),
                    args,
                    env: Vec::new(),
                    needs_root: true,
                })
            }
            DistroFamily::Alpine => {
                let mut args = vec!["add".to_owned(), "--".to_owned()];
                args.extend(pkgs.iter().cloned());
                Some(CommandSpec {
                    program: "apk".to_owned(),
                    args,
                    env: Vec::new(),
                    needs_root: true,
                })
            }
            DistroFamily::Unknown => None,
        }
    };

    let is_arch = probe.family == DistroFamily::Arch;
    let will_have_flatpak = probe.has_flatpak || pkgs.iter().any(|p| p == "flatpak");
    let add_flathub_user = will_have_flatpak && !probe.has_flathub_user;
    let init_config = probe.config_path.is_some() && !probe.config_exists;
    let mut completions = Vec::new();
    let mut completions_up_to_date = Vec::new();
    let mut duplicate_completions = Vec::new();
    let mut system_duplicate_completions = Vec::new();
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let zdotdir = std::env::var_os("ZDOTDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    if let Some(data_home) = &probe.data_home {
        for sh in probe.shells.iter().copied() {
            let dest = completion_dest(data_home, sh);
            let expected = completion_script(sh, is_arch, will_have_flatpak);
            let exists = dest.is_file();
            if exists && fs::read_to_string(&dest).ok().as_deref() == Some(expected.as_str()) {
                completions_up_to_date.push(sh);
            } else {
                completions.push((sh, dest.clone(), exists));
            }
            for cand in crate::doctor::completion_candidate_paths(
                sh,
                home.as_deref(),
                Some(data_home.as_path()),
                config_home.as_deref(),
            ) {
                if cand == dest || !cand.is_file() || !is_rig_completion_file(sh, &cand) {
                    continue;
                }
                let is_symlink = fs::symlink_metadata(&cand)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false);
                if !is_symlink
                    && is_under_user_roots(
                        &cand,
                        home.as_deref(),
                        Some(data_home.as_path()),
                        config_home.as_deref(),
                    )
                {
                    duplicate_completions.push((sh, cand));
                } else {
                    system_duplicate_completions.push((sh, cand));
                }
            }
        }
    }

    let legacy_rc_lines =
        scan_legacy_rc_lines(home.as_deref(), config_home.as_deref(), zdotdir.as_deref());
    let stale_zsh_compdump = probe
        .data_home
        .as_deref()
        .filter(|_| probe.shells.contains(&CompletionShell::Zsh))
        .map(|d| completion_dest(d, CompletionShell::Zsh))
        .and_then(|zp| crate::doctor::find_stale_zsh_compdump_for_file(&zp));

    SetupPlan {
        package_cmd,
        package_labels: pkgs,
        manual_aur_note,
        add_flathub_user,
        init_config,
        completions,
        completions_up_to_date,
        duplicate_completions,
        system_duplicate_completions,
        legacy_rc_lines,
        stale_zsh_compdump,
    }
}

fn prompt_yes_no(question: &str, default_yes: bool, no_color: bool) -> io::Result<bool> {
    let suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
    eprint!(
        "{}",
        fmt_prompt(question, suffix, stderr_styled_with_no_color(no_color))
    );
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let ans = line.trim().to_ascii_lowercase();
    Ok(if ans.is_empty() {
        default_yes
    } else {
        ans == "y" || ans == "yes"
    })
}

fn print_probe_summary(probe: &HostProbe, no_color: bool) {
    let styled = stdout_styled_with_no_color(no_color);
    let mark = |ok: bool| {
        let label = if ok { "ok" } else { "missing" };
        let tone = if ok { Tone::Ok } else { Tone::Warn };
        format!(
            "{}{}{}",
            paint("[", DIM, styled),
            fmt_status(label, tone, styled),
            paint("]", DIM, styled)
        )
    };
    println!("{}", fmt_heading("rig setup", styled));
    println!(
        "{}",
        fmt_kv(
            "  ",
            "OS",
            12,
            &format!(
                "{} {}",
                paint(&probe.distro_name, BOLD_WHITE, styled),
                paint(&format!("({})", probe.family.as_str()), DIM, styled)
            ),
            styled
        )
    );
    if probe.family == DistroFamily::Arch {
        let helpers = format!(
            "expac {}, checkupdates {}, curl {}, gzip {}",
            mark(probe.has_expac),
            mark(probe.has_checkupdates),
            mark(probe.has_curl),
            mark(probe.has_gzip),
        );
        println!("{}", fmt_kv("  ", "Helpers", 12, &helpers, styled));
        let aur_status = if probe.has_paru {
            format!("{} {}", paint("paru", BOLD_CYAN, styled), mark(true))
        } else if probe.has_yay {
            format!("{} {}", paint("yay", BOLD_CYAN, styled), mark(true))
        } else if probe.paru_in_repo {
            format!(
                "{} (paru available in official repos)",
                fmt_status("missing", Tone::Warn, styled)
            )
        } else if probe.yay_in_repo {
            format!(
                "{} (yay available in official repos)",
                fmt_status("missing", Tone::Warn, styled)
            )
        } else {
            format!(
                "{} (manual AUR build required)",
                fmt_status("missing", Tone::Warn, styled)
            )
        };
        println!("{}", fmt_kv("  ", "AUR helper", 12, &aur_status, styled));
    } else {
        let helpers = format!(
            "curl {}, gzip {}",
            mark(probe.has_curl),
            mark(probe.has_gzip)
        );
        println!("{}", fmt_kv("  ", "Helpers", 12, &helpers, styled));
    }
    let fp = format!(
        "{}  flathub (user): {}",
        mark(probe.has_flatpak),
        mark(probe.has_flathub_user),
    );
    println!("{}", fmt_kv("  ", "Flatpak", 12, &fp, styled));
    if let Some(cfg_path) = &probe.config_path {
        let cfg_badge = if probe.config_exists {
            format!(
                "{}{}{}",
                paint("[", DIM, styled),
                fmt_status("exists", Tone::Ok, styled),
                paint("]", DIM, styled)
            )
        } else {
            format!(
                "{}{}{}",
                paint("[", DIM, styled),
                fmt_status("missing", Tone::Warn, styled),
                paint("]", DIM, styled)
            )
        };
        println!(
            "{}",
            fmt_kv(
                "  ",
                "Config",
                12,
                &format!(
                    "{} {cfg_badge}",
                    paint(&cfg_path.display().to_string(), CYAN, styled)
                ),
                styled
            )
        );
    }
    let sh_list = if probe.shells.is_empty() {
        fmt_status("none detected", Tone::Muted, styled)
    } else {
        probe
            .shells
            .iter()
            .copied()
            .map(|sh| paint(shell_name(sh), BOLD_GREEN, styled))
            .collect::<Vec<_>>()
            .join(&paint(", ", DIM, styled))
    };
    println!("{}", fmt_kv("  ", "Shells", 12, &sh_list, styled));
}

fn print_plan_summary(plan: &SetupPlan, no_color: bool) {
    let styled = stdout_styled_with_no_color(no_color);
    let bullet = paint("-", DIM, styled);
    println!("\n{}", fmt_heading("Setup plan:", styled));
    if let Some(cmd) = &plan.package_cmd {
        let full_cmd = format!("{} {}", cmd.program, cmd.args.join(" "));
        println!(
            "  {bullet} Install packages ({}): {}",
            paint(&plan.package_labels.join(", "), BOLD_CYAN, styled),
            paint(&full_cmd, BOLD_GREEN, styled)
        );
    } else {
        println!(
            "  {bullet} Packages: {}",
            fmt_status(
                "all recommended packages already installed",
                Tone::Ok,
                styled
            )
        );
    }
    if let Some(note) = &plan.manual_aur_note {
        println!(
            "  {bullet} {}: {note}",
            fmt_status("Manual note", Tone::Warn, styled)
        );
    }
    if plan.add_flathub_user {
        let full_cmd =
            format!("flatpak remote-add --user --if-not-exists flathub {FLATHUB_REPO_URL}");
        println!(
            "  {bullet} Add Flathub user remote: {}",
            paint(&full_cmd, BOLD_GREEN, styled)
        );
    }
    if plan.init_config {
        println!(
            "  {bullet} Initialize default {} (existing config is never overwritten)",
            paint("config.toml", CYAN, styled)
        );
    }
    for (sh, path, overwrites) in &plan.completions {
        let verb = if *overwrites {
            "Update (overwrite outdated)"
        } else {
            "Install"
        };
        println!(
            "  {bullet} {verb} {} completion {} {}",
            paint(shell_name(*sh), BOLD_GREEN, styled),
            paint("->", DIM, styled),
            paint(&path.display().to_string(), CYAN, styled)
        );
    }
    if plan.completions.is_empty() && !plan.completions_up_to_date.is_empty() {
        let names = plan
            .completions_up_to_date
            .iter()
            .copied()
            .map(shell_name)
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "  {bullet} Completions: {}",
            fmt_status(&format!("already up to date ({names})"), Tone::Ok, styled)
        );
    }
    for (sh, path) in &plan.duplicate_completions {
        println!(
            "  {bullet} Remove older duplicate {} completion {} {}",
            paint(shell_name(*sh), BOLD_GREEN, styled),
            paint("->", DIM, styled),
            paint(&path.display().to_string(), CYAN, styled)
        );
    }
    for (sh, path) in &plan.system_duplicate_completions {
        println!(
            "  {bullet} {}: older {} completion at {} (remove manually if shadowing)",
            fmt_status("Manual note", Tone::Warn, styled),
            shell_name(*sh),
            paint(&path.display().to_string(), CYAN, styled)
        );
    }
    for m in &plan.legacy_rc_lines {
        println!(
            "  {bullet} Remove {} legacy completion line(s) from {}",
            m.lines.len(),
            paint(&m.path.display().to_string(), CYAN, styled)
        );
        for (line_no, text) in &m.lines {
            println!(
                "      {} {}",
                paint(&format!("{line_no}:"), DIM, styled),
                text.trim()
            );
        }
    }
    if let Some(dump) = &plan.stale_zsh_compdump {
        println!(
            "  {bullet} Remove stale zsh compdump {} {}",
            paint("->", DIM, styled),
            paint(&dump.display().to_string(), CYAN, styled)
        );
    }
}

pub async fn run_cli_setup(
    app_paths: &AppPaths,
    cfg: &Config,
    dry_run: bool,
    yes: bool,
    no_color: bool,
) -> color_eyre::Result<i32> {
    let probe = probe_host(app_paths);
    let plan = build_setup_plan(&probe);
    let styled = stdout_styled_with_no_color(no_color);
    print_probe_summary(&probe, no_color);
    print_plan_summary(&plan, no_color);

    if dry_run {
        println!("\n{}", fmt_dry_run_footer(styled));
        return Ok(0);
    }

    if !yes && !io::stdin().is_terminal() {
        eprintln!();
        eprintln_error(
            "interactive setup requires a TTY. Re-run with --yes for defaults or --dry-run to preview.",
        );
        return Ok(1);
    }

    let do_packages = if plan.package_cmd.is_some() {
        if yes {
            true
        } else {
            prompt_yes_no(
                &format!(
                    "\nInstall missing packages ({})?",
                    plan.package_labels.join(", ")
                ),
                true,
                no_color,
            )?
        }
    } else {
        false
    };

    let do_flathub = if plan.add_flathub_user {
        if yes {
            true
        } else {
            prompt_yes_no("Add Flathub (--user, no root needed)?", true, no_color)?
        }
    } else {
        false
    };

    let do_config = if plan.init_config {
        if yes {
            true
        } else {
            prompt_yes_no("Create default config.toml?", true, no_color)?
        }
    } else {
        false
    };

    let mut chosen_completions = Vec::new();
    for (sh, path, overwrites) in &plan.completions {
        let take = if yes {
            true
        } else {
            let q = if *overwrites {
                format!(
                    "Overwrite outdated {} completion at {}?",
                    shell_name(*sh),
                    path.display()
                )
            } else {
                format!(
                    "Install {} completion to {}?",
                    shell_name(*sh),
                    path.display()
                )
            };
            prompt_yes_no(&q, true, no_color)?
        };
        if take {
            chosen_completions.push((*sh, path.clone()));
        }
    }

    let mut chosen_duplicates = Vec::new();
    for (sh, path) in &plan.duplicate_completions {
        if yes {
            eprintln_note(&format!(
                "skipped removing duplicate {} completion '{}' under --yes; re-run interactively to remove it.",
                shell_name(*sh),
                path.display()
            ));
        } else if prompt_yes_no(
            &format!(
                "Remove older duplicate {} completion at {}?",
                shell_name(*sh),
                path.display()
            ),
            false,
            no_color,
        )? {
            chosen_duplicates.push((*sh, path.clone()));
        }
    }

    let mut chosen_rc_cleanups = Vec::new();
    for m in &plan.legacy_rc_lines {
        if yes {
            eprintln_note(&format!(
                "skipped editing '{}' under --yes; re-run interactively to remove legacy rig completion line(s).",
                m.path.display()
            ));
        } else if prompt_yes_no(
            &format!(
                "Remove {} legacy rig completion line(s) from {}?",
                m.lines.len(),
                m.path.display()
            ),
            false,
            no_color,
        )? {
            chosen_rc_cleanups.push(m.clone());
        }
    }

    let remove_stale_compdump = match &plan.stale_zsh_compdump {
        Some(dump) if yes => Some(dump.clone()),
        Some(dump) => prompt_yes_no(
            &format!(
                "Remove stale zsh compdump {} (rebuilt on next zsh start)?",
                dump.display()
            ),
            true,
            no_color,
        )?
        .then(|| dump.clone()),
        None => None,
    };

    if do_packages && let Some(cmd) = &plan.package_cmd {
        let escalator = detect_escalator(cfg.general.privilege_escalator)
            .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
        let askpass_guard = if escalator == EscalatorKind::Sudo
            && cfg.general.sudo_askpass_mode == AskpassMode::Socket
            && !has_cached_credentials(EscalatorKind::Sudo)
        {
            let secret = crate::catalog_service::read_password_from_tty("[rig] sudo password: ")?;
            let exe = std::env::current_exe()?;
            Some(AskpassSocketGuard::start(&exe, secret)?)
        } else {
            None
        };
        let term_size = crossterm::terminal::size().unwrap_or((100, 30));
        let (pty_spec, _) = wrap_command_with_privilege(
            cmd,
            cfg,
            askpass_guard.as_ref(),
            cfg.general.scrollback_rows,
            no_color,
            term_size,
        )
        .map_err(|e| color_eyre::eyre::eyre!(e))?;
        let (rc, tail_lines) = spawn_and_stream_pty_with_tail(pty_spec, true, None).await?;
        drop(askpass_guard);
        if rc != 0 {
            let backend = match probe.family {
                DistroFamily::Arch => Some(BackendId::Arch),
                DistroFamily::Debian => Some(BackendId::Apt),
                DistroFamily::Fedora => Some(BackendId::Dnf),
                DistroFamily::OpenSuse => Some(BackendId::Zypper),
                DistroFamily::Alpine => Some(BackendId::Apk),
                DistroFamily::Unknown => None,
            };
            if let Some(backend) = backend {
                print_recovery_hint(backend, &tail_lines, no_color);
            }
            return Ok(rc);
        }
    }

    if do_flathub {
        if find_in_path("flatpak").is_some() {
            let cmd = CommandSpec {
                program: "flatpak".to_owned(),
                args: vec![
                    "remote-add".to_owned(),
                    "--user".to_owned(),
                    "--if-not-exists".to_owned(),
                    "flathub".to_owned(),
                    FLATHUB_REPO_URL.to_owned(),
                ],
                env: Vec::new(),
                needs_root: false,
            };
            let term_size = crossterm::terminal::size().unwrap_or((100, 30));
            let (pty_spec, _) = wrap_command_with_privilege(
                &cmd,
                cfg,
                None,
                cfg.general.scrollback_rows,
                no_color,
                term_size,
            )
            .map_err(|e| color_eyre::eyre::eyre!(e))?;
            let (rc, _) = spawn_and_stream_pty_with_tail(pty_spec, false, None).await?;
            if rc != 0 {
                eprintln_warning(&format!("adding Flathub user remote exited with {rc}"));
            }
        } else {
            eprintln_note("flatpak is still not in $PATH; skipped adding Flathub remote.");
        }
    }

    if do_config {
        let _ = run_cli_config(
            ConfigCommand::Init { force: false },
            app_paths,
            probe.family == DistroFamily::Arch,
        )?;
    }

    let is_arch = probe.family == DistroFamily::Arch;
    let has_flatpak_after = probe.has_flatpak
        || (do_packages && plan.package_labels.iter().any(|p| p == "flatpak"))
        || find_in_path("flatpak").is_some();
    let mut wrote_zsh = false;
    for (sh, dest) in chosen_completions {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = completion_script(sh, is_arch, has_flatpak_after);
        fs::write(&dest, body)?;
        println!(
            "{}",
            fmt_ok_line(
                &format!(
                    "Installed {} completion {} {}",
                    paint(shell_name(sh), BOLD_GREEN, styled),
                    paint("->", DIM, styled),
                    paint(&dest.display().to_string(), CYAN, styled)
                ),
                styled
            )
        );
        if sh == CompletionShell::Zsh {
            wrote_zsh = true;
        }
    }
    for (sh, dup_path) in chosen_duplicates {
        match fs::remove_file(&dup_path) {
            Ok(()) => println!(
                "{}",
                fmt_ok_line(
                    &format!(
                        "Removed older {} completion {} {}",
                        paint(shell_name(sh), BOLD_GREEN, styled),
                        paint("->", DIM, styled),
                        paint(&dup_path.display().to_string(), CYAN, styled)
                    ),
                    styled
                )
            ),
            Err(err) => eprintln_warning(&format!(
                "could not remove duplicate completion '{}': {err}",
                dup_path.display()
            )),
        }
    }

    for m in chosen_rc_cleanups {
        let nums: Vec<usize> = m.lines.iter().map(|(n, _)| *n).collect();
        match remove_lines_from_file_atomic(&m.path, &nums) {
            Ok(()) => println!(
                "{}",
                fmt_ok_line(
                    &format!(
                        "Removed {} legacy completion line(s) from {}",
                        nums.len(),
                        paint(&m.path.display().to_string(), CYAN, styled)
                    ),
                    styled
                )
            ),
            Err(err) => {
                eprintln_warning(&format!("could not update '{}': {err}", m.path.display()))
            }
        }
    }

    if let Some(dump) = remove_stale_compdump {
        match fs::remove_file(&dump) {
            Ok(()) => {
                println!(
                    "{}",
                    fmt_ok_line(
                        &format!(
                            "Removed stale zsh compdump {} {}",
                            paint("->", DIM, styled),
                            paint(&dump.display().to_string(), CYAN, styled)
                        ),
                        styled
                    )
                );
                println!(
                    "{}",
                    fmt_tip_line("run 'exec zsh' to rebuild completions.", styled)
                );
            }
            Err(err) => eprintln_warning(&format!(
                "could not remove zsh compdump '{}': {err}",
                dump.display()
            )),
        }
    } else {
        let zsh_path = probe
            .data_home
            .as_deref()
            .filter(|_| probe.shells.contains(&CompletionShell::Zsh))
            .map(|d| completion_dest(d, CompletionShell::Zsh));
        if let Some(ref zp) = zsh_path
            && let Some(dump) = crate::doctor::find_stale_zsh_compdump_for_file(zp)
        {
            println!(
                "{}",
                fmt_tip_line(
                    &format!(
                        "run 'rm -f \"{}\" && exec zsh' to rebuild your zsh completion cache.",
                        dump.display()
                    ),
                    styled
                )
            );
        } else if wrote_zsh {
            println!(
                "{}",
                fmt_tip_line("restart your shell to pick up updated completions.", styled)
            );
        }
    }

    println!("\n{}", fmt_ok_line("Setup complete.", styled));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_probe(family: DistroFamily) -> HostProbe {
        HostProbe {
            distro_name: family.as_str().to_owned(),
            family,
            has_pacman: family == DistroFamily::Arch,
            has_apt: family == DistroFamily::Debian,
            has_dnf: family == DistroFamily::Fedora,
            has_zypper: family == DistroFamily::OpenSuse,
            has_apk: family == DistroFamily::Alpine,
            has_expac: false,
            has_checkupdates: false,
            has_curl: false,
            has_gzip: false,
            has_paru: false,
            has_yay: false,
            paru_in_repo: false,
            yay_in_repo: false,
            has_flatpak: false,
            has_flathub_user: false,
            config_exists: false,
            config_path: Some(PathBuf::from("/tmp/rig/config.toml")),
            shells: vec![CompletionShell::Zsh, CompletionShell::Bash],
            data_home: Some(PathBuf::from("/tmp/share")),
        }
    }

    #[test]
    fn setup_plan_for_arch_uses_pacman_s_needed_never_sy() {
        let mut p = base_probe(DistroFamily::Arch);
        p.paru_in_repo = true;
        let plan = build_setup_plan(&p);
        let cmd = plan.package_cmd.expect("arch package cmd");
        assert_eq!(cmd.program, "pacman");
        assert!(cmd.args.contains(&"-S".to_owned()));
        assert!(cmd.args.contains(&"--needed".to_owned()));
        assert!(!cmd.args.iter().any(|a| a == "-Sy" || a == "-Syu"));
        assert!(plan.package_labels.contains(&"expac".to_owned()));
        assert!(plan.package_labels.contains(&"pacman-contrib".to_owned()));
        assert!(plan.package_labels.contains(&"flatpak".to_owned()));
        assert!(plan.package_labels.contains(&"paru".to_owned()));
        assert!(plan.add_flathub_user);
        assert!(plan.init_config);
        assert_eq!(plan.completions.len(), 2);
    }

    #[test]
    fn setup_plan_for_arch_without_repo_helper_gives_manual_note() {
        let p = base_probe(DistroFamily::Arch);
        let plan = build_setup_plan(&p);
        assert!(!plan.package_labels.contains(&"paru".to_owned()));
        let note = plan.manual_aur_note.expect("manual aur note");
        assert!(note.contains("makepkg -si"));
        assert!(!note.contains("| sh"));
    }

    #[test]
    fn setup_plan_for_debian_fedora_suse_alpine_requests_flatpak_and_helpers() {
        for (fam, expected_prog) in [
            (DistroFamily::Debian, "apt-get"),
            (DistroFamily::Fedora, "dnf"),
            (DistroFamily::OpenSuse, "zypper"),
            (DistroFamily::Alpine, "apk"),
        ] {
            let p = base_probe(fam);
            let plan = build_setup_plan(&p);
            let cmd = plan.package_cmd.expect("package cmd");
            if fam == DistroFamily::Fedora {
                assert!(cmd.program == "dnf" || cmd.program == "dnf5");
            } else {
                assert_eq!(cmd.program, expected_prog);
            }
            assert!(plan.package_labels.contains(&"flatpak".to_owned()));
            assert!(plan.add_flathub_user);
        }
    }

    #[test]
    fn setup_plan_skips_installed_items_and_existing_config() {
        let mut p = base_probe(DistroFamily::Arch);
        p.has_expac = true;
        p.has_checkupdates = true;
        p.has_curl = true;
        p.has_gzip = true;
        p.has_paru = true;
        p.has_flatpak = true;
        p.has_flathub_user = true;
        p.config_exists = true;
        let plan = build_setup_plan(&p);
        assert!(plan.package_cmd.is_none());
        assert!(plan.manual_aur_note.is_none());
        assert!(!plan.add_flathub_user);
        assert!(!plan.init_config);
    }

    #[test]
    fn setup_plan_skips_up_to_date_completions() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut p = base_probe(DistroFamily::Arch);
        p.has_expac = true;
        p.has_checkupdates = true;
        p.has_curl = true;
        p.has_gzip = true;
        p.has_paru = true;
        p.has_flatpak = true;
        p.has_flathub_user = true;
        p.config_exists = true;
        p.data_home = Some(dir.path().to_path_buf());
        p.shells = vec![CompletionShell::Zsh, CompletionShell::Bash];

        let zsh_dest = completion_dest(dir.path(), CompletionShell::Zsh);
        fs::create_dir_all(zsh_dest.parent().unwrap()).unwrap();
        fs::write(
            &zsh_dest,
            completion_script(CompletionShell::Zsh, true, true),
        )
        .unwrap();

        let plan = build_setup_plan(&p);
        assert_eq!(plan.completions_up_to_date, vec![CompletionShell::Zsh]);
        assert_eq!(plan.completions.len(), 1);
        assert_eq!(plan.completions[0].0, CompletionShell::Bash);
        assert!(!plan.completions[0].2);
    }

    #[test]
    fn legacy_rc_line_matcher_and_atomic_removal_are_strict() {
        assert!(is_legacy_rig_completion_line(
            "eval \"$(rig completions zsh)\""
        ));
        assert!(is_legacy_rig_completion_line(
            "source <(rig completions bash)"
        ));
        assert!(is_legacy_rig_completion_line(
            "rig completions fish | source"
        ));
        assert!(is_legacy_rig_completion_line(
            "source ~/.local/share/zsh/site-functions/_rig"
        ));
        assert!(!is_legacy_rig_completion_line(
            "# eval \"$(rig completions zsh)\""
        ));
        assert!(!is_legacy_rig_completion_line("alias r='rig'"));
        assert!(!is_legacy_rig_completion_line("echo rig completions zsh"));

        let dir = tempfile::TempDir::new().unwrap();
        let rc = dir.path().join(".zshrc");
        fs::write(
            &rc,
            "# keep comment\nalias r='rig'\neval \"$(rig completions zsh)\"\nexport FOO=1\n",
        )
        .unwrap();
        let found = scan_rc_file_for_legacy_lines(&rc).expect("legacy line");
        assert_eq!(found.lines.len(), 1);
        assert_eq!(found.lines[0].0, 3);
        remove_lines_from_file_atomic(&rc, &[3]).unwrap();
        assert_eq!(
            fs::read_to_string(&rc).unwrap(),
            "# keep comment\nalias r='rig'\nexport FOO=1\n"
        );
    }

    #[test]
    fn setup_plan_marks_drifted_completion_as_overwrite() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut p = base_probe(DistroFamily::Arch);
        p.has_expac = true;
        p.has_checkupdates = true;
        p.has_curl = true;
        p.has_gzip = true;
        p.has_paru = true;
        p.has_flatpak = true;
        p.has_flathub_user = true;
        p.config_exists = true;
        p.data_home = Some(dir.path().to_path_buf());
        p.shells = vec![CompletionShell::Zsh];

        let zsh_dest = completion_dest(dir.path(), CompletionShell::Zsh);
        fs::create_dir_all(zsh_dest.parent().unwrap()).unwrap();
        fs::write(&zsh_dest, "#compdef rig\nold v1\n").unwrap();

        let plan = build_setup_plan(&p);
        assert_eq!(plan.completions.len(), 1);
        assert_eq!(plan.completions[0].0, CompletionShell::Zsh);
        assert!(plan.completions[0].2, "should flag overwrite=true");
    }

    #[test]
    fn detect_distro_family_covers_all_os_release_and_binary_fallbacks() {
        let mk_os = |id: &str, id_like: &str| OsReleaseInfo {
            id: id.to_owned(),
            id_like: id_like.split_whitespace().map(str::to_owned).collect(),
        };
        assert_eq!(
            detect_distro_family(&mk_os("cachyos", "arch"), false, false, false, false, false),
            DistroFamily::Arch
        );
        assert_eq!(
            detect_distro_family(&mk_os("unknown", ""), true, false, false, false, false),
            DistroFamily::Arch
        );
        assert_eq!(
            detect_distro_family(
                &mk_os("ubuntu", "debian"),
                false,
                false,
                false,
                false,
                false
            ),
            DistroFamily::Debian
        );
        assert_eq!(
            detect_distro_family(&mk_os("unknown", ""), false, true, false, false, false),
            DistroFamily::Debian
        );
        assert_eq!(
            detect_distro_family(&mk_os("fedora", ""), false, false, false, false, false),
            DistroFamily::Fedora
        );
        assert_eq!(
            detect_distro_family(&mk_os("rocky", "rhel"), false, false, true, false, false),
            DistroFamily::Fedora
        );
        assert_eq!(
            detect_distro_family(
                &mk_os("opensuse-tumbleweed", "opensuse"),
                false,
                false,
                false,
                false,
                false
            ),
            DistroFamily::OpenSuse
        );
        assert_eq!(
            detect_distro_family(&mk_os("unknown", ""), false, false, false, true, false),
            DistroFamily::OpenSuse
        );
        assert_eq!(
            detect_distro_family(&mk_os("alpine", ""), false, false, false, false, false),
            DistroFamily::Alpine
        );
        assert_eq!(
            detect_distro_family(&mk_os("unknown", ""), false, false, false, false, true),
            DistroFamily::Alpine
        );
        assert_eq!(
            detect_distro_family(&mk_os("nixos", ""), false, false, false, false, false),
            DistroFamily::Unknown
        );
        assert_eq!(DistroFamily::OpenSuse.as_str(), "openSUSE");
        assert_eq!(DistroFamily::Unknown.as_str(), "Linux (unknown)");
    }

    #[test]
    fn setup_plan_yay_in_repo_unknown_family_and_summary_printers() {
        let mut yay_probe = base_probe(DistroFamily::Arch);
        yay_probe.yay_in_repo = true;
        let yay_plan = build_setup_plan(&yay_probe);
        assert!(yay_plan.package_labels.contains(&"yay".to_owned()));
        assert!(yay_plan.manual_aur_note.is_none());
        print_probe_summary(&yay_probe, true);
        print_plan_summary(&yay_plan, true);

        let mut have_yay = base_probe(DistroFamily::Arch);
        have_yay.has_yay = true;
        print_probe_summary(&have_yay, true);

        let mut unk = base_probe(DistroFamily::Unknown);
        unk.shells.clear();
        let unk_plan = build_setup_plan(&unk);
        assert!(unk_plan.package_cmd.is_none());
        print_probe_summary(&unk, true);
        print_plan_summary(&unk_plan, true);
    }

    #[test]
    fn completion_file_detection_rc_scanning_and_symlink_safety() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let zsh_c = dir.path().join("_rig");
        fs::write(&zsh_c, "#compdef rig\nrig __complete\n").unwrap();
        assert!(is_rig_completion_file(CompletionShell::Zsh, &zsh_c));
        let bash_c = dir.path().join("rig.bash");
        fs::write(&bash_c, "_rig_completions() { rig __complete; }\n").unwrap();
        assert!(is_rig_completion_file(CompletionShell::Bash, &bash_c));
        let fish_c = dir.path().join("rig.fish");
        fs::write(&fish_c, "function __rig_complete_args; end\n").unwrap();
        assert!(is_rig_completion_file(CompletionShell::Fish, &fish_c));
        let other = dir.path().join("other");
        fs::write(&other, "# not rig\n").unwrap();
        assert!(!is_rig_completion_file(CompletionShell::Zsh, &other));
        assert!(!is_rig_completion_file(
            CompletionShell::Bash,
            &dir.path().join("missing")
        ));

        let home = dir.path().join("home");
        let cfg = dir.path().join("cfg");
        let zdot = dir.path().join("zdot");
        fs::create_dir_all(cfg.join("fish")).unwrap();
        fs::create_dir_all(&zdot).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(zdot.join(".zshrc"), ". ~/.zfunc/_rig\n").unwrap();
        fs::write(home.join(".bashrc"), "source <(rig completions bash)\n").unwrap();
        fs::write(
            cfg.join("fish/config.fish"),
            "rig completions fish | source\n",
        )
        .unwrap();
        let scanned = scan_legacy_rc_lines(Some(&home), Some(&cfg), Some(&zdot));
        assert_eq!(scanned.len(), 3);

        // Preserve mode on atomic rewrite and refuse symlinks.
        let rc = home.join(".bashrc");
        fs::set_permissions(&rc, fs::Permissions::from_mode(0o640)).unwrap();
        remove_lines_from_file_atomic(&rc, &[1]).unwrap();
        assert_eq!(
            fs::metadata(&rc).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let sym = home.join("symrc");
        std::os::unix::fs::symlink(&rc, &sym).unwrap();
        assert!(remove_lines_from_file_atomic(&sym, &[1]).is_err());

        assert!(is_under_user_roots(
            &home.join("x"),
            Some(&home),
            None,
            None
        ));
        assert!(!is_under_user_roots(
            Path::new("/usr/share/zsh/_rig"),
            Some(&home),
            Some(&dir.path().join("share")),
            Some(&cfg)
        ));
    }
}
