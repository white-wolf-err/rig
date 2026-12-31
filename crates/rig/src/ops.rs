use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rig_backends::{
    AUR_CATALOG_CACHE_FILE, AurHelperAvailability, CacheReadOutcome, CommandSpec,
    FLATPAK_CATALOG_CACHE_FILE, PacmanConfInfo, apt_reboot_required, load_catalog_validated,
    with_validated_archive_allow_stale,
};
use rig_core::{AurHelperMode, Config, LockStatus, TxRequest, format_bytes_iec};
use rig_exec::{detect_escalator, find_in_path, has_cached_credentials};
use rig_tui::{ColorDepth, IconSet};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{
    CliTxOpts, HostBackends, TargetRoute, classify_target_route, empty_prefix_error,
    load_or_sync_catalog, run_cli_non_arch_tx, run_cli_tx, spawn_and_stream_pty,
    wrap_command_with_privilege,
};
use crate::cli::ConfigCommand;
use crate::cli_style::{
    BOLD_CYAN, BOLD_GREEN, BOLD_MAGENTA, BOLD_WHITE, BOLD_YELLOW, CYAN, DIM, Tone, eprintln_error,
    eprintln_warning, fmt_cancelled, fmt_heading, fmt_history_row, fmt_kv, fmt_note_line,
    fmt_prompt, fmt_status, paint, stderr_styled, stdout_styled,
};
use crate::config_io::{load_config, save_aur_helper_preference};
use crate::paths::AppPaths;

const DEFAULT_CONFIG_TEMPLATE: &str = r#"# rig configuration file
[general]
# Built-in themes: terminal, tokyo-night, catppuccin-mocha, gruvbox-dark, nord, rose-pine, kanagawa-wave
theme = "terminal"
color = "auto"
icons = "auto"
reduced_motion = false
privilege_escalator = "auto"
sudo_askpass_mode = "pty"
# Opt-in non-interactive `sudo -n -v` keepalive during long mixed builds (never stores passwords)
sudo_loop = false
# Arch only: auto | paru | yay | none
aur_helper = "auto"
# Per-source catalog lookup policy: cached | live
aur_fetch_policy = "cached"
aur_eager_preload = false
flatpak_fetch_policy = "cached"
# Default scope for Flatpak installs: user | system
flatpak_default_scope = "user"
snap_fetch_policy = "cached"
# Freshness window (hours) for AUR/Flatpak catalog caches (1..=720)
cache_ttl_hours = 24
# Opt-in PKGBUILD review/diff before installing or upgrading AUR packages
pkgbuild_review = false
ignore_missing_aur_helper = false
ignore_missing_flatpak = false
terminal_progress = true
terminal_osc52 = true
scrollback_rows = 5000

[search]
smart_case = true
normalize_latin = true

[updates]
# Update-check schedule: off | weekly | twice-weekly | daily | "<systemd OnCalendar>"
schedule = "off"
notify = true
refresh_cache = true
guided_checklist = true
background_warmup = false
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub timestamp_secs: u64,
    pub action: String,
    pub packages: Vec<String>,
    pub exit_code: Option<i32>,
    pub success: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveRunMarker {
    pub timestamp_secs: u64,
    pub label: String,
    pub pid: u32,
}

/// Current UTC Unix timestamp in seconds.
#[must_use]
pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Formats a Unix epoch timestamp as UTC `YYYY-MM-DD HH:MM:SSZ` without extra dependencies.
#[must_use]
pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02}Z")
}

/// Builds a readable UTC ISO-like timestamp for `history.jsonl` and `rig.log`.
fn unix_now_secs() -> u64 {
    now_unix_secs()
}

fn ensure_state_dir(state_dir: &Path) {
    let _ = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state_dir);
}

/// Appends one completed transaction record to `$XDG_STATE_HOME/rig/history.jsonl` (`U-05`).
pub fn record_tx_history(state_dir: Option<&Path>, entry: &HistoryEntry) {
    let Some(dir) = state_dir else {
        return;
    };
    ensure_state_dir(dir);
    let path = dir.join("history.jsonl");
    let Ok(line) = serde_json::to_string(entry) else {
        return;
    };
    if let Ok(fd) = rustix::fs::open(
        &path,
        OFlags::CREATE | OFlags::APPEND | OFlags::WRONLY | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    ) {
        let mut f = File::from(fd);
        let _ = writeln!(f, "{line}");
    }
}

/// Writes `active_run.json` while a transaction is executing (`U-05` crash recovery marker).
pub fn write_active_run_marker(state_dir: Option<&Path>, label: &str) {
    let Some(dir) = state_dir else {
        return;
    };
    ensure_state_dir(dir);
    let path = dir.join("active_run.json");
    let marker = ActiveRunMarker {
        timestamp_secs: unix_now_secs(),
        label: label.to_owned(),
        pid: std::process::id(),
    };
    let Ok(payload) = serde_json::to_string(&marker) else {
        return;
    };
    if let Ok(fd) = rustix::fs::open(
        &path,
        OFlags::CREATE | OFlags::TRUNC | OFlags::WRONLY | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    ) {
        let mut f = File::from(fd);
        let _ = f.write_all(payload.as_bytes());
    }
}

pub fn clear_active_run_marker(state_dir: Option<&Path>) {
    let Some(dir) = state_dir else {
        return;
    };
    let _ = fs::remove_file(dir.join("active_run.json"));
}

/// Reads `active_run.json` when present and valid (`U-05`).
#[must_use]
pub fn read_active_run_marker(state_dir: Option<&Path>) -> Option<(PathBuf, ActiveRunMarker)> {
    let dir = state_dir?;
    let path = dir.join("active_run.json");
    let raw = fs::read_to_string(&path).ok()?;
    let marker: ActiveRunMarker = serde_json::from_str(&raw).ok()?;
    Some((path, marker))
}

/// Returns a warning message if a prior run crashed while executing a transaction (`U-05`).
#[must_use]
pub fn check_stale_active_run(state_dir: Option<&Path>) -> Option<String> {
    let (_, marker) = read_active_run_marker(state_dir)?;
    Some(format!(
        "Previous transaction '{}' (pid {}) ended unexpectedly; verify package state.",
        marker.label, marker.pid
    ))
}

