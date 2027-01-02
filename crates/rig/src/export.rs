use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use rig_backends::{FlatpakBackend, OsReleaseInfo, SnapBackend, read_os_release};
use rig_core::{BackendId, Catalog, Config, PkgKey, PkgScope};
use serde::{Deserialize, Serialize};
use tempfile::Builder;
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{CliTxOpts, HostBackends, load_or_sync_catalog, run_cli_non_arch_tx};
use crate::cli_style::{
    BOLD_CYAN, BOLD_YELLOW, CYAN, DIM, eprintln_error, eprintln_note, eprintln_warning,
    fmt_heading, fmt_kv, fmt_note_line, fmt_ok_line, fmt_prompt, fmt_section, paint, stderr_styled,
    stdout_styled,
};
use crate::local_apps::{self, LocalAppRecord};
use crate::multi_source::{run_cli_flatpak_tx, run_cli_install_all};
use crate::ops::{format_unix_utc, now_unix_secs};
use crate::paths::AppPaths;
use crate::updates::run_read_cmd;

pub const EXPORT_SCHEMA: u32 = 1;
pub const EXPORT_FORMAT: &str = "rig-export";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportManifest {
    pub schema: u32,
    pub format: String,
    pub exported_at_secs: u64,
    pub rig_version: String,
    pub distro: ExportDistro,
    pub selection: ExportSelection,
    pub packages: ExportPackages,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportDistro {
    pub id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub id_like: Vec<String>,
    pub family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_backend: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSelection {
    pub explicit_only: bool,
    pub include_dependencies: bool,
    pub include_aur: bool,
    pub include_flatpak: bool,
    pub include_snap: bool,
    pub include_local_apps: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPackages {
    #[serde(default)]
    pub native: Vec<ExportNativePkg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aur: Vec<ExportAurPkg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flatpak: Vec<ExportFlatpakApp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snap: Vec<ExportSnapPkg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_apps: Vec<ExportLocalApp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual: Vec<ExportManualPkg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportNativePkg {
    pub backend: String,
    pub repo: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportAurPkg {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub explicit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFlatpakApp {
    pub app_id: String,
    pub remote: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSnapPkg {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportLocalApp {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub source_path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportManualPkg {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct ExportCliOpts {
    pub explicit: bool,
    pub include_deps: bool,
    pub no_aur: bool,
    pub no_flatpak: bool,
    pub no_snap: bool,
    pub no_local_apps: bool,
    pub plain: bool,
    pub output: Option<PathBuf>,
    pub interactive: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SkippedCounts {
    pub native: usize,
    pub aur: usize,
    pub flatpak: usize,
    pub snap: usize,
    pub local_apps: usize,
}

impl SkippedCounts {
    #[must_use]
    pub fn total(&self) -> usize {
        self.native + self.aur + self.flatpak + self.snap + self.local_apps
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManualActionItem {
    pub category: String,
    pub name: String,
    pub version: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManifestInstallPlan {
    pub compat_note: Option<String>,
    pub remap_notes: Vec<String>,
    pub native_targets: Vec<String>,
    pub aur_targets: Vec<String>,
    pub flatpak_targets: Vec<PkgKey>,
    pub snap_targets: Vec<PkgKey>,
    pub skipped: SkippedCounts,
    pub manual: Vec<ManualActionItem>,
}

/// Normalizes an OS release plus detected primary backend into a distro family slug.
#[must_use]
pub fn classify_distro_family(
    os: &OsReleaseInfo,
    primary_backend: Option<BackendId>,
) -> &'static str {
    let matches_any = |names: &[&str]| names.iter().any(|n| os.matches_family(n));
    if matches_any(&[
        "arch",
        "cachyos",
        "endeavouros",
        "manjaro",
        "garuda",
        "artix",
        "arco",
        "steamos",
    ]) || primary_backend == Some(BackendId::Arch)
    {
        "arch"
    } else if matches_any(&["debian", "ubuntu", "linuxmint", "pop", "kali"])
        || primary_backend == Some(BackendId::Apt)
    {
        "debian"
    } else if matches_any(&["fedora", "rhel", "centos", "rocky", "almalinux", "nobara"])
        || primary_backend == Some(BackendId::Dnf)
    {
        "fedora"
    } else if matches_any(&["suse", "opensuse", "opensuse-tumbleweed", "opensuse-leap"])
        || primary_backend == Some(BackendId::Zypper)
    {
        "suse"
    } else if matches_any(&["alpine"]) || primary_backend == Some(BackendId::Apk) {
        "alpine"
    } else {
        "unknown"
    }
}

/// Builds host distro metadata for an export manifest or compatibility check.
#[must_use]
pub fn build_export_distro(
    os: &OsReleaseInfo,
    fallback_id: &str,
    primary_backend: Option<BackendId>,
) -> ExportDistro {
    let id = if os.id.trim().is_empty() {
        fallback_id.trim().to_ascii_lowercase()
    } else {
        os.id.trim().to_ascii_lowercase()
    };
    let family = if primary_backend.is_none() {
        "cross-distro".to_owned()
    } else {
        classify_distro_family(os, primary_backend).to_owned()
    };
    ExportDistro {
        id,
        id_like: os.id_like.clone(),
        family,
        native_backend: primary_backend.map(|b| b.as_str().to_owned()),
    }
}

/// Rejects manifests created for a different Linux distro family or native backend.
/// Returns an optional informational note when families match but derivative IDs differ
/// (for example `cachyos` -> `arch`).
pub fn check_distro_compatibility(
    manifest: &ExportDistro,
    host: &ExportDistro,
) -> Result<Option<String>, String> {
    if manifest.family == "cross-distro" && manifest.native_backend.is_none() {
        return Ok(None);
    }
    let m_backend = manifest.native_backend.as_deref().unwrap_or("none");
    let h_backend = host.native_backend.as_deref().unwrap_or("none");
    if manifest.family == "unknown" || host.family == "unknown" || manifest.family != host.family {
        return Err(format!(
            "Refusing to install export manifest created for '{}' (family: {}, backend: {}) on this '{}' (family: {}, backend: {}) system.",
            manifest.id, manifest.family, m_backend, host.id, host.family, h_backend
        ));
    }
    if let (Some(mb), Some(hb)) = (
        manifest.native_backend.as_deref(),
        host.native_backend.as_deref(),
    ) && mb != hb
    {
        return Err(format!(
            "Refusing to install export manifest using backend '{mb}' on this system using backend '{hb}'."
        ));
    }
    if !manifest.id.eq_ignore_ascii_case(&host.id) {
        return Ok(Some(format!(
            "Export was created on '{}' and is being applied on '{}' (same '{}' family); distro-specific packages missing here will be listed for manual review.",
            manifest.id, host.id, host.family
        )));
    }
    Ok(None)
}

fn validate_pkg_token(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty()
        || value.starts_with('-')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == '\\')
    {
        return Err(format!(
            "Invalid {field} entry '{value}' in export manifest."
        ));
    }
    Ok(())
}

/// Validates schema, format, and package identifiers inside a parsed [`ExportManifest`].
pub fn validate_export_manifest(manifest: &ExportManifest) -> Result<(), String> {
    if manifest.format != EXPORT_FORMAT {
        return Err(format!(
            "Unsupported manifest format '{}' (expected '{EXPORT_FORMAT}').",
            manifest.format
        ));
    }
    if manifest.schema != EXPORT_SCHEMA {
        return Err(format!(
            "Unsupported manifest schema {} (expected {EXPORT_SCHEMA}).",
            manifest.schema
        ));
    }
    for p in &manifest.packages.native {
        validate_pkg_token(&p.name, "native package")?;
        if !p.repo.is_empty() {
            validate_pkg_token(&p.repo, "native repo")?;
        }
    }
    for p in &manifest.packages.aur {
        validate_pkg_token(&p.name, "AUR package")?;
    }
    for p in &manifest.packages.flatpak {
        validate_pkg_token(&p.app_id, "Flatpak app ID")?;
        if !p.remote.is_empty() {
            validate_pkg_token(&p.remote, "Flatpak remote")?;
        }
        if !matches!(p.scope.to_ascii_lowercase().as_str(), "system" | "user") {
            return Err(format!(
                "Invalid Flatpak scope '{}' for '{}' in export manifest (expected 'system' or 'user').",
                p.scope, p.app_id
            ));
        }
    }
    for p in &manifest.packages.snap {
        validate_pkg_token(&p.name, "Snap package")?;
    }
    Ok(())
}

/// Loads and validates an export JSON manifest from disk (regular file, `<= 16 MiB`).
pub fn load_export_manifest(path: &Path) -> Result<ExportManifest, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Failed reading manifest '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "Manifest '{}' is not a regular file.",
            path.display()
        ));
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "Manifest '{}' exceeds {} MiB size limit.",
            path.display(),
            MAX_MANIFEST_BYTES / (1024 * 1024)
        ));
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading manifest '{}': {e}", path.display()))?;
    let manifest: ExportManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid export JSON manifest '{}': {e}", path.display()))?;
    validate_export_manifest(&manifest)?;
    Ok(manifest)
}

fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed creating '{}': {e}", parent.display()))?;
    let mut tmp = Builder::new()
        .prefix(".rig-export.")
        .tempfile_in(parent)
        .map_err(|e| format!("Failed creating temp export file: {e}"))?;
    tmp.write_all(content.as_bytes())
        .map_err(|e| format!("Failed writing temp export file: {e}"))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("Failed syncing temp export file: {e}"))?;
    tmp.persist(path)
        .map_err(|e| format!("Failed writing '{}': {}", path.display(), e.error))?;
    Ok(())
}

/// Parses tab-separated `flatpak list --app --columns=application,origin,installation,branch,version`.
#[must_use]
pub(crate) fn parse_flatpak_export_rows(stdout: &str) -> Vec<ExportFlatpakApp> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        let Some(app_id) = cols.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let remote = cols.get(1).map(|s| s.trim()).unwrap_or("").to_owned();
        let scope = match cols
            .get(2)
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("user") => "user".to_owned(),
            _ => "system".to_owned(),
        };
        let branch = cols
            .get(3)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let version = cols
            .get(4)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        rows.push(ExportFlatpakApp {
            app_id: app_id.to_owned(),
            remote,
            scope,
            branch,
            version,
        });
    }
    rows.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.remote.cmp(&b.remote))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.branch.cmp(&b.branch))
    });
    rows.dedup();
    rows
}

