use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use rig_core::format_bytes_iec;
use rig_exec::find_in_path;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::Builder;

use crate::cli_style::{
    BOLD_CYAN, BOLD_GREEN, CYAN, DIM, Tone, eprintln_error, fmt_cancelled, fmt_heading, fmt_kv,
    fmt_ok_line, fmt_prompt, fmt_status, paint, stderr_styled, stdout_styled,
};
use crate::ops::{HistoryEntry, dir_regular_file_bytes, now_unix_secs, record_tx_history};
use crate::paths::AppPaths;

const REGISTRY_SCHEMA: u32 = 1;
const REGISTRY_FILE: &str = "apps.json";
const APPS_SUBDIR: &str = "apps";
const DESKTOP_PREFIX: &str = "rig-app-";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalAppKind {
    AppImage,
    Tarball,
}

impl LocalAppKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppImage => "appimage",
            Self::Tarball => "tarball",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAppRecord {
    pub id: String,
    pub name: String,
    pub kind: LocalAppKind,
    pub version: Option<String>,
    pub source_path: String,
    pub sha256: String,
    pub install_path: String,
    pub exec_path: String,
    pub bin_link: Option<String>,
    pub desktop_file: Option<String>,
    pub installed_bytes: u64,
    pub installed_at_secs: u64,
    pub updated_at_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalAppsRegistry {
    schema: u32,
    apps: Vec<LocalAppRecord>,
}

impl Default for LocalAppsRegistry {
    fn default() -> Self {
        Self {
            schema: REGISTRY_SCHEMA,
            apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppInstallOpts {
    pub name: Option<String>,
    pub bin_name: Option<String>,
    pub exec_rel: Option<String>,
    pub version_label: Option<String>,
    pub no_link: bool,
    pub no_desktop: bool,
    pub dry_run: bool,
    pub yes: bool,
}

#[derive(Debug, Clone)]
pub struct AppUpdateOpts {
    pub exec_rel: Option<String>,
    pub version_label: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn apps_data_dir(app_paths: &AppPaths) -> Result<PathBuf, String> {
    app_paths.data_dir.clone().ok_or_else(|| {
        "Could not determine XDG data directory (XDG_DATA_HOME / HOME unset).".to_owned()
    })
}

fn registry_path(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_FILE)
}

fn managed_apps_root(data_dir: &Path) -> PathBuf {
    data_dir.join(APPS_SUBDIR)
}

fn user_bin_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("XDG_BIN_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "HOME is unset; cannot determine ~/.local/bin.".to_owned())?;
    Ok(PathBuf::from(home).join(".local").join("bin"))
}

fn user_applications_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("applications"));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "HOME is unset; cannot determine ~/.local/share/applications.".to_owned())?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("applications"))
}

fn load_registry(data_dir: &Path) -> Result<LocalAppsRegistry, String> {
    let path = registry_path(data_dir);
    if !path.exists() {
        return Ok(LocalAppsRegistry::default());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid registry {}: {e}", path.display()))
}

fn save_registry_atomic(data_dir: &Path, reg: &LocalAppsRegistry) -> Result<(), String> {
    ensure_dir_0700(data_dir)
        .map_err(|e| format!("Failed creating {}: {e}", data_dir.display()))?;
    let dest = registry_path(data_dir);
    let payload = serde_json::to_string_pretty(reg)
        .map_err(|e| format!("Failed serializing apps registry: {e}"))?;
    let mut tmp = Builder::new()
        .prefix(".apps.")
        .tempfile_in(data_dir)
        .map_err(|e| format!("Failed creating temp registry: {e}"))?;
    let _ = tmp
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600));
    tmp.write_all(payload.as_bytes())
        .map_err(|e| format!("Failed writing temp registry: {e}"))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("Failed syncing temp registry: {e}"))?;
    tmp.persist(&dest)
        .map_err(|e| format!("Failed replacing {}: {}", dest.display(), e.error))?;
    Ok(())
}

#[must_use]
pub fn detect_local_app_kind(path: &Path) -> Option<LocalAppKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".appimage") {
        Some(LocalAppKind::AppImage)
    } else if [
        ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar.bz2", ".tbz2", ".tar",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
    {
        Some(LocalAppKind::Tarball)
    } else {
        None
    }
}

/// Validates and normalizes a local app slug (`[a-z0-9][a-z0-9._-]*`).
pub(crate) fn normalize_app_id(raw: &str) -> Result<String, String> {
    if raw.contains('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(format!("Invalid app name '{raw}'."));
    }
    let trimmed = raw.trim().to_ascii_lowercase();
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '+' {
            out.push('-');
        }
    }
    let clean = out.trim_matches(['-', '.', '_']).to_owned();
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.contains("..")
        || clean.starts_with('-')
    {
        return Err(format!("Invalid app name '{raw}'."));
    }
    Ok(clean)
}

fn strip_archive_suffix(filename: &str) -> &str {
    let lower = filename.to_ascii_lowercase();
    for suffix in [
        ".appimage",
        ".tar.gz",
        ".tar.xz",
        ".tar.zst",
        ".tar.bz2",
        ".tgz",
        ".txz",
        ".tzst",
        ".tbz2",
        ".tar",
    ] {
        if lower.ends_with(suffix) {
            return &filename[..filename.len() - suffix.len()];
        }
    }
    filename
}

/// Infers a version strictly when an explicit numeric token like `1.2.3` or `v2.4.0`
/// appears in the filename; otherwise returns `None` (never invents a version).
#[must_use]
pub(crate) fn infer_version_from_filename(filename: &str) -> Option<String> {
    let stem = strip_archive_suffix(filename);
    for token in stem.split(['-', '_', ' ']) {
        let cand = token.strip_prefix('v').unwrap_or(token);
        let mut dots = 0usize;
        if !cand.is_empty()
            && cand.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && cand.bytes().all(|b| {
                if b == b'.' {
                    dots += 1;
                    true
                } else {
                    b.is_ascii_alphanumeric() || b == b'+'
                }
            })
            && dots >= 1
        {
            return Some(cand.to_owned());
        }
    }
    None
}