/// Reads the previously saved PKGBUILD baseline for `name` (if any), refusing symlinks.
#[must_use]
pub fn read_pkgbuild_baseline(state_dir: Option<&Path>, name: &str) -> Option<String> {
    let dir = state_dir?;
    if !rig_backends::validate_aur_pkg_name(name) {
        return None;
    }
    let path = dir.join("pkgbuilds").join(format!("{name}.PKGBUILD"));
    let fd = rustix::fs::open(&path, OFlags::RDONLY | OFlags::NOFOLLOW, Mode::empty()).ok()?;
    let mut f = File::from(fd);
    let mut out = String::new();
    f.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Atomically persists a reviewed PKGBUILD baseline under `$XDG_STATE_HOME/rig/pkgbuilds/` (`0700`/`0600`).
pub fn save_pkgbuild_baseline(
    state_dir: Option<&Path>,
    name: &str,
    content: &str,
) -> io::Result<()> {
    let Some(dir) = state_dir else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no state directory available",
        ));
    };
    if !rig_backends::validate_aur_pkg_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid AUR package name '{name}'"),
        ));
    }
    let pb_dir = dir.join("pkgbuilds");
    ensure_state_dir(&pb_dir);
    let dest = pb_dir.join(format!("{name}.PKGBUILD"));
    let mut tmp = tempfile::Builder::new()
        .prefix(".pkgbuild.")
        .tempfile_in(&pb_dir)?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
    }
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(&dest).map_err(|e| e.error)?;
    Ok(())
}

/// Reads the most recent `limit` transaction records from `history.jsonl` (newest first).
#[must_use]
pub(crate) fn read_recent_history(state_dir: Option<&Path>, limit: usize) -> Vec<HistoryEntry> {
    if limit == 0 {
        return Vec::new();
    }
    state_dir
        .map(|d| d.join("history.jsonl"))
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|raw| {
            let mut all: Vec<HistoryEntry> = raw
                .lines()
                .filter_map(|l| serde_json::from_str::<HistoryEntry>(l).ok())
                .collect();
            if all.len() > limit {
                all = all.split_off(all.len() - limit);
            }
            all.reverse();
            all
        })
        .unwrap_or_default()
}

/// Reads recent transaction history from `history.jsonl`.
pub fn run_cli_history(
    state_dir: Option<&Path>,
    limit: usize,
    json_out: bool,
) -> color_eyre::Result<()> {
    let entries = read_recent_history(state_dir, limit);

    if json_out {
        let formatted: Vec<_> = entries
            .iter()
            .map(|e| {
                json!({
                    "timestamp_secs": e.timestamp_secs,
                    "timestamp_utc": format_unix_utc(e.timestamp_secs),
                    "action": e.action,
                    "packages": e.packages,
                    "exit_code": e.exit_code,
                    "success": e.success,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "entries": formatted }))?
        );
        return Ok(());
    }

    if entries.is_empty() {
        println!(
            "{}",
            paint("No transactions recorded yet.", DIM, stdout_styled())
        );
        return Ok(());
    }
    let styled = stdout_styled();
    for e in entries {
        let ts = format_unix_utc(e.timestamp_secs);
        let pkgs = if e.packages.is_empty() {
            "-".to_owned()
        } else {
            e.packages.join(", ")
        };
        let exit_str = match e.exit_code {
            Some(c) => c.to_string(),
            None => "none".to_owned(),
        };
        println!(
            "{}",
            fmt_history_row(&ts, e.success, &e.action, &pkgs, &exit_str, styled)
        );
    }
    Ok(())
}

/// Reads package names from stdin when `-` is passed (`U-07`).
pub fn expand_stdin_targets(targets: &[String]) -> color_eyre::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut read_stdin = false;
    for t in targets {
        if t == "-" {
            if read_stdin {
                continue;
            }
            read_stdin = true;
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            for line in buf.lines() {
                let clean = line.split('#').next().unwrap_or("").trim();
                if !clean.is_empty() {
                    out.push(clean.to_owned());
                }
            }
        } else {
            out.push(t.clone());
        }
    }
    Ok(out)
}

pub(crate) fn dir_regular_file_bytes(dir: &Path, suffix: Option<&str>) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(suf) = suffix
            && !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(suf))
        {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() && suffix.is_none() {
                total = total.saturating_add(dir_regular_file_bytes(&p, None));
            }
        }
    }
    total
}

fn count_pacnew_in_etc() -> usize {
    let Ok(entries) = fs::read_dir("/etc") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.ends_with(".pacnew") || s.ends_with(".pacsave") {
            count += 1;
        }
    }
    count
}

fn probe_sudo_version() -> Option<String> {
    let bin = find_in_path("sudo")?;
    let out = Command::new(bin).arg("--version").output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|s| s.trim().to_owned())?;
    (!line.is_empty()).then_some(line)
}

fn probe_dpkg_audit_clean() -> Option<bool> {
    let bin = find_in_path("dpkg")?;
    let out = Command::new(bin).arg("--audit").output().ok()?;
    Some(out.status.success() && out.stdout.trim_ascii().is_empty())
}

