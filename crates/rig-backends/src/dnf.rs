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
    find_in_path, host_is_offline, is_running_kernel_package, run_capture, running_kernel_release,
    stat_source_stamp,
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
/// Verified against Fedora 45 `dnf5` (`5.4.10.0`) and Rocky Linux 9.9 `dnf4` (`4.14.0`).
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
        let offline = host_is_offline();
        let mut rq_args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec![
                "repoquery".to_owned(),
                "--available".to_owned(),
                "--qf".to_owned(),
                "%{name}\t%{evr}\t%{repoid}\t%{downloadsize}\t%{installsize}\t%{summary}\n"
                    .to_owned(),
            ],
            // Verified on Rocky Linux 9.9 dnf4 4.14.0 (tab-separated output matches dnf5).
            DnfFlavor::Dnf4 => vec![
                "repoquery".to_owned(),
                "--color=never".to_owned(),
                "--available".to_owned(),
                "--qf".to_owned(),
                "%{name}\t%{evr}\t%{repoid}\t%{downloadsize}\t%{installsize}\t%{summary}\n"
                    .to_owned(),
            ],
        };
        let mut upd_args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec!["check-upgrade".to_owned(), "--json".to_owned()],
            // Verified on Rocky Linux 9.9 dnf4 4.14.0.
            DnfFlavor::Dnf4 => vec!["check-update".to_owned(), "--color=never".to_owned()],
        };
        if offline {
            rq_args.insert(0, "--cacheonly".to_owned());
            upd_args.insert(0, "--cacheonly".to_owned());
        }

        let (rpm_res, rq_res, upd_res) = tokio::join!(
            self.run_cached(ctx, &self.cfg.rpm_bin, &rpm_args, &[0], cancel),
            self.run_cached(ctx, &self.cfg.dnf_bin, &rq_args, &[0], cancel),
            // `dnf check-update` exits 100 when updates are available, 0 when up to date.
            self.run_cached(ctx, &self.cfg.dnf_bin, &upd_args, &[0, 100], cancel),
        );

        let installed_map = parse_rpm_qa(&rpm_res?.stdout);
        let updates = match upd_res {
            Ok(out) => match self.cfg.flavor {
                DnfFlavor::Dnf5 => parse_dnf_check_update_json(&out.stdout)
                    .unwrap_or_else(|_| parse_dnf_check_update(&out.stdout)),
                DnfFlavor::Dnf4 => parse_dnf_check_update(&out.stdout),
            },
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) if offline => BTreeMap::new(),
            Err(err) => return Err(err),
        };
        let mut packages = match rq_res {
            Ok(out) => parse_dnf_repoquery(&out.stdout),
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) if offline => Vec::new(),
            Err(err) => return Err(err),
        };
        let running_kernel = running_kernel_release();
        merge_rpm_installed(
            &mut packages,
            installed_map,
            &updates,
            running_kernel.as_deref(),
        );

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
        let mut args = match self.cfg.flavor {
            DnfFlavor::Dnf5 => vec![
                "info".to_owned(),
                "--color=never".to_owned(),
                "--".to_owned(),
                key.name.to_string(),
            ],
            // Verified on Rocky Linux 9.9 dnf4 4.14.0 (`Key : Value` format matches dnf5).
            DnfFlavor::Dnf4 => vec![
                "info".to_owned(),
                "--color=never".to_owned(),
                "--".to_owned(),
                key.name.to_string(),
            ],
        };
        if host_is_offline() {
            args.insert(0, "--cacheonly".to_owned());
        }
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

        // Matches verified Fedora 45 fixture invocation (`dnf5 remove --assumeno rpm`).
        // Subcommand first, options next, then `--` before positional package names.
        // Verified on Rocky Linux 9.9 dnf4 4.14.0 (`dnf install --assumeno --color=never -- jq`).
        args.push(subcmd.to_owned());
        args.push("--assumeno".to_owned());
        args.push("--color=never".to_owned());
        if !req.upgrade {
            let targets = if !req.install.is_empty() {
                &req.install
            } else {
                &req.remove
            };
            args.push("--".to_owned());
            for key in targets {
                args.push(key.name.to_string());
            }
        }

        // `--assumeno` aborts cleanly with exit code 1 after running the native RPM solver.
        let out = run_capture(&self.cfg.dnf_bin, &args, &[0, 1], cancel).await?;
        let mut plan = parse_dnf_assumeno_plan(&out.stdout);
        // `dnf5` writes repository status, size totals, and solver conflicts to stderr when piped.
        parse_dnf_size_lines(&out.stderr, &mut plan);
        collect_dnf_conflicts(&out.stderr, &mut plan.conflicts);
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

        let (subcmd, pkg_targets): (&str, &[PkgKey]) =
            if !plan.to_upgrade.is_empty() && targets.is_empty() {
                ("upgrade", &[])
            } else if !targets.is_empty() {
                ("install", targets)
            } else if !plan.to_remove.is_empty() {
                ("remove", &plan.to_remove)
            } else {
                return CommandSpec {
                    program: self.cfg.dnf_bin.to_string_lossy().into_owned(),
                    args,
                    env: vec![
                        ("LC_ALL".to_owned(), "C".to_owned()),
                        ("LANG".to_owned(), "C".to_owned()),
                    ],
                    needs_root: true,
                };
            };

        // Verified on Rocky Linux 9.9 dnf4 4.14.0 CLI flags.
        args.push(subcmd.to_owned());
        if !opts.interactive {
            args.push("-y".to_owned());
        }
        if opts.no_color {
            args.push("--color=never".to_owned());
        }
        if !pkg_targets.is_empty() {
            args.push("--".to_owned());
            for key in pkg_targets {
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

#[derive(Debug, Clone)]
struct RpmInstalledRow {
    version: CompactString,
    size: Option<ByteSize>,
    summary: CompactString,
}

fn parse_rpm_qa(stdout: &str) -> BTreeMap<String, Vec<RpmInstalledRow>> {
    let mut map: BTreeMap<String, Vec<RpmInstalledRow>> = BTreeMap::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(4, '\t');
        let (Some(name), Some(evr), Some(size_s), Some(summary)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        map.entry(name.to_owned())
            .or_default()
            .push(RpmInstalledRow {
                version: CompactString::new(evr),
                size: size_s.trim().parse::<u64>().ok().map(ByteSize),
                summary: CompactString::new(summary.trim()),
            });
    }
    map
}

fn select_installed_row<'a>(
    name: &str,
    rows: &'a [RpmInstalledRow],
    repo_version: Option<&str>,
    has_repo_with_running_ver: bool,
    kernel_release: Option<&str>,
) -> Option<&'a RpmInstalledRow> {
    let running_row = kernel_release.and_then(|rel| {
        rows.iter()
            .find(|r| is_running_kernel_package(name, Some(r.version.as_str()), Some(rel)))
    });
    if let Some(running) = running_row
        && !has_repo_with_running_ver
    {
        return Some(running);
    }
    if let Some(rv) = repo_version
        && let Some(exact) = rows.iter().find(|r| r.version.as_str() == rv)
    {
        return Some(exact);
    }
    running_row.or_else(|| rows.last())
}

