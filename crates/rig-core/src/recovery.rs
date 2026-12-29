use crate::identity::BackendId;

pub const PACMAN_STALE_MIRROR_HINT: &str = "hint: your local sync DB or mirror may be stale (do not run partial upgrades). Run 'rig update' (full -Syu) or refresh your mirrorlist, then retry.";

/// Detects the target [`BackendId`] from a command executable or label string.
#[must_use]
pub fn detect_backend_from_command(cmd_label: &str) -> Option<BackendId> {
    let token = cmd_label.split_whitespace().next().unwrap_or(cmd_label);
    let base = token
        .rsplit('/')
        .next()
        .unwrap_or(token)
        .to_ascii_lowercase();
    match base.as_str() {
        "pacman" => Some(BackendId::Arch),
        "paru" | "yay" => Some(BackendId::Aur),
        "apt" | "apt-get" | "apt-cache" | "dpkg" => Some(BackendId::Apt),
        "dnf" | "dnf4" | "dnf5" | "rpm" => Some(BackendId::Dnf),
        "zypper" => Some(BackendId::Zypper),
        "apk" => Some(BackendId::Apk),
        "flatpak" => Some(BackendId::Flatpak),
        "snap" => Some(BackendId::Snap),
        _ => None,
    }
}

/// Returns `true` when terminal output indicates a package-manager database lock error.
#[must_use]
pub fn is_lock_error(tail_lines: &[String]) -> bool {
    tail_lines.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("db.lck")
            || lower.contains("unable to lock database")
            || lower.contains("unable to lock")
            || lower.contains("could not get lock")
            || lower.contains("dpkg/lock")
            || lower.contains("unable to acquire the dpkg")
            || lower.contains("waiting for cache lock")
            || lower.contains("rpmtransaction.lock")
            || lower.contains("waiting for process with pid")
            || lower.contains("failed to acquire lock")
            || lower.contains("system management is locked")
            || lower.contains("zypp.pid")
            || lower.contains("is locked by the application with pid")
            || lower.contains("apk.lock")
            || lower.contains("locked by another process")
    })
}

/// Maps backend command failure output to a plain-English, safe, actionable recovery hint.
///
/// Safety invariants:
/// - Never suggests partial upgrades (`pacman -Sy <pkg>`).
/// - Never suggests deleting lockfiles (`db.lck`, `lock-frontend`, `rpmtransaction.lock`, `zypp.pid`, `apk.lock`).
/// - Never suggests disabling GPG/TLS verification (`--nogpgcheck`).
#[must_use]
pub fn recovery_hint(backend: BackendId, tail_lines: &[String]) -> Option<&'static str> {
    if tail_lines.is_empty() {
        return None;
    }
    let lower_lines: Vec<String> = tail_lines.iter().map(|l| l.to_ascii_lowercase()).collect();
    let has = |needle: &str| lower_lines.iter().any(|l| l.contains(needle));

    match backend {
        BackendId::Arch => arch_recovery_hint(&has),
        BackendId::Aur => aur_recovery_hint(&has),
        BackendId::Apt => apt_recovery_hint(&has),
        BackendId::Dnf => dnf_recovery_hint(&has),
        BackendId::Zypper => zypper_recovery_hint(&has),
        BackendId::Apk => apk_recovery_hint(&has),
        BackendId::Flatpak => flatpak_recovery_hint(&has),
        BackendId::Snap => snap_recovery_hint(&has),
    }
}

fn arch_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("unable to lock database") || has("db.lck") {
        return Some(
            "hint: another package manager process may be running (check 'ps -C pacman,paru,yay' and /var/lib/pacman/db.lck). Wait for it to exit, then retry.",
        );
    }
    if has("failed to retrieve some files")
        || (has("failed retrieving file") && (has("returned error: 404") || has("error: 404")))
    {
        return Some(PACMAN_STALE_MIRROR_HINT);
    }
    if has("invalid or corrupted package (pgp signature)")
        || has("marginal trust")
        || has("unknown trust")
    {
        return Some(
            "hint: package signature verification failed. Check the system clock and run 'sudo pacman-key --populate' (or 'rig update' for keyring updates), then retry.",
        );
    }
    if has("exists in filesystem") {
        return Some(
            "hint: file conflict detected. Check which package owns the path with 'rig owns <path>' before retrying.",
        );
    }
    if has("could not resolve host")
        || (has("failed retrieving file")
            && (has("timed out") || has("could not connect") || has("connection reset")))
    {
        return Some(
            "hint: could not reach the Arch mirror. Check your network connection or mirrorlist, then retry.",
        );
    }
    None
}