fn derive_name_from_filename(filename: &str) -> Result<(String, String), String> {
    let stem = strip_archive_suffix(filename);
    let mut name_parts = Vec::new();
    for part in stem.split(['-', '_']) {
        let lower = part.to_ascii_lowercase();
        let ver_like = {
            let cand = lower.strip_prefix('v').unwrap_or(&lower);
            cand.bytes().next().is_some_and(|b| b.is_ascii_digit()) && cand.contains('.')
        };
        if ver_like
            || matches!(
                lower.as_str(),
                "x86" | "64" | "x86_64" | "amd64" | "aarch64" | "arm64" | "linux" | "gnu" | "musl"
            )
        {
            if !name_parts.is_empty() {
                break;
            }
            continue;
        }
        if !part.is_empty() {
            name_parts.push(part);
        }
    }
    let display = if name_parts.is_empty() {
        stem.to_owned()
    } else {
        name_parts.join("-")
    };
    let id = normalize_app_id(&display)?;
    Ok((id, display))
}

fn scrub_askpass_env(cmd: &mut Command) {
    cmd.env_remove("SUDO_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env_remove("GIT_ASKPASS")
        .env_remove("ASKPASS")
        .env_remove("RIG_SUDO_PASS");
}

fn compute_sha256(path: &Path) -> Result<String, String> {
    let bin = find_in_path("sha256sum")
        .ok_or_else(|| "sha256sum is required to checksum local software archives.".to_owned())?;
    let mut cmd = Command::new(bin);
    cmd.arg("--").arg(path).env("LC_ALL", "C").env("LANG", "C");
    scrub_askpass_env(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| format!("Failed running sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sha256sum failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let digest = stdout
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(digest)
    } else {
        Err("sha256sum returned an unexpected digest format.".to_owned())
    }
}

fn sanitize_desktop_value(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '\r' && *c != '\n')
        .collect()
}

fn format_desktop_entry(
    name: &str,
    exec_path: &Path,
    version: Option<&str>,
    kind: LocalAppKind,
) -> String {
    let safe_name = sanitize_desktop_value(name);
    let exec_str = sanitize_desktop_value(&exec_path.to_string_lossy())
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    let mut out = String::from("[Desktop Entry]\nType=Application\n");
    out.push_str(&format!("Name={safe_name}\n"));
    let comment = match version {
        Some(v) => format!(
            "Managed by rig ({}, {})",
            kind.as_str(),
            sanitize_desktop_value(v)
        ),
        None => format!("Managed by rig ({})", kind.as_str()),
    };
    out.push_str(&format!("Comment={comment}\n"));
    out.push_str(&format!("Exec=\"{exec_str}\"\n"));
    out.push_str("Terminal=false\nCategories=Utility;\n");
    out
}

/// Validates every tar member listing line from `tar -tvf` before extracting.
/// Rejects absolute paths, `..` traversal, special device/FIFO nodes, and escaping link targets.
pub(crate) fn validate_tar_listing(listing: &str) -> Result<Option<String>, String> {
    let mut common_top: Option<String> = None;
    let mut multi_top = false;
    let mut entry_count = 0usize;

    for raw in listing.lines() {
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        let type_char = line.chars().next().unwrap_or('?');
        if matches!(type_char, 'b' | 'c' | 'p') {
            return Err(format!("Refusing unsafe tar special entry: {line}"));
        }
        // GNU `tar -tvf` puts the entry path in field 6+, optionally followed by ` -> <target>` or ` link to <target>`.
        let mut ws = line.split_whitespace();
        let Some(_) = ws.next() else { continue }; // mode
        let Some(_) = ws.next() else { continue }; // owner/group
        let Some(_) = ws.next() else { continue }; // size
        let Some(_) = ws.next() else { continue }; // date
        let Some(_) = ws.next() else { continue }; // time
        let remainder = {
            let mut idx = 0usize;
            let bytes = line.as_bytes();
            let mut fields = 0usize;
            while idx < bytes.len() && fields < 5 {
                while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                    idx += 1;
                }
                while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
                    idx += 1;
                }
                fields += 1;
            }
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            &line[idx..]
        };

        let (member_path, link_target) = if type_char == 'l' {
            match remainder.split_once(" -> ") {
                Some((m, t)) => (m, Some(t)),
                None => (remainder, None),
            }
        } else if type_char == 'h' {
            match remainder.split_once(" link to ") {
                Some((m, t)) => (m, Some(t)),
                None => (remainder, None),
            }
        } else {
            (remainder, None)
        };

        validate_relative_member_path(member_path)?;
        if let Some(target) = link_target {
            if type_char == 'h' {
                validate_relative_member_path(target)?;
            } else {
                // Ensure symlink cannot escape root via leading `/` or excessive `..`.
                if target.starts_with('/') {
                    return Err(format!(
                        "Refusing absolute symlink target in tarball: {member_path} -> {target}"
                    ));
                }
                let member_depth = Path::new(member_path)
                    .components()
                    .filter(|c| matches!(c, Component::Normal(_)))
                    .count()
                    .saturating_sub(1);
                let mut depth = member_depth as isize;
                for comp in Path::new(target).components() {
                    match comp {
                        Component::CurDir => {}
                        Component::ParentDir => {
                            depth -= 1;
                            if depth < 0 {
                                return Err(format!(
                                    "Refusing escaping symlink target in tarball: {member_path} -> {target}"
                                ));
                            }
                        }
                        Component::Normal(_) => depth += 1,
                        Component::RootDir | Component::Prefix(_) => {
                            return Err(format!(
                                "Refusing unsafe symlink target in tarball: {member_path} -> {target}"
                            ));
                        }
                    }
                }
            }
        }

        let norm = member_path.strip_prefix("./").unwrap_or(member_path);
        if norm.is_empty() || norm == "." {
            continue;
        }
        entry_count += 1;
        let top = norm.split('/').next().unwrap_or("");
        if !top.is_empty() {
            match &common_top {
                None => common_top = Some(top.to_owned()),
                Some(prev) if prev != top => multi_top = true,
                Some(_) => {}
            }
        }
    }

    if entry_count == 0 {
        return Err("Tarball is empty.".to_owned());
    }
    if multi_top { Ok(None) } else { Ok(common_top) }
}

