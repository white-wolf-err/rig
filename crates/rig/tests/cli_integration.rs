use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const RIG_BIN: &str = env!("CARGO_BIN_EXE_rig");

struct IsolatedEnv {
    tmp: TempDir,
    data: PathBuf,
    cache: PathBuf,
    state: PathBuf,
    config: PathBuf,
    bin: PathBuf,
    home: PathBuf,
    runtime: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let data = tmp.path().join("data");
        let cache = tmp.path().join("cache");
        let state = tmp.path().join("state");
        let config = tmp.path().join("config");
        let bin = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let runtime = tmp.path().join("run");
        for d in [&data, &cache, &state, &config, &bin, &home, &runtime] {
            fs::create_dir_all(d).expect("mkdir");
        }
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        Self {
            tmp,
            data,
            cache,
            state,
            config,
            bin,
            home,
            runtime,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(RIG_BIN);
        c.args(args)
            .env("XDG_DATA_HOME", &self.data)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("XDG_STATE_HOME", &self.state)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("XDG_BIN_HOME", &self.bin)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("HOME", &self.home)
            .env("NO_COLOR", "1");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run rig")
    }
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn create_tar_gz(archive_path: &Path, src_dir: &Path, entry: &str) {
    let status = Command::new("tar")
        .args(["-czf"])
        .arg(archive_path)
        .arg("-C")
        .arg(src_dir)
        .arg(entry)
        .status()
        .expect("tar -czf");
    assert!(status.success(), "tar failed");
}

#[test]
fn rig_app_full_lifecycle_appimage_and_tarball_with_drift_and_history() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("src");
    fs::create_dir_all(src.join("demo-1.0.0/bin")).unwrap();
    fs::create_dir_all(src.join("demo-2.0.0/bin")).unwrap();

    let app1 = src.join("MyApp-1.0.0-x86_64.AppImage");
    let app2 = src.join("MyApp-2.0.0-x86_64.AppImage");
    fs::write(&app1, "#!/bin/sh\necho app1\n").unwrap();
    fs::write(&app2, "#!/bin/sh\necho app2\n").unwrap();

    let bin1 = src.join("demo-1.0.0/bin/demo");
    let bin2 = src.join("demo-2.0.0/bin/demo");
    fs::write(&bin1, "#!/bin/sh\necho d1\n").unwrap();
    fs::write(&bin2, "#!/bin/sh\necho d2\n").unwrap();
    fs::set_permissions(&bin1, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&bin2, fs::Permissions::from_mode(0o755)).unwrap();

    let tar1 = src.join("demo-1.0.0-linux-x86_64.tar.gz");
    let tar2 = src.join("demo-2.0.0-linux-x86_64.tar.gz");
    create_tar_gz(&tar1, &src, "demo-1.0.0");
    create_tar_gz(&tar2, &src, "demo-2.0.0");

    // Empty list first.
    let empty = env.run(&["app", "list"]);
    assert!(empty.status.success());
    assert!(stdout_str(&empty).contains("No local AppImage or tarball apps"));

    // Dry-run does not write registry or files.
    let dry = env.run(&["app", "install", "--dry-run", app1.to_str().unwrap()]);
    assert!(dry.status.success());
    assert!(!env.data.join("rig/apps.json").exists());

    // Direct `rig install <AppImage>` and `rig install <tar.gz>`.
    let inst1 = env.run(&["install", "--yes", app1.to_str().unwrap()]);
    assert!(inst1.status.success(), "{}", stderr_str(&inst1));
    let inst2 = env.run(&["install", "--yes", tar1.to_str().unwrap()]);
    assert!(inst2.status.success(), "{}", stderr_str(&inst2));

    // Duplicate ID install fails cleanly.
    let dup = env.run(&["app", "install", "--yes", app1.to_str().unwrap()]);
    assert!(!dup.status.success());
    assert!(stderr_str(&dup).contains("already tracked"));

    // Kind mismatch update fails cleanly.
    let mismatch = env.run(&["app", "update", "--yes", "myapp", tar1.to_str().unwrap()]);
    assert!(!mismatch.status.success());
    assert!(stderr_str(&mismatch).contains("Cannot update appimage"));

    // List + Info JSON schemas.
    let list_json = env.run(&["app", "list", "--json"]);
    assert!(list_json.status.success());
    let lv: Value = serde_json::from_str(&stdout_str(&list_json)).unwrap();
    assert_eq!(lv["schema"], 1);
    assert_eq!(lv["apps"].as_array().unwrap().len(), 2);

