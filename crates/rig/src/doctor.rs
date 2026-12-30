use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::cli::CompletionShell;
use crate::multi_source::completion_script;

/// Human-friendly relative age string (`"just now"`, `"45s ago"`, `"12m ago"`, `"3h ago"`, `"2d ago"`).
#[must_use]
pub(crate) fn format_age(age_secs: u64) -> String {
    if age_secs < 5 {
        "just now".to_owned()
    } else if age_secs < 60 {
        format!("{age_secs}s ago")
    } else if age_secs < 3_600 {
        format!("{}m ago", age_secs / 60)
    } else if age_secs < 86_400 {
        format!("{}h ago", age_secs / 3_600)
    } else {
        let days = age_secs / 86_400;
        let hours = (age_secs % 86_400) / 3_600;
        if hours == 0 {
            format!("{days}d ago")
        } else {
            format!("{days}d {hours}h ago")
        }
    }
}

/// Computes elapsed seconds between a file's mtime and `now`.
#[must_use]
pub(crate) fn file_age_secs(path: &Path, now: SystemTime) -> Option<u64> {
    let mtime = fs::metadata(path).ok()?.modified().ok()?;
    now.duration_since(mtime).ok().map(|d| d.as_secs())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionStatus {
    Ok,
    OutdatedV1,
    Drifted,
    MissingHeader,
    NotInstalled,
}

impl CompletionStatus {
    #[must_use]
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::OutdatedV1 => "outdated (v1)",
            Self::Drifted => "outdated",
            Self::MissingHeader => "invalid (missing #compdef rig)",
            Self::NotInstalled => "not installed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CompletionDiagnostic {
    pub shell: &'static str,
    pub status: CompletionStatus,
    pub active_path: Option<PathBuf>,
    pub found_paths: Vec<PathBuf>,
    pub shadowed: bool,
    pub stale_compdump: Option<PathBuf>,
    pub hint: Option<String>,
}

/// Pure classifier comparing an installed completion file against the binary's current output.
#[must_use]
pub(crate) fn classify_completion_content(
    shell: CompletionShell,
    content: &str,
    expected: &str,
) -> CompletionStatus {
    if shell == CompletionShell::Zsh {
        let first_line = content.lines().next().unwrap_or("").trim();
        if first_line != "#compdef rig" {
            return CompletionStatus::MissingHeader;
        }
    }
    if content == expected {
        return CompletionStatus::Ok;
    }
    if !content.contains("rig __complete") {
        return CompletionStatus::OutdatedV1;
    }
    CompletionStatus::Drifted
}

/// Candidate completion locations in typical lookup order (user path first).
#[must_use]
pub(crate) fn completion_candidate_paths(
    shell: CompletionShell,
    home: Option<&Path>,
    data_home: Option<&Path>,
    config_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    match shell {
        CompletionShell::Zsh => {
            if let Some(d) = data_home {
                paths.push(d.join("zsh/site-functions/_rig"));
            }
            if let Some(h) = home {
                paths.push(h.join(".zsh/completions/_rig"));
                paths.push(h.join(".zfunc/_rig"));
            }
            paths.push(PathBuf::from("/usr/local/share/zsh/site-functions/_rig"));
            paths.push(PathBuf::from("/usr/share/zsh/site-functions/_rig"));
        }
        CompletionShell::Bash => {
            if let Some(d) = data_home {
                paths.push(d.join("bash-completion/completions/rig"));
            }
            paths.push(PathBuf::from(
                "/usr/local/share/bash-completion/completions/rig",
            ));
            paths.push(PathBuf::from("/usr/share/bash-completion/completions/rig"));
        }
        CompletionShell::Fish => {
            if let Some(d) = data_home {
                paths.push(d.join("fish/vendor_completions.d/rig.fish"));
            }
            if let Some(c) = config_home {
                paths.push(c.join("fish/completions/rig.fish"));
            }
            paths.push(PathBuf::from(
                "/usr/local/share/fish/vendor_completions.d/rig.fish",
            ));
            paths.push(PathBuf::from(
                "/usr/share/fish/vendor_completions.d/rig.fish",
            ));
        }
    }
    paths
}

pub(crate) fn find_stale_zsh_compdump_for_file(comp_path: &Path) -> Option<PathBuf> {
    let comp_mtime = fs::metadata(comp_path).ok()?.modified().ok()?;
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let cache_home = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".cache")));
    let zdotdir = std::env::var_os("ZDOTDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    find_stale_zsh_compdump(
        comp_mtime,
        home.as_deref(),
        cache_home.as_deref(),
        zdotdir.as_deref(),
    )
}