fn validate_relative_member_path(path: &str) -> Result<(), String> {
    if path.starts_with('/') || path.contains('\0') {
        return Err(format!("Refusing absolute or NUL path in tarball: {path}"));
    }
    for comp in Path::new(path).components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Refusing unsafe path traversal in tarball: {path}"));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

fn extract_tarball_safely(archive: &Path, dest_staging: &Path) -> Result<(), String> {
    let tar_bin = find_in_path("tar")
        .ok_or_else(|| "tar is required to install tarball archives.".to_owned())?;
    let mut list_cmd = Command::new(&tar_bin);
    list_cmd
        .args(["-tvf"])
        .arg(archive)
        .env("LC_ALL", "C")
        .env("LANG", "C");
    scrub_askpass_env(&mut list_cmd);
    let list_out = list_cmd
        .output()
        .map_err(|e| format!("Failed inspecting tarball with tar -tvf: {e}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "Failed reading tarball {}: {}",
            archive.display(),
            String::from_utf8_lossy(&list_out.stderr).trim()
        ));
    }
    let listing = String::from_utf8_lossy(&list_out.stdout);
    let common_top = validate_tar_listing(&listing)?;

    let raw_extract = dest_staging.join(".raw");
    ensure_dir_0700(&raw_extract).map_err(|e| format!("Failed creating extract dir: {e}"))?;
    let mut xf_cmd = Command::new(&tar_bin);
    xf_cmd
        .args(["--no-same-owner", "-xf"])
        .arg(archive)
        .arg("-C")
        .arg(&raw_extract)
        .env("LC_ALL", "C")
        .env("LANG", "C");
    scrub_askpass_env(&mut xf_cmd);
    let xf_out = xf_cmd
        .output()
        .map_err(|e| format!("Failed extracting tarball: {e}"))?;
    if !xf_out.status.success() {
        return Err(format!(
            "tar extraction failed: {}",
            String::from_utf8_lossy(&xf_out.stderr).trim()
        ));
    }

    // Flatten a single wrapper directory (e.g. `foo-1.2.3/bin/foo` -> `bin/foo`).
    let source_root = match common_top {
        Some(ref top) if raw_extract.join(top).is_dir() => raw_extract.join(top),
        _ => raw_extract.clone(),
    };
    for entry in
        fs::read_dir(&source_root).map_err(|e| format!("Failed reading extracted tarball: {e}"))?
    {
        let entry = entry.map_err(|e| format!("Failed reading tarball entry: {e}"))?;
        let target = dest_staging.join(entry.file_name());
        fs::rename(entry.path(), &target)
            .map_err(|e| format!("Failed moving extracted entry into place: {e}"))?;
    }
    let _ = fs::remove_dir_all(&raw_extract);
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.contains(".so.") || name.ends_with(".so") || name.ends_with(".sh.bak") {
        return false;
    }
    meta.permissions().mode() & 0o111 != 0
}

fn detect_tarball_executable(
    install_dir: &Path,
    id: &str,
    explicit_rel: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(rel) = explicit_rel {
        validate_relative_member_path(rel)?;
        let candidate = install_dir.join(rel);
        if !candidate.is_file() {
            return Err(format!(
                "Specified --exec path '{rel}' was not found inside the extracted tarball."
            ));
        }
        if !is_executable_file(&candidate) {
            let mut perms = fs::metadata(&candidate)
                .map_err(|e| format!("Failed reading {rel}: {e}"))?
                .permissions();
            perms.set_mode(perms.mode() | 0o755);
            fs::set_permissions(&candidate, perms)
                .map_err(|e| format!("Failed marking {rel} executable: {e}"))?;
        }
        return Ok(candidate);
    }

    for rel in [format!("bin/{id}"), id.to_owned()] {
        let p = install_dir.join(&rel);
        if is_executable_file(&p) {
            return Ok(p);
        }
    }

    let mut candidates = Vec::new();
    for dir in [install_dir.join("bin"), install_dir.to_path_buf()] {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if is_executable_file(&p) {
                candidates.push(p);
            }
        }
        if !candidates.is_empty() {
            break;
        }
    }
    candidates.sort();
    match candidates.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(format!(
            "No executable found in tarball for '{id}'. Pass --exec <relative-path> to pick one (or --no-link)."
        )),
        many => {
            let names: Vec<_> = many
                .iter()
                .filter_map(|p| p.strip_prefix(install_dir).ok())
                .map(|p| p.display().to_string())
                .collect();
            if let Some(matched) = many.iter().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(id))
            }) {
                return Ok(matched.clone());
            }
            Err(format!(
                "Multiple executables found ({}). Pass --exec <relative-path> to select the entrypoint.",
                names.join(", ")
            ))
        }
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

fn create_managed_symlink(
    exec_path: &Path,
    link_path: &Path,
    app_root: &Path,
) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    if let Ok(meta) = fs::symlink_metadata(link_path) {
        if meta.file_type().is_symlink() {
            let existing = fs::read_link(link_path).unwrap_or_default();
            if !existing.starts_with(app_root) {
                return Err(format!(
                    "Refusing to overwrite symlink {} pointing to {} (not managed by rig). Pass --bin <other-name> or --no-link.",
                    link_path.display(),
                    existing.display()
                ));
            }
            fs::remove_file(link_path)
                .map_err(|e| format!("Failed updating symlink {}: {e}", link_path.display()))?;
        } else {
            return Err(format!(
                "Refusing to overwrite existing file {}. Pass --bin <other-name> or --no-link.",
                link_path.display()
            ));
        }
    }
    std::os::unix::fs::symlink(exec_path, link_path)
        .map_err(|e| format!("Failed creating symlink {}: {e}", link_path.display()))
}

