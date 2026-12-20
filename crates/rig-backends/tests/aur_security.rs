use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rig_backends::{AurBackend, AurBackendConfig, AurHelperKind, Backend, ExecOpts, TxPlan};
use rig_core::{BackendId, PkgKey, PkgScope};
use rig_exec::{PtyCommandSpec, PtyHandle};
use tempfile::TempDir;

#[test]
fn rt18_aur_helper_and_pkgbuild_never_receive_askpass_or_secret_env() {
    let dir = TempDir::new().expect("tempdir");
    let helper_path = dir.path().join("fake-aur-helper");
    fs::write(
        &helper_path,
        r#"#!/bin/sh
echo "ENV_CHECK_START"
env | grep -E '^(SUDO_ASKPASS|SSH_ASKPASS|RIG_SUDO_PASS)=' || echo "CLEAN_ENV"
tr '\0' '\n' < /proc/self/environ | grep -E '^(SUDO_ASKPASS|SSH_ASKPASS|RIG_SUDO_PASS)=' || echo "CLEAN_PROC_ENV"
echo "ENV_CHECK_END"
"#,
    )
    .expect("write fake helper");
    let mut perms = fs::metadata(&helper_path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&helper_path, perms).expect("chmod");

    let aur = AurBackend::new(AurBackendConfig {
        helper: AurHelperKind::Paru,
        helper_bin: helper_path,
        pacman_bin: PathBuf::from("/usr/bin/pacman"),
        lock_path: dir.path().join("db.lck"),
        extra_protected: Vec::new(),
    });

    let plan = TxPlan {
        explicit_targets: vec![PkgKey::new(
            BackendId::Aur,
            "aur",
            PkgScope::System,
            "demo-aur",
        )],
        to_install: vec![PkgKey::new(
            BackendId::Aur,
            "aur",
            PkgScope::System,
            "demo-aur",
        )],
        ..TxPlan::default()
    };
    let cmd = aur.build_tx_command(&plan, &ExecOpts::default());
    assert!(!cmd.needs_root);

    let mut pty_spec = PtyCommandSpec::new(cmd.program).args(cmd.args);
    pty_spec.scrub_askpass_env = true;
    pty_spec.env.push((
        "SUDO_ASKPASS".to_owned(),
        "/tmp/rig-askpass-sock/askpass.sh".to_owned(),
    ));
    pty_spec.env.push((
        "SSH_ASKPASS".to_owned(),
        "/tmp/rig-askpass-sock/askpass.sh".to_owned(),
    ));

    let handle = PtyHandle::spawn(pty_spec).expect("spawn fake AUR helper");
    let done = handle.wait().expect("wait");
    let joined = done.tail_lines.join("\n");
    assert!(done.exit_status.success());
    assert!(joined.contains("CLEAN_ENV"), "leaked env:\n{joined}");
    assert!(
        joined.contains("CLEAN_PROC_ENV"),
        "leaked /proc env:\n{joined}"
    );
    assert!(
        !joined.contains("rig-askpass-sock"),
        "askpass path leaked:\n{joined}"
    );
}