fn find_stale_zsh_compdump(
    comp_mtime: SystemTime,
    home: Option<&Path>,
    cache_home: Option<&Path>,
    zdotdir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(c) = cache_home {
        let zsh_cache = c.join("zsh");
        if let Ok(rd) = fs::read_dir(&zsh_cache) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                if let Some(s) = name.to_str()
                    && s.starts_with("zcompdump")
                    && !s.ends_with(".zwc")
                {
                    candidates.push(entry.path());
                }
            }
        }
    }
    let dot_dir = zdotdir.or(home);
    if let Some(dir) = dot_dir
        && let Ok(rd) = fs::read_dir(dir)
    {
        for entry in rd.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with(".zcompdump")
                && !s.ends_with(".zwc")
            {
                candidates.push(entry.path());
            }
        }
    }
    for path in candidates {
        if let Ok(meta) = fs::metadata(&path)
            && meta.is_file()
            && let Ok(dump_mtime) = meta.modified()
            && dump_mtime < comp_mtime
        {
            return Some(path);
        }
    }
    None
}

#[derive(Debug, Default)]
pub(crate) struct CompletionSearchPaths<'a> {
    pub home: Option<&'a Path>,
    pub data_home: Option<&'a Path>,
    pub config_home: Option<&'a Path>,
    pub cache_home: Option<&'a Path>,
    pub zdotdir: Option<&'a Path>,
    pub extra_roots: Option<&'a [PathBuf]>,
}

/// Checks shell completions for drift, missing `#compdef rig`, shadowing copies, and stale zsh compdump.
#[must_use]
pub(crate) fn diagnose_completions_in(
    is_arch: bool,
    has_flatpak: bool,
    paths: &CompletionSearchPaths<'_>,
) -> Vec<CompletionDiagnostic> {
    let shells = [
        (CompletionShell::Zsh, "zsh"),
        (CompletionShell::Bash, "bash"),
        (CompletionShell::Fish, "fish"),
    ];
    let mut out = Vec::with_capacity(shells.len());
    for (shell, name) in shells {
        let candidates = match paths.extra_roots {
            Some(list) => {
                // Used by unit tests to inject isolated candidate paths.
                let suffix = match shell {
                    CompletionShell::Zsh => "_rig",
                    CompletionShell::Bash => "rig",
                    CompletionShell::Fish => "rig.fish",
                };
                list.iter().map(|dir| dir.join(suffix)).collect()
            }
            None => {
                completion_candidate_paths(shell, paths.home, paths.data_home, paths.config_home)
            }
        };
        let found_paths: Vec<PathBuf> = candidates.into_iter().filter(|p| p.is_file()).collect();
        let expected = completion_script(shell, is_arch, has_flatpak);

        if found_paths.is_empty() {
            out.push(CompletionDiagnostic {
                shell: name,
                status: CompletionStatus::NotInstalled,
                active_path: None,
                found_paths,
                shadowed: false,
                stale_compdump: None,
                hint: None,
            });
            continue;
        }

        let active = found_paths[0].clone();
        let shadowed = found_paths.len() > 1;
        let status = match fs::read_to_string(&active) {
            Ok(content) => classify_completion_content(shell, &content, &expected),
            Err(_) => CompletionStatus::Drifted,
        };
        let stale_compdump = if shell == CompletionShell::Zsh {
            fs::metadata(&active)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mt| {
                    find_stale_zsh_compdump(mt, paths.home, paths.cache_home, paths.zdotdir)
                })
        } else {
            None
        };

        let mut hints = Vec::new();
        match status {
            CompletionStatus::MissingHeader => hints.push(
                "regenerate with 'rig setup' (file is missing required '#compdef rig' header)"
                    .to_owned(),
            ),
            CompletionStatus::OutdatedV1 | CompletionStatus::Drifted => hints.push(
                "regenerate with 'rig setup' (or 'rig completions <shell>') to match this binary"
                    .to_owned(),
            ),
            CompletionStatus::Ok | CompletionStatus::NotInstalled => {}
        }
        if shadowed {
            hints.push(
                "multiple completion files found; remove stale duplicates so one copy wins"
                    .to_owned(),
            );
        }
        if let Some(ref dump) = stale_compdump {
            hints.push(format!(
                "zsh compdump '{}' is older than _rig; run 'rm -f \"{}\" && exec zsh' to rebuild it",
                dump.display(),
                dump.display()
            ));
        }
        let hint = (!hints.is_empty()).then(|| hints.join("; "));

        out.push(CompletionDiagnostic {
            shell: name,
            status,
            active_path: Some(active),
            found_paths,
            shadowed,
            stale_compdump,
            hint,
        });
    }
    out
}