fn remove_managed_symlink_if_owned(link_path: &Path, app_root: &Path) {
    let Ok(meta) = fs::symlink_metadata(link_path) else {
        return;
    };
    if meta.file_type().is_symlink()
        && let Ok(target) = fs::read_link(link_path)
        && target.starts_with(app_root)
    {
        let _ = fs::remove_file(link_path);
    }
}

/// Installs an AppImage or tarball into `$XDG_DATA_HOME/rig/apps/<id>/` (user-only, zero root).
pub fn install_local_app(
    source_raw: &Path,
    app_paths: &AppPaths,
    opts: AppInstallOpts,
) -> color_eyre::Result<i32> {
    let styled = stdout_styled();
    let abs_source = match fs::canonicalize(source_raw) {
        Ok(p) => p,
        Err(err) => {
            eprintln_error(&format!("File not found '{}': {err}", source_raw.display()));
            return Ok(1);
        }
    };
    let meta = fs::metadata(&abs_source)?;
    if !meta.is_file() || meta.len() == 0 {
        eprintln_error(&format!(
            "'{}' is not a non-empty regular file.",
            abs_source.display()
        ));
        return Ok(1);
    }
    let Some(kind) = detect_local_app_kind(&abs_source) else {
        eprintln_error(&format!(
            "Unsupported local app format '{}'. Expected .AppImage or .tar.{{gz,xz,zst,bz2}}.",
            abs_source.display()
        ));
        return Ok(1);
    };
    let filename = abs_source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (id, display_name) = match opts.name {
        Some(ref custom) => (
            normalize_app_id(custom).map_err(|e| color_eyre::eyre::eyre!(e))?,
            custom.trim().to_owned(),
        ),
        None => derive_name_from_filename(&filename).map_err(|e| color_eyre::eyre::eyre!(e))?,
    };
    let bin_name = match opts.bin_name {
        Some(ref custom) => normalize_app_id(custom).map_err(|e| color_eyre::eyre::eyre!(e))?,
        None => id.clone(),
    };
    let version = opts
        .version_label
        .or_else(|| infer_version_from_filename(&filename));
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let mut reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    if reg.apps.iter().any(|a| a.id == id) {
        eprintln_error(&format!(
            "Local app '{id}' is already tracked. Use 'rig app update {id} {}' to replace it, or pass --name <other>.",
            abs_source.display()
        ));
        return Ok(1);
    }

    let apps_root = managed_apps_root(&data_dir);
    let app_dir = apps_root.join(&id);
    let planned_link = if opts.no_link {
        None
    } else {
        Some(
            user_bin_dir()
                .map_err(|e| color_eyre::eyre::eyre!(e))?
                .join(&bin_name),
        )
    };
    let planned_desktop = if opts.no_desktop {
        None
    } else {
        Some(
            user_applications_dir()
                .map_err(|e| color_eyre::eyre::eyre!(e))?
                .join(format!("{DESKTOP_PREFIX}{id}.desktop")),
        )
    };

    println!(
        "{}",
        fmt_heading(
            if opts.dry_run {
                "Local app install plan (dry-run)"
            } else {
                "Local app install plan"
            },
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "name",
            11,
            &paint(&display_name, BOLD_CYAN, styled),
            styled
        )
    );
    println!("{}", fmt_kv("  ", "id", 11, &id, styled));
    println!("{}", fmt_kv("  ", "kind", 11, kind.as_str(), styled));
    println!(
        "{}",
        fmt_kv(
            "  ",
            "version",
            11,
            version.as_deref().unwrap_or("unknown"),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "archive",
            11,
            &format!(
                "{} ({})",
                abs_source.display(),
                format_bytes_iec(rig_core::ByteSize(meta.len()))
            ),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv("  ", "target", 11, &app_dir.display().to_string(), styled)
    );
    if let Some(ref link) = planned_link {
        println!(
            "{}",
            fmt_kv("  ", "bin link", 11, &link.display().to_string(), styled)
        );
    }
    if let Some(ref desktop) = planned_desktop {
        println!(
            "{}",
            fmt_kv("  ", "desktop", 11, &desktop.display().to_string(), styled)
        );
    }
    if opts.dry_run {
        return Ok(0);
    }
    if !opts.yes && !confirm_simple(&format!("Install '{display_name}' ({})?", kind.as_str()))? {
        println!("{}", fmt_cancelled(styled));
        return Ok(10);
    }

    let sha256 = compute_sha256(&abs_source).map_err(|e| color_eyre::eyre::eyre!(e))?;
    ensure_dir_0700(&apps_root)?;
    let staging = Builder::new()
        .prefix(&format!(".tmp-{id}-"))
        .tempdir_in(&apps_root)?;

    let (staged_install_rel, exec_rel, installed_bytes) = match kind {
        LocalAppKind::AppImage => {
            let dest_file = staging.path().join(&filename);
            fs::copy(&abs_source, &dest_file)?;
            let mut perms = fs::metadata(&dest_file)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&dest_file, perms)?;
            let f = File::open(&dest_file)?;
            f.sync_all()?;
            let sz = fs::metadata(&dest_file)?.len();
            (PathBuf::from(&filename), PathBuf::from(&filename), sz)
        }
        LocalAppKind::Tarball => {
            if let Err(err) = extract_tarball_safely(&abs_source, staging.path()) {
                eprintln_error(&err);
                return Ok(1);
            }
            let exec_abs =
                match detect_tarball_executable(staging.path(), &id, opts.exec_rel.as_deref()) {
                    Ok(p) => p,
                    Err(err) => {
                        eprintln_error(&err);
                        return Ok(1);
                    }
                };
            let rel = exec_abs
                .strip_prefix(staging.path())
                .map_err(|e| color_eyre::eyre::eyre!(e))?
                .to_path_buf();
            let sz = dir_regular_file_bytes(staging.path(), None);
            (PathBuf::new(), rel, sz)
        }
    };

    let staging_path = staging.keep();
    if app_dir.exists() {
        let _ = fs::remove_dir_all(&staging_path);
        eprintln_error(&format!(
            "Target directory {} already exists unexpectedly; remove it manually first.",
            app_dir.display()
        ));
        return Ok(1);
    }
    if let Err(err) = fs::rename(&staging_path, &app_dir) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(color_eyre::eyre::eyre!(
            "Failed moving app into {}: {err}",
            app_dir.display()
        ));
    }

    let install_path = if staged_install_rel.as_os_str().is_empty() {
        app_dir.clone()
    } else {
        app_dir.join(&staged_install_rel)
    };
    let exec_path = app_dir.join(&exec_rel);

    if let Some(ref link) = planned_link
        && let Err(err) = create_managed_symlink(&exec_path, link, &app_dir)
    {
        let _ = fs::remove_dir_all(&app_dir);
        eprintln_error(&err);
        return Ok(1);
    }
    if let Some(ref desktop) = planned_desktop {
        if let Some(parent) = desktop.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = format_desktop_entry(&display_name, &exec_path, version.as_deref(), kind);
        fs::write(desktop, body)?;
    }

    let record = LocalAppRecord {
        id: id.clone(),
        name: display_name.clone(),
        kind,
        version,
        source_path: abs_source.display().to_string(),
        sha256,
        install_path: install_path.display().to_string(),
        exec_path: exec_path.display().to_string(),
        bin_link: planned_link.as_ref().map(|p| p.display().to_string()),
        desktop_file: planned_desktop.as_ref().map(|p| p.display().to_string()),
        installed_bytes,
        installed_at_secs: now_unix_secs(),
        updated_at_secs: None,
    };
    reg.apps.push(record);
    reg.apps.sort_by(|a, b| a.id.cmp(&b.id));
    save_registry_atomic(&data_dir, &reg).map_err(|e| color_eyre::eyre::eyre!(e))?;

    record_tx_history(
        app_paths.state_dir.as_deref(),
        &HistoryEntry {
            timestamp_secs: now_unix_secs(),
            action: "app-install".to_owned(),
            packages: vec![id.clone()],
            exit_code: Some(0),
            success: true,
        },
    );

    println!(
        "{}",
        fmt_ok_line(
            &format!(
                "Installed {display_name} ({id}, {})",
                format_bytes_iec(rig_core::ByteSize(installed_bytes))
            ),
            styled
        )
    );
    Ok(0)
}

