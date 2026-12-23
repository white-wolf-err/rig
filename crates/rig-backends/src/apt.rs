use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, ByteSize, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey, PkgScope,
    PkgStep, ProgressSignal, ProgressState, TxPlan, TxRequest, ValidationStatus, parse_bytes,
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

#[derive(Debug, Clone)]
pub struct AptBackendConfig {
    pub apt_get_bin: PathBuf,
    pub apt_cache_bin: PathBuf,
    pub apt_mark_bin: Option<PathBuf>,
    pub dpkg_query_bin: PathBuf,
    pub status_file: PathBuf,
    pub lists_dir: PathBuf,
    pub extra_protected: Vec<String>,
}

impl AptBackendConfig {
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        let apt_get_bin = find_in_path("apt-get")?;
        let apt_cache_bin = find_in_path("apt-cache")?;
        let dpkg_query_bin = find_in_path("dpkg-query")?;
        Some(Self {
            apt_get_bin,
            apt_cache_bin,
            apt_mark_bin: find_in_path("apt-mark"),
            dpkg_query_bin,
            status_file: PathBuf::from("/var/lib/dpkg/status"),
            lists_dir: PathBuf::from("/var/lib/apt/lists"),
            extra_protected: Vec::new(),
        })
    }
}

/// Debian/Ubuntu `apt` + `dpkg` backend with `APT::Status-Fd` progress extraction (`M4`).
///
/// Verified against Debian 13 (`apt 3.0.4`, incl. live `pmconffile:` capture) and Ubuntu 26.04
/// rootless `podman` matrices (`tests/fixtures/apt/`).
#[derive(Debug, Clone)]
pub struct AptBackend {
    cfg: AptBackendConfig,
}

impl AptBackend {
    #[must_use]
    pub fn new(cfg: AptBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        AptBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_apt_source_stamps(&self.cfg.status_file, &self.cfg.lists_dir)
    }

