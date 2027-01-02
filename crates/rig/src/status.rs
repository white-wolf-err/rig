use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rig_backends::{
    Backend, DnfFlavor, FlatpakBackend, PacmanConfInfo, QueryContext, SnapBackend, SourceStamp,
    apt_reboot_required, running_kernel_release,
};
use rig_core::{ByteSize, Catalog, LockStatus, Package, PkgScope, format_bytes_iec};
use rig_exec::find_in_path;
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{CliListOpts, HostBackends, load_or_sync_catalog};
use crate::cli_style::{
    BOLD_CYAN, BOLD_WHITE, CYAN, DIM, Tone, eprintln_note, fmt_count, fmt_heading, fmt_history_row,
    fmt_kv, fmt_section, fmt_status, paint, stderr_styled, stdout_styled,
};
use crate::doctor::{NetworkState, probe_network_status};
use crate::ops::{
    dir_regular_file_bytes, format_unix_utc, read_active_run_marker, read_recent_history,
};
use crate::paths::AppPaths;
use crate::updates::{check_updates_concurrent, count_etc_suffix_files, run_read_cmd};

#[derive(Debug, Clone, Copy)]
pub struct StatusOpts {
    pub offline: bool,
    pub show_updates: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct PackageMetrics {
    pub native_total: usize,
    pub official: usize,
    pub foreign: usize,
    pub explicit: usize,
    pub deps: usize,
    pub orphans: usize,
    pub measured_size_count: usize,
    pub total_installed_bytes: u64,
    pub top_largest: Vec<(String, u64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct FlatpakCounts {
    pub apps_total: usize,
    pub apps_system: usize,
    pub apps_user: usize,
    pub runtimes: usize,
}

/// Computes exact installed package counts and disk-size sums from a real [`Catalog`].
#[must_use]
pub(crate) fn compute_package_metrics(catalog: &Catalog) -> PackageMetrics {
    let mut metrics = PackageMetrics::default();
    let mut sizes: Vec<(String, u64)> = Vec::new();
    let mut seen_keys = BTreeSet::new();

    for pkg in &catalog.packages {
        if !pkg.installed {
            continue;
        }
        let dedup = (
            pkg.key.backend,
            pkg.key.repo.as_str(),
            pkg.key.scope,
            pkg.key.name.as_str(),
        );
        if !seen_keys.insert(dedup) {
            continue;
        }
        metrics.native_total += 1;
        if pkg.foreign {
            metrics.foreign += 1;
        } else {
            metrics.official += 1;
        }
        if pkg.explicit {
            metrics.explicit += 1;
        } else {
            metrics.deps += 1;
        }
        if pkg.orphan {
            metrics.orphans += 1;
        }
        if let Some(sz) = pkg.installed_size {
            metrics.measured_size_count += 1;
            metrics.total_installed_bytes = metrics.total_installed_bytes.saturating_add(sz.0);
            sizes.push((pkg.key.name.to_string(), sz.0));
        }
    }

    sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sizes.truncate(5);
    metrics.top_largest = sizes;
    metrics
}

/// Parses `flatpak list --app --columns=application,installation` output into `(system, user)`.
#[must_use]
pub(crate) fn parse_flatpak_scope_counts(stdout: &str) -> (usize, usize) {
    let mut system = 0usize;
    let mut user = 0usize;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let scope = trimmed
            .split('\t')
            .nth(1)
            .or_else(|| trimmed.split_whitespace().nth(1))
            .unwrap_or("system");
        if scope.eq_ignore_ascii_case("user") {
            user += 1;
        } else {
            system += 1;
        }
    }
    (system, user)
}

fn probe_flatpak_counts(fp: &FlatpakBackend) -> Option<FlatpakCounts> {
    let bin = fp.binary_path();
    let (_, apps_out) = run_read_cmd(
        bin,
        &["list", "--app", "--columns=application,installation"],
        &[0],
    )?;
    let (apps_system, apps_user) = parse_flatpak_scope_counts(&apps_out);
    let runtimes = run_read_cmd(bin, &["list", "--runtime", "--columns=application"], &[0])
        .map_or(0, |(_, out)| {
            out.lines().filter(|l| !l.trim().is_empty()).count()
        });
    Some(FlatpakCounts {
        apps_total: apps_system + apps_user,
        apps_system,
        apps_user,
        runtimes,
    })
}

fn probe_snap_count(snap: &SnapBackend) -> Option<usize> {
    let (_, out) = run_read_cmd(snap.binary_path(), &["list"], &[0])?;
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Some(0);
    }
    Some(
        lines
            .iter()
            .skip(usize::from(lines[0].starts_with("Name ")))
            .count(),
    )
}

fn probe_pkg_cache(backends: &HostBackends) -> Option<(PathBuf, u64)> {
    if backends.arch.is_some() {
        let conf = PacmanConfInfo::probe_system();
        let dir = conf
            .cache_dirs
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("/var/cache/pacman/pkg"));
        let bytes = dir_regular_file_bytes(&dir, Some(".pkg.tar.zst"))
            .saturating_add(dir_regular_file_bytes(&dir, Some(".pkg.tar.xz")));
        Some((dir, bytes))
    } else if backends.apt.is_some() {
        let dir = PathBuf::from("/var/cache/apt/archives");
        let bytes = dir_regular_file_bytes(&dir, Some(".deb"));
        Some((dir, bytes))
    } else if let Some(dnf) = &backends.dnf {
        let dir = if dnf.flavor() == DnfFlavor::Dnf5 {
            PathBuf::from("/var/cache/libdnf5")
        } else {
            PathBuf::from("/var/cache/dnf")
        };
        let bytes = dir_regular_file_bytes(&dir, None);
        Some((dir, bytes))
    } else {
        None
    }
}

fn probe_config_drift(backends: &HostBackends) -> Option<(&'static str, usize)> {
    if backends.arch.is_some() {
        Some((
            ".pacnew",
            count_etc_suffix_files(Path::new("/etc"), &[".pacnew", ".pacsave"]),
        ))
    } else if backends.apt.is_some() {
        Some((
            ".dpkg-new",
            count_etc_suffix_files(Path::new("/etc"), &[".dpkg-new", ".dpkg-dist"]),
        ))
    } else if backends.dnf.is_some() || backends.zypper.is_some() {
        Some((
            ".rpmnew",
            count_etc_suffix_files(Path::new("/etc"), &[".rpmnew", ".rpmsave"]),
        ))
    } else if backends.apk.is_some() {
        Some((
            ".apk-new",
            count_etc_suffix_files(Path::new("/etc"), &[".apk-new"]),
        ))
    } else {
        None
    }
}

fn probe_reboot_note(backends: &HostBackends, kernel: Option<&str>) -> Option<(bool, String)> {
    if backends.arch.is_some() {
        let krel = kernel?;
        if !Path::new(&format!("/usr/lib/modules/{krel}")).exists() {
            Some((
                true,
                format!("recommended (running kernel {krel} modules replaced)"),
            ))
        } else {
            Some((false, "ok (running kernel modules present)".to_owned()))
        }
    } else if backends.apt.is_some() {
        if apt_reboot_required() {
            Some((true, "required (/var/run/reboot-required)".to_owned()))
        } else {
            Some((false, "not required".to_owned()))
        }
    } else {
        None
    }
}

fn print_update_lines_section(label: &str, lines: &[String], styled: bool, out: &mut impl Write) {
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out, "  {}", paint(label, BOLD_CYAN, styled));
    for line in lines {
        let _ = writeln!(out, "    {line}");
    }
}

