use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rig_backends::CommandSpec;
use rig_core::{Config, format_bytes_iec};
use rig_exec::{PtyCommandSpec, find_in_path};
use rig_tui::scan_pkgbuild_notes;
use tempfile::TempDir;

use crate::catalog_service::{HostBackends, spawn_and_stream_pty, wrap_command_with_privilege};
use crate::cli_style::{
    BOLD_CYAN, BOLD_YELLOW, CYAN, DIM, eprintln_error, fmt_cancelled, fmt_heading, fmt_kv,
    fmt_note_line, fmt_ok_line, fmt_prompt, paint, stderr_styled, stdout_styled,
};
use crate::local_apps::{self, AppInstallOpts, LocalAppKind};
use crate::ops::{
    HistoryEntry, clear_active_run_marker, now_unix_secs, record_tx_history,
    write_active_run_marker,
};
use crate::paths::AppPaths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTargetKind {
    Deb,
    Rpm,
    ArchPkg,
    Pkgbuild,
    FlatpakBundle,
    FlatpakRef,
    AppImage,
    Tarball,
    ExportManifest,
}

impl LocalTargetKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::ArchPkg => "pacman-pkg",
            Self::Pkgbuild => "pkgbuild",
            Self::FlatpakBundle => "flatpak-bundle",
            Self::FlatpakRef => "flatpakref",
            Self::AppImage => "appimage",
            Self::Tarball => "tarball",
            Self::ExportManifest => "export-manifest",
        }
    }
}