#[must_use]
pub(crate) fn diagnose_completions(is_arch: bool, has_flatpak: bool) -> Vec<CompletionDiagnostic> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let cache_home = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".cache")));
    let zdotdir = std::env::var_os("ZDOTDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    diagnose_completions_in(
        is_arch,
        has_flatpak,
        &CompletionSearchPaths {
            home: home.as_deref(),
            data_home: data_home.as_deref(),
            config_home: config_home.as_deref(),
            cache_home: cache_home.as_deref(),
            zdotdir: zdotdir.as_deref(),
            extra_roots: None,
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NetworkState {
    RouteUp,
    Offline,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct NetworkDiagnostic {
    pub state: NetworkState,
    pub interface: Option<String>,
    pub detail: String,
}

/// Parses `/proc/net/route` looking for an IPv4 default route (`Destination == 00000000`)
/// on a non-loopback interface.
#[must_use]
pub(crate) fn parse_ipv4_default_route(content: &str) -> Option<String> {
    for line in content.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let iface = cols.next()?;
        let dest = cols.next()?;
        let _gw = cols.next();
        let flags_hex = cols.next()?;
        if iface == "lo" || dest != "00000000" {
            continue;
        }
        // RTF_UP = 0x1, RTF_GATEWAY = 0x2 (require RTF_UP; allow direct TUN/PPP default routes).
        if let Ok(flags) = u32::from_str_radix(flags_hex, 16)
            && (flags & 0x1) != 0
        {
            return Some(iface.to_owned());
        }
    }
    None
}

/// Parses `/proc/net/ipv6_route` looking for an IPv6 default route (`dest == ::/0`)
/// on a non-loopback interface.
#[must_use]
pub(crate) fn parse_ipv6_default_route(content: &str) -> Option<String> {
    const ZERO_V6: &str = "00000000000000000000000000000000";
    for line in content.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dest = cols[0];
        let dest_prefix = cols[1];
        let flags_hex = cols[8];
        let iface = cols[9];
        if iface == "lo" || dest != ZERO_V6 || dest_prefix != "00" {
            continue;
        }
        if let Ok(flags) = u32::from_str_radix(flags_hex, 16)
            && (flags & 0x1) != 0
        {
            return Some(iface.to_owned());
        }
    }
    None
}

fn is_iface_active(iface: &str) -> bool {
    let path = Path::new("/sys/class/net").join(iface).join("operstate");
    match fs::read_to_string(path) {
        Ok(raw) => {
            let st = raw.trim();
            // TUN/WireGuard/bridge interfaces often report "unknown" when active.
            st == "up" || st == "unknown"
        }
        Err(_) => true,
    }
}

/// Fast local-only connectivity probe using kernel routing tables (zero DNS, zero HTTP traffic).
#[must_use]
pub(crate) fn probe_network_status() -> NetworkDiagnostic {
    let v4 = fs::read_to_string("/proc/net/route").ok();
    let v6 = fs::read_to_string("/proc/net/ipv6_route").ok();
    if v4.is_none() && v6.is_none() {
        return NetworkDiagnostic {
            state: NetworkState::Unknown,
            interface: None,
            detail: "unknown (routing table unreadable)".to_owned(),
        };
    }

    let iface = v4
        .as_deref()
        .and_then(parse_ipv4_default_route)
        .filter(|i| is_iface_active(i))
        .or_else(|| {
            v6.as_deref()
                .and_then(parse_ipv6_default_route)
                .filter(|i| is_iface_active(i))
        });

    match iface {
        Some(name) => NetworkDiagnostic {
            state: NetworkState::RouteUp,
            interface: Some(name.clone()),
            detail: format!("default route up (via {name}; mirrors not probed)"),
        },
        None => NetworkDiagnostic {
            state: NetworkState::Offline,
            interface: None,
            detail: "no active default route (cached catalogs only)".to_owned(),
        },
    }
}

/// Parses an explicit `Defaults ... timestamp_timeout=<val>` from sudoers text (when readable).
#[must_use]
pub(crate) fn parse_sudo_timestamp_timeout(sudoers_text: &str) -> Option<String> {
    for line in sudoers_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || !trimmed.starts_with("Defaults") {
            continue;
        }
        // Strip inline comments.
        let body = trimmed.split('#').next().unwrap_or("");
        for token in body.split([',', ' ', '\t']) {
            if let Some(val) = token.strip_prefix("timestamp_timeout=") {
                let clean = val.trim();
                if !clean.is_empty() {
                    return Some(clean.to_owned());
                }
            }
        }
    }
    None
}