/// Parses `snap list` output into `(name, version)` rows.
#[must_use]
pub(crate) fn parse_snap_export_rows(stdout: &str) -> Vec<ExportSnapPkg> {
    let mut rows = Vec::new();
    for (idx, line) in stdout.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || (idx == 0 && trimmed.starts_with("Name ")) {
            continue;
        }
        let mut cols = trimmed.split_whitespace();
        let Some(name) = cols.next() else {
            continue;
        };
        let version = cols.next().map(ToOwned::to_owned);
        rows.push(ExportSnapPkg {
            name: name.to_owned(),
            version,
        });
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows.dedup_by(|a, b| a.name == b.name);
    rows
}

fn collect_flatpak_apps(fp: &FlatpakBackend) -> Vec<ExportFlatpakApp> {
    run_read_cmd(
        fp.binary_path(),
        &[
            "list",
            "--app",
            "--columns=application,origin,installation,branch,version",
        ],
        &[0],
    )
    .map_or_else(Vec::new, |(_, out)| parse_flatpak_export_rows(&out))
}

fn collect_installed_flatpak_scope_ids(fp: &FlatpakBackend) -> BTreeSet<(PkgScope, String)> {
    run_read_cmd(
        fp.binary_path(),
        &["list", "--app", "--columns=application,installation"],
        &[0],
    )
    .map_or_else(BTreeSet::new, |(_, out)| {
        out.lines()
            .filter_map(|line| {
                let mut cols = line.trim().split('\t');
                let app_id = cols.next()?.trim();
                if app_id.is_empty() {
                    return None;
                }
                let scope = match cols
                    .next()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    Some("user") => PkgScope::User,
                    _ => PkgScope::System,
                };
                Some((scope, app_id.to_owned()))
            })
            .collect()
    })
}

fn collect_snap_pkgs(snap: &SnapBackend) -> Vec<ExportSnapPkg> {
    run_read_cmd(snap.binary_path(), &["list"], &[0])
        .map_or_else(Vec::new, |(_, out)| parse_snap_export_rows(&out))
}

