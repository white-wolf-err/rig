use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rig_backends::{
    Backend, DnfFlavor, PacmanConfInfo, QueryContext, apt_reboot_required,
    load_aur_catalog_cached_with_ttl, load_flatpak_catalog_cached_with_ttl,
    parse_apk_upgradable_output, parse_dnf_check_update, parse_dnf_check_update_json,
    parse_zypper_updates_xml, running_kernel_release,
};
use rig_core::{Config, UpdateSchedule, format_bytes_iec};
use rig_exec::find_in_path;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::Builder;
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{HostBackends, load_or_sync_catalog, write_installed_extras_cache};
use crate::cli::ScheduleCommand;
use crate::cli_style::{
    BOLD_CYAN, BOLD_GREEN, CYAN, DIM, Tone, eprintln_error, eprintln_note, fmt_heading, fmt_kv,
    fmt_status, paint, stderr_styled, stdout_styled,
};
use crate::config_io::save_updates_setting;
use crate::doctor::{NetworkState, probe_network_status};
use crate::ops::now_unix_secs;
use crate::paths::AppPaths;

const SERVICE_NAME: &str = "rig-check-updates.service";
const TIMER_NAME: &str = "rig-check-updates.timer";
const NOTIFY_STATE_FILE: &str = "last-update-notify.json";
const ARCH_NEWS_URL: &str = "https://archlinux.org/feeds/news/";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct NotifyState {
    last_notified_secs: u64,
    last_count: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UpdateCheckReport {
    pub native_backend: Option<String>,
    pub native_updates: Option<usize>,
    pub aur_updates: Option<usize>,
    pub flatpak_updates: Option<usize>,
    pub snap_updates: Option<usize>,
    pub total_updates: usize,
    pub cache_refreshed: Vec<String>,
    pub notes: Vec<String>,
    pub notified: bool,
    pub notification_status: String,
}

/// Validates a custom systemd `OnCalendar=` expression (rejects control chars and shell syntax).
pub fn validate_calendar_expr(expr: &str) -> Result<String, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("Calendar expression cannot be empty.".to_owned());
    }
    if trimmed.len() > 128 {
        return Err("Calendar expression exceeds 128 characters.".to_owned());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || matches!(c, ';' | '$' | '`' | '|' | '&' | '>' | '<' | '\\'))
    {
        return Err("Calendar expression contains disallowed characters.".to_owned());
    }
    Ok(trimmed.to_owned())
}

#[must_use]
pub fn schedule_to_on_calendar(schedule: &UpdateSchedule) -> Option<String> {
    match schedule {
        UpdateSchedule::Off => None,
        UpdateSchedule::Daily => Some("*-*-* 09:00:00".to_owned()),
        UpdateSchedule::TwiceWeekly => Some("Mon,Thu *-*-* 09:00:00".to_owned()),
        UpdateSchedule::Weekly => Some("Mon *-*-* 09:00:00".to_owned()),
        UpdateSchedule::Custom(expr) => validate_calendar_expr(expr).ok(),
    }
}

#[must_use]
pub const fn schedule_cooldown_secs(schedule: &UpdateSchedule) -> u64 {
    match schedule {
        UpdateSchedule::Off => 0,
        UpdateSchedule::Daily => 20 * 3_600,
        UpdateSchedule::TwiceWeekly => 72 * 3_600,
        UpdateSchedule::Weekly => 6 * 24 * 3_600,
        UpdateSchedule::Custom(_) => 20 * 3_600,
    }
}

#[must_use]
pub fn schedule_to_cron(schedule: &UpdateSchedule) -> Option<String> {
    match schedule {
        UpdateSchedule::Off => None,
        UpdateSchedule::Daily => Some("0 9 * * *".to_owned()),
        UpdateSchedule::TwiceWeekly => Some("0 9 * * 1,4".to_owned()),
        UpdateSchedule::Weekly => Some("0 9 * * 1".to_owned()),
        UpdateSchedule::Custom(expr) => Some(format!("# custom OnCalendar '{expr}'")),
    }
}

#[must_use]
pub fn should_notify_now(
    total_updates: usize,
    last_notified_secs: Option<u64>,
    now_secs: u64,
    cooldown_secs: u64,
    force: bool,
) -> bool {
    if total_updates == 0 {
        return false;
    }
    if force || cooldown_secs == 0 {
        return true;
    }
    let Some(last) = last_notified_secs else {
        return true;
    };
    now_secs.saturating_sub(last) >= cooldown_secs
}

fn systemd_exec_quote(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[must_use]
pub fn render_systemd_service(exe: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=rig read-only update check and user cache warm-up\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={} check-updates --from-timer\n",
        systemd_exec_quote(exe)
    )
}

#[must_use]
pub fn render_systemd_timer(on_calendar: &str) -> String {
    format!(
        "[Unit]\n\
         Description=Scheduled rig update check\n\
         \n\
         [Timer]\n\
         OnCalendar={on_calendar}\n\
         OnStartupSec=5m\n\
         RandomizedDelaySec=15m\n\
         Persistent=true\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    )
}

#[must_use]
fn systemd_user_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("systemd/user"));
    }
    let home = std::env::var("HOME").ok().filter(|s| !s.is_empty())?;
    Some(PathBuf::from(home).join(".config/systemd/user"))
}

fn has_user_systemd_bus() -> bool {
    if find_in_path("systemctl").is_none() {
        return false;
    }
    if std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .ok()
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR")
        && !rt.is_empty()
    {
        return Path::new(&rt).join("bus").exists();
    }
    false
}

fn write_file_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
    let mut tmp = Builder::new()
        .prefix(".rig-unit.tmp.")
        .tempfile_in(parent)
        .map_err(|e| format!("failed to create temp file: {e}"))?;
    tmp.write_all(content.as_bytes())
        .map_err(|e| format!("failed to write temp file: {e}"))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("failed to sync temp file: {e}"))?;
    tmp.persist(path)
        .map_err(|e| format!("failed to persist '{}': {}", path.display(), e.error))?;
    if let Ok(d) = File::open(parent) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn run_systemctl_user(args: &[&str]) -> Result<String, String> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run systemctl --user: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() {
            format!(
                "systemctl --user {} exited {}",
                args.join(" "),
                out.status.code().unwrap_or(1)
            )
        } else {
            err
        })
    }
}