/// Runs `rig doctor [--json]` reporting honest system, backend, lock, privilege, cache, and terminal diagnostics (`C-05`).
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_doctor(
    backends: &HostBackends,
    cfg: &Config,
    cfg_warning: Option<&str>,
    app_paths: &AppPaths,
    distro: &str,
    color_depth: ColorDepth,
    icons: IconSet,
    is_arch: bool,
    json_out: bool,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let registry = backends.to_registry();
    let mut backend_reports = Vec::new();
    let mut lock_reports = Vec::new();
    for b in registry.list() {
        let det = b.detect(&cancel).await;
        let lock = b.check_locks();
        backend_reports.push(json!({
            "id": b.id().to_string(),
            "available": det.available,
            "version": det.version,
        }));
        let lock_str = match lock {
            LockStatus::Unlocked => "unlocked".to_owned(),
            LockStatus::Locked {
                holder_pid,
                holder_cmd,
                ..
            } => format!("locked (pid={holder_pid:?}, cmd={holder_cmd:?})"),
            LockStatus::Unknown { reason, .. } => format!("unknown ({reason})"),
        };
        lock_reports.push(json!({
            "backend": b.id().to_string(),
            "status": lock_str,
        }));
    }

    let escalator = detect_escalator(cfg.general.privilege_escalator);
    let cached_cred = escalator.is_some_and(has_cached_credentials);
    let sudo_ver = probe_sudo_version();
    let sudo_note = crate::doctor::sudo_timestamp_note(escalator, cached_cred);
    let network_diag = crate::doctor::probe_network_status();
    let completions_diag = crate::doctor::diagnose_completions(is_arch, backends.flatpak.is_some());
    let now = crate::doctor::current_time();
    let aur_avail = if is_arch {
        AurHelperAvailability::probe()
    } else {
        AurHelperAvailability::default()
    };
    let pacman_conf = is_arch.then(PacmanConfInfo::probe_system);
    let pacnew_count = is_arch.then(count_pacnew_in_etc);
    let dpkg_clean = backends
        .apt
        .is_some()
        .then(probe_dpkg_audit_clean)
        .flatten();
    let reboot_req = backends.apt.is_some().then(apt_reboot_required);

    let cache_status = match app_paths.cache_file.as_deref() {
        Some(path) => {
            let stamps = backends.primary_source_stamps();
            let age_secs = crate::doctor::file_age_secs(path, now);
            match load_catalog_validated(path, &stamps) {
                CacheReadOutcome::Hit(cat) => {
                    let sz = fs::metadata(path).map_or(0, |m| m.len());
                    json!({
                        "status": "valid",
                        "path": path,
                        "bytes": sz,
                        "packages": cat.packages.len(),
                        "age_secs": age_secs,
                    })
                }
                CacheReadOutcome::Miss(reason) => {
                    json!({
                        "status": format!("miss ({reason:?})"),
                        "path": path,
                        "age_secs": age_secs,
                    })
                }
            }
        }
        None => json!({ "status": "disabled" }),
    };

    let optional_cache_info = |file_name: &str| -> serde_json::Value {
        let Some(p) = app_paths
            .cache_file
            .as_deref()
            .and_then(|c| c.parent())
            .map(|d| d.join(file_name))
        else {
            return json!({ "status": "disabled" });
        };
        if !p.is_file() {
            return json!({ "status": "not cached", "path": p });
        }
        let sz = fs::metadata(&p).map_or(0, |m| m.len());
        let age_secs = crate::doctor::file_age_secs(&p, now);
        match with_validated_archive_allow_stale(&p, |a| a.catalog.packages.len()) {
            Some(count) => json!({
                "status": "valid",
                "path": p,
                "bytes": sz,
                "packages": count,
                "age_secs": age_secs,
            }),
            None => json!({
                "status": "invalid",
                "path": p,
                "bytes": sz,
                "age_secs": age_secs,
            }),
        }
    };
    let aur_cache_status = is_arch.then(|| optional_cache_info(AUR_CATALOG_CACHE_FILE));
    let flatpak_cache_status = backends
        .flatpak
        .is_some()
        .then(|| optional_cache_info(FLATPAK_CATALOG_CACHE_FILE));
    let extras_cache_status = ((is_arch && backends.aur.is_some())
        || backends.flatpak.is_some()
        || backends.snap.is_some())
    .then(|| optional_cache_info(crate::catalog_service::INSTALLED_EXTRAS_CACHE_FILE));

    let log_bytes = app_paths
        .state_dir
        .as_ref()
        .and_then(|d| fs::metadata(d.join("rig.log")).ok())
        .map_or(0, |m| m.len());
    let active_marker = read_active_run_marker(app_paths.state_dir.as_deref());
    let stale_run = active_marker.as_ref().map(|(_, m)| {
        format!(
            "Previous transaction '{}' (pid {}) ended unexpectedly; verify package state.",
            m.label, m.pid
        )
    });
    let recovery_json = active_marker.as_ref().map(|(path, m)| {
        let alive = crate::doctor::is_pid_alive(m.pid);
        let age_secs = crate::doctor::age_from_unix_secs(m.timestamp_secs);
        let verify_cmd = if backends.arch.is_some() {
            "pacman -Qk"
        } else if backends.apt.is_some() {
            "dpkg --audit"
        } else if backends.dnf.is_some() || backends.zypper.is_some() {
            "rpm -Va"
        } else if backends.apk.is_some() {
            "apk fix"
        } else {
            "your package manager"
        };
        let hint = if alive {
            format!(
                "pid {} still appears active; check whether another rig transaction is running before removing '{}'",
                m.pid,
                path.display()
            )
        } else {
            format!(
                "verify package state with '{verify_cmd}', then remove '{}' (or re-open rig TUI)",
                path.display()
            )
        };
        json!({
            "label": m.label,
            "pid": m.pid,
            "pid_alive": alive,
            "age_secs": age_secs,
            "path": path,
            "hint": hint,
        })
    });

    let report = json!({
        "schema": 1,
        "distro": distro,
        "is_arch": is_arch,
        "network": network_diag,
        "backends": backend_reports,
        "locks": lock_reports,
        "privilege": {
            "escalator": format!("{escalator:?}"),
            "cached_credentials": cached_cred,
            "sudo_version": sudo_ver,
            "timestamp_note": sudo_note,
        },
        "aur": is_arch.then(|| json!({
            "mode": cfg.general.aur_helper.as_str(),
            "has_paru": aur_avail.has_paru,
            "has_yay": aur_avail.has_yay,
            "ignored": cfg.general.ignore_missing_aur_helper,
        })),
        "flatpak": {
            "installed": backends.flatpak.is_some(),
            "ignored": cfg.general.ignore_missing_flatpak,
        },
        "snap": {
            "installed": backends.snap.is_some(),
        },
        "pacman_conf": pacman_conf.as_ref().map(|pc| json!({
            "db_path": pc.db_path,
            "cache_dirs": pc.cache_dirs,
            "hold_pkgs": pc.hold_pkgs,
            "ignore_pkgs": pc.ignore_pkgs,
            "download_user": pc.download_user,
            "etc_pacnew_count": pacnew_count,
        })),
        "apt": backends.apt.as_ref().map(|_| json!({
            "dpkg_audit_clean": dpkg_clean,
            "reboot_required": reboot_req,
        })),
        "cache": cache_status,
        "aur_cache": aur_cache_status,
        "flatpak_cache": flatpak_cache_status,
        "installed_extras_cache": extras_cache_status,
        "completions": completions_diag,
        "terminal": {
            "color_depth": format!("{color_depth:?}"),
            "icons": format!("{:?}", icons.kind),
            "term": std::env::var("TERM").ok(),
            "colorterm": std::env::var("COLORTERM").ok(),
            "no_color": std::env::var("NO_COLOR").ok(),
        },
        "config": {
            "path": app_paths.config_file,
            "warning": cfg_warning,
        },
        "log_bytes": log_bytes,
        "stale_active_run": stale_run,
        "recovery": recovery_json,
    });

    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    let styled = stdout_styled();
    println!("{}", fmt_heading("rig doctor", styled));
    println!(
        "{}",
        fmt_kv(
            "  ",
            "distro",
            13,
            &paint(distro, BOLD_WHITE, styled),
            styled
        )
    );
    let net_tone = match network_diag.state {
        crate::doctor::NetworkState::RouteUp => Tone::Ok,
        crate::doctor::NetworkState::Offline => Tone::Warn,
        crate::doctor::NetworkState::Unknown => Tone::Muted,
    };
    let net_label = match network_diag.state {
        crate::doctor::NetworkState::RouteUp => "online",
        crate::doctor::NetworkState::Offline => "offline",
        crate::doctor::NetworkState::Unknown => "unknown",
    };
    println!(
        "{}",
        fmt_kv(
            "  ",
            "network",
            13,
            &format!(
                "{} {}",
                fmt_status(net_label, net_tone, styled),
                paint(&format!("({})", network_diag.detail), DIM, styled)
            ),
            styled
        )
    );
    println!("{}", fmt_kv("  ", "backends", 13, "", styled));
    for b in backend_reports {
        let id = b["id"].as_str().unwrap_or("?");
        let ver = b["version"].as_str().unwrap_or("-");
        println!(
            "    {} {}: {}",
            paint("-", DIM, styled),
            paint(id, BOLD_CYAN, styled),
            paint(ver, CYAN, styled)
        );
    }
    if is_arch {
        let yes_no = |v: bool| {
            if v {
                fmt_status("yes", Tone::Ok, styled)
            } else {
                fmt_status("no", Tone::Muted, styled)
            }
        };
        let val = format!(
            "paru={} yay={} (mode: {}, ignored: {})",
            yes_no(aur_avail.has_paru),
            yes_no(aur_avail.has_yay),
            paint(cfg.general.aur_helper.as_str(), CYAN, styled),
            cfg.general.ignore_missing_aur_helper
        );
        println!("{}", fmt_kv("  ", "aur helpers", 13, &val, styled));
    }
    let fp_status = if backends.flatpak.is_some() {
        fmt_status("installed", Tone::Ok, styled)
    } else {
        fmt_status("missing", Tone::Warn, styled)
    };
    println!(
        "{}",
        fmt_kv(
            "  ",
            "flatpak",
            13,
            &format!(
                "{fp_status} (ignored: {})",
                cfg.general.ignore_missing_flatpak
            ),
            styled
        )
    );
    if backends.snap.is_some() {
        println!(
            "{}",
            fmt_kv(
                "  ",
                "snap",
                13,
                &fmt_status("installed", Tone::Ok, styled),
                styled
            )
        );
    }
    println!("{}", fmt_kv("  ", "locks", 13, "", styled));
    for l in lock_reports {
        let st = l["status"].as_str().unwrap_or("?");
        let tone = if st == "unlocked" {
            Tone::Ok
        } else if st.starts_with("locked") {
            Tone::Err
        } else {
            Tone::Warn
        };
        println!(
            "    {} {}: {}",
            paint("-", DIM, styled),
            paint(l["backend"].as_str().unwrap_or("?"), BOLD_CYAN, styled),
            fmt_status(st, tone, styled)
        );
    }
    let esc_label = match escalator {
        Some(rig_exec::EscalatorKind::Sudo) => "sudo",
        Some(rig_exec::EscalatorKind::Doas) => "doas",
        Some(rig_exec::EscalatorKind::DirectRoot) => "root",
        None => "none",
    };
    let priv_val = format!(
        "{} (cached={}{})",
        paint(esc_label, CYAN, styled),
        if cached_cred {
            fmt_status("true", Tone::Ok, styled)
        } else {
            fmt_status("false", Tone::Muted, styled)
        },
        sudo_ver
            .as_deref()
            .map_or(String::new(), |v| format!(", {}", paint(v, DIM, styled)))
    );
    println!("{}", fmt_kv("  ", "privilege", 13, &priv_val, styled));
    if let Some(ref note) = sudo_note {
        println!(
            "    {} {}",
            paint("-", DIM, styled),
            paint(note, DIM, styled)
        );
    }
    if let Some(pc) = pacman_conf {
        let pc_val = format!(
            "HoldPkg=[{}] IgnorePkg=[{}] DownloadUser={}",
            pc.hold_pkgs.join(", "),
            pc.ignore_pkgs.join(", "),
            paint(pc.download_user.as_deref().unwrap_or("none"), CYAN, styled)
        );
        println!("{}", fmt_kv("  ", "pacman-conf", 13, &pc_val, styled));
        if let Some(n) = pacnew_count
            && n > 0
        {
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    ".pacnew",
                    13,
                    &fmt_status(&format!("{n} file(s) in /etc"), Tone::Warn, styled),
                    styled
                )
            );
        }
    }
    if let Some(clean) = dpkg_clean {
        let val = if clean {
            fmt_status("clean", Tone::Ok, styled)
        } else {
            fmt_status("issues found (run dpkg --audit)", Tone::Err, styled)
        };
        println!("{}", fmt_kv("  ", "dpkg audit", 13, &val, styled));
    }
    if reboot_req == Some(true) {
        println!(
            "{}",
            fmt_kv(
                "  ",
                "reboot",
                13,
                &fmt_status(
                    "required (/var/run/reboot-required present)",
                    Tone::Warn,
                    styled
                ),
                styled
            )
        );
    }
    let primary_st = cache_status["status"].as_str().unwrap_or("unknown");
    let primary_tone = if primary_st == "valid" {
        Tone::Ok
    } else if primary_st == "disabled" {
        Tone::Muted
    } else {
        Tone::Warn
    };
    let primary_age = cache_status["age_secs"]
        .as_u64()
        .map(|s| format!(", {}", crate::doctor::format_age(s)))
        .unwrap_or_default();
    let primary_detail = if primary_st == "valid" {
        let pkgs = cache_status["packages"].as_u64().unwrap_or(0);
        let bytes = cache_status["bytes"].as_u64().unwrap_or(0);
        format!(
            "{} ({pkgs} entries, {}{primary_age})",
            fmt_status("valid", Tone::Ok, styled),
            paint(&format_bytes_iec(rig_core::ByteSize(bytes)), CYAN, styled)
        )
    } else {
        fmt_status(&format!("{primary_st}{primary_age}"), primary_tone, styled)
    };
    println!("{}", fmt_kv("  ", "cache", 13, &primary_detail, styled));
    let print_opt_cache = |label: &str, v: &serde_json::Value, warn_if_old: bool| {
        let st = v["status"].as_str().unwrap_or("unknown");
        let age_secs = v["age_secs"].as_u64();
        let age_str = age_secs
            .map(|s| format!(", {}", crate::doctor::format_age(s)))
            .unwrap_or_default();
        if st == "valid" {
            let pkgs = v["packages"].as_u64().unwrap_or(0);
            let bytes = v["bytes"].as_u64().unwrap_or(0);
            let is_old =
                warn_if_old && age_secs.is_some_and(|s| s >= crate::doctor::REMOTE_CACHE_WARN_SECS);
            let badge = if is_old {
                fmt_status("valid (stale)", Tone::Warn, styled)
            } else {
                fmt_status("valid", Tone::Ok, styled)
            };
            let detail = format!(
                "{badge} ({pkgs} entries, {}{age_str})",
                paint(&format_bytes_iec(rig_core::ByteSize(bytes)), CYAN, styled)
            );
            println!("{}", fmt_kv("  ", label, 13, &detail, styled));
        } else {
            let tone = if st == "invalid" {
                Tone::Err
            } else if st == "disabled" || st == "not cached" {
                Tone::Muted
            } else {
                Tone::Warn
            };
            println!(
                "{}",
                fmt_kv("  ", label, 13, &fmt_status(st, tone, styled), styled)
            );
        }
    };
    if let Some(ref v) = aur_cache_status {
        print_opt_cache("aur cache", v, true);
    }
    if let Some(ref v) = flatpak_cache_status {
        print_opt_cache("fp cache", v, true);
    }
    if let Some(ref v) = extras_cache_status {
        print_opt_cache("extras cache", v, false);
    }
    println!("{}", fmt_kv("  ", "completions", 13, "", styled));
    for c in &completions_diag {
        let tone = match c.status {
            crate::doctor::CompletionStatus::Ok if !c.shadowed && c.stale_compdump.is_none() => {
                Tone::Ok
            }
            crate::doctor::CompletionStatus::NotInstalled => Tone::Muted,
            crate::doctor::CompletionStatus::MissingHeader => Tone::Err,
            _ => Tone::Warn,
        };
        let mut extras = Vec::new();
        if c.shadowed {
            extras.push(format!("shadowed by {} files", c.found_paths.len()));
        }
        if let Some(ref dump) = c.stale_compdump {
            extras.push(format!("compdump older: {}", dump.display()));
        }
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!(" ({})", extras.join("; "))
        };
        let path_disp = c
            .active_path
            .as_ref()
            .map(|p| format!("  {}", paint(&p.display().to_string(), DIM, styled)))
            .unwrap_or_default();
        println!(
            "    {} {}: {}{}{}",
            paint("-", DIM, styled),
            paint(c.shell, BOLD_CYAN, styled),
            fmt_status(c.status.label(), tone, styled),
            paint(&suffix, BOLD_YELLOW, styled),
            path_disp
        );
        if let Some(ref h) = c.hint {
            println!("      {}", crate::cli_style::fmt_hint_line(h, styled));
        }
    }
    println!(
        "{}",
        fmt_kv(
            "  ",
            "terminal",
            13,
            &format!("{:?}, icons={:?}", color_depth, icons.kind),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "log size",
            13,
            &paint(
                &format_bytes_iec(rig_core::ByteSize(log_bytes)),
                CYAN,
                styled
            ),
            styled
        )
    );
    if let Some(w) = cfg_warning {
        println!(
            "{}",
            fmt_kv(
                "  ",
                "config warn",
                13,
                &paint(w, BOLD_YELLOW, styled),
                styled
            )
        );
    }
    if let Some(s) = stale_run {
        let age_suffix = recovery_json
            .as_ref()
            .and_then(|r| r["age_secs"].as_u64())
            .map(|secs| format!(" ({})", crate::doctor::format_age(secs)))
            .unwrap_or_default();
        println!(
            "{}",
            fmt_kv(
                "  ",
                "recovery",
                13,
                &paint(&format!("{s}{age_suffix}"), BOLD_MAGENTA, styled),
                styled
            )
        );
        if let Some(h) = recovery_json.as_ref().and_then(|r| r["hint"].as_str()) {
            println!("      {}", crate::cli_style::fmt_hint_line(h, styled));
        }
    }
    Ok(())
}