/// Pure manifest builder so classification, sorting, deduplication, and DNF notes are unit-testable.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn build_export_manifest(
    distro: ExportDistro,
    catalog: Option<&Catalog>,
    primary_id: Option<BackendId>,
    flatpaks: Vec<ExportFlatpakApp>,
    snaps: Vec<ExportSnapPkg>,
    local_apps: Vec<LocalAppRecord>,
    mut selection: ExportSelection,
    mut notes: Vec<String>,
    exported_at_secs: u64,
) -> ExportManifest {
    let mut native = Vec::new();
    let mut aur = Vec::new();
    let mut manual = Vec::new();

    if let Some(cat) = catalog {
        let installed_count = cat.packages.iter().filter(|p| p.installed).count();
        let explicit_count = cat
            .packages
            .iter()
            .filter(|p| p.installed && p.explicit)
            .count();
        let mut effective_explicit_only = selection.explicit_only;
        if selection.explicit_only
            && primary_id == Some(BackendId::Dnf)
            && installed_count > 0
            && explicit_count == 0
        {
            effective_explicit_only = false;
            selection.explicit_only = false;
            selection.include_dependencies = true;
            notes.push(
                "dnf backend does not separate explicitly installed packages from dependencies; all installed native packages were exported."
                    .to_owned(),
            );
        }

        for pkg in &cat.packages {
            if !pkg.installed {
                continue;
            }
            if effective_explicit_only && !pkg.explicit {
                continue;
            }
            let ver = pkg
                .installed_version
                .as_ref()
                .map(|v| v.to_string())
                .or_else(|| (!pkg.version.is_empty()).then(|| pkg.version.to_string()));
            if pkg.foreign {
                if pkg.key.backend == BackendId::Arch {
                    if selection.include_aur {
                        aur.push(ExportAurPkg {
                            name: pkg.key.name.to_string(),
                            version: ver,
                            explicit: pkg.explicit,
                        });
                    }
                } else {
                    manual.push(ExportManualPkg {
                        kind: "local-native-pkg".to_owned(),
                        name: pkg.key.name.to_string(),
                        version: ver,
                        reason: "Installed locally (not present in configured repositories); install manually."
                            .to_owned(),
                    });
                }
            } else {
                native.push(ExportNativePkg {
                    backend: pkg.key.backend.as_str().to_owned(),
                    repo: pkg.key.repo.to_string(),
                    name: pkg.key.name.to_string(),
                    version: ver,
                    explicit: pkg.explicit,
                });
            }
        }
    }

    native.sort_by(|a, b| a.repo.cmp(&b.repo).then_with(|| a.name.cmp(&b.name)));
    native.dedup_by(|a, b| a.repo == b.repo && a.name == b.name);
    aur.sort_by(|a, b| a.name.cmp(&b.name));
    aur.dedup_by(|a, b| a.name == b.name);

    let mut export_flatpaks = Vec::new();
    if selection.include_flatpak {
        for app in flatpaks {
            if app.remote.is_empty() {
                manual.push(ExportManualPkg {
                    kind: "flatpak-no-remote".to_owned(),
                    name: app.app_id,
                    version: app.version,
                    reason: format!(
                        "Flatpak app ({}) has no recorded origin remote; install manually.",
                        app.scope
                    ),
                });
            } else {
                export_flatpaks.push(app);
            }
        }
        export_flatpaks.sort_by(|a, b| {
            a.scope
                .cmp(&b.scope)
                .then_with(|| a.remote.cmp(&b.remote))
                .then_with(|| a.app_id.cmp(&b.app_id))
        });
        export_flatpaks.dedup();
    }

    let mut export_snaps = if selection.include_snap {
        snaps
    } else {
        Vec::new()
    };
    export_snaps.sort_by(|a, b| a.name.cmp(&b.name));
    export_snaps.dedup_by(|a, b| a.name == b.name);

    let mut export_local_apps = if selection.include_local_apps {
        local_apps
            .into_iter()
            .map(|rec| ExportLocalApp {
                id: rec.id,
                name: rec.name,
                kind: rec.kind.as_str().to_owned(),
                version: rec.version,
                source_path: rec.source_path,
                sha256: rec.sha256,
            })
            .collect()
    } else {
        Vec::new()
    };
    export_local_apps.sort_by(|a, b| a.id.cmp(&b.id));
    export_local_apps.dedup_by(|a, b| a.id == b.id);

    if !export_local_apps.is_empty() {
        notes.push(
            "Local AppImages and tarballs are listed under `packages.local_apps` for manual re-installation (`rig app install <file>`)."
                .to_owned(),
        );
    }
    if selection.include_dependencies && selection.include_flatpak && !export_flatpaks.is_empty() {
        notes.push(
            "Flatpak runtimes are omitted intentionally; Flatpak resolves and installs required runtimes automatically."
                .to_owned(),
        );
    }

    manual.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    manual.dedup_by(|a, b| a.kind == b.kind && a.name == b.name);

    ExportManifest {
        schema: EXPORT_SCHEMA,
        format: EXPORT_FORMAT.to_owned(),
        exported_at_secs,
        rig_version: env!("CARGO_PKG_VERSION").to_owned(),
        distro,
        selection,
        packages: ExportPackages {
            native,
            aur,
            flatpak: export_flatpaks,
            snap: export_snaps,
            local_apps: export_local_apps,
            manual,
        },
        notes,
    }
}

fn prompt_yes_no(prompt: &str, default_yes: bool) -> color_eyre::Result<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    eprint!("{}", fmt_prompt(prompt, hint, stderr_styled()));
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    let trimmed = line.trim().to_ascii_lowercase();
    Ok(if trimmed.is_empty() {
        default_yes
    } else {
        matches!(trimmed.as_str(), "y" | "yes")
    })
}

fn resolve_export_selection(
    opts: &ExportCliOpts,
    has_arch: bool,
    has_flatpak: bool,
    has_snap: bool,
    local_app_count: usize,
) -> color_eyre::Result<ExportSelection> {
    let has_selection_flags = opts.explicit
        || opts.include_deps
        || opts.no_aur
        || opts.no_flatpak
        || opts.no_snap
        || opts.no_local_apps;
    let should_prompt = opts.interactive
        || (!opts.plain
            && !has_selection_flags
            && io::stdin().is_terminal()
            && io::stdout().is_terminal());

    if opts.interactive && !io::stdin().is_terminal() {
        return Err(color_eyre::eyre::eyre!(
            "--interactive requires an interactive terminal on stdin."
        ));
    }

    let mut include_dependencies = opts.include_deps;
    let mut include_aur = has_arch && !opts.no_aur;
    let mut include_flatpak = has_flatpak && !opts.no_flatpak;
    let mut include_snap = has_snap && !opts.no_snap;
    let mut include_local_apps = local_app_count > 0 && !opts.no_local_apps;

    if should_prompt && !opts.plain {
        if !opts.explicit && !opts.include_deps {
            include_dependencies = prompt_yes_no(
                "Include dependency packages too (not just explicitly installed)?",
                false,
            )?;
        }
        if has_arch && !opts.no_aur {
            include_aur = prompt_yes_no("Include AUR / foreign packages?", true)?;
        }
        if has_flatpak && !opts.no_flatpak {
            include_flatpak = prompt_yes_no("Include Flatpak apps?", true)?;
        }
        if has_snap && !opts.no_snap {
            include_snap = prompt_yes_no("Include Snap packages?", true)?;
        }
        if local_app_count > 0 && !opts.no_local_apps {
            include_local_apps = prompt_yes_no(
                &format!(
                    "Include {local_app_count} tracked local AppImage/tarball app(s) for manual install reporting?"
                ),
                true,
            )?;
        }
    }

    Ok(ExportSelection {
        explicit_only: !include_dependencies,
        include_dependencies,
        include_aur,
        include_flatpak,
        include_snap,
        include_local_apps,
    })
}

