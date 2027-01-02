use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey, PkgScope,
    ProgressSignal, ProgressState, TxPlan, TxRequest, parse_bytes,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext,
};
use crate::cache::SourceStamp;
use crate::util::{
    find_in_path, host_is_offline, is_running_kernel_package, run_capture, running_kernel_release,
    stat_source_stamp,
};

#[derive(Debug, Clone)]
pub struct ApkBackendConfig {
    pub apk_bin: PathBuf,
    pub lock_path: PathBuf,
    pub extra_protected: Vec<String>,
}

impl ApkBackendConfig {
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        let apk_bin = find_in_path("apk")?;
        Some(Self {
            apk_bin,
            lock_path: PathBuf::from("/lib/apk/db/lock"),
            extra_protected: Vec::new(),
        })
    }
}

/// Alpine Linux `apk-tools` backend (`B-09`).
/// Verified against Alpine 3.25.1 (`apk-tools 3.0.12-r0`) container output.
#[derive(Debug, Clone)]
pub struct ApkBackend {
    cfg: ApkBackendConfig,
}

impl ApkBackend {
    #[must_use]
    pub fn new(cfg: ApkBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        ApkBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_apk_source_stamps()
    }

    async fn run_cached(
        &self,
        ctx: &QueryContext,
        args: &[String],
        allowed: &[i32],
        cancel: &CancellationToken,
    ) -> Result<crate::backend::CachedCommandOutput, BackendError> {
        let mut key = Vec::with_capacity(1 + args.len());
        key.push(self.cfg.apk_bin.to_string_lossy().into_owned());
        key.extend(args.iter().cloned());
        let p = self.cfg.apk_bin.clone();
        let a = args.to_vec();
        let codes = allowed.to_vec();
        let c = cancel.clone();
        ctx.get_or_run(key, || async move { run_capture(&p, &a, &codes, &c).await })
            .await
    }
}