/// Builds an honest, password-free note about privilege-escalation timestamp behavior.
#[must_use]
pub(crate) fn sudo_timestamp_note(
    escalator: Option<rig_exec::EscalatorKind>,
    cached: bool,
) -> Option<String> {
    match escalator {
        Some(rig_exec::EscalatorKind::Sudo) => {
            let mut found = None;
            if let Ok(raw) = fs::read_to_string("/etc/sudoers") {
                found = parse_sudo_timestamp_timeout(&raw);
            }
            if found.is_none()
                && let Ok(rd) = fs::read_dir("/etc/sudoers.d")
            {
                for entry in rd.flatten() {
                    if let Ok(raw) = fs::read_to_string(entry.path())
                        && let Some(val) = parse_sudo_timestamp_timeout(&raw)
                    {
                        found = Some(val);
                    }
                }
            }
            if let Some(val) = found {
                Some(format!(
                    "sudo timestamp_timeout={val} (from readable sudoers)"
                ))
            } else if !cached {
                Some(
                    "default sudo cache expires after ~5 min; long builds may re-prompt (sudoers not readable)"
                        .to_owned(),
                )
            } else {
                Some(
                    "credentials cached; default sudo timeout is ~5 min (sudoers not readable)"
                        .to_owned(),
                )
            }
        }
        Some(rig_exec::EscalatorKind::Doas) => {
            Some("doas uses its own persist timer (does not share sudo credentials)".to_owned())
        }
        Some(rig_exec::EscalatorKind::DirectRoot) => {
            Some("running as root (no privilege prompt required)".to_owned())
        }
        None => {
            Some("neither sudo nor doas found in PATH; install one for root mutations".to_owned())
        }
    }
}

/// Returns whether `pid` currently has a `/proc/<pid>` entry (read-only, zero signals).
#[must_use]
pub(crate) fn is_pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Computes cache staleness threshold in seconds (24h for remote AUR/Flatpak catalogs).
pub(crate) const REMOTE_CACHE_WARN_SECS: u64 = 24 * 3_600;

#[must_use]
pub(crate) fn current_time() -> SystemTime {
    SystemTime::now()
}