/// Classifies a CLI `rig install` argument as a local package/archive path when appropriate.
/// Never intercepts regular repo names like `ripgrep`, `extra/ripgrep`, `aur/paru`, or `flatpak/org.app`.
#[must_use]
pub fn classify_local_target(raw: &str) -> Option<LocalTargetKind> {
    if raw.starts_with("aur/") || raw.starts_with("flatpak/") || raw.starts_with("snap/") {
        return None;
    }
    let is_explicit_path = raw.starts_with("./") || raw.starts_with("../") || raw.starts_with('/');
    let path = Path::new(raw);
    if !is_explicit_path && !path.exists() {
        return None;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = file_name.to_ascii_lowercase();

    if file_name == "PKGBUILD" || lower.ends_with(".pkgbuild") {
        return Some(LocalTargetKind::Pkgbuild);
    }
    if path.is_dir() && path.join("PKGBUILD").is_file() {
        return Some(LocalTargetKind::Pkgbuild);
    }
    if lower.ends_with(".deb") {
        return Some(LocalTargetKind::Deb);
    }
    if lower.ends_with(".rpm") {
        return Some(LocalTargetKind::Rpm);
    }
    if lower.ends_with(".pkg.tar.zst")
        || lower.ends_with(".pkg.tar.xz")
        || lower.ends_with(".pkg.tar.gz")
        || lower.ends_with(".pkg.tar")
    {
        return Some(LocalTargetKind::ArchPkg);
    }
    if lower.ends_with(".flatpak") {
        return Some(LocalTargetKind::FlatpakBundle);
    }
    if lower.ends_with(".flatpakref") {
        return Some(LocalTargetKind::FlatpakRef);
    }
    if lower.ends_with(".json") {
        return Some(LocalTargetKind::ExportManifest);
    }
    match local_apps::detect_local_app_kind(path) {
        Some(LocalAppKind::AppImage) => Some(LocalTargetKind::AppImage),
        Some(LocalAppKind::Tarball) => Some(LocalTargetKind::Tarball),
        None => None,
    }
}

fn confirm_simple(prompt: &str) -> color_eyre::Result<bool> {
    if !io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{}", fmt_prompt(prompt, "[y/N]", stderr_styled()));
    let _ = io::stderr().flush();
    let mut ans = String::new();
    io::stdin().lock().read_line(&mut ans)?;
    Ok(matches!(
        ans.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn run_readonly_cmd(program: &str, args: &[&str]) -> Option<(i32, String, String)> {
    let bin = find_in_path(program)?;
    let out = Command::new(bin)
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .ok()?;
    Some((
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

async fn run_backend_pty(
    cmd: &CommandSpec,
    cfg: &Config,
    no_color: bool,
    interactive: bool,
) -> color_eyre::Result<i32> {
    let (pty_spec, _) = wrap_command_with_privilege(
        cmd,
        cfg,
        None,
        cfg.general.scrollback_rows,
        no_color,
        crossterm::terminal::size().unwrap_or((100, 30)),
    )
    .map_err(|e| color_eyre::eyre::eyre!(e))?;
    spawn_and_stream_pty(pty_spec, interactive, None).await
}

#[derive(Debug, Clone, Copy)]
pub struct LocalInstallOpts {
    pub dry_run: bool,
    pub yes: bool,
    pub no_color: bool,
}

/// Installs one local package file, `PKGBUILD`, AppImage, or tarball via its matching backend.
pub async fn install_local_target(
    raw_path: &str,
    kind: LocalTargetKind,
    backends: &HostBackends,
    cfg: &Config,
    app_paths: &AppPaths,
    opts: LocalInstallOpts,
) -> color_eyre::Result<i32> {
    let LocalInstallOpts {
        dry_run,
        yes,
        no_color,
    } = opts;
    match kind {
        LocalTargetKind::AppImage | LocalTargetKind::Tarball => {
            return local_apps::install_local_app(
                Path::new(raw_path),
                app_paths,
                AppInstallOpts {
                    name: None,
                    bin_name: None,
                    exec_rel: None,
                    version_label: None,
                    no_link: false,
                    no_desktop: false,
                    dry_run,
                    yes,
                },
            );
        }
        _ => {}
    }

    let abs_path = match fs::canonicalize(raw_path) {
        Ok(p) => p,
        Err(err) => {
            eprintln_error(&format!("Local package path not found '{raw_path}': {err}"));
            return Ok(1);
        }
    };
    let styled = stdout_styled();
    let abs_str = abs_path.to_string_lossy().into_owned();
    let file_size = fs::metadata(&abs_path).ok().map(|m| m.len());
    let state_dir = app_paths.state_dir.as_deref();

    let exit_code = match kind {
        LocalTargetKind::Deb => {
            if backends.apt.is_none() {
                eprintln_error(
                    ".deb files require an APT/Debian/Ubuntu host (apt-get not detected on this system).",
                );
                return Ok(1);
            }
            println!(
                "{}",
                fmt_heading(
                    if dry_run {
                        "Local .deb install plan (dry-run)"
                    } else {
                        "Local .deb install plan"
                    },
                    styled
                )
            );
            println!("{}", fmt_kv("  ", "file", 10, &abs_str, styled));
            if let Some(sz) = file_size {
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "size",
                        10,
                        &format_bytes_iec(rig_core::ByteSize(sz)),
                        styled
                    )
                );
            }
            if let Some((0, meta, _)) = run_readonly_cmd(
                "dpkg-deb",
                &[
                    "-f",
                    &abs_str,
                    "Package",
                    "Version",
                    "Architecture",
                    "Description",
                ],
            ) {
                for line in meta.lines().filter(|l| !l.trim().is_empty()) {
                    println!("  {}", paint(line, CYAN, styled));
                }
            }
            if let Some((sim_rc, sim_out, sim_err)) =
                run_readonly_cmd("apt-get", &["-s", "install", "--", &abs_str])
            {
                if sim_rc != 0 {
                    eprintln_error(&format!("APT dry-run failed:\n{}", sim_err.trim()));
                    return Ok(sim_rc);
                }
                for line in sim_out.lines().filter(|l| {
                    l.starts_with("Inst ") || l.starts_with("Remv ") || l.starts_with("Conf ")
                }) {
                    println!("  {}", paint(line, DIM, styled));
                }
            }
            if dry_run {
                return Ok(0);
            }
            if !yes
                && !confirm_simple(&format!(
                    "Install .deb via apt-get ({})?",
                    abs_path.file_name().unwrap_or_default().to_string_lossy()
                ))?
            {
                println!("{}", fmt_cancelled(styled));
                return Ok(10);
            }
            let mut args = vec!["install".to_owned()];
            if yes {
                args.push("-y".to_owned());
            }
            args.push("--".to_owned());
            args.push(abs_str.clone());
            let cmd = CommandSpec {
                program: "/usr/bin/apt-get".to_owned(),
                args,
                env: Vec::new(),
                needs_root: true,
            };
            write_active_run_marker(state_dir, &format!("install-local: {abs_str}"));
            let rc = run_backend_pty(&cmd, cfg, no_color, !yes).await?;
            clear_active_run_marker(state_dir);
            rc
        }
        LocalTargetKind::Rpm => {
            let is_dnf = backends.dnf.is_some();
            let is_zypper = backends.zypper.is_some();
            if !is_dnf && !is_zypper {
                eprintln_error(".rpm files require a Fedora/RHEL (dnf) or openSUSE (zypper) host.");
                return Ok(1);
            }
            println!(
                "{}",
                fmt_heading(
                    if dry_run {
                        "Local .rpm install plan (dry-run)"
                    } else {
                        "Local .rpm install plan"
                    },
                    styled
                )
            );
            println!("{}", fmt_kv("  ", "file", 10, &abs_str, styled));
            if let Some(sz) = file_size {
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "size",
                        10,
                        &format_bytes_iec(rig_core::ByteSize(sz)),
                        styled
                    )
                );
            }
            if let Some((0, meta, _)) = run_readonly_cmd(
                "rpm",
                &[
                    "-qp",
                    "--queryformat",
                    "Name: %{NAME}\nVersion: %{VERSION}-%{RELEASE}\nArch: %{ARCH}\nSummary: %{SUMMARY}\n",
                    &abs_str,
                ],
            ) {
                for line in meta.lines().filter(|l| !l.trim().is_empty()) {
                    println!("  {}", paint(line, CYAN, styled));
                }
            }
            let (prog, preview_args, mut install_args): (String, Vec<String>, Vec<String>) =
                if let Some(dnf) = &backends.dnf {
                    let p = if dnf.flavor() == rig_backends::DnfFlavor::Dnf5 {
                        "dnf5".to_owned()
                    } else {
                        "dnf".to_owned()
                    };
                    (
                        p,
                        vec![
                            "install".to_owned(),
                            "--assumeno".to_owned(),
                            abs_str.clone(),
                        ],
                        vec!["install".to_owned(), abs_str.clone()],
                    )
                } else {
                    (
                        "zypper".to_owned(),
                        vec![
                            "--non-interactive".to_owned(),
                            "install".to_owned(),
                            "--dry-run".to_owned(),
                            abs_str.clone(),
                        ],
                        vec!["install".to_owned(), abs_str.clone()],
                    )
                };
            let preview_refs: Vec<&str> = preview_args.iter().map(String::as_str).collect();
            if let Some((_, sim_out, _)) = run_readonly_cmd(&prog, &preview_refs) {
                for line in sim_out.lines().take(25).filter(|l| !l.trim().is_empty()) {
                    println!("  {}", paint(line, DIM, styled));
                }
            }
            if dry_run {
                return Ok(0);
            }
            if !yes && !confirm_simple(&format!("Install .rpm via {prog}?"))? {
                println!("{}", fmt_cancelled(styled));
                return Ok(10);
            }
            if yes {
                if is_dnf {
                    install_args.insert(1, "-y".to_owned());
                } else {
                    install_args.insert(0, "--non-interactive".to_owned());
                }
            }
            let cmd = CommandSpec {
                program: prog.clone(),
                args: install_args,
                env: Vec::new(),
                needs_root: true,
            };
            write_active_run_marker(state_dir, &format!("install-local: {abs_str}"));
            let rc = run_backend_pty(&cmd, cfg, no_color, !yes).await?;
            clear_active_run_marker(state_dir);
            rc
        }
        LocalTargetKind::ArchPkg => {
            if backends.arch.is_none() {
                eprintln_error(
                    "Arch package archives (.pkg.tar.*) require pacman on an Arch-based host.",
                );
                return Ok(1);
            }
            println!(
                "{}",
                fmt_heading(
                    if dry_run {
                        "Local pacman package plan (dry-run)"
                    } else {
                        "Local pacman package plan"
                    },
                    styled
                )
            );
            println!("{}", fmt_kv("  ", "file", 10, &abs_str, styled));
            if let Some((0, meta, _)) = run_readonly_cmd("pacman", &["-Qpi", "--", &abs_str]) {
                for line in meta.lines().filter(|l| {
                    l.starts_with("Name")
                        || l.starts_with("Version")
                        || l.starts_with("Architecture")
                        || l.starts_with("Description")
                        || l.starts_with("Installed Size")
                }) {
                    println!("  {}", paint(line, CYAN, styled));
                }
            }
            if let Some((rc, out, err)) = run_readonly_cmd(
                "pacman",
                &["-Up", "--print-format", "%n %v %s", "--", &abs_str],
            ) {
                if rc != 0 {
                    let detail = err.trim();
                    if !detail.is_empty() {
                        eprintln_error(&format!("pacman dry-run failed: {detail}"));
                    } else {
                        eprintln_error(&format!("pacman dry-run failed (exit {rc})."));
                    }
                    return Ok(rc);
                }
                for line in out.lines().filter(|l| !l.trim().is_empty()) {
                    println!("  {}", paint(line, DIM, styled));
                }
            }
            if dry_run {
                return Ok(0);
            }
            if !yes && !confirm_simple("Install package archive via pacman -U?")? {
                println!("{}", fmt_cancelled(styled));
                return Ok(10);
            }
            let mut args = vec!["-U".to_owned()];
            if no_color {
                args.push("--color".to_owned());
                args.push("never".to_owned());
            }
            if yes {
                args.push("--noconfirm".to_owned());
            }
            args.push("--".to_owned());
            args.push(abs_str.clone());
            let cmd = CommandSpec {
                program: "/usr/bin/pacman".to_owned(),
                args,
                env: Vec::new(),
                needs_root: true,
            };
            write_active_run_marker(state_dir, &format!("install-local: {abs_str}"));
            let rc = run_backend_pty(&cmd, cfg, no_color, !yes).await?;
            clear_active_run_marker(state_dir);
            rc
        }
        LocalTargetKind::Pkgbuild => {
            if backends.arch.is_none() {
                eprintln_error("PKGBUILD builds require makepkg/pacman on an Arch-based host.");
                return Ok(1);
            }
            let Some(makepkg_bin) = find_in_path("makepkg") else {
                eprintln_error("makepkg not found in PATH.");
                return Ok(1);
            };
            if rustix::process::geteuid().is_root() {
                eprintln_error(
                    "Refusing to run makepkg as root. Run rig as your unprivileged user.",
                );
                return Ok(1);
            }
            let (pkgbuild_file, build_dir, _temp_dir) =
                resolve_pkgbuild_dir(&abs_path).map_err(|e| color_eyre::eyre::eyre!(e))?;
            let content = fs::read_to_string(&pkgbuild_file)?;
            let notes = scan_pkgbuild_notes(&content);

            println!(
                "{}",
                fmt_heading(
                    if dry_run {
                        "Local PKGBUILD review (dry-run)"
                    } else {
                        "Local PKGBUILD review"
                    },
                    styled
                )
            );
            println!("{}", fmt_kv("  ", "file", 10, &abs_str, styled));
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    "workdir",
                    10,
                    &build_dir.display().to_string(),
                    styled
                )
            );
            println!(
                "{}",
                fmt_note_line(
                    "PKGBUILD executes arbitrary shell code during build. Review before proceeding.",
                    styled
                )
            );
            for line in content.lines().take(60) {
                println!("  {}", paint(line, DIM, styled));
            }
            let total_lines = content.lines().count();
            if total_lines > 60 {
                println!(
                    "  {}",
                    paint(
                        &format!("... ({} more lines)", total_lines - 60),
                        DIM,
                        styled
                    )
                );
            }
            if !notes.is_empty() {
                println!("{}", fmt_heading("Static notes", styled));
                for n in notes {
                    println!(
                        "  {} line {}: {}",
                        paint("!", BOLD_YELLOW, styled),
                        n.lineno,
                        paint(n.label, BOLD_YELLOW, styled)
                    );
                }
            }
            if dry_run {
                return Ok(0);
            }
            if !yes
                && !confirm_simple("Build and install this PKGBUILD with `makepkg -si --needed`?")?
            {
                println!("{}", fmt_cancelled(styled));
                return Ok(10);
            }
            let mut spec = PtyCommandSpec::new(makepkg_bin.to_string_lossy().into_owned())
                .args(makepkg_args(yes));
            spec.cwd = Some(build_dir);
            spec.scrub_askpass_env = true;
            spec.no_color = no_color;
            spec.scrollback_rows = cfg.general.scrollback_rows;
            write_active_run_marker(state_dir, &format!("makepkg: {}", pkgbuild_file.display()));
            // Keep PTY stdin forwarding enabled in case makepkg invokes sudo for pacman -U.
            let rc = spawn_and_stream_pty(spec, true, None).await?;
            clear_active_run_marker(state_dir);
            rc
        }
        LocalTargetKind::FlatpakBundle | LocalTargetKind::FlatpakRef => {
            let Some(fp) = &backends.flatpak else {
                eprintln_error("Flatpak is not installed on this system.");
                return Ok(1);
            };
            let scope = cfg.general.flatpak_default_scope.as_str();
            let flag = if scope == "system" {
                "--system"
            } else {
                "--user"
            };
            let mode_flag = if kind == LocalTargetKind::FlatpakBundle {
                "--bundle"
            } else {
                "--from"
            };
            println!(
                "{}",
                fmt_heading(
                    if dry_run {
                        "Local Flatpak install plan (dry-run)"
                    } else {
                        "Local Flatpak install plan"
                    },
                    styled
                )
            );
            println!("{}", fmt_kv("  ", "file", 10, &abs_str, styled));
            println!(
                "{}",
                fmt_kv("  ", "scope", 10, &paint(scope, BOLD_CYAN, styled), styled)
            );
            if let Some(sz) = file_size {
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "size",
                        10,
                        &format_bytes_iec(rig_core::ByteSize(sz)),
                        styled
                    )
                );
            }
            if kind == LocalTargetKind::FlatpakRef
                && let Ok(raw_ref) = fs::read_to_string(&abs_path)
            {
                for line in raw_ref.lines() {
                    if line.starts_with("Name=")
                        || line.starts_with("Title=")
                        || line.starts_with("Url=")
                        || line.starts_with("RuntimeRepo=")
                    {
                        println!("  {}", paint(line, CYAN, styled));
                    }
                }
            }
            if dry_run {
                return Ok(0);
            }
            if !yes
                && !confirm_simple(&format!(
                    "Install Flatpak ({scope}) via flatpak install {mode_flag}?"
                ))?
            {
                println!("{}", fmt_cancelled(styled));
                return Ok(10);
            }
            let mut args = vec!["install".to_owned(), flag.to_owned(), mode_flag.to_owned()];
            if yes {
                args.push("-y".to_owned());
                args.push("--noninteractive".to_owned());
            }
            args.push(abs_str.clone());
            let cmd = CommandSpec {
                program: fp.binary_path().to_string_lossy().into_owned(),
                args,
                env: vec![
                    ("LC_ALL".to_owned(), "C".to_owned()),
                    ("LANG".to_owned(), "C".to_owned()),
                ],
                // Desktop polkit handles --system; --user needs no root.
                needs_root: false,
            };
            write_active_run_marker(state_dir, &format!("install-flatpak-file: {abs_str}"));
            let rc = run_backend_pty(&cmd, cfg, no_color, !yes).await?;
            clear_active_run_marker(state_dir);
            rc
        }
        LocalTargetKind::AppImage | LocalTargetKind::Tarball | LocalTargetKind::ExportManifest => {
            unreachable!()
        }
    };

    record_tx_history(
        state_dir,
        &HistoryEntry {
            timestamp_secs: now_unix_secs(),
            action: format!("install-{}", kind.as_str()),
            packages: vec![abs_str],
            exit_code: Some(exit_code),
            success: exit_code == 0,
        },
    );
    if exit_code == 0 {
        println!(
            "{}",
            fmt_ok_line(
                &format!("Installed local {} package.", kind.as_str()),
                styled
            )
        );
    }
    Ok(exit_code)
}