fn print_cron_snippet(schedule: &UpdateSchedule, exe: &Path, styled: bool) {
    if let Some(cron_expr) = schedule_to_cron(schedule) {
        let exe_s = exe.display();
        if cron_expr.starts_with('#') {
            println!("{}", fmt_kv("  ", "cron note", 13, &cron_expr, styled));
            println!(
                "    {}",
                paint(
                    &format!("0 9 * * 1 {exe_s} check-updates --notify --refresh-cache"),
                    CYAN,
                    styled
                )
            );
        } else {
            println!(
                "{}",
                fmt_kv("  ", "cron line", 13, "manual crontab entry:", styled)
            );
            println!(
                "    {}",
                paint(
                    &format!("{cron_expr} {exe_s} check-updates --notify --refresh-cache"),
                    CYAN,
                    styled
                )
            );
        }
    }
}

pub fn run_cli_schedule(
    command: Option<ScheduleCommand>,
    cfg: &Config,
    app_paths: &AppPaths,
) -> color_eyre::Result<i32> {
    let styled = stdout_styled();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rig"));
    let cmd = command.unwrap_or(ScheduleCommand::Status);

    match cmd {
        ScheduleCommand::Status => {
            println!("{}", fmt_heading("rig schedule", styled));
            println!(
                "{}",
                fmt_kv("  ", "cadence", 13, cfg.updates.schedule.as_str(), styled)
            );
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    "notify",
                    13,
                    if cfg.updates.notify { "on" } else { "off" },
                    styled
                )
            );
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    "refresh-cache",
                    13,
                    if cfg.updates.refresh_cache {
                        "on"
                    } else {
                        "off"
                    },
                    styled
                )
            );
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    "warmup",
                    13,
                    if cfg.updates.background_warmup {
                        "on"
                    } else {
                        "off"
                    },
                    styled
                )
            );
            if let Some(dir) = systemd_user_dir() {
                let timer_path = dir.join(TIMER_NAME);
                let unit_state = if timer_path.is_file() {
                    "installed"
                } else {
                    "not installed"
                };
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "unit file",
                        13,
                        &format!("{unit_state} ({})", timer_path.display()),
                        styled
                    )
                );
            }
            if has_user_systemd_bus() {
                let active = run_systemctl_user(&["is-active", TIMER_NAME])
                    .unwrap_or_else(|_| "inactive".to_owned());
                let tone = if active == "active" {
                    Tone::Ok
                } else {
                    Tone::Muted
                };
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "timer",
                        13,
                        &fmt_status(&active, tone, styled),
                        styled
                    )
                );
            } else {
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "timer",
                        13,
                        &fmt_status("systemd --user bus unavailable", Tone::Warn, styled),
                        styled
                    )
                );
                print_cron_snippet(&cfg.updates.schedule, &exe, styled);
            }
            if let Some(last) = read_notify_state(app_paths.state_dir.as_deref()) {
                println!(
                    "{}",
                    fmt_kv(
                        "  ",
                        "last notify",
                        13,
                        &format!(
                            "{} ({} updates)",
                            crate::ops::format_unix_utc(last.last_notified_secs),
                            last.last_count
                        ),
                        styled
                    )
                );
            }
            Ok(0)
        }
        ScheduleCommand::Enable => {
            let schedule = if cfg.updates.schedule == UpdateSchedule::Off {
                UpdateSchedule::Weekly
            } else {
                cfg.updates.schedule.clone()
            };
            apply_schedule(&schedule, &exe, app_paths, styled)
        }
        ScheduleCommand::Disable => apply_schedule(&UpdateSchedule::Off, &exe, app_paths, styled),
        ScheduleCommand::Set { cadence } => {
            let parsed = UpdateSchedule::parse(&cadence);
            if let UpdateSchedule::Custom(ref expr) = parsed
                && let Err(reason) = validate_calendar_expr(expr)
            {
                eprintln_error(&format!("invalid schedule '{cadence}': {reason}"));
                return Ok(2);
            }
            apply_schedule(&parsed, &exe, app_paths, styled)
        }
    }
}

fn apply_schedule(
    schedule: &UpdateSchedule,
    exe: &Path,
    app_paths: &AppPaths,
    styled: bool,
) -> color_eyre::Result<i32> {
    if let Some(cfg_path) = app_paths.config_file.as_deref() {
        let escaped = schedule.as_str().replace('\\', "\\\\").replace('"', "\\\"");
        if let Err(err) = save_updates_setting(cfg_path, "schedule", &format!("\"{escaped}\"")) {
            eprintln_error(&format!("failed to save schedule in config.toml: {err}"));
            return Ok(1);
        }
    }

    if *schedule == UpdateSchedule::Off {
        if has_user_systemd_bus() {
            let _ = run_systemctl_user(&["disable", "--now", TIMER_NAME]);
        }
        if let Some(dir) = systemd_user_dir() {
            let _ = fs::remove_file(dir.join(TIMER_NAME));
            let _ = fs::remove_file(dir.join(SERVICE_NAME));
            if has_user_systemd_bus() {
                let _ = run_systemctl_user(&["daemon-reload"]);
            }
        }
        println!(
            "{}",
            fmt_status("Scheduled update checks disabled.", Tone::Ok, styled)
        );
        return Ok(0);
    }

    let Some(on_calendar) = schedule_to_on_calendar(schedule) else {
        eprintln_error("invalid schedule expression.");
        return Ok(2);
    };
    let Some(dir) = systemd_user_dir() else {
        eprintln_error("cannot determine systemd user directory ($XDG_CONFIG_HOME / $HOME unset).");
        return Ok(1);
    };

    let service_path = dir.join(SERVICE_NAME);
    let timer_path = dir.join(TIMER_NAME);
    if let Err(err) = write_file_atomic(&service_path, &render_systemd_service(exe)) {
        eprintln_error(&err);
        return Ok(1);
    }
    if let Err(err) = write_file_atomic(&timer_path, &render_systemd_timer(&on_calendar)) {
        eprintln_error(&err);
        return Ok(1);
    }

    println!(
        "{}",
        fmt_status(
            &format!(
                "Wrote {} and {} ({})",
                SERVICE_NAME,
                TIMER_NAME,
                schedule.as_str()
            ),
            Tone::Ok,
            styled
        )
    );
    if has_user_systemd_bus() {
        if let Err(err) = run_systemctl_user(&["daemon-reload"]) {
            eprintln_note(&format!("systemctl --user daemon-reload failed: {err}"));
            return Ok(1);
        }
        if let Err(err) = run_systemctl_user(&["enable", "--now", TIMER_NAME]) {
            eprintln_note(&format!(
                "systemctl --user enable --now {TIMER_NAME} failed: {err}"
            ));
            return Ok(1);
        }
        println!(
            "{}",
            fmt_status(
                &format!("Enabled {TIMER_NAME} (OnCalendar={on_calendar}, OnStartupSec=5m)."),
                Tone::Ok,
                styled
            )
        );
    } else {
        eprintln_note(
            "systemd --user bus is not active here; unit files were written, or use cron on non-systemd systems:",
        );
        print_cron_snippet(schedule, exe, styled);
    }
    Ok(0)
}