/// Atomically updates an existing tracked AppImage or tarball with backup rollback on failure.
pub fn update_local_app(
    id_raw: &str,
    new_source_raw: &Path,
    app_paths: &AppPaths,
    opts: AppUpdateOpts,
) -> color_eyre::Result<i32> {
    let styled = stdout_styled();
    let id = normalize_app_id(id_raw).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let mut reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let Some(idx) = reg.apps.iter().position(|a| a.id == id) else {
        eprintln_error(&format!(
            "Local app '{id}' is not tracked. Run 'rig app list' to see tracked apps."
        ));
        return Ok(1);
    };
    let existing = reg.apps[idx].clone();
    let abs_source = match fs::canonicalize(new_source_raw) {
        Ok(p) => p,
        Err(err) => {
            eprintln_error(&format!(
                "File not found '{}': {err}",
                new_source_raw.display()
            ));
            return Ok(1);
        }
    };
    let Some(new_kind) = detect_local_app_kind(&abs_source) else {
        eprintln_error(&format!(
            "Unsupported local app format '{}'.",
            abs_source.display()
        ));
        return Ok(1);
    };
    if new_kind != existing.kind {
        eprintln_error(&format!(
            "Cannot update {} app '{id}' with a {} file.",
            existing.kind.as_str(),
            new_kind.as_str()
        ));
        return Ok(1);
    }
    let filename = abs_source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new_version = opts
        .version_label
        .or_else(|| infer_version_from_filename(&filename));
    let new_sha = compute_sha256(&abs_source).map_err(|e| color_eyre::eyre::eyre!(e))?;

    println!(
        "{}",
        fmt_heading(
            if opts.dry_run {
                "Local app update plan (dry-run)"
            } else {
                "Local app update plan"
            },
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "app",
            10,
            &format!("{} ({id})", existing.name),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "version",
            10,
            &format!(
                "{} -> {}",
                existing.version.as_deref().unwrap_or("unknown"),
                new_version.as_deref().unwrap_or("unknown")
            ),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "sha256",
            10,
            &format!("{} -> {}", &existing.sha256[..12], &new_sha[..12]),
            styled
        )
    );
    if opts.dry_run {
        return Ok(0);
    }
    if !opts.yes && !confirm_simple(&format!("Replace '{}' with {}?", existing.name, filename))? {
        println!("{}", fmt_cancelled(styled));
        return Ok(10);
    }

    let apps_root = managed_apps_root(&data_dir);
    let app_dir = apps_root.join(&id);
    let staging = Builder::new()
        .prefix(&format!(".upd-{id}-"))
        .tempdir_in(&apps_root)?;
    let (staged_install_rel, exec_rel, installed_bytes) = match new_kind {
        LocalAppKind::AppImage => {
            let dest_file = staging.path().join(&filename);
            fs::copy(&abs_source, &dest_file)?;
            let mut perms = fs::metadata(&dest_file)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&dest_file, perms)?;
            let f = File::open(&dest_file)?;
            f.sync_all()?;
            let sz = fs::metadata(&dest_file)?.len();
            (PathBuf::from(&filename), PathBuf::from(&filename), sz)
        }
        LocalAppKind::Tarball => {
            if let Err(err) = extract_tarball_safely(&abs_source, staging.path()) {
                eprintln_error(&err);
                return Ok(1);
            }
            let exec_abs =
                match detect_tarball_executable(staging.path(), &id, opts.exec_rel.as_deref()) {
                    Ok(p) => p,
                    Err(err) => {
                        eprintln_error(&err);
                        return Ok(1);
                    }
                };
            let rel = exec_abs
                .strip_prefix(staging.path())
                .map_err(|e| color_eyre::eyre::eyre!(e))?
                .to_path_buf();
            let sz = dir_regular_file_bytes(staging.path(), None);
            (PathBuf::new(), rel, sz)
        }
    };

    let backup_dir = apps_root.join(format!(".bak-{id}-{}", now_unix_secs()));
    let staging_path = staging.keep();
    let had_old = app_dir.exists();
    if had_old {
        fs::rename(&app_dir, &backup_dir)?;
    }
    if let Err(err) = fs::rename(&staging_path, &app_dir) {
        let _ = fs::remove_dir_all(&staging_path);
        if had_old {
            let _ = fs::rename(&backup_dir, &app_dir);
        }
        return Err(color_eyre::eyre::eyre!(
            "Failed swapping updated app: {err}"
        ));
    }

    let install_path = if staged_install_rel.as_os_str().is_empty() {
        app_dir.clone()
    } else {
        app_dir.join(&staged_install_rel)
    };
    let exec_path = app_dir.join(&exec_rel);
    if let Some(ref link_s) = existing.bin_link {
        let link = PathBuf::from(link_s);
        if let Err(err) = create_managed_symlink(&exec_path, &link, &app_dir) {
            let _ = fs::remove_dir_all(&app_dir);
            if had_old {
                let _ = fs::rename(&backup_dir, &app_dir);
            }
            eprintln_error(&err);
            return Ok(1);
        }
    }
    if let Some(ref desk_s) = existing.desktop_file {
        let body =
            format_desktop_entry(&existing.name, &exec_path, new_version.as_deref(), new_kind);
        let _ = fs::write(desk_s, body);
    }
    if had_old {
        let _ = fs::remove_dir_all(&backup_dir);
    }

    reg.apps[idx] = LocalAppRecord {
        version: new_version,
        source_path: abs_source.display().to_string(),
        sha256: new_sha,
        install_path: install_path.display().to_string(),
        exec_path: exec_path.display().to_string(),
        installed_bytes,
        updated_at_secs: Some(now_unix_secs()),
        ..existing
    };
    save_registry_atomic(&data_dir, &reg).map_err(|e| color_eyre::eyre::eyre!(e))?;

    record_tx_history(
        app_paths.state_dir.as_deref(),
        &HistoryEntry {
            timestamp_secs: now_unix_secs(),
            action: "app-update".to_owned(),
            packages: vec![id.clone()],
            exit_code: Some(0),
            success: true,
        },
    );
    println!(
        "{}",
        fmt_ok_line(&format!("Updated '{id}' cleanly."), styled)
    );
    Ok(0)
}

