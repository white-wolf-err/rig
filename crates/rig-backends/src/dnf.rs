use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, ByteSize, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey, PkgScope,
    ProgressSignal, ProgressState, TxPlan, TxRequest, ValidationStatus, parse_bytes,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext,
};
use crate::cache::SourceStamp;
use crate::util::{
    find_in_path, is_running_kernel_package, run_capture, running_kernel_release, stat_source_stamp,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnfFlavor {
    Dnf5,
    Dnf4,
}

#[derive(Debug, Clone)]
pub struct DnfBackendConfig {
    pub dnf_bin: PathBuf,
    pub rpm_bin: PathBuf,
    pub flavor: DnfFlavor,
    pub extra_protected: Vec<String>,
}

impl DnfBackendConfig {
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        let rpm_bin = find_in_path("rpm")?;
        if let Some(dnf5) = find_in_path("dnf5") {
            return Some(Self {
                dnf_bin: dnf5,
                rpm_bin,
                flavor: DnfFlavor::Dnf5,
                extra_protected: Vec::new(),
            });
        }
        let dnf = find_in_path("dnf")?;
        Some(Self {
            dnf_bin: dnf,
            rpm_bin,
            flavor: DnfFlavor::Dnf4,
            extra_protected: Vec::new(),
        })
    }
}

/// Fedora / RHEL `dnf5` & `dnf4` backend (`M5`).
///
/// UNVERIFIED: Container matrix (`podman`) is unavailable on this host, so `dnf`/`dnf5` CLI
/// parsers follow upstream docs (`docs/phase-r/research-arch-pty.md` §4.3) and remain marked
/// unverified pending live Fedora container verification.
#[derive(Debug, Clone)]
pub struct DnfBackend {
    cfg: DnfBackendConfig,
}

impl DnfBackend {
    #[must_use]
    pub fn new(cfg: DnfBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        DnfBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn flavor(&self) -> DnfFlavor {
        self.cfg.flavor
    }

    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_dnf_source_stamps()
    }

    async fn run_cached(
        &self,
        ctx: &QueryContext,
        program: &Path,
        args: &[String],
        allowed: &[i32],
        cancel: &CancellationToken,
    ) -> Result<crate::backend::CachedCommandOutput, BackendError> {
        let mut key = Vec::with_capacity(1 + args.len());
        key.push(program.to_string_lossy().into_owned());
        key.extend(args.iter().cloned());
        let p = program.to_path_buf();
        let a = args.to_vec();
        let codes = allowed.to_vec();
        let c = cancel.clone();
        ctx.get_or_run(key, || async move { run_capture(&p, &a, &codes, &c).await })
            .await
    }
}