/// Runs `rig status [--offline] [--updates] [--json]` showing real package counts,
/// installed sizes, pending updates, locks, cache size, drift files, and last transaction.
pub async fn run_cli_status(
    backends: &HostBackends,
    app_paths: &AppPaths,
    distro: &str,
    is_arch: bool,
    opts: StatusOpts,
) -> color_eyre::Result<i32> {
    let cancel = CancellationToken::new();
    let network_diag = probe_network_status();
    let skip_network = opts.offline || network_diag.state == NetworkState::Offline;
    let kernel = running_kernel_release();
    let primary = backends.primary_backend();
    let stamps = backends.primary_source_stamps();

    let catalog_fut = async {
        match &primary {
            Some(b) => load_or_sync_catalog(
                b.as_ref(),
                stamps,
                app_paths.cache_file.as_deref(),
                distro,
                &cancel,
            )
            .await
            .ok(),
            None => None,
        }
    };
    let detect_fut = async {
        match &primary {
            Some(b) => Some((b.id().to_string(), b.detect(&cancel).await.version)),
            None => None,
        }
    };
    let side_fut = tokio::task::spawn_blocking({
        let backends_cloned = backends.clone();
        move || {
            let (fp, sn, upd) = std::thread::scope(|s| {
                let fp_h = s.spawn(|| {
                    backends_cloned
                        .flatpak
                        .as_deref()
                        .and_then(probe_flatpak_counts)
                });
                let sn_h = s.spawn(|| backends_cloned.snap.as_deref().and_then(probe_snap_count));
                let upd_h = s.spawn(|| {
                    if skip_network {
                        None
                    } else {
                        Some(check_updates_concurrent(&backends_cloned, false))
                    }
                });
                (
                    fp_h.join().ok().flatten(),
                    sn_h.join().ok().flatten(),
                    upd_h.join().ok().flatten(),
                )
            });
            (fp, sn, upd)
        }
    });

    let (catalog, primary_info, side_res) = tokio::join!(catalog_fut, detect_fut, side_fut);
    let (flatpak_counts, snap_count, live_updates) = side_res.unwrap_or((None, None, None));

    let pkg_metrics = catalog.as_deref().map(compute_package_metrics);
    let grand_total = pkg_metrics.as_ref().map_or(0, |m| m.native_total)
        + flatpak_counts.as_ref().map_or(0, |f| f.apps_total)
        + snap_count.unwrap_or(0);

    let registry = backends.to_registry();
    let mut lock_names_unlocked = Vec::new();
    let mut lock_issues = Vec::new();
    for b in registry.list() {
        let id = b.id().to_string();
        match b.check_locks() {
            LockStatus::Unlocked => lock_names_unlocked.push(id),
            LockStatus::Locked {
                holder_pid,
                holder_cmd,
                ..
            } => lock_issues.push(format!(
                "{id}: locked (pid={holder_pid:?}, cmd={holder_cmd:?})"
            )),
            LockStatus::Unknown { reason, .. } => {
                lock_issues.push(format!("{id}: unknown ({reason})"));
            }
        }
    }

    let pkg_cache = probe_pkg_cache(backends);
    let config_drift = probe_config_drift(backends);
    let reboot_note = probe_reboot_note(backends, kernel.as_deref());
    let active_marker = read_active_run_marker(app_paths.state_dir.as_deref());
    let last_tx = read_recent_history(app_paths.state_dir.as_deref(), 1)
        .into_iter()
        .next();

    let updates_reason = if opts.offline {
        Some("skipped (--offline)")
    } else if network_diag.state == NetworkState::Offline {
        Some("skipped (no active default route)")
    } else {
        None
    };

    if opts.json {
        let updates_json = match &live_updates {
            Some(u) => json!({
                "checked": u.any_checked(),
                "reason": serde_json::Value::Null,
                "native_backend": u.native_backend,
                "native": u.native_updates,
                "aur": u.aur_updates,
                "flatpak": u.flatpak_updates,
                "snap": u.snap_updates,
                "total": u.any_checked().then_some(u.total_known()),
                "notes": u.notes,
                "packages": opts.show_updates.then(|| json!({
                    "native": u.native_lines,
                    "aur": u.aur_lines,
                    "flatpak": u.flatpak_lines,
                    "snap": u.snap_lines,
                })),
            }),
            None => json!({
                "checked": false,
                "reason": updates_reason,
                "native_backend": primary_info.as_ref().map(|(id, _)| id),
                "native": serde_json::Value::Null,
                "aur": serde_json::Value::Null,
                "flatpak": serde_json::Value::Null,
                "snap": serde_json::Value::Null,
                "total": serde_json::Value::Null,
                "notes": Vec::<String>::new(),
                "packages": serde_json::Value::Null,
            }),
        };

        let report = json!({
            "schema": 1,
            "distro": distro,
            "kernel": kernel,
            "primary_backend": primary_info.as_ref().map(|(id, ver)| json!({
                "id": id,
                "version": ver,
            })),
            "network": network_diag,
            "packages": {
                "grand_total": grand_total,
                "native": pkg_metrics,
                "flatpak": flatpak_counts,
                "snap": snap_count,
            },
            "updates": updates_json,
            "health": {
                "locks_unlocked": lock_names_unlocked,
                "lock_issues": lock_issues,
                "pkg_cache": pkg_cache.as_ref().map(|(dir, bytes)| json!({
                    "path": dir,
                    "bytes": bytes,
                })),
                "config_drift": config_drift.map(|(label, count)| json!({
                    "kind": label,
                    "count": count,
                })),
                "reboot": reboot_note.as_ref().map(|(needed, detail)| json!({
                    "required": needed,
                    "detail": detail,
                })),
                "active_recovery": active_marker.as_ref().map(|(path, m)| json!({
                    "label": m.label,
                    "pid": m.pid,
                    "path": path,
                })),
                "last_tx": last_tx.as_ref().map(|e| json!({
                    "timestamp_secs": e.timestamp_secs,
                    "timestamp_utc": format_unix_utc(e.timestamp_secs),
                    "action": e.action,
                    "packages": e.packages,
                    "exit_code": e.exit_code,
                    "success": e.success,
                })),
            },
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }

    let styled = stdout_styled();
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", fmt_heading("rig status", styled));
    let _ = writeln!(
        out,
        "{}",
        fmt_kv(
            "  ",
            "distro",
            13,
            &paint(distro, BOLD_WHITE, styled),
            styled
        )
    );
    if let Some(ref krel) = kernel {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv("  ", "kernel", 13, &paint(krel, CYAN, styled), styled)
        );
    }
    if let Some((id, ver)) = primary_info {
        let val = match ver {
            Some(v) => format!(
                "{} {}",
                paint(&id, BOLD_CYAN, styled),
                paint(&format!("({v})"), DIM, styled)
            ),
            None => paint(&id, BOLD_CYAN, styled),
        };
        let _ = writeln!(out, "{}", fmt_kv("  ", "backend", 13, &val, styled));
    }
    let net_tone = match network_diag.state {
        NetworkState::RouteUp => Tone::Ok,
        NetworkState::Offline => Tone::Warn,
        NetworkState::Unknown => Tone::Muted,
    };
    let net_label = match network_diag.state {
        NetworkState::RouteUp => "online",
        NetworkState::Offline => "offline",
        NetworkState::Unknown => "unknown",
    };
    let _ = writeln!(
        out,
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

    let _ = writeln!(out, "\n{}", fmt_section("Packages", styled));
    if let Some(ref m) = pkg_metrics {
        let mut sources = vec![format!("{} native", m.native_total)];
        if let Some(ref fp) = flatpak_counts {
            sources.push(format!("{} flatpak", fp.apps_total));
        }
        if let Some(sn) = snap_count {
            sources.push(format!("{sn} snap"));
        }
        if sources.len() > 1 {
            let _ = writeln!(
                out,
                "{}",
                fmt_kv(
                    "  ",
                    "total",
                    13,
                    &format!(
                        "{} {}",
                        paint(&format!("{grand_total} installed"), BOLD_WHITE, styled),
                        paint(&format!("({})", sources.join(", ")), DIM, styled)
                    ),
                    styled
                )
            );
        }
        let native_val = if is_arch || (m.official > 0 && m.foreign > 0) {
            let foreign_label = if is_arch { "aur/foreign" } else { "foreign" };
            format!(
                "{} installed {}",
                m.native_total,
                paint(
                    &format!("({} official, {} {foreign_label})", m.official, m.foreign),
                    DIM,
                    styled
                )
            )
        } else {
            format!("{} installed", m.native_total)
        };
        let _ = writeln!(out, "{}", fmt_kv("  ", "native", 13, &native_val, styled));
        let orphan_str = if m.orphans > 0 {
            fmt_status(
                &format!(
                    "{} {}",
                    m.orphans,
                    if m.orphans == 1 { "orphan" } else { "orphans" }
                ),
                Tone::Warn,
                styled,
            )
        } else {
            "0 orphans".to_owned()
        };
        let breakdown_val = if !is_arch && m.explicit == 0 && m.deps == m.native_total {
            orphan_str
        } else {
            format!("{} explicit, {} deps, {orphan_str}", m.explicit, m.deps)
        };
        let _ = writeln!(
            out,
            "{}",
            fmt_kv("  ", "breakdown", 13, &breakdown_val, styled)
        );
    } else {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv(
                "  ",
                "native",
                13,
                &fmt_status("unavailable", Tone::Muted, styled),
                styled
            )
        );
    }

    if let Some(ref fp) = flatpak_counts {
        let mut detail = format!(
            "{} apps ({} system, {} user)",
            fp.apps_total, fp.apps_system, fp.apps_user
        );
        if fp.runtimes > 0 {
            detail.push_str(&format!(" · {} runtimes", fp.runtimes));
        }
        let _ = writeln!(out, "{}", fmt_kv("  ", "flatpak", 13, &detail, styled));
    }
    if let Some(sn) = snap_count {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv("  ", "snap", 13, &format!("{sn} installed"), styled)
        );
    }
    if let Some(ref m) = pkg_metrics
        && m.measured_size_count > 0
    {
        let sz_text = format_bytes_iec(ByteSize(m.total_installed_bytes));
        let val = if m.measured_size_count < m.native_total {
            format!(
                "{} {}",
                paint(&sz_text, CYAN, styled),
                paint(
                    &format!("({}/{} measured)", m.measured_size_count, m.native_total),
                    DIM,
                    styled
                )
            )
        } else {
            paint(&sz_text, CYAN, styled)
        };
        let _ = writeln!(out, "{}", fmt_kv("  ", "installed sz", 13, &val, styled));
        if !m.top_largest.is_empty() {
            let items: Vec<String> = m
                .top_largest
                .iter()
                .map(|(n, b)| {
                    format!(
                        "{n} {}",
                        paint(
                            &format!("({})", format_bytes_iec(ByteSize(*b))),
                            DIM,
                            styled
                        )
                    )
                })
                .collect();
            let _ = writeln!(
                out,
                "{}",
                fmt_kv("  ", "top largest", 13, &items.join(", "), styled)
            );
        }
    }

    let _ = writeln!(out, "\n{}", fmt_section("Updates", styled));
    match &live_updates {
        Some(u) => {
            print_update_count_row(
                u.native_backend.as_deref(),
                u.native_updates,
                styled,
                &mut out,
            );
            if backends.aur.is_some() {
                print_update_count_row(Some("aur"), u.aur_updates, styled, &mut out);
            }
            if backends.flatpak.is_some() {
                print_update_count_row(Some("flatpak"), u.flatpak_updates, styled, &mut out);
            }
            if backends.snap.is_some() {
                print_update_count_row(Some("snap"), u.snap_updates, styled, &mut out);
            }
            if u.any_checked() {
                let total = u.total_known();
                let tone = if total > 0 { Tone::Warn } else { Tone::Ok };
                let hint = if total > 0 && !opts.show_updates {
                    format!(
                        " {}",
                        paint("(run 'rig status --updates' or 'rig update')", DIM, styled)
                    )
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_kv(
                        "  ",
                        "total",
                        13,
                        &format!("{}{hint}", fmt_status(&total.to_string(), tone, styled)),
                        styled
                    )
                );
            } else {
                let _ = writeln!(
                    out,
                    "{}",
                    fmt_kv(
                        "  ",
                        "total",
                        13,
                        &fmt_status("unknown", Tone::Muted, styled),
                        styled
                    )
                );
            }
            if opts.show_updates && u.total_known() > 0 {
                let _ = writeln!(out);
                print_update_lines_section(
                    u.native_backend.as_deref().unwrap_or("native"),
                    &u.native_lines,
                    styled,
                    &mut out,
                );
                print_update_lines_section("aur", &u.aur_lines, styled, &mut out);
                print_update_lines_section("flatpak", &u.flatpak_lines, styled, &mut out);
                print_update_lines_section("snap", &u.snap_lines, styled, &mut out);
            }
            for note in &u.notes {
                eprintln_note(note);
            }
        }
        None => {
            let reason = updates_reason.unwrap_or("not checked");
            let _ = writeln!(
                out,
                "{}",
                fmt_kv(
                    "  ",
                    "status",
                    13,
                    &fmt_status(reason, Tone::Muted, styled),
                    styled
                )
            );
        }
    }

    let _ = writeln!(out, "\n{}", fmt_section("System & Health", styled));
    let lock_val = if lock_issues.is_empty() {
        format!(
            "{} {}",
            fmt_status("all unlocked", Tone::Ok, styled),
            paint(
                &format!("({})", lock_names_unlocked.join(", ")),
                DIM,
                styled
            )
        )
    } else {
        fmt_status(&lock_issues.join("; "), Tone::Err, styled)
    };
    let _ = writeln!(out, "{}", fmt_kv("  ", "locks", 13, &lock_val, styled));

    if let Some((dir, bytes)) = pkg_cache {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv(
                "  ",
                "pkg cache",
                13,
                &format!(
                    "{} {}",
                    paint(&format_bytes_iec(ByteSize(bytes)), CYAN, styled),
                    paint(&format!("({})", dir.display()), DIM, styled)
                ),
                styled
            )
        );
    }
    if let Some((label, count)) = config_drift {
        let val = if count > 0 {
            fmt_status(&format!("{count} file(s) in /etc"), Tone::Warn, styled)
        } else {
            fmt_status("none in /etc", Tone::Ok, styled)
        };
        let _ = writeln!(out, "{}", fmt_kv("  ", label, 13, &val, styled));
    }
    if let Some((needed, detail)) = reboot_note {
        let tone = if needed { Tone::Warn } else { Tone::Ok };
        let _ = writeln!(
            out,
            "{}",
            fmt_kv(
                "  ",
                "reboot",
                13,
                &fmt_status(&detail, tone, styled),
                styled
            )
        );
    }
    if let Some((_, m)) = active_marker {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv(
                "  ",
                "recovery",
                13,
                &fmt_status(
                    &format!("stale marker '{}' (pid {})", m.label, m.pid),
                    Tone::Warn,
                    styled
                ),
                styled
            )
        );
    }
    if let Some(e) = last_tx {
        let ts = format_unix_utc(e.timestamp_secs);
        let pkgs = if e.packages.is_empty() {
            "-".to_owned()
        } else {
            e.packages.join(", ")
        };
        let exit_str = e
            .exit_code
            .map_or_else(|| "none".to_owned(), |c| c.to_string());
        let row = fmt_history_row(&ts, e.success, &e.action, &pkgs, &exit_str, styled);
        let _ = writeln!(out, "{}", fmt_kv("  ", "last tx", 13, &row, styled));
    } else {
        let _ = writeln!(
            out,
            "{}",
            fmt_kv(
                "  ",
                "last tx",
                13,
                &paint("none recorded", DIM, styled),
                styled
            )
        );
    }
    let _ = writeln!(
        out,
        "\n  {}",
        paint(
            "Tip: run 'rig list --installed -i' for pacman -Qi style details (add --json for scripts).",
            DIM,
            styled
        )
    );
    Ok(0)
}