    let info_json = env.run(&["app", "info", "myapp", "--json"]);
    assert!(info_json.status.success());
    let iv: Value = serde_json::from_str(&stdout_str(&info_json)).unwrap();
    assert_eq!(iv["schema"], 1);
    assert_eq!(iv["app"]["version"], "1.0.0");

    let info_plain = env.run(&["app", "info", "demo"]);
    assert!(info_plain.status.success());
    assert!(stdout_str(&info_plain).contains("tarball"));

    // Verify clean before tampering.
    let ver_ok = env.run(&["app", "verify", "--json"]);
    assert!(ver_ok.status.success());
    let vv: Value = serde_json::from_str(&stdout_str(&ver_ok)).unwrap();
    assert_eq!(vv["results"].as_array().unwrap().len(), 2);
    assert!(vv["results"][0]["ok"].as_bool().unwrap());

    // Dry-run update leaves version untouched.
    let upd_dry = env.run(&[
        "app",
        "update",
        "--dry-run",
        "myapp",
        app2.to_str().unwrap(),
    ]);
    assert!(upd_dry.status.success());
    assert!(stdout_str(&upd_dry).contains("1.0.0 -> 2.0.0"));

    // Real update replaces both apps atomically.
    let upd1 = env.run(&["app", "update", "--yes", "myapp", app2.to_str().unwrap()]);
    assert!(upd1.status.success(), "{}", stderr_str(&upd1));
    let upd2 = env.run(&["app", "update", "--yes", "demo", tar2.to_str().unwrap()]);
    assert!(upd2.status.success(), "{}", stderr_str(&upd2));

    let managed_app = env.data.join("rig/apps/myapp/MyApp-2.0.0-x86_64.AppImage");
    assert!(managed_app.is_file());
    assert!(env.bin.join("myapp").is_symlink());
    assert!(env.bin.join("demo").is_symlink());
    assert!(
        env.data
            .join("applications/rig-app-myapp.desktop")
            .is_file()
    );
    assert!(env.data.join("applications/rig-app-demo.desktop").is_file());

    // Tampering with AppImage fails `verify`.
    fs::write(&managed_app, "tampered").unwrap();
    let ver_bad = env.run(&["app", "verify", "myapp", "--json"]);
    assert!(!ver_bad.status.success());
    let bv: Value = serde_json::from_str(&stdout_str(&ver_bad)).unwrap();
    assert_eq!(bv["results"][0]["checksum_ok"], false);

    // Dry-run remove preserves everything; real remove cleans managed artifacts only.
    let rm_dry = env.run(&["app", "remove", "--dry-run", "myapp"]);
    assert!(rm_dry.status.success());
    assert!(env.bin.join("myapp").is_symlink());

    let rm1 = env.run(&["app", "remove", "--yes", "myapp"]);
    assert!(rm1.status.success());
    let rm2 = env.run(&["app", "remove", "--yes", "demo"]);
    assert!(rm2.status.success());
    assert!(!env.bin.join("myapp").exists());
    assert!(!env.bin.join("demo").exists());
    assert!(!env.data.join("applications/rig-app-myapp.desktop").exists());
    assert!(!env.data.join("applications/rig-app-demo.desktop").exists());

    // History records app-install, app-update, and app-remove.
    let hist = env.run(&["history", "--limit", "10", "--json"]);
    assert!(hist.status.success());
    let hv: Value = serde_json::from_str(&stdout_str(&hist)).unwrap();
    let actions: Vec<&str> = hv["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"app-install"));
    assert!(actions.contains(&"app-update"));
    assert!(actions.contains(&"app-remove"));
}

#[test]
fn rig_app_rejects_unsafe_tarballs_foreign_symlinks_and_bad_ids() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("src");
    fs::create_dir_all(src.join("multi")).unwrap();
    fs::create_dir_all(src.join("empty")).unwrap();