fn read_notify_state(state_dir: Option<&Path>) -> Option<NotifyState> {
    let path = state_dir?.join(NOTIFY_STATE_FILE);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_notify_state(state_dir: Option<&Path>, state: &NotifyState) {
    let Some(dir) = state_dir else { return };
    if let Ok(encoded) = serde_json::to_string_pretty(state) {
        let _ = write_file_atomic(&dir.join(NOTIFY_STATE_FILE), &encoded);
    }
}

pub(crate) fn run_read_cmd(
    program: &Path,
    args: &[&str],
    allowed: &[i32],
) -> Option<(i32, String)> {
    let out = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("NO_COLOR", "1")
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let code = out.status.code().unwrap_or(-1);
    if allowed.contains(&code) {
        Some((code, String::from_utf8_lossy(&out.stdout).into_owned()))
    } else {
        None
    }
}

#[must_use]
pub fn parse_nonempty_line_count(stdout: &str) -> usize {
    stdout.lines().filter(|l| !l.trim().is_empty()).count()
}

#[cfg(test)]
#[must_use]
pub fn parse_apt_upgradable_count(stdout: &str) -> usize {
    extract_apt_upgradable_lines(stdout).len()
}

#[cfg(test)]
#[must_use]
pub fn parse_snap_refresh_list_count(stdout: &str) -> usize {
    extract_snap_refresh_lines(stdout).len()
}

#[must_use]
pub fn extract_nonempty_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[must_use]
pub fn extract_apt_upgradable_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Listing"))
        .map(ToOwned::to_owned)
        .collect()
}

#[must_use]
pub fn extract_snap_refresh_lines(stdout: &str) -> Vec<String> {
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines[0].starts_with("All snaps up to date") {
        return Vec::new();
    }
    let skip_header = usize::from(lines[0].starts_with("Name "));
    lines
        .into_iter()
        .skip(skip_header)
        .map(ToOwned::to_owned)
        .collect()
}

/// Real read-only update check snapshot across all enabled sources (executed concurrently).
#[derive(Debug, Clone, Default)]
pub(crate) struct LiveUpdateDetails {
    pub native_backend: Option<String>,
    pub native_updates: Option<usize>,
    pub native_lines: Vec<String>,
    pub aur_updates: Option<usize>,
    pub aur_lines: Vec<String>,
    pub flatpak_updates: Option<usize>,
    pub flatpak_lines: Vec<String>,
    pub snap_updates: Option<usize>,
    pub snap_lines: Vec<String>,
    pub notes: Vec<String>,
}