fn merge_rpm_installed(
    packages: &mut Vec<Package>,
    installed_map: BTreeMap<String, Vec<RpmInstalledRow>>,
    updates: &BTreeMap<String, CompactString>,
    kernel_release: Option<&str>,
) {
    let mut repo_has_running_ver: HashSet<String> = HashSet::new();
    if let Some(rel) = kernel_release {
        for pkg in packages.iter() {
            if let Some(rows) = installed_map.get(pkg.key.name.as_str())
                && rows.iter().any(|r| {
                    r.version == pkg.version
                        && is_running_kernel_package(
                            pkg.key.name.as_str(),
                            Some(r.version.as_str()),
                            Some(rel),
                        )
                })
            {
                repo_has_running_ver.insert(pkg.key.name.to_string());
            }
        }
    }

    let mut seen: HashSet<String> = HashSet::with_capacity(packages.len());
    for pkg in packages.iter_mut() {
        seen.insert(pkg.key.name.to_string());
        if let Some(rows) = installed_map.get(pkg.key.name.as_str())
            && let Some(inst) = select_installed_row(
                pkg.key.name.as_str(),
                rows,
                Some(pkg.version.as_str()),
                repo_has_running_ver.contains(pkg.key.name.as_str()),
                kernel_release,
            )
        {
            pkg.installed = true;
            pkg.installed_version = Some(inst.version.clone());
            pkg.has_update = updates.contains_key(pkg.key.name.as_str());
            if inst.size.is_some() {
                pkg.installed_size = inst.size;
            }
        }
    }

    for (name, rows) in installed_map {
        if !seen.contains(&name)
            && let Some(inst) = select_installed_row(&name, &rows, None, false, kernel_release)
        {
            packages.push(Package {
                key: PkgKey::new(BackendId::Dnf, "local", PkgScope::System, name.as_str()),
                version: inst.version.clone(),
                installed_version: Some(inst.version.clone()),
                desc: inst.summary.clone(),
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
}

#[must_use]
pub fn parse_dnf_repoquery(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    let mut seen: HashSet<(CompactString, CompactString, CompactString)> = HashSet::new();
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
        let raw_repo = repo.trim().strip_prefix('@').unwrap_or(repo.trim());
        let repo_name = if raw_repo.is_empty() { "dnf" } else { raw_repo };
        let repo_cs = CompactString::new(repo_name);
        let name_cs = CompactString::new(name);
        let evr_cs = CompactString::new(evr);
        // Deduplicate identical multilib (`x86_64` + `i686`) rows sharing `(repo, name, evr)`
        // while keeping distinct repos or versions (e.g. `fedora/4.2.1` vs `updates/4.2.2`).
        if !seen.insert((repo_cs.clone(), name_cs.clone(), evr_cs.clone())) {
            continue;
        }
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Dnf, repo_cs, PkgScope::System, name_cs),
            version: evr_cs,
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
    let mut in_repo_header = false;
    for line in stdout.lines().map(str::trim) {
        if line.starts_with("Obsoleting") {
            break;
        }
        if line.starts_with("Updating and loading repositories:") {
            in_repo_header = true;
            continue;
        }
        if line.starts_with("Repositories loaded.") {
            in_repo_header = false;
            continue;
        }
        if line.is_empty() {
            in_repo_header = false;
            continue;
        }
        if in_repo_header || line.starts_with("Last metadata") || line.starts_with("Security:") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(pkg_arch), Some(new_ver), Some(_repo), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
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
            section = "";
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
        match line {
            "Installing:" | "Installing dependencies:" | "Installing weak dependencies:" => {
                section = "install";
                continue;
            }
            "Upgrading:" | "Reinstalling:" | "Downgrading:" => {
                section = "upgrade";
                continue;
            }
            "Removing:" | "Removing dependent packages:" | "Removing unused dependencies:" => {
                section = "remove";
                continue;
            }
            _ => {}
        }
        if line.starts_with("Transaction Summary")
            || line.starts_with("Total ")
            || line.starts_with("After this operation,")
            || line.starts_with("Operation aborted")
        {
            section = "";
            parse_dnf_size_line(line, &mut plan);
            continue;
        }

        if section.is_empty() || line.starts_with("replacing ") {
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

fn parse_dnf_size_line(line: &str, plan: &mut TxPlan) {
    if let Some(sz) = line.strip_prefix("Total download size:") {
        if let Ok(bytes) = parse_bytes(sz.trim().trim_end_matches('.')) {
            plan.download_size = Some(bytes);
        }
    } else if let Some(rest) = line.strip_prefix("Total size of inbound packages is") {
        // Prefer the actual `Need to download <sz>.` value when present (accounts for cached RPMs).
        if let Some((_, need_rest)) = rest.split_once("Need to download ") {
            let need_tok = need_rest
                .trim()
                .split(". ")
                .next()
                .unwrap_or("")
                .trim()
                .trim_end_matches('.');
            if let Ok(bytes) = parse_bytes(need_tok) {
                plan.download_size = Some(bytes);
                return;
            }
        }
        let size_tok = rest
            .trim()
            .split(". ")
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches('.');
        if let Ok(bytes) = parse_bytes(size_tok) {
            plan.download_size = Some(bytes);
        }
    } else if let Some(rest) = line.strip_prefix("After this operation,") {
        if let Some((sz, _)) = rest.split_once(" extra will be used") {
            if let Ok(bytes) = parse_bytes(sz.trim()) {
                plan.installed_size_delta = i64::try_from(bytes.as_u64()).ok();
            }
        } else if let Some((sz, _)) = rest.split_once(" will be freed")
            && let Ok(bytes) = parse_bytes(sz.trim())
            && let Ok(pos) = i64::try_from(bytes.as_u64())
        {
            plan.installed_size_delta = Some(-pos);
        }
    }
}

fn parse_dnf_size_lines(text: &str, plan: &mut TxPlan) {
    for raw in text.lines() {
        parse_dnf_size_line(raw.trim(), plan);
    }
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

/// Parses `dnf5 check-upgrade --json` output into `name -> evr` (`B-07`).
/// Handles both `{}` (no upgrades) and section-keyed arrays (e.g. `{"upgrades":[...]}`).
pub fn parse_dnf_check_update_json(
    raw: &str,
) -> Result<BTreeMap<String, CompactString>, serde_json::Error> {
    let val: serde_json::Value = serde_json::from_str(raw.trim())?;
    let mut map = BTreeMap::new();
    let Some(obj) = val.as_object() else {
        return Ok(map);
    };
    for entries in obj.values() {
        let Some(arr) = entries.as_array() else {
            continue;
        };
        for item in arr {
            if let (Some(name), Some(evr)) = (
                item.get("name").and_then(serde_json::Value::as_str),
                item.get("evr").and_then(serde_json::Value::as_str),
            ) && !name.is_empty()
                && !evr.is_empty()
            {
                map.insert(name.to_owned(), CompactString::new(evr));
            }
        }
    }
    Ok(map)
}

#[must_use]
pub fn default_dnf_source_stamps() -> Vec<SourceStamp> {
    let candidates = [
        "/usr/lib/sysimage/rpm/rpmdb.sqlite",
        "/usr/lib/sysimage/rpm/rpmdb.sqlite-wal",
        "/usr/lib/sysimage/rpm/rpmdb.sqlite-shm",
        "/var/lib/rpm/rpmdb.sqlite",
        "/var/lib/rpm/rpmdb.sqlite-wal",
        "/var/lib/rpm/rpmdb.sqlite-shm",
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
            if *expected == "Complete!" && screens[0].contains("Total size of inbound packages is")
            {
                let parsed_plan = parse_dnf_assumeno_plan(&screens[0]);
                assert_eq!(parsed_plan.to_install.len(), 1);
                assert_eq!(parsed_plan.to_install[0].name.as_str(), "figlet");
                assert_eq!(parsed_plan.download_size, Some(ByteSize(139 * 1024)));
            } else if *expected == "Complete!" && screens[0].contains("Removing:") {
                let parsed_plan = parse_dnf_assumeno_plan(&screens[0]);
                assert_eq!(parsed_plan.to_remove.len(), 1);
                assert_eq!(parsed_plan.to_remove[0].name.as_str(), "figlet");
            }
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
  check-upgrade)
    echo '{"upgrades":[{"name":"figlet","arch":"x86_64","evr":"2.2.6-1.fc45","repository":"updates"}]}'
    exit 100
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

    #[test]
    fn dnf5_sections_blank_reset_download_size_and_command_separator() {
        let preview = "\
Installing:
 figlet     x86_64   0:2.2.5-40.fc45   fedora     668.7 KiB
Installing dependencies:
 dep-a      x86_64   1.0-1.fc45        fedora     100 KiB
Installing weak dependencies:
 weak-a     noarch   1.0-1.fc45        fedora      50 KiB
Upgrading:
 curl       x86_64   8.11-1.fc45       updates      1 MiB
Reinstalling:
 sed        x86_64   4.9-1.fc45        @fedora    500 KiB
Downgrading:
 vim        x86_64   9.0-1.fc45        fedora       2 MiB
Removing:
 oldpkg     x86_64   1.0-1.fc45        @fedora    200 KiB
Removing dependent packages:
 systemd    x86_64   256-1.fc45        @fedora     20 MiB
Removing unused dependencies:
 libunused  x86_64   1.0-1.fc45        @fedora     80 KiB

should-not-parse x86_64 1.0 fedora 1 KiB
Transaction Summary:
 Installing:         1 package
 Removing:           3 packages

Total size of inbound packages is 1.5 MiB. Need to download 512 KiB.
";
        let plan = parse_dnf_assumeno_plan(preview);
        let inst_names: Vec<&str> = plan.to_install.iter().map(|k| k.name.as_str()).collect();
        let upg_names: Vec<&str> = plan.to_upgrade.iter().map(|k| k.name.as_str()).collect();
        let rm_names: Vec<&str> = plan.to_remove.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(inst_names, vec!["figlet", "dep-a", "weak-a"]);
        assert_eq!(upg_names, vec!["curl", "sed", "vim"]);
        assert_eq!(rm_names, vec!["oldpkg", "systemd", "libunused"]);
        assert_eq!(plan.download_size, Some(parse_bytes("512 KiB").unwrap()));

        let fallback_plan = parse_dnf_assumeno_plan("Total size of inbound packages is 1.5 MiB.\n");
        assert_eq!(
            fallback_plan.download_size,
            Some(parse_bytes("1.5 MiB").unwrap())
        );

        let backend = DnfBackend::new(DnfBackendConfig {
            dnf_bin: PathBuf::from("/usr/bin/dnf5"),
            rpm_bin: PathBuf::from("/usr/bin/rpm"),
            flavor: DnfFlavor::Dnf5,
            extra_protected: Vec::new(),
        });
        let inst_cmd = backend.build_tx_command(
            &TxPlan {
                explicit_targets: vec![PkgKey::new(
                    BackendId::Dnf,
                    "fedora",
                    PkgScope::System,
                    "figlet",
                )],
                ..TxPlan::default()
            },
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(
            inst_cmd.args,
            vec!["install", "-y", "--color=never", "--", "figlet"]
        );
        let upg_cmd = backend.build_tx_command(
            &TxPlan {
                to_upgrade: vec![PkgKey::new(
                    BackendId::Dnf,
                    "updates",
                    PkgScope::System,
                    "curl",
                )],
                ..TxPlan::default()
            },
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(upg_cmd.args, vec!["upgrade", "-y", "--color=never"]);
        let rm_cmd = backend.build_tx_command(
            &TxPlan {
                to_remove: vec![PkgKey::new(
                    BackendId::Dnf,
                    "fedora",
                    PkgScope::System,
                    "figlet",
                )],
                ..TxPlan::default()
            },
            &ExecOpts {
                interactive: true,
                no_color: false,
            },
        );
        assert_eq!(rm_cmd.args, vec!["remove", "--", "figlet"]);
    }

    #[test]
    fn dnf5_piped_stderr_size_lines_populate_download_and_net_delta() {
        let install_stdout = "\
Package Arch   Version         Repository      Size
Installing:
 figlet x86_64 0:2.2.5-40.fc45 fedora     668.7 KiB

Transaction Summary:
 Installing:         1 package
";
        let install_stderr = "\
Updating and loading repositories:
Repositories loaded.
Total size of inbound packages is 200 KiB. Need to download 139 KiB.
After this operation, 669 KiB extra will be used (install 669 KiB, remove 0 B).
Operation aborted by the user.
";
        let mut plan = parse_dnf_assumeno_plan(install_stdout);
        parse_dnf_size_lines(install_stderr, &mut plan);
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.download_size, Some(ByteSize(139 * 1024)));
        assert_eq!(plan.installed_size_delta, Some(669 * 1024));

        let mut rm_plan = TxPlan::default();
        parse_dnf_size_lines(
            "After this operation, 669 KiB will be freed (install 0 B, remove 669 KiB).\n",
            &mut rm_plan,
        );
        assert_eq!(rm_plan.installed_size_delta, Some(-(669 * 1024)));
    }

    #[test]
    fn parse_rpm_qa_retains_running_kernel_evr_when_multiple_versions_installed() {
        let rpm_out = "\
kernel-core\t6.12.5-200.fc41\t70000000\tThe Linux kernel
kernel-core\t6.12.6-200.fc41\t70500000\tThe Linux kernel
";
        let installed = parse_rpm_qa(rpm_out);
        assert_eq!(installed["kernel-core"].len(), 2);

        let mut packages = parse_dnf_repoquery(
            "kernel-core\t6.12.6-200.fc41\tupdates\t15000000\t70500000\tThe Linux kernel\n",
        );
        merge_rpm_installed(
            &mut packages,
            installed.clone(),
            &BTreeMap::new(),
            Some("6.12.5-200.fc41.x86_64"),
        );
        assert_eq!(packages.len(), 1);
        assert!(packages[0].installed);
        assert_eq!(
            packages[0].installed_version.as_deref(),
            Some("6.12.5-200.fc41")
        );
        assert!(is_running_kernel_package(
            packages[0].key.name.as_str(),
            packages[0].installed_version.as_deref(),
            Some("6.12.5-200.fc41.x86_64"),
        ));

        // When repoquery has both EVRs, each matches its exact EVR so the running one stays protected.
        let mut two_repo = parse_dnf_repoquery(
            "kernel-core\t6.12.5-200.fc41\tfedora\t14000000\t70000000\tThe Linux kernel\n\
kernel-core\t6.12.6-200.fc41\tupdates\t15000000\t70500000\tThe Linux kernel\n",
        );
        merge_rpm_installed(
            &mut two_repo,
            installed,
            &BTreeMap::new(),
            Some("6.12.5-200.fc41.x86_64"),
        );
        assert_eq!(
            two_repo[0].installed_version.as_deref(),
            Some("6.12.5-200.fc41")
        );
        assert_eq!(
            two_repo[1].installed_version.as_deref(),
            Some("6.12.6-200.fc41")
        );
    }

    #[test]
    fn parse_dnf_check_update_skips_repo_headers_and_stops_at_obsoleting() {
        let out = "\
Updating and loading repositories:
 Fedora 45 - x86_64                    100% |   5.0 KiB/s |  12.5 KiB |  00m00s
Last metadata expiration check: 0:00:11 ago on 2026-12-20 09:36:17.
Repositories loaded.

figlet.x86_64     2.2.6-1.fc45     updates
curl.x86_64       8.11.0-1.fc45    updates

Obsoleting Packages
old-pkg.x86_64    1.0-1.fc45       updates
";
        let updates = parse_dnf_check_update(out);
        assert_eq!(updates.len(), 2);
        assert_eq!(
            updates.get("figlet").map(CompactString::as_str),
            Some("2.2.6-1.fc45")
        );
        assert_eq!(
            updates.get("curl").map(CompactString::as_str),
            Some("8.11.0-1.fc45")
        );
        assert!(!updates.contains_key("old-pkg"));
        assert!(!updates.contains_key("Updating"));
    }

    #[test]
    fn parse_dnf_repoquery_deduplicates_multilib_rows_preserving_distinct_repos_and_evrs() {
        let out = "\
audit-libs\t4.2.1-2.fc45\tfedora\t120000\t350000\tDynamic library for libaudit
audit-libs\t4.2.1-2.fc45\tfedora\t118000\t340000\tDynamic library for libaudit
audit-libs\t4.2.2-1.fc45\tupdates\t121000\t352000\tDynamic library for libaudit
audit-libs\t4.2.1-1.fc45\tfedora\t119000\t348000\tDynamic library for libaudit
audit-libs\t3.1.5-9.el9\t@baseos\t110000\t310000\tDynamic library for libaudit
audit-libs\t3.1.5-9.el9\tbaseos\t108000\t305000\tDynamic library for libaudit
";
        let pkgs = parse_dnf_repoquery(out);
        let tuples: Vec<(&str, &str, &str)> = pkgs
            .iter()
            .map(|p| (p.key.repo.as_str(), p.key.name.as_str(), p.version.as_str()))
            .collect();
        assert_eq!(
            tuples,
            vec![
                ("fedora", "audit-libs", "4.2.1-2.fc45"),
                ("updates", "audit-libs", "4.2.2-1.fc45"),
                ("fedora", "audit-libs", "4.2.1-1.fc45"),
                ("baseos", "audit-libs", "3.1.5-9.el9"),
            ]
        );
    }

    proptest::proptest! {
        #[test]
        fn prop_parse_dnf_repoquery_has_unique_repo_name_evr(
            rows in proptest::collection::vec(
                (
                    proptest::sample::select(vec!["audit-libs", "glibc", "zlib", "curl"]),
                    proptest::sample::select(vec!["1.0-1", "1.0-2", "2.0-1"]),
                    proptest::sample::select(vec!["fedora", "@fedora", "updates", "baseos"]),
                    0u64..1_000_000u64,
                ),
                0..64,
            ),
        ) {
            let mut input = String::new();
            let mut expected = std::collections::BTreeSet::new();
            for (name, evr, repo, size) in &rows {
                let norm_repo = repo.strip_prefix('@').unwrap_or(repo);
                expected.insert((norm_repo.to_owned(), (*name).to_owned(), (*evr).to_owned()));
                input.push_str(&format!("{name}\t{evr}\t{repo}\t{size}\t{size}\tSummary for {name}\n"));
            }
            let parsed = parse_dnf_repoquery(&input);
            let mut seen = std::collections::BTreeSet::new();
            for p in &parsed {
                let key = (p.key.repo.to_string(), p.key.name.to_string(), p.version.to_string());
                proptest::prop_assert!(seen.insert(key), "duplicate multilib tuple emitted");
            }
            proptest::prop_assert_eq!(seen, expected);
        }
    }

    trait KeyName {
        fn key_name(&self) -> &str;
    }
    impl KeyName for PkgKey {
        fn key_name(&self) -> &str {
            self.name.as_str()
        }
    }

    #[test]
    fn parse_dnf5_assumeno_skips_replacing_continuation_lines() {
        let raw = "\
Upgrading:
 fips-provider  x86_64  1.5.3-3.fc45  updates  1.0 MiB
   replacing fips-provider  x86_64  0:1.5.3-2.fc45  @System  1.0 MiB
Transaction Summary:
";
        let plan = parse_dnf_assumeno_plan(raw);
        assert_eq!(plan.to_upgrade.len(), 1);
        assert_eq!(plan.to_upgrade[0].name.as_str(), "fips-provider");
    }
}
