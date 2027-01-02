use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rig_exec::find_in_path;
use serde_json::json;
use tempfile::Builder;

use crate::cli_style::{
    BOLD_GREEN, CYAN, DIM, Tone, eprintln_error, eprintln_note, fmt_cancelled, fmt_heading, fmt_kv,
    fmt_ok_line, fmt_prompt, fmt_status, paint, stderr_styled, stdout_styled,
};

const REPO_API_LATEST: &str = "https://api.github.com/repos/white-wolf-err/rig/releases/latest";
const RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/white-wolf-err/rig/releases/latest/download";

#[derive(Debug, Clone, Copy)]
pub struct SelfUpdateOpts {
    pub check_only: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// `true` for stable releases (ranks above prerelease of the same tuple).
    pub is_stable: bool,
    pub pre: String,
}

/// Parses `X.Y.Z` or `vX.Y.Z` (with optional `-prerelease`).
#[must_use]
pub(crate) fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let (core, pre) = match without_v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_v, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        is_stable: pre.is_none(),
        pre: pre.unwrap_or("").to_owned(),
    })
}

/// Returns `true` strictly when `candidate` is newer than `current`.
#[must_use]
pub(crate) fn is_newer_version(current: &str, candidate: &str) -> Option<bool> {
    let cur = parse_semver(current)?;
    let cand = parse_semver(candidate)?;
    Some(cand > cur)
}

/// Maps Rust `std::env::consts::ARCH` to the published static release asset name.
#[must_use]
pub(crate) fn asset_name_for_arch(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("rig"),
        "aarch64" => Some("rig-arm64"),
        _ => None,
    }
}

/// Extracts and validates the expected lowercase 64-hex SHA-256 digest for `asset_name`
/// from a standard `sha256sum` manifest (`<hex>  <name>` or `<hex> *<name>`).
#[must_use]
pub(crate) fn parse_sha256sums_for(manifest: &str, asset_name: &str) -> Option<String> {
    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = line.split_once([' ', '\t']) else {
            continue;
        };
        let file = rest.trim_start().trim_start_matches('*');
        let file_base = file.strip_prefix("./").unwrap_or(file);
        if file_base == asset_name
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn curl_fetch_text(url: &str, accept_json: bool) -> Result<String, String> {
    let curl = find_in_path("curl").ok_or_else(|| {
        "curl is required for 'rig self-update' but was not found in PATH.".to_owned()
    })?;
    let mut cmd = Command::new(curl);
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--max-time",
        "20",
    ]);
    if accept_json {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    cmd.arg(url)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null());
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            format!(
                "curl exited {} fetching {url}",
                out.status.code().unwrap_or(1)
            )
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn curl_download_file(url: &str, dest: &Path) -> Result<(), String> {
    let curl = find_in_path("curl").ok_or_else(|| {
        "curl is required for 'rig self-update' but was not found in PATH.".to_owned()
    })?;
    let out = Command::new(curl)
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "120",
            "--output",
        ])
        .arg(dest)
        .arg(url)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() {
            format!(
                "curl exited {} downloading {url}",
                out.status.code().unwrap_or(1)
            )
        } else {
            err
        });
    }
    Ok(())
}

fn compute_sha256(path: &Path) -> Result<String, String> {
    let bin = find_in_path("sha256sum")
        .ok_or_else(|| "sha256sum is required to verify release integrity.".to_owned())?;
    let out = Command::new(bin)
        .arg("--")
        .arg(path)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run sha256sum: {e}"))?;
    if !out.status.success() {
        return Err("sha256sum failed to hash downloaded binary".to_owned());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let digest = stdout
        .split_whitespace()
        .next()
        .ok_or_else(|| "sha256sum returned empty output".to_owned())?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("sha256sum returned an unexpected digest format".to_owned());
    }
    Ok(digest.to_ascii_lowercase())
}