impl LiveUpdateDetails {
    #[must_use]
    pub(crate) fn total_known(&self) -> usize {
        self.native_updates.unwrap_or(0)
            + self.aur_updates.unwrap_or(0)
            + self.flatpak_updates.unwrap_or(0)
            + self.snap_updates.unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn any_checked(&self) -> bool {
        self.native_updates.is_some()
            || self.aur_updates.is_some()
            || self.flatpak_updates.is_some()
            || self.snap_updates.is_some()
    }
}

fn check_native_updates_detail(
    backends: &HostBackends,
) -> (Option<String>, Option<usize>, Vec<String>, Option<String>) {
    if backends.arch.is_some() {
        let Some(checkupdates) = find_in_path("checkupdates") else {
            return (
                Some("pacman".to_owned()),
                None,
                Vec::new(),
                Some("checkupdates missing (install pacman-contrib via 'rig setup')".to_owned()),
            );
        };
        // `checkupdates` uses a private temp DB copy — never runs `pacman -Sy`.
        let res = run_read_cmd(&checkupdates, &[], &[0, 2]).map(|(code, out)| {
            if code == 2 {
                Vec::new()
            } else {
                extract_nonempty_lines(&out)
            }
        });
        let (count, lines) = match res {
            Some(lines) => (Some(lines.len()), lines),
            None => (None, Vec::new()),
        };
        (Some("pacman".to_owned()), count, lines, None)
    } else if backends.apt.is_some() {
        let res = find_in_path("apt").and_then(|bin| {
            run_read_cmd(&bin, &["list", "--upgradable"], &[0])
                .map(|(_, out)| extract_apt_upgradable_lines(&out))
        });
        let (count, lines) = match res {
            Some(lines) => (Some(lines.len()), lines),
            None => (None, Vec::new()),
        };
        (Some("apt".to_owned()), count, lines, None)
    } else if let Some(dnf) = &backends.dnf {
        let res = match dnf.flavor() {
            DnfFlavor::Dnf5 => find_in_path("dnf5").and_then(|bin| {
                run_read_cmd(&bin, &["--cacheonly", "check-upgrade", "--json"], &[0, 100]).map(
                    |(code, out)| {
                        if code == 0 {
                            Vec::new()
                        } else {
                            parse_dnf_check_update_json(&out)
                                .map(|m| {
                                    m.into_iter().map(|(k, v)| format!("{k} -> {v}")).collect()
                                })
                                .unwrap_or_else(|_| {
                                    parse_dnf_check_update(&out)
                                        .into_iter()
                                        .map(|(k, v)| format!("{k} -> {v}"))
                                        .collect()
                                })
                        }
                    },
                )
            }),
            DnfFlavor::Dnf4 => find_in_path("dnf").and_then(|bin| {
                run_read_cmd(
                    &bin,
                    &["--cacheonly", "check-update", "--color=never"],
                    &[0, 100],
                )
                .map(|(code, out)| {
                    if code == 0 {
                        Vec::new()
                    } else {
                        parse_dnf_check_update(&out)
                            .into_iter()
                            .map(|(k, v)| format!("{k} -> {v}"))
                            .collect()
                    }
                })
            }),
        };
        let (count, lines) = match res {
            Some(lines) => (Some(lines.len()), lines),
            None => (None, Vec::new()),
        };
        (Some("dnf".to_owned()), count, lines, None)
    } else if backends.zypper.is_some() {
        let res = find_in_path("zypper").and_then(|bin| {
            run_read_cmd(
                &bin,
                &["--xmlout", "--non-interactive", "--no-refresh", "lu"],
                &[0, 100, 106],
            )
            .map(|(_, out)| {
                parse_zypper_updates_xml(&out)
                    .into_iter()
                    .map(|(k, v)| format!("{k} -> {v}"))
                    .collect::<Vec<_>>()
            })
        });
        let (count, lines) = match res {
            Some(lines) => (Some(lines.len()), lines),
            None => (None, Vec::new()),
        };
        (Some("zypper".to_owned()), count, lines, None)
    } else if backends.apk.is_some() {
        let res = find_in_path("apk").and_then(|bin| {
            run_read_cmd(&bin, &["list", "--no-network", "--upgradable"], &[0]).map(|(_, out)| {
                parse_apk_upgradable_output(&out)
                    .into_iter()
                    .map(|(k, v)| format!("{k} -> {v}"))
                    .collect::<Vec<_>>()
            })
        });
        let (count, lines) = match res {
            Some(lines) => (Some(lines.len()), lines),
            None => (None, Vec::new()),
        };
        (Some("apk".to_owned()), count, lines, None)
    } else {
        (None, None, Vec::new(), None)
    }
}

/// Runs read-only update checks concurrently across native, AUR, Flatpak, and Snap sources.
pub(crate) fn check_updates_concurrent(
    backends: &HostBackends,
    offline: bool,
) -> LiveUpdateDetails {
    let (native_res, aur_res, flatpak_res, snap_res) = std::thread::scope(|scope| {
        let native_h = scope.spawn(|| check_native_updates_detail(backends));
        let aur_h = scope.spawn(|| {
            backends.aur.as_ref().and_then(|aur| {
                let bin = find_in_path(aur.helper_kind().as_str())?;
                run_read_cmd(&bin, &["-Qua"], &[0, 1]).map(|(code, out)| {
                    if code == 1 {
                        Vec::new()
                    } else {
                        extract_nonempty_lines(&out)
                    }
                })
            })
        });
        let flatpak_h = scope.spawn(|| {
            if offline {
                return None;
            }
            backends.flatpak.as_ref().and_then(|fp| {
                run_read_cmd(
                    fp.binary_path(),
                    &["remote-ls", "--updates", "--columns=application"],
                    &[0],
                )
                .map(|(_, out)| extract_nonempty_lines(&out))
            })
        });
        let snap_h = scope.spawn(|| {
            if offline {
                return None;
            }
            backends.snap.as_ref().and_then(|s| {
                run_read_cmd(s.binary_path(), &["refresh", "--list"], &[0])
                    .map(|(_, out)| extract_snap_refresh_lines(&out))
            })
        });
        (
            native_h.join().unwrap_or((None, None, Vec::new(), None)),
            aur_h.join().unwrap_or(None),
            flatpak_h.join().unwrap_or(None),
            snap_h.join().unwrap_or(None),
        )
    });

    let mut notes = Vec::new();
    if let Some(note) = native_res.3 {
        notes.push(note);
    }
    let (aur_updates, aur_lines) = match aur_res {
        Some(lines) => (Some(lines.len()), lines),
        None => (None, Vec::new()),
    };
    let (flatpak_updates, flatpak_lines) = match flatpak_res {
        Some(lines) => (Some(lines.len()), lines),
        None => (None, Vec::new()),
    };
    let (snap_updates, snap_lines) = match snap_res {
        Some(lines) => (Some(lines.len()), lines),
        None => (None, Vec::new()),
    };

    LiveUpdateDetails {
        native_backend: native_res.0,
        native_updates: native_res.1,
        native_lines: native_res.2,
        aur_updates,
        aur_lines,
        flatpak_updates,
        flatpak_lines,
        snap_updates,
        snap_lines,
        notes,
    }
}

fn send_desktop_notification(total: usize, breakdown: &str) -> (bool, String) {
    let Some(notify_bin) = find_in_path("notify-send") else {
        return (
            false,
            "notify-send not found (install libnotify for desktop notifications)".to_owned(),
        );
    };
    let noun = if total == 1 { "update" } else { "updates" };
    let title = format!("rig: {total} {noun} available");
    let res = Command::new(notify_bin)
        .args(["--app-name=rig", "--urgency=normal", &title, breakdown])
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match res {
        Ok(out) if out.status.success() => (true, "sent".to_owned()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            (
                false,
                if err.is_empty() {
                    format!("notify-send exited {}", out.status.code().unwrap_or(1))
                } else {
                    format!("notify-send failed: {err}")
                },
            )
        }
        Err(err) => (false, format!("notify-send failed: {err}")),
    }
}

/// Refreshes user-owned `.rkyv` caches only (never `pacman -Sy`).
pub async fn warm_user_caches(
    backends: &HostBackends,
    cache_file: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    cancel: &CancellationToken,
) -> Vec<String> {
    let mut refreshed = Vec::new();
    let Some(cache_dir) = cache_file.and_then(Path::parent) else {
        return refreshed;
    };
    let ttl_secs = i64::from(cfg.general.cache_ttl_hours.clamp(1, 720)) * 3_600;

    if let Some(primary) = backends.primary_backend() {
        let stamps = backends.primary_source_stamps();
        if load_or_sync_catalog(primary.as_ref(), stamps, cache_file, distro_id, cancel)
            .await
            .is_ok()
        {
            refreshed.push("native".to_owned());
        }
    }

    if backends.flatpak.is_some() || backends.snap.is_some() {
        let ctx = QueryContext::new();
        let mut extras = Vec::new();
        let mut ok = true;
        if let Some(fp) = &backends.flatpak {
            match fp.sync_snapshot(&ctx, cancel).await {
                Ok(snap) => extras.extend(snap.packages.into_iter().filter(|p| p.installed)),
                Err(_) => ok = false,
            }
        }
        if let Some(s) = &backends.snap {
            match s.sync_snapshot(&ctx, cancel).await {
                Ok(snap) => extras.extend(snap.packages.into_iter().filter(|p| p.installed)),
                Err(_) => ok = false,
            }
        }
        if ok {
            write_installed_extras_cache(cache_file, extras);
            refreshed.push("extras".to_owned());
        }
    }

    if backends.aur.is_some()
        && load_aur_catalog_cached_with_ttl(cache_dir, false, ttl_secs, cancel, |_| {})
            .await
            .is_ok()
    {
        refreshed.push("aur".to_owned());
    }

    if let Some(fp) = &backends.flatpak
        && load_flatpak_catalog_cached_with_ttl(
            fp.binary_path(),
            cache_dir,
            false,
            ttl_secs,
            cancel,
            |_| {},
        )
        .await
        .is_ok()
    {
        refreshed.push("flatpak".to_owned());
    }

    refreshed
}

#[derive(Debug, Clone, Copy)]
pub struct CheckUpdatesOpts {
    pub notify: bool,
    pub refresh_cache: bool,
    pub force: bool,
    pub from_timer: bool,
    pub json: bool,
}

pub async fn run_cli_check_updates(
    backends: &HostBackends,
    cfg: &Config,
    app_paths: &AppPaths,
    distro_id: &str,
    opts: CheckUpdatesOpts,
) -> color_eyre::Result<i32> {
    let do_notify = opts.notify || (opts.from_timer && cfg.updates.notify);
    let do_refresh = opts.refresh_cache || (opts.from_timer && cfg.updates.refresh_cache);
    let cancel = CancellationToken::new();
    let mut notes = Vec::new();
    let offline = probe_network_status().state == NetworkState::Offline;
    if offline {
        notes.push("host appears offline (checked local metadata only)".to_owned());
    }

    let details = check_updates_concurrent(backends, offline);
    notes.extend(details.notes);
    let native_backend = details.native_backend;
    let native_updates = details.native_updates;
    let aur_updates = details.aur_updates;
    let flatpak_updates = details.flatpak_updates;
    let snap_updates = details.snap_updates;

    let total_updates = native_updates.unwrap_or(0)
        + aur_updates.unwrap_or(0)
        + flatpak_updates.unwrap_or(0)
        + snap_updates.unwrap_or(0);

    let cache_refreshed = if do_refresh {
        warm_user_caches(
            backends,
            app_paths.cache_file.as_deref(),
            distro_id,
            cfg,
            &cancel,
        )
        .await
    } else {
        Vec::new()
    };

    let mut parts = Vec::new();
    if let (Some(name), Some(n)) = (&native_backend, native_updates)
        && n > 0
    {
        parts.push(format!("{name}: {n}"));
    }
    if let Some(n) = aur_updates
        && n > 0
    {
        parts.push(format!("aur: {n}"));
    }
    if let Some(n) = flatpak_updates
        && n > 0
    {
        parts.push(format!("flatpak: {n}"));
    }
    if let Some(n) = snap_updates
        && n > 0
    {
        parts.push(format!("snap: {n}"));
    }
    let breakdown = if parts.is_empty() {
        "Run 'rig update' to review and apply updates.".to_owned()
    } else {
        format!("{} — run 'rig update' to review.", parts.join(", "))
    };

    let (notified, notification_status) = if do_notify {
        let last = read_notify_state(app_paths.state_dir.as_deref()).map(|s| s.last_notified_secs);
        let now = now_unix_secs();
        let cooldown = schedule_cooldown_secs(&cfg.updates.schedule);
        if should_notify_now(total_updates, last, now, cooldown, opts.force) {
            let (sent, status) = send_desktop_notification(total_updates, &breakdown);
            if sent {
                write_notify_state(
                    app_paths.state_dir.as_deref(),
                    &NotifyState {
                        last_notified_secs: now,
                        last_count: total_updates,
                    },
                );
            }
            (sent, status)
        } else if total_updates == 0 {
            (false, "no updates pending".to_owned())
        } else {
            (false, "skipped (within schedule cooldown)".to_owned())
        }
    } else {
        (false, "disabled".to_owned())
    };

    let report = UpdateCheckReport {
        native_backend,
        native_updates,
        aur_updates,
        flatpak_updates,
        snap_updates,
        total_updates,
        cache_refreshed,
        notes,
        notified,
        notification_status,
    };

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "report": report }))?
        );
    } else {
        let styled = stdout_styled();
        println!("{}", fmt_heading("rig check-updates", styled));
        if let Some(name) = &report.native_backend {
            let val = report
                .native_updates
                .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
            println!("{}", fmt_kv("  ", name, 13, &val, styled));
        }
        if let Some(n) = report.aur_updates {
            println!("{}", fmt_kv("  ", "aur", 13, &n.to_string(), styled));
        }
        if let Some(n) = report.flatpak_updates {
            println!("{}", fmt_kv("  ", "flatpak", 13, &n.to_string(), styled));
        }
        if let Some(n) = report.snap_updates {
            println!("{}", fmt_kv("  ", "snap", 13, &n.to_string(), styled));
        }
        let total_tone = if report.total_updates > 0 {
            Tone::Warn
        } else {
            Tone::Ok
        };
        println!(
            "{}",
            fmt_kv(
                "  ",
                "total",
                13,
                &fmt_status(&report.total_updates.to_string(), total_tone, styled),
                styled
            )
        );
        if !report.cache_refreshed.is_empty() {
            println!(
                "{}",
                fmt_kv(
                    "  ",
                    "caches",
                    13,
                    &report.cache_refreshed.join(", "),
                    styled
                )
            );
        }
        if do_notify {
            println!(
                "{}",
                fmt_kv("  ", "notify", 13, &report.notification_status, styled)
            );
        }
        for note in &report.notes {
            eprintln_note(note);
        }
    }
    Ok(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsItem {
    pub title: String,
    pub pub_date: String,
}

fn unescape_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// Parses RSS `<item>` headlines from `https://archlinux.org/feeds/news/`.
#[must_use]
pub fn parse_arch_news_rss(xml: &str, max_items: usize) -> Vec<NewsItem> {
    let mut items = Vec::new();
    let mut rest = xml;
    while items.len() < max_items {
        let Some(start) = rest.find("<item>") else {
            break;
        };
        let after_start = &rest[start + 6..];
        let Some(end) = after_start.find("</item>") else {
            break;
        };
        let block = &after_start[..end];
        rest = &after_start[end + 7..];

        let title = extract_xml_tag(block, "title").map(|t| unescape_xml_entities(t.trim()));
        let pub_date = extract_xml_tag(block, "pubDate").map(|d| d.trim().to_owned());
        if let Some(title) = title
            && !title.is_empty()
        {
            items.push(NewsItem {
                title,
                pub_date: pub_date.unwrap_or_default(),
            });
        }
    }
    items
}

fn extract_xml_tag<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(&block[start..end])
}