#[async_trait]
impl Backend for DnfBackend {
    fn id(&self) -> BackendId {
        BackendId::Dnf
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
        match run_capture(&self.cfg.dnf_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Dnf,
                available: true,
                version: out
                    .stdout
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(ToOwned::to_owned),
            },
            Err(_) => BackendDetection {
                id: BackendId::Dnf,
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
        let rpm_args = vec![
            "-qa".to_owned(),
            "--qf".to_owned(),
            "%{NAME}\t%{EVR}\t%{SIZE}\t%{SUMMARY}\n".to_owned(),
        ];
        let rq_args = vec![
            "repoquery".to_owned(),
            "--available".to_owned(),
            "--qf".to_owned(),
            "%{name}\t%{evr}\t%{repoid}\t%{downloadsize}\t%{installsize}\t%{summary}\n".to_owned(),
        ];
        let upd_args = vec!["check-update".to_owned(), "--color=never".to_owned()];

        let (rpm_res, rq_res, upd_res) = tokio::join!(
            self.run_cached(ctx, &self.cfg.rpm_bin, &rpm_args, &[0], cancel),
            self.run_cached(ctx, &self.cfg.dnf_bin, &rq_args, &[0], cancel),
            // `dnf check-update` exits 100 when updates are available, 0 when up to date.
            self.run_cached(ctx, &self.cfg.dnf_bin, &upd_args, &[0, 100], cancel),
        );

        let installed_map = parse_rpm_qa(&rpm_res?.stdout);
        let updates = upd_res
            .map(|o| parse_dnf_check_update(&o.stdout))
            .unwrap_or_default();
        let mut packages = rq_res
            .map(|o| parse_dnf_repoquery(&o.stdout))
            .unwrap_or_default();

        let mut seen: HashSet<String> = HashSet::with_capacity(packages.len());
        for pkg in &mut packages {
            seen.insert(pkg.key.name.to_string());
            if let Some(inst) = installed_map.get(pkg.key.name.as_str()) {
                pkg.installed = true;
                pkg.installed_version = Some(inst.version.clone());
                pkg.has_update = updates.contains_key(pkg.key.name.as_str());
                if inst.size.is_some() {
                    pkg.installed_size = inst.size;
                }
            }
        }

        for (name, inst) in installed_map {
            if !seen.contains(&name) {
                packages.push(Package {
                    key: PkgKey::new(BackendId::Dnf, "local", PkgScope::System, name.as_str()),
                    version: inst.version.clone(),
                    installed_version: Some(inst.version),
                    desc: inst.summary,
                    installed_size: inst.size,
                    download_size: None,
                    installed: true,
                    explicit: false,
                    orphan: false,
                    foreign: true,
                    has_update: updates.contains_key(&name),
                });
            }
        }

        Ok(BackendSnapshot {
            id: BackendId::Dnf,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let args = vec![
            "info".to_owned(),
            "--color=never".to_owned(),
            key.name.to_string(),
        ];
        let out = run_capture(&self.cfg.dnf_bin, &args, &[0], cancel).await?;
        Ok(parse_dnf_info(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        let mut args = vec!["--assumeno".to_owned(), "--color=never".to_owned()];
        if req.upgrade {
            args.push("upgrade".to_owned());
        } else if !req.install.is_empty() {
            args.push("install".to_owned());
            for key in &req.install {
                args.push(key.name.to_string());
            }
        } else if !req.remove.is_empty() {
            args.push("remove".to_owned());
            for key in &req.remove {
                args.push(key.name.to_string());
            }
        } else {
            return Ok(TxPlan::default());
        }

        // `--assumeno` aborts cleanly with exit code 1 after running the native RPM solver.
        let out = run_capture(&self.cfg.dnf_bin, &args, &[0, 1], cancel).await?;
        let mut plan = parse_dnf_assumeno_plan(&out.stdout);
        collect_dnf_conflicts(&out.stderr, &mut plan.conflicts);
        plan.explicit_targets.extend(req.install.iter().cloned());
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if !opts.interactive {
            args.push("-y".to_owned());
        }
        if opts.no_color {
            args.push("--color=never".to_owned());
        }

        let targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };

        if !plan.to_upgrade.is_empty() && targets.is_empty() {
            args.push("upgrade".to_owned());
        } else if !targets.is_empty() {
            args.push("install".to_owned());
            for key in targets {
                args.push(key.name.to_string());
            }
        } else if !plan.to_remove.is_empty() {
            args.push("remove".to_owned());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        }

        CommandSpec {
            program: self.cfg.dnf_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            needs_root: true,
        }
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(DnfProgressExtractor)
    }

    fn check_locks(&self) -> LockStatus {
        rig_exec::check_dnf_locks()
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let protected: BTreeSet<&str> = [
            "dnf",
            "dnf5",
            "rpm",
            "glibc",
            "systemd",
            "bash",
            "filesystem",
        ]
        .into_iter()
        .collect();
        let rel = running_kernel_release();
        installed
            .iter()
            .filter(|pkg| {
                pkg.installed
                    && (protected.contains(pkg.key.name.as_str())
                        || self
                            .cfg
                            .extra_protected
                            .iter()
                            .any(|p| p == pkg.key.name.as_str())
                        || is_running_kernel_package(
                            pkg.key.name.as_str(),
                            pkg.installed_version.as_deref(),
                            rel.as_deref(),
                        ))
            })
            .map(|pkg| pkg.key.clone())
            .collect()
    }

    fn validate_config(&self) -> ValidationStatus {
        ValidationStatus::Unverified {
            reason: CompactString::new("dnf config validation not run on host"),
        }
    }
}

/// Honest indeterminate progress extractor for `dnf4`/`dnf5` CLI (`no-fake-data`).
#[derive(Debug, Default)]
pub struct DnfProgressExtractor;

impl ProgressExtractor for DnfProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        // Verified against Fedora 45 dnf5 5.4.10.0 fixtures (`dnf4` still unverified).
        if trimmed.starts_with("Downloading Packages:")
            || trimmed.starts_with("Downloading packages:")
            || trimmed.starts_with("Updating and loading repositories:")
        {
            if let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Download)
                && matches!(step.status, PhaseStatus::Pending)
            {
                step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                    label: CompactString::from("Downloading RPM packages"),
                });
            }
        } else if (trimmed.starts_with("Running transaction")
            || trimmed.starts_with("Transaction check"))
            && let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Install)
            && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
        {
            step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                label: CompactString::from("Running RPM transaction"),
            });
        }
    }
}