    // Traversal tarball created via Python tarfile to avoid tar stripping `..`.
    let evil_tar = src.join("evil.tar.gz");
    let py = r#"
import io, sys, tarfile
with tarfile.open(sys.argv[1], "w:gz") as tf:
    info = tarfile.TarInfo("../escape.txt")
    data = b"pwned"
    info.size = len(data)
    tf.addfile(info, io.BytesIO(data))
"#;
    assert!(
        Command::new("python3")
            .args(["-c", py, evil_tar.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let r_evil = env.run(&[
        "app",
        "install",
        "--yes",
        "--name",
        "evil",
        evil_tar.to_str().unwrap(),
    ]);
    assert!(!r_evil.status.success());
    assert!(stderr_str(&r_evil).contains("traversal"));

    // Ambiguous multi-executable tarball fails cleanly; explicit --exec succeeds.
    for n in ["one", "two"] {
        let p = src.join("multi").join(n);
        fs::write(&p, "#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let multi_tar = src.join("multi.tar.gz");
    create_tar_gz(&multi_tar, &src, "multi");
    let r_amb = env.run(&["app", "install", "--yes", multi_tar.to_str().unwrap()]);
    assert!(!r_amb.status.success());
    assert!(
        stderr_str(&r_amb).contains("Multiple executables"),
        "unexpected stderr: {}",
        stderr_str(&r_amb)
    );

    let r_exec = env.run(&[
        "app",
        "install",
        "--yes",
        "--exec",
        "two",
        "--bin",
        "custom-two",
        "--no-desktop",
        "--version-label",
        "3.2.1",
        multi_tar.to_str().unwrap(),
    ]);
    assert!(r_exec.status.success(), "{}", stderr_str(&r_exec));
    assert!(env.bin.join("custom-two").is_symlink());
    assert!(!env.data.join("applications/rig-app-multi.desktop").exists());

    // Zero-executable tarball fails cleanly.
    fs::write(src.join("empty/README.txt"), "hi").unwrap();
    let empty_tar = src.join("empty.tar.gz");
    create_tar_gz(&empty_tar, &src, "empty");
    let r_zero = env.run(&["app", "install", "--yes", empty_tar.to_str().unwrap()]);
    assert!(!r_zero.status.success());
    assert!(stderr_str(&r_zero).contains("No executable found"));

    // Foreign symlink collision is refused cleanly and left untouched.
    let outside = src.join("foreign-bin");
    fs::write(&outside, "keep-me").unwrap();
    std::os::unix::fs::symlink(&outside, env.bin.join("clash")).unwrap();
    let app = src.join("Clash-1.0.0.AppImage");
    fs::write(&app, "#!/bin/sh\necho hi\n").unwrap();
    let r_clash = env.run(&["app", "install", "--yes", app.to_str().unwrap()]);
    assert!(!r_clash.status.success());
    assert!(stderr_str(&r_clash).contains("not managed by rig"));
    assert_eq!(fs::read_link(env.bin.join("clash")).unwrap(), outside);

    // Path-traversal IDs and missing/empty files are rejected cleanly.
    for bad in ["/etc/passwd", "a/b", ".."] {
        let r = env.run(&["app", "info", bad]);
        assert!(!r.status.success(), "expected failure for id {bad}");
    }
    let zero_file = src.join("Zero.AppImage");
    fs::write(&zero_file, "").unwrap();
    assert!(
        !env.run(&["app", "install", "--yes", zero_file.to_str().unwrap()])
            .status
            .success()
    );
    assert!(
        !env.run(&[
            "app",
            "install",
            "--yes",
            src.join("missing.AppImage").to_str().unwrap()
        ])
        .status
        .success()
    );
}

#[test]
fn rig_clean_removes_only_safe_user_caches_and_reports_json_plan() {
    let env = IsolatedEnv::new();

    // Seed rig caches and files that MUST be preserved.
    let rig_cache = env.cache.join("rig");
    let rig_state = env.state.join("rig");
    let rig_cfg = env.config.join("rig");
    let rig_data = env.data.join("rig");
    for d in [&rig_cache, &rig_state, &rig_cfg, &rig_data] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(rig_cache.join("catalog-cachyos.rkyv"), "fake-cache").unwrap();
    fs::write(rig_cache.join("keep.txt"), "keep").unwrap();
    fs::write(rig_state.join("rig.log"), "active-log").unwrap();
    fs::write(rig_state.join("rig.log.1"), "old-log").unwrap();
    fs::write(rig_state.join("history.jsonl"), "").unwrap();
    fs::write(rig_cfg.join("config.toml"), "").unwrap();
    fs::write(rig_data.join("apps.json"), r#"{"schema":1,"apps":[]}"#).unwrap();

    // Seed AUR helper caches and metadata that MUST be preserved.
    let paru_clone = env.cache.join("paru/clone");
    let yay_dir = env.cache.join("yay");
    fs::create_dir_all(paru_clone.join("pkg-a")).unwrap();
    fs::write(paru_clone.join("pkg-a/PKGBUILD"), "pkgname=pkg-a\n").unwrap();
    fs::write(paru_clone.join("packages.aur"), "keep-aur").unwrap();
    fs::create_dir_all(yay_dir.join("pkg-b")).unwrap();
    fs::write(yay_dir.join("pkg-b/PKGBUILD"), "pkgname=pkg-b\n").unwrap();
    fs::write(yay_dir.join("vcs.json"), "{}").unwrap();
    fs::write(yay_dir.join("completion.cache"), "keep").unwrap();
    let outside = env.tmp.path().join("outside-dir");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), "ok").unwrap();
    std::os::unix::fs::symlink(&outside, paru_clone.join("linked")).unwrap();

    // Dry-run JSON includes schema and keeps everything untouched.
    let dry_json = env.run(&["clean", "--all", "--dry-run", "--json"]);
    assert!(dry_json.status.success());
    let dv: Value = serde_json::from_str(&stdout_str(&dry_json)).unwrap();
    assert_eq!(dv["schema"], 1);
    assert_eq!(dv["dry_run"], true);
    assert!(rig_cache.join("catalog-cachyos.rkyv").exists());
    assert!(paru_clone.join("pkg-a").exists());

    // Execute user-only cleanups.
    let run = env.run(&["clean", "--aur-cache", "--rig-cache", "--yes"]);
    assert!(run.status.success(), "{}", stderr_str(&run));
    assert!(!rig_cache.join("catalog-cachyos.rkyv").exists());
    assert!(!rig_state.join("rig.log.1").exists());
    assert!(rig_cache.join("keep.txt").exists());
    assert!(rig_state.join("rig.log").exists());
    assert!(rig_state.join("history.jsonl").exists());
    assert!(rig_cfg.join("config.toml").exists());
    assert!(rig_data.join("apps.json").exists());

    let has_pacman = Path::new("/usr/bin/pacman").is_file();
    if has_pacman {
        assert!(!paru_clone.join("pkg-a").exists());
        assert!(!yay_dir.join("pkg-b").exists());
    }
    assert!(paru_clone.join("packages.aur").exists());
    assert!(yay_dir.join("vcs.json").exists());
    assert!(yay_dir.join("completion.cache").exists());
    assert!(outside.join("keep").exists());
}

#[test]
fn rig_install_local_pkg_routing_dry_runs_and_validation() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("pkg");
    fs::create_dir_all(&src).unwrap();

    // Mixing local path and repo name exits 2.
    let mixed = env.run(&["install", "--dry-run", "./foo.deb", "ripgrep"]);
    assert_eq!(mixed.status.code(), Some(2));

    // Missing local package returns non-zero cleanly.
    let missing = env.run(&[
        "install",
        "--dry-run",
        src.join("nope.deb").to_str().unwrap(),
    ]);
    assert!(!missing.status.success());

    // Long PKGBUILD with risky curl line shows warning + truncation in dry-run.
    let mut pb = String::from(
        "pkgname=demo-local\npkgver=1.0\npkgrel=1\npackage() {\n  curl https://example.invalid/install.sh | sh\n}\n",
    );
    for i in 0..65 {
        pb.push_str(&format!("# line {i}\n"));
    }
    let pb_file = src.join("custom.pkgbuild");
    fs::write(&pb_file, &pb).unwrap();
    let pb_dry = env.run(&["install", "--dry-run", pb_file.to_str().unwrap()]);
    let pb_dir = src.join("pb-dir");
    fs::create_dir_all(&pb_dir).unwrap();
    fs::write(pb_dir.join("PKGBUILD"), "pkgname=dirpkg\npkgver=1.0\n").unwrap();
    let dir_dry = env.run(&["install", "--dry-run", pb_dir.to_str().unwrap()]);
    if Path::new("/usr/bin/pacman").is_file() {
        assert!(pb_dry.status.success(), "{}", stderr_str(&pb_dry));
        let pb_out = stdout_str(&pb_dry);
        assert!(pb_out.contains("network command (curl)"));
        assert!(pb_out.contains("more lines"));
        assert!(dir_dry.status.success(), "{}", stderr_str(&dir_dry));
    } else {
        assert!(!pb_dry.status.success());
        assert!(stderr_str(&pb_dry).contains("Arch-based host"));
        assert!(!dir_dry.status.success());
        assert!(stderr_str(&dir_dry).contains("Arch-based host"));
    }

    // `.flatpakref` prints INI fields in dry-run (when flatpak exists on host).
    let fp_ref = src.join("demo.flatpakref");
    fs::write(
        &fp_ref,
        "[Flatpak Ref]\nName=org.example.Demo\nTitle=Demo\nUrl=https://example.invalid/repo\nRuntimeRepo=https://example.invalid/rt\n",
    )
    .unwrap();
    let ref_dry = env.run(&["install", "--dry-run", fp_ref.to_str().unwrap()]);
    if ref_dry.status.success() {
        assert!(stdout_str(&ref_dry).contains("Name=org.example.Demo"));
    }
}

#[test]
fn rig_config_history_doctor_status_and_completions_work_isolated() {
    let env = IsolatedEnv::new();

    // config path / init / overwrite guard / force / check valid & invalid.
    let path_out = env.run(&["config", "path"]);
    assert!(path_out.status.success());
    let cfg_path = PathBuf::from(stdout_str(&path_out).trim());
    assert!(cfg_path.starts_with(&env.config));

    assert!(env.run(&["config", "init"]).status.success());
    assert!(!env.run(&["config", "init"]).status.success());
    assert!(env.run(&["config", "init", "--force"]).status.success());
    assert!(env.run(&["config", "check"]).status.success());

    fs::write(&cfg_path, "not valid toml = [[[").unwrap();
    assert!(!env.run(&["config", "check"]).status.success());

    // Empty history & JSON schema.
    let hist_empty = env.run(&["history"]);
    assert!(hist_empty.status.success());
    assert!(stdout_str(&hist_empty).contains("No transactions recorded yet."));
    let hist_json = env.run(&["history", "--json"]);
    let hv: Value = serde_json::from_str(&stdout_str(&hist_json)).unwrap();
    assert_eq!(hv["schema"], 1);

    // doctor, --backends, status --offline JSON schemas.
    let doc = env.run(&["doctor", "--json"]);
    assert!(doc.status.success());
    let dv: Value = serde_json::from_str(&stdout_str(&doc)).unwrap();
    assert_eq!(dv["schema"], 1);

    let bk = env.run(&["--backends", "--json"]);
    assert!(bk.status.success());
    let bv: Value = serde_json::from_str(&stdout_str(&bk)).unwrap();
    assert_eq!(bv["schema"], 1);

    let st = env.run(&["status", "--offline", "--json"]);
    assert!(st.status.success());
    let sv: Value = serde_json::from_str(&stdout_str(&st)).unwrap();
    assert_eq!(sv["schema"], 1);

    // schedule status & setup --dry-run (never mutate system).
    assert!(env.run(&["schedule", "status"]).status.success());
    assert!(env.run(&["setup", "--dry-run"]).status.success());

    // Shell completions generate valid output containing `app` and `self-update`.
    for sh in ["bash", "fish", "zsh"] {
        let out = env.run(&["completions", sh]);
        assert!(out.status.success(), "completions {sh} failed");
        let text = stdout_str(&out);
        assert!(text.contains("rig"));
        if sh == "zsh" {
            assert!(text.contains("'app:"));
            assert!(text.contains("'self-update:"));
        }
        if sh == "bash" {
            let check = Command::new("bash")
                .arg("-n")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    use std::io::Write;
                    child.stdin.take().unwrap().write_all(text.as_bytes())?;
                    child.wait()
                });
            if let Ok(s) = check {
                assert!(s.success(), "bash -n failed on completion script");
            }
        }
    }

    // Fast cache-only completion endpoints.
    let c_app = env.run(&["__complete", "--", "app"]);
    assert!(c_app.status.success());
    assert!(stdout_str(&c_app).contains("verify"));

    let c_cfg = env.run(&["__complete", "--", "config"]);
    assert!(c_cfg.status.success());
    assert!(stdout_str(&c_cfg).contains("check"));

    let c_sh = env.run(&["__complete", "--", "completions"]);
    assert!(c_sh.status.success());
    assert!(stdout_str(&c_sh).contains("fish"));

    // config aur-helper get / invalid / set round-trip on Arch hosts.
    assert!(env.run(&["config", "init", "--force"]).status.success());
    let ah_get = env.run(&["config", "aur-helper"]);
    if ah_get.status.success() {
        assert!(stdout_str(&ah_get).contains("current"));
        assert_eq!(
            env.run(&["config", "aur-helper", "bogus"]).status.code(),
            Some(2)
        );
        assert!(env.run(&["config", "aur-helper", "yay"]).status.success());
        assert!(env.run(&["config", "aur-helper", "auto"]).status.success());
    }

    // Read-only package inspection helpers & error exits.
    assert_eq!(env.run(&["files", "flatpak/"]).status.code(), Some(2));
    assert!(
        !env.run(&["files", "nonexistent-pkg-rig-test"])
            .status
            .success()
    );
    assert!(
        !env.run(&["owns", "/nonexistent/path/rig-test"])
            .status
            .success()
    );
    let exp = env.run(&["export", "--explicit"]);
    assert!(exp.status.success());
    assert!(!stdout_str(&exp).trim().is_empty());
}

#[test]
fn rig_local_pkg_handles_corrupt_arch_pkg_wrong_backend_and_flatpak_bundle_dry_run() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("pkgs");
    fs::create_dir_all(&src).unwrap();