fn aur_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if let Some(hint) = arch_recovery_hint(has) {
        return Some(hint);
    }
    if has("did not pass the validity check") || has("checksum") {
        return Some(
            "hint: AUR source checksum mismatch. Review the PKGBUILD carefully before rebuilding or wait for the maintainer to update checksums.",
        );
    }
    if has("could not resolve host")
        || has("unable to access")
        || has("connection reset")
        || has("timed out")
    {
        return Some(
            "hint: could not reach the AUR or upstream source. Check your internet connection, then retry.",
        );
    }
    None
}

fn apt_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("dpkg was interrupted") || has("dpkg --configure -a") || has("needs to be reinstalled") {
        return Some(
            "hint: a previous dpkg run was interrupted. Run 'sudo dpkg --configure -a', then retry.",
        );
    }
    if has("could not get lock")
        || has("dpkg/lock")
        || has("unable to acquire the dpkg")
        || has("waiting for cache lock")
    {
        return Some(
            "hint: another apt/dpkg process holds the lock. Check 'ps -C apt,apt-get,dpkg' and wait for it to finish, then retry.",
        );
    }
    if has("unmet dependencies") || has("apt --fix-broken") {
        return Some(
            "hint: broken or unmet dependencies detected. Run 'sudo apt-get -f install' to repair them, then retry.",
        );
    }
    if has("unable to locate package") || (has("failed to fetch") && has("404")) {
        return Some(
            "hint: your APT package index may be stale. Run 'sudo apt-get update', then retry.",
        );
    }
    if has("could not resolve")
        || has("temporary failure resolving")
        || has("failed to fetch")
        || has("network is unreachable")
    {
        return Some(
            "hint: could not reach APT repositories. Check your network connection, then retry.",
        );
    }
    None
}

fn dnf_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("rpmtransaction.lock")
        || has("waiting for process with pid")
        || has("failed to acquire lock")
    {
        return Some(
            "hint: another dnf/rpm process holds the transaction lock. Check 'ps -C dnf,dnf5,rpm' and wait for it to finish, then retry.",
        );
    }
    if has("gpg check failed") || has("public key for") {
        return Some(
            "hint: RPM GPG verification failed. Verify repository keys and retry rather than disabling signature checks.",
        );
    }
    if has("no more mirrors to try")
        || has("cannot download repomd.xml")
        || has("no match for argument")
        || (has("metadata") && has("expired"))
        || (has("status code: 404") && has("repodata"))
    {
        return Some(
            "hint: DNF repository metadata may be stale or missing. Run 'sudo dnf makecache --refresh' (or 'dnf5 makecache --refresh'), then retry.",
        );
    }
    if has("could not resolve host")
        || has("curl error (6)")
        || has("curl error (7)")
        || has("download failed")
        || has("network is unreachable")
    {
        return Some(
            "hint: could not reach DNF mirrors. Check your internet connection or proxy settings, then retry.",
        );
    }
    None
}

fn zypper_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("system management is locked")
        || has("zypp.pid")
        || has("is locked by the application with pid")
    {
        return Some(
            "hint: libzypp is locked by another process (e.g. PackageKit or YaST). Wait for it to exit (check 'ps -C zypper,packagekitd'), then retry.",
        );
    }
    if has("digest verification failed") || has("signature verification failed") {
        return Some(
            "hint: package signature or digest verification failed. Run 'sudo zypper refresh' and check repository keys before retrying.",
        );
    }
    if has("valid metadata not found")
        || (has("repository") && has("outdated"))
        || has("have not been refreshed")
        || has("error building the cache")
        || has("not found in the repository")
    {
        return Some(
            "hint: repository metadata may be stale or missing. Run 'sudo zypper refresh', then retry.",
        );
    }
    if has("curl error (6)")
        || has("connection failed")
        || has("failed to retrieve new repository metadata")
        || has("network is unreachable")
    {
        return Some(
            "hint: could not reach openSUSE/SUSE repositories. Check your network connection, then retry.",
        );
    }
    None
}