fn print_update_count_row(
    label: Option<&str>,
    count: Option<usize>,
    styled: bool,
    out: &mut impl Write,
) {
    let Some(name) = label else {
        return;
    };
    let val = match count {
        Some(0) => fmt_status("0", Tone::Ok, styled),
        Some(n) => fmt_status(&n.to_string(), Tone::Warn, styled),
        None => fmt_status("unknown", Tone::Muted, styled),
    };
    let _ = writeln!(out, "{}", fmt_kv("  ", name, 13, &val, styled));
}

/// Parses blank-line-separated `Key : Value` blocks (such as `pacman -Qi`, `dpkg-query -s`,
/// `rpm -qi`, or `flatpak info`) preserving field order and wrapped continuation lines.
#[must_use]
pub(crate) fn parse_kv_blocks(stdout: &str) -> Vec<Vec<(String, String)>> {
    let mut blocks = Vec::new();
    let mut current: Vec<(String, String)> = Vec::new();

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some((_, last_val)) = current.last_mut()
        {
            let cont = line.trim();
            if !cont.is_empty() {
                if !last_val.is_empty() {
                    last_val.push('\n');
                }
                last_val.push_str(cont);
            }
            continue;
        }
        if let Some((key, val)) = line.split_once(':')
            && !line.starts_with(' ')
            && !line.starts_with('\t')
        {
            current.push((key.trim().to_owned(), val.trim().to_owned()));
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn block_field<'a>(block: &'a [(String, String)], keys: &[&str]) -> Option<&'a str> {
    for (k, v) in block {
        if keys.iter().any(|cand| k.eq_ignore_ascii_case(cand)) {
            return Some(v.split('\n').next().unwrap_or(v).trim());
        }
    }
    None
}

