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

#[derive(Debug, Clone, Default)]
pub struct SetupPlan {
    pub package_cmd: Option<CommandSpec>,
    pub package_labels: Vec<String>,
    pub manual_aur_note: Option<String>,
    pub add_flathub_user: bool,
    pub init_config: bool,
    pub completions: Vec<(CompletionShell, PathBuf)>,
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

    let will_have_flatpak = probe.has_flatpak || pkgs.iter().any(|p| p == "flatpak");
    let add_flathub_user = will_have_flatpak && !probe.has_flathub_user;
    let init_config = probe.config_path.is_some() && !probe.config_exists;
    let completions = if let Some(data_home) = &probe.data_home {
        probe
            .shells
            .iter()
            .copied()
            .map(|sh| (sh, completion_dest(data_home, sh)))
            .collect()
    } else {
        Vec::new()
    };

    SetupPlan {
        package_cmd,
        package_labels: pkgs,
        manual_aur_note,
        add_flathub_user,
        init_config,
        completions,
    }
}

fn prompt_yes_no(question: &str, default_yes: bool) -> io::Result<bool> {
    let suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
    eprint!("{question} {suffix} ");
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

fn print_probe_summary(probe: &HostProbe) {
    let mark = |ok: bool| if ok { "ok" } else { "missing" };
    println!("rig setup");
    println!(
        "  OS          : {} ({})",
        probe.distro_name,
        probe.family.as_str()
    );
    if probe.family == DistroFamily::Arch {
        println!(
            "  Helpers     : expac [{}], checkupdates [{}], curl [{}], gzip [{}]",
            mark(probe.has_expac),
            mark(probe.has_checkupdates),
            mark(probe.has_curl),
            mark(probe.has_gzip),
        );
        let aur_status = if probe.has_paru {
            "paru [ok]".to_owned()
        } else if probe.has_yay {
            "yay [ok]".to_owned()
        } else if probe.paru_in_repo {
            "missing (paru available in official repos)".to_owned()
        } else if probe.yay_in_repo {
            "missing (yay available in official repos)".to_owned()
        } else {
            "missing (manual AUR build required)".to_owned()
        };
        println!("  AUR helper  : {aur_status}");
    } else {
        println!(
            "  Helpers     : curl [{}], gzip [{}]",
            mark(probe.has_curl),
            mark(probe.has_gzip)
        );
    }
    println!(
        "  Flatpak     : [{}]  flathub (user): [{}]",
        mark(probe.has_flatpak),
        mark(probe.has_flathub_user),
    );
    if let Some(cfg_path) = &probe.config_path {
        println!(
            "  Config      : {} [{}]",
            cfg_path.display(),
            if probe.config_exists {
                "exists"
            } else {
                "missing"
            }
        );
    }
    let sh_list = if probe.shells.is_empty() {
        "none detected".to_owned()
    } else {
        probe
            .shells
            .iter()
            .copied()
            .map(shell_name)
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("  Shells      : {sh_list}");
}

fn print_plan_summary(plan: &SetupPlan) {
    println!("\nSetup plan:");
    if let Some(cmd) = &plan.package_cmd {
        println!(
            "  - Install packages ({}): {} {}",
            plan.package_labels.join(", "),
            cmd.program,
            cmd.args.join(" ")
        );
    } else {
        println!("  - Packages: all recommended packages already installed");
    }
    if let Some(note) = &plan.manual_aur_note {
        println!("  - Manual note: {note}");
    }
    if plan.add_flathub_user {
        println!(
            "  - Add Flathub user remote: flatpak remote-add --user --if-not-exists flathub {FLATHUB_REPO_URL}"
        );
    }
    if plan.init_config {
        println!("  - Initialize default config.toml (existing config is never overwritten)");
    }
    for (sh, path) in &plan.completions {
        println!(
            "  - Install {} completion -> {}",
            shell_name(*sh),
            path.display()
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
    print_probe_summary(&probe);
    print_plan_summary(&plan);

    if dry_run {
        println!("\n(dry-run: no changes made)");
        return Ok(0);
    }

    if !yes && !io::stdin().is_terminal() {
        eprintln!(
            "\nerror: interactive setup requires a TTY. Re-run with --yes for defaults or --dry-run to preview."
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
            )?
        }
    } else {
        false
    };

    let do_flathub = if plan.add_flathub_user {
        if yes {
            true
        } else {
            prompt_yes_no("Add Flathub (--user, no root needed)?", true)?
        }
    } else {
        false
    };

    let do_config = if plan.init_config {
        if yes {
            true
        } else {
            prompt_yes_no("Create default config.toml?", true)?
        }
    } else {
        false
    };

    let mut chosen_completions = Vec::new();
    for (sh, path) in &plan.completions {
        let take = if yes {
            true
        } else {
            prompt_yes_no(
                &format!(
                    "Install {} completion to {}?",
                    shell_name(*sh),
                    path.display()
                ),
                true,
            )?
        };
        if take {
            chosen_completions.push((*sh, path.clone()));
        }
    }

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
                eprintln!("warning: adding Flathub user remote exited with {rc}");
            }
        } else {
            eprintln!("note: flatpak is still not in $PATH; skipped adding Flathub remote.");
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
            "Installed {} completion -> {}",
            shell_name(sh),
            dest.display()
        );
        if sh == CompletionShell::Zsh {
            wrote_zsh = true;
        }
    }
    if wrote_zsh {
        println!(
            "Tip: restart your shell (or rebuild your zsh compdump) to pick up updated completions."
        );
    }

    println!("\nSetup complete.");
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
}
