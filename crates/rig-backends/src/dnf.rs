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
/// Verified against Fedora 45 `dnf5` (`5.4.10.0`) rootless `podman` fixtures under
/// `tests/fixtures/dnf5/`. `dnf4` CLI branches remain marked UNVERIFIED pending live capture.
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
        let rq_args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec![
                "repoquery".to_owned(),
                "--available".to_owned(),
                "--qf".to_owned(),
                "%{name}\t%{evr}\t%{repoid}\t%{downloadsize}\t%{installsize}\t%{summary}\n"
                    .to_owned(),
            ],
            // UNVERIFIED: dnf4 repoquery `--qf` tags and output format have no recorded fixture yet.
            DnfFlavor::Dnf4 => vec![
                "repoquery".to_owned(),
                "--color=never".to_owned(),
                "--available".to_owned(),
                "--qf".to_owned(),
                "%{name}\t%{evr}\t%{repoid}\t%{downloadsize}\t%{installsize}\t%{summary}\n"
                    .to_owned(),
            ],
        };
        let upd_args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec!["check-update".to_owned(), "--color=never".to_owned()],
            // UNVERIFIED: dnf4 `check-update` output format has no recorded fixture yet.
            DnfFlavor::Dnf4 => vec!["check-update".to_owned(), "--color=never".to_owned()],
        };

        let (rpm_res, rq_res, upd_res) = tokio::join!(
            self.run_cached(ctx, &self.cfg.rpm_bin, &rpm_args, &[0], cancel),
            self.run_cached(ctx, &self.cfg.dnf_bin, &rq_args, &[0], cancel),
            // `dnf check-update` exits 100 when updates are available, 0 when up to date.
            self.run_cached(ctx, &self.cfg.dnf_bin, &upd_args, &[0, 100], cancel),
        );

        let installed_map = parse_rpm_qa(&rpm_res?.stdout);
        let updates = parse_dnf_check_update(&upd_res?.stdout);
        let mut packages = parse_dnf_repoquery(&rq_res?.stdout);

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
        let args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec![
                "info".to_owned(),
                "--color=never".to_owned(),
                key.name.to_string(),
            ],
            // UNVERIFIED: dnf4 `info` output format has no recorded fixture yet.
            DnfFlavor::Dnf4 => vec![
                "info".to_owned(),
                "--color=never".to_owned(),
                key.name.to_string(),
            ],
        };
        let out = run_capture(&self.cfg.dnf_bin, &args, &[0], cancel).await?;
        Ok(parse_dnf_info(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            let mut plan = TxPlan::default();
            plan.conflicts.push(
                "Mixed install/upgrade and remove in a single dnf transaction are not supported; run them as separate transactions.".to_owned(),
            );
            return Ok(plan);
        }

        let mut args = Vec::new();
        let subcmd = if req.upgrade {
            "upgrade"
        } else if !req.install.is_empty() {
            "install"
        } else if !req.remove.is_empty() {
            "remove"
        } else {
            return Ok(TxPlan::default());
        };

        match self.cfg.flavor {
            DnfFlavor::Dnf5 => {
                // Matches verified Fedora 45 fixture invocation (`dnf5 remove --assumeno rpm`).
                args.push(subcmd.to_owned());
                args.push("--assumeno".to_owned());
                args.push("--color=never".to_owned());
            }
            DnfFlavor::Dnf4 => {
                // UNVERIFIED: dnf4 `--assumeno` solver output has no recorded fixture yet.
                args.push("--assumeno".to_owned());
                args.push("--color=never".to_owned());
                args.push(subcmd.to_owned());
            }
        }
        if !req.upgrade {
            let targets = if !req.install.is_empty() {
                &req.install
            } else {
                &req.remove
            };
            for key in targets {
                args.push(key.name.to_string());
            }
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
        match self.cfg.flavor {
            DnfFlavor::Dnf5 => {
                if !opts.interactive {
                    args.push("-y".to_owned());
                }
                if opts.no_color {
                    args.push("--color=never".to_owned());
                }
            }
            DnfFlavor::Dnf4 => {
                // UNVERIFIED: dnf4 transaction CLI flags have no recorded fixture yet.
                if !opts.interactive {
                    args.push("-y".to_owned());
                }
                if opts.no_color {
                    args.push("--color=never".to_owned());
                }
            }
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
        let repo_name = if repo.trim().is_empty() {
            "dnf"
        } else {
            repo.trim()
        };
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Dnf, repo_name, PkgScope::System, name),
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
    const KNOWN_KEYS: &[&str] = &[
        "Name",
        "Epoch",
        "Version",
        "Release",
        "Architecture",
        "Download size",
        "Installed size",
        "Size",
        "Source",
        "Repository",
        "From repo",
        "Summary",
        "URL",
        "License",
        "Description",
        "Vendor",
        "Packager",
        "Provides",
        "Requires",
        "Conflicts",
        "Replaces",
        "Obsoletes",
    ];
    const LIST_KEYS: &[&str] = &["Provides", "Requires", "Conflicts", "Replaces", "Obsoletes"];

    let mut fields: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut current_key: Option<&'static str> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            if !fields.is_empty() {
                break;
            }
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(k) = current_key
                && LIST_KEYS.contains(&k)
                && let Some(existing) = fields.get_mut(k)
            {
                let cont = line.trim_start();
                let cont = cont.strip_prefix(':').map_or(cont, str::trim_start).trim();
                if !cont.is_empty() {
                    if !existing.is_empty() {
                        existing.push('\n');
                    }
                    existing.push_str(cont);
                }
            }
            continue;
        }
        if let Some((raw_k, raw_v)) = line.split_once(':') {
            let trimmed_k = raw_k.trim();
            if let Some(&canonical) = KNOWN_KEYS
                .iter()
                .find(|k| k.eq_ignore_ascii_case(trimmed_k))
            {
                fields
                    .entry(canonical)
                    .or_insert_with(|| raw_v.trim().to_owned());
                current_key = Some(canonical);
            } else {
                current_key = None;
            }
        }
    }

    let replaces = split_dnf_list(fields.get("Replaces").or_else(|| fields.get("Obsoletes")));
    PkgDetail {
        maintainer: fields
            .get("Vendor")
            .or_else(|| fields.get("Packager"))
            .map(CompactString::new),
        license: fields.get("License").map(CompactString::new),
        url: fields.get("URL").map(CompactString::new),
        architecture: fields.get("Architecture").map(CompactString::new),
        provides: split_dnf_list(fields.get("Provides")),
        depends: split_dnf_list(fields.get("Requires")),
        required_by: Vec::new(),
        conflicts: split_dnf_list(fields.get("Conflicts")),
        replaces,
        installed_size: fields
            .get("Installed size")
            .or_else(|| fields.get("Size"))
            .and_then(|s| parse_bytes(s).ok()),
        download_size: fields
            .get("Download size")
            .and_then(|s| parse_bytes(s).ok()),
        ..PkgDetail::default()
    }
}