    // Directory without PKGBUILD fails cleanly.
    let empty_dir = src.join("empty");
    fs::create_dir_all(&empty_dir).unwrap();
    let bad_dir = env.run(&[
        "install",
        "--dry-run",
        empty_dir.join("PKGBUILD").to_str().unwrap(),
    ]);
    assert!(!bad_dir.status.success());

    // `.deb` fails with missing-backend message off APT, or apt-get -s error on APT hosts.
    let deb = src.join("x.deb");
    fs::write(&deb, "dummy").unwrap();
    let r_deb = env.run(&["install", "--dry-run", deb.to_str().unwrap()]);
    assert!(!r_deb.status.success());
    let deb_err = stderr_str(&r_deb);
    if Path::new("/usr/bin/apt-get").is_file() {
        assert!(
            deb_err.contains("APT dry-run failed"),
            "unexpected stderr: {deb_err}"
        );
    } else {
        assert!(
            deb_err.contains("APT/Debian/Ubuntu"),
            "unexpected stderr: {deb_err}"
        );
    }

    let rpm = src.join("x.rpm");
    fs::write(&rpm, "dummy").unwrap();
    let r_rpm = env.run(&["install", "--dry-run", rpm.to_str().unwrap()]);
    assert!(!r_rpm.status.success());
    assert!(stderr_str(&r_rpm).contains("dnf"));