#[must_use]
pub(crate) fn age_from_unix_secs(timestamp_secs: u64) -> Option<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    now.checked_sub(timestamp_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn format_age_produces_concise_units() {
        assert_eq!(format_age(0), "just now");
        assert_eq!(format_age(4), "just now");
        assert_eq!(format_age(42), "42s ago");
        assert_eq!(format_age(125), "2m ago");
        assert_eq!(format_age(7_200), "2h ago");
        assert_eq!(format_age(86_400), "1d ago");
        assert_eq!(format_age(90_000), "1d 1h ago");
    }

    #[test]
    fn completion_classifier_catches_missing_header_v1_drift_and_ok() {
        let expected = completion_script(CompletionShell::Zsh, true, true);
        assert_eq!(
            classify_completion_content(CompletionShell::Zsh, &expected, &expected),
            CompletionStatus::Ok
        );
        assert_eq!(
            classify_completion_content(CompletionShell::Zsh, "# broken\n_rig() {}\n", &expected),
            CompletionStatus::MissingHeader
        );
        assert_eq!(
            classify_completion_content(
                CompletionShell::Zsh,
                "#compdef rig\n_rig() { _files; }\n",
                &expected
            ),
            CompletionStatus::OutdatedV1
        );
        assert_eq!(
            classify_completion_content(
                CompletionShell::Zsh,
                "#compdef rig\ncommand rig __complete -- old\n",
                &expected
            ),
            CompletionStatus::Drifted
        );
    }

    #[test]
    fn diagnose_completions_detects_shadowing_and_stale_compdump() {
        let dir1 = TempDir::new().unwrap();
        let dir2 = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let zsh_cache = cache.path().join("zsh");
        fs::create_dir_all(&zsh_cache).unwrap();

        let dump = zsh_cache.join("zcompdump-5.9.3");
        fs::write(&dump, "old dump").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        let expected = completion_script(CompletionShell::Zsh, true, true);
        fs::write(dir1.path().join("_rig"), &expected).unwrap();
        fs::write(dir2.path().join("_rig"), "#compdef rig\nold\n").unwrap();

        let roots = [dir1.path().to_path_buf(), dir2.path().to_path_buf()];
        let diags = diagnose_completions_in(
            true,
            true,
            &CompletionSearchPaths {
                cache_home: Some(cache.path()),
                extra_roots: Some(&roots),
                ..CompletionSearchPaths::default()
            },
        );
        let zsh = diags.iter().find(|d| d.shell == "zsh").unwrap();
        assert_eq!(zsh.status, CompletionStatus::Ok);
        assert!(zsh.shadowed);
        assert_eq!(zsh.found_paths.len(), 2);
        assert_eq!(zsh.stale_compdump.as_deref(), Some(dump.as_path()));
        let hint = zsh.hint.as_deref().unwrap();
        assert!(hint.contains("multiple completion files"));
        assert!(hint.contains("zcompdump"));

        let bash = diags.iter().find(|d| d.shell == "bash").unwrap();
        assert_eq!(bash.status, CompletionStatus::NotInstalled);
    }

    #[test]
    fn route_parsers_distinguish_online_and_offline() {
        let v4_up = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
lo\t00000000\t00000000\t0003\t0\t0\t0\t00000000\t0\t0\t0
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
";
        assert_eq!(parse_ipv4_default_route(v4_up).as_deref(), Some("wlan0"));

        let v4_offline = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
        assert_eq!(parse_ipv4_default_route(v4_offline), None);

        let v6_up = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth0\n";
        assert_eq!(parse_ipv6_default_route(v6_up).as_deref(), Some("eth0"));

        let v6_lo = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000001 00000000 00000001 lo\n";
        assert_eq!(parse_ipv6_default_route(v6_lo), None);
    }

    #[test]
    fn parse_sudo_timestamp_timeout_reads_defaults_and_ignores_comments() {
        let raw = "\
# Defaults timestamp_timeout=99
Defaults env_reset, timestamp_timeout=15
";
        assert_eq!(parse_sudo_timestamp_timeout(raw).as_deref(), Some("15"));
        assert_eq!(parse_sudo_timestamp_timeout("Defaults env_reset\n"), None);
    }
}