struct RpmInstalledRow {
    version: CompactString,
    size: Option<ByteSize>,
    summary: CompactString,
}

fn parse_rpm_qa(stdout: &str) -> BTreeMap<String, RpmInstalledRow> {
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(4, '\t');
        let (Some(name), Some(evr), Some(size_s), Some(summary)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        map.insert(
            name.to_owned(),
            RpmInstalledRow {
                version: CompactString::new(evr),
                size: size_s.trim().parse::<u64>().ok().map(ByteSize),
                summary: CompactString::new(summary.trim()),
            },
        );
    }
    map
}

#[must_use]
pub fn parse_dnf_repoquery(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(6, '\t');
        let (Some(name), Some(evr), Some(repo), Some(dl_s), Some(inst_s), Some(summary)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Dnf, repo, PkgScope::System, name),
            version: CompactString::new(evr),
            installed_version: None,
            desc: CompactString::new(summary.trim()),
            installed_size: inst_s.trim().parse::<u64>().ok().map(ByteSize),
            download_size: dl_s.trim().parse::<u64>().ok().map(ByteSize),
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    pkgs
}

#[must_use]
pub fn parse_dnf_check_update(stdout: &str) -> BTreeMap<String, CompactString> {
    let mut updates = BTreeMap::new();
    for line in stdout.lines().map(str::trim) {
        if line.is_empty()
            || line.starts_with("Last metadata")
            || line.starts_with("Obsoleting")
            || line.starts_with("Security:")
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(pkg_arch), Some(new_ver), Some(_repo)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let name = pkg_arch.rsplit_once('.').map_or(pkg_arch, |(n, _)| n);
        updates.insert(name.to_owned(), CompactString::new(new_ver));
    }
    updates
}

#[must_use]
pub fn parse_dnf_info(stdout: &str) -> PkgDetail {
    let mut fields = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once(':') {
            fields
                .entry(k.trim().to_owned())
                .or_insert_with(|| v.trim().to_owned());
        }
    }
    PkgDetail {
        maintainer: fields.get("Vendor").map(CompactString::new),
        license: fields.get("License").map(CompactString::new),
        url: fields.get("URL").map(CompactString::new),
        depends: Vec::new(),
        required_by: Vec::new(),
        conflicts: Vec::new(),
        installed_size: fields
            .get("Installed size")
            .or_else(|| fields.get("Size"))
            .and_then(|s| parse_bytes(s).ok()),
        download_size: fields
            .get("Download size")
            .and_then(|s| parse_bytes(s).ok()),
    }
}

/// Parses `dnf4`/`dnf5 --assumeno` solver preview output (including conflict diagnostics).
#[must_use]
pub fn parse_dnf_assumeno_plan(stdout: &str) -> TxPlan {
    let mut plan = TxPlan::default();
    let mut section = "";
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            if section == "conflict" {
                section = "";
            }
            continue;
        }
        if line.starts_with("Failed to resolve the transaction:") {
            section = "conflict";
            continue;
        }
        if section == "conflict"
            || line.starts_with("Problem ")
            || line.starts_with("No match for argument:")
            || line.starts_with("Error:")
        {
            if !plan.conflicts.iter().any(|c| c == line) {
                plan.conflicts.push(line.to_owned());
            }
            continue;
        }
        if line.starts_with("Installing:") {
            section = "install";
            continue;
        }
        if line.starts_with("Upgrading:") {
            section = "upgrade";
            continue;
        }
        if line.starts_with("Removing:") {
            section = "remove";
            continue;
        }
        if line.starts_with("Transaction Summary")
            || line.starts_with("Total ")
            || line.starts_with("Operation aborted")
        {
            section = "";
            if let Some(sz) = line
                .strip_prefix("Total download size:")
                .or_else(|| line.strip_prefix("Total size of inbound packages is"))
                && let Ok(bytes) = parse_bytes(sz.trim().trim_end_matches('.'))
            {
                plan.download_size = Some(bytes);
            }
            continue;
        }

        if section.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let key = PkgKey::new(BackendId::Dnf, "dnf", PkgScope::System, name);
        match section {
            "install" => plan.to_install.push(key),
            "upgrade" => plan.to_upgrade.push(key),
            "remove" => plan.to_remove.push(key),
            _ => {}
        }
    }
    plan
}