fn makepkg_args(yes: bool) -> Vec<String> {
    let mut args = vec!["-si".to_owned(), "--needed".to_owned()];
    if yes {
        args.push("--noconfirm".to_owned());
    }
    args
}

fn resolve_pkgbuild_dir(abs_path: &Path) -> Result<(PathBuf, PathBuf, Option<TempDir>), String> {
    if abs_path.is_dir() {
        let pb = abs_path.join("PKGBUILD");
        if !pb.is_file() {
            return Err(format!("No PKGBUILD found in {}", abs_path.display()));
        }
        return Ok((pb, abs_path.to_path_buf(), None));
    }
    if abs_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "PKGBUILD")
    {
        let parent = abs_path
            .parent()
            .ok_or_else(|| "PKGBUILD has no parent directory.".to_owned())?;
        return Ok((abs_path.to_path_buf(), parent.to_path_buf(), None));
    }
    // Stage renamed `*.pkgbuild` files into a private 0700 temp dir as `PKGBUILD`.
    let dir = tempfile::Builder::new()
        .prefix("rig-pkgbuild-")
        .tempdir()
        .map_err(|e| format!("Failed creating PKGBUILD staging dir: {e}"))?;
    let _ = fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700));
    let dest = dir.path().join("PKGBUILD");
    fs::copy(abs_path, &dest).map_err(|e| format!("Failed staging PKGBUILD: {e}"))?;
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    Ok((dest, dir.path().to_path_buf(), Some(dir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_explicit_local_package_paths_without_stealing_repo_names() {
        assert_eq!(
            classify_local_target("./foo.deb"),
            Some(LocalTargetKind::Deb)
        );
        assert_eq!(
            classify_local_target("/tmp/bar.rpm"),
            Some(LocalTargetKind::Rpm)
        );
        assert_eq!(
            classify_local_target("../pkg-1.0-1-x86_64.pkg.tar.zst"),
            Some(LocalTargetKind::ArchPkg)
        );
        assert_eq!(
            classify_local_target("./PKGBUILD"),
            Some(LocalTargetKind::Pkgbuild)
        );
        assert_eq!(
            classify_local_target("./my.pkgbuild"),
            Some(LocalTargetKind::Pkgbuild)
        );
        assert_eq!(
            classify_local_target("./app.flatpak"),
            Some(LocalTargetKind::FlatpakBundle)
        );
        assert_eq!(
            classify_local_target("./app.flatpakref"),
            Some(LocalTargetKind::FlatpakRef)
        );
        assert_eq!(
            classify_local_target("./Tool-1.2.3.AppImage"),
            Some(LocalTargetKind::AppImage)
        );
        assert_eq!(
            classify_local_target("./tool-1.2.3.tar.gz"),
            Some(LocalTargetKind::Tarball)
        );
        // Never hijack repo or explicit-source identifiers.
        assert_eq!(classify_local_target("ripgrep"), None);
        assert_eq!(classify_local_target("extra/ripgrep"), None);
        assert_eq!(classify_local_target("aur/paru"), None);
        assert_eq!(classify_local_target("flatpak/org.gnome.Calculator"), None);
        assert_eq!(classify_local_target("snap/hello-world"), None);
        assert_eq!(
            classify_local_target("./TOOL.DEB"),
            Some(LocalTargetKind::Deb)
        );
        assert_eq!(
            classify_local_target("./TOOL.RPM"),
            Some(LocalTargetKind::Rpm)
        );
        assert_eq!(
            classify_local_target("./a.tar.xz"),
            Some(LocalTargetKind::Tarball)
        );
        assert_eq!(
            classify_local_target("./a.tbz2"),
            Some(LocalTargetKind::Tarball)
        );
    }

    #[test]
    fn resolves_dir_literal_pkgbuild_and_rejects_dir_without_pkgbuild() {
        let tmp = TempDir::new().unwrap();
        assert!(resolve_pkgbuild_dir(tmp.path()).is_err());
        let pb = tmp.path().join("PKGBUILD");
        fs::write(&pb, "pkgname=ok\n").unwrap();
        let (found_pb, found_dir, guard) = resolve_pkgbuild_dir(tmp.path()).unwrap();
        assert_eq!(found_pb, pb);
        assert_eq!(found_dir, tmp.path());
        assert!(guard.is_none());

        let (file_pb, file_dir, file_guard) = resolve_pkgbuild_dir(&pb).unwrap();
        assert_eq!(file_pb, pb);
        assert_eq!(file_dir, tmp.path());
        assert!(file_guard.is_none());
    }

    #[test]
    fn resolves_renamed_pkgbuild_into_private_staging_dir() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("demo.pkgbuild");
        fs::write(&src, "pkgname=demo\npkgver=1.0\n").unwrap();
        let (pb, dir, _guard) = resolve_pkgbuild_dir(&src).unwrap();
        assert_eq!(pb.file_name().unwrap(), "PKGBUILD");
        assert_eq!(pb.parent().unwrap(), dir.as_path());
        assert!(fs::read_to_string(&pb).unwrap().contains("pkgname=demo"));
    }

    #[test]
    fn makepkg_args_adds_noconfirm_only_when_yes_is_set() {
        assert_eq!(makepkg_args(false), vec!["-si", "--needed"]);
        assert_eq!(makepkg_args(true), vec!["-si", "--needed", "--noconfirm"]);
    }

    #[test]
    fn local_target_kind_as_str_and_extra_extensions() {
        assert_eq!(LocalTargetKind::Deb.as_str(), "deb");
        assert_eq!(LocalTargetKind::Rpm.as_str(), "rpm");
        assert_eq!(LocalTargetKind::ArchPkg.as_str(), "pacman-pkg");
        assert_eq!(LocalTargetKind::Pkgbuild.as_str(), "pkgbuild");
        assert_eq!(LocalTargetKind::FlatpakBundle.as_str(), "flatpak-bundle");
        assert_eq!(LocalTargetKind::FlatpakRef.as_str(), "flatpakref");
        assert_eq!(LocalTargetKind::AppImage.as_str(), "appimage");
        assert_eq!(LocalTargetKind::Tarball.as_str(), "tarball");
        assert_eq!(LocalTargetKind::ExportManifest.as_str(), "export-manifest");

        for (p, exp) in [
            ("./pkg.pkg.tar.xz", Some(LocalTargetKind::ArchPkg)),
            ("./pkg.pkg.tar.gz", Some(LocalTargetKind::ArchPkg)),
            ("./pkg.pkg.tar", Some(LocalTargetKind::ArchPkg)),
            ("./app.txz", Some(LocalTargetKind::Tarball)),
            ("./app.tzst", Some(LocalTargetKind::Tarball)),
            ("./app.tar", Some(LocalTargetKind::Tarball)),
            ("./backup.json", Some(LocalTargetKind::ExportManifest)),
            ("./app.unknown", None),
        ] {
            assert_eq!(classify_local_target(p), exp, "path {p}");
        }
        // Directory containing PKGBUILD classifies as Pkgbuild; empty dir classifies as None.
        let tmp = TempDir::new().unwrap();
        assert_eq!(classify_local_target(tmp.path().to_str().unwrap()), None);
        fs::write(tmp.path().join("PKGBUILD"), "pkgname=x\n").unwrap();
        assert_eq!(
            classify_local_target(tmp.path().to_str().unwrap()),
            Some(LocalTargetKind::Pkgbuild)
        );
    }

    #[tokio::test]
    async fn install_local_target_reports_missing_backends_and_dry_runs_cleanly() {
        use std::sync::Arc;

        let tmp = TempDir::new().unwrap();
        let deb = tmp.path().join("a.deb");
        let rpm = tmp.path().join("a.rpm");
        let pkg = tmp.path().join("a.pkg.tar.zst");
        let pb = tmp.path().join("PKGBUILD");
        let fp = tmp.path().join("a.flatpak");
        let fpref = tmp.path().join("a.flatpakref");
        for f in [&deb, &rpm, &pkg, &pb, &fp] {
            fs::write(f, "demo").unwrap();
        }
        fs::write(
            &fpref,
            "[Flatpak Ref]\nName=org.example.App\nTitle=Example\nUrl=https://example.invalid\nRuntimeRepo=https://example.invalid/rt\n",
        )
        .unwrap();

        let empty = HostBackends {
            arch: None,
            aur: None,
            apt: None,
            dnf: None,
            zypper: None,
            apk: None,
            flatpak: None,
            snap: None,
            aur_scoped: false,
        };
        let app_paths = AppPaths {
            config_file: None,
            themes_dir: None,
            cache_file: None,
            data_dir: Some(tmp.path().join("data")),
            state_dir: Some(tmp.path().join("state")),
            lock_file: None,
        };
        let opts = LocalInstallOpts {
            dry_run: true,
            yes: true,
            no_color: true,
        };
        let cfg = Config::default();

        // Missing backends fail honestly with exit code 1.
        for (p, k) in [
            (&deb, LocalTargetKind::Deb),
            (&rpm, LocalTargetKind::Rpm),
            (&pkg, LocalTargetKind::ArchPkg),
            (&pb, LocalTargetKind::Pkgbuild),
            (&fp, LocalTargetKind::FlatpakBundle),
            (&fpref, LocalTargetKind::FlatpakRef),
        ] {
            assert_eq!(
                install_local_target(p.to_str().unwrap(), k, &empty, &cfg, &app_paths, opts)
                    .await
                    .unwrap(),
                1,
                "expected missing backend error for {k:?}"
            );
        }

        // Mock Flatpak bundle & flatpakref dry-runs succeed without mutating system.
        let with_fp = HostBackends {
            flatpak: Some(Arc::new(rig_backends::FlatpakBackend::new(
                rig_backends::FlatpakBackendConfig {
                    flatpak_bin: tmp.path().join("flatpak"),
                },
            ))),
            ..empty.clone()
        };
        assert_eq!(
            install_local_target(
                fp.to_str().unwrap(),
                LocalTargetKind::FlatpakBundle,
                &with_fp,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            install_local_target(
                fpref.to_str().unwrap(),
                LocalTargetKind::FlatpakRef,
                &with_fp,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            0
        );

        // Missing file path fails with exit 1.
        assert_eq!(
            install_local_target(
                tmp.path().join("nope.deb").to_str().unwrap(),
                LocalTargetKind::Deb,
                &empty,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            1
        );

        // AppImage delegation dry-run works via install_local_target.
        let appimg = tmp.path().join("Tool-1.0.0.AppImage");
        fs::write(&appimg, "#!/bin/sh\necho hi\n").unwrap();
        assert_eq!(
            install_local_target(
                appimg.to_str().unwrap(),
                LocalTargetKind::AppImage,
                &empty,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            0
        );

        // Mock AptBackend/DnfBackend/ZypperBackend dry-runs run cleanly (even if host dpkg-deb/rpm absent).
        let with_apt = HostBackends {
            apt: Some(Arc::new(rig_backends::AptBackend::new(
                rig_backends::AptBackendConfig {
                    apt_get_bin: tmp.path().join("apt-get"),
                    apt_cache_bin: tmp.path().join("apt-cache"),
                    apt_mark_bin: None,
                    dpkg_query_bin: tmp.path().join("dpkg-query"),
                    status_file: tmp.path().join("status"),
                    lists_dir: tmp.path().join("lists"),
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty.clone()
        };
        let deb_rc = install_local_target(
            deb.to_str().unwrap(),
            LocalTargetKind::Deb,
            &with_apt,
            &cfg,
            &app_paths,
            opts,
        )
        .await
        .unwrap();
        if find_in_path("apt-get").is_some() {
            // On Debian/Ubuntu hosts (including CI), real apt-get -s rejects the 4-byte dummy .deb.
            assert_ne!(deb_rc, 0);
        } else {
            assert_eq!(deb_rc, 0);
        }

        let with_dnf = HostBackends {
            dnf: Some(Arc::new(rig_backends::DnfBackend::new(
                rig_backends::DnfBackendConfig {
                    dnf_bin: tmp.path().join("dnf5"),
                    rpm_bin: tmp.path().join("rpm"),
                    flavor: rig_backends::DnfFlavor::Dnf5,
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty.clone()
        };
        assert_eq!(
            install_local_target(
                rpm.to_str().unwrap(),
                LocalTargetKind::Rpm,
                &with_dnf,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            0
        );

        let with_zyp = HostBackends {
            zypper: Some(Arc::new(rig_backends::ZypperBackend::new(
                rig_backends::ZypperBackendConfig {
                    zypper_bin: tmp.path().join("zypper"),
                    rpm_bin: None,
                    lock_path: tmp.path().join("zypp.pid"),
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty
        };
        assert_eq!(
            install_local_target(
                rpm.to_str().unwrap(),
                LocalTargetKind::Rpm,
                &with_zyp,
                &cfg,
                &app_paths,
                opts
            )
            .await
            .unwrap(),
            0
        );
    }
}