pub(crate) fn tracked_local_apps(app_paths: &AppPaths) -> Result<Vec<LocalAppRecord>, String> {
    let data_dir = apps_data_dir(app_paths)?;
    Ok(load_registry(&data_dir)?.apps)
}

pub fn list_local_apps(app_paths: &AppPaths, json_out: bool) -> color_eyre::Result<i32> {
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "apps": reg.apps }))?
        );
        return Ok(0);
    }
    let styled = stdout_styled();
    if reg.apps.is_empty() {
        println!(
            "{}",
            paint(
                "No local AppImage or tarball apps tracked yet.",
                DIM,
                styled
            )
        );
        return Ok(0);
    }
    for app in &reg.apps {
        let ver = app.version.as_deref().unwrap_or("unknown");
        let sz = format_bytes_iec(rig_core::ByteSize(app.installed_bytes));
        println!(
            "{}  {}  {}  {}",
            paint(&app.id, BOLD_CYAN, styled),
            paint(app.kind.as_str(), CYAN, styled),
            paint(ver, DIM, styled),
            paint(&sz, DIM, styled),
        );
    }
    Ok(0)
}

pub fn info_local_app(
    app_paths: &AppPaths,
    id_raw: &str,
    json_out: bool,
) -> color_eyre::Result<i32> {
    let id = normalize_app_id(id_raw).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let Some(app) = reg.apps.iter().find(|a| a.id == id) else {
        eprintln_error(&format!("Local app '{id}' is not tracked."));
        return Ok(1);
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "app": app }))?
        );
        return Ok(0);
    }
    let styled = stdout_styled();
    println!("{}", fmt_heading(&app.name, styled));
    println!("{}", fmt_kv("  ", "id", 11, &app.id, styled));
    println!("{}", fmt_kv("  ", "kind", 11, app.kind.as_str(), styled));
    println!(
        "{}",
        fmt_kv(
            "  ",
            "version",
            11,
            app.version.as_deref().unwrap_or("unknown"),
            styled
        )
    );
    println!("{}", fmt_kv("  ", "sha256", 11, &app.sha256, styled));
    println!(
        "{}",
        fmt_kv(
            "  ",
            "size",
            11,
            &format_bytes_iec(rig_core::ByteSize(app.installed_bytes)),
            styled
        )
    );
    println!("{}", fmt_kv("  ", "path", 11, &app.install_path, styled));
    println!("{}", fmt_kv("  ", "exec", 11, &app.exec_path, styled));
    if let Some(ref b) = app.bin_link {
        println!("{}", fmt_kv("  ", "bin link", 11, b, styled));
    }
    if let Some(ref d) = app.desktop_file {
        println!("{}", fmt_kv("  ", "desktop", 11, d, styled));
    }
    println!("{}", fmt_kv("  ", "source", 11, &app.source_path, styled));
    Ok(0)
}