#[async_trait]
impl Backend for ApkBackend {
    fn id(&self) -> BackendId {
        BackendId::Apk
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: false,
            supports_aur: false,
            supports_dry_run_solver: true,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_owned()];
        match run_capture(&self.cfg.apk_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Apk,
                available: true,
                version: out
                    .stdout
                    .lines()
                    .next()
                    .map(|l| l.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            },
            Err(_) => BackendDetection {
                id: BackendId::Apk,
                available: false,
                version: None,
            },
        }
    }

    async fn sync_snapshot(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError> {
        let offline = host_is_offline();
        let mut avail_args = vec!["list".to_owned(), "--available".to_owned()];
        let inst_args = vec!["list".to_owned(), "--installed".to_owned()];
        let mut upg_args = vec!["list".to_owned(), "--upgradable".to_owned()];
        if offline {
            avail_args.push("--no-network".to_owned());
            upg_args.push("--no-network".to_owned());
        }

        let (avail_res, inst_res, upg_res) = tokio::join!(
            self.run_cached(ctx, &avail_args, &[0], cancel),
            self.run_cached(ctx, &inst_args, &[0], cancel),
            self.run_cached(ctx, &upg_args, &[0], cancel),
        );

        let installed = parse_apk_list_output(&inst_res?.stdout);
        let upgradable = match upg_res {
            Ok(out) => parse_apk_upgradable_output(&out.stdout),
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) if offline => BTreeMap::new(),
            Err(err) => return Err(err),
        };
        let available = match avail_res {
            Ok(out) => parse_apk_list_output(&out.stdout),
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) if offline => Vec::new(),
            Err(err) => return Err(err),
        };

        let mut map: BTreeMap<String, Package> = BTreeMap::new();
        for (name, ver) in available {
            let key = PkgKey::new(BackendId::Apk, "apk", PkgScope::System, name.as_str());
            map.insert(
                name,
                Package {
                    key,
                    version: CompactString::new(&ver),
                    installed_version: None,
                    desc: CompactString::new(""),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
            );
        }
        for (name, ver) in installed {
            let entry = map.entry(name.clone()).or_insert_with(|| Package {
                key: PkgKey::new(BackendId::Apk, "apk", PkgScope::System, name.as_str()),
                version: CompactString::new(&ver),
                installed_version: Some(CompactString::new(&ver)),
                desc: CompactString::new(""),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            });
            entry.installed = true;
            entry.installed_version = Some(CompactString::new(&ver));
            if let Some(new_ver) = upgradable.get(&name) {
                entry.version = new_ver.clone();
                entry.has_update = true;
            } else {
                entry.version = CompactString::new(&ver);
            }
        }

        let mut packages: Vec<Package> = map.into_values().collect();
        packages.sort_by(|a, b| a.key.name.cmp(&b.key.name));
        Ok(BackendSnapshot {
            id: BackendId::Apk,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let mut args = vec![
            "info".to_owned(),
            "-s".to_owned(),
            "-d".to_owned(),
            "-w".to_owned(),
            key.name.to_string(),
        ];
        if host_is_offline() {
            args.insert(1, "--no-network".to_owned());
        }
        let out = run_capture(&self.cfg.apk_bin, &args, &[0], cancel).await?;
        Ok(parse_apk_info_output(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            let mut plan = TxPlan::default();
            plan.conflicts.push(
                "Mixed install/upgrade and remove in one apk transaction is not supported; run separately.".to_owned(),
            );
            return Ok(plan);
        }

        let mut args = Vec::new();
        let is_remove = !req.remove.is_empty();
        if req.upgrade {
            args.push("upgrade".to_owned());
            args.push("--simulate".to_owned());
        } else if !req.install.is_empty() {
            args.push("add".to_owned());
            args.push("--simulate".to_owned());
            for k in &req.install {
                args.push(k.name.to_string());
            }
        } else if is_remove {
            args.push("del".to_owned());
            args.push("--simulate".to_owned());
            for k in &req.remove {
                args.push(k.name.to_string());
            }
        } else {
            return Ok(TxPlan::default());
        }

        let out = run_capture(&self.cfg.apk_bin, &args, &[0, 1], cancel).await?;
        let mut plan = parse_apk_simulate_output(&out.stdout, &out.stderr);
        if out.exit_code != 0 && plan.conflicts.is_empty() {
            let msg = out.stderr.trim();
            if !msg.is_empty() {
                plan.conflicts.push(msg.to_owned());
            }
        }
        plan.explicit_targets.extend(req.install.iter().cloned());
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        let targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };
        if !plan.to_upgrade.is_empty() && targets.is_empty() {
            args.push("upgrade".to_owned());
            if opts.no_color {
                args.push("--no-progress".to_owned());
            }
        } else if !targets.is_empty() {
            args.push("add".to_owned());
            if opts.no_color {
                args.push("--no-progress".to_owned());
            }
            for k in targets {
                args.push(k.name.to_string());
            }
        } else if !plan.to_remove.is_empty() {
            args.push("del".to_owned());
            if opts.no_color {
                args.push("--no-progress".to_owned());
            }
            for k in &plan.to_remove {
                args.push(k.name.to_string());
            }
        }
        CommandSpec {
            program: self.cfg.apk_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            needs_root: true,
        }
    }

    fn check_locks(&self) -> LockStatus {
        rig_exec::check_fcntl_lock(&self.cfg.lock_path)
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let mut protected_names: BTreeSet<&str> = [
            "alpine-base",
            "alpine-baselayout",
            "apk-tools",
            "busybox",
            "musl",
            "linux-lts",
            "linux-virt",
            "linux-edge",
        ]
        .into_iter()
        .collect();
        for extra in &self.cfg.extra_protected {
            protected_names.insert(extra.as_str());
        }
        let kernel_rel = running_kernel_release();
        installed
            .iter()
            .filter(|pkg| {
                pkg.installed
                    && (protected_names.contains(pkg.key.name.as_str())
                        || is_running_kernel_package(
                            pkg.key.name.as_str(),
                            pkg.installed_version.as_deref(),
                            kernel_rel.as_deref(),
                        ))
            })
            .map(|pkg| pkg.key.clone())
            .collect()
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(ApkProgressExtractor)
    }
}

/// Splits an `apk` package token like `apk-tools-3.0.12-r0` into `("apk-tools", "3.0.12-r0")`.
#[must_use]
pub fn split_apk_name_version(token: &str) -> Option<(String, String)> {
    let mut parts = token.rsplitn(3, '-');
    let rev = parts.next()?;
    let ver = parts.next()?;
    let name = parts.next()?;
    if name.is_empty() || !ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((name.to_owned(), format!("{ver}-{rev}")))
}

#[must_use]
pub fn parse_apk_list_output(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let Some(first) = line.split_whitespace().next() else {
            continue;
        };
        if let Some(pair) = split_apk_name_version(first) {
            out.push(pair);
        }
    }
    out
}

