use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::backend::{BackendError, CachedCommandOutput};
use crate::cache::SourceStamp;

/// Parsed fields from `/etc/os-release`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsReleaseInfo {
    pub id: String,
    pub id_like: Vec<String>,
}

impl OsReleaseInfo {
    #[must_use]
    pub fn matches_family(&self, family: &str) -> bool {
        self.id.eq_ignore_ascii_case(family)
            || self
                .id_like
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(family))
    }
}

#[must_use]
pub fn read_os_release(path: &Path) -> OsReleaseInfo {
    let Ok(raw) = fs::read_to_string(path) else {
        return OsReleaseInfo::default();
    };
    parse_os_release(&raw)
}

#[must_use]
pub fn parse_os_release(raw: &str) -> OsReleaseInfo {
    let mut info = OsReleaseInfo::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("ID=") {
            info.id = val.trim().trim_matches('"').to_ascii_lowercase();
        } else if let Some(val) = trimmed.strip_prefix("ID_LIKE=") {
            info.id_like = val
                .trim()
                .trim_matches('"')
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect();
        }
    }
    info
}

pub(crate) use rig_exec::find_in_path;

#[must_use]
pub(crate) fn stat_source_stamp(path: &Path) -> Option<SourceStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(SourceStamp {
        path: path.to_string_lossy().into_owned(),
        size_bytes: meta.len(),
        mtime_secs: modified.as_secs().try_into().unwrap_or(i64::MAX),
        mtime_nanos: modified.subsec_nanos(),
        inode: meta.ino(),
    })
}

/// Reads the running Linux kernel release string (equivalent to `uname -r`) without spawning a process.
#[must_use]
pub fn running_kernel_release() -> Option<String> {
    let raw = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Checks whether a package name/version corresponds to the running kernel across Arch, Debian/Ubuntu, and Fedora.
#[must_use]
pub fn is_running_kernel_package(
    pkg_name: &str,
    installed_version: Option<&str>,
    kernel_release: Option<&str>,
) -> bool {
    let lower = pkg_name.to_ascii_lowercase();
    let Some(release) = kernel_release else {
        return false;
    };
    let rel_lower = release.to_ascii_lowercase();

    // Debian/Ubuntu: `linux-image-6.12.5-amd64`, `linux-image-generic`, etc.
    if lower == format!("linux-image-{rel_lower}") || lower == format!("linux-modules-{rel_lower}")
    {
        return true;
    }

    // Fedora: `kernel-core-6.12.5-200.fc41.x86_64`, `kernel-6.12.5-200.fc41`, etc.
    if (lower == "kernel" || lower == "kernel-core" || lower == "kernel-modules")
        && let Some(ver) = installed_version
    {
        let ver_lower = ver.to_ascii_lowercase();
        if rel_lower.starts_with(&ver_lower) || ver_lower.contains(&rel_lower) {
            return true;
        }
    }

    // Arch / CachyOS: `linux-cachyos` (running `7.3.9-1-cachyos`), `linux-lts`, `linux`.
    if let Some(flavor) = rel_lower.rsplit_once('-').map(|(_, f)| f) {
        if lower == format!("linux-{flavor}") && !flavor.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
        // Standard Arch kernel ends with `-arch1-1` etc.
        if flavor.starts_with("arch") && lower == "linux" {
            return true;
        }
    }

    if let Some(ver) = installed_version {
        let ver_prefix = ver.split('-').next().unwrap_or(ver).to_ascii_lowercase();
        let is_non_image_subpkg = lower.ends_with("-headers")
            || lower.ends_with("-docs")
            || lower.ends_with("-dbg")
            || lower.ends_with("-devel")
            || lower.ends_with("-api-headers");
        if !is_non_image_subpkg
            && !ver_prefix.is_empty()
            && rel_lower.starts_with(&ver_prefix)
            && (lower == "linux" || lower.starts_with("linux-") || lower.starts_with("kernel"))
        {
            return true;
        }
    }

    false
}

/// Returns `true` only when Linux routing tables are readable and show no active default route.
/// Returns `false` when online or when routing tables cannot be read (so online behavior stays unchanged).
#[must_use]
pub(crate) fn host_is_offline() -> bool {
    let v4 = fs::read_to_string("/proc/net/route").ok();
    let v6 = fs::read_to_string("/proc/net/ipv6_route").ok();
    if v4.is_none() && v6.is_none() {
        return false;
    }
    let has_v4 = v4.as_deref().is_some_and(has_active_ipv4_default_route);
    let has_v6 = v6.as_deref().is_some_and(has_active_ipv6_default_route);
    !has_v4 && !has_v6
}

fn is_iface_operstate_active(iface: &str) -> bool {
    let path = format!("/sys/class/net/{iface}/operstate");
    match fs::read_to_string(path) {
        Ok(state) => {
            let s = state.trim();
            !matches!(s, "down" | "dormant" | "notpresent")
        }
        Err(_) => true,
    }
}

fn has_active_ipv4_default_route(route_table: &str) -> bool {
    for line in route_table.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(iface) = cols.next() else { continue };
        let Some(dest) = cols.next() else { continue };
        let _gw = cols.next();
        let Some(flags_hex) = cols.next() else {
            continue;
        };
        let flags = u32::from_str_radix(flags_hex, 16).unwrap_or(0);
        // RTF_UP = 0x1
        if dest == "00000000" && (flags & 0x1) != 0 && is_iface_operstate_active(iface) {
            return true;
        }
    }
    false
}