fn apk_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("unable to lock database") || has("apk.lock") {
        return Some(
            "hint: another apk process holds the database lock. Wait for it to finish, then retry.",
        );
    }
    if has("untrusted signature") || has("bad signature") {
        return Some(
            "hint: APK signature verification failed. Check the system clock and '/etc/apk/keys', then run 'sudo apk update'.",
        );
    }
    if has("no such package")
        || has("unsatisfiable constraints")
        || has("unable to select packages")
        || has("stale/unavailable repositories")
    {
        return Some(
            "hint: your APK package index may be stale or missing. Run 'sudo apk update', then retry.",
        );
    }
    if has("dns: transient error")
        || has("network is unreachable")
        || has("temporary error")
        || has("permission denied")
    {
        return Some(
            "hint: could not reach Alpine APK mirrors or read the index. Check your network connection and permissions, then retry.",
        );
    }
    None
}

fn flatpak_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("no remote refs") || has("no remotes") || (has("remote") && has("not found")) {
        return Some(
            "hint: Flatpak remote is missing or not configured. Check 'flatpak remotes' (or run 'rig setup' to add flathub for your user).",
        );
    }
    if has("polkit")
        || has("not authorized")
        || has("permission denied")
        || has("authentication failed")
        || has("requires authentication")
    {
        return Some(
            "hint: permission denied for system-wide Flatpak change. Retry with a graphical polkit agent running, or use '--user' scope.",
        );
    }
    if has("could not resolve host")
        || has("temporary failure in name resolution")
        || has("network is unreachable")
        || has("timed out")
        || has("no route to host")
        || has("connection reset")
        || has("unable to load summary")
    {
        return Some(
            "hint: could not reach the Flatpak remote. Check your internet connection or proxy settings, then retry.",
        );
    }
    if has("already installed") {
        return Some(
            "hint: this Flatpak app is already installed in that scope. Run 'rig update' to upgrade it.",
        );
    }
    if has("not installed") || has("nothing matches") {
        return Some(
            "hint: Flatpak ref was not found or is not installed. Check 'rig list --all --installed' or 'flatpak remotes'.",
        );
    }
    None
}