/// Manages `rig config path|init|check|edit|aur-helper` (`C-06`).
pub fn run_cli_config(
    subcmd: ConfigCommand,
    app_paths: &AppPaths,
    is_arch: bool,
) -> color_eyre::Result<i32> {
    let Some(cfg_path) = app_paths.config_file.as_deref() else {
        eprintln_error("could not determine config path (XDG_CONFIG_HOME / HOME unset)");
        return Ok(1);
    };
    let styled = stdout_styled();
    match subcmd {
        ConfigCommand::Path => {
            println!("{}", cfg_path.display());
            Ok(0)
        }
        ConfigCommand::Init { force } => {
            if cfg_path.exists() && !force {
                eprintln_warning(&format!(
                    "config already exists at {} (use --force to overwrite).",
                    cfg_path.display()
                ));
                return Ok(1);
            }
            if let Some(parent) = cfg_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(cfg_path, DEFAULT_CONFIG_TEMPLATE)?;
            println!(
                "{}",
                crate::cli_style::fmt_ok_line(
                    &format!(
                        "Wrote default config to {}",
                        paint(&cfg_path.display().to_string(), CYAN, styled)
                    ),
                    styled
                )
            );
            Ok(0)
        }
        ConfigCommand::Check => {
            let outcome = load_config(Some(cfg_path));
            if let Some(w) = outcome.warning {
                eprintln_warning(&w);
                return Ok(1);
            }
            println!(
                "{}",
                crate::cli_style::fmt_ok_line(
                    &format!(
                        "Config OK ({})",
                        paint(&cfg_path.display().to_string(), CYAN, styled)
                    ),
                    styled
                )
            );
            Ok(0)
        }
        ConfigCommand::Edit => {
            let editor = std::env::var("VISUAL")
                .or_else(|_| std::env::var("EDITOR"))
                .unwrap_or_else(|_| "vi".to_owned());
            let Some(bin) = find_in_path(&editor) else {
                eprintln_error(&format!("editor '{editor}' not found in PATH"));
                return Ok(1);
            };
            let status = Command::new(bin).arg(cfg_path).status()?;
            Ok(status.code().unwrap_or(1))
        }
        ConfigCommand::AurHelper { mode } => {
            if !is_arch {
                eprintln_error("AUR is only available on Arch-based Linux distributions.");
                return Ok(1);
            }
            let avail = AurHelperAvailability::probe();
            let Some(raw) = mode else {
                let outcome = load_config(Some(cfg_path));
                println!(
                    "{}",
                    fmt_kv(
                        "",
                        "current",
                        9,
                        &paint(
                            outcome.config.general.aur_helper.as_str(),
                            BOLD_GREEN,
                            styled
                        ),
                        styled
                    )
                );
                println!(
                    "{}",
                    fmt_kv(
                        "",
                        "paru",
                        9,
                        &if avail.has_paru {
                            fmt_status("installed", Tone::Ok, styled)
                        } else {
                            fmt_status("not installed", Tone::Muted, styled)
                        },
                        styled
                    )
                );
                println!(
                    "{}",
                    fmt_kv(
                        "",
                        "yay",
                        9,
                        &if avail.has_yay {
                            fmt_status("installed", Tone::Ok, styled)
                        } else {
                            fmt_status("not installed", Tone::Muted, styled)
                        },
                        styled
                    )
                );
                println!(
                    "{}",
                    fmt_kv(
                        "",
                        "choices",
                        9,
                        &paint("auto, paru, yay, none", CYAN, styled),
                        styled
                    )
                );
                return Ok(0);
            };
            let Some(parsed) = AurHelperMode::parse(&raw) else {
                eprintln_error(&format!(
                    "invalid AUR helper '{raw}' (expected: auto, paru, yay, or none)"
                ));
                return Ok(2);
            };
            save_aur_helper_preference(cfg_path, parsed).map_err(|e| color_eyre::eyre::eyre!(e))?;
            println!(
                "{}",
                crate::cli_style::fmt_ok_line(
                    &format!(
                        "Saved aur_helper = \"{}\" to {}",
                        paint(parsed.as_str(), BOLD_GREEN, styled),
                        paint(&cfg_path.display().to_string(), CYAN, styled)
                    ),
                    styled
                )
            );
            if parsed == AurHelperMode::Paru && !avail.has_paru {
                println!(
                    "{}",
                    fmt_note_line("paru is not currently installed.", styled)
                );
            } else if parsed == AurHelperMode::Yay && !avail.has_yay {
                println!(
                    "{}",
                    fmt_note_line("yay is not currently installed.", styled)
                );
            }
            Ok(0)
        }
    }
}