/// Prints a short pre-update checklist (Arch News headline when Arch/CachyOS is online).
pub fn print_pre_update_checklist(backends: &HostBackends, cfg: &Config) {
    if !cfg.updates.guided_checklist || backends.arch.is_none() {
        return;
    }
    if probe_network_status().state == NetworkState::Offline {
        return;
    }
    let Some(curl) = find_in_path("curl") else {
        return;
    };
    let out = Command::new(curl)
        .args(["--fail", "--silent", "--max-time", "4", ARCH_NEWS_URL])
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .output();
    if let Ok(o) = out
        && o.status.success()
    {
        let xml = String::from_utf8_lossy(&o.stdout);
        let items = parse_arch_news_rss(&xml, 2);
        if !items.is_empty() {
            let styled = stderr_styled();
            let _ = writeln!(
                io::stderr(),
                "{}",
                paint("Arch Linux News:", BOLD_CYAN, styled)
            );
            for item in items {
                let date = if item.pub_date.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", paint(&item.pub_date, DIM, styled))
                };
                let _ = writeln!(io::stderr(), "  - {}{date}", item.title);
            }
        }
    }
}

#[must_use]
pub fn count_etc_suffix_files(dir: &Path, suffixes: &[&str]) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if suffixes.iter().any(|suf| s.ends_with(suf)) {
            count += 1;
        }
    }
    count
}