fn snap_recovery_hint(has: &impl Fn(&str) -> bool) -> Option<&'static str> {
    if has("cannot communicate with server") || (has("snapd") && has("connection refused")) {
        return Some(
            "hint: snapd daemon is not reachable. Check its status or enable it with 'sudo systemctl enable --now snapd.socket', then retry.",
        );
    }
    if has("requires classic confinement") || has("using classic confinement") {
        return Some(
            "hint: this snap requires classic confinement. Inspect it with 'snap info <name>' and only install with '--classic' if trusted.",
        );
    }
    if has("access denied") || has("login required") {
        return Some(
            "hint: Snap authorization failed. Check permissions or sign in with 'snap login', then retry.",
        );
    }
    if has("could not resolve")
        || has("dial tcp")
        || has("timed out")
        || has("network is unreachable")
    {
        return Some(
            "hint: could not reach the Snap Store. Check your internet connection, then retry.",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_safe_hint(hint: &str) {
        let lower = hint.to_ascii_lowercase();
        assert!(
            !lower.contains("rm ") && !lower.contains("unlink ") && !lower.contains("delete "),
            "hint must never suggest deleting lockfiles or files: {hint}"
        );
        assert!(
            !lower.contains("pacman -sy "),
            "hint must never suggest partial upgrades: {hint}"
        );
        assert!(
            !lower.contains("--nogpgcheck"),
            "hint must never suggest disabling GPG checks: {hint}"
        );
    }

    #[test]
    fn recovery_hints_cover_all_backends_and_enforce_safety_invariants() {
        let cases: &[(BackendId, &[&str], &str)] = &[
            (
                BackendId::Arch,
                &["error: failed to commit transaction (failed to retrieve some files)"],
                "rig update",
            ),
            (
                BackendId::Arch,
                &["error: failed to init transaction (unable to lock database)"],
                "db.lck",
            ),
            (
                BackendId::Arch,
                &["error: foo: invalid or corrupted package (PGP signature)"],
                "pacman-key",
            ),
            (
                BackendId::Arch,
                &["foo: /usr/bin/bar exists in filesystem"],
                "rig owns",
            ),
            (
                BackendId::Aur,
                &["==> ERROR: One or more files did not pass the validity check!"],
                "checksum mismatch",
            ),
            (
                BackendId::Apt,
                &["E: dpkg was interrupted, you must manually run 'sudo dpkg --configure -a'"],
                "dpkg --configure -a",
            ),
            (
                BackendId::Apt,
                &["E: Could not get lock /var/lib/dpkg/lock-frontend"],
                "apt/dpkg process",
            ),
            (
                BackendId::Apt,
                &["E: Unable to locate package foo"],
                "sudo apt-get update",
            ),
            (
                BackendId::Apt,
                &["E: Unmet dependencies. Try 'apt --fix-broken install'."],
                "apt-get -f install",
            ),
            (
                BackendId::Dnf,
                &[
                    "Failed to download metadata (metalink) for repository 'updates': Download failed",
                ],
                "DNF mirrors",
            ),
            (
                BackendId::Dnf,
                &["No match for argument: nonexistent"],
                "makecache --refresh",
            ),
            (
                BackendId::Dnf,
                &["Waiting for process with pid 1234 to finish."],
                "transaction lock",
            ),
            (
                BackendId::Dnf,
                &["Public key for foo.rpm is not installed"],
                "GPG",
            ),
            (
                BackendId::Zypper,
                &["System management is locked by the application with pid 99 (zypper)."],
                "libzypp",
            ),
            (
                BackendId::Zypper,
                &["Repository 'repo-oss' is outdated."],
                "zypper refresh",
            ),
            (
                BackendId::Zypper,
                &["Digest verification failed for file 'foo.rpm'"],
                "digest",
            ),
            (
                BackendId::Apk,
                &["ERROR: unable to select packages: foo (no such package)"],
                "sudo apk update",
            ),
            (
                BackendId::Apk,
                &["ERROR: Not continuing due to stale/unavailable repositories."],
                "sudo apk update",
            ),
            (
                BackendId::Zypper,
                &[
                    "Error building the cache:",
                    "Some of the repositories have not been refreshed because of an error.",
                ],
                "zypper refresh",
            ),
            (
                BackendId::Apk,
                &["ERROR: foo.apk: UNTRUSTED signature"],
                "/etc/apk/keys",
            ),
            (
                BackendId::Apk,
                &["WARNING: opening https://cdn.alpinelinux.org: DNS: transient error"],
                "APK mirrors",
            ),
            (
                BackendId::Flatpak,
                &["error: No remote refs found for 'flathub'"],
                "flatpak remotes",
            ),
            (
                BackendId::Flatpak,
                &["error: While pulling app/org.foo: Not authorized (polkit)"],
                "--user",
            ),
            (
                BackendId::Flatpak,
                &["error: Unable to load summary from remote flathub: Could not resolve host"],
                "internet connection",
            ),
            (
                BackendId::Snap,
                &["error: cannot communicate with server: dial unix /run/snapd.socket"],
                "snapd.socket",
            ),
            (
                BackendId::Snap,
                &["error: This revision of snap \"code\" was published using classic confinement"],
                "classic",
            ),
        ];

        for &(backend, lines, expected) in cases {
            let owned: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
            let hint = recovery_hint(backend, &owned)
                .unwrap_or_else(|| panic!("expected hint for {backend:?} on {lines:?}"));
            assert_safe_hint(hint);
            assert!(
                hint.to_ascii_lowercase()
                    .contains(&expected.to_ascii_lowercase()),
                "hint for {backend:?} did not contain {expected:?}: {hint}"
            );
        }

        // Strict backend scoping: APT errors must never emit Arch hints and vice versa.
        assert_eq!(
            recovery_hint(
                BackendId::Arch,
                &["E: Unable to locate package foo".to_owned()]
            ),
            None
        );
        assert_eq!(
            recovery_hint(
                BackendId::Apt,
                &["error: failed to retrieve some files".to_owned()]
            ),
            None
        );
        assert_eq!(recovery_hint(BackendId::Dnf, &[]), None);
        assert_eq!(
            detect_backend_from_command("/usr/bin/apt-get install"),
            Some(BackendId::Apt)
        );
        assert_eq!(
            detect_backend_from_command("/usr/bin/dnf5 upgrade"),
            Some(BackendId::Dnf)
        );
        assert_eq!(
            detect_backend_from_command("/usr/bin/flatpak install"),
            Some(BackendId::Flatpak)
        );
        assert!(is_lock_error(&[
            "System management is locked by the application with pid 12".to_owned()
        ]));
        assert!(!is_lock_error(&[
            "E: Unable to locate package foo".to_owned()
        ]));
    }
}