fn native_files_cmd(backends: &HostBackends, package: &str) -> Option<(&'static str, Vec<String>)> {
    if backends.arch.is_some() {
        Some((
            "pacman",
            vec!["-Ql".to_owned(), "--".to_owned(), package.to_owned()],
        ))
    } else if backends.apt.is_some() {
        Some((
            "dpkg",
            vec!["-L".to_owned(), "--".to_owned(), package.to_owned()],
        ))
    } else if backends.dnf.is_some() || backends.zypper.is_some() {
        Some(("rpm", vec!["-ql".to_owned(), package.to_owned()]))
    } else if backends.apk.is_some() {
        Some((
            "apk",
            vec!["info".to_owned(), "-L".to_owned(), package.to_owned()],
        ))
    } else {
        None
    }
}

fn list_flatpak_files(app_id: &str, also_tried_native: bool) -> color_eyre::Result<i32> {
    if app_id.is_empty() || app_id.starts_with('-') {
        eprintln_error(&format!(
            "invalid Flatpak app ID '{app_id}' (expected a reverse-DNS ID such as com.github.tchx84.Flatseal, not starting with '-')."
        ));
        return Ok(2);
    }
    let Some(flatpak) = find_in_path("flatpak") else {
        eprintln_error(
            "Flatpak is not installed (or 'flatpak' is not in PATH). Run 'rig setup' to install it.",
        );
        return Ok(1);
    };
    let out = Command::new(flatpak)
        .args(["info", "--show-location", app_id])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let trimmed = stderr.trim();
        if trimmed.is_empty() || trimmed.to_ascii_lowercase().contains("not installed") {
            if also_tried_native {
                eprintln_error(&format!(
                    "'{app_id}' is not installed as a native package or Flatpak app. Run 'rig info {app_id}' to check available sources."
                ));
            } else {
                eprintln_error(&format!(
                    "Flatpak app '{app_id}' is not installed. Run 'rig list --all --installed' to see installed apps, or 'rig info flatpak/{app_id}' to inspect it before installing."
                ));
            }
        } else {
            eprintln_error(&format!(
                "failed to inspect Flatpak app '{app_id}': {trimmed}"
            ));
        }
        return Ok(1);
    }
    let loc_raw = String::from_utf8_lossy(&out.stdout);
    let loc = loc_raw.trim();
    if loc.is_empty() {
        eprintln_error(&format!(
            "Flatpak did not report an install location for '{app_id}'. Check 'flatpak info {app_id}'."
        ));
        return Ok(1);
    }
    let root = Path::new(loc);
    let scan_root = {
        let files_dir = root.join("files");
        if files_dir.is_dir() {
            files_dir
        } else {
            root.to_path_buf()
        }
    };
    let mut stack = vec![scan_root];
    let mut entries = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let path = item.path();
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
            } else {
                entries.push(path.to_string_lossy().into_owned());
            }
        }
    }
    entries.sort_unstable();
    let mut stdout = io::stdout().lock();
    for line in entries {
        if let Err(err) = writeln!(stdout, "{line}")
            && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(0);
        }
    }
    Ok(0)
}