fn dir_files_total_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Prints a distro-aware post-update summary checklist (zero root required).
pub fn print_post_update_checklist(backends: &HostBackends, cfg: &Config) {
    if !cfg.updates.guided_checklist {
        return;
    }
    let styled = stdout_styled();
    let mut lines: Vec<(String, String)> = Vec::new();

    if backends.arch.is_some() {
        let pacnew = count_etc_suffix_files(Path::new("/etc"), &[".pacnew", ".pacsave"]);
        if pacnew > 0 {
            lines.push((
                ".pacnew".to_owned(),
                format!("{pacnew} file(s) in /etc (review with pacdiff)"),
            ));
        }
        if let Some(pacman) = find_in_path("pacman")
            && let Some((_, out)) = run_read_cmd(&pacman, &["-Qdtq"], &[0, 1])
        {
            let orphans = parse_nonempty_line_count(&out);
            if orphans > 0 {
                lines.push((
                    "orphans".to_owned(),
                    format!(
                        "{orphans} unused package(s) (preview with 'rig clean --orphans --dry-run')"
                    ),
                ));
            }
        }
        let pc = PacmanConfInfo::probe_system();
        let cache_bytes: u64 = pc
            .cache_dirs
            .iter()
            .map(|d| dir_files_total_bytes(Path::new(d)))
            .sum();
        if cache_bytes > 0 {
            lines.push((
                "pkg cache".to_owned(),
                format!(
                    "{} (preview cleanup with 'rig clean --cache --dry-run')",
                    format_bytes_iec(rig_core::ByteSize(cache_bytes))
                ),
            ));
        }
        if let Some(krel) = running_kernel_release()
            && !Path::new(&format!("/usr/lib/modules/{krel}")).exists()
        {
            lines.push((
                "reboot".to_owned(),
                format!("recommended (running kernel {krel} modules replaced)"),
            ));
        }
    } else if backends.apt.is_some() {
        if apt_reboot_required() {
            lines.push((
                "reboot".to_owned(),
                "required (/var/run/reboot-required)".to_owned(),
            ));
        }
        let n = count_etc_suffix_files(Path::new("/etc"), &[".dpkg-new", ".dpkg-dist"]);
        if n > 0 {
            lines.push((
                "config".to_owned(),
                format!("{n} .dpkg-new/.dpkg-dist file(s) in /etc"),
            ));
        }
    } else if backends.dnf.is_some() || backends.zypper.is_some() {
        let n = count_etc_suffix_files(Path::new("/etc"), &[".rpmnew", ".rpmsave"]);
        if n > 0 {
            lines.push((
                "config".to_owned(),
                format!("{n} .rpmnew/.rpmsave file(s) in /etc"),
            ));
        }
    } else if backends.apk.is_some() {
        let n = count_etc_suffix_files(Path::new("/etc"), &[".apk-new"]);
        if n > 0 {
            lines.push(("config".to_owned(), format!("{n} .apk-new file(s) in /etc")));
        }
    }

    if !lines.is_empty() {
        println!("\n{}", paint("Post-update checklist:", BOLD_GREEN, styled));
        for (k, v) in lines {
            println!("{}", fmt_kv("  ", &k, 13, &v, styled));
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn schedule_mappings_and_validation_reject_injection() {
        assert_eq!(schedule_to_on_calendar(&UpdateSchedule::Off), None);
        assert_eq!(
            schedule_to_on_calendar(&UpdateSchedule::Weekly).as_deref(),
            Some("Mon *-*-* 09:00:00")
        );
        assert_eq!(
            schedule_to_on_calendar(&UpdateSchedule::TwiceWeekly).as_deref(),
            Some("Mon,Thu *-*-* 09:00:00")
        );
        assert_eq!(
            schedule_to_on_calendar(&UpdateSchedule::Daily).as_deref(),
            Some("*-*-* 09:00:00")
        );
        assert!(validate_calendar_expr("Sun *-*-* 18:00:00").is_ok());
        assert!(validate_calendar_expr("").is_err());
        assert!(validate_calendar_expr("Mon; rm -rf /").is_err());
        assert!(validate_calendar_expr("Mon\nExecStart=evil").is_err());
        assert_eq!(
            schedule_to_cron(&UpdateSchedule::Weekly).as_deref(),
            Some("0 9 * * 1")
        );
    }

    #[test]
    fn cooldown_gating_prevents_hourly_spam() {
        let week = schedule_cooldown_secs(&UpdateSchedule::Weekly);
        assert!(!should_notify_now(0, None, 10_000, week, true));
        assert!(should_notify_now(3, None, 10_000, week, false));
        assert!(!should_notify_now(
            3,
            Some(10_000),
            10_000 + 3_600,
            week,
            false
        ));
        assert!(should_notify_now(
            3,
            Some(10_000),
            10_000 + week,
            week,
            false
        ));
        assert!(should_notify_now(3, Some(10_000), 10_000 + 60, week, true));
    }

    #[test]
    fn systemd_unit_rendering_quotes_paths_and_sets_startup_delay() {
        let svc = render_systemd_service(Path::new("/home/user/my bin/rig"));
        assert!(svc.contains("ExecStart=\"/home/user/my bin/rig\" check-updates --from-timer"));
        assert!(svc.contains("Type=oneshot"));
        let timer = render_systemd_timer("Mon *-*-* 09:00:00");
        assert!(timer.contains("OnCalendar=Mon *-*-* 09:00:00"));
        assert!(timer.contains("OnStartupSec=5m"));
        assert!(timer.contains("Persistent=true"));
    }

    #[test]
    fn parse_arch_news_rss_extracts_unescaped_items_and_handles_malformed() {
        let xml = r#"<?xml version="1.0"?>
<rss><channel><title>Arch Linux: Recent news updates</title>
<item><title>Manual intervention &amp; upgrade note</title><pubDate>Mon, 28 Dec 2026 10:00:00 +0000</pubDate></item>
<item><title>Second &lt;item&gt;</title><pubDate>Sun, 27 Dec 2026 09:00:00 +0000</pubDate></item>
<item><title>Third skipped</title><pubDate>Sat, 26 Dec 2026 08:00:00 +0000</pubDate></item>
</channel></rss>"#;
        let items = parse_arch_news_rss(xml, 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Manual intervention & upgrade note");
        assert_eq!(items[1].title, "Second <item>");
        assert!(parse_arch_news_rss("<item><title>unclosed", 2).is_empty());
    }

    #[test]
    fn count_helpers_handle_apt_snap_and_etc_suffixes() {
        assert_eq!(
            parse_apt_upgradable_count("Listing...\nbash/stable 5.3 amd64 [upgradable]\n\n"),
            1
        );
        assert_eq!(parse_snap_refresh_list_count("All snaps up to date.\n"), 0);
        assert_eq!(
            parse_snap_refresh_list_count(
                "Name  Version  Rev  Size  Publisher  Notes\nvlc   3.0.21   123  300MB videolan  -\n"
            ),
            1
        );
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("pacman.conf.pacnew"), "a").unwrap();
        fs::write(dir.path().join("fstab.pacsave"), "b").unwrap();
        fs::write(dir.path().join("hosts"), "c").unwrap();
        assert_eq!(
            count_etc_suffix_files(dir.path(), &[".pacnew", ".pacsave"]),
            2
        );
    }

    #[test]
    fn schedule_custom_cron_and_validation_edge_cases() {
        assert_eq!(schedule_to_cron(&UpdateSchedule::Off), None);
        assert_eq!(
            schedule_to_cron(&UpdateSchedule::Daily).as_deref(),
            Some("0 9 * * *")
        );
        assert_eq!(
            schedule_to_cron(&UpdateSchedule::TwiceWeekly).as_deref(),
            Some("0 9 * * 1,4")
        );
        assert!(
            schedule_to_cron(&UpdateSchedule::Custom("Mon *-*-* 08:00:00".to_owned()))
                .unwrap()
                .contains("custom OnCalendar")
        );
        assert_eq!(
            schedule_to_on_calendar(&UpdateSchedule::Custom("Mon *-*-* 08:00:00".to_owned()))
                .as_deref(),
            Some("Mon *-*-* 08:00:00")
        );
        assert_eq!(
            schedule_to_on_calendar(&UpdateSchedule::Custom("bad;cmd".to_owned())),
            None
        );
        assert_eq!(schedule_cooldown_secs(&UpdateSchedule::Off), 0);
        assert_eq!(schedule_cooldown_secs(&UpdateSchedule::Daily), 20 * 3_600);
        assert_eq!(
            schedule_cooldown_secs(&UpdateSchedule::TwiceWeekly),
            72 * 3_600
        );
        assert_eq!(
            schedule_cooldown_secs(&UpdateSchedule::Custom("daily".to_owned())),
            20 * 3_600
        );
        assert!(validate_calendar_expr(&"a".repeat(129)).is_err());
        for bad in ["a$b", "a`b`", "a|b", "a&b", "a>b", "a<b", "a\\b", "a\tb"] {
            assert!(
                validate_calendar_expr(bad).is_err(),
                "expected err for {bad:?}"
            );
        }
    }

    #[test]
    fn notify_state_round_trips_and_handles_corruption_and_extract_helpers() {
        let tmp = TempDir::new().unwrap();
        assert!(read_notify_state(Some(tmp.path())).is_none());
        let st = NotifyState {
            last_notified_secs: 1_700_000_123,
            last_count: 7,
        };
        write_notify_state(Some(tmp.path()), &st);
        let loaded = read_notify_state(Some(tmp.path())).expect("notify state");
        assert_eq!(loaded.last_notified_secs, 1_700_000_123);
        assert_eq!(loaded.last_count, 7);

        fs::write(tmp.path().join(NOTIFY_STATE_FILE), "{bad json").unwrap();
        assert!(read_notify_state(Some(tmp.path())).is_none());
        assert!(read_notify_state(None).is_none());

        assert_eq!(
            extract_nonempty_lines("  a  \n\n b\n"),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            extract_apt_upgradable_lines("Listing...\nfoo/stable 1.2\n"),
            vec!["foo/stable 1.2".to_owned()]
        );
        assert!(extract_snap_refresh_lines("All snaps up to date.").is_empty());
        assert!(extract_snap_refresh_lines("").is_empty());
        assert_eq!(
            extract_snap_refresh_lines("Name Version\nvlc 3.0\n"),
            vec!["vlc 3.0".to_owned()]
        );

        let mut det = LiveUpdateDetails::default();
        assert!(!det.any_checked());
        assert_eq!(det.total_known(), 0);
        det.flatpak_updates = Some(2);
        det.snap_updates = Some(1);
        assert!(det.any_checked());
        assert_eq!(det.total_known(), 3);
    }

    #[tokio::test]
    async fn check_updates_warm_caches_and_cli_check_updates_work_with_mock_backends() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("cache");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();

        let fp_bin = tmp.path().join("flatpak");
        fs::write(
            &fp_bin,
            r#"#!/bin/sh
if [ "$1" = "remote-ls" ] && [ "$2" = "--updates" ]; then
  printf 'org.gnome.Calculator\norg.mozilla.firefox\n'
  exit 0
fi
if [ "$1" = "remote-ls" ]; then
  printf 'org.gnome.Calculator\tCalculator\t46.0\tstable\tflathub\n'
  exit 0
fi
if [ "$1" = "list" ]; then
  printf 'org.gnome.Calculator\t46.0\tstable\tuser\tflathub\tCalculator\n'
  exit 0
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&fp_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let snap_bin = tmp.path().join("snap");
        fs::write(
            &snap_bin,
            r#"#!/bin/sh
if [ "$1" = "refresh" ] && [ "$2" = "--list" ]; then
  printf 'Name Version Rev Size Publisher Notes\nvlc 3.0.21 2 100MB videolan -\n'
  exit 0
fi
if [ "$1" = "list" ]; then
  printf 'Name Version Rev Tracking Publisher Notes\nvlc 3.0.20 1 stable videolan -\n'
  exit 0
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&snap_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let backends = HostBackends {
            arch: None,
            aur: None,
            apt: None,
            dnf: None,
            zypper: None,
            apk: None,
            flatpak: Some(Arc::new(rig_backends::FlatpakBackend::new(
                rig_backends::FlatpakBackendConfig {
                    flatpak_bin: fp_bin,
                },
            ))),
            snap: Some(Arc::new(rig_backends::SnapBackend::new(
                rig_backends::SnapBackendConfig { snap_bin },
            ))),
            aur_scoped: false,
        };

        let online = check_updates_concurrent(&backends, false);
        assert_eq!(online.flatpak_updates, Some(2));
        assert_eq!(online.snap_updates, Some(1));
        assert_eq!(online.total_known(), 3);

        let offline = check_updates_concurrent(&backends, true);
        assert_eq!(offline.flatpak_updates, None);
        assert_eq!(offline.snap_updates, None);

        let cache_file = cache_dir.join("catalog-test.rkyv");
        let app_paths = AppPaths {
            config_file: None,
            themes_dir: None,
            cache_file: Some(cache_file.clone()),
            data_dir: None,
            state_dir: Some(state_dir),
            lock_file: None,
        };
        let cfg = Config::default();
        let cancel = CancellationToken::new();
        let warmed = warm_user_caches(&backends, Some(&cache_file), "test", &cfg, &cancel).await;
        assert!(warmed.contains(&"extras".to_owned()));
        assert!(cache_dir.join("installed-extras.rkyv").is_file());

        assert_eq!(
            run_cli_check_updates(
                &backends,
                &cfg,
                &app_paths,
                "test",
                CheckUpdatesOpts {
                    notify: false,
                    refresh_cache: false,
                    force: false,
                    from_timer: false,
                    json: true,
                },
            )
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            run_cli_check_updates(
                &backends,
                &cfg,
                &app_paths,
                "test",
                CheckUpdatesOpts {
                    notify: true,
                    refresh_cache: true,
                    force: false,
                    from_timer: false,
                    json: false,
                },
            )
            .await
            .unwrap(),
            0
        );
    }
}