fn has_active_ipv6_default_route(route_table: &str) -> bool {
    for line in route_table.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dest = cols[0];
        let prefix_len = cols[1];
        let flags = u32::from_str_radix(cols[8], 16).unwrap_or(0);
        let iface = cols[9];
        // Skip loopback and link-down entries.
        if dest == "00000000000000000000000000000000"
            && prefix_len == "00"
            && iface != "lo"
            && (flags & 0x1) != 0
            && is_iface_operstate_active(iface)
        {
            return true;
        }
    }
    false
}

/// Runs a non-interactive read-only subprocess with `LC_ALL=C`, `LANG=C`, `NO_COLOR=1`,
/// cooperative cancellation, and `kill_on_drop(true)`.
pub(crate) async fn run_capture(
    program: &Path,
    args: &[String],
    allowed_exit_codes: &[i32],
    cancel: &CancellationToken,
) -> Result<CachedCommandOutput, BackendError> {
    run_capture_inner(program, args, allowed_exit_codes, false, cancel).await
}

/// Runs an unprivileged helper subprocess with askpass/secret env vars scrubbed (`F-01` / `RT-18`).
pub(crate) async fn run_capture_scrubbed(
    program: &Path,
    args: &[String],
    allowed_exit_codes: &[i32],
    cancel: &CancellationToken,
) -> Result<CachedCommandOutput, BackendError> {
    run_capture_inner(program, args, allowed_exit_codes, true, cancel).await
}

async fn run_capture_inner(
    program: &Path,
    args: &[String],
    allowed_exit_codes: &[i32],
    scrub_askpass: bool,
    cancel: &CancellationToken,
) -> Result<CachedCommandOutput, BackendError> {
    if cancel.is_cancelled() {
        return Err(BackendError::Cancelled);
    }

    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("NO_COLOR", "1")
        .env_remove("RIG_SUDO_PASS")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS_REQUIRE")
        .env_remove("SUDO_PROMPT")
        .env_remove("ASKPASS")
        .env_remove("COLUMNS")
        .env_remove("LINES")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if scrub_askpass {
        cmd.env_remove("SUDO_ASKPASS").env_remove("SSH_ASKPASS");
    }

    // Retry briefly on Linux ETXTBSY (26) which can occur under parallel test threads when
    // another thread forks while a freshly written mock script descriptor is closing.
    let child = {
        let mut attempt = 0u32;
        loop {
            match cmd.spawn() {
                Ok(c) => break c,
                Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                    let delay_ms = 1u64 << attempt;
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                Err(err) => {
                    return Err(BackendError::Command(format!(
                        "failed to spawn {}: {err}",
                        program.display()
                    )));
                }
            }
        }
    };

    let output = tokio::select! {
        _ = cancel.cancelled() => return Err(BackendError::Cancelled),
        res = child.wait_with_output() => {
            res.map_err(|err| BackendError::Command(format!("{} failed: {err}", program.display())))?
        }
    };

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if !allowed_exit_codes.contains(&code) {
        return Err(BackendError::Command(format!(
            "{} {:?} exited with {code}: {}",
            program.display(),
            args,
            stderr.trim()
        )));
    }

    Ok(CachedCommandOutput {
        exit_code: code,
        stdout: Arc::new(stdout),
        stderr: Arc::new(stderr),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_and_kernel_matching_work_across_distros() {
        let cachy = parse_os_release("NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n");
        assert!(cachy.matches_family("arch"));
        assert!(!cachy.matches_family("debian"));

        let ubuntu = parse_os_release("ID=ubuntu\nID_LIKE=debian\n");
        assert!(ubuntu.matches_family("debian"));

        assert!(is_running_kernel_package(
            "linux-cachyos",
            Some("7.3.9-1"),
            Some("7.3.9-1-cachyos")
        ));
        assert!(!is_running_kernel_package(
            "linux-cachyos-headers",
            Some("7.3.9-1"),
            Some("7.3.9-1-cachyos")
        ));
        assert!(is_running_kernel_package(
            "linux-image-6.12.5-amd64",
            Some("6.12.5-1"),
            Some("6.12.5-amd64")
        ));
        assert!(is_running_kernel_package(
            "kernel-core",
            Some("6.12.5-200.fc41.x86_64"),
            Some("6.12.5-200.fc41.x86_64")
        ));
    }

    #[test]
    fn route_helpers_detect_empty_and_default_routes() {
        let empty_v4 =
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";
        assert!(!has_active_ipv4_default_route(empty_v4));
        let lo_v6 = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 00000001 00000000 00000000 00000001 lo\n";
        assert!(!has_active_ipv6_default_route(lo_v6));
    }
}