/// Runs `rig export` (explicit-only JSON manifest by default; `--plain` preserves legacy raw names).
pub async fn run_cli_export_command(
    backends: &HostBackends,
    app_paths: &AppPaths,
    distro_id: &str,
    opts: ExportCliOpts,
) -> color_eyre::Result<()> {
    let primary = backends.primary_backend();
    if primary.is_none() && backends.flatpak.is_none() && backends.snap.is_none() {
        return Err(color_eyre::eyre::eyre!("No supported backend available"));
    }

    let local_apps_list = match local_apps::tracked_local_apps(app_paths) {
        Ok(list) => list,
        Err(err) => {
            eprintln_warning(&format!(
                "Could not read tracked local apps registry: {err}"
            ));
            Vec::new()
        }
    };
    let selection = resolve_export_selection(
        &opts,
        backends.arch.is_some(),
        backends.flatpak.is_some(),
        backends.snap.is_some(),
        local_apps_list.len(),
    )?;

    let cancel = CancellationToken::new();
    let catalog = match &primary {
        Some(p) => {
            let stamps = backends.primary_source_stamps();
            Some(
                load_or_sync_catalog(
                    p.as_ref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    distro_id,
                    &cancel,
                )
                .await?,
            )
        }
        None => None,
    };

    if opts.plain {
        let mut names: Vec<&str> = catalog
            .as_ref()
            .map(|cat| {
                cat.packages
                    .iter()
                    .filter(|p| p.installed && (!selection.explicit_only || p.explicit))
                    .map(|p| p.key.name.as_str())
                    .collect()
            })
            .unwrap_or_default();
        names.sort_unstable();
        names.dedup();
        if let Some(ref dest) = opts.output {
            let mut body = names.join("\n");
            if !body.is_empty() {
                body.push('\n');
            }
            write_text_atomic(dest, &body).map_err(|e| color_eyre::eyre::eyre!(e))?;
            println!(
                "{}",
                fmt_ok_line(
                    &format!(
                        "Exported {} package name(s) to {}",
                        names.len(),
                        dest.display()
                    ),
                    stdout_styled()
                )
            );
        } else {
            let mut out = io::stdout().lock();
            for n in names {
                let _ = writeln!(out, "{n}");
            }
        }
        return Ok(());
    }

    let os = read_os_release(Path::new("/etc/os-release"));
    let distro = build_export_distro(&os, distro_id, primary.as_ref().map(|b| b.id()));
    let flatpaks = match &backends.flatpak {
        Some(fp) if selection.include_flatpak => collect_flatpak_apps(fp),
        _ => Vec::new(),
    };
    let snaps = match &backends.snap {
        Some(s) if selection.include_snap => collect_snap_pkgs(s),
        _ => Vec::new(),
    };

    let manifest = build_export_manifest(
        distro,
        catalog.as_deref(),
        primary.as_ref().map(|b| b.id()),
        flatpaks,
        snaps,
        local_apps_list,
        selection,
        Vec::new(),
        now_unix_secs(),
    );
    for note in &manifest.notes {
        eprintln_note(note);
    }

    let json = serde_json::to_string_pretty(&manifest)?;
    if let Some(ref dest) = opts.output {
        write_text_atomic(dest, &format!("{json}\n")).map_err(|e| color_eyre::eyre::eyre!(e))?;
        let styled = stdout_styled();
        println!(
            "{}",
            fmt_ok_line(
                &format!(
                    "Exported manifest to {}",
                    paint(&dest.display().to_string(), CYAN, styled)
                ),
                styled
            )
        );
        println!(
            "  {}",
            paint(
                &format!(
                    "native: {} · aur: {} · flatpak: {} · snap: {} · local apps: {} · manual: {}",
                    manifest.packages.native.len(),
                    manifest.packages.aur.len(),
                    manifest.packages.flatpak.len(),
                    manifest.packages.snap.len(),
                    manifest.packages.local_apps.len(),
                    manifest.packages.manual.len(),
                ),
                DIM,
                styled
            )
        );
    } else {
        println!("{json}");
    }
    Ok(())
}