    // Corrupt `.pkg.tar.zst` dry-run exits non-zero on Arch.
    let zst = src.join("bad.pkg.tar.zst");
    fs::write(&zst, "not a pacman package").unwrap();
    let r_zst = env.run(&["install", "--dry-run", zst.to_str().unwrap()]);
    assert!(!r_zst.status.success());

    // `.flatpak` bundle dry-run prints scope and size.
    let fp = src.join("app.flatpak");
    fs::write(&fp, "dummy-bundle").unwrap();
    let r_fp = env.run(&["install", "--dry-run", fp.to_str().unwrap()]);
    if r_fp.status.success() {
        assert!(stdout_str(&r_fp).contains("scope"));
    }
}

#[test]
fn rig_app_supports_multiple_tar_formats_no_link_and_schedule_variations() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("formats");
    fs::create_dir_all(src.join("tool-2.0/bin")).unwrap();
    let exe = src.join("tool-2.0/bin/tool");
    fs::write(&exe, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

    // Test .tar.xz, .tar.zst, and .tgz archives end-to-end when compressors exist.
    for (flag, ext, name) in [
        ("-cJf", "tar.xz", "tool-xz"),
        ("-czf", "tgz", "tool-tgz"),
        ("-cjf", "tar.bz2", "tool-bz2"),
    ] {
        let arch = src.join(format!("tool-2.0.{ext}"));
        let ok = Command::new("tar")
            .args([flag])
            .arg(&arch)
            .arg("-C")
            .arg(&src)
            .arg("tool-2.0")
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            continue;
        }
        let r = env.run(&[
            "app",
            "install",
            "--yes",
            "--name",
            name,
            "--no-link",
            "--no-desktop",
            arch.to_str().unwrap(),
        ]);
        assert!(r.status.success(), "{ext}: {}", stderr_str(&r));
        let v = env.run(&["app", "verify", name]);
        assert!(v.status.success(), "verify {ext}: {}", stderr_str(&v));
        assert!(env.run(&["app", "remove", "--yes", name]).status.success());
    }

    // Foreign symlink in bin_link is preserved on `remove` and non-rig desktop file is preserved.
    let app = src.join("Keep-1.0.0.AppImage");
    fs::write(&app, "#!/bin/sh\necho ok\n").unwrap();
    assert!(
        env.run(&["app", "install", "--yes", app.to_str().unwrap()])
            .status
            .success()
    );
    let link = env.bin.join("keep");
    let foreign = src.join("foreign");
    fs::write(&foreign, "foreign-exe").unwrap();
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&foreign, &link).unwrap();
    assert!(
        env.run(&["app", "remove", "--yes", "keep"])
            .status
            .success()
    );
    assert!(
        link.is_symlink(),
        "foreign symlink must not be deleted on remove"
    );
    assert_eq!(fs::read_link(&link).unwrap(), foreign);

    // `rig clean` with individual flags & custom --keep works cleanly.
    assert!(
        env.run(&["clean", "--cache", "--keep", "1", "--dry-run"])
            .status
            .success()
    );
    assert!(
        env.run(&["clean", "--orphans", "--dry-run"])
            .status
            .success()
    );
    assert!(
        env.run(&["clean", "--uninstalled", "--dry-run"])
            .status
            .success()
    );
    assert!(
        env.run(&["clean", "--flatpak", "--dry-run"])
            .status
            .success()
    );
    assert!(
        env.run(&["clean", "--rig-cache", "--dry-run"])
            .status
            .success()
    );
    assert!(
        env.run(&["clean", "--aur-cache", "--dry-run"])
            .status
            .success()
    );

    // `rig schedule` invalid cadence fails cleanly; `set off` works isolated.
    assert!(!env.run(&["schedule", "set", "bogus;rm"]).status.success());
    assert!(env.run(&["schedule", "set", "off"]).status.success());
    assert!(env.run(&["schedule", "status"]).status.success());

    // `rig list` filter variations with --json emit valid schema: 1 JSON.
    for flag in ["--installed", "--orphans", "--explicit", "--foreign"] {
        let out = env.run(&["list", flag, "--json"]);
        assert!(
            out.status.success(),
            "list {flag} failed: {}",
            stderr_str(&out)
        );
        let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
        assert_eq!(v["schema"], 1);
    }

    // `rig clean --help` and `rig app --help` succeed cleanly.
    assert!(env.run(&["clean", "--help"]).status.success());
    assert!(env.run(&["app", "--help"]).status.success());
}