/// Prints files owned by `package` (`U-02`), auto-routing `aur/`, `flatpak/`, `snap/`,
/// and reverse-DNS Flatpak IDs consistently with `rig info` and `rig remove`.
pub fn run_cli_files(backends: &HostBackends, package: &str) -> color_eyre::Result<i32> {
    let route = classify_target_route(package, backends.flatpak.is_some());
    match route {
        TargetRoute::EmptyPrefix(prefix) => {
            eprintln_error(&empty_prefix_error(prefix, "files"));
            Ok(2)
        }
        TargetRoute::Flatpak(id) => list_flatpak_files(id, false),
        TargetRoute::Snap(name) => {
            if find_in_path("snap").is_none() {
                eprintln_error(&format!(
                    "Snap is not installed (or 'snap' is not in PATH); cannot inspect files for 'snap/{name}'."
                ));
            } else {
                eprintln_error(&format!(
                    "Snap does not provide a single-command file list for 'snap/{name}' (inspect /snap/{name}/current directly)."
                ));
            }
            Ok(1)
        }
        TargetRoute::ReverseDnsFlatpak(id) => {
            let mut tried_native = false;
            if let Some((bin, args)) = native_files_cmd(backends, id)
                && let Some(path) = find_in_path(bin)
            {
                tried_native = true;
                if let Ok(out) = Command::new(path).args(&args).output()
                    && out.status.success()
                {
                    let mut stdout = io::stdout().lock();
                    let _ = stdout.write_all(&out.stdout);
                    return Ok(0);
                }
            }
            list_flatpak_files(id, tried_native)
        }
        TargetRoute::Aur(name) => {
            if backends.arch.is_none() {
                eprintln_error(&format!(
                    "AUR packages ('aur/{name}') are only available on Arch-based Linux distributions."
                ));
                return Ok(1);
            }
            let Some((bin, args)) = native_files_cmd(backends, name) else {
                eprintln_error("no supported native package manager was detected on this host.");
                return Ok(1);
            };
            let Some(path) = find_in_path(bin) else {
                eprintln_error(&format!("required command '{bin}' was not found in PATH."));
                return Ok(1);
            };
            let status = Command::new(path).args(args).status()?;
            Ok(status.code().unwrap_or(1))
        }
        TargetRoute::Default(name) => {
            let Some((bin, args)) = native_files_cmd(backends, name) else {
                eprintln_error("no supported native package manager was detected on this host.");
                return Ok(1);
            };
            let Some(path) = find_in_path(bin) else {
                eprintln_error(&format!("required command '{bin}' was not found in PATH."));
                return Ok(1);
            };
            let status = Command::new(path).args(args).status()?;
            Ok(status.code().unwrap_or(1))
        }
    }
}