fn print_styled_kv_block(
    block: &[(String, String)],
    styled: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let width = block
        .iter()
        .map(|(k, _)| k.len())
        .max()
        .unwrap_or(14)
        .min(20);
    for (k, v) in block {
        let mut lines = v.split('\n');
        let first = lines.next().unwrap_or("");
        let styled_val = if k.eq_ignore_ascii_case("Name") || k.eq_ignore_ascii_case("Package") {
            paint(first, BOLD_WHITE, styled)
        } else if k.eq_ignore_ascii_case("Version") || k.eq_ignore_ascii_case("URL") {
            paint(first, CYAN, styled)
        } else if k.eq_ignore_ascii_case("Install Date") || k.eq_ignore_ascii_case("Build Date") {
            paint(first, DIM, styled)
        } else if first.contains("Explicitly installed") {
            paint(first, BOLD_CYAN, styled)
        } else {
            first.to_owned()
        };
        writeln!(out, "{}", fmt_kv("", k, width, &styled_val, styled))?;
        let pad = " ".repeat(width + 3);
        for cont in lines {
            writeln!(out, "{pad}{cont}")?;
        }
    }
    Ok(())
}

fn kv_block_to_json(block: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in block {
        map.insert(k.clone(), v.replace('\n', " "));
    }
    map
}

/// Parses `rpm -qai` output into package blocks without breaking on wrapped `Signature:` or
/// `Distribution:` lines inside `Description:`.
#[must_use]
pub(crate) fn parse_rpm_qai_blocks(stdout: &str) -> Vec<Vec<(String, String)>> {
    let mut blocks = Vec::new();
    let mut current: Vec<(String, String)> = Vec::new();
    let mut in_description = false;
    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let valid_header_key = !line.starts_with(' ')
                && !line.starts_with('\t')
                && !key.is_empty()
                && k.chars().all(|c| c.is_ascii_alphabetic() || c == ' ');
            let is_name_header = valid_header_key && key == "Name";
            if is_name_header && !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
                in_description = false;
            }
            if valid_header_key && (!in_description || is_name_header) {
                in_description = key == "Description";
                current.push((key.to_owned(), v.trim().to_owned()));
                continue;
            }
        }
        if !line.trim().is_empty()
            && let Some((_, last_val)) = current.last_mut()
        {
            if !last_val.is_empty() {
                last_val.push('\n');
            }
            last_val.push_str(line.trim());
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

/// Parses `apk info --no-network -d -w -s -R -r -P` sections (`<pkg-ver> <field>:\n<values>`).
#[must_use]
pub(crate) fn parse_apk_info_blocks(stdout: &str) -> Vec<Vec<(String, String)>> {
    let mut by_pkg: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut current_pkg: Option<String> = None;
    let mut current_field: Option<String> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() {
            current_pkg = None;
            current_field = None;
            continue;
        }
        if let Some(header) = line.strip_suffix(':')
            && let Some((pkg_ver, field_raw)) = header.split_once(' ')
            && !pkg_ver.is_empty()
            && !field_raw.is_empty()
            && !pkg_ver.contains('/')
        {
            let label = match field_raw.trim() {
                "description" => "Description",
                "webpage" => "URL",
                "installed size" => "Installed Size",
                "depends on" => "Depends On",
                "provides" => "Provides",
                "is required by" => "Required By",
                other => other,
            };
            if !by_pkg.contains_key(pkg_ver) {
                order.push(pkg_ver.to_owned());
                by_pkg.insert(
                    pkg_ver.to_owned(),
                    vec![("Package".to_owned(), pkg_ver.to_owned())],
                );
            }
            if let Some(fields) = by_pkg.get_mut(pkg_ver) {
                fields.push((label.to_owned(), String::new()));
            }
            current_pkg = Some(pkg_ver.to_owned());
            current_field = Some(label.to_owned());
            continue;
        }
        if let (Some(pkg_ver), Some(label)) = (&current_pkg, &current_field)
            && let Some(fields) = by_pkg.get_mut(pkg_ver)
            && let Some((_, val)) = fields.iter_mut().rev().find(|(k, _)| k == label)
        {
            if !val.is_empty() {
                val.push_str(", ");
            }
            val.push_str(line);
        }
    }

    order
        .into_iter()
        .filter_map(|k| by_pkg.remove(&k))
        .map(|fields| {
            fields
                .into_iter()
                .filter(|(k, v)| k == "Package" || !v.is_empty())
                .collect()
        })
        .collect()
}