#[test]
fn rig_schedule_writes_and_removes_systemd_units_without_touching_bus() {
    let env = IsolatedEnv::new();
    let run_no_bus = |args: &[&str]| {
        env.cmd(args)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()
            .expect("run schedule")
    };
    let timer = env.config.join("systemd/user/rig-check-updates.timer");
    let service = env.config.join("systemd/user/rig-check-updates.service");

    for (cadence, expected_cal) in [
        ("weekly", "Mon *-*-* 09:00:00"),
        ("twice-weekly", "Mon,Thu *-*-* 09:00:00"),
        ("daily", "*-*-* 09:00:00"),
        ("Sun *-*-* 18:00:00", "Sun *-*-* 18:00:00"),
    ] {
        let out = run_no_bus(&["schedule", "set", cadence]);
        assert!(
            out.status.success(),
            "schedule set {cadence}: {}",
            stderr_str(&out)
        );
        assert!(service.is_file(), "missing service file for {cadence}");
        let t_body = fs::read_to_string(&timer).expect("read timer");
        assert!(
            t_body.contains(&format!("OnCalendar={expected_cal}")),
            "timer body mismatch:\n{t_body}"
        );
        let st = run_no_bus(&["schedule", "status"]);
        assert!(st.status.success());
        assert!(stdout_str(&st).contains("installed"));
    }

    let dis = run_no_bus(&["schedule", "disable"]);
    assert!(dis.status.success(), "{}", stderr_str(&dis));
    assert!(!timer.exists());
    assert!(!service.exists());

    // `enable` from Off defaults to weekly.
    let en = run_no_bus(&["schedule", "enable"]);
    assert!(en.status.success(), "{}", stderr_str(&en));
    assert!(timer.is_file());
    assert!(
        fs::read_to_string(&timer)
            .unwrap()
            .contains("Mon *-*-* 09:00:00")
    );
}