pub fn verify_local_apps(
    app_paths: &AppPaths,
    id_opt: Option<&str>,
    json_out: bool,
) -> color_eyre::Result<i32> {
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let targets: Vec<&LocalAppRecord> = if let Some(raw) = id_opt {
        let id = normalize_app_id(raw).map_err(|e| color_eyre::eyre::eyre!(e))?;
        match reg.apps.iter().find(|a| a.id == id) {
            Some(a) => vec![a],
            None => {
                eprintln_error(&format!("Local app '{id}' is not tracked."));
                return Ok(1);
            }
        }
    } else {
        reg.apps.iter().collect()
    };

    let mut all_ok = true;
    let mut results = Vec::new();
    for app in &targets {
        let exec_exists = Path::new(&app.exec_path).exists();
        let bin_ok = app
            .bin_link
            .as_deref()
            .is_none_or(|l| fs::symlink_metadata(l).is_ok_and(|m| m.file_type().is_symlink()));
        let desktop_ok = app
            .desktop_file
            .as_deref()
            .is_none_or(|d| Path::new(d).is_file());
        let hash_ok = if app.kind == LocalAppKind::AppImage && exec_exists {
            compute_sha256(Path::new(&app.install_path)).ok().as_deref()
                == Some(app.sha256.as_str())
        } else {
            exec_exists
        };
        let ok = exec_exists && bin_ok && desktop_ok && hash_ok;
        if !ok {
            all_ok = false;
        }
        results.push(json!({
            "id": app.id,
            "ok": ok,
            "exec_exists": exec_exists,
            "bin_link_ok": bin_ok,
            "desktop_ok": desktop_ok,
            "checksum_ok": hash_ok,
        }));
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "results": results }))?
        );
    } else {
        let styled = stdout_styled();
        if results.is_empty() {
            println!("{}", paint("No local apps tracked.", DIM, styled));
        } else {
            for r in &results {
                let id = r["id"].as_str().unwrap_or("?");
                let ok = r["ok"].as_bool().unwrap_or(false);
                let badge = if ok {
                    fmt_status("ok", Tone::Ok, styled)
                } else {
                    fmt_status("drift", Tone::Err, styled)
                };
                println!(
                    "  {} {}: {badge} (exec={}, link={}, desktop={}, checksum={})",
                    paint("-", DIM, styled),
                    paint(id, BOLD_GREEN, styled),
                    r["exec_exists"],
                    r["bin_link_ok"],
                    r["desktop_ok"],
                    r["checksum_ok"],
                );
            }
        }
    }
    Ok(if all_ok { 0 } else { 1 })
}