/// Collects a pure [`rig_tui::SystemStatusSnapshot`] for the TUI `S` status overlay.
pub(crate) async fn collect_tui_status_snapshot(
    backends: &HostBackends,
    catalog: &Catalog,
    app_paths: &AppPaths,
    distro: &str,
    is_arch: bool,
) -> rig_tui::SystemStatusSnapshot {
    let cancel = CancellationToken::new();
    let network_diag = probe_network_status();
    let skip_network = network_diag.state == NetworkState::Offline;
    let kernel = running_kernel_release();
    let primary = backends.primary_backend();
    let primary_info = match &primary {
        Some(b) => {
            let det = b.detect(&cancel).await;
            match det.version {
                Some(v) => format!("{} ({v})", b.id()),
                None => b.id().to_string(),
            }
        }
        None => "none".to_owned(),
    };

    let backends_cloned = backends.clone();
    let (flatpak_counts, snap_count, live_updates) = tokio::task::spawn_blocking(move || {
        std::thread::scope(|s| {
            let fp_h = s.spawn(|| {
                backends_cloned
                    .flatpak
                    .as_deref()
                    .and_then(probe_flatpak_counts)
            });
            let sn_h = s.spawn(|| backends_cloned.snap.as_deref().and_then(probe_snap_count));
            let upd_h = s.spawn(|| {
                if skip_network {
                    None
                } else {
                    Some(check_updates_concurrent(&backends_cloned, false))
                }
            });
            (
                fp_h.join().ok().flatten(),
                sn_h.join().ok().flatten(),
                upd_h.join().ok().flatten(),
            )
        })
    })
    .await
    .unwrap_or((None, None, None));

    let m = compute_package_metrics(catalog);
    let registry = backends.to_registry();
    let mut unlocked = Vec::new();
    let mut issues = Vec::new();
    for b in registry.list() {
        let id = b.id().to_string();
        match b.check_locks() {
            LockStatus::Unlocked => unlocked.push(id),
            LockStatus::Locked {
                holder_pid,
                holder_cmd,
                ..
            } => issues.push(format!(
                "{id}: locked (pid={holder_pid:?}, cmd={holder_cmd:?})"
            )),
            LockStatus::Unknown { reason, .. } => issues.push(format!("{id}: unknown ({reason})")),
        }
    }
    let locks_summary = if issues.is_empty() {
        format!("all unlocked ({})", unlocked.join(", "))
    } else {
        issues.join("; ")
    };

    let cache_label = probe_pkg_cache(backends)
        .map(|(dir, bytes)| format!("{} ({})", format_bytes_iec(ByteSize(bytes)), dir.display()));
    let config_drift = probe_config_drift(backends).map(|(k, c)| (k.to_owned(), c));
    let reboot_note = probe_reboot_note(backends, kernel.as_deref()).map(|(_, detail)| detail);
    let last_tx = read_recent_history(app_paths.state_dir.as_deref(), 1)
        .into_iter()
        .next()
        .map(|e| {
            let status = if e.success { "ok" } else { "failed" };
            let pkgs = if e.packages.is_empty() {
                "-".to_owned()
            } else {
                e.packages.join(", ")
            };
            format!(
                "{} [{status}] {} {pkgs}",
                format_unix_utc(e.timestamp_secs),
                e.action
            )
        });
    let net_label = match network_diag.state {
        NetworkState::RouteUp => "online",
        NetworkState::Offline => "offline",
        NetworkState::Unknown => "unknown",
    };

    rig_tui::SystemStatusSnapshot {
        distro: distro.to_owned(),
        kernel,
        backend_label: primary_info,
        network_summary: format!("{net_label} ({})", network_diag.detail),
        native_total: m.native_total,
        official: m.official,
        foreign: m.foreign,
        is_arch,
        explicit: m.explicit,
        deps: m.deps,
        orphans: m.orphans,
        flatpak_apps_system: flatpak_counts.as_ref().map(|f| f.apps_system),
        flatpak_apps_user: flatpak_counts.as_ref().map(|f| f.apps_user),
        flatpak_runtimes: flatpak_counts.as_ref().map(|f| f.runtimes),
        snap_installed: snap_count,
        installed_bytes: (m.measured_size_count > 0).then_some(m.total_installed_bytes),
        measured_size_count: m.measured_size_count,
        top_largest: m.top_largest,
        updates_checked: live_updates.as_ref().is_some_and(|u| u.any_checked()),
        updates_native: live_updates.as_ref().and_then(|u| u.native_updates),
        updates_aur: live_updates.as_ref().and_then(|u| u.aur_updates),
        updates_flatpak: live_updates.as_ref().and_then(|u| u.flatpak_updates),
        updates_snap: live_updates.as_ref().and_then(|u| u.snap_updates),
        locks_summary,
        cache_label,
        config_drift,
        reboot_note,
        last_tx,
    }
}