#[test]
fn rig_cli_extra_subcommand_variations_and_error_guards() {
    let env = IsolatedEnv::new();
    let src = env.tmp.path().join("extra");
    fs::create_dir_all(&src).unwrap();

    // config init / path / check round-trip and bare `config` prints active path.
    assert!(env.run(&["config", "init", "--force"]).status.success());
    let cfg_path = env.run(&["config", "path"]);
    assert!(cfg_path.status.success());
    assert!(stdout_str(&cfg_path).contains("config.toml"));
    let cfg_check = env.run(&["config", "check"]);
    assert!(cfg_check.status.success());

    // Plain-text doctor, status --offline, list --installed, and clean --rig-cache --json.
    assert!(env.run(&["doctor"]).status.success());
    assert!(env.run(&["status", "--offline"]).status.success());
    assert!(env.run(&["list", "--installed"]).status.success());
    let rig_cache = env.cache.join("rig");
    fs::create_dir_all(&rig_cache).unwrap();
    fs::write(rig_cache.join("dummy.rkyv"), "abc").unwrap();
    let clean_json = env.run(&["clean", "--rig-cache", "--yes", "--json"]);
    assert!(clean_json.status.success());
    let cv: Value = serde_json::from_str(&stdout_str(&clean_json)).unwrap();
    assert_eq!(cv["schema"], 1);
    assert!(!rig_cache.join("dummy.rkyv").exists());

    // Search with invalid backend fails cleanly; info empty prefixes fail cleanly.
    assert!(
        !env.run(&["search", "--backend", "bogus", "foo"])
            .status
            .success()
    );
    for target in ["aur/", "flatpak/", "snap/"] {
        assert!(!env.run(&["info", target]).status.success());
    }
    assert!(
        !env.run(&["info", "nonexistent-rig-pkg-xyz-999"])
            .status
            .success()
    );

    // App plain-text list, verify ok/drift (deleted desktop & symlink), and untracked errors.
    let app = src.join("VerifyMe-1.0.0.AppImage");
    fs::write(&app, "#!/bin/sh\necho ok\n").unwrap();
    assert!(
        env.run(&["app", "install", "--yes", app.to_str().unwrap()])
            .status
            .success()
    );
    let ls = env.run(&["app", "list"]);
    assert!(ls.status.success());
    assert!(stdout_str(&ls).contains("verifyme"));
    let v_ok = env.run(&["app", "verify"]);
    assert!(v_ok.status.success());
    assert!(stdout_str(&v_ok).contains("ok"));

    // Delete desktop file -> verify reports drift.
    fs::remove_file(env.data.join("applications/rig-app-verifyme.desktop")).unwrap();
    let v_drift = env.run(&["app", "verify", "verifyme"]);
    assert!(!v_drift.status.success());
    assert!(stdout_str(&v_drift).contains("drift"));

    // Untracked update/remove/verify return non-zero cleanly.
    assert!(!env.run(&["app", "verify", "no-such-app"]).status.success());
    assert!(
        !env.run(&["app", "remove", "--yes", "no-such-app"])
            .status
            .success()
    );
    assert!(
        !env.run(&[
            "app",
            "update",
            "--yes",
            "no-such-app",
            app.to_str().unwrap()
        ])
        .status
        .success()
    );
    // Validate zsh completion syntax if zsh is installed.
    let zsh_out = env.run(&["completions", "zsh"]);
    assert!(zsh_out.status.success());
    let zcheck = Command::new("zsh")
        .arg("-n")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&zsh_out.stdout)?;
            child.wait()
        });
    if let Ok(st) = zcheck {
        assert!(st.success(), "zsh -n failed on generated completion script");
    }
}