/// Computes the exact install/skip/manual plan for an export manifest on the current host.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_manifest_install(
    manifest: &ExportManifest,
    host_distro: &ExportDistro,
    host_catalog: Option<&Catalog>,
    host_primary_id: Option<BackendId>,
    has_aur_helper: bool,
    has_flatpak: bool,
    installed_flatpaks: &BTreeSet<(PkgScope, String)>,
    configured_flatpak_remotes: &BTreeSet<(String, PkgScope)>,
    has_snap: bool,
    installed_snaps: &BTreeSet<String>,
    installed_local_app_ids: &BTreeSet<String>,
) -> Result<ManifestInstallPlan, String> {
    let compat_note = check_distro_compatibility(&manifest.distro, host_distro)?;

    let mut installed_native = BTreeSet::new();
    let mut installed_aur = BTreeSet::new();
    let mut available_by_repo: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut available_by_name: BTreeMap<String, String> = BTreeMap::new();

    if let Some(cat) = host_catalog {
        for pkg in &cat.packages {
            if pkg.installed {
                if pkg.foreign {
                    installed_aur.insert(pkg.key.name.to_string());
                } else {
                    installed_native.insert(pkg.key.name.to_string());
                }
            }
            if !pkg.foreign && pkg.key.repo != "local" {
                let repo = pkg.key.repo.to_string();
                let name = pkg.key.name.to_string();
                available_by_repo
                    .entry((repo.to_ascii_lowercase(), name.clone()))
                    .or_insert_with(|| repo.clone());
                available_by_name.entry(name).or_insert(repo);
            }
        }
    }

    let mut native_targets = Vec::new();
    let mut aur_targets = Vec::new();
    let mut flatpak_targets = Vec::new();
    let mut snap_targets = Vec::new();
    let mut remap_notes = Vec::new();
    let mut skipped = SkippedCounts::default();
    let mut manual = Vec::new();

    for pkg in &manifest.packages.native {
        if installed_native.contains(&pkg.name) || installed_aur.contains(&pkg.name) {
            skipped.native += 1;
            continue;
        }
        if host_primary_id == Some(BackendId::Arch) {
            let repo_key = (pkg.repo.to_ascii_lowercase(), pkg.name.clone());
            if let Some(matched_repo) = available_by_repo.get(&repo_key) {
                native_targets.push(format!("{matched_repo}/{}", pkg.name));
            } else if let Some(alt_repo) = available_by_name.get(&pkg.name) {
                remap_notes.push(format!(
                    "remapped {}/{} -> {alt_repo}/{}",
                    pkg.repo, pkg.name, pkg.name
                ));
                native_targets.push(format!("{alt_repo}/{}", pkg.name));
            } else {
                manual.push(ManualActionItem {
                    category: "native".to_owned(),
                    name: pkg.name.clone(),
                    version: pkg.version.clone(),
                    detail: format!(
                        "Not found in configured repositories on '{}' (was {}/{}).",
                        host_distro.id, pkg.repo, pkg.name
                    ),
                });
            }
        } else if host_catalog.is_some() && !available_by_name.contains_key(&pkg.name) {
            manual.push(ManualActionItem {
                category: "native".to_owned(),
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                detail: format!(
                    "Not found in configured repositories on '{}'.",
                    host_distro.id
                ),
            });
        } else {
            native_targets.push(pkg.name.clone());
        }
    }

    for pkg in &manifest.packages.aur {
        if installed_aur.contains(&pkg.name) || installed_native.contains(&pkg.name) {
            skipped.aur += 1;
            continue;
        }
        if !has_aur_helper {
            manual.push(ManualActionItem {
                category: "aur".to_owned(),
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                detail: "No AUR helper (paru/yay) available; install manually.".to_owned(),
            });
        } else {
            aur_targets.push(format!("aur/{}", pkg.name));
        }
    }

    for app in &manifest.packages.flatpak {
        let scope = if app.scope.eq_ignore_ascii_case("user") {
            PkgScope::User
        } else {
            PkgScope::System
        };
        if installed_flatpaks.contains(&(scope, app.app_id.clone())) {
            skipped.flatpak += 1;
            continue;
        }
        if !has_flatpak {
            manual.push(ManualActionItem {
                category: "flatpak".to_owned(),
                name: app.app_id.clone(),
                version: app.version.clone(),
                detail: format!(
                    "Flatpak is not installed (remote: {}, scope: {}).",
                    app.remote, app.scope
                ),
            });
            continue;
        }
        if app.remote.is_empty() {
            manual.push(ManualActionItem {
                category: "flatpak".to_owned(),
                name: app.app_id.clone(),
                version: app.version.clone(),
                detail: format!("Flatpak origin remote unknown (scope: {}).", app.scope),
            });
            continue;
        }
        let has_remote = configured_flatpak_remotes
            .iter()
            .any(|(r, s)| r.eq_ignore_ascii_case(&app.remote) && *s == scope);
        if !has_remote {
            manual.push(ManualActionItem {
                category: "flatpak".to_owned(),
                name: app.app_id.clone(),
                version: app.version.clone(),
                detail: format!(
                    "Flatpak remote '{}' ({}) is not configured on this system; add it manually.",
                    app.remote, app.scope
                ),
            });
            continue;
        }
        flatpak_targets.push(PkgKey::new(
            BackendId::Flatpak,
            app.remote.as_str(),
            scope,
            app.app_id.as_str(),
        ));
    }

    for pkg in &manifest.packages.snap {
        if installed_snaps.contains(&pkg.name) {
            skipped.snap += 1;
            continue;
        }
        if !has_snap {
            manual.push(ManualActionItem {
                category: "snap".to_owned(),
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                detail: "snap is not installed.".to_owned(),
            });
            continue;
        }
        snap_targets.push(PkgKey::new(
            BackendId::Snap,
            "snap",
            PkgScope::System,
            pkg.name.as_str(),
        ));
    }

    for app in &manifest.packages.local_apps {
        if installed_local_app_ids.contains(&app.id) {
            skipped.local_apps += 1;
            continue;
        }
        let short_sha: String = app.sha256.chars().take(12).collect();
        manual.push(ManualActionItem {
            category: app.kind.clone(),
            name: app.name.clone(),
            version: app.version.clone(),
            detail: format!(
                "Manual install required (source: {}, sha256: {short_sha}...). Use: rig app install <file>",
                app.source_path
            ),
        });
    }

    for item in &manifest.packages.manual {
        manual.push(ManualActionItem {
            category: item.kind.clone(),
            name: item.name.clone(),
            version: item.version.clone(),
            detail: item.reason.clone(),
        });
    }

    Ok(ManifestInstallPlan {
        compat_note,
        remap_notes,
        native_targets,
        aur_targets,
        flatpak_targets,
        snap_targets,
        skipped,
        manual,
    })
}

fn print_manual_items(items: &[ManualActionItem], styled: bool) {
    if items.is_empty() {
        return;
    }
    println!();
    println!(
        "{}",
        fmt_section(
            &format!("Manual install required ({})", items.len()),
            styled
        )
    );
    for item in items {
        let ver = item
            .version
            .as_deref()
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        println!(
            "  {} {}{}",
            paint(&format!("[{}]", item.category), BOLD_YELLOW, styled),
            paint(&item.name, BOLD_CYAN, styled),
            paint(&ver, DIM, styled),
        );
        println!("    {}", paint(&item.detail, DIM, styled));
    }
}