fn verify_and_install_binary(
    staged_path: &Path,
    expected_sha256: &str,
    expected_tag: &str,
    target_path: &Path,
) -> Result<(), String> {
    let actual = compute_sha256(staged_path)?;
    if actual != expected_sha256.to_ascii_lowercase() {
        return Err(format!(
            "SHA-256 mismatch: expected {expected_sha256}, got {actual} — refusing to replace binary."
        ));
    }
    fs::set_permissions(staged_path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("failed to chmod staged binary: {e}"))?;
    let ver_out = Command::new(staged_path)
        .arg("--version")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("SUDO_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("downloaded binary failed to execute '--version': {e}"))?;
    if !ver_out.status.success() {
        return Err("downloaded binary exited non-zero on '--version'".to_owned());
    }
    let printed = String::from_utf8_lossy(&ver_out.stdout);
    let expected_ver = expected_tag.trim_start_matches('v');
    if !printed.contains(expected_ver) {
        return Err(format!(
            "downloaded binary reported '{}' instead of expected version '{expected_ver}'",
            printed.trim()
        ));
    }
    if let Ok(f) = File::open(staged_path) {
        let _ = f.sync_all();
    }
    fs::rename(staged_path, target_path).map_err(|e| {
        format!(
            "failed to atomically replace '{}': {e}",
            target_path.display()
        )
    })?;
    if let Some(parent) = target_path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn resolve_target_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot determine current rig executable path: {e}"))?;
    let meta =
        fs::symlink_metadata(&exe).map_err(|e| format!("cannot stat '{}': {e}", exe.display()))?;
    if meta.file_type().is_symlink() {
        return fs::canonicalize(&exe).map_err(|e| {
            format!(
                "refusing to replace symlink '{}' that could not be resolved: {e}",
                exe.display()
            )
        });
    }
    Ok(exe)
}

/// Runs opt-in manual `rig self-update [--check] [--dry-run] [--yes] [--json]`.
/// Never runs automatically, never escalates privileges, and verifies `SHA256SUMS` + `--version`
/// before atomically replacing the binary.
pub fn run_cli_self_update(opts: SelfUpdateOpts) -> color_eyre::Result<i32> {
    let current = env!("CARGO_PKG_VERSION");
    let arch = std::env::consts::ARCH;
    let Some(asset) = asset_name_for_arch(arch) else {
        let msg = format!(
            "No prebuilt static binary for architecture '{arch}'. Update via 'cargo install --git https://github.com/white-wolf-err/rig rig' or './install.sh'."
        );
        if opts.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema": 1,
                    "current_version": current,
                    "error": msg,
                }))?
            );
        } else {
            eprintln_error(&msg);
        }
        return Ok(1);
    };

    let target_exe = match resolve_target_exe() {
        Ok(p) => p,
        Err(msg) => {
            eprintln_error(&msg);
            return Ok(1);
        }
    };

    let release_json_raw = match curl_fetch_text(REPO_API_LATEST, true) {
        Ok(raw) => raw,
        Err(err) => {
            let msg = format!("Could not check latest release on GitHub: {err}");
            if opts.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema": 1,
                        "current_version": current,
                        "error": msg,
                    }))?
                );
            } else {
                eprintln_error(&msg);
            }
            return Ok(1);
        }
    };
    let parsed: serde_json::Value = match serde_json::from_str(&release_json_raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln_error(&format!("Invalid GitHub release JSON response: {e}"));
            return Ok(1);
        }
    };
    let Some(latest_tag) = parsed["tag_name"].as_str().filter(|s| !s.is_empty()) else {
        eprintln_error("GitHub release response did not contain a tag_name.");
        return Ok(1);
    };
    let update_available = is_newer_version(current, latest_tag).unwrap_or(false);

    let styled = stdout_styled();
    if opts.json && (opts.check_only || opts.dry_run || !update_available) {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": 1,
                "current_version": current,
                "latest_tag": latest_tag,
                "update_available": update_available,
                "asset": asset,
                "target_path": target_exe,
                "updated": false,
            }))?
        );
        return Ok(0);
    }

    println!("{}", fmt_heading("rig self-update", styled));
    println!(
        "{}",
        fmt_kv("  ", "current", 11, &paint(current, CYAN, styled), styled)
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "latest",
            11,
            &paint(latest_tag, BOLD_GREEN, styled),
            styled
        )
    );
    println!(
        "{}",
        fmt_kv("  ", "asset", 11, &paint(asset, DIM, styled), styled)
    );
    println!(
        "{}",
        fmt_kv(
            "  ",
            "target",
            11,
            &paint(&target_exe.display().to_string(), DIM, styled),
            styled
        )
    );

    if !update_available {
        println!(
            "\n{}",
            fmt_ok_line(&format!("rig {current} is already up to date."), styled)
        );
        return Ok(0);
    }

    if opts.check_only || opts.dry_run {
        println!(
            "\n{}",
            fmt_status(
                &format!(
                    "Update available: {current} -> {latest_tag} (run 'rig self-update' to install)."
                ),
                Tone::Warn,
                styled
            )
        );
        return Ok(0);
    }

    let parent_dir = target_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| color_eyre::eyre::eyre!("target binary has no parent directory"))?;

    // Check writability before downloading the binary (never silently invoke sudo).
    let stage_dir = match Builder::new().prefix(".rig-update.").tempdir_in(parent_dir) {
        Ok(d) => d,
        Err(err) => {
            eprintln_error(&format!(
                "Cannot write to '{}' ({err}). If rig was installed via a package manager or into a system directory, update it with that tool instead.",
                parent_dir.display()
            ));
            return Ok(1);
        }
    };

    if !opts.yes {
        if !io::stdin().is_terminal() {
            eprintln_note("Non-interactive stdin; pass --yes to apply the update.");
            return Ok(1);
        }
        eprint!(
            "\n{}",
            fmt_prompt(
                &format!(
                    "Update {} to {latest_tag} (SHA-256 verified)?",
                    target_exe.display()
                ),
                "[y/N]",
                stderr_styled()
            )
        );
        let _ = io::stderr().flush();
        let mut ans = String::new();
        io::stdin().lock().read_line(&mut ans)?;
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("{}", fmt_cancelled(styled));
            return Ok(10);
        }
    }

    let sums_url = format!("{RELEASE_DOWNLOAD_BASE}/SHA256SUMS");
    let sums_text = match curl_fetch_text(&sums_url, false) {
        Ok(t) => t,
        Err(err) => {
            eprintln_error(&format!("Failed to fetch SHA256SUMS: {err}"));
            return Ok(1);
        }
    };
    let Some(expected_sha) = parse_sha256sums_for(&sums_text, asset) else {
        eprintln_error(&format!(
            "SHA256SUMS did not contain a valid checksum entry for '{asset}'."
        ));
        return Ok(1);
    };

    let bin_url = format!("{RELEASE_DOWNLOAD_BASE}/{asset}");
    let staged_bin = stage_dir.path().join(asset);
    if let Err(err) = curl_download_file(&bin_url, &staged_bin) {
        eprintln_error(&format!("Failed to download '{asset}': {err}"));
        return Ok(1);
    }

    if let Err(err) = verify_and_install_binary(&staged_bin, &expected_sha, latest_tag, &target_exe)
    {
        eprintln_error(&err);
        return Ok(1);
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": 1,
                "current_version": current,
                "latest_tag": latest_tag,
                "update_available": true,
                "asset": asset,
                "target_path": target_exe,
                "sha256": expected_sha,
                "updated": true,
            }))?
        );
    } else {
        println!(
            "\n{}",
            fmt_ok_line(
                &format!("Updated rig: {current} -> {latest_tag} (SHA-256 verified)."),
                styled
            )
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn semver_parsing_and_comparison_handle_prefixes_and_prereleases() {
        assert_eq!(is_newer_version("1.1.0", "v1.1.0"), Some(false));
        assert_eq!(is_newer_version("1.1.0", "v1.2.0"), Some(true));
        assert_eq!(is_newer_version("1.2.0", "v1.1.9"), Some(false));
        assert_eq!(is_newer_version("1.1.0", "v2.0.0"), Some(true));
        assert_eq!(is_newer_version("1.2.0-rc.1", "v1.2.0"), Some(true));
        assert_eq!(is_newer_version("1.2.0", "v1.2.0-rc.1"), Some(false));
        assert_eq!(is_newer_version("1.1.0", "not-a-version"), None);
    }

    #[test]
    fn asset_name_for_arch_covers_supported_and_rejects_others() {
        assert_eq!(asset_name_for_arch("x86_64"), Some("rig"));
        assert_eq!(asset_name_for_arch("aarch64"), Some("rig-arm64"));
        assert_eq!(asset_name_for_arch("riscv64"), None);
    }

    #[test]
    fn parse_sha256sums_for_matches_exact_asset_and_rejects_bad_hex() {
        let manifest = "\
4162496642ed75c3a0e8f3b6325f543f7dd59e47a3d05dcf1acdbd9fdf9b31e9  rig
2257925F34A5DD7D9B2EF6F685723AE255C0FCA0454576639FAC2C479FEB1225 *./rig-arm64
badhash  rig
";
        assert_eq!(
            parse_sha256sums_for(manifest, "rig").as_deref(),
            Some("4162496642ed75c3a0e8f3b6325f543f7dd59e47a3d05dcf1acdbd9fdf9b31e9")
        );
        assert_eq!(
            parse_sha256sums_for(manifest, "rig-arm64").as_deref(),
            Some("2257925f34a5dd7d9b2ef6f685723ae255c0fca0454576639fac2c479feb1225")
        );
        assert_eq!(parse_sha256sums_for(manifest, "missing"), None);
        assert_eq!(
            parse_sha256sums_for("# comment\nnot-two-cols\n", "rig"),
            None
        );
        assert_eq!(
            parse_sha256sums_for(
                "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz  rig\n",
                "rig"
            ),
            None
        );
    }

    #[test]
    fn verify_and_install_binary_rejects_mismatch_and_swaps_valid_script() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("rig");
        fs::write(&target, "old-binary").unwrap();

        let staged = dir.path().join("staged");
        fs::write(&staged, "#!/bin/sh\necho 'rig 9.9.9'\n").unwrap();

        let bad = verify_and_install_binary(
            &staged,
            "0000000000000000000000000000000000000000000000000000000000000000",
            "v9.9.9",
            &target,
        );
        assert!(bad.is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "old-binary");

        let real_hash = compute_sha256(&staged).unwrap();
        let wrong_ver = verify_and_install_binary(&staged, &real_hash, "v8.8.8", &target);
        assert!(wrong_ver.is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "old-binary");

        verify_and_install_binary(&staged, &real_hash, "v9.9.9", &target).unwrap();
        assert!(fs::read_to_string(&target).unwrap().contains("9.9.9"));
        // Missing staged binary returns an error cleanly.
        assert!(
            verify_and_install_binary(
                &dir.path().join("nonexistent"),
                &real_hash,
                "v9.9.9",
                &target
            )
            .is_err()
        );
    }

    #[test]
    fn semver_and_sha256_edge_cases() {
        assert_eq!(
            parse_semver("  v0.0.0  "),
            Some(SemVer {
                major: 0,
                minor: 0,
                patch: 0,
                is_stable: true,
                pre: String::new()
            })
        );
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(parse_semver("1.a.3"), None);
        assert_eq!(
            is_newer_version("1.2.0-alpha.1", "1.2.0-beta.1"),
            Some(true)
        );
        assert_eq!(
            is_newer_version("1.2.0-beta.1", "1.2.0-alpha.1"),
            Some(false)
        );
        assert_eq!(is_newer_version("1.2.0", "1.2.0"), Some(false));
        assert_eq!(parse_sha256sums_for("", "rig"), None);
        assert_eq!(parse_sha256sums_for("abcd  rig\n", "rig"), None);
        assert_eq!(
            parse_sha256sums_for(&format!("{}  rig-other\n", "a".repeat(64)), "rig"),
            None
        );
    }
}