#[must_use]
pub fn parse_apk_upgradable_output(raw: &str) -> BTreeMap<String, CompactString> {
    let mut map = BTreeMap::new();
    for (name, ver) in parse_apk_list_output(raw) {
        map.insert(name, CompactString::new(ver));
    }
    map
}

#[must_use]
pub fn parse_apk_info_output(raw: &str) -> PkgDetail {
    let mut detail = PkgDetail::default();
    let mut section = "";
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            section = "";
            continue;
        }
        if line.ends_with("description:") {
            section = "desc";
            continue;
        }
        if line.ends_with("webpage:") {
            section = "url";
            continue;
        }
        if line.ends_with("installed size:") {
            section = "size";
            continue;
        }
        match section {
            "url" => detail.url = Some(CompactString::new(line)),
            "size" => {
                if let Ok(sz) = parse_bytes(line) {
                    detail.installed_size = Some(sz);
                }
            }
            _ => {}
        }
    }
    detail
}

#[must_use]
pub fn parse_apk_simulate_output(stdout: &str, stderr: &str) -> TxPlan {
    let mut plan = TxPlan::default();
    for raw in stdout.lines() {
        let line = raw.trim();
        // Example: `(1/1) Installing figlet (2.2.5-r3)` or `(1/1) Purging figlet (2.2.5-r3)`
        if let Some(rest) = line.strip_prefix('(')
            && let Some((_, after)) = rest.split_once(") ")
        {
            let mut words = after.split_whitespace();
            let action = words.next().unwrap_or("");
            let pkg = words.next().unwrap_or("");
            if !pkg.is_empty() {
                let key = PkgKey::new(BackendId::Apk, "apk", PkgScope::System, pkg);
                match action {
                    "Installing" => plan.to_install.push(key),
                    "Upgrading" => plan.to_upgrade.push(key),
                    "Purging" => plan.to_remove.push(key),
                    _ => {}
                }
            }
        }
    }
    let mut in_error = false;
    for raw in stdout.lines().chain(stderr.lines()) {
        let line = raw.trim();
        if line.is_empty() {
            in_error = false;
            continue;
        }
        if line.starts_with("ERROR:") {
            in_error = true;
            if !plan.conflicts.iter().any(|c| c == line) {
                plan.conflicts.push(line.to_owned());
            }
        } else if in_error {
            if let Some(last) = plan.conflicts.last_mut() {
                last.push(' ');
                last.push_str(line);
            }
        } else if line.starts_with("World updated, but the following packages are not removed") {
            plan.warnings.push(line.to_owned());
        }
    }
    plan
}

#[must_use]
pub fn default_apk_source_stamps() -> Vec<SourceStamp> {
    let mut stamps = Vec::new();
    for p in [
        "/lib/apk/db/installed",
        "/etc/apk/world",
        "/etc/apk/repositories",
    ] {
        if let Some(s) = stat_source_stamp(Path::new(p)) {
            stamps.push(s);
        }
    }
    stamps
}

#[derive(Debug, Default)]
pub struct ApkProgressExtractor;