    /// Builds a `sudoers` `closefrom=3`-safe command redirecting fd 3 (`APT::Status-Fd=3`)
    /// into a caller-managed `0600` FIFO inside a `0700` directory (`D-02` / `RT-11`,
    /// `DESIGN.md` §1.6.7). Passes `fifo_path` strictly as positional `$1`, never interpolated
    /// into the shell command string.
    #[must_use]
    pub fn build_status_fd_fifo_command(
        &self,
        plan: &TxPlan,
        opts: &ExecOpts,
        fifo_path: &Path,
    ) -> CommandSpec {
        let inner = self.build_tx_command(plan, opts);
        let mut args = vec![
            "-c".to_owned(),
            "[ -p \"$1\" ] || exit 1; exec 3>\"$1\"; shift; exec \"$@\"".to_owned(),
            "_".to_owned(),
            fifo_path.to_string_lossy().into_owned(),
            inner.program,
            "-o".to_owned(),
            "APT::Status-Fd=3".to_owned(),
        ];
        args.extend(inner.args);

        CommandSpec {
            program: "/bin/sh".to_owned(),
            args,
            env: inner.env,
            needs_root: true,
        }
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
impl Backend for AptBackend {
    fn id(&self) -> BackendId {
        BackendId::Apt
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: true,
            supports_aur: false,
            supports_dry_run_solver: true,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_owned()];
        match run_capture(&self.cfg.apt_get_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Apt,
                available: true,
                version: out.stdout.lines().next().map(|l| l.trim().to_owned()),
            },
            Err(_) => BackendDetection {
                id: BackendId::Apt,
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
        let dpkg_args = vec![
            "-W".to_owned(),
            "-f=${Package}\t${Version}\t${Installed-Size}\t${db:Status-Abbrev}\t${binary:Summary}\n".to_owned(),
        ];
        let dump_args = vec!["dumpavail".to_owned()];
        let upg_args = vec![
            "-s".to_owned(),
            "-o".to_owned(),
            "Debug::NoLocking=1".to_owned(),
            "upgrade".to_owned(),
        ];
        let manual_args = vec!["showmanual".to_owned()];

        let (dpkg_res, dump_res, upg_res, manual_res) = tokio::join!(
            self.run_cached(ctx, &self.cfg.dpkg_query_bin, &dpkg_args, &[0], cancel),
            self.run_cached(ctx, &self.cfg.apt_cache_bin, &dump_args, &[0], cancel),
            self.run_cached(ctx, &self.cfg.apt_get_bin, &upg_args, &[0], cancel),
            async {
                if let Some(mark) = &self.cfg.apt_mark_bin {
                    self.run_cached(ctx, mark, &manual_args, &[0], cancel)
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                }
            }
        );

        let installed_map = parse_dpkg_query_installed(&dpkg_res?.stdout);
        let manual_set: BTreeSet<String> = manual_res?
            .map(|o| {
                o.stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let upgrades: BTreeSet<String> = parse_apt_simulate_plan(&upg_res?.stdout)
            .to_upgrade
            .into_iter()
            .map(|k| normalize_apt_pkg_name(k.name.as_str()).to_owned())
            .collect();

        let mut packages = parse_apt_cache_dumpavail(&dump_res?.stdout);

        let mut seen_names: HashSet<String> = HashSet::with_capacity(packages.len());
        for pkg in &mut packages {
            seen_names.insert(pkg.key.name.to_string());
            if let Some(inst) = installed_map.get(pkg.key.name.as_str()) {
                pkg.installed = true;
                pkg.installed_version = Some(inst.version.clone());
                pkg.explicit = manual_set.contains(pkg.key.name.as_str());
                pkg.has_update = upgrades.contains(pkg.key.name.as_str());
                if inst.installed_size.is_some() {
                    pkg.installed_size = inst.installed_size;
                }
            }
        }

        // Preserve locally installed packages missing from dumpavail.
        for (name, inst) in installed_map {
            if !seen_names.contains(&name) {
                packages.push(Package {
                    key: PkgKey::new(BackendId::Apt, "local", PkgScope::System, name.as_str()),
                    version: inst.version.clone(),
                    installed_version: Some(inst.version),
                    desc: inst.summary,
                    installed_size: inst.installed_size,
                    download_size: None,
                    installed: true,
                    explicit: manual_set.contains(&name),
                    orphan: false,
                    foreign: true,
                    has_update: upgrades.contains(&name),
                });
            }
        }

        Ok(BackendSnapshot {
            id: BackendId::Apt,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let args = vec!["show".to_owned(), "--".to_owned(), key.name.to_string()];
        let out = run_capture(&self.cfg.apt_cache_bin, &args, &[0], cancel).await?;
        Ok(parse_deb822_detail(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            let mut plan = TxPlan::default();
            plan.conflicts.push(
                "Mixed install/upgrade and remove in a single apt transaction are not supported; run them as separate transactions.".to_owned(),
            );
            return Ok(plan);
        }

        let mut args = vec![
            "-s".to_owned(),
            "-o".to_owned(),
            "Debug::NoLocking=1".to_owned(),
        ];
        if req.upgrade {
            args.push("upgrade".to_owned());
        } else if !req.install.is_empty() {
            args.push("install".to_owned());
            args.push("--".to_owned());
            for key in &req.install {
                args.push(key.name.to_string());
            }
        } else if !req.remove.is_empty() {
            args.push("remove".to_owned());
            args.push("--".to_owned());
            for key in &req.remove {
                args.push(key.name.to_string());
            }
        } else {
            return Ok(TxPlan::default());
        }

        let out = run_capture(&self.cfg.apt_get_bin, &args, &[0, 100], cancel).await?;
        let mut plan = parse_apt_simulate_plan(&out.stdout);
        plan.explicit_targets.extend(req.install.iter().cloned());
        if out.exit_code != 0 {
            collect_apt_conflicts(&out.stdout, &out.stderr, out.exit_code, &mut plan.conflicts);
        }
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if !opts.interactive {
            args.push("-y".to_owned());
        }
        if opts.no_color {
            args.push("-o".to_owned());
            args.push("APT::Color=0".to_owned());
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
            args.push("--".to_owned());
            for key in targets {
                args.push(key.name.to_string());
            }
        } else if !plan.to_remove.is_empty() {
            args.push("remove".to_owned());
            args.push("--".to_owned());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        }

        CommandSpec {
            program: self.cfg.apt_get_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
                ("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()),
            ],
            needs_root: true,
        }
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(AptStatusFdExtractor::default())
    }

    fn check_locks(&self) -> LockStatus {
        rig_exec::check_apt_locks()
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let protected: BTreeSet<&str> = [
            "apt",
            "dpkg",
            "libc6",
            "systemd",
            "init",
            "base-files",
            "bash",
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
            reason: CompactString::new("apt policy validation not run on host"),
        }
    }
}

/// Structured `APT::Status-Fd` parser preventing `unpacking`+`configuring` double-counting
/// (`F-02` / `RT-07`, `docs/DESIGN.md`).
#[derive(Debug, Default)]
pub struct AptStatusFdExtractor {
    max_dl_bp: u64,
    max_pm_bp: u64,
    dl_items_done: Option<u64>,
    last_dl_msg: Option<CompactString>,
    last_warning: Option<CompactString>,
    pending_warning: Option<CompactString>,
}

impl AptStatusFdExtractor {
    #[must_use]
    pub fn dl_items_done(&self) -> Option<u64> {
        self.dl_items_done
    }

    #[must_use]
    pub fn last_dl_msg(&self) -> Option<&str> {
        self.last_dl_msg.as_deref()
    }

    #[must_use]
    pub fn last_warning(&self) -> Option<&str> {
        self.last_warning.as_deref()
    }

    /// Drains the most recently recorded `pmerror:` / `pmconffile:` warning without clearing
    /// [`Self::last_warning`].
    pub fn take_warning(&mut self) -> Option<String> {
        self.pending_warning.take().map(|s| s.to_string())
    }

    /// Parses one colon-delimited line from `APT::Status-Fd`.
    pub fn observe_status_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        let mut parts = trimmed.splitn(4, ':');
        let Some(kind) = parts.next() else {
            return;
        };
        let observed_at = state.elapsed;

        match kind {
            "dlstatus" => {
                // `dlstatus:<AlreadyDownloaded>:<TotalPercentage>:<msg>`
                // Note: TotalPercentage = 0.8 * bytes% + 0.2 * items% (NOT raw bytes!).
                let (Some(idx_s), Some(pct_s), msg_opt) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    return;
                };
                if let Ok(idx) = idx_s.trim().parse::<u64>() {
                    self.dl_items_done = Some(self.dl_items_done.map_or(idx, |prev| prev.max(idx)));
                }
                if let Some(msg) = msg_opt.map(str::trim).filter(|m| !m.is_empty()) {
                    self.last_dl_msg = Some(CompactString::new(msg));
                }
                if let Ok(pct) = pct_s.trim().parse::<f64>() {
                    let bp = (pct.clamp(0.0, 100.0) * 100.0).round() as u64;
                    if bp >= self.max_dl_bp {
                        self.max_dl_bp = bp;
                    }
                    if let Some(step) = state
                        .phases
                        .iter_mut()
                        .find(|p| p.kind == PhaseKind::Download)
                        && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
                    {
                        step.status = PhaseStatus::Active(ProgressSignal::Determinate {
                            done: self.max_dl_bp,
                            total: 10_000,
                            bytes_done: None,
                            bytes_total: None,
                            speed_bps: None,
                            eta_secs: None,
                        });
                    }
                    state.last_observation = Some(observed_at);
                }
            }
            "pmstatus" => {
                // `pmstatus:<pkg>:<TotalPercentage>:<msg>`
                let (Some(pkg_raw), Some(pct_s), Some(msg)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    return;
                };
                if pkg_raw == "dpkg-exec" {
                    return;
                }
                let pkg_name = pkg_raw.split(':').next().unwrap_or(pkg_raw).trim();
                if pkg_name.is_empty() {
                    return;
                }
                let pct = pct_s.trim().parse::<f64>().unwrap_or(0.0).clamp(0.0, 100.0);
                let msg_lower = msg.to_ascii_lowercase();

                let next_step = if msg_lower.contains("installed")
                    || msg_lower.contains("removed")
                    || msg_lower.contains("completely")
                {
                    PkgStep::Done
                } else if msg_lower.contains("configur") {
                    PkgStep::Configuring
                } else {
                    PkgStep::Unpacking
                };

                let key = PkgKey::new(BackendId::Apt, "apt", PkgScope::System, pkg_name);
                state.observe_pkg_step(key, next_step, observed_at);

                let bp = (pct * 100.0).round() as u64;
                if bp >= self.max_pm_bp {
                    self.max_pm_bp = bp;
                }
                if let Some(dl) = state
                    .phases
                    .iter_mut()
                    .find(|p| p.kind == PhaseKind::Download)
                    && !matches!(dl.status, PhaseStatus::Failed)
                {
                    dl.status = PhaseStatus::Done;
                }
                if let Some(inst) = state
                    .phases
                    .iter_mut()
                    .find(|p| p.kind == PhaseKind::Install)
                    && !matches!(inst.status, PhaseStatus::Done | PhaseStatus::Failed)
                {
                    inst.status = PhaseStatus::Active(ProgressSignal::Determinate {
                        done: self.max_pm_bp,
                        total: 10_000,
                        bytes_done: None,
                        bytes_total: None,
                        speed_bps: None,
                        eta_secs: None,
                    });
                }
            }
            "pmerror" => {
                let pkg_raw = parts.next();
                let _pct = parts.next();
                let err_msg = parts.next().map(str::trim).filter(|m| !m.is_empty());
                if let Some(pkg_raw) = pkg_raw {
                    let pkg_name = pkg_raw.split(':').next().unwrap_or(pkg_raw).trim();
                    if !pkg_name.is_empty() {
                        let key = PkgKey::new(BackendId::Apt, "apt", PkgScope::System, pkg_name);
                        state.observe_pkg_step(key, PkgStep::Failed, observed_at);
                    }
                }
                if let Some(msg) = err_msg {
                    let msg = CompactString::new(msg);
                    self.last_warning = Some(msg.clone());
                    self.pending_warning = Some(msg);
                }
            }
            "pmconffile" => {
                // Verified on Debian 13 (`apt 3.0.4`):
                // `pmconffile:/etc/rigtest.conf:40.0000:'/etc/rigtest.conf' '/etc/rigtest.conf.dpkg-new' 1 1`
                let conffile = parts.next().map(str::trim).unwrap_or("");
                let msg = if conffile.is_empty() {
                    CompactString::const_new("conffile prompt received")
                } else {
                    CompactString::new(format!("conffile prompt for {conffile}"))
                };
                self.last_warning = Some(msg.clone());
                self.pending_warning = Some(msg);
                state.last_observation = Some(observed_at);
            }
            _ => {}
        }
    }
}

impl ProgressExtractor for AptStatusFdExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        if trimmed.starts_with("dlstatus:")
            || trimmed.starts_with("pmstatus:")
            || trimmed.starts_with("pmerror:")
            || trimmed.starts_with("pmconffile:")
        {
            self.observe_status_line(trimmed, state);
        }
    }
}

struct DpkgInstalledRow {
    version: CompactString,
    installed_size: Option<ByteSize>,
    summary: CompactString,
}

fn parse_dpkg_query_installed(stdout: &str) -> BTreeMap<String, DpkgInstalledRow> {
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(5, '\t');
        let (Some(name), Some(ver), Some(size_kib), Some(status)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !status.starts_with("ii") {
            continue;
        }
        let summary = fields.next().unwrap_or("").trim();
        let installed_size = size_kib
            .trim()
            .parse::<u64>()
            .ok()
            .map(|kib| ByteSize(kib.saturating_mul(1024)));
        map.insert(
            name.to_owned(),
            DpkgInstalledRow {
                version: CompactString::new(ver),
                installed_size,
                summary: CompactString::new(summary),
            },
        );
    }
    map
}

#[must_use]
pub fn parse_apt_cache_dumpavail(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for stanza in stdout.split("\n\n") {
        let fields = parse_deb822_fields(stanza);
        let Some(name) = fields.get("Package") else {
            continue;
        };
        let ver = fields.get("Version").map(String::as_str).unwrap_or("");
        let desc = fields.get("Description").map(String::as_str).unwrap_or("");
        let download_size = fields
            .get("Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(ByteSize);
        let installed_size = fields
            .get("Installed-Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|kib| ByteSize(kib.saturating_mul(1024)));

        // Use canonical `"apt"` repo across catalog, `plan_tx`, and progress (Debian `Section` is a category).
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Apt, "apt", PkgScope::System, name.as_str()),
            version: CompactString::new(ver),
            installed_version: None,
            desc: CompactString::new(desc),
            installed_size,
            download_size,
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
pub fn parse_deb822_detail(stdout: &str) -> PkgDetail {
    let first = stdout
        .split("\n\n")
        .find(|s| !s.trim().is_empty())
        .unwrap_or(stdout);
    let fields = parse_deb822_fields(first);
    PkgDetail {
        maintainer: fields.get("Maintainer").map(CompactString::new),
        license: None,
        url: fields.get("Homepage").map(CompactString::new),
        architecture: fields.get("Architecture").map(CompactString::new),
        provides: split_deb_dep_list(fields.get("Provides")),
        depends: split_deb_dep_list(fields.get("Depends")),
        required_by: Vec::new(),
        conflicts: split_deb_dep_list(fields.get("Conflicts")),
        replaces: split_deb_dep_list(fields.get("Replaces")),
        installed_size: fields
            .get("Installed-Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|kib| ByteSize(kib.saturating_mul(1024))),
        download_size: fields
            .get("Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(ByteSize),
        ..PkgDetail::default()
    }
}

fn parse_deb822_fields(stanza: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for raw_line in stanza.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with([' ', '\t']) || line.trim().is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            fields.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    fields
}

fn split_deb_dep_list(val: Option<&String>) -> Vec<CompactString> {
    let Some(s) = val else {
        return Vec::new();
    };
    s.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(CompactString::new)
        .collect()
}

fn normalize_apt_pkg_name(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

fn collect_apt_conflicts(stdout: &str, stderr: &str, exit_code: i32, conflicts: &mut Vec<String>) {
    let mut in_unmet = false;
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            in_unmet = false;
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let is_diag = lower.contains("unmet dependencies")
            || lower.contains("broken packages")
            || lower.contains("unable to locate package")
            || lower.contains("unable to correct problems")
            || lower.contains("has no installation candidate")
            || lower.contains("conflicting")
            || lower.starts_with("e:");
        if lower.contains("unmet dependencies") {
            in_unmet = true;
        } else if lower.starts_with("e:") {
            in_unmet = false;
        }
        if (in_unmet || is_diag) && !conflicts.iter().any(|c| c == line) {
            conflicts.push(line.to_owned());
        }
    }
    for raw in stderr.lines() {
        let line = raw.trim();
        if !line.is_empty() && !conflicts.iter().any(|c| c == line) {
            conflicts.push(line.to_owned());
        }
    }
    if conflicts.is_empty() {
        conflicts.push(format!("apt-get -s exited with {exit_code}"));
    }
}

/// Parses `apt-get -s` simulation lines (`Inst`, `Remv`, `Need to get ...`).
#[must_use]
pub fn parse_apt_simulate_plan(stdout: &str) -> TxPlan {
    let mut plan = TxPlan::default();
    for line in stdout.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Inst ") {
            let mut parts = rest.split_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            // Upgrades look like `Inst pkg [old_ver] (new_ver ...)`; fresh installs put
            // `[arch]` at the end: `Inst figlet (2.2.5-3+b2 Debian:13.8/stable [amd64])`.
            let is_upgrade = parts
                .next()
                .is_some_and(|tok| tok.starts_with('[') && tok.ends_with(']'));
            let key = PkgKey::new(BackendId::Apt, "apt", PkgScope::System, name);
            if is_upgrade {
                plan.to_upgrade.push(key);
            } else {
                plan.to_install.push(key);
            }
        } else if let Some(rest) = line.strip_prefix("Remv ") {
            if let Some(name) = rest.split_whitespace().next() {
                plan.to_remove
                    .push(PkgKey::new(BackendId::Apt, "apt", PkgScope::System, name));
            }
        } else if let Some(rest) = line.strip_prefix("Need to get ")
            && let Some(size_tok) = rest.split(" of ").next()
            && let Ok(bytes) = parse_bytes(size_tok.split('/').next().unwrap_or(size_tok).trim())
        {
            plan.download_size = Some(bytes);
        }
    }
    plan
}

/// Deduplicates APT source lines cleanly even when identical entries are non-adjacent (`RT-31`).
#[must_use]
pub fn dedup_apt_sources(lines: &[&str]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let normalized = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    out
}

/// Extracts an Ubuntu phased-update percentage from `apt policy <pkg>` output (`B-06`),
/// e.g. `500 ... (phased 40%)` -> `Some(40)`.
#[must_use]
pub fn parse_apt_phased_percent(policy_output: &str) -> Option<u8> {
    let marker = "(phased ";
    let idx = policy_output.find(marker)?;
    let rest = &policy_output[idx + marker.len()..];
    let pct_str = rest.split('%').next()?.trim();
    pct_str.parse::<u8>().ok().filter(|&p| p <= 100)
}

/// Returns `true` when Debian/Ubuntu flags `/var/run/reboot-required` (`B-06`).
#[must_use]
pub fn apt_reboot_required() -> bool {
    Path::new("/var/run/reboot-required").exists()
}

#[must_use]
pub fn default_apt_source_stamps(status_file: &Path, lists_dir: &Path) -> Vec<SourceStamp> {
    let mut stamps = Vec::new();
    if let Some(s) = stat_source_stamp(status_file) {
        stamps.push(s);
    }
    for extra in ["/var/lib/apt/extended_states", "/etc/apt/sources.list"] {
        if let Some(s) = stat_source_stamp(Path::new(extra)) {
            stamps.push(s);
        }
    }
    for (dir_path, exts) in [
        ("/etc/apt/sources.list.d", &["list", "sources"][..]),
        ("/etc/apt/preferences.d", &[][..]),
    ] {
        if let Ok(entries) = fs::read_dir(dir_path) {
            for entry in entries.flatten() {
                let path = entry.path();
                let include = exts.is_empty()
                    || path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| exts.contains(&e));
                if include && let Some(s) = stat_source_stamp(&path) {
                    stamps.push(s);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(lists_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.ends_with("Packages")
                    || n.ends_with("Packages.lz4")
                    || n.ends_with("Packages.gz")
                    || n.ends_with("Packages.xz")
                    || n.ends_with("InRelease")
                    || n.ends_with("Release")
            }) && let Some(s) = stat_source_stamp(&path)
            {
                stamps.push(s);
            }
        }
    }
    stamps.sort_by(|a, b| a.path.cmp(&b.path));
    stamps
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn rt31_apt_source_dedup_collapses_non_adjacent_duplicates_and_default_unverified() {
        let lines = [
            "deb http://deb.debian.org/debian stable main",
            "deb http://security.debian.org/debian-security stable-security main",
            "deb  http://deb.debian.org/debian   stable  main",
        ];
        let deduped = dedup_apt_sources(&lines);
        assert_eq!(deduped.len(), 2);

        assert_eq!(
            parse_apt_phased_percent(
                "  500 http://archive.ubuntu.com/ubuntu noble/main (phased 40%)"
            ),
            Some(40)
        );
        assert_eq!(
            parse_apt_phased_percent("  500 http://deb.debian.org/debian stable/main"),
            None
        );

        let mut ext = AptStatusFdExtractor::default();
        let mut st = ProgressState::new(Some(1));
        ext.observe_status_line(
            "pmconffile:/etc/rigtest.conf:40.0000:'/etc/rigtest.conf' '/etc/rigtest.conf.dpkg-new' 1 1 ",
            &mut st,
        );
        assert_eq!(
            ext.take_warning().as_deref(),
            Some("conffile prompt for /etc/rigtest.conf")
        );

        let backend = AptBackend::new(AptBackendConfig {
            apt_get_bin: PathBuf::from("/usr/bin/apt-get"),
            apt_cache_bin: PathBuf::from("/usr/bin/apt-cache"),
            apt_mark_bin: None,
            dpkg_query_bin: PathBuf::from("/usr/bin/dpkg-query"),
            status_file: PathBuf::from("/nonexistent/status"),
            lists_dir: PathBuf::from("/nonexistent/lists"),
            extra_protected: Vec::new(),
        });
        assert!(matches!(
            backend.validate_config(),
            ValidationStatus::Unverified { .. }
        ));
    }

    #[test]
    fn rt11_status_fd_fifo_wrapper_avoids_sudo_closefrom_3_drop() {
        let backend = AptBackend::new(AptBackendConfig {
            apt_get_bin: PathBuf::from("/usr/bin/apt-get"),
            apt_cache_bin: PathBuf::from("/usr/bin/apt-cache"),
            apt_mark_bin: None,
            dpkg_query_bin: PathBuf::from("/usr/bin/dpkg-query"),
            status_file: PathBuf::from("/nonexistent/status"),
            lists_dir: PathBuf::from("/nonexistent/lists"),
            extra_protected: Vec::new(),
        });
        let plan = TxPlan {
            explicit_targets: vec![PkgKey::new(
                BackendId::Apt,
                "main",
                PkgScope::System,
                "curl",
            )],
            ..TxPlan::default()
        };
        let cmd = backend.build_status_fd_fifo_command(
            &plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
            Path::new("/tmp/rig-fifo/status$(touch /tmp/pwn)'.fifo"),
        );
        assert_eq!(cmd.program, "/bin/sh");
        assert_eq!(cmd.args[0], "-c");
        assert_eq!(
            cmd.args[1],
            "[ -p \"$1\" ] || exit 1; exec 3>\"$1\"; shift; exec \"$@\""
        );
        assert_eq!(cmd.args[2], "_");
        assert_eq!(cmd.args[3], "/tmp/rig-fifo/status$(touch /tmp/pwn)'.fifo");
        assert!(
            !cmd.args[1].contains("status"),
            "FIFO path must never be interpolated into sh -c script"
        );
        assert_eq!(cmd.args[4], "/usr/bin/apt-get");
        assert_eq!(cmd.args[5], "-o");
        assert_eq!(cmd.args[6], "APT::Status-Fd=3");
        assert_eq!(
            &cmd.args[7..],
            &["-y", "-o", "APT::Color=0", "install", "--", "curl"]
        );
        assert!(
            cmd.env
                .iter()
                .any(|(k, v)| k == "DEBIAN_FRONTEND" && v == "noninteractive")
        );
    }

    #[test]
    fn parses_real_debian_apt_simulate_install_and_upgrade_distinction() {
        let sim = "\
Reading package lists...
Building dependency tree...
Reading state information...
The following NEW packages will be installed:
  figlet
0 upgraded, 1 newly installed, 0 to remove and 0 not upgraded.
Inst figlet (2.2.5-3+b2 Debian:13.8/stable [amd64])
Inst tzdata [2025a-1] (2025b-1 Debian:13.8/stable [all])
Conf figlet (2.2.5-3+b2 Debian:13.8/stable [amd64])
";
        let plan = parse_apt_simulate_plan(sim);
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.to_install[0].name.as_str(), "figlet");
        assert_eq!(plan.to_upgrade.len(), 1);
        assert_eq!(plan.to_upgrade[0].name.as_str(), "tzdata");
    }

    #[test]
    fn replays_real_debian_apt_statusfd_and_pty_fixtures() {
        use rig_exec::{AvtEmulator, TerminalEmulator};

        let status_install =
            include_str!("../../../tests/fixtures/apt/install-figlet-statusfd.statusfd");
        let mut ext = AptStatusFdExtractor::default();
        let mut state = ProgressState::new(Some(1));
        for line in status_install.lines() {
            ext.observe_line(&format!("  {line}"), &mut state);
        }
        assert!(state.finished_pkgs <= 1);
        assert_eq!(ext.dl_items_done(), Some(1));
        assert_eq!(ext.last_dl_msg(), Some("Retrieving file 1 of 1"));
        assert!(
            !state.pkgs.keys().any(|k| k.name.as_str() == "dpkg-exec"),
            "dpkg-exec pseudo-package must not appear in pkgs"
        );
        assert_eq!(state.finished_pkgs, 1);

        // `pmconffile:` and `pmerror:` surface warnings without corrupting progress counts.
        ext.observe_line(
            "pmconffile:/etc/figlet.conf:50.0000:'/etc/figlet.conf' '/etc/figlet.conf.dpkg-new' 1 1",
            &mut state,
        );
        assert!(
            ext.last_warning()
                .is_some_and(|w| w.contains("/etc/figlet.conf"))
        );
        assert!(
            ext.take_warning()
                .is_some_and(|w| w.contains("/etc/figlet.conf"))
        );
        assert!(ext.take_warning().is_none());
        assert!(
            ext.last_warning()
                .is_some_and(|w| w.contains("/etc/figlet.conf")),
            "take_warning must keep last_warning intact"
        );
        assert_eq!(state.finished_pkgs, 1);

        let status_already =
            include_str!("../../../tests/fixtures/apt/install-already-statusfd.statusfd");
        let mut ext_al = AptStatusFdExtractor::default();
        let mut state_al = ProgressState::new(None);
        for line in status_already.lines() {
            ext_al.observe_status_line(line, &mut state_al);
        }
        assert_eq!(state_al.finished_pkgs, 0);
        assert!(state_al.pkgs.is_empty());

        let status_remove =
            include_str!("../../../tests/fixtures/apt/remove-figlet-statusfd.statusfd");
        let mut ext_rm = AptStatusFdExtractor::default();
        let mut state_rm = ProgressState::new(Some(1));
        for line in status_remove.lines() {
            ext_rm.observe_status_line(line, &mut state_rm);
        }
        assert!(state_rm.finished_pkgs <= 1);

        let pty_cases: &[(&[u8], &str)] = &[
            (
                include_bytes!("../../../tests/fixtures/apt/install-figlet-statusfd.bytes"),
                "Setting up figlet",
            ),
            (
                include_bytes!("../../../tests/fixtures/apt/remove-figlet-statusfd.bytes"),
                "Removing figlet",
            ),
            (
                include_bytes!("../../../tests/fixtures/apt/install-already-statusfd.bytes"),
                "figlet is already the newest version",
            ),
            (
                include_bytes!("../../../tests/fixtures/apt/fail-not-found.bytes"),
                "Unable to locate package definitely-nonexistent-rig-pkg",
            ),
        ];
        for (pty_bytes, expected) in pty_cases {
            let mut outputs = Vec::new();
            for chunk_size in [1_usize, 7, 4096, pty_bytes.len()] {
                let mut emu = AvtEmulator::new(100, 30, 500);
                for chunk in pty_bytes.chunks(chunk_size) {
                    emu.feed_bytes(chunk);
                }
                outputs.push(emu.screen_text_lines().join("\n"));
            }
            for out in &outputs[1..] {
                assert_eq!(out, &outputs[0], "APT PTY rendering differed by chunk size");
            }
            assert!(
                outputs[0].contains(expected),
                "expected {expected:?} in:\n{}",
                outputs[0]
            );
        }
    }

    #[test]
    fn parses_deb822_detail_and_canonical_apt_repo() {
        let stanza = "\n\n\
Package: figlet
Section: text
Version: 2.2.5-3+b2
Architecture: amd64
Maintainer: Debian QA Group <packages@qa.debian.org>
Provides: figlet-virtual
Depends: libc6 (>= 2.34)
Conflicts: figlet-old
Replaces: figlet-old
Size: 136000
Installed-Size: 763
Homepage: http://www.figlet.org/
";
        let pkgs = parse_apt_cache_dumpavail(stanza.trim_start());
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].key.repo, "apt");
        assert_eq!(pkgs[0].download_size, Some(ByteSize(136_000)));
        assert_eq!(pkgs[0].installed_size, Some(ByteSize(763 * 1024)));

        let detail = parse_deb822_detail(stanza);
        assert_eq!(detail.provides, vec![CompactString::from("figlet-virtual")]);
        assert_eq!(detail.depends, vec![CompactString::from("libc6 (>= 2.34)")]);
        assert_eq!(detail.conflicts, vec![CompactString::from("figlet-old")]);
        assert_eq!(detail.replaces, vec![CompactString::from("figlet-old")]);
        assert_eq!(detail.download_size, Some(ByteSize(136_000)));
        assert_eq!(detail.installed_size, Some(ByteSize(763 * 1024)));
    }

    #[tokio::test]
    async fn sync_snapshot_propagates_dumpavail_failure_and_plan_tx_rejects_mixed() {
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let ok_sh = dir.path().join("ok.sh");
        let fail_sh = dir.path().join("fail.sh");
        fs::write(&ok_sh, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(&fail_sh, "#!/bin/sh\necho boom >&2\nexit 1\n").unwrap();
        for p in [&ok_sh, &fail_sh] {
            let mut perms = fs::metadata(p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(p, perms).unwrap();
        }
        let backend = AptBackend::new(AptBackendConfig {
            apt_get_bin: ok_sh.clone(),
            apt_cache_bin: fail_sh,
            apt_mark_bin: None,
            dpkg_query_bin: ok_sh,
            status_file: dir.path().join("status"),
            lists_dir: dir.path().join("lists"),
            extra_protected: Vec::new(),
        });
        let res = backend
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await;
        assert!(matches!(res, Err(BackendError::Command(_))));

        let mixed = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(BackendId::Apt, "apt", PkgScope::System, "curl")],
                    remove: vec![PkgKey::new(BackendId::Apt, "apt", PkgScope::System, "wget")],
                    upgrade: false,
                },
                &CancellationToken::new(),
            )
            .await
            .expect("mixed plan");
        assert!(!mixed.conflicts.is_empty());
    }

    #[tokio::test]
    async fn plan_tx_extracts_stdout_unmet_deps_and_sync_matches_multiarch_upgrades() {
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let log_file = dir.path().join("apt.log");
        let apt_get = dir.path().join("apt-get");
        fs::write(
            &apt_get,
            format!(
                r#"#!/bin/sh
echo "apt-get $*" >> "{log}"
case "$*" in
  *"upgrade"*)
    echo "Inst libc6:i386 [2.39-1] (2.40-1 Debian:13.8/stable [i386])"
    exit 0
    ;;
  *"install -- brokenpkg"*)
    echo "Reading package lists..."
    echo "The following packages have unmet dependencies:"
    echo " brokenpkg : Depends: missing-lib (>= 2.0) but it is not installable"
    echo "E: Unable to correct problems, you have held broken packages."
    exit 100
    ;;
esac
exit 0
"#,
                log = log_file.display()
            ),
        )
        .unwrap();
        let dpkg_q = dir.path().join("dpkg-query");
        fs::write(
            &dpkg_q,
            "#!/bin/sh\nprintf 'libc6\\t2.39-1\\t1024\\tii \\tGNU C Library\\n'\n",
        )
        .unwrap();
        let apt_cache = dir.path().join("apt-cache");
        fs::write(
            &apt_cache,
            "#!/bin/sh\nprintf 'Package: libc6\\nVersion: 2.40-1\\nInstalled-Size: 1024\\nDescription: GNU C Library\\n\\n'\n",
        )
        .unwrap();
        for p in [&apt_get, &dpkg_q, &apt_cache] {
            let mut perms = fs::metadata(p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(p, perms).unwrap();
        }

        let lists_dir = dir.path().join("lists");
        fs::create_dir_all(&lists_dir).unwrap();
        for name in [
            "deb.debian.org_Packages",
            "deb.debian.org_Packages.lz4",
            "deb.debian.org_Packages.gz",
            "deb.debian.org_Packages.xz",
            "deb.debian.org_InRelease",
            "deb.debian.org_Release",
            "deb.debian.org_lock",
        ] {
            fs::write(lists_dir.join(name), "data").unwrap();
        }
        let status_file = dir.path().join("status");
        fs::write(&status_file, "status").unwrap();

        let backend = AptBackend::new(AptBackendConfig {
            apt_get_bin: apt_get,
            apt_cache_bin: apt_cache,
            apt_mark_bin: None,
            dpkg_query_bin: dpkg_q,
            status_file,
            lists_dir,
            extra_protected: Vec::new(),
        });

        let snap = backend
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await
            .expect("snapshot");
        let libc = snap
            .packages
            .iter()
            .find(|p| p.key.name == "libc6")
            .expect("libc6");
        assert!(libc.installed);
        assert!(
            libc.has_update,
            "multi-arch Inst libc6:i386 must mark libc6 as having an update"
        );

        let broken = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Apt,
                        "apt",
                        PkgScope::System,
                        "brokenpkg",
                    )],
                    remove: vec![],
                    upgrade: false,
                },
                &CancellationToken::new(),
            )
            .await
            .expect("broken plan");
        assert!(
            broken
                .conflicts
                .iter()
                .any(|c| c.contains("unmet dependencies"))
        );
        assert!(
            broken
                .conflicts
                .iter()
                .any(|c| c.contains("brokenpkg : Depends: missing-lib"))
        );
        assert!(
            broken
                .conflicts
                .iter()
                .any(|c| c.contains("broken packages"))
        );
        assert!(
            !broken
                .conflicts
                .iter()
                .any(|c| c.contains("Reading package lists"))
        );

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(
            log.lines().any(|l| l.contains("install -- brokenpkg")),
            "expected `--` separator before package name in log:\n{log}"
        );

        let stamps = backend.source_stamps();
        let names: Vec<String> = stamps
            .iter()
            .filter_map(|s| {
                Path::new(&s.path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .collect();
        for expected in [
            "status",
            "deb.debian.org_Packages",
            "deb.debian.org_Packages.lz4",
            "deb.debian.org_Packages.gz",
            "deb.debian.org_Packages.xz",
            "deb.debian.org_InRelease",
            "deb.debian.org_Release",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "missing stamp {expected} in {names:?}"
            );
        }
        assert!(!names.iter().any(|n| n == "deb.debian.org_lock"));
    }

    proptest! {
        #[test]
        fn rt07_apt_status_fd_never_double_counts_or_exceeds_total(
            events in prop::collection::vec((0usize..6, 0u8..4, 0u16..101), 1..80)
        ) {
            let names = ["pkg-a", "pkg-b", "pkg-c", "pkg-d", "pkg-e", "pkg-f"];
            let mut extractor = AptStatusFdExtractor::default();
            let mut state = ProgressState::new(Some(6));
            let mut prev_done = 0u64;

            for (idx, phase_tag, pct) in events {
                let line = match phase_tag {
                    0 => format!("dlstatus:{}:{}0.0000:Retrieving file", idx + 1, pct.min(10)),
                    1 => format!("pmstatus:{}:{:.4}:Unpacking {}", names[idx], f64::from(pct), names[idx]),
                    2 => format!("pmstatus:{}:{:.4}:Configuring {}", names[idx], f64::from(pct), names[idx]),
                    _ => format!("pmstatus:{}:{:.4}:Installed {}", names[idx], f64::from(pct), names[idx]),
                };
                extractor.observe_line(&line, &mut state);
                prop_assert!(state.finished_pkgs <= 6);
                prop_assert!(state.finished_pkgs >= prev_done);
                prev_done = state.finished_pkgs;
            }
        }
    }
}