pub fn remove_local_app(
    app_paths: &AppPaths,
    id_raw: &str,
    dry_run: bool,
    yes: bool,
) -> color_eyre::Result<i32> {
    let id = normalize_app_id(id_raw).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let data_dir = apps_data_dir(app_paths).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let mut reg = load_registry(&data_dir).map_err(|e| color_eyre::eyre::eyre!(e))?;
    let Some(idx) = reg.apps.iter().position(|a| a.id == id) else {
        eprintln_error(&format!("Local app '{id}' is not tracked."));
        return Ok(1);
    };
    let app = reg.apps[idx].clone();
    let apps_root = managed_apps_root(&data_dir);
    let app_dir = apps_root.join(&id);
    if !app_dir.starts_with(&apps_root) {
        eprintln_error("Refusing to remove path outside rig's managed apps directory.");
        return Ok(1);
    }
    let styled = stdout_styled();
    println!(
        "{}",
        fmt_heading(
            if dry_run {
                "Local app removal plan (dry-run)"
            } else {
                "Local app removal plan"
            },
            styled
        )
    );
    println!(
        "{}",
        fmt_kv("  ", "app", 10, &format!("{} ({id})", app.name), styled)
    );
    println!(
        "{}",
        fmt_kv("  ", "dir", 10, &app_dir.display().to_string(), styled)
    );
    if let Some(ref b) = app.bin_link {
        println!("{}", fmt_kv("  ", "bin link", 10, b, styled));
    }
    if let Some(ref d) = app.desktop_file {
        println!("{}", fmt_kv("  ", "desktop", 10, d, styled));
    }
    if dry_run {
        return Ok(0);
    }
    if !yes && !confirm_simple(&format!("Remove local app '{}' ({id})?", app.name))? {
        println!("{}", fmt_cancelled(styled));
        return Ok(10);
    }
    if let Some(ref b) = app.bin_link {
        remove_managed_symlink_if_owned(Path::new(b), &app_dir);
    }
    if let Some(ref d) = app.desktop_file
        && Path::new(d)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(DESKTOP_PREFIX) && n.ends_with(".desktop"))
    {
        let _ = fs::remove_file(d);
    }
    if app_dir.exists() {
        fs::remove_dir_all(&app_dir)?;
    }
    reg.apps.remove(idx);
    save_registry_atomic(&data_dir, &reg).map_err(|e| color_eyre::eyre::eyre!(e))?;

    record_tx_history(
        app_paths.state_dir.as_deref(),
        &HistoryEntry {
            timestamp_secs: now_unix_secs(),
            action: "app-remove".to_owned(),
            packages: vec![id.clone()],
            exit_code: Some(0),
            success: true,
        },
    );
    println!(
        "{}",
        fmt_ok_line(&format!("Removed local app '{id}'."), styled)
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn validates_and_normalizes_local_app_names_and_versions() {
        assert_eq!(
            derive_name_from_filename("Obsidian-1.7.7-x86_64.AppImage").unwrap(),
            ("obsidian".to_owned(), "Obsidian".to_owned())
        );
        assert_eq!(
            infer_version_from_filename("Obsidian-1.7.7-x86_64.AppImage"),
            Some("1.7.7".to_owned())
        );
        assert_eq!(
            infer_version_from_filename("mytool-linux-x86_64.tar.gz"),
            None
        );
        assert!(normalize_app_id("../evil").is_err());
        assert!(normalize_app_id("/etc/passwd").is_err());
        assert!(normalize_app_id("foo/bar").is_err());
        assert!(normalize_app_id("foo\\bar").is_err());
        assert!(normalize_app_id("..").is_err());
        assert!(normalize_app_id(".").is_err());
        assert!(normalize_app_id("---").is_err());
        assert_eq!(normalize_app_id("My App+").unwrap(), "my-app");
        assert_eq!(
            detect_local_app_kind(Path::new("Tool.APPIMAGE")),
            Some(LocalAppKind::AppImage)
        );
        assert_eq!(
            detect_local_app_kind(Path::new("tool.txz")),
            Some(LocalAppKind::Tarball)
        );
        assert_eq!(detect_local_app_kind(Path::new("tool.deb")), None);
        assert_eq!(
            infer_version_from_filename("app-v2.4.0.tgz"),
            Some("2.4.0".to_owned())
        );
    }

    #[test]
    fn validate_tar_listing_rejects_empty_and_bad_hardlinks() {
        assert!(validate_tar_listing("").is_err());
        assert!(
            validate_tar_listing("hrw-r--r-- 0/0 0 2025-01-01 00:00 a/b link to ../etc/passwd\n")
                .is_err()
        );
        assert_eq!(
            validate_tar_listing(
                "-rw-r--r-- 0/0 1 2025-01-01 00:00 first\n\
                 -rw-r--r-- 0/0 1 2025-01-01 00:00 second\n"
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn detect_tarball_executable_and_managed_symlink_ownership_checks() {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("app");
        fs::create_dir_all(app_dir.join("bin")).unwrap();
        let exec = app_dir.join("bin/demo");
        fs::write(&exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            detect_tarball_executable(&app_dir, "demo", None).unwrap(),
            exec
        );

        // Explicit --exec marks non-executable file as +x.
        let script = app_dir.join("run.sh");
        fs::write(&script, "#!/bin/sh\n").unwrap();
        assert_eq!(
            detect_tarball_executable(&app_dir, "demo", Some("run.sh")).unwrap(),
            script
        );
        assert!(detect_tarball_executable(&app_dir, "demo", Some("../bad")).is_err());
        assert!(detect_tarball_executable(&app_dir, "demo", Some("missing")).is_err());

        // Owned symlink can be replaced and removed; foreign file/symlink is untouched.
        let link = tmp.path().join("bin-link");
        create_managed_symlink(&exec, &link, &app_dir).unwrap();
        create_managed_symlink(&script, &link, &app_dir).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), script);
        remove_managed_symlink_if_owned(&link, &app_dir);
        assert!(!link.exists());

        let foreign = tmp.path().join("foreign");
        fs::write(&foreign, "keep").unwrap();
        std::os::unix::fs::symlink(&foreign, &link).unwrap();
        assert!(create_managed_symlink(&exec, &link, &app_dir).is_err());
        remove_managed_symlink_if_owned(&link, &app_dir);
        assert!(link.is_symlink());

        let regular = tmp.path().join("regular");
        fs::write(&regular, "keep").unwrap();
        assert!(create_managed_symlink(&exec, &regular, &app_dir).is_err());
    }

    #[test]
    fn validate_tar_listing_rejects_traversal_devices_and_escaping_symlinks() {
        assert_eq!(
            validate_tar_listing(
                "drwxr-xr-x 0/0 0 2025-01-01 00:00 demo-1.0/\n\
                 -rwxr-xr-x 0/0 100 2025-01-01 00:00 demo-1.0/bin/demo\n"
            )
            .unwrap(),
            Some("demo-1.0".to_owned())
        );
        assert!(validate_tar_listing("-rw-r--r-- 0/0 1 2025-01-01 00:00 ../escape\n").is_err());
        assert!(validate_tar_listing("-rw-r--r-- 0/0 1 2025-01-01 00:00 /etc/passwd\n").is_err());
        assert!(validate_tar_listing("crw-r--r-- 0/0 1,3 2025-01-01 00:00 dev/null\n").is_err());
        assert!(
            validate_tar_listing(
                "lrwxrwxrwx 0/0 0 2025-01-01 00:00 app/link -> ../../etc/passwd\n"
            )
            .is_err()
        );
        assert!(
            validate_tar_listing("lrwxrwxrwx 0/0 0 2025-01-01 00:00 app/link -> /etc/passwd\n")
                .is_err()
        );
        assert!(
            validate_tar_listing("lrwxrwxrwx 0/0 0 2025-01-01 00:00 app/bin/run -> ../lib/run\n")
                .is_ok()
        );
    }

    #[test]
    fn desktop_entry_strips_control_chars_and_escapes_percent() {
        let entry = format_desktop_entry(
            "Demo\nExec=evil",
            Path::new("/home/u/.local/share/rig/apps/demo/a%b.AppImage"),
            Some("1.0"),
            LocalAppKind::AppImage,
        );
        assert!(entry.contains("Name=DemoExec=evil\n"));
        assert!(entry.contains("Exec=\"/home/u/.local/share/rig/apps/demo/a%%b.AppImage\"\n"));
    }

    #[test]
    fn registry_round_trips_atomically() {
        let tmp = TempDir::new().unwrap();
        let mut reg = LocalAppsRegistry::default();
        reg.apps.push(LocalAppRecord {
            id: "demo".to_owned(),
            name: "Demo".to_owned(),
            kind: LocalAppKind::AppImage,
            version: Some("1.2.3".to_owned()),
            source_path: "/tmp/demo.AppImage".to_owned(),
            sha256: "a".repeat(64),
            install_path: "/tmp/apps/demo/demo.AppImage".to_owned(),
            exec_path: "/tmp/apps/demo/demo.AppImage".to_owned(),
            bin_link: None,
            desktop_file: None,
            installed_bytes: 1234,
            installed_at_secs: 1,
            updated_at_secs: None,
        });
        save_registry_atomic(tmp.path(), &reg).unwrap();
        let loaded = load_registry(tmp.path()).unwrap();
        assert_eq!(loaded.apps, reg.apps);
    }
}