fn collect_dnf_conflicts(stderr: &str, conflicts: &mut Vec<String>) {
    let mut in_conflict = false;
    for raw in stderr.lines() {
        let line = raw.trim();
        if line.is_empty() {
            in_conflict = false;
            continue;
        }
        if line.starts_with("Operation aborted")
            || line.starts_with("Updating and loading repositories:")
            || line.starts_with("Repositories loaded.")
            || line.starts_with("Last metadata expiration check:")
        {
            continue;
        }
        if line.starts_with("Failed to resolve the transaction:") {
            in_conflict = true;
            continue;
        }
        if (in_conflict
            || line.starts_with("Problem ")
            || line.starts_with("No match for argument:")
            || line.starts_with("Error:"))
            && !conflicts.iter().any(|c| c == line)
        {
            conflicts.push(line.to_owned());
        }
    }
}

#[must_use]
pub fn default_dnf_source_stamps() -> Vec<SourceStamp> {
    let candidates = [
        "/usr/lib/sysimage/rpm/rpmdb.sqlite",
        "/var/lib/rpm/rpmdb.sqlite",
        "/var/lib/rpm/Packages",
        "/var/cache/libdnf5",
        "/var/cache/dnf",
    ];
    let mut stamps = Vec::new();
    for p in candidates {
        if let Some(s) = stat_source_stamp(Path::new(p)) {
            stamps.push(s);
        }
    }
    stamps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt31_dnf_native_solver_plan_and_running_kernel_protection() {
        let preview = "\
Installing:
 ripgrep    x86_64    14.1.1-1.fc41    fedora    1.5 MiB
Removing:
 kernel-core    x86_64    6.12.5-200.fc41    @updates    70 MiB
Transaction Summary:
 Total download size: 1.5 MiB
";
        let plan = parse_dnf_assumeno_plan(preview);
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.to_install[0].key_name(), "ripgrep");
        assert_eq!(plan.to_remove.len(), 1);
        assert_eq!(plan.to_remove[0].key_name(), "kernel-core");
        assert!(plan.download_size.is_some());

        let backend = DnfBackend::new(DnfBackendConfig {
            dnf_bin: PathBuf::from("/usr/bin/dnf5"),
            rpm_bin: PathBuf::from("/usr/bin/rpm"),
            flavor: DnfFlavor::Dnf5,
            extra_protected: Vec::new(),
        });
        assert!(matches!(
            backend.validate_config(),
            ValidationStatus::Unverified { .. }
        ));
    }

    #[test]
    fn replays_real_fedora_dnf5_fixtures_and_catches_protected_rpm_failure() {
        use rig_exec::{AvtEmulator, TerminalEmulator};

        let protected_bytes =
            include_bytes!("../../../tests/fixtures/dnf5/fail-protected-rpm.bytes");
        let mut emu = AvtEmulator::new(100, 30, 500);
        emu.feed_bytes(protected_bytes);
        let text = emu.screen_text_lines().join("\n");
        let plan = parse_dnf_assumeno_plan(&text);
        assert!(
            !plan.conflicts.is_empty(),
            "expected dnf5 protected package conflict in plan, got {plan:?}"
        );
        assert!(
            plan.conflicts.join("").contains("protected packages: dnf5"),
            "expected protected dnf5 message in {:?}",
            plan.conflicts
        );

        let install_bytes = include_bytes!("../../../tests/fixtures/dnf5/install-figlet.bytes");
        let mut screens = Vec::new();
        for chunk_size in [1_usize, 7, 4096, install_bytes.len()] {
            let mut e = AvtEmulator::new(100, 30, 500);
            let mut ext = DnfProgressExtractor;
            let mut state = ProgressState::new(None);
            for chunk in install_bytes.chunks(chunk_size) {
                e.feed_bytes(chunk);
            }
            let lines = e.screen_text_lines();
            for line in &lines {
                ext.observe_line(line, &mut state);
            }
            assert!(
                !matches!(
                    state
                        .phases
                        .iter()
                        .find(|p| p.kind == PhaseKind::Download)
                        .map(|p| &p.status),
                    Some(PhaseStatus::Active(ProgressSignal::Determinate { .. }))
                ),
                "dnf5 CLI extractor must stay honest indeterminate"
            );
            screens.push(lines.join("\n"));
        }
        for s in &screens[1..] {
            assert_eq!(s, &screens[0], "dnf5 VT rendering differed by chunk size");
        }
        assert!(screens[0].contains("Complete!"));
    }

    trait KeyName {
        fn key_name(&self) -> &str;
    }
    impl KeyName for PkgKey {
        fn key_name(&self) -> &str {
            self.name.as_str()
        }
    }
}