impl ProgressExtractor for ApkProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let observed_at = state.elapsed;
        if trimmed.contains("Installing ") || trimmed.contains("Upgrading ") {
            if let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Install)
                && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
            {
                step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                    label: CompactString::new(trimmed),
                });
            }
            state.last_observation = Some(observed_at);
        } else if trimmed.starts_with("OK:") {
            state.last_observation = Some(observed_at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_alpine_325_outputs() {
        assert_eq!(
            split_apk_name_version("apk-tools-3.0.12-r0"),
            Some(("apk-tools".to_owned(), "3.0.12-r0".to_owned()))
        );
        let upg = parse_apk_upgradable_output(
            "apk-tools-3.0.13-r0 x86_64 {apk-tools} (GPL-2.0-only) [upgradable from: apk-tools-3.0.12-r0]\n",
        );
        assert_eq!(upg.get("apk-tools").map(|s| s.as_str()), Some("3.0.13-r0"));

        let info = parse_apk_info_output(
            "figlet-2.2.5-r3 description:\nProgram for making large letters out of ordinary text\n\nfiglet-2.2.5-r3 webpage:\nhttp://www.figlet.org/\n\nfiglet-2.2.5-r3 installed size:\n633 KiB\n",
        );
        assert_eq!(info.url.as_deref(), Some("http://www.figlet.org/"));
        assert_eq!(info.installed_size, Some(rig_core::ByteSize(633 * 1024)));

        let plan = parse_apk_simulate_output(
            "(1/1) Installing figlet (2.2.5-r3)\nOK: 8878 KiB in 17 packages\n",
            "",
        );
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.to_install[0].name, "figlet");
    }

    #[test]
    fn malformed_and_empty_apk_outputs_never_panic() {
        assert_eq!(split_apk_name_version(""), None);
        assert_eq!(split_apk_name_version("no-version"), None);
        assert_eq!(split_apk_name_version("-r0"), None);
        assert!(parse_apk_upgradable_output("").is_empty());
        assert!(parse_apk_upgradable_output("garbage line\n[upgradable from: ]\n").is_empty());
        let empty_info = parse_apk_info_output("garbage\nno sections here\n");
        assert!(empty_info.url.is_none());
        assert!(empty_info.installed_size.is_none());
        let empty_plan = parse_apk_simulate_output("ERROR: unsatisfiable constraints\n", "bad");
        assert!(empty_plan.to_install.is_empty());
    }

    proptest::proptest! {
        #[test]
        fn prop_apk_parsers_never_panic(s in ".{0,256}") {
            let _ = split_apk_name_version(&s);
            let _ = parse_apk_upgradable_output(&s);
            let _ = parse_apk_info_output(&s);
            let _ = parse_apk_simulate_output(&s, &s);
        }
    }

    #[tokio::test]
    async fn apk_backend_exercises_detect_sync_inspect_plan_build_and_protected() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let script = tmp.path().join("apk");
        fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  --version)
    echo "apk-tools 3.0.12-r0"
    ;;
  list)
    if echo "$*" | grep -q -- --available; then
      echo "figlet-2.2.5-r3 x86_64 {figlet}"
      echo "busybox-1.37.0-r1 x86_64 {busybox}"
    elif echo "$*" | grep -q -- --installed; then
      echo "busybox-1.37.0-r0 x86_64 {busybox}"
      echo "musl-1.2.5-r0 x86_64 {musl}"
    elif echo "$*" | grep -q -- --upgradable; then
      echo "busybox-1.37.0-r1 x86_64 {busybox} [upgradable from: busybox-1.37.0-r0]"
    fi
    ;;
  info)
    echo "figlet-2.2.5-r3 description:"
    echo "ASCII banners"
    echo ""
    echo "figlet-2.2.5-r3 webpage:"
    echo "https://www.figlet.org/"
    echo ""
    echo "figlet-2.2.5-r3 installed size:"
    echo "633 KiB"
    ;;
  add)
    if echo "$*" | grep -q badpkg; then
      echo "ERROR: unable to select packages:" >&2
      echo "  badpkg (no such package)" >&2
      exit 1
    fi
    echo "(1/1) Installing figlet (2.2.5-r3)"
    echo "OK: 1 MiB in 2 packages"
    ;;
  del)
    echo "(1/1) Purging figlet (2.2.5-r3)"
    echo "World updated, but the following packages are not removed due to dependencies: musl"
    ;;
  upgrade)
    echo "(1/1) Upgrading busybox (1.37.0-r0 -> 1.37.0-r1)"
    ;;
  *)
    exit 2
    ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let backend = ApkBackend::new(ApkBackendConfig {
            apk_bin: script,
            lock_path: tmp.path().join("lock"),
            extra_protected: vec!["custom-crit".to_owned()],
        });
        let cancel = CancellationToken::new();
        let ctx = QueryContext::new();

        assert_eq!(backend.id(), BackendId::Apk);
        assert!(backend.capabilities().supports_dry_run_solver);

        let det = backend.detect(&cancel).await;
        assert!(det.available);
        assert_eq!(det.version.as_deref(), Some("apk-tools 3.0.12-r0"));

        let snap = backend.sync_snapshot(&ctx, &cancel).await.unwrap();
        assert_eq!(snap.id, BackendId::Apk);
        assert!(
            snap.packages
                .iter()
                .any(|p| p.key.name == "busybox" && p.has_update)
        );
        assert!(
            snap.packages
                .iter()
                .any(|p| p.key.name == "musl" && p.installed)
        );
        assert!(
            snap.packages
                .iter()
                .any(|p| p.key.name == "figlet" && !p.installed)
        );

        let protected = backend.protected_packages(&snap.packages);
        assert!(protected.iter().any(|k| k.name == "busybox"));
        assert!(protected.iter().any(|k| k.name == "musl"));

        let figlet_key = PkgKey::new(BackendId::Apk, "apk", PkgScope::System, "figlet");
        let detail = backend.inspect(&figlet_key, &cancel).await.unwrap();
        assert_eq!(detail.url.as_deref(), Some("https://www.figlet.org/"));

        // Mixed install + remove rejected.
        let mixed = backend
            .plan_tx(
                &TxRequest {
                    install: vec![figlet_key.clone()],
                    remove: vec![figlet_key.clone()],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!mixed.conflicts.is_empty());

        // Empty request returns empty plan.
        let empty = backend
            .plan_tx(&TxRequest::default(), &cancel)
            .await
            .unwrap();
        assert!(empty.to_install.is_empty());

        // Install, failing install, remove, and upgrade plans.
        let inst_plan = backend
            .plan_tx(
                &TxRequest {
                    install: vec![figlet_key.clone()],
                    remove: Vec::new(),
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(inst_plan.to_install.len(), 1);

        let bad_plan = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Apk,
                        "apk",
                        PkgScope::System,
                        "badpkg",
                    )],
                    remove: Vec::new(),
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!bad_plan.conflicts.is_empty());

        let rm_plan = backend
            .plan_tx(
                &TxRequest {
                    install: Vec::new(),
                    remove: vec![figlet_key.clone()],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(rm_plan.to_remove.len(), 1);
        assert_eq!(rm_plan.warnings.len(), 1);

        let upg_plan = backend
            .plan_tx(
                &TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(upg_plan.to_upgrade.len(), 1);

        let cmd_inst = backend.build_tx_command(
            &inst_plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(cmd_inst.args[0], "add");
        assert!(cmd_inst.args.contains(&"--no-progress".to_owned()));

        let cmd_rm = backend.build_tx_command(&rm_plan, &ExecOpts::default());
        assert_eq!(cmd_rm.args[0], "del");

        let cmd_upg = backend.build_tx_command(
            &upg_plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(cmd_upg.args[0], "upgrade");

        let mut ext = backend.make_progress_extractor();
        let mut pstate = ProgressState::new(Some(1));
        ext.observe_line("(1/1) Installing figlet (2.2.5-r3)", &mut pstate);
        assert!(pstate.last_observation.is_some());
        ext.observe_line("OK: 1 MiB in 2 packages", &mut pstate);
        ext.observe_line("   ", &mut pstate);
        assert!(matches!(backend.check_locks(), LockStatus::Unlocked));
    }
}