/// Prints which installed package owns `target_path` (`U-02`).
pub fn run_cli_owns(backends: &HostBackends, target_path: &str) -> color_eyre::Result<i32> {
    let (bin, args): (&str, Vec<&str>) = if backends.arch.is_some() {
        ("pacman", vec!["-Qo", "--", target_path])
    } else if backends.apt.is_some() {
        ("dpkg", vec!["-S", "--", target_path])
    } else if backends.dnf.is_some() || backends.zypper.is_some() {
        ("rpm", vec!["-qf", target_path])
    } else if backends.apk.is_some() {
        ("apk", vec!["info", "--who-owns", target_path])
    } else {
        eprintln_error("no supported native backend available");
        return Ok(1);
    };
    let Some(path) = find_in_path(bin) else {
        eprintln_error(&format!("{bin} not found in PATH"));
        return Ok(1);
    };
    let status = Command::new(path).args(args).status()?;
    Ok(status.code().unwrap_or(1))
}

/// Exports sorted installed (or explicit-only) package names one per line (`U-07`).
pub async fn run_cli_export(
    backends: &HostBackends,
    cache_file: Option<&Path>,
    distro: &str,
    explicit_only: bool,
) -> color_eyre::Result<()> {
    let Some(primary) = backends.primary_backend() else {
        return Err(color_eyre::eyre::eyre!("No supported backend available"));
    };
    let cancel = CancellationToken::new();
    let stamps = backends.primary_source_stamps();
    let catalog =
        load_or_sync_catalog(primary.as_ref(), stamps, cache_file, distro, &cancel).await?;
    let mut names: Vec<&str> = catalog
        .packages
        .iter()
        .filter(|p| p.installed && (!explicit_only || p.explicit))
        .map(|p| p.key.name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut out = io::stdout().lock();
    for n in names {
        let _ = writeln!(out, "{n}");
    }
    Ok(())
}

/// Cleans package caches and/or orphan dependencies with real dry-run byte reporting (`U-01`).
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_clean(
    backends: &HostBackends,
    cfg: &Config,
    cache_file: Option<&Path>,
    distro: &str,
    cache_only: bool,
    orphans_only: bool,
    dry_run: bool,
    yes: bool,
    no_color: bool,
) -> color_eyre::Result<i32> {
    let do_cache = !orphans_only;
    let do_orphans = !cache_only;

    if do_cache {
        if backends.arch.is_some() {
            let conf = PacmanConfInfo::probe_system();
            let cache_dir = conf
                .cache_dirs
                .first()
                .cloned()
                .unwrap_or_else(|| PathBuf::from("/var/cache/pacman/pkg"));
            let bytes = dir_regular_file_bytes(&cache_dir, Some(".pkg.tar.zst"))
                .saturating_add(dir_regular_file_bytes(&cache_dir, Some(".pkg.tar.xz")));
            let styled = stdout_styled();
            println!(
                "{}: {}",
                fmt_heading(&format!("Package cache ({})", cache_dir.display()), styled),
                paint(&format_bytes_iec(rig_core::ByteSize(bytes)), CYAN, styled)
            );
            if !dry_run {
                let Some(paccache) = find_in_path("paccache") else {
                    println!(
                        "{}",
                        fmt_note_line(
                            "paccache (pacman-contrib) is not installed; skipping cache prune.",
                            styled
                        )
                    );
                    return Ok(0);
                };
                if !yes && io::stdin().is_terminal() {
                    eprint!(
                        "{}",
                        fmt_prompt("Run paccache -r?", "[y/N]", stderr_styled())
                    );
                    let _ = io::stderr().flush();
                    let mut ans = String::new();
                    io::stdin().lock().read_line(&mut ans)?;
                    if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                        println!("{}", fmt_cancelled(styled));
                        return Ok(10);
                    }
                }
                let cmd = CommandSpec {
                    program: paccache.to_string_lossy().into_owned(),
                    args: vec!["-r".to_owned()],
                    env: Vec::new(),
                    needs_root: true,
                };
                let (pty_spec, _) = wrap_command_with_privilege(
                    &cmd,
                    cfg,
                    None,
                    cfg.general.scrollback_rows,
                    no_color,
                    crossterm::terminal::size().unwrap_or((100, 30)),
                )
                .map_err(|e| color_eyre::eyre::eyre!(e))?;
                let rc = spawn_and_stream_pty(pty_spec, true, None).await?;
                if rc != 0 {
                    return Ok(rc);
                }
            }
        } else if backends.apt.is_some() {
            let bytes = dir_regular_file_bytes(Path::new("/var/cache/apt/archives"), Some(".deb"));
            let styled = stdout_styled();
            println!(
                "{}: {}",
                fmt_heading("APT cache (/var/cache/apt/archives)", styled),
                paint(&format_bytes_iec(rig_core::ByteSize(bytes)), CYAN, styled)
            );
            if !dry_run && (yes || confirm_simple("Run apt-get clean?")?) {
                let cmd = CommandSpec {
                    program: "/usr/bin/apt-get".to_owned(),
                    args: vec!["clean".to_owned()],
                    env: Vec::new(),
                    needs_root: true,
                };
                let (pty_spec, _) = wrap_command_with_privilege(
                    &cmd,
                    cfg,
                    None,
                    cfg.general.scrollback_rows,
                    no_color,
                    crossterm::terminal::size().unwrap_or((100, 30)),
                )
                .map_err(|e| color_eyre::eyre::eyre!(e))?;
                let rc = spawn_and_stream_pty(pty_spec, true, None).await?;
                if rc != 0 {
                    return Ok(rc);
                }
            }
        } else if let Some(dnf) = &backends.dnf {
            let cache_dir = if dnf.flavor() == rig_backends::DnfFlavor::Dnf5 {
                Path::new("/var/cache/libdnf5")
            } else {
                Path::new("/var/cache/dnf")
            };
            let bytes = dir_regular_file_bytes(cache_dir, None);
            let styled = stdout_styled();
            println!(
                "{}: {}",
                fmt_heading(&format!("DNF cache ({})", cache_dir.display()), styled),
                paint(&format_bytes_iec(rig_core::ByteSize(bytes)), CYAN, styled)
            );
            if !dry_run && (yes || confirm_simple("Run dnf clean all?")?) {
                let cmd = CommandSpec {
                    program: "dnf".to_owned(),
                    args: vec!["clean".to_owned(), "all".to_owned()],
                    env: Vec::new(),
                    needs_root: true,
                };
                let (pty_spec, _) = wrap_command_with_privilege(
                    &cmd,
                    cfg,
                    None,
                    cfg.general.scrollback_rows,
                    no_color,
                    crossterm::terminal::size().unwrap_or((100, 30)),
                )
                .map_err(|e| color_eyre::eyre::eyre!(e))?;
                let rc = spawn_and_stream_pty(pty_spec, true, None).await?;
                if rc != 0 {
                    return Ok(rc);
                }
            }
        }
    }

    if do_orphans && let Some(primary) = backends.primary_backend() {
        let cancel = CancellationToken::new();
        let stamps = backends.primary_source_stamps();
        let catalog =
            load_or_sync_catalog(primary.as_ref(), stamps, cache_file, distro, &cancel).await?;
        let orphans: Vec<_> = catalog
            .packages
            .iter()
            .filter(|p| p.installed && p.orphan)
            .map(|p| p.key.clone())
            .collect();
        let styled = stdout_styled();
        if orphans.is_empty() {
            println!(
                "{}",
                crate::cli_style::fmt_ok_line("No orphan packages found.", styled)
            );
        } else {
            println!(
                "{}: {}",
                fmt_heading(&format!("Orphan packages ({})", orphans.len()), styled),
                orphans
                    .iter()
                    .map(|k| paint(&k.name, BOLD_YELLOW, styled))
                    .collect::<Vec<_>>()
                    .join(&paint(", ", DIM, styled))
            );
            if !dry_run {
                let opts = CliTxOpts {
                    dry_run: false,
                    yes,
                    no_color,
                    aur_scoped: false,
                };
                let req = TxRequest {
                    install: Vec::new(),
                    remove: orphans,
                    upgrade: false,
                };
                if let Some(arch) = &backends.arch {
                    return run_cli_tx(
                        arch,
                        backends.aur.as_deref(),
                        cache_file,
                        None,
                        distro,
                        cfg,
                        |_| req,
                        opts,
                    )
                    .await
                    .map(|o| o.exit_code);
                } else if let Some(apt) = &backends.apt {
                    return run_cli_non_arch_tx(
                        apt.as_ref(),
                        Some(apt.as_ref()),
                        None,
                        cfg,
                        req,
                        opts,
                    )
                    .await
                    .map(|o| o.exit_code);
                } else if let Some(dnf) = &backends.dnf {
                    return run_cli_non_arch_tx(dnf.as_ref(), None, None, cfg, req, opts)
                        .await
                        .map(|o| o.exit_code);
                }
            }
        }
    }

    Ok(0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn history_jsonl_and_active_run_marker_round_trip() {
        let dir = TempDir::new().unwrap();
        assert!(check_stale_active_run(Some(dir.path())).is_none());
        write_active_run_marker(Some(dir.path()), "pacman -Syu");
        let warn = check_stale_active_run(Some(dir.path())).expect("stale marker");
        assert!(warn.contains("pacman -Syu"));
        clear_active_run_marker(Some(dir.path()));
        assert!(check_stale_active_run(Some(dir.path())).is_none());

        record_tx_history(
            Some(dir.path()),
            &HistoryEntry {
                timestamp_secs: 1234,
                action: "install".to_owned(),
                packages: vec!["ripgrep".to_owned()],
                exit_code: Some(0),
                success: true,
            },
        );
        let raw = fs::read_to_string(dir.path().join("history.jsonl")).unwrap();
        assert!(raw.contains("\"ripgrep\""));
    }

    #[test]
    fn format_unix_utc_matches_known_epochs() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(format_unix_utc(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(format_unix_utc(1_704_067_200), "2024-01-01 00:00:00Z");
        assert_eq!(format_unix_utc(1_735_689_599), "2024-12-31 23:59:59Z");
    }

    #[test]
    fn default_config_template_parses_cleanly() {
        let parsed: Config = toml::from_str(DEFAULT_CONFIG_TEMPLATE).expect("valid template");
        assert_eq!(parsed.general.aur_helper, AurHelperMode::Auto);
        assert!(parsed.general.terminal_progress);
        assert!(parsed.general.terminal_osc52);
    }
}