fn split_dnf_list(val: Option<&String>) -> Vec<CompactString> {
    let Some(s) = val else {
        return Vec::new();
    };
    s.split(['\n', ','])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(CompactString::new)
        .collect()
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
        let _arch = parts.next();
        let _ver = parts.next();
        let repo = parts
            .next()
            .map(|r| r.strip_prefix('@').unwrap_or(r))
            .filter(|r| !r.is_empty())
            .unwrap_or("dnf");
        let key = PkgKey::new(BackendId::Dnf, repo, PkgScope::System, name);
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
        assert_eq!(plan.to_install[0].repo, "fedora");
        assert_eq!(plan.to_remove.len(), 1);
        assert_eq!(plan.to_remove[0].key_name(), "kernel-core");
        assert_eq!(plan.to_remove[0].repo, "updates");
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
        let mut protected_screens = Vec::new();
        for chunk_size in [1_usize, 7, 4096, protected_bytes.len()] {
            let mut emu = AvtEmulator::new(100, 30, 500);
            for chunk in protected_bytes.chunks(chunk_size) {
                emu.feed_bytes(chunk);
            }
            protected_screens.push(emu.screen_text_lines().join("\n"));
        }
        for s in &protected_screens[1..] {
            assert_eq!(s, &protected_screens[0]);
        }
        let plan = parse_dnf_assumeno_plan(&protected_screens[0]);
        assert!(
            !plan.conflicts.is_empty(),
            "expected dnf5 protected package conflict in plan, got {plan:?}"
        );
        assert!(
            plan.conflicts.join("").contains("protected packages: dnf5"),
            "expected protected dnf5 message in {:?}",
            plan.conflicts
        );

        let not_found_bytes = include_bytes!("../../../tests/fixtures/dnf5/fail-not-found.bytes");
        let mut nf_screens = Vec::new();
        for chunk_size in [1_usize, 7, 4096, not_found_bytes.len()] {
            let mut emu = AvtEmulator::new(100, 30, 500);
            for chunk in not_found_bytes.chunks(chunk_size) {
                emu.feed_bytes(chunk);
            }
            nf_screens.push(emu.screen_text_lines().join("\n"));
        }
        for s in &nf_screens[1..] {
            assert_eq!(s, &nf_screens[0]);
        }
        let nf_plan = parse_dnf_assumeno_plan(&nf_screens[0]);
        assert!(
            nf_plan
                .conflicts
                .iter()
                .any(|c| c.contains("No match for argument: definitely-nonexistent-rig-pkg")),
            "expected not-found conflict in {:?}",
            nf_plan.conflicts
        );

        let tx_cases: &[(&[u8], &str)] = &[
            (
                include_bytes!("../../../tests/fixtures/dnf5/install-figlet.bytes"),
                "Complete!",
            ),
            (
                include_bytes!("../../../tests/fixtures/dnf5/remove-figlet.bytes"),
                "Complete!",
            ),
        ];
        for (bytes, expected) in tx_cases {
            let mut screens = Vec::new();
            for chunk_size in [1_usize, 7, 4096, bytes.len()] {
                let mut e = AvtEmulator::new(100, 30, 500);
                let mut ext = DnfProgressExtractor;
                let mut state = ProgressState::new(None);
                for chunk in bytes.chunks(chunk_size) {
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
                assert!(
                    !matches!(
                        state
                            .phases
                            .iter()
                            .find(|p| p.kind == PhaseKind::Install)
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
            assert!(screens[0].contains(expected));
        }
    }

    #[test]
    fn parse_dnf_info_ignores_description_colons_and_second_stanza() {
        let raw = "\
Name            : figlet
Architecture    : x86_64
Version         : 2.2.5
Download size   : 139.2 KiB
Installed size  : 668.7 KiB
URL             : https://example.org/figlet
License         : BSD-3-Clause
Vendor          : Fedora Project
Provides        : figlet = 2.2.5, figlet(x86-64)
Requires        : libc.so.6()(64bit)
                : rtld(GNU_HASH)
Conflicts       : figlet-legacy
Replaces        : figlet-old
Description     : Prints large letters:
                : See https://example.org/docs for details.
                : License: ignore-this-line

Name            : other
License         : GPL-2.0
";
        let detail = parse_dnf_info(raw);
        assert_eq!(detail.url.as_deref(), Some("https://example.org/figlet"));
        assert_eq!(detail.license.as_deref(), Some("BSD-3-Clause"));
        assert_eq!(detail.maintainer.as_deref(), Some("Fedora Project"));
        assert_eq!(
            detail.provides,
            vec![
                CompactString::from("figlet = 2.2.5"),
                CompactString::from("figlet(x86-64)"),
            ]
        );
        assert_eq!(
            detail.depends,
            vec![
                CompactString::from("libc.so.6()(64bit)"),
                CompactString::from("rtld(GNU_HASH)"),
            ]
        );
        assert_eq!(detail.conflicts, vec![CompactString::from("figlet-legacy")]);
        assert_eq!(detail.replaces, vec![CompactString::from("figlet-old")]);
        assert!(detail.download_size.is_some());
        assert!(detail.installed_size.is_some());
    }

    #[tokio::test]
    async fn sync_snapshot_handles_exit_100_and_propagates_repoquery_error() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let rpm = dir.path().join("rpm");
        fs::write(
            &rpm,
            "#!/bin/sh\necho 'figlet\t2.2.5\t1024\tASCII banners'\n",
        )
        .unwrap();
        let dnf_ok = dir.path().join("dnf-ok");
        fs::write(
            &dnf_ok,
            r#"#!/bin/sh
case "$1" in
  repoquery)
    echo "figlet	2.2.5	fedora	512	1024	ASCII banners"
    exit 0
    ;;
  check-update)
    echo "figlet.x86_64 2.2.6-1.fc45 updates"
    exit 100
    ;;
esac
exit 1
"#,
        )
        .unwrap();
        let dnf_fail = dir.path().join("dnf-fail");
        fs::write(
            &dnf_fail,
            "#!/bin/sh\ncase \"$1\" in\n  repoquery) exit 1 ;;\n  check-update) exit 0 ;;\nesac\n",
        )
        .unwrap();
        for p in [&rpm, &dnf_ok, &dnf_fail] {
            let mut perms = fs::metadata(p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(p, perms).unwrap();
        }

        let ok_backend = DnfBackend::new(DnfBackendConfig {
            dnf_bin: dnf_ok,
            rpm_bin: rpm.clone(),
            flavor: DnfFlavor::Dnf5,
            extra_protected: Vec::new(),
        });
        let snap = ok_backend
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await
            .expect("exit 100 snapshot");
        assert_eq!(snap.packages.len(), 1);
        assert_eq!(snap.packages[0].key.repo, "fedora");
        assert!(snap.packages[0].has_update);

        let fail_backend = DnfBackend::new(DnfBackendConfig {
            dnf_bin: dnf_fail,
            rpm_bin: rpm,
            flavor: DnfFlavor::Dnf4,
            extra_protected: Vec::new(),
        });
        let err = fail_backend
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await;
        assert!(matches!(err, Err(BackendError::Command(_))));

        let mixed = fail_backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(BackendId::Dnf, "fedora", PkgScope::System, "a")],
                    remove: vec![PkgKey::new(BackendId::Dnf, "local", PkgScope::System, "b")],
                    upgrade: false,
                },
                &CancellationToken::new(),
            )
            .await
            .expect("mixed plan");
        assert!(!mixed.conflicts.is_empty());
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