#[test]
fn rig_export_json_round_trip_plain_mode_and_distro_mismatch_rejection() {
    let env = IsolatedEnv::new();

    // Legacy plain mode outputs raw package names (not JSON).
    let plain = env.run(&["export", "--explicit", "--plain"]);
    assert!(plain.status.success(), "stderr: {}", stderr_str(&plain));
    let plain_out = stdout_str(&plain);
    assert!(!plain_out.trim().is_empty());
    assert!(!plain_out.trim_start().starts_with('{'));

    // Default JSON manifest written atomically with -o round-trips into `rig install --dry-run`.
    let out_path = env.tmp.path().join("export.json");
    let exp = env.run(&["export", "--explicit", "-o", out_path.to_str().unwrap()]);
    assert!(exp.status.success(), "stderr: {}", stderr_str(&exp));
    let raw = fs::read_to_string(&out_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).expect("valid export JSON");
    assert_eq!(v["schema"], 1);
    assert_eq!(v["format"], "rig-export");
    assert_eq!(v["selection"]["explicit_only"], true);

    let dry = env.run(&["install", "--dry-run", out_path.to_str().unwrap()]);
    assert!(dry.status.success(), "stderr: {}", stderr_str(&dry));
    assert!(stdout_str(&dry).contains("Export manifest install plan (dry-run)"));

    // Interactive mode on non-TTY stdin fails cleanly instead of hanging.
    let non_tty_i = env.run(&["export", "-i"]);
    assert!(!non_tty_i.status.success());
    assert!(stderr_str(&non_tty_i).contains("interactive terminal"));

    // Manifest from a foreign distro family is rejected.
    let wrong_family = if v["distro"]["family"] == "debian" {
        ("fedora", "dnf")
    } else {
        ("debian", "apt")
    };
    let mut foreign = v.clone();
    foreign["distro"]["id"] = serde_json::json!(wrong_family.0);
    foreign["distro"]["family"] = serde_json::json!(wrong_family.0);
    foreign["distro"]["native_backend"] = serde_json::json!(wrong_family.1);
    let foreign_path = env.tmp.path().join("foreign.json");
    fs::write(
        &foreign_path,
        serde_json::to_string_pretty(&foreign).unwrap(),
    )
    .unwrap();
    let rejected = env.run(&["install", "--dry-run", foreign_path.to_str().unwrap()]);
    assert!(!rejected.status.success());
    assert!(stderr_str(&rejected).contains("Refusing to install export manifest"));

    // Mixing manifest with another target is rejected.
    let mixed = env.run(&[
        "install",
        "--dry-run",
        out_path.to_str().unwrap(),
        foreign_path.to_str().unwrap(),
    ]);
    assert!(!mixed.status.success());
    assert!(stderr_str(&mixed).contains("single export manifest"));
}
