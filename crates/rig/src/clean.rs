use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use rig_backends::{
    CommandSpec, DnfFlavor, FlatpakBackend, PacmanConfInfo, SnapBackend, parse_apt_simulate_plan,
};
use rig_core::{Config, TxRequest, format_bytes_iec, parse_bytes};
use rig_exec::find_in_path;
use rig_tui::{CleanCategoryId, CleanItemSummary, CleanReportSnapshot};
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{
    CliTxOpts, HostBackends, load_or_sync_catalog, run_cli_non_arch_tx, run_cli_tx,
    spawn_and_stream_pty, wrap_command_with_privilege,
};
use crate::cli_style::{
    BOLD_YELLOW, CYAN, DIM, Tone, eprintln_error, eprintln_note, fmt_cancelled, fmt_heading,
    fmt_note_line, fmt_ok_line, fmt_prompt, fmt_status, paint, stderr_styled, stdout_styled,
};
use crate::ops::{
    HistoryEntry, clear_active_run_marker, dir_regular_file_bytes, now_unix_secs,
    record_tx_history, write_active_run_marker,
};
use crate::paths::AppPaths;

const PARU_SKIP_NAMES: &[&str] = &["packages.aur"];
const YAY_SKIP_NAMES: &[&str] = &["completion.cache", "vcs.json"];

#[derive(Debug, Clone, Copy)]
pub struct CleanOpts {
    pub cache: bool,
    pub orphans: bool,
    pub uninstalled: bool,
    pub aur_cache: bool,
    pub flatpak: bool,
    pub rig_cache: bool,
    pub all: bool,
    pub keep: usize,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
    pub no_color: bool,
}

impl CleanOpts {
    /// Returns the effective set of requested cleanup categories.
    /// With no category flag set, defaults to native package cache + orphans
    /// (preserving backwards compatibility with earlier `rig clean`).
    #[must_use]
    pub fn selected_categories(self) -> BTreeSet<CleanCategoryId> {
        let mut set = BTreeSet::new();
        if self.all {
            set.insert(CleanCategoryId::NativeCache);
            set.insert(CleanCategoryId::UninstalledCache);
            set.insert(CleanCategoryId::Orphans);
            set.insert(CleanCategoryId::AurCache);
            set.insert(CleanCategoryId::FlatpakUnused);
            set.insert(CleanCategoryId::RigCache);
            return set;
        }
        let any_explicit = self.cache
            || self.orphans
            || self.uninstalled
            || self.aur_cache
            || self.flatpak
            || self.rig_cache;
        if !any_explicit {
            set.insert(CleanCategoryId::NativeCache);
            set.insert(CleanCategoryId::Orphans);
            return set;
        }
        if self.cache {
            set.insert(CleanCategoryId::NativeCache);
        }
        if self.orphans {
            set.insert(CleanCategoryId::Orphans);
        }
        if self.uninstalled {
            set.insert(CleanCategoryId::UninstalledCache);
        }
        if self.aur_cache {
            set.insert(CleanCategoryId::AurCache);
        }
        if self.flatpak {
            set.insert(CleanCategoryId::FlatpakUnused);
        }
        if self.rig_cache {
            set.insert(CleanCategoryId::RigCache);
        }
        set
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanInspectionItem {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub reclaimable_bytes: Option<u64>,
    pub total_dir_bytes: Option<u64>,
    pub item_count: Option<usize>,
    pub needs_root: bool,
    pub command_preview: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CleanInspection {
    pub keep: usize,
    pub items: Vec<(CleanCategoryId, CleanInspectionItem)>,
    pub orphan_names: Vec<String>,
    pub flatpak_scopes: Vec<&'static str>,
    pub aur_cache_dirs: Vec<(PathBuf, &'static [&'static str])>,
    pub rig_cache_files: Vec<PathBuf>,
    pub native_cache_dirs: Vec<PathBuf>,
    pub snap_disabled_note: Option<String>,
}

impl CleanInspection {
    #[must_use]
    pub fn to_tui_snapshot(&self) -> CleanReportSnapshot {
        let items = self
            .items
            .iter()
            .map(|(cat, item)| CleanItemSummary {
                id: *cat,
                label: item.label.clone(),
                available: item.available,
                reclaimable_bytes: item.reclaimable_bytes.or(item.total_dir_bytes),
                exact_reclaimable: item.reclaimable_bytes.is_some(),
                item_count: item.item_count,
                needs_root: item.needs_root,
                note: item.note.clone(),
            })
            .collect();
        CleanReportSnapshot {
            keep: self.keep,
            items,
            snap_note: self.snap_disabled_note.clone(),
        }
    }
}

/// Parses `paccache -d --nocolor` output into `(candidate_count, saved_bytes)`.
/// Matches real output formats from `paccache v1.13.1`:
/// - `==> no candidate packages found for pruning`
/// - `==> finished dry run: 6 candidates (disk space saved: 3.97 MiB)`
#[must_use]
pub(crate) fn parse_paccache_dry_run(output: &str) -> (usize, Option<u64>) {
    let mut best_count = 0usize;
    let mut best_bytes: Option<u64> = None;
    for raw in output.lines() {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();
        if lower.contains("no candidate packages found") {
            return (0, Some(0));
        }
        if let Some(after) = lower.strip_prefix("==> finished dry run:") {
            let count = after
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let bytes = line
                .split_once("disk space saved:")
                .map(|(_, rest)| rest.trim().trim_end_matches(')').trim())
                .and_then(|sz| parse_bytes(sz).ok().map(|b| b.0));
            best_count = count;
            best_bytes = bytes;
        }
    }
    (best_count, best_bytes)
}

fn dir_child_build_dirs(root: &Path, skip_names: &[&str]) -> (usize, u64) {
    let Ok(rd) = fs::read_dir(root) else {
        return (0, 0);
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in rd.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with('.') || skip_names.contains(&name.as_ref()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        count += 1;
        bytes = bytes.saturating_add(dir_regular_file_bytes(&path, None));
    }
    (count, bytes)
}

/// Safely removes only non-symlink child build directories inside `root`.
/// Leaves helper metadata files (`packages.aur`, `vcs.json`, `completion.cache`) untouched.
pub(crate) fn remove_child_build_dirs(
    root: &Path,
    skip_names: &[&str],
) -> (usize, u64, Vec<String>) {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return (0, 0, Vec::new());
    };
    if !root_meta.file_type().is_dir() {
        return (
            0,
            0,
            vec![format!("skipping non-directory {}", root.display())],
        );
    }
    let Ok(rd) = fs::read_dir(root) else {
        return (0, 0, Vec::new());
    };
    let mut removed = 0usize;
    let mut freed = 0u64;
    let mut errors = Vec::new();
    for entry in rd.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with('.') || skip_names.contains(&name.as_ref()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let sz = dir_regular_file_bytes(&path, None);
        match fs::remove_dir_all(&path) {
            Ok(()) => {
                removed += 1;
                freed = freed.saturating_add(sz);
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    (removed, freed, errors)
}

fn find_aur_cache_dirs() -> Vec<(PathBuf, &'static [&'static str])> {
    let cache_base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        });
    let Some(base) = cache_base else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let paru_clone = base.join("paru").join("clone");
    if paru_clone.is_dir() {
        out.push((paru_clone, PARU_SKIP_NAMES));
    }
    let yay_dir = base.join("yay");
    if yay_dir.is_dir() {
        out.push((yay_dir, YAY_SKIP_NAMES));
    }
    out
}

fn find_rig_cache_files(app_paths: &AppPaths) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(cache_dir) = app_paths.cache_file.as_deref().and_then(Path::parent)
        && let Ok(rd) = fs::read_dir(cache_dir)
    {
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.ends_with(".rkyv")
                && fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
            {
                files.push(path);
            }
        }
    }
    if let Some(state_dir) = app_paths.state_dir.as_deref() {
        let rotated_log = state_dir.join("rig.log.1");
        if fs::symlink_metadata(&rotated_log).is_ok_and(|m| m.file_type().is_file()) {
            files.push(rotated_log);
        }
    }
    files.sort();
    files
}