/// Applies an exported `rig` JSON manifest via `rig`'s existing backend transaction pipeline.
pub async fn install_export_manifest(
    path: &Path,
    backends: &HostBackends,
    cfg: &Config,
    app_paths: &AppPaths,
    distro_id: &str,
    opts: CliTxOpts,
) -> color_eyre::Result<i32> {
    let manifest = match load_export_manifest(path) {
        Ok(m) => m,
        Err(err) => {
            eprintln_error(&err);
            return Ok(1);
        }
    };

    let os = read_os_release(Path::new("/etc/os-release"));
    let primary = backends.primary_backend();
    let host_distro = build_export_distro(&os, distro_id, primary.as_ref().map(|b| b.id()));
    if let Err(err) = check_distro_compatibility(&manifest.distro, &host_distro) {
        eprintln_error(&err);
        return Ok(1);
    }

    let cancel = CancellationToken::new();
    let stamps = backends.primary_source_stamps();
    let catalog = match &primary {
        Some(p) => Some(
            load_or_sync_catalog(
                p.as_ref(),
                stamps.clone(),
                app_paths.cache_file.as_deref(),
                distro_id,
                &cancel,
            )
            .await?,
        ),
        None => None,
    };

    let installed_flatpaks = backends
        .flatpak
        .as_deref()
        .map_or_else(BTreeSet::new, collect_installed_flatpak_scope_ids);
    let configured_flatpak_remotes: BTreeSet<(String, PkgScope)> = match &backends.flatpak {
        Some(fp) => fp
            .list_remotes(&cancel)
            .await
            .unwrap_or_default()
            .into_iter()
            .collect(),
        None => BTreeSet::new(),
    };
    let installed_snaps: BTreeSet<String> = backends
        .snap
        .as_deref()
        .map(collect_snap_pkgs)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let installed_local_app_ids: BTreeSet<String> = local_apps::tracked_local_apps(app_paths)
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.id)
        .collect();

    let plan = match plan_manifest_install(
        &manifest,
        &host_distro,
        catalog.as_deref(),
        primary.as_ref().map(|b| b.id()),
        backends.aur.is_some(),
        backends.flatpak.is_some(),
        &installed_flatpaks,
        &configured_flatpak_remotes,
        backends.snap.is_some(),
        &installed_snaps,
        &installed_local_app_ids,
    ) {
        Ok(p) => p,
        Err(err) => {
            eprintln_error(&err);
            return Ok(1);
        }
    };

    let styled = stdout_styled();
    println!(
        "{}",
        fmt_heading(
            if opts.dry_run {
                "Export manifest install plan (dry-run)"
            } else {
                "Export manifest install plan"
            },
            styled
        )
    );
    println!(
        "{}",
        fmt_kv("  ", "file", 12, &path.display().to_string(), styled)
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "exported",
            12,
            &format!(
                "{} on {} (rig {})",
                format_unix_utc(manifest.exported_at_secs),
                manifest.distro.id,
                manifest.rig_version
            ),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "selection",
            12,
            if manifest.selection.explicit_only {
                "explicit packages only"
            } else {
                "explicit + dependencies"
            },
            styled
        )
    );
    if let Some(ref note) = plan.compat_note {
        println!("{}", fmt_note_line(note, styled));
    }
    for note in &manifest.notes {
        println!("{}", fmt_note_line(note, styled));
    }
    for note in &plan.remap_notes {
        println!("  {}", paint(note, DIM, styled));
    }
    if plan.skipped.total() > 0 {
        println!(
            "{}",
            fmt_kv(
                "  ",
                "skipped",
                12,
                &format!(
                    "{} already installed (native: {}, aur: {}, flatpak: {}, snap: {}, local: {})",
                    plan.skipped.total(),
                    plan.skipped.native,
                    plan.skipped.aur,
                    plan.skipped.flatpak,
                    plan.skipped.snap,
                    plan.skipped.local_apps,
                ),
                styled
            )
        );
    }
    println!(
        "{}",
        fmt_kv(
            "  ",
            "to install",
            12,
            &format!(
                "native: {}, aur: {}, flatpak: {}, snap: {}",
                plan.native_targets.len(),
                plan.aur_targets.len(),
                plan.flatpak_targets.len(),
                plan.snap_targets.len(),
            ),
            styled
        )
    );
    if !plan.native_targets.is_empty() {
        println!(
            "  {} {}",
            paint("native:", BOLD_CYAN, styled),
            plan.native_targets.join(" ")
        );
    }
    if !plan.aur_targets.is_empty() {
        println!(
            "  {} {}",
            paint("aur:", BOLD_CYAN, styled),
            plan.aur_targets.join(" ")
        );
    }
    if !plan.flatpak_targets.is_empty() {
        let labels: Vec<String> = plan
            .flatpak_targets
            .iter()
            .map(|k| {
                let scope = match k.scope {
                    PkgScope::User => "user",
                    PkgScope::System => "system",
                };
                format!("{}/{} ({scope})", k.repo, k.name)
            })
            .collect();
        println!(
            "  {} {}",
            paint("flatpak:", BOLD_CYAN, styled),
            labels.join(", ")
        );
    }
    if !plan.snap_targets.is_empty() {
        let labels: Vec<&str> = plan.snap_targets.iter().map(|k| k.name.as_str()).collect();
        println!(
            "  {} {}",
            paint("snap:", BOLD_CYAN, styled),
            labels.join(" ")
        );
    }
    print_manual_items(&plan.manual, styled);

    let has_auto_work = !plan.native_targets.is_empty()
        || !plan.aur_targets.is_empty()
        || !plan.flatpak_targets.is_empty()
        || !plan.snap_targets.is_empty();
    if opts.dry_run || !has_auto_work {
        if !has_auto_work && !opts.dry_run {
            println!(
                "{}",
                paint("Nothing to install automatically.", DIM, styled)
            );
        }
        return Ok(0);
    }

    let state_dir = app_paths.state_dir.as_deref();
    let mut exit_code = 0i32;

    if !plan.native_targets.is_empty() || !plan.aur_targets.is_empty() {
        let mut combined = Vec::with_capacity(plan.native_targets.len() + plan.aur_targets.len());
        combined.extend(plan.native_targets.iter().cloned());
        combined.extend(plan.aur_targets.iter().cloned());
        let outcome = run_cli_install_all(
            backends,
            stamps,
            app_paths.cache_file.as_deref(),
            state_dir,
            distro_id,
            cfg,
            &combined,
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        if exit_code != 0 {
            print_manual_items(&plan.manual, styled);
            return Ok(exit_code);
        }
    }

    if !plan.flatpak_targets.is_empty() {
        let fp = backends
            .flatpak
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("flatpak is not installed"))?;
        let outcome = run_cli_flatpak_tx(
            fp,
            state_dir,
            cfg,
            rig_core::TxRequest {
                install: plan.flatpak_targets,
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
        if exit_code != 0 {
            print_manual_items(&plan.manual, styled);
            return Ok(exit_code);
        }
    }

    if !plan.snap_targets.is_empty() {
        let s = backends
            .snap
            .as_deref()
            .ok_or_else(|| color_eyre::eyre::eyre!("snap is not installed"))?;
        let outcome = run_cli_non_arch_tx(
            s,
            None,
            state_dir,
            cfg,
            rig_core::TxRequest {
                install: plan.snap_targets,
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await?;
        exit_code = outcome.exit_code;
    }

    print_manual_items(&plan.manual, styled);
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use compact_str::CompactString;
    use rig_core::Package;
    use tempfile::TempDir;

    use super::*;

    fn mk_pkg(
        backend: BackendId,
        repo: &str,
        name: &str,
        ver: &str,
        installed: bool,
        explicit: bool,
        foreign: bool,
    ) -> Package {
        Package {
            key: PkgKey::new(backend, repo, PkgScope::System, name),
            version: CompactString::from(ver),
            installed_version: installed.then(|| CompactString::from(ver)),
            desc: CompactString::default(),
            installed_size: None,
            download_size: None,
            installed,
            explicit,
            orphan: false,
            foreign,
            has_update: false,
        }
    }

    fn default_sel(explicit_only: bool) -> ExportSelection {
        ExportSelection {
            explicit_only,
            include_dependencies: !explicit_only,
            include_aur: true,
            include_flatpak: true,
            include_snap: true,
            include_local_apps: true,
        }
    }

    #[test]
    fn distro_family_classification_and_compatibility_matrix() {
        let cachy = OsReleaseInfo {
            id: "cachyos".to_owned(),
            id_like: vec!["arch".to_owned()],
        };
        let arch = OsReleaseInfo {
            id: "arch".to_owned(),
            id_like: Vec::new(),
        };
        let debian = OsReleaseInfo {
            id: "debian".to_owned(),
            id_like: Vec::new(),
        };
        let ubuntu = OsReleaseInfo {
            id: "ubuntu".to_owned(),
            id_like: vec!["debian".to_owned()],
        };
        let fedora = OsReleaseInfo {
            id: "fedora".to_owned(),
            id_like: Vec::new(),
        };

        let d_cachy = build_export_distro(&cachy, "cachyos", Some(BackendId::Arch));
        let d_arch = build_export_distro(&arch, "arch", Some(BackendId::Arch));
        let d_deb = build_export_distro(&debian, "debian", Some(BackendId::Apt));
        let d_ubu = build_export_distro(&ubuntu, "ubuntu", Some(BackendId::Apt));
        let d_fed = build_export_distro(&fedora, "fedora", Some(BackendId::Dnf));
        let d_fp_only = build_export_distro(&cachy, "cachyos", None);

        assert!(
            check_distro_compatibility(&d_arch, &d_arch)
                .unwrap()
                .is_none()
        );
        assert!(
            check_distro_compatibility(&d_cachy, &d_arch)
                .unwrap()
                .is_some()
        );
        assert!(
            check_distro_compatibility(&d_deb, &d_ubu)
                .unwrap()
                .is_some()
        );
        assert!(
            check_distro_compatibility(&d_fp_only, &d_fed)
                .unwrap()
                .is_none()
        );

        let err_deb = check_distro_compatibility(&d_cachy, &d_deb).unwrap_err();
        assert!(err_deb.contains("cachyos") && err_deb.contains("debian"));
        assert!(check_distro_compatibility(&d_arch, &d_fed).is_err());
        assert!(check_distro_compatibility(&d_deb, &d_fed).is_err());
    }

    #[test]
    fn build_export_manifest_categorizes_arch_aur_flatpak_local_apps_and_dnf_fallback() {
        let arch_distro = ExportDistro {
            id: "cachyos".to_owned(),
            id_like: vec!["arch".to_owned()],
            family: "arch".to_owned(),
            native_backend: Some("pacman".to_owned()),
        };
        let cat = Catalog {
            distro_id: CompactString::from("cachyos"),
            packages: vec![
                mk_pkg(
                    BackendId::Arch,
                    "extra",
                    "ripgrep",
                    "14.1.0",
                    true,
                    true,
                    false,
                ),
                mk_pkg(BackendId::Arch, "core", "glibc", "2.40", true, false, false),
                mk_pkg(
                    BackendId::Arch,
                    "aur",
                    "paru-bin",
                    "2.0.0",
                    true,
                    true,
                    true,
                ),
                mk_pkg(BackendId::Arch, "aur", "dep-aur", "1.0", true, false, true),
                mk_pkg(
                    BackendId::Arch,
                    "extra",
                    "not-installed",
                    "1.0",
                    false,
                    false,
                    false,
                ),
            ],
            repo_counts: Vec::new(),
        };
        let local = vec![LocalAppRecord {
            id: "obsidian".to_owned(),
            name: "Obsidian".to_owned(),
            kind: local_apps::LocalAppKind::AppImage,
            version: Some("1.7.0".to_owned()),
            source_path: "/home/u/Obsidian-1.7.0.AppImage".to_owned(),
            sha256: "abcdef0123456789".to_owned(),
            install_path: "/home/u/.local/share/rig/apps/obsidian".to_owned(),
            exec_path: "/home/u/.local/share/rig/apps/obsidian/Obsidian.AppImage".to_owned(),
            bin_link: None,
            desktop_file: None,
            installed_bytes: 100,
            installed_at_secs: 1,
            updated_at_secs: None,
        }];
        let flatpaks = vec![
            ExportFlatpakApp {
                app_id: "com.github.tchx84.Flatseal".to_owned(),
                remote: "flathub".to_owned(),
                scope: "user".to_owned(),
                branch: Some("stable".to_owned()),
                version: Some("2.5.0".to_owned()),
            },
            ExportFlatpakApp {
                app_id: "org.example.NoRemote".to_owned(),
                remote: String::new(),
                scope: "system".to_owned(),
                branch: None,
                version: None,
            },
        ];

        let m_exp = build_export_manifest(
            arch_distro.clone(),
            Some(&cat),
            Some(BackendId::Arch),
            flatpaks.clone(),
            Vec::new(),
            local.clone(),
            default_sel(true),
            Vec::new(),
            1234,
        );
        assert_eq!(m_exp.packages.native.len(), 1);
        assert_eq!(m_exp.packages.native[0].name, "ripgrep");
        assert_eq!(m_exp.packages.aur.len(), 1);
        assert_eq!(m_exp.packages.aur[0].name, "paru-bin");
        assert_eq!(m_exp.packages.flatpak.len(), 1);
        assert_eq!(m_exp.packages.flatpak[0].scope, "user");
        assert_eq!(m_exp.packages.local_apps.len(), 1);
        assert_eq!(m_exp.packages.manual.len(), 1);
        assert_eq!(m_exp.packages.manual[0].name, "org.example.NoRemote");

        let m_all = build_export_manifest(
            arch_distro,
            Some(&cat),
            Some(BackendId::Arch),
            flatpaks,
            Vec::new(),
            local,
            default_sel(false),
            Vec::new(),
            1234,
        );
        assert_eq!(m_all.packages.native.len(), 2);
        assert_eq!(m_all.packages.aur.len(), 2);
        assert!(m_all.notes.iter().any(|n| n.contains("Flatpak runtimes")));

        // DNF fallback when explicit flags are unavailable.
        let dnf_distro = ExportDistro {
            id: "fedora".to_owned(),
            id_like: Vec::new(),
            family: "fedora".to_owned(),
            native_backend: Some("dnf".to_owned()),
        };
        let dnf_cat = Catalog {
            distro_id: CompactString::from("fedora"),
            packages: vec![
                mk_pkg(
                    BackendId::Dnf,
                    "fedora",
                    "ripgrep",
                    "14.1",
                    true,
                    false,
                    false,
                ),
                mk_pkg(
                    BackendId::Dnf,
                    "local",
                    "custom-rpm",
                    "1.0",
                    true,
                    false,
                    true,
                ),
            ],
            repo_counts: Vec::new(),
        };
        let m_dnf = build_export_manifest(
            dnf_distro,
            Some(&dnf_cat),
            Some(BackendId::Dnf),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            default_sel(true),
            Vec::new(),
            1234,
        );
        assert!(!m_dnf.selection.explicit_only);
        assert_eq!(m_dnf.packages.native.len(), 1);
        assert_eq!(m_dnf.packages.manual.len(), 1);
        assert_eq!(m_dnf.packages.manual[0].name, "custom-rpm");
        assert!(m_dnf.notes.iter().any(|n| n.contains("dnf backend")));
    }

    #[test]
    fn validate_and_load_export_manifest_rejects_bad_schema_and_flag_injection() {
        let dir = TempDir::new().unwrap();
        let bad_schema = dir.path().join("bad-schema.json");
        fs::write(
            &bad_schema,
            r#"{"schema":99,"format":"rig-export","exported_at_secs":0,"rig_version":"1.0","distro":{"id":"arch","family":"arch"},"selection":{"explicit_only":true,"include_dependencies":false,"include_aur":true,"include_flatpak":true,"include_snap":false,"include_local_apps":true},"packages":{}}"#,
        )
        .unwrap();
        assert!(
            load_export_manifest(&bad_schema)
                .unwrap_err()
                .contains("schema")
        );

        let bad_flag = dir.path().join("bad-flag.json");
        fs::write(
            &bad_flag,
            r#"{"schema":1,"format":"rig-export","exported_at_secs":0,"rig_version":"1.0","distro":{"id":"arch","family":"arch"},"selection":{"explicit_only":true,"include_dependencies":false,"include_aur":true,"include_flatpak":true,"include_snap":false,"include_local_apps":true},"packages":{"native":[{"backend":"pacman","repo":"extra","name":"--noconfirm","explicit":true}]}}"#,
        )
        .unwrap();
        assert!(
            load_export_manifest(&bad_flag)
                .unwrap_err()
                .contains("Invalid")
        );

        assert!(load_export_manifest(dir.path()).is_err());
    }

    #[test]
    fn plan_manifest_install_remaps_repos_skips_installed_and_reports_manual_items() {
        let manifest = ExportManifest {
            schema: EXPORT_SCHEMA,
            format: EXPORT_FORMAT.to_owned(),
            exported_at_secs: 100,
            rig_version: "1.3.1".to_owned(),
            distro: ExportDistro {
                id: "cachyos".to_owned(),
                id_like: vec!["arch".to_owned()],
                family: "arch".to_owned(),
                native_backend: Some("pacman".to_owned()),
            },
            selection: default_sel(true),
            packages: ExportPackages {
                native: vec![
                    ExportNativePkg {
                        backend: "pacman".to_owned(),
                        repo: "cachyos-extra-v3".to_owned(),
                        name: "ripgrep".to_owned(),
                        version: None,
                        explicit: true,
                    },
                    ExportNativePkg {
                        backend: "pacman".to_owned(),
                        repo: "extra".to_owned(),
                        name: "fd".to_owned(),
                        version: None,
                        explicit: true,
                    },
                    ExportNativePkg {
                        backend: "pacman".to_owned(),
                        repo: "cachyos".to_owned(),
                        name: "cachyos-only".to_owned(),
                        version: None,
                        explicit: true,
                    },
                ],
                aur: vec![ExportAurPkg {
                    name: "yay-bin".to_owned(),
                    version: None,
                    explicit: true,
                }],
                flatpak: vec![
                    ExportFlatpakApp {
                        app_id: "com.github.tchx84.Flatseal".to_owned(),
                        remote: "flathub".to_owned(),
                        scope: "user".to_owned(),
                        branch: Some("stable".to_owned()),
                        version: None,
                    },
                    ExportFlatpakApp {
                        app_id: "org.ladybird.Ladybird".to_owned(),
                        remote: "ladybird".to_owned(),
                        scope: "system".to_owned(),
                        branch: Some("stable".to_owned()),
                        version: None,
                    },
                ],
                snap: vec![ExportSnapPkg {
                    name: "hello-world".to_owned(),
                    version: None,
                }],
                local_apps: vec![ExportLocalApp {
                    id: "obsidian".to_owned(),
                    name: "Obsidian".to_owned(),
                    kind: "appimage".to_owned(),
                    version: Some("1.7.0".to_owned()),
                    source_path: "/tmp/Obsidian.AppImage".to_owned(),
                    sha256: "0123456789abcdef".to_owned(),
                }],
                manual: Vec::new(),
            },
            notes: Vec::new(),
        };
        let host_distro = ExportDistro {
            id: "arch".to_owned(),
            id_like: Vec::new(),
            family: "arch".to_owned(),
            native_backend: Some("pacman".to_owned()),
        };
        let host_cat = Catalog {
            distro_id: CompactString::from("arch"),
            packages: vec![
                mk_pkg(
                    BackendId::Arch,
                    "extra",
                    "ripgrep",
                    "14.1",
                    false,
                    false,
                    false,
                ),
                mk_pkg(BackendId::Arch, "extra", "fd", "10.0", true, true, false),
            ],
            repo_counts: Vec::new(),
        };
        let remotes = [("flathub".to_owned(), PkgScope::User)]
            .into_iter()
            .collect();
        let plan = plan_manifest_install(
            &manifest,
            &host_distro,
            Some(&host_cat),
            Some(BackendId::Arch),
            false,
            true,
            &BTreeSet::new(),
            &remotes,
            false,
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();

        assert!(plan.compat_note.is_some());
        assert_eq!(plan.native_targets, vec!["extra/ripgrep"]);
        assert_eq!(plan.remap_notes.len(), 1);
        assert_eq!(plan.skipped.native, 1);
        assert_eq!(plan.flatpak_targets.len(), 1);
        assert_eq!(plan.flatpak_targets[0].scope, PkgScope::User);
        // cachyos-only + yay-bin (no helper) + ladybird (missing remote) + hello-world (no snap) + obsidian (AppImage)
        assert_eq!(plan.manual.len(), 5);
    }

    #[test]
    fn parse_flatpak_and_snap_export_rows_handle_scopes_and_headers() {
        let fp = parse_flatpak_export_rows(
            "com.github.tchx84.Flatseal\tflathub\tuser\tstable\t2.5.0\norg.ladybird.Ladybird\tladybird\tsystem\tstable\t2026.53.1\n",
        );
        assert_eq!(fp.len(), 2);
        assert_eq!(fp[0].scope, "system");
        assert_eq!(fp[1].scope, "user");
        assert_eq!(fp[1].remote, "flathub");

        let snaps = parse_snap_export_rows(
            "Name    Version  Rev  Tracking  Publisher  Notes\nhello   2.10     20   latest    canonical  -\n",
        );
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].name, "hello");
        assert_eq!(snaps[0].version.as_deref(), Some("2.10"));
    }
}