fn run_batch_info_blocks(
    backends: &HostBackends,
    native_filter: Option<&BTreeSet<String>>,
) -> Vec<Vec<(String, String)>> {
    let run_pacman_qi = |pacman: &Path, names: Option<&BTreeSet<String>>| {
        let mut args = vec!["--color", "never", "-Qi"];
        let owned: Vec<String>;
        if let Some(set) = names
            && set.len() <= 64
        {
            if set.is_empty() {
                return Vec::new();
            }
            args.push("--");
            owned = set.iter().cloned().collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            let mut full = args;
            full.extend(refs);
            return run_read_cmd(pacman, &full, &[0, 1])
                .map(|(_, out)| parse_kv_blocks(&out))
                .unwrap_or_default();
        }
        let blocks = run_read_cmd(pacman, &args, &[0])
            .map(|(_, out)| parse_kv_blocks(&out))
            .unwrap_or_default();
        match names {
            Some(set) => blocks
                .into_iter()
                .filter(|b| block_field(b, &["Name"]).is_some_and(|n| set.contains(n)))
                .collect(),
            None => blocks,
        }
    };

    if backends.arch.is_some()
        && let Some(pacman) = find_in_path("pacman")
    {
        return run_pacman_qi(&pacman, native_filter);
    }
    if backends.apt.is_some() {
        let raw = fs::read_to_string("/var/lib/dpkg/status").unwrap_or_default();
        let blocks = parse_kv_blocks(&raw);
        return match native_filter {
            Some(set) => blocks
                .into_iter()
                .filter(|b| block_field(b, &["Package"]).is_some_and(|n| set.contains(n)))
                .collect(),
            None => blocks,
        };
    }
    if (backends.dnf.is_some() || backends.zypper.is_some())
        && let Some(rpm) = find_in_path("rpm")
    {
        let out = run_read_cmd(&rpm, &["-qai"], &[0])
            .map(|(_, o)| o)
            .unwrap_or_default();
        let blocks = parse_rpm_qai_blocks(&out);
        return match native_filter {
            Some(set) => blocks
                .into_iter()
                .filter(|b| block_field(b, &["Name"]).is_some_and(|n| set.contains(n)))
                .collect(),
            None => blocks,
        };
    }
    if backends.apk.is_some()
        && let Some(apk) = find_in_path("apk")
    {
        let names: Vec<String> = match native_filter {
            Some(set) => set.iter().cloned().collect(),
            None => run_read_cmd(&apk, &["info", "--no-network"], &[0])
                .map(|(_, o)| {
                    o.lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        };
        if names.is_empty() {
            return Vec::new();
        }
        let mut blocks = Vec::new();
        for chunk in names.chunks(128) {
            let mut args = vec![
                "info",
                "--no-network",
                "-d",
                "-w",
                "-s",
                "-R",
                "-r",
                "-P",
                "--",
            ];
            for name in chunk {
                args.push(name.as_str());
            }
            if let Some((_, out)) = run_read_cmd(&apk, &args, &[0]) {
                blocks.extend(parse_apk_info_blocks(&out));
            }
        }
        return blocks;
    }
    Vec::new()
}

fn parse_flatpak_info_block(stdout: &str, app_id: &str, scope: PkgScope) -> Vec<(String, String)> {
    let mut fields = vec![
        ("Package".to_owned(), format!("flatpak/{app_id}")),
        (
            "Scope".to_owned(),
            if scope == PkgScope::User {
                "user"
            } else {
                "system"
            }
            .to_owned(),
        ),
    ];
    let mut saw_kv = false;
    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !saw_kv
            && let Some((title, desc)) = trimmed.split_once(" - ")
            && !title.contains(':')
        {
            fields.push(("Name".to_owned(), title.trim().to_owned()));
            fields.push(("Description".to_owned(), desc.trim().to_owned()));
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(':') {
            saw_kv = true;
            let k = key.trim();
            let v = val.trim();
            if !k.is_empty() && !v.is_empty() {
                fields.push((k.to_owned(), v.to_owned()));
            }
        }
    }
    fields
}

fn collect_flatpak_info_blocks(
    fp: &FlatpakBackend,
    pkgs: &[Package],
) -> Vec<Vec<(String, String)>> {
    // Query installed `(scope, app_id) -> [branch...]` once so multi-branch runtimes
    // (e.g. `org.gnome.Platform` 50 and 51) aren't silently dropped by `flatpak info`.
    let mut branches_by_scope_id: BTreeMap<(PkgScope, String), Vec<String>> = BTreeMap::new();
    if let Some((_, list_out)) = run_read_cmd(
        fp.binary_path(),
        &["list", "--columns=application,installation,branch"],
        &[0],
    ) {
        for raw in list_out.lines() {
            let mut cols = raw.split('\t');
            let (Some(id), Some(inst), Some(branch)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let id = id.trim();
            let branch = branch.trim();
            if id.is_empty() || branch.is_empty() {
                continue;
            }
            let scope = if inst.trim().eq_ignore_ascii_case("user") {
                PkgScope::User
            } else {
                PkgScope::System
            };
            let entry = branches_by_scope_id
                .entry((scope, id.to_owned()))
                .or_default();
            if !entry.iter().any(|b| b == branch) {
                entry.push(branch.to_owned());
            }
        }
    }

    let mut seen_scope_id = BTreeSet::new();
    let mut blocks = Vec::new();
    for pkg in pkgs {
        let key = (pkg.key.scope, pkg.key.name.to_string());
        if !seen_scope_id.insert(key.clone()) {
            continue;
        }
        let scope_flag = if pkg.key.scope == PkgScope::User {
            "--user"
        } else {
            "--system"
        };
        let branches: Vec<Option<&str>> = branches_by_scope_id
            .get(&key)
            .filter(|bs| !bs.is_empty())
            .map(|bs| bs.iter().map(|b| Some(b.as_str())).collect())
            .unwrap_or_else(|| vec![None]);
        for branch in branches {
            let mut cmd = Command::new(fp.binary_path());
            cmd.arg("info").arg(scope_flag).arg("--");
            match branch {
                Some(b) => {
                    cmd.arg(pkg.key.name.as_str()).arg(b);
                }
                None => {
                    cmd.arg(pkg.key.name.as_str());
                }
            }
            cmd.env("LC_ALL", "C")
                .env("LANG", "C")
                .env_remove("SUDO_ASKPASS")
                .env_remove("RIG_SUDO_PASS")
                .stdin(Stdio::null());
            if let Ok(out) = cmd.output()
                && out.status.success()
            {
                let text = String::from_utf8_lossy(&out.stdout);
                blocks.push(parse_flatpak_info_block(
                    &text,
                    pkg.key.name.as_str(),
                    pkg.key.scope,
                ));
            }
        }
    }
    blocks
}

fn matches_list_opts(pkg: &Package, opts: CliListOpts) -> bool {
    if opts.installed && !pkg.installed {
        return false;
    }
    if opts.updates && !pkg.has_update {
        return false;
    }
    if opts.orphans && !pkg.orphan {
        return false;
    }
    if opts.explicit && !(pkg.installed && pkg.explicit) {
        return false;
    }
    if opts.foreign && !pkg.foreign {
        return false;
    }
    true
}

fn pkg_to_json(pkg: &Package) -> serde_json::Value {
    json!({
        "backend": pkg.key.backend.as_str(),
        "repo": pkg.key.repo.as_str(),
        "scope": match pkg.key.scope {
            PkgScope::System => "system",
            PkgScope::User => "user",
        },
        "name": pkg.key.name.as_str(),
        "version": pkg.version.as_str(),
        "installed_version": pkg.installed_version.as_deref(),
        "desc": pkg.desc.as_str(),
        "installed_size_bytes": pkg.installed_size.map(|b| b.0),
        "installed": pkg.installed,
        "explicit": pkg.explicit,
        "orphan": pkg.orphan,
        "foreign": pkg.foreign,
        "has_update": pkg.has_update,
    })
}

/// Handles `rig list --json` and/or `rig list -i/--info` (pacman `-Qi`-style batch output)
/// across official, AUR, Flatpak, and Snap sources.
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_list_extended(
    backends: &HostBackends,
    aur_only: bool,
    flatpak_only: bool,
    all: bool,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    mut opts: CliListOpts,
    info_mode: bool,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let ctx = QueryContext::new();
    let has_any_state_filter =
        opts.installed || opts.updates || opts.orphans || opts.explicit || opts.foreign;
    if info_mode && !has_any_state_filter && !aur_only && !flatpak_only {
        opts.installed = true;
        if !json_mode {
            let _ = writeln!(
                io::stderr(),
                "{}",
                crate::cli_style::fmt_note_line(
                    "showing installed packages (like pacman -Qi); pass --updates/--orphans/--explicit/--foreign to filter",
                    stderr_styled()
                )
            );
        }
    }

    let primary: Option<std::sync::Arc<dyn Backend>> = if aur_only || flatpak_only {
        None
    } else {
        backends.primary_backend()
    };
    let mut native_pkgs: Vec<Package> = Vec::new();
    if let Some(b) = &primary {
        let cat = load_or_sync_catalog(b.as_ref(), stamps, cache_file, distro_id, &cancel).await?;
        for pkg in &cat.packages {
            if matches_list_opts(pkg, opts) {
                native_pkgs.push(pkg.clone());
            }
        }
    }

    let mut aur_pkgs: Vec<Package> = Vec::new();
    if (aur_only || all)
        && !opts.orphans
        && !opts.updates
        && let Some(aur) = &backends.aur
        && let Ok(snap) = aur.sync_snapshot(&ctx, &cancel).await
    {
        for pkg in snap.packages {
            if opts.explicit && !pkg.explicit {
                continue;
            }
            aur_pkgs.push(pkg);
        }
    }

    let mut fp_pkgs: Vec<Package> = Vec::new();
    if (flatpak_only || all)
        && !opts.orphans
        && !opts.updates
        && !opts.foreign
        && let Some(fp) = &backends.flatpak
        && let Ok(snap) = fp.sync_snapshot(&ctx, &cancel).await
    {
        fp_pkgs = snap.packages;
    }

    let mut snap_pkgs: Vec<Package> = Vec::new();
    if all
        && !opts.orphans
        && !opts.foreign
        && let Some(s) = &backends.snap
        && let Ok(snap) = s.sync_snapshot(&ctx, &cancel).await
    {
        for pkg in snap.packages {
            if opts.updates && !pkg.has_update {
                continue;
            }
            snap_pkgs.push(pkg);
        }
    }

    if info_mode {
        let mut all_blocks: Vec<Vec<(String, String)>> = Vec::new();
        let mut native_names: BTreeSet<String> = BTreeSet::new();
        if !native_pkgs.is_empty() {
            for p in &native_pkgs {
                native_names.insert(p.key.name.to_string());
            }
        }
        if aur_only {
            for p in &aur_pkgs {
                native_names.insert(p.key.name.to_string());
            }
        }
        if !native_names.is_empty() {
            let filter = if has_any_state_filter || aur_only {
                Some(&native_names)
            } else {
                None
            };
            all_blocks.extend(run_batch_info_blocks(backends, filter));
        }
        if !fp_pkgs.is_empty()
            && let Some(fp) = &backends.flatpak
        {
            all_blocks.extend(collect_flatpak_info_blocks(fp, &fp_pkgs));
        }
        if !snap_pkgs.is_empty()
            && let Some(s) = &backends.snap
        {
            for pkg in &snap_pkgs {
                if let Ok(detail) = s.inspect(&pkg.key, &cancel).await {
                    let mut fields = vec![
                        ("Package".to_owned(), format!("snap/{}", pkg.key.name)),
                        ("Version".to_owned(), pkg.version.to_string()),
                    ];
                    if let Some(d) = detail.description {
                        fields.push(("Description".to_owned(), d.to_string()));
                    }
                    if let Some(m) = detail.maintainer {
                        fields.push(("Publisher".to_owned(), m.to_string()));
                    }
                    all_blocks.push(fields);
                }
            }
        }

        if json_mode {
            let json_blocks: Vec<_> = all_blocks.iter().map(|b| kv_block_to_json(b)).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema": 1,
                    "count": json_blocks.len(),
                    "packages": json_blocks,
                }))?
            );
            return Ok(());
        }

        let styled = stdout_styled();
        let mut out = io::stdout().lock();
        for (idx, block) in all_blocks.iter().enumerate() {
            if idx > 0 && writeln!(out).is_err() {
                return Ok(());
            }
            if print_styled_kv_block(block, styled, &mut out).is_err() {
                return Ok(());
            }
        }
        if !all_blocks.is_empty() {
            let _ = writeln!(out);
        }
        let _ = writeln!(out, "{}", fmt_count(all_blocks.len(), "packages", styled));
        return Ok(());
    }

    // JSON list mode (without `--info`).
    let mut items = Vec::new();
    for p in &native_pkgs {
        items.push(pkg_to_json(p));
    }
    for p in &aur_pkgs {
        items.push(pkg_to_json(p));
    }
    for p in &fp_pkgs {
        items.push(pkg_to_json(p));
    }
    for p in &snap_pkgs {
        items.push(pkg_to_json(p));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema": 1,
            "count": items.len(),
            "packages": items,
        }))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use compact_str::CompactString;
    use rig_core::{BackendId, PkgKey};

    fn mk_pkg(
        repo: &str,
        name: &str,
        installed: bool,
        explicit: bool,
        orphan: bool,
        foreign: bool,
        size: Option<u64>,
    ) -> Package {
        Package {
            key: PkgKey::new(BackendId::Arch, repo, PkgScope::System, name),
            version: CompactString::const_new("1.0"),
            installed_version: installed.then(|| CompactString::const_new("1.0")),
            desc: CompactString::default(),
            installed_size: size.map(ByteSize),
            download_size: None,
            installed,
            explicit,
            orphan,
            foreign,
            has_update: false,
        }
    }

    #[test]
    fn compute_package_metrics_counts_honestly_and_ranks_largest() {
        let catalog = Catalog {
            distro_id: CompactString::const_new("cachyos"),
            packages: vec![
                mk_pkg("extra", "ripgrep", true, true, false, false, Some(5_000)),
                mk_pkg("core", "bash", true, false, false, false, Some(10_000)),
                mk_pkg("local", "paru-bin", true, true, false, true, Some(20_000)),
                mk_pkg("extra", "unused-lib", true, false, true, false, None),
                mk_pkg(
                    "extra",
                    "uninstalled",
                    false,
                    false,
                    false,
                    false,
                    Some(99_999),
                ),
            ],
            repo_counts: Vec::new(),
        };
        let m = compute_package_metrics(&catalog);
        assert_eq!(m.native_total, 4);
        assert_eq!(m.official, 3);
        assert_eq!(m.foreign, 1);
        assert_eq!(m.explicit, 2);
        assert_eq!(m.deps, 2);
        assert_eq!(m.orphans, 1);
        assert_eq!(m.measured_size_count, 3);
        assert_eq!(m.total_installed_bytes, 35_000);
        assert_eq!(m.top_largest[0], ("paru-bin".to_owned(), 20_000));
        assert_eq!(m.top_largest[1], ("bash".to_owned(), 10_000));
        assert_eq!(m.top_largest[2], ("ripgrep".to_owned(), 5_000));
    }

    #[test]
    fn parse_flatpak_scope_counts_splits_system_and_user() {
        let raw = "\
com.github.tchx84.Flatseal\tuser
com.github.wwmm.easyeffects\tsystem
dev.edfloreshz.CosmicTweaks\tsystem
";
        assert_eq!(parse_flatpak_scope_counts(raw), (2, 1));
        assert_eq!(parse_flatpak_scope_counts(""), (0, 0));
    }

    #[test]
    fn parse_flatpak_info_block_handles_right_aligned_keys_and_title() {
        let raw = "\nArtCraft Launcher - Launch apps\n\n            ID: ai.storyteller.artcraft-launcher\n       Version: 0.21.3\n    Collection: \n  Installation: system\n";
        let fields =
            parse_flatpak_info_block(raw, "ai.storyteller.artcraft-launcher", PkgScope::System);
        assert_eq!(block_field(&fields, &["Name"]), Some("ArtCraft Launcher"));
        assert_eq!(block_field(&fields, &["Description"]), Some("Launch apps"));
        assert_eq!(
            block_field(&fields, &["ID"]),
            Some("ai.storyteller.artcraft-launcher")
        );
        assert_eq!(block_field(&fields, &["Version"]), Some("0.21.3"));
        assert_eq!(block_field(&fields, &["Collection"]), None);
    }

    #[test]
    fn parse_rpm_qai_blocks_keeps_wrapped_signature_and_distribution_lines() {
        let raw = "\
Name        : libgcc
Signature   :
RSA/SHA256, Fri Oct 30 23:27:58 2026, Key ID 655a4b02f577861e
Summary     : GCC runtime
Description : Shared support library.
Distribution: Fedora Linux

Name        : bash
Version     : 5.3
";
        let blocks = parse_rpm_qai_blocks(raw);
        assert_eq!(blocks.len(), 2);
        assert_eq!(block_field(&blocks[0], &["Name"]), Some("libgcc"));
        let sig = blocks[0]
            .iter()
            .find(|(k, _)| k == "Signature")
            .map(|(_, v)| v.as_str());
        assert_eq!(
            sig,
            Some("RSA/SHA256, Fri Oct 30 23:27:58 2026, Key ID 655a4b02f577861e")
        );
        let desc = blocks[0]
            .iter()
            .find(|(k, _)| k == "Description")
            .map(|(_, v)| v.as_str());
        assert_eq!(
            desc,
            Some("Shared support library.\nDistribution: Fedora Linux")
        );
        assert_eq!(block_field(&blocks[1], &["Name"]), Some("bash"));
    }

    #[test]
    fn parse_apk_info_blocks_groups_sections_per_package() {
        let raw = "\
busybox-1.38.0-r9 description:
Size optimized toolbox

busybox-1.38.0-r9 installed size:
802 KiB

busybox-1.38.0-r9 depends on:
so:libc.musl-x86_64.so.1

musl-1.2.5-r0 description:
the musl c library
";
        let blocks = parse_apk_info_blocks(raw);
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            block_field(&blocks[0], &["Package"]),
            Some("busybox-1.38.0-r9")
        );
        assert_eq!(
            block_field(&blocks[0], &["Description"]),
            Some("Size optimized toolbox")
        );
        assert_eq!(
            block_field(&blocks[0], &["Installed Size"]),
            Some("802 KiB")
        );
        assert_eq!(
            block_field(&blocks[0], &["Depends On"]),
            Some("so:libc.musl-x86_64.so.1")
        );
        assert_eq!(block_field(&blocks[1], &["Package"]), Some("musl-1.2.5-r0"));
    }

    #[test]
    fn parse_kv_blocks_preserves_order_and_continuations() {
        let raw = "\
Name            : ripgrep
Version         : 14.1.1-1
Optional Deps   : git: ignore rules
                  fzf: interactive search

Name            : fd
Version         : 10.2.0-1
";
        let blocks = parse_kv_blocks(raw);
        assert_eq!(blocks.len(), 2);
        assert_eq!(block_field(&blocks[0], &["Name"]), Some("ripgrep"));
        assert_eq!(blocks[0][2].1, "git: ignore rules\nfzf: interactive search");
        assert_eq!(block_field(&blocks[1], &["Version"]), Some("10.2.0-1"));
    }

    #[test]
    fn parse_helpers_handle_whitespace_top_largest_cap_and_filters() {
        // Space-separated and missing scope default cleanly.
        assert_eq!(
            parse_flatpak_scope_counts("app.One user\napp.Two\n\napp.Three system\n"),
            (2, 1)
        );
        // Empty catalog and top-5 tie-breaking truncation.
        let empty = compute_package_metrics(&Catalog::default());
        assert_eq!(empty.native_total, 0);
        assert!(empty.top_largest.is_empty());

        let mut pkgs = Vec::new();
        for (n, sz) in [
            ("zeta", 100),
            ("alpha", 100),
            ("big", 500),
            ("mid1", 200),
            ("mid2", 200),
            ("mid3", 200),
            ("tiny", 10),
        ] {
            pkgs.push(mk_pkg("extra", n, true, true, false, false, Some(sz)));
        }
        // Duplicate key must not double-count.
        pkgs.push(mk_pkg("extra", "big", true, true, false, false, Some(500)));
        let m = compute_package_metrics(&Catalog {
            distro_id: "arch".into(),
            packages: pkgs,
            repo_counts: Vec::new(),
        });
        assert_eq!(m.native_total, 7);
        assert_eq!(m.top_largest.len(), 5);
        assert_eq!(m.top_largest[0].0, "big");
        assert_eq!(m.top_largest[1].0, "mid1");

        // matches_list_opts across all 5 flags.
        let mut p = mk_pkg("extra", "demo", true, true, true, true, Some(42));
        p.has_update = true;
        let all_on = CliListOpts {
            installed: true,
            updates: true,
            orphans: true,
            explicit: true,
            foreign: true,
        };
        assert!(matches_list_opts(&p, all_on));
        p.orphan = false;
        assert!(!matches_list_opts(&p, all_on));

        let j = pkg_to_json(&p);
        assert_eq!(j["scope"], "system");
        assert_eq!(j["name"], "demo");
        assert_eq!(j["installed_size_bytes"], 42);
        let mut user_p = p.clone();
        user_p.key.scope = PkgScope::User;
        assert_eq!(pkg_to_json(&user_p)["scope"], "user");

        // kv_block_to_json flattens newlines and print_styled_kv_block handles styled/plain.
        let block = vec![
            ("Name".to_owned(), "ripgrep".to_owned()),
            ("Version".to_owned(), "14.1".to_owned()),
            ("Install Date".to_owned(), "2026-01-01".to_owned()),
            (
                "Install Reason".to_owned(),
                "Explicitly installed".to_owned(),
            ),
            ("Description".to_owned(), "line1\nline2".to_owned()),
        ];
        let map = kv_block_to_json(&block);
        assert_eq!(
            map.get("Description").map(String::as_str),
            Some("line1 line2")
        );
        let mut buf = Vec::new();
        print_styled_kv_block(&block, false, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("ripgrep"));
        assert!(text.contains("line2"));
    }

    #[tokio::test]
    async fn status_snapshot_cli_status_and_list_extended_with_mock_backends() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        crate::ops::record_tx_history(
            Some(&state_dir),
            &crate::ops::HistoryEntry {
                timestamp_secs: 1_700_000_000,
                action: "install".to_owned(),
                packages: vec!["ripgrep".to_owned()],
                exit_code: Some(0),
                success: true,
            },
        );
        crate::ops::write_active_run_marker(Some(&state_dir), "interrupted-tx");

        let fp_bin = tmp.path().join("flatpak");
        fs::write(
            &fp_bin,
            r#"#!/bin/sh
if [ "$1" = "list" ] && [ "$2" = "--app" ]; then
  printf 'org.gnome.Calc\tuser\norg.mozilla.firefox\tsystem\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--runtime" ]; then
  printf 'org.gnome.Platform\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--columns=application,installation,branch" ]; then
  printf 'org.gnome.Platform\tsystem\t50\norg.gnome.Platform\tsystem\t51\norg.gnome.Calc\tuser\tstable\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--columns=application,name,version,origin,installation,description" ]; then
  printf 'org.gnome.Platform\tPlatform\t50\tflathub\tsystem\tPlatform runtime\norg.gnome.Calc\tCalc\t46.0\tflathub\tuser\tCalculator\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--columns=application,installation" ]; then
  printf 'org.gnome.Platform\tsystem\norg.gnome.Calc\tuser\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--user" ]; then
  printf 'org.gnome.Calc\t46.0\tstable\tuser\tflathub\tCalculator\n'
  exit 0
fi
if [ "$1" = "list" ] && [ "$2" = "--system" ]; then
  printf 'org.gnome.Platform\t50\t50\tsystem\tflathub\tPlatform\n'
  exit 0
fi
if [ "$1" = "info" ]; then
  scope="$2"
  app="$4"
  branch="${5:-stable}"
  printf '%s - Info (%s %s)\n            ID: %s\n        Branch: %s\n' "$app" "$scope" "$branch" "$app" "$branch"
  exit 0
fi
if [ "$1" = "remote-ls" ]; then
  printf 'org.gnome.Calc\n'
  exit 0
fi
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&fp_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let snap_bin = tmp.path().join("snap");
        fs::write(
            &snap_bin,
            r#"#!/bin/sh
if [ "$1" = "list" ]; then
  printf 'Name   Version  Rev  Tracking  Publisher  Notes\nvlc    3.0.21   123  stable    videolan   -\n'
  exit 0
fi
if [ "$1" = "info" ]; then
  printf 'name: vlc\nsummary: Media player\npublisher: VideoLAN\n'
  exit 0
fi
if [ "$1" = "refresh" ] && [ "$2" = "--list" ]; then
  printf 'All snaps up to date.\n'
  exit 0
fi
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&snap_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let fp = Arc::new(FlatpakBackend::new(rig_backends::FlatpakBackendConfig {
            flatpak_bin: fp_bin,
        }));
        let snap = Arc::new(SnapBackend::new(rig_backends::SnapBackendConfig {
            snap_bin,
        }));

        // Multi-branch runtimes (50 and 51) must BOTH be collected!
        let fp_pkgs = vec![
            Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::System,
                    "org.gnome.Platform",
                ),
                version: "50".into(),
                installed_version: Some("50".into()),
                desc: "Platform".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "org.gnome.Calc",
                ),
                version: "46".into(),
                installed_version: Some("46".into()),
                desc: "Calc".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ];
        let blocks = collect_flatpak_info_blocks(&fp, &fp_pkgs);
        assert_eq!(
            blocks.len(),
            3,
            "expected 2 Platform branches + 1 Calc: {blocks:?}"
        );
        assert!(
            blocks
                .iter()
                .any(|b| block_field(b, &["Branch"]) == Some("50"))
        );
        assert!(
            blocks
                .iter()
                .any(|b| block_field(b, &["Branch"]) == Some("51"))
        );
        assert!(
            blocks
                .iter()
                .any(|b| block_field(b, &["Scope"]) == Some("user"))
        );

        let counts = probe_flatpak_counts(&fp).expect("flatpak counts");
        assert_eq!(counts.apps_system, 1);
        assert_eq!(counts.apps_user, 1);
        assert_eq!(counts.runtimes, 1);
        assert_eq!(probe_snap_count(&snap), Some(1));

        let backends = HostBackends {
            arch: None,
            aur: None,
            apt: None,
            dnf: None,
            zypper: None,
            apk: None,
            flatpak: Some(fp),
            snap: Some(snap),
            aur_scoped: false,
        };
        let app_paths = AppPaths {
            config_file: None,
            themes_dir: None,
            cache_file: Some(tmp.path().join("catalog.rkyv")),
            data_dir: None,
            state_dir: Some(state_dir),
            lock_file: None,
        };

        assert_eq!(
            run_cli_status(
                &backends,
                &app_paths,
                "TestLinux",
                false,
                StatusOpts {
                    offline: true,
                    show_updates: false,
                    json: true,
                },
            )
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            run_cli_status(
                &backends,
                &app_paths,
                "TestLinux",
                false,
                StatusOpts {
                    offline: true,
                    show_updates: true,
                    json: false,
                },
            )
            .await
            .unwrap(),
            0
        );

        let tui_snap = collect_tui_status_snapshot(
            &backends,
            &Catalog::default(),
            &app_paths,
            "TestLinux",
            false,
        )
        .await;
        assert_eq!(tui_snap.flatpak_apps_system, Some(1));
        assert_eq!(tui_snap.flatpak_apps_user, Some(1));
        assert_eq!(tui_snap.snap_installed, Some(1));
        assert!(tui_snap.last_tx.is_some());

        // run_cli_list_extended in flatpak-only info + json modes and --all json mode.
        run_cli_list_extended(
            &backends,
            false,
            true,
            false,
            Vec::new(),
            app_paths.cache_file.as_deref(),
            "TestLinux",
            CliListOpts {
                installed: false,
                updates: false,
                orphans: false,
                explicit: false,
                foreign: false,
            },
            true,
            true,
        )
        .await
        .unwrap();
        run_cli_list_extended(
            &backends,
            false,
            false,
            true,
            Vec::new(),
            app_paths.cache_file.as_deref(),
            "TestLinux",
            CliListOpts {
                installed: false,
                updates: false,
                orphans: false,
                explicit: false,
                foreign: false,
            },
            false,
            true,
        )
        .await
        .unwrap();

        // Update lines helper prints cleanly for non-empty and skips empty.
        let mut out = Vec::new();
        print_update_lines_section("flatpak", &[], false, &mut out);
        assert!(out.is_empty());
        print_update_lines_section("flatpak", &["org.gnome.Calc".to_owned()], false, &mut out);
        assert!(String::from_utf8(out).unwrap().contains("org.gnome.Calc"));
    }
}