fn remove_rig_cache_files(files: &[PathBuf]) -> (usize, u64, Vec<String>) {
    let mut removed = 0usize;
    let mut freed = 0u64;
    let mut errors = Vec::new();
    for path in files {
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let sz = meta.len();
        match fs::remove_file(path) {
            Ok(()) => {
                removed += 1;
                freed = freed.saturating_add(sz);
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    (removed, freed, errors)
}

fn run_paccache_dry_run(
    paccache: &Path,
    cache_dirs: &[PathBuf],
    keep: usize,
    uninstalled: bool,
) -> Option<(usize, Option<u64>)> {
    let mut cmd = Command::new(paccache);
    cmd.arg("-d")
        .arg("-k")
        .arg(keep.to_string())
        .arg("--nocolor");
    if uninstalled {
        cmd.arg("-u");
    }
    for dir in cache_dirs {
        cmd.arg("-c").arg(dir);
    }
    cmd.env("LC_ALL", "C").env("LANG", "C");
    let out = cmd.output().ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() && !combined.to_ascii_lowercase().contains("no candidate") {
        return None;
    }
    Some(parse_paccache_dry_run(&combined))
}

fn detect_flatpak_scopes(fp: &FlatpakBackend) -> Vec<&'static str> {
    let out = Command::new(fp.binary_path())
        .args(["list", "--columns=installation"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut has_user = false;
    let mut has_system = false;
    for line in text.lines() {
        let s = line.trim();
        if s.eq_ignore_ascii_case("user") {
            has_user = true;
        } else if s.eq_ignore_ascii_case("system") {
            has_system = true;
        }
    }
    let mut scopes = Vec::new();
    if has_user {
        scopes.push("user");
    }
    if has_system {
        scopes.push("system");
    }
    scopes
}

fn probe_snap_disabled_note(snap: &SnapBackend) -> Option<String> {
    // UNVERIFIED: live snapd PTY/CLI output not captured on this host.
    let out = Command::new(snap.binary_path())
        .args(["list", "--all"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let count = String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter(|l| l.split_whitespace().any(|tok| tok == "disabled"))
        .count();
    if count > 0 {
        Some(format!(
            "{count} disabled snap revision(s) found (remove manually with `sudo snap remove <name> --revision=<rev>`)"
        ))
    } else {
        None
    }
}

fn probe_apt_autoremove_names() -> Option<Vec<String>> {
    let bin = find_in_path("apt-get")?;
    let out = Command::new(bin)
        .args(["-s", "autoremove"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let plan = parse_apt_simulate_plan(&String::from_utf8_lossy(&out.stdout));
    let mut names: Vec<String> = plan
        .to_remove
        .into_iter()
        .map(|k| k.name.to_string())
        .collect();
    names.sort();
    names.dedup();
    Some(names)
}

fn cat_id_str(cat: CleanCategoryId) -> &'static str {
    match cat {
        CleanCategoryId::NativeCache => "cache",
        CleanCategoryId::UninstalledCache => "uninstalled",
        CleanCategoryId::Orphans => "orphans",
        CleanCategoryId::AurCache => "aur-cache",
        CleanCategoryId::FlatpakUnused => "flatpak",
        CleanCategoryId::RigCache => "rig-cache",
    }
}

/// Computes real read-only cleanup sizes and candidates across all supported categories.
pub async fn inspect_cleanup(
    backends: &HostBackends,
    app_paths: &AppPaths,
    distro: &str,
    keep: usize,
    cancel: &CancellationToken,
) -> CleanInspection {
    let mut info = CleanInspection {
        keep,
        ..CleanInspection::default()
    };

    // 1. Native package cache (+ Arch uninstalled cached packages).
    if backends.arch.is_some() {
        let conf = PacmanConfInfo::probe_system();
        let cache_dirs = if conf.cache_dirs.is_empty() {
            vec![PathBuf::from("/var/cache/pacman/pkg")]
        } else {
            conf.cache_dirs
        };
        let total_bytes: u64 = cache_dirs
            .iter()
            .map(|d| {
                dir_regular_file_bytes(d, Some(".pkg.tar.zst"))
                    .saturating_add(dir_regular_file_bytes(d, Some(".pkg.tar.xz")))
            })
            .fold(0u64, u64::saturating_add);
        info.native_cache_dirs = cache_dirs.clone();
        let paccache = find_in_path("paccache");
        if let Some(ref pc) = paccache {
            let (cand_count, saved) =
                run_paccache_dry_run(pc, &cache_dirs, keep, false).unwrap_or((0, None));
            let dir_list = cache_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            info.items.push((
                CleanCategoryId::NativeCache,
                CleanInspectionItem {
                    id: "cache".to_owned(),
                    label: format!("Pacman cache (keep {keep})"),
                    available: cand_count > 0,
                    reclaimable_bytes: saved,
                    total_dir_bytes: Some(total_bytes),
                    item_count: Some(cand_count),
                    needs_root: true,
                    command_preview: Some(format!("paccache -r -k {keep}")),
                    note: if cand_count == 0 {
                        Some(format!("no candidates to prune in {dir_list}"))
                    } else {
                        Some(dir_list)
                    },
                },
            ));

            let (u_count, u_saved) =
                run_paccache_dry_run(pc, &cache_dirs, 0, true).unwrap_or((0, None));
            info.items.push((
                CleanCategoryId::UninstalledCache,
                CleanInspectionItem {
                    id: "uninstalled".to_owned(),
                    label: "Uninstalled pacman cache".to_owned(),
                    available: u_count > 0,
                    reclaimable_bytes: u_saved,
                    total_dir_bytes: Some(total_bytes),
                    item_count: Some(u_count),
                    needs_root: true,
                    command_preview: Some("paccache -ruk0".to_owned()),
                    note: if u_count == 0 {
                        Some("no uninstalled cached packages".to_owned())
                    } else {
                        None
                    },
                },
            ));
        } else {
            info.items.push((
                CleanCategoryId::NativeCache,
                CleanInspectionItem {
                    id: "cache".to_owned(),
                    label: format!("Pacman cache (keep {keep})"),
                    available: false,
                    reclaimable_bytes: None,
                    total_dir_bytes: Some(total_bytes),
                    item_count: None,
                    needs_root: true,
                    command_preview: None,
                    note: Some(
                        "paccache (pacman-contrib) is not installed; skipping cache prune"
                            .to_owned(),
                    ),
                },
            ));
            info.items.push((
                CleanCategoryId::UninstalledCache,
                CleanInspectionItem {
                    id: "uninstalled".to_owned(),
                    label: "Uninstalled pacman cache".to_owned(),
                    available: false,
                    reclaimable_bytes: None,
                    total_dir_bytes: Some(total_bytes),
                    item_count: None,
                    needs_root: true,
                    command_preview: None,
                    note: Some("requires paccache (pacman-contrib)".to_owned()),
                },
            ));
        }
    } else if backends.apt.is_some() {
        let dir = PathBuf::from("/var/cache/apt/archives");
        let bytes = dir_regular_file_bytes(&dir, Some(".deb"));
        info.native_cache_dirs.push(dir.clone());
        info.items.push((
            CleanCategoryId::NativeCache,
            CleanInspectionItem {
                id: "cache".to_owned(),
                label: "APT archive cache".to_owned(),
                available: bytes > 0,
                reclaimable_bytes: Some(bytes),
                total_dir_bytes: Some(bytes),
                item_count: None,
                needs_root: true,
                command_preview: Some("apt-get clean".to_owned()),
                note: Some(dir.display().to_string()),
            },
        ));
    } else if let Some(dnf) = &backends.dnf {
        let dir = if dnf.flavor() == DnfFlavor::Dnf5 {
            PathBuf::from("/var/cache/libdnf5")
        } else {
            PathBuf::from("/var/cache/dnf")
        };
        let bytes = dir_regular_file_bytes(&dir, None);
        info.native_cache_dirs.push(dir.clone());
        let prog = if dnf.flavor() == DnfFlavor::Dnf5 {
            "dnf5"
        } else {
            "dnf"
        };
        info.items.push((
            CleanCategoryId::NativeCache,
            CleanInspectionItem {
                id: "cache".to_owned(),
                label: "DNF package cache".to_owned(),
                available: bytes > 0,
                reclaimable_bytes: Some(bytes),
                total_dir_bytes: Some(bytes),
                item_count: None,
                needs_root: true,
                command_preview: Some(format!("{prog} clean all")),
                note: Some(dir.display().to_string()),
            },
        ));
    } else if backends.zypper.is_some() {
        let dir = PathBuf::from("/var/cache/zypp/packages");
        let bytes = dir_regular_file_bytes(&dir, None);
        info.native_cache_dirs.push(dir.clone());
        info.items.push((
            CleanCategoryId::NativeCache,
            CleanInspectionItem {
                id: "cache".to_owned(),
                label: "Zypper package cache".to_owned(),
                available: bytes > 0,
                reclaimable_bytes: Some(bytes),
                total_dir_bytes: Some(bytes),
                item_count: None,
                needs_root: true,
                command_preview: Some("zypper clean --all".to_owned()),
                note: Some(dir.display().to_string()),
            },
        ));
    } else if backends.apk.is_some() {
        let mut bytes = 0u64;
        for d in ["/var/cache/apk", "/etc/apk/cache"] {
            let p = PathBuf::from(d);
            if p.is_dir() {
                bytes = bytes.saturating_add(dir_regular_file_bytes(&p, None));
                info.native_cache_dirs.push(p);
            }
        }
        info.items.push((
            CleanCategoryId::NativeCache,
            CleanInspectionItem {
                id: "cache".to_owned(),
                label: "APK package cache".to_owned(),
                available: bytes > 0,
                reclaimable_bytes: Some(bytes),
                total_dir_bytes: Some(bytes),
                item_count: None,
                needs_root: true,
                command_preview: Some("apk cache clean".to_owned()),
                note: None,
            },
        ));
    }

    // 2. Orphan dependencies.
    if backends.apt.is_some() {
        let names = probe_apt_autoremove_names().unwrap_or_default();
        let count = names.len();
        info.orphan_names = names.clone();
        info.items.push((
            CleanCategoryId::Orphans,
            CleanInspectionItem {
                id: "orphans".to_owned(),
                label: "Unused APT dependencies".to_owned(),
                available: count > 0,
                reclaimable_bytes: None,
                total_dir_bytes: None,
                item_count: Some(count),
                needs_root: true,
                command_preview: Some("apt-get autoremove".to_owned()),
                note: if count > 0 {
                    Some(names.iter().take(6).cloned().collect::<Vec<_>>().join(", "))
                } else {
                    Some("none found".to_owned())
                },
            },
        ));
    } else if let Some(primary) = backends.primary_backend() {
        let stamps = backends.primary_source_stamps();
        let orphan_names: Vec<String> = match load_or_sync_catalog(
            primary.as_ref(),
            stamps,
            app_paths.cache_file.as_deref(),
            distro,
            cancel,
        )
        .await
        {
            Ok(catalog) => catalog
                .packages
                .iter()
                .filter(|p| p.installed && p.orphan)
                .map(|p| p.key.name.to_string())
                .collect(),
            Err(_) => Vec::new(),
        };
        let count = orphan_names.len();
        let supported = backends.arch.is_some();
        info.orphan_names = orphan_names.clone();
        if supported || count > 0 {
            info.items.push((
                CleanCategoryId::Orphans,
                CleanInspectionItem {
                    id: "orphans".to_owned(),
                    label: "Orphan dependencies".to_owned(),
                    available: count > 0,
                    reclaimable_bytes: None,
                    total_dir_bytes: None,
                    item_count: Some(count),
                    needs_root: true,
                    command_preview: (count > 0).then(|| "rig remove <orphans>".to_owned()),
                    note: if count > 0 {
                        Some(
                            orphan_names
                                .iter()
                                .take(6)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                    } else {
                        Some("none found".to_owned())
                    },
                },
            ));
        } else if backends.dnf.is_some() {
            info.items.push((
                CleanCategoryId::Orphans,
                CleanInspectionItem {
                    id: "orphans".to_owned(),
                    label: "Unused DNF dependencies".to_owned(),
                    available: false,
                    reclaimable_bytes: None,
                    total_dir_bytes: None,
                    item_count: None,
                    needs_root: true,
                    command_preview: None,
                    note: Some("run `dnf autoremove` directly to preview unneeded deps".to_owned()),
                },
            ));
        }
    }

    // 3. AUR build caches (Arch only).
    if backends.arch.is_some() {
        let dirs = find_aur_cache_dirs();
        let mut count = 0usize;
        let mut bytes = 0u64;
        let mut labels = Vec::new();
        for (dir, skip) in &dirs {
            let (c, b) = dir_child_build_dirs(dir, skip);
            count += c;
            bytes = bytes.saturating_add(b);
            labels.push(dir.display().to_string());
        }
        info.aur_cache_dirs = dirs;
        if !labels.is_empty() {
            info.items.push((
                CleanCategoryId::AurCache,
                CleanInspectionItem {
                    id: "aur-cache".to_owned(),
                    label: "AUR helper build cache".to_owned(),
                    available: count > 0,
                    reclaimable_bytes: Some(bytes),
                    total_dir_bytes: Some(bytes),
                    item_count: Some(count),
                    needs_root: false,
                    command_preview: Some("remove cloned build dirs".to_owned()),
                    note: Some(labels.join(", ")),
                },
            ));
        }
    }

    // 4. Flatpak unused runtimes.
    if let Some(fp) = &backends.flatpak {
        let scopes = detect_flatpak_scopes(fp);
        let available = !scopes.is_empty();
        let preview = scopes
            .iter()
            .map(|s| format!("flatpak uninstall --{s} --unused"))
            .collect::<Vec<_>>()
            .join(" && ");
        info.flatpak_scopes = scopes;
        info.items.push((
            CleanCategoryId::FlatpakUnused,
            CleanInspectionItem {
                id: "flatpak".to_owned(),
                label: "Flatpak unused runtimes".to_owned(),
                available,
                reclaimable_bytes: None,
                total_dir_bytes: None,
                item_count: None,
                needs_root: false,
                command_preview: available.then_some(preview),
                note: Some(
                    "Flatpak has no dry-run size estimate; confirm refs when prompted".to_owned(),
                ),
            },
        ));
    }

    // 5. rig internal caches and rotated log.
    let rig_files = find_rig_cache_files(app_paths);
    let rig_bytes: u64 = rig_files
        .iter()
        .filter_map(|p| fs::symlink_metadata(p).ok().map(|m| m.len()))
        .fold(0u64, u64::saturating_add);
    let rig_count = rig_files.len();
    info.rig_cache_files = rig_files;
    info.items.push((
        CleanCategoryId::RigCache,
        CleanInspectionItem {
            id: "rig-cache".to_owned(),
            label: "rig catalog cache & old log".to_owned(),
            available: rig_count > 0,
            reclaimable_bytes: Some(rig_bytes),
            total_dir_bytes: Some(rig_bytes),
            item_count: Some(rig_count),
            needs_root: false,
            command_preview: Some("remove *.rkyv cache files and rig.log.1".to_owned()),
            note: Some("regenerated automatically on next sync".to_owned()),
        },
    ));

    // 6. Snap disabled revisions (honest read-only notice).
    if let Some(snap) = &backends.snap {
        info.snap_disabled_note = probe_snap_disabled_note(snap);
    }

    info
}

/// Builds privileged/PTY `CommandSpec` list for TUI execution of selected cleanup categories.
/// User-only directory removals (`AurCache`, `RigCache`) are executed separately without a PTY.
#[must_use]
pub fn build_cleanup_commands(
    backends: &HostBackends,
    inspection: &CleanInspection,
    selected: &[CleanCategoryId],
) -> Vec<(String, CommandSpec)> {
    let mut cmds = Vec::new();
    for cat in selected {
        match cat {
            CleanCategoryId::NativeCache => {
                if backends.arch.is_some()
                    && let Some(pc) = find_in_path("paccache")
                {
                    let mut args = vec![
                        "-r".to_owned(),
                        "-k".to_owned(),
                        inspection.keep.to_string(),
                    ];
                    for dir in &inspection.native_cache_dirs {
                        args.push("-c".to_owned());
                        args.push(dir.to_string_lossy().into_owned());
                    }
                    cmds.push((
                        format!("paccache -r -k {}", inspection.keep),
                        CommandSpec {
                            program: pc.to_string_lossy().into_owned(),
                            args,
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                } else if backends.apt.is_some() {
                    cmds.push((
                        "apt-get clean".to_owned(),
                        CommandSpec {
                            program: "/usr/bin/apt-get".to_owned(),
                            args: vec!["clean".to_owned()],
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                } else if let Some(dnf) = &backends.dnf {
                    let prog = if dnf.flavor() == DnfFlavor::Dnf5 {
                        "dnf5"
                    } else {
                        "dnf"
                    };
                    cmds.push((
                        format!("{prog} clean all"),
                        CommandSpec {
                            program: prog.to_owned(),
                            args: vec!["clean".to_owned(), "all".to_owned()],
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                } else if backends.zypper.is_some() {
                    cmds.push((
                        "zypper clean --all".to_owned(),
                        CommandSpec {
                            program: "zypper".to_owned(),
                            args: vec!["clean".to_owned(), "--all".to_owned()],
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                } else if backends.apk.is_some() {
                    cmds.push((
                        "apk cache clean".to_owned(),
                        CommandSpec {
                            program: "apk".to_owned(),
                            args: vec!["cache".to_owned(), "clean".to_owned()],
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                }
            }
            CleanCategoryId::UninstalledCache => {
                if backends.arch.is_some()
                    && let Some(pc) = find_in_path("paccache")
                {
                    let mut args = vec!["-ruk0".to_owned()];
                    for dir in &inspection.native_cache_dirs {
                        args.push("-c".to_owned());
                        args.push(dir.to_string_lossy().into_owned());
                    }
                    cmds.push((
                        "paccache -ruk0".to_owned(),
                        CommandSpec {
                            program: pc.to_string_lossy().into_owned(),
                            args,
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                }
            }
            CleanCategoryId::Orphans => {
                if backends.apt.is_some() && !inspection.orphan_names.is_empty() {
                    cmds.push((
                        "apt-get autoremove".to_owned(),
                        CommandSpec {
                            program: "/usr/bin/apt-get".to_owned(),
                            args: vec!["autoremove".to_owned()],
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                } else if backends.arch.is_some() && !inspection.orphan_names.is_empty() {
                    let mut args = vec!["-Rns".to_owned(), "--".to_owned()];
                    args.extend(inspection.orphan_names.clone());
                    cmds.push((
                        format!("pacman -Rns ({} orphans)", inspection.orphan_names.len()),
                        CommandSpec {
                            program: "/usr/bin/pacman".to_owned(),
                            args,
                            env: Vec::new(),
                            needs_root: true,
                        },
                    ));
                }
            }
            CleanCategoryId::FlatpakUnused => {
                if let Some(fp) = &backends.flatpak {
                    for scope in &inspection.flatpak_scopes {
                        let flag = format!("--{scope}");
                        cmds.push((
                            format!("flatpak uninstall {flag} --unused"),
                            CommandSpec {
                                program: fp.binary_path().to_string_lossy().into_owned(),
                                args: vec!["uninstall".to_owned(), flag, "--unused".to_owned()],
                                env: vec![
                                    ("LC_ALL".to_owned(), "C".to_owned()),
                                    ("LANG".to_owned(), "C".to_owned()),
                                ],
                                // Desktop polkit handles --system; --user requires no root.
                                needs_root: false,
                            },
                        ));
                    }
                }
            }
            CleanCategoryId::AurCache | CleanCategoryId::RigCache => {}
        }
    }
    cmds
}

/// Removes user-owned cleanup categories (`AurCache` and/or `RigCache`) and returns a summary line.
pub fn run_user_only_cleanup(
    inspection: &CleanInspection,
    selected: &[CleanCategoryId],
) -> (usize, u64, Vec<String>) {
    let mut total_items = 0usize;
    let mut total_freed = 0u64;
    let mut errors = Vec::new();
    for cat in selected {
        match cat {
            CleanCategoryId::AurCache => {
                for (dir, skip) in &inspection.aur_cache_dirs {
                    let (n, b, errs) = remove_child_build_dirs(dir, skip);
                    total_items += n;
                    total_freed = total_freed.saturating_add(b);
                    errors.extend(errs);
                }
            }
            CleanCategoryId::RigCache => {
                let (n, b, errs) = remove_rig_cache_files(&inspection.rig_cache_files);
                total_items += n;
                total_freed = total_freed.saturating_add(b);
                errors.extend(errs);
            }
            _ => {}
        }
    }
    (total_items, total_freed, errors)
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

async fn run_cmd_pty(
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

/// Runs `rig clean` with honest dry-run measurements, multi-backend support, history recording,
/// and optional `--json` (`schema: 1`).
pub async fn run_cli_clean(
    backends: &HostBackends,
    cfg: &Config,
    app_paths: &AppPaths,
    distro: &str,
    opts: CleanOpts,
) -> color_eyre::Result<i32> {
    let cancel = CancellationToken::new();
    let selected = opts.selected_categories();
    let inspection = inspect_cleanup(backends, app_paths, distro, opts.keep, &cancel).await;
    let selected_items: Vec<(CleanCategoryId, &CleanInspectionItem)> = inspection
        .items
        .iter()
        .filter(|(id, _)| selected.contains(id))
        .map(|(id, item)| (*id, item))
        .collect();

    if opts.json {
        let report_items: Vec<_> = selected_items.iter().map(|(_, item)| item).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": 1,
                "dry_run": opts.dry_run,
                "keep": opts.keep,
                "items": report_items,
                "orphans": inspection.orphan_names,
                "snap_note": inspection.snap_disabled_note,
            }))?
        );
        if opts.dry_run {
            return Ok(0);
        }
    } else {
        let styled = stdout_styled();
        println!("{}", fmt_heading("Cleanup plan", styled));
        for (_, item) in &selected_items {
            let size_txt = match (item.reclaimable_bytes, item.total_dir_bytes) {
                (Some(r), Some(t)) if r != t => format!(
                    "{} reclaimable (of {})",
                    format_bytes_iec(rig_core::ByteSize(r)),
                    format_bytes_iec(rig_core::ByteSize(t))
                ),
                (Some(r), _) => format_bytes_iec(rig_core::ByteSize(r)),
                (None, Some(t)) => format!("{} total dir", format_bytes_iec(rig_core::ByteSize(t))),
                (None, None) => "size unknown".to_owned(),
            };
            let count_txt = item
                .item_count
                .map_or(String::new(), |c| format!(" ({c} item(s))"));
            let status_tone = if item.available { Tone::Warn } else { Tone::Ok };
            let note_suffix = item.note.as_deref().map_or(String::new(), |n| {
                format!(" {}", paint(&format!("[{n}]"), DIM, styled))
            });
            println!(
                "  {} {}: {}{note_suffix}",
                paint("-", DIM, styled),
                paint(&item.label, CYAN, styled),
                fmt_status(&format!("{size_txt}{count_txt}"), status_tone, styled),
            );
        }
        if let Some(ref snap_note) = inspection.snap_disabled_note {
            println!("{}", fmt_note_line(snap_note, styled));
        }
        // When default (no --all) is run, hint about extra reclaimable categories without deleting them.
        if !opts.all {
            let extra_available: Vec<&str> = inspection
                .items
                .iter()
                .filter(|(id, item)| !selected.contains(id) && item.available)
                .map(|(id, _)| cat_id_str(*id))
                .collect();
            if !extra_available.is_empty() {
                println!(
                    "{}",
                    fmt_note_line(
                        &format!("Also available with --all: {}", extra_available.join(", ")),
                        styled
                    )
                );
            }
        }
    }

    if opts.dry_run {
        return Ok(0);
    }

    let styled = stdout_styled();
    let state_dir = app_paths.state_dir.as_deref();
    let mut exit_code = 0i32;
    let mut ran_any = false;
    let mut summary_actions = Vec::new();

    // 1. Native package cache & Arch uninstalled cache.
    for cat in [
        CleanCategoryId::NativeCache,
        CleanCategoryId::UninstalledCache,
    ] {
        if !selected.contains(&cat) {
            continue;
        }
        let Some((_, item)) = inspection.items.iter().find(|(id, _)| *id == cat) else {
            continue;
        };
        if !item.available {
            continue;
        }
        let cmds = build_cleanup_commands(backends, &inspection, &[cat]);
        for (label, cmd) in cmds {
            if !opts.yes && !confirm_simple(&format!("Run {label}?"))? {
                println!("{}", fmt_cancelled(styled));
                continue;
            }
            write_active_run_marker(state_dir, &format!("clean: {label}"));
            let rc = run_cmd_pty(&cmd, cfg, opts.no_color, true).await?;
            clear_active_run_marker(state_dir);
            ran_any = true;
            summary_actions.push(label);
            if rc != 0 {
                exit_code = rc;
            }
        }
    }

    // 2. Orphans (routed through backend tx engine with dry-run plan + protected checks).
    if selected.contains(&CleanCategoryId::Orphans) && !inspection.orphan_names.is_empty() {
        let tx_opts = CliTxOpts {
            dry_run: false,
            yes: opts.yes,
            no_color: opts.no_color,
            aur_scoped: false,
        };
        if let Some(arch) = &backends.arch {
            let cancel_tx = CancellationToken::new();
            let catalog = load_or_sync_catalog(
                arch.as_ref(),
                arch.source_stamps(),
                app_paths.cache_file.as_deref(),
                distro,
                &cancel_tx,
            )
            .await?;
            let orphans: Vec<_> = catalog
                .packages
                .iter()
                .filter(|p| p.installed && p.orphan)
                .map(|p| p.key.clone())
                .collect();
            if !orphans.is_empty() {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: orphans,
                    upgrade: false,
                };
                let outcome = run_cli_tx(
                    arch,
                    backends.aur.as_deref(),
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    distro,
                    cfg,
                    |_| req,
                    tx_opts,
                )
                .await?;
                if outcome.executed {
                    ran_any = true;
                    summary_actions.push("orphans".to_owned());
                    if outcome.exit_code != 0 {
                        exit_code = outcome.exit_code;
                    }
                }
            }
        } else if backends.apt.is_some() {
            let cmd = CommandSpec {
                program: "/usr/bin/apt-get".to_owned(),
                args: if opts.yes {
                    vec!["autoremove".to_owned(), "-y".to_owned()]
                } else {
                    vec!["autoremove".to_owned()]
                },
                env: Vec::new(),
                needs_root: true,
            };
            if opts.yes || confirm_simple("Run apt-get autoremove?")? {
                write_active_run_marker(state_dir, "clean: apt-get autoremove");
                let rc = run_cmd_pty(&cmd, cfg, opts.no_color, !opts.yes).await?;
                clear_active_run_marker(state_dir);
                ran_any = true;
                summary_actions.push("apt-get autoremove".to_owned());
                if rc != 0 {
                    exit_code = rc;
                }
            }
        } else if let Some(dnf) = &backends.dnf
            && !inspection.orphan_names.is_empty()
        {
            let orphans: Vec<_> = inspection
                .orphan_names
                .iter()
                .map(|n| {
                    rig_core::PkgKey::new(
                        rig_core::BackendId::Dnf,
                        "dnf",
                        rig_core::PkgScope::System,
                        n.as_str(),
                    )
                })
                .collect();
            let req = TxRequest {
                install: Vec::new(),
                remove: orphans,
                upgrade: false,
            };
            let outcome =
                run_cli_non_arch_tx(dnf.as_ref(), None, state_dir, cfg, req, tx_opts).await?;
            if outcome.executed {
                ran_any = true;
                summary_actions.push("orphans".to_owned());
                if outcome.exit_code != 0 {
                    exit_code = outcome.exit_code;
                }
            }
        }
    } else if selected.contains(&CleanCategoryId::Orphans) && !opts.json {
        println!("{}", fmt_ok_line("No orphan packages found.", styled));
    }

    // 3. AUR build cache (user-owned, zero root).
    if selected.contains(&CleanCategoryId::AurCache)
        && inspection
            .items
            .iter()
            .any(|(id, item)| *id == CleanCategoryId::AurCache && item.available)
    {
        if opts.yes || confirm_simple("Remove cloned AUR build directories?")? {
            let (removed, freed, errs) =
                run_user_only_cleanup(&inspection, &[CleanCategoryId::AurCache]);
            for err in errs {
                eprintln_error(&err);
                exit_code = 1;
            }
            if !opts.json {
                println!(
                    "{}",
                    fmt_ok_line(
                        &format!(
                            "Removed {removed} AUR build dir(s) ({})",
                            format_bytes_iec(rig_core::ByteSize(freed))
                        ),
                        styled
                    )
                );
            }
            ran_any = true;
            summary_actions.push("aur-cache".to_owned());
        } else if !opts.json {
            println!("{}", fmt_cancelled(styled));
        }
    }

    // 4. Flatpak unused runtimes.
    if selected.contains(&CleanCategoryId::FlatpakUnused) && !inspection.flatpak_scopes.is_empty() {
        let cmds = build_cleanup_commands(backends, &inspection, &[CleanCategoryId::FlatpakUnused]);
        for (label, mut cmd) in cmds {
            if !opts.yes && !confirm_simple(&format!("Run {label}?"))? {
                println!("{}", fmt_cancelled(styled));
                continue;
            }
            if opts.yes {
                cmd.args.push("--noninteractive".to_owned());
            }
            write_active_run_marker(state_dir, &format!("clean: {label}"));
            let rc = run_cmd_pty(&cmd, cfg, opts.no_color, !opts.yes).await?;
            clear_active_run_marker(state_dir);
            ran_any = true;
            summary_actions.push(label);
            if rc != 0 {
                exit_code = rc;
            }
        }
    }

    // 5. rig internal caches and rotated log (user-owned, zero root).
    if selected.contains(&CleanCategoryId::RigCache) && !inspection.rig_cache_files.is_empty() {
        if opts.yes || confirm_simple("Remove rig catalog caches and rig.log.1?")? {
            let (removed, freed, errs) =
                run_user_only_cleanup(&inspection, &[CleanCategoryId::RigCache]);
            for err in errs {
                eprintln_error(&err);
                exit_code = 1;
            }
            if !opts.json {
                println!(
                    "{}",
                    fmt_ok_line(
                        &format!(
                            "Removed {removed} rig cache/log file(s) ({})",
                            format_bytes_iec(rig_core::ByteSize(freed))
                        ),
                        styled
                    )
                );
            }
            ran_any = true;
            summary_actions.push("rig-cache".to_owned());
        } else if !opts.json {
            println!("{}", fmt_cancelled(styled));
        }
    }

    if ran_any {
        record_tx_history(
            state_dir,
            &HistoryEntry {
                timestamp_secs: now_unix_secs(),
                action: "clean".to_owned(),
                packages: summary_actions,
                exit_code: Some(exit_code),
                success: exit_code == 0,
            },
        );
    } else if !opts.json {
        eprintln_note("Nothing to clean.");
    }

    if !opts.json
        && !inspection.orphan_names.is_empty()
        && !selected.contains(&CleanCategoryId::Orphans)
    {
        let preview = inspection
            .orphan_names
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{}: {}",
            fmt_heading(
                &format!("Orphans available ({})", inspection.orphan_names.len()),
                styled
            ),
            paint(&preview, BOLD_YELLOW, styled)
        );
    }

    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_paccache_dry_run_matches_real_output() {
        assert_eq!(
            parse_paccache_dry_run("==> no candidate packages found for pruning\n"),
            (0, Some(0))
        );
        let (count, bytes) = parse_paccache_dry_run(
            "==> finished dry run: 6 candidates (disk space saved: 3.97 MiB)\n",
        );
        assert_eq!(count, 6);
        let saved = bytes.expect("saved bytes");
        assert!(
            saved > 4_000_000 && saved < 4_250_000,
            "unexpected bytes: {saved}"
        );
    }

    #[test]
    fn remove_child_build_dirs_preserves_metadata_files_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let pkg_dir = tmp.path().join("demo-git");
        fs::create_dir(&pkg_dir).unwrap();
        fs::write(pkg_dir.join("PKGBUILD"), "pkgname=demo-git\n").unwrap();
        let meta = tmp.path().join("packages.aur");
        fs::write(&meta, "keep-me").unwrap();
        let dot = tmp.path().join(".hidden");
        fs::create_dir(&dot).unwrap();
        fs::write(dot.join("x"), "keep").unwrap();

        let outside = TempDir::new().unwrap();
        let target = outside.path().join("target-dir");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "outside").unwrap();
        std::os::unix::fs::symlink(&target, tmp.path().join("linked-dir")).unwrap();

        let (count, bytes) = dir_child_build_dirs(tmp.path(), PARU_SKIP_NAMES);
        assert_eq!(count, 1);
        assert_eq!(bytes, 17);

        let (removed, freed, errs) = remove_child_build_dirs(tmp.path(), PARU_SKIP_NAMES);
        assert_eq!(removed, 1);
        assert_eq!(freed, 17);
        assert!(errs.is_empty());
        assert!(!pkg_dir.exists());
        assert!(meta.exists());
        assert!(dot.exists());
        assert!(target.join("keep").exists());
    }

    #[test]
    fn clean_opts_defaults_and_all_expand_cleanly() {
        let default_opts = CleanOpts {
            cache: false,
            orphans: false,
            uninstalled: false,
            aur_cache: false,
            flatpak: false,
            rig_cache: false,
            all: false,
            keep: 3,
            dry_run: true,
            yes: false,
            json: false,
            no_color: false,
        };
        let def = default_opts.selected_categories();
        assert!(def.contains(&CleanCategoryId::NativeCache));
        assert!(def.contains(&CleanCategoryId::Orphans));
        assert_eq!(def.len(), 2);

        let all_opts = CleanOpts {
            all: true,
            ..default_opts
        };
        assert_eq!(all_opts.selected_categories().len(), 6);

        let individual = CleanOpts {
            cache: true,
            uninstalled: true,
            aur_cache: true,
            flatpak: true,
            rig_cache: true,
            orphans: true,
            ..default_opts
        };
        assert_eq!(individual.selected_categories().len(), 6);
    }

    #[test]
    fn parse_paccache_dry_run_handles_edge_cases() {
        assert_eq!(parse_paccache_dry_run(""), (0, None));
        assert_eq!(
            parse_paccache_dry_run(
                "==> finished dry run: 2 candidates (disk space saved: 512 KiB)\n"
            ),
            (2, Some(512 * 1024))
        );
        assert_eq!(
            parse_paccache_dry_run(
                "==> finished dry run: 1 candidates (disk space saved: badsize)\n"
            ),
            (1, None)
        );
        assert_eq!(
            parse_paccache_dry_run("==> finished dry run: badnum\n"),
            (0, None)
        );
    }

    #[test]
    fn rig_cache_discovery_and_removal_skips_symlinks_and_preserves_active_files() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("cache");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(cache_dir.join("catalog-arch.rkyv"), "12345").unwrap();
        fs::write(cache_dir.join("aur-catalog.rkyv"), "678").unwrap();
        fs::write(cache_dir.join("unrelated.txt"), "keep").unwrap();
        fs::write(state_dir.join("rig.log"), "active").unwrap();
        fs::write(state_dir.join("rig.log.1"), "old").unwrap();

        let outside = tmp.path().join("outside.rkyv");
        fs::write(&outside, "dont-touch").unwrap();
        std::os::unix::fs::symlink(&outside, cache_dir.join("link.rkyv")).unwrap();

        let paths = AppPaths {
            config_file: None,
            themes_dir: None,
            cache_file: Some(cache_dir.join("catalog-arch.rkyv")),
            data_dir: None,
            state_dir: Some(state_dir.clone()),
            lock_file: None,
        };
        let found = find_rig_cache_files(&paths);
        assert_eq!(found.len(), 3);
        let (removed, freed, errs) = remove_rig_cache_files(&found);
        assert_eq!(removed, 3);
        assert_eq!(freed, 11);
        assert!(errs.is_empty());
        assert!(cache_dir.join("unrelated.txt").exists());
        assert!(state_dir.join("rig.log").exists());
        assert!(outside.exists());
    }

    #[test]
    fn build_cleanup_commands_and_tui_snapshot_cover_all_backends() {
        use std::sync::Arc;

        let empty_backends = HostBackends {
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
        let mut insp = CleanInspection {
            keep: 2,
            native_cache_dirs: vec![PathBuf::from("/var/cache/pacman/pkg")],
            orphan_names: vec!["orphan-a".to_owned()],
            flatpak_scopes: vec!["user", "system"],
            snap_disabled_note: Some("1 disabled".to_owned()),
            items: vec![(
                CleanCategoryId::NativeCache,
                CleanInspectionItem {
                    id: "cache".to_owned(),
                    label: "Cache".to_owned(),
                    available: true,
                    reclaimable_bytes: None,
                    total_dir_bytes: Some(1024),
                    item_count: Some(1),
                    needs_root: true,
                    command_preview: None,
                    note: None,
                },
            )],
            ..CleanInspection::default()
        };
        let snap = insp.to_tui_snapshot();
        assert_eq!(snap.keep, 2);
        assert_eq!(snap.items[0].reclaimable_bytes, Some(1024));
        assert!(!snap.items[0].exact_reclaimable);
        assert_eq!(snap.snap_note.as_deref(), Some("1 disabled"));

        let apt_b = HostBackends {
            apt: Some(Arc::new(rig_backends::AptBackend::new(
                rig_backends::AptBackendConfig {
                    apt_get_bin: PathBuf::from("/usr/bin/apt-get"),
                    apt_cache_bin: PathBuf::from("/usr/bin/apt-cache"),
                    apt_mark_bin: None,
                    dpkg_query_bin: PathBuf::from("/usr/bin/dpkg-query"),
                    status_file: PathBuf::from("/var/lib/dpkg/status"),
                    lists_dir: PathBuf::from("/var/lib/apt/lists"),
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty_backends.clone()
        };
        let apt_cmds = build_cleanup_commands(
            &apt_b,
            &insp,
            &[CleanCategoryId::NativeCache, CleanCategoryId::Orphans],
        );
        assert_eq!(apt_cmds[0].0, "apt-get clean");
        assert_eq!(apt_cmds[1].0, "apt-get autoremove");

        let dnf_b = HostBackends {
            dnf: Some(Arc::new(rig_backends::DnfBackend::new(
                rig_backends::DnfBackendConfig {
                    dnf_bin: PathBuf::from("/usr/bin/dnf5"),
                    rpm_bin: PathBuf::from("/usr/bin/rpm"),
                    flavor: DnfFlavor::Dnf5,
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty_backends.clone()
        };
        assert_eq!(
            build_cleanup_commands(&dnf_b, &insp, &[CleanCategoryId::NativeCache])[0].0,
            "dnf5 clean all"
        );

        let dnf4_b = HostBackends {
            dnf: Some(Arc::new(rig_backends::DnfBackend::new(
                rig_backends::DnfBackendConfig {
                    dnf_bin: PathBuf::from("/usr/bin/dnf"),
                    rpm_bin: PathBuf::from("/usr/bin/rpm"),
                    flavor: DnfFlavor::Dnf4,
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty_backends.clone()
        };
        assert_eq!(
            build_cleanup_commands(&dnf4_b, &insp, &[CleanCategoryId::NativeCache])[0].0,
            "dnf clean all"
        );

        let zyp_b = HostBackends {
            zypper: Some(Arc::new(rig_backends::ZypperBackend::new(
                rig_backends::ZypperBackendConfig {
                    zypper_bin: PathBuf::from("/usr/bin/zypper"),
                    rpm_bin: None,
                    lock_path: PathBuf::from("/var/run/zypp.pid"),
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty_backends.clone()
        };
        assert_eq!(
            build_cleanup_commands(&zyp_b, &insp, &[CleanCategoryId::NativeCache])[0].0,
            "zypper clean --all"
        );

        let apk_b = HostBackends {
            apk: Some(Arc::new(rig_backends::ApkBackend::new(
                rig_backends::ApkBackendConfig {
                    apk_bin: PathBuf::from("/sbin/apk"),
                    lock_path: PathBuf::from("/lib/apk/db/lock"),
                    extra_protected: Vec::new(),
                },
            ))),
            ..empty_backends.clone()
        };
        assert_eq!(
            build_cleanup_commands(&apk_b, &insp, &[CleanCategoryId::NativeCache])[0].0,
            "apk cache clean"
        );

        let fp_b = HostBackends {
            flatpak: Some(Arc::new(FlatpakBackend::new(
                rig_backends::FlatpakBackendConfig {
                    flatpak_bin: PathBuf::from("/usr/bin/flatpak"),
                },
            ))),
            ..empty_backends.clone()
        };
        let fp_cmds = build_cleanup_commands(&fp_b, &insp, &[CleanCategoryId::FlatpakUnused]);
        assert_eq!(fp_cmds.len(), 2);
        assert!(fp_cmds[0].0.contains("--user --unused"));
        assert!(fp_cmds[1].0.contains("--system --unused"));
        assert!(!fp_cmds[0].1.needs_root);

        let arch_b = HostBackends {
            arch: Some(Arc::new(rig_backends::ArchBackend::default())),
            ..empty_backends
        };
        let arch_orph = build_cleanup_commands(&arch_b, &insp, &[CleanCategoryId::Orphans]);
        assert_eq!(arch_orph.len(), 1);
        assert!(arch_orph[0].1.args.contains(&"orphan-a".to_owned()));
        insp.orphan_names.clear();
        assert!(build_cleanup_commands(&arch_b, &insp, &[CleanCategoryId::Orphans]).is_empty());
    }

    #[test]
    fn mock_flatpak_scopes_snap_disabled_note_and_cat_id_strings() {
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        assert_eq!(cat_id_str(CleanCategoryId::NativeCache), "cache");
        assert_eq!(cat_id_str(CleanCategoryId::UninstalledCache), "uninstalled");
        assert_eq!(cat_id_str(CleanCategoryId::Orphans), "orphans");
        assert_eq!(cat_id_str(CleanCategoryId::AurCache), "aur-cache");
        assert_eq!(cat_id_str(CleanCategoryId::FlatpakUnused), "flatpak");
        assert_eq!(cat_id_str(CleanCategoryId::RigCache), "rig-cache");

        let tmp = TempDir::new().unwrap();
        let fp_bin = tmp.path().join("flatpak");
        fs::write(&fp_bin, "#!/bin/sh\necho user\necho system\n").unwrap();
        fs::set_permissions(&fp_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let fp = FlatpakBackend::new(rig_backends::FlatpakBackendConfig {
            flatpak_bin: fp_bin,
        });
        assert_eq!(detect_flatpak_scopes(&fp), vec!["user", "system"]);

        let snap_bin = tmp.path().join("snap");
        fs::write(
            &snap_bin,
            "#!/bin/sh\necho 'Name Version Rev Tracking Publisher Notes'\necho 'foo 1.0 1 stable pub disabled'\necho 'foo 1.1 2 stable pub -'\n",
        )
        .unwrap();
        fs::set_permissions(&snap_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let snap = SnapBackend::new(rig_backends::SnapBackendConfig { snap_bin });
        let note = probe_snap_disabled_note(&snap).expect("disabled snap note");
        assert!(note.contains("1 disabled snap revision"));
    }
}
