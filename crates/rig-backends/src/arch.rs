use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, ByteSize, Catalog, InstalledEntry, LockStatus, Package, PhaseKind, PhaseStatus,
    PkgDetail, PkgKey, PkgScope, PkgStep, ProgressSignal, ProgressState, ValidationStatus,
    parse_bytes, reconcile_installed,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CachedCommandOutput,
    CommandSpec, ExecOpts, ProgressExtractor, QueryContext, TxPlan, TxRequest,
};
use crate::cache::SourceStamp;
use crate::util::{find_in_path, run_capture, stat_source_stamp};

/// Default host paths for an Arch Linux / CachyOS system.
#[derive(Debug, Clone)]
pub struct ArchBackendConfig {
    pub pacman_bin: PathBuf,
    pub expac_bin: Option<PathBuf>,
    pub checkupdates_bin: Option<PathBuf>,
    pub pacman_conf_bin: Option<PathBuf>,
    pub sync_dir: PathBuf,
    pub local_dir: PathBuf,
    pub lock_path: PathBuf,
    pub os_release_path: PathBuf,
    pub extra_protected: Vec<String>,
}

impl Default for ArchBackendConfig {
    fn default() -> Self {
        Self::probe_system()
    }
}

impl ArchBackendConfig {
    /// Probes standard `$PATH` locations without ever installing missing helper tools.
    #[must_use]
    pub fn probe_system() -> Self {
        Self {
            pacman_bin: find_in_path("pacman").unwrap_or_else(|| PathBuf::from("pacman")),
            expac_bin: find_in_path("expac"),
            checkupdates_bin: find_in_path("checkupdates"),
            pacman_conf_bin: find_in_path("pacman-conf"),
            sync_dir: PathBuf::from("/var/lib/pacman/sync"),
            local_dir: PathBuf::from("/var/lib/pacman/local"),
            lock_path: PathBuf::from("/var/lib/pacman/db.lck"),
            os_release_path: PathBuf::from("/etc/os-release"),
            extra_protected: Vec::new(),
        }
    }
}

/// Arch / CachyOS package backend powered by `pacman`, optional `expac`, and `checkupdates`.
#[derive(Debug, Clone)]
pub struct ArchBackend {
    cfg: ArchBackendConfig,
}

impl Default for ArchBackend {
    fn default() -> Self {
        Self::new(ArchBackendConfig::probe_system())
    }
}

impl ArchBackend {
    #[must_use]
    pub fn new(cfg: ArchBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn config(&self) -> &ArchBackendConfig {
        &self.cfg
    }

    /// Collects `mtime`/`size`/`inode` stamps for Arch sync DBs and local DB root for cache invalidation.
    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_sync_source_stamps(&self.cfg.sync_dir, &self.cfg.local_dir)
    }

    async fn run_cached(
        &self,
        ctx: &QueryContext,
        program: &Path,
        args: &[String],
        allow_exit_codes: &[i32],
        cancel: &CancellationToken,
    ) -> Result<CachedCommandOutput, BackendError> {
        let mut cache_key = Vec::with_capacity(1 + args.len());
        cache_key.push(program.to_string_lossy().into_owned());
        cache_key.extend(args.iter().cloned());

        let program_owned = program.to_path_buf();
        let args_owned = args.to_vec();
        let allowed = allow_exit_codes.to_vec();
        let cancel_cloned = cancel.clone();

        ctx.get_or_run(cache_key, || async move {
            run_capture(&program_owned, &args_owned, &allowed, &cancel_cloned).await
        })
        .await
    }

    async fn query_repo_order(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, BackendError> {
        let Some(conf_bin) = &self.cfg.pacman_conf_bin else {
            return Ok(Vec::new());
        };
        let args = vec!["--repo-list".to_string()];
        let out = self.run_cached(ctx, conf_bin, &args, &[0], cancel).await?;
        Ok(out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    async fn query_sync_packages(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<Vec<Package>, BackendError> {
        if let Some(expac) = &self.cfg.expac_bin {
            let args = vec!["-S".to_string(), "%r\t%n\t%v\t%m\t%k\t%d".to_string()];
            match self.run_cached(ctx, expac, &args, &[0], cancel).await {
                Ok(out) => return Ok(parse_expac_sync_output(&out.stdout)),
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                Err(_) => {}
            }
        }
        // Without `expac`, `pacman -Si` provides real descriptions, download sizes, and
        // installed sizes for all sync packages in a single local call (cached in rkyv).
        let si_args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Si".to_string(),
        ];
        match self
            .run_cached(ctx, &self.cfg.pacman_bin, &si_args, &[0], cancel)
            .await
        {
            Ok(out) => {
                let parsed = parse_pacman_si_output(&out.stdout);
                if !parsed.is_empty() {
                    return Ok(parsed);
                }
            }
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) => {}
        }
        let args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Sl".to_string(),
        ];
        let out = self
            .run_cached(ctx, &self.cfg.pacman_bin, &args, &[0], cancel)
            .await?;
        Ok(parse_pacman_sl_output(&out.stdout))
    }

    async fn query_installed_versions(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<
        (
            Vec<(String, String)>,
            HashMap<String, ByteSize>,
            HashMap<String, CompactString>,
        ),
        BackendError,
    > {
        let q_fut = async {
            let args = vec!["--color".to_string(), "never".to_string(), "-Q".to_string()];
            let out = self
                .run_cached(ctx, &self.cfg.pacman_bin, &args, &[0, 1], cancel)
                .await?;
            if out.exit_code == 1 && out.stdout.trim().is_empty() {
                return Ok::<Vec<(String, String)>, BackendError>(Vec::new());
            }
            if out.exit_code != 0 {
                return Err(BackendError::Command(format!(
                    "pacman -Q exited with {}: {}",
                    out.exit_code,
                    out.stderr.trim()
                )));
            }
            Ok(parse_name_version_lines(&out.stdout))
        };

        let meta_fut = async {
            if let Some(expac) = &self.cfg.expac_bin {
                let args = vec!["-Q".to_string(), "%n\t%m\t%d".to_string()];
                match self.run_cached(ctx, expac, &args, &[0], cancel).await {
                    Ok(out) => return Ok(parse_expac_installed_meta(&out.stdout)),
                    Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                    Err(_) => {}
                }
            }
            let args = vec![
                "--color".to_string(),
                "never".to_string(),
                "-Qi".to_string(),
            ];
            match self
                .run_cached(ctx, &self.cfg.pacman_bin, &args, &[0, 1], cancel)
                .await
            {
                Ok(out) if out.exit_code == 0 => Ok(parse_pacman_qi_metadata(&out.stdout)),
                Err(BackendError::Cancelled) => Err(BackendError::Cancelled),
                _ => Ok((HashMap::new(), HashMap::new())),
            }
        };

        let (installed_res, meta_res) = tokio::join!(q_fut, meta_fut);
        let (sizes, descs) = meta_res?;
        Ok((installed_res?, sizes, descs))
    }

    async fn query_name_set(
        &self,
        ctx: &QueryContext,
        flag: &str,
        cancel: &CancellationToken,
    ) -> Result<BTreeSet<String>, BackendError> {
        let args = vec!["--color".to_string(), "never".to_string(), flag.to_string()];
        let out = self
            .run_cached(ctx, &self.cfg.pacman_bin, &args, &[0, 1], cancel)
            .await?;
        if out.exit_code == 1 && out.stdout.trim().is_empty() {
            return Ok(BTreeSet::new());
        }
        if out.exit_code != 0 {
            return Err(BackendError::Command(format!(
                "pacman {flag} exited with {}: {}",
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(parse_first_column_set(&out.stdout))
    }

    async fn query_updates_map(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BTreeMap<String, CompactString>, BackendError> {
        let args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Qu".to_string(),
        ];
        let out = self
            .run_cached(ctx, &self.cfg.pacman_bin, &args, &[0, 1], cancel)
            .await?;
        if out.exit_code == 1 && out.stdout.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        if out.exit_code != 0 {
            return Err(BackendError::Command(format!(
                "pacman -Qu exited with {}: {}",
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(parse_updates_lines(&out.stdout))
    }

    async fn resolve_repos_for_plan(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<(Vec<String>, Vec<Package>, HashMap<String, String>), BackendError> {
        let (repo_order_res, sync_res, installed_res) = tokio::join!(
            self.query_repo_order(ctx, cancel),
            self.query_sync_packages(ctx, cancel),
            self.query_installed_versions(ctx, cancel),
        );
        let repo_order = match repo_order_res {
            Ok(order) => order,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) => Vec::new(),
        };
        let sync_packages = sync_res?;
        let (installed_versions, _, _) = installed_res?;
        let installed_map = installed_versions.into_iter().collect();
        Ok((repo_order, sync_packages, installed_map))
    }

    /// Runs `checkupdates --nocolor` safely without touching `/var/lib/pacman/sync`,
    /// falling back cleanly to `pacman -Qu` when absent or offline.
    pub async fn query_remote_updates(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BTreeMap<String, CompactString>, BackendError> {
        if let Some(checkupdates) = &self.cfg.checkupdates_bin {
            let args = vec!["--nocolor".to_string()];
            match self
                .run_cached(ctx, checkupdates, &args, &[0, 1, 2], cancel)
                .await
            {
                Ok(out) => {
                    if out.exit_code == 0 {
                        return Ok(parse_updates_lines(&out.stdout));
                    }
                    if out.exit_code == 2 {
                        return Ok(BTreeMap::new());
                    }
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                Err(_) => {}
            }
        }
        self.query_updates_map(ctx, cancel).await
    }

    async fn query_sync_installed_sizes(
        &self,
        keys: &[PkgKey],
        cancel: &CancellationToken,
    ) -> Result<HashMap<(String, String), u64>, BackendError> {
        let mut targets = Vec::new();
        let mut seen = BTreeSet::new();
        for key in keys {
            let target = if key.repo.is_empty() || key.repo == "local" || key.repo == "sync" {
                key.name.to_string()
            } else {
                format!("{}/{}", key.repo, key.name)
            };
            if seen.insert(target.clone()) {
                targets.push(target);
            }
        }
        if targets.is_empty() {
            return Ok(HashMap::new());
        }

        if let Some(expac) = &self.cfg.expac_bin {
            let mut args = vec!["-S".to_string(), "%r/%n %m".to_string(), "--".to_string()];
            args.extend(targets.iter().cloned());
            match run_capture(expac, &args, &[0, 1], cancel).await {
                Ok(out) if !out.stdout.trim().is_empty() => {
                    return Ok(parse_expac_repo_sizes(&out.stdout));
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                _ => {}
            }
        }

        let mut args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Si".to_string(),
            "--".to_string(),
        ];
        args.extend(targets);
        match run_capture(&self.cfg.pacman_bin, &args, &[0, 1], cancel).await {
            Ok(out) => Ok(parse_pacman_si_output(&out.stdout)
                .into_iter()
                .filter_map(|p| {
                    p.installed_size
                        .map(|sz| ((p.key.repo.to_string(), p.key.name.to_string()), sz.0))
                })
                .collect()),
            Err(BackendError::Cancelled) => Err(BackendError::Cancelled),
            Err(_) => Ok(HashMap::new()),
        }
    }

    async fn query_installed_sizes_for(
        &self,
        keys: &[PkgKey],
        cancel: &CancellationToken,
    ) -> Result<HashMap<String, u64>, BackendError> {
        let mut names = Vec::new();
        let mut seen = BTreeSet::new();
        for key in keys {
            if seen.insert(key.name.to_string()) {
                names.push(key.name.to_string());
            }
        }
        if names.is_empty() {
            return Ok(HashMap::new());
        }

        if let Some(expac) = &self.cfg.expac_bin {
            let mut args = vec!["-Q".to_string(), "%n %m".to_string(), "--".to_string()];
            args.extend(names.iter().cloned());
            match run_capture(expac, &args, &[0, 1], cancel).await {
                Ok(out) if out.exit_code == 0 || !out.stdout.trim().is_empty() => {
                    return Ok(parse_expac_installed_sizes(&out.stdout));
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                _ => {}
            }
        }

        let mut args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Qi".to_string(),
            "--".to_string(),
        ];
        args.extend(names);
        match run_capture(&self.cfg.pacman_bin, &args, &[0, 1], cancel).await {
            Ok(out) => {
                let (sizes, _) = parse_pacman_qi_metadata(&out.stdout);
                Ok(sizes.into_iter().map(|(k, v)| (k, v.0)).collect())
            }
            Err(BackendError::Cancelled) => Err(BackendError::Cancelled),
            Err(_) => Ok(HashMap::new()),
        }
    }
}

#[async_trait]
impl Backend for ArchBackend {
    fn id(&self) -> BackendId {
        BackendId::Arch
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: false,
            supports_aur: false,
            supports_dry_run_solver: true,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_string()];
        match run_capture(&self.cfg.pacman_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Arch,
                available: true,
                version: parse_pacman_version(&out.stdout),
            },
            Err(_) => BackendDetection {
                id: BackendId::Arch,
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
        let (
            repo_order,
            sync_res,
            installed_res,
            explicit_res,
            foreign_res,
            orphan_res,
            updates_res,
        ) = tokio::join!(
            self.query_repo_order(ctx, cancel),
            self.query_sync_packages(ctx, cancel),
            self.query_installed_versions(ctx, cancel),
            self.query_name_set(ctx, "-Qe", cancel),
            self.query_name_set(ctx, "-Qm", cancel),
            self.query_name_set(ctx, "-Qtdq", cancel),
            self.query_updates_map(ctx, cancel),
        );

        let repo_order = match repo_order {
            Ok(order) => order,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) => Vec::new(),
        };
        let sync_packages = sync_res?;
        let (installed_versions, installed_sizes, installed_descs) = installed_res?;
        let explicit = explicit_res?;
        let foreign = foreign_res?;
        let orphans = orphan_res?;
        let updates = updates_res?;

        let packages = build_reconciled_packages(
            &repo_order,
            sync_packages,
            &installed_versions,
            &installed_sizes,
            &installed_descs,
            &explicit,
            &foreign,
            &orphans,
            &updates,
        );

        Ok(BackendSnapshot {
            id: BackendId::Arch,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let args = if key.repo == "local" || key.repo.is_empty() {
            vec![
                "--color".to_string(),
                "never".to_string(),
                "-Qi".to_string(),
                "--".to_string(),
                key.name.to_string(),
            ]
        } else {
            vec![
                "--color".to_string(),
                "never".to_string(),
                "-Si".to_string(),
                "--".to_string(),
                format!("{}/{}", key.repo, key.name),
            ]
        };

        let out = match run_capture(&self.cfg.pacman_bin, &args, &[0], cancel).await {
            Ok(out) => out,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) if key.repo != "local" && !key.repo.is_empty() => {
                // Fallback to `-Qi` if the user inspects a package no longer in that sync repo.
                let fallback = vec![
                    "--color".to_string(),
                    "never".to_string(),
                    "-Qi".to_string(),
                    "--".to_string(),
                    key.name.to_string(),
                ];
                run_capture(&self.cfg.pacman_bin, &fallback, &[0], cancel).await?
            }
            Err(err) => return Err(err),
        };

        Ok(parse_pacman_info_detail(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        let mut plan = TxPlan::default();
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            plan.conflicts.push(
                "Mixed install/upgrade and remove in a single pacman transaction are not supported; run them as separate transactions.".to_string(),
            );
            return Ok(plan);
        }
        let mut download_bytes: u64 = 0;
        let mut saw_download_size = false;
        let mut installed_delta: i128 = 0;
        let mut saw_installed_delta = false;
        let ctx = QueryContext::new();

        if req.upgrade {
            let updates = self.query_updates_map(&ctx, cancel).await?;
            if !updates.is_empty() {
                let lookup = match self.resolve_repos_for_plan(&ctx, cancel).await {
                    Ok(data) => Some(data),
                    Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                    Err(_) => None,
                };
                if let Some((repo_order, sync_packages, installed_map)) = &lookup {
                    let repo_rank: HashMap<&str, usize> = repo_order
                        .iter()
                        .enumerate()
                        .map(|(idx, r)| (r.as_str(), idx))
                        .collect();
                    let by_name = build_sync_repo_index(&repo_rank, sync_packages);
                    for name in updates.keys() {
                        let repo = resolve_installed_repo(
                            name.as_str(),
                            installed_map.get(name.as_str()).map(String::as_str),
                            false,
                            &by_name,
                        )
                        .unwrap_or("sync");
                        plan.to_upgrade.push(PkgKey::new(
                            BackendId::Arch,
                            repo,
                            PkgScope::System,
                            name.as_str(),
                        ));
                    }
                } else {
                    for name in updates.keys() {
                        plan.to_upgrade.push(PkgKey::new(
                            BackendId::Arch,
                            "sync",
                            PkgScope::System,
                            name.as_str(),
                        ));
                    }
                }
            }
        }

        if !req.install.is_empty() {
            let mut args = vec![
                "--color".to_string(),
                "never".to_string(),
                "-Sp".to_string(),
                "--needed".to_string(),
                "--print-format".to_string(),
                "%r %n %v %s".to_string(),
                "--".to_string(),
            ];
            for key in &req.install {
                if key.repo.is_empty() || key.repo == "local" || key.repo == "sync" {
                    args.push(key.name.to_string());
                } else {
                    args.push(format!("{}/{}", key.repo, key.name));
                }
            }
            let out = run_capture(&self.cfg.pacman_bin, &args, &[0, 1], cancel).await?;
            if out.exit_code != 0 {
                let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim());
                for line in combined.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    plan.conflicts.push(line.to_string());
                }
            } else {
                let before = plan.to_install.len();
                for line in out.stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    let mut parts = line.split_whitespace();
                    let (Some(repo), Some(name), Some(_ver), Some(size_str)) =
                        (parts.next(), parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    plan.to_install.push(PkgKey::new(
                        BackendId::Arch,
                        repo,
                        PkgScope::System,
                        name,
                    ));
                    if let Ok(sz) = size_str.parse::<u64>() {
                        download_bytes = download_bytes.saturating_add(sz);
                        saw_download_size = true;
                    }
                }
                // Only record explicit_targets when pacman actually has packages to install;
                // otherwise up-to-date targets trigger a pointless sudo pacman no-op step
                // before AUR helpers in mixed transactions.
                if plan.to_install.len() > before {
                    plan.explicit_targets.extend(req.install.iter().cloned());
                }
            }
        }

        let mut remove_candidates: Vec<Package> = Vec::new();
        if !req.remove.is_empty() {
            let req_remove_repos: HashMap<&str, &str> = req
                .remove
                .iter()
                .filter(|k| !k.repo.is_empty() && k.repo != "sync")
                .map(|k| (k.name.as_str(), k.repo.as_str()))
                .collect();
            let mut args = vec![
                "--color".to_string(),
                "never".to_string(),
                "-Rp".to_string(),
                "--print-format".to_string(),
                "%n %v %s".to_string(),
                "--".to_string(),
            ];
            for key in &req.remove {
                args.push(key.name.to_string());
            }
            let out = run_capture(&self.cfg.pacman_bin, &args, &[0, 1], cancel).await?;
            if out.exit_code != 0 {
                let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim());
                for line in combined.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    plan.conflicts.push(line.to_string());
                }
                for key in &req.remove {
                    plan.to_remove.push(key.clone());
                    remove_candidates.push(Package {
                        key: key.clone(),
                        version: CompactString::default(),
                        installed_version: None,
                        desc: CompactString::default(),
                        installed_size: None,
                        download_size: None,
                        installed: true,
                        explicit: false,
                        orphan: false,
                        foreign: false,
                        has_update: false,
                    });
                }
            } else {
                let rows: Vec<(String, Option<CompactString>, Option<u64>)> = out
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .filter_map(|line| {
                        let mut parts = line.split_whitespace();
                        let name = parts.next()?.to_owned();
                        let ver = parts.next().map(CompactString::new);
                        let size = parts.next().and_then(|s| s.parse::<u64>().ok());
                        Some((name, ver, size))
                    })
                    .collect();
                let needs_lookup = rows
                    .iter()
                    .any(|(name, _, _)| !req_remove_repos.contains_key(name.as_str()));
                let lookup = if needs_lookup {
                    match self.resolve_repos_for_plan(&ctx, cancel).await {
                        Ok(data) => Some(data),
                        Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                let repo_rank: HashMap<&str, usize> = lookup
                    .as_ref()
                    .map(|(order, _, _)| {
                        order
                            .iter()
                            .enumerate()
                            .map(|(idx, r)| (r.as_str(), idx))
                            .collect()
                    })
                    .unwrap_or_default();
                let by_name = lookup
                    .as_ref()
                    .map(|(_, sync_pkgs, _)| build_sync_repo_index(&repo_rank, sync_pkgs))
                    .unwrap_or_default();

                for (name, ver, size) in rows {
                    let repo = if let Some(&known) = req_remove_repos.get(name.as_str()) {
                        known
                    } else {
                        let inst_ver = lookup
                            .as_ref()
                            .and_then(|(_, _, inst)| inst.get(&name).map(String::as_str))
                            .or(ver.as_deref());
                        resolve_installed_repo(&name, inst_ver, false, &by_name).unwrap_or("local")
                    };
                    if let Some(sz) = size {
                        installed_delta -= i128::from(sz);
                        saw_installed_delta = true;
                    }
                    let key = PkgKey::new(BackendId::Arch, repo, PkgScope::System, name.as_str());
                    plan.to_remove.push(key.clone());
                    remove_candidates.push(Package {
                        key,
                        version: ver.clone().unwrap_or_default(),
                        installed_version: ver,
                        desc: CompactString::default(),
                        installed_size: size.map(ByteSize),
                        download_size: None,
                        installed: true,
                        explicit: false,
                        orphan: false,
                        foreign: false,
                        has_update: false,
                    });
                }
            }
        }

        if !plan.to_install.is_empty() || !plan.to_upgrade.is_empty() {
            let mut size_keys = Vec::with_capacity(plan.to_install.len() + plan.to_upgrade.len());
            size_keys.extend(plan.to_install.iter().cloned());
            size_keys.extend(plan.to_upgrade.iter().cloned());
            let (sync_res, inst_res) = tokio::join!(
                self.query_sync_installed_sizes(&size_keys, cancel),
                self.query_installed_sizes_for(&size_keys, cancel),
            );
            let sync_sizes = sync_res?;
            let inst_sizes = inst_res?;
            if let Some(delta) = compute_arch_size_delta(
                &plan.to_install,
                &plan.to_upgrade,
                &sync_sizes,
                &inst_sizes,
            ) {
                installed_delta += i128::from(delta);
                saw_installed_delta = true;
            }
        }

        if saw_download_size {
            plan.download_size = Some(ByteSize(download_bytes));
        }
        if saw_installed_delta {
            plan.installed_size_delta = i64::try_from(installed_delta).ok();
        }

        // Reuse `protected_packages` so `bash`, kernel variants, `extra_protected`, and running
        // kernel checks stay single-source.
        if !remove_candidates.is_empty() {
            let protected = self.protected_packages(&remove_candidates);
            for key in &plan.to_remove {
                if protected.contains(key) {
                    plan.warnings.push(format!(
                        "Protected package '{}' requires typing exact CONFIRM before removal.",
                        key.name
                    ));
                }
            }
        }

        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if opts.no_color {
            args.push("--color".to_string());
            args.push("never".to_string());
        }
        if !opts.interactive {
            args.push("--noconfirm".to_string());
        }

        // Never run `-Sy <pkg>` (Arch partial-upgrade invariant, Brief §6.2 #1 / RT-21).
        let install_args: &[PkgKey] = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };
        if !plan.to_upgrade.is_empty() {
            args.push("-Syu".to_string());
            if !install_args.is_empty() {
                args.push("--".to_string());
                for key in install_args {
                    args.push(format_install_target(key));
                }
            }
        } else if !plan.to_install.is_empty() || !plan.explicit_targets.is_empty() {
            args.push("-S".to_string());
            args.push("--needed".to_string());
            args.push("--".to_string());
            for key in install_args {
                args.push(format_install_target(key));
            }
        } else if !plan.to_remove.is_empty() {
            args.push("-R".to_string());
            args.push("--".to_string());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        }

        CommandSpec {
            program: self.cfg.pacman_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_string(), "C".to_string()),
                ("LANG".to_string(), "C".to_string()),
            ],
            needs_root: true,
        }
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(PacmanProgressExtractor::default())
    }

    fn check_locks(&self) -> LockStatus {
        let path = if self.cfg.lock_path == Path::new("/var/lib/pacman/db.lck") {
            PacmanConfInfo::probe_system().db_lock_path()
        } else {
            self.cfg.lock_path.clone()
        };
        rig_exec::check_pacman_lock(&path)
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let mut protected_names: BTreeSet<String> = [
            "pacman",
            "glibc",
            "systemd",
            "bash",
            "filesystem",
            "linux",
            "linux-lts",
            "linux-zen",
            "linux-hardened",
            "linux-cachyos",
            "linux-cachyos-lts",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
        for extra in &self.cfg.extra_protected {
            protected_names.insert(extra.clone());
        }
        if self.cfg.pacman_conf_bin.is_some() {
            for hold in PacmanConfInfo::probe_system().hold_pkgs {
                protected_names.insert(hold);
            }
        }

        let kernel_rel = crate::util::running_kernel_release();
        installed
            .iter()
            .filter(|pkg| {
                pkg.installed
                    && (protected_names.contains(pkg.key.name.as_str())
                        || crate::util::is_running_kernel_package(
                            pkg.key.name.as_str(),
                            pkg.installed_version.as_deref(),
                            kernel_rel.as_deref(),
                        ))
            })
            .map(|pkg| pkg.key.clone())
            .collect()
    }

    fn validate_config(&self) -> ValidationStatus {
        if self.cfg.sync_dir.exists() && self.cfg.local_dir.exists() {
            ValidationStatus::Verified {
                checker: CompactString::const_new("arch-db-paths"),
            }
        } else {
            ValidationStatus::Unverified {
                reason: CompactString::new("pacman sync/local directories not found"),
            }
        }
    }
}

fn format_install_target(key: &PkgKey) -> String {
    if key.repo.is_empty() || key.repo == "local" || key.repo == "sync" {
        key.name.to_string()
    } else {
        format!("{}/{}", key.repo, key.name)
    }
}

/// Conservative pacman live-output progress extractor.
///
/// Phase transitions for single-package install/remove (`:: Retrieving packages...`,
/// `checking keyring...`, `checking package integrity...`, `:: Processing package changes...`,
/// `installing <pkg>...`, `removing <pkg>...`, and `:: Running post-transaction hooks...`) are
/// verified against real `pacman v7.1.0` PTY fixtures under `tests/fixtures/pacman/`.
/// Download progress stays honestly indeterminate unless real byte counts are observed.
#[derive(Debug, Default)]
pub struct PacmanProgressExtractor {
    current_pkg: Option<PkgKey>,
    max_step_seen: Option<u64>,
    seen_single_pkgs: BTreeSet<CompactString>,
}

impl ProgressExtractor for PacmanProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }

        let observed_at = state.elapsed;

        // Verified against Arch Linux container `pacman -Syu` capture (`:: Synchronizing package databases...`).
        if trimmed.starts_with(":: Synchronizing package databases") {
            set_phase_active(state, PhaseKind::Sync, "Syncing databases");
            return;
        }
        if trimmed.starts_with(":: Retrieving packages") {
            if matches!(
                state
                    .phases
                    .iter()
                    .find(|p| p.kind == PhaseKind::Sync)
                    .map(|p| &p.status),
                Some(PhaseStatus::Active(_))
            ) {
                mark_phase_done(state, PhaseKind::Sync);
            }
            set_phase_active(state, PhaseKind::Download, "Retrieving packages");
            return;
        }
        if trimmed.starts_with("checking keyring")
            || trimmed.starts_with("checking package integrity")
        {
            if matches!(
                state
                    .phases
                    .iter()
                    .find(|p| p.kind == PhaseKind::Download)
                    .map(|p| &p.status),
                Some(PhaseStatus::Active(_))
            ) {
                mark_phase_done(state, PhaseKind::Download);
            }
            set_phase_active(state, PhaseKind::Verify, "Verifying packages");
            return;
        }
        if trimmed.starts_with(":: Processing package changes") {
            if matches!(
                state
                    .phases
                    .iter()
                    .find(|p| p.kind == PhaseKind::Verify)
                    .map(|p| &p.status),
                Some(PhaseStatus::Active(_))
            ) {
                mark_phase_done(state, PhaseKind::Verify);
            }
            set_phase_active(state, PhaseKind::Install, "Processing package changes");
            return;
        }
        if trimmed.starts_with(":: Running post-transaction hooks") {
            if let Some(prev) = self.current_pkg.take() {
                let prev_finished = state.finished_pkgs;
                state.observe_pkg_step(prev, PkgStep::Done, observed_at);
                state.finished_pkgs = match state.total_pkgs {
                    Some(total) => state.finished_pkgs.max(prev_finished).max(total),
                    None => state.finished_pkgs.max(prev_finished),
                };
            } else if let Some(total) = state.total_pkgs {
                state.finished_pkgs = state.finished_pkgs.max(total);
            }
            mark_phase_done(state, PhaseKind::Install);
            set_phase_active(state, PhaseKind::Hooks, "Running hooks");
            return;
        }

        // Ignore package-step lines once Hooks is already active/done on repeated screen scans.
        if furthest_active_or_done_rank(state).is_some_and(|r| r > phase_rank(PhaseKind::Install)) {
            return;
        }

        // Verified against Arch Linux container 14-package `-Syu` capture (`( 1/14) upgrading ...`).
        if let Some((done, total, pkg_name)) = parse_pacman_package_step_line(trimmed) {
            // Skip rows already processed on previous VT snapshot rescans so earlier rows never
            // prematurely mark the current in-progress package as Done.
            if self.max_step_seen.is_some_and(|prev| done <= prev) {
                return;
            }
            self.max_step_seen = Some(done);
            if matches!(
                state
                    .phases
                    .iter()
                    .find(|p| p.kind == PhaseKind::Verify)
                    .map(|p| &p.status),
                Some(PhaseStatus::Active(_))
            ) {
                mark_phase_done(state, PhaseKind::Verify);
            }
            state.total_pkgs = Some(total);
            let key = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, pkg_name);
            let prev_finished = state.finished_pkgs;
            if let Some(prev) = self.current_pkg.replace(key.clone())
                && prev != key
            {
                state.observe_pkg_step(prev, PkgStep::Done, observed_at);
            }
            state.observe_pkg_step(key, PkgStep::Unpacking, observed_at);
            state.finished_pkgs = state
                .finished_pkgs
                .max(prev_finished)
                .max(done.saturating_sub(1))
                .min(total);
            set_phase_determinate(state, PhaseKind::Install, state.finished_pkgs, total);
            return;
        }

        // Verified against `tests/fixtures/pacman/{install,remove}-figlet.bytes`:
        // single-package lines omit `(n/m)` and print `installing figlet...` / `removing figlet...`.
        if self.max_step_seen.is_none()
            && let Some(pkg_name) = parse_pacman_single_package_step_line(trimmed)
        {
            if !self.seen_single_pkgs.insert(CompactString::new(pkg_name)) {
                return;
            }
            if matches!(
                state
                    .phases
                    .iter()
                    .find(|p| p.kind == PhaseKind::Verify)
                    .map(|p| &p.status),
                Some(PhaseStatus::Active(_))
            ) {
                mark_phase_done(state, PhaseKind::Verify);
            }
            let key = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, pkg_name);
            if let Some(prev) = self.current_pkg.replace(key.clone())
                && prev != key
            {
                state.observe_pkg_step(prev, PkgStep::Done, observed_at);
            }
            state.observe_pkg_step(key, PkgStep::Unpacking, observed_at);
            set_phase_active(state, PhaseKind::Install, "Processing package changes");
        }
    }
}

fn is_pacman_step_verb(verb: &str) -> bool {
    matches!(
        verb,
        "installing" | "upgrading" | "reinstalling" | "downgrading" | "removing"
    )
}

fn parse_pacman_package_step_line(line: &str) -> Option<(u64, u64, &str)> {
    let rest = line.strip_prefix('(')?;
    let (counts, after_paren) = rest.split_once(')')?;
    let (done_s, total_s) = counts.split_once('/')?;
    let done = done_s.trim().parse::<u64>().ok()?;
    let total = total_s.trim().parse::<u64>().ok()?;
    let mut words = after_paren.split_whitespace();
    let verb = words.next()?;
    if !is_pacman_step_verb(verb) {
        return None;
    }
    let name = words.next()?.trim_end_matches('.');
    (!name.is_empty()).then_some((done, total, name))
}

fn parse_pacman_single_package_step_line(line: &str) -> Option<&str> {
    let stripped = line.strip_suffix("...")?;
    let mut words = stripped.split_whitespace();
    let verb = words.next()?;
    if !is_pacman_step_verb(verb) {
        return None;
    }
    let name = words.next()?;
    (words.next().is_none() && !name.is_empty()).then_some(name)
}

fn phase_rank(kind: PhaseKind) -> usize {
    match kind {
        PhaseKind::Sync => 0,
        PhaseKind::Download => 1,
        PhaseKind::Verify => 2,
        PhaseKind::Install => 3,
        PhaseKind::Hooks => 4,
    }
}

fn furthest_active_or_done_rank(state: &ProgressState) -> Option<usize> {
    state
        .phases
        .iter()
        .filter(|p| !matches!(p.status, PhaseStatus::Pending))
        .map(|p| phase_rank(p.kind))
        .max()
}

fn set_phase_active(state: &mut ProgressState, kind: PhaseKind, label: &str) {
    let target_rank = phase_rank(kind);
    if furthest_active_or_done_rank(state).is_some_and(|r| r > target_rank) {
        return;
    }
    if let Some(step) = state.phases.iter_mut().find(|p| p.kind == kind)
        && matches!(step.status, PhaseStatus::Pending)
    {
        step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
            label: CompactString::new(label),
        });
    }
}

fn set_phase_determinate(state: &mut ProgressState, kind: PhaseKind, done: u64, total: u64) {
    let target_rank = phase_rank(kind);
    if furthest_active_or_done_rank(state).is_some_and(|r| r > target_rank) {
        return;
    }
    if let Some(step) = state.phases.iter_mut().find(|p| p.kind == kind)
        && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
    {
        step.status = PhaseStatus::Active(ProgressSignal::Determinate {
            done,
            total,
            bytes_done: None,
            bytes_total: None,
            speed_bps: None,
            eta_secs: None,
        });
    }
}

fn mark_phase_done(state: &mut ProgressState, kind: PhaseKind) {
    if let Some(step) = state.phases.iter_mut().find(|p| p.kind == kind)
        && !matches!(step.status, PhaseStatus::Failed)
    {
        step.status = PhaseStatus::Done;
    }
}

/// Parses `pacman --version` first line (e.g. `Pacman v7.1.0 - libalpm v16.0.1`).
#[must_use]
pub fn parse_pacman_version(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .find(|line| line.contains("Pacman v"))
        .map(|line| line.trim_start_matches(".--. ").trim().to_string())
}

/// Parses `expac -S "%r\t%n\t%v\t%m\t%k\t%d"` output.
#[must_use]
pub fn parse_expac_sync_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for line in stdout.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(6, '\t');
        let (Some(repo), Some(name), Some(ver), Some(inst_s), Some(dl_s), Some(desc)) = (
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
            key: PkgKey::new(BackendId::Arch, repo, PkgScope::System, name),
            version: CompactString::new(ver),
            installed_version: None,
            desc: CompactString::new(desc),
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

/// Parses `pacman --color never -Sl` output WITHOUT reading `[installed]` annotations (`RT-10` / Brief §6.2 #7).
#[must_use]
pub fn parse_pacman_sl_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(repo), Some(name), Some(ver)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Arch, repo, PkgScope::System, name),
            version: CompactString::new(ver),
            installed_version: None,
            desc: CompactString::default(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    pkgs
}

fn parse_name_version_lines(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?.to_string();
            let ver = parts.next()?.to_string();
            Some((name, ver))
        })
        .collect()
}

/// Parses `pacman --color never -Si` output into [`Package`] records including real
/// descriptions, download sizes, and installed sizes (used when `expac` is not installed).
#[must_use]
pub fn parse_pacman_si_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    let mut repo = String::new();
    let mut name = String::new();
    let mut ver = String::new();
    let mut desc = String::new();
    let mut download_size: Option<ByteSize> = None;
    let mut installed_size: Option<ByteSize> = None;
    let mut in_desc = false;

    let flush = |pkgs: &mut Vec<Package>,
                 repo: &mut String,
                 name: &mut String,
                 ver: &mut String,
                 desc: &mut String,
                 download_size: &mut Option<ByteSize>,
                 installed_size: &mut Option<ByteSize>,
                 in_desc: &mut bool| {
        if !repo.is_empty() && !name.is_empty() && !ver.is_empty() {
            let trimmed_desc = desc.trim();
            let clean_desc = if trimmed_desc == "None" {
                ""
            } else {
                trimmed_desc
            };
            pkgs.push(Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    repo.as_str(),
                    PkgScope::System,
                    name.as_str(),
                ),
                version: CompactString::new(ver.as_str()),
                installed_version: None,
                desc: CompactString::new(clean_desc),
                installed_size: *installed_size,
                download_size: *download_size,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            });
        }
        repo.clear();
        name.clear();
        ver.clear();
        desc.clear();
        *download_size = None;
        *installed_size = None;
        *in_desc = false;
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            flush(
                &mut pkgs,
                &mut repo,
                &mut name,
                &mut ver,
                &mut desc,
                &mut download_size,
                &mut installed_size,
                &mut in_desc,
            );
            continue;
        }
        if line.starts_with(' ') {
            if in_desc {
                let cont = line.trim();
                if !cont.is_empty() {
                    if !desc.is_empty() {
                        desc.push(' ');
                    }
                    desc.push_str(cont);
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            in_desc = false;
            continue;
        };
        let val = val.trim();
        in_desc = false;
        match key.trim() {
            "Repository" => {
                repo.clear();
                repo.push_str(val);
            }
            "Name" => {
                name.clear();
                name.push_str(val);
            }
            "Version" => {
                ver.clear();
                ver.push_str(val);
            }
            "Description" => {
                desc.clear();
                desc.push_str(val);
                in_desc = true;
            }
            "Download Size" => download_size = parse_bytes(val).ok(),
            "Installed Size" => installed_size = parse_bytes(val).ok(),
            _ => {}
        }
    }
    flush(
        &mut pkgs,
        &mut repo,
        &mut name,
        &mut ver,
        &mut desc,
        &mut download_size,
        &mut installed_size,
        &mut in_desc,
    );
    pkgs
}

/// Parses `pacman --color never -Qi` output into installed-size and description maps.
#[must_use]
pub fn parse_pacman_qi_metadata(
    stdout: &str,
) -> (HashMap<String, ByteSize>, HashMap<String, CompactString>) {
    let mut sizes = HashMap::new();
    let mut descs = HashMap::new();
    let mut name = String::new();
    let mut desc = String::new();
    let mut installed_size: Option<ByteSize> = None;
    let mut in_desc = false;

    let flush = |sizes: &mut HashMap<String, ByteSize>,
                 descs: &mut HashMap<String, CompactString>,
                 name: &mut String,
                 desc: &mut String,
                 installed_size: &mut Option<ByteSize>,
                 in_desc: &mut bool| {
        if !name.is_empty() {
            if let Some(sz) = *installed_size {
                sizes.insert(name.clone(), sz);
            }
            let trimmed = desc.trim();
            if !trimmed.is_empty() && trimmed != "None" {
                descs.insert(name.clone(), CompactString::new(trimmed));
            }
        }
        name.clear();
        desc.clear();
        *installed_size = None;
        *in_desc = false;
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            flush(
                &mut sizes,
                &mut descs,
                &mut name,
                &mut desc,
                &mut installed_size,
                &mut in_desc,
            );
            continue;
        }
        if line.starts_with(' ') {
            if in_desc {
                let cont = line.trim();
                if !cont.is_empty() {
                    if !desc.is_empty() {
                        desc.push(' ');
                    }
                    desc.push_str(cont);
                }
            }
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            in_desc = false;
            continue;
        };
        let val = val.trim();
        in_desc = false;
        match key.trim() {
            "Name" => {
                name.clear();
                name.push_str(val);
            }
            "Description" => {
                desc.clear();
                desc.push_str(val);
                in_desc = true;
            }
            "Installed Size" => installed_size = parse_bytes(val).ok(),
            _ => {}
        }
    }
    flush(
        &mut sizes,
        &mut descs,
        &mut name,
        &mut desc,
        &mut installed_size,
        &mut in_desc,
    );
    (sizes, descs)
}

fn parse_expac_installed_meta(
    stdout: &str,
) -> (HashMap<String, ByteSize>, HashMap<String, CompactString>) {
    let mut sizes = HashMap::new();
    let mut descs = HashMap::new();
    for line in stdout.lines() {
        let mut fields = line.splitn(3, '\t');
        let Some(name) = fields.next() else {
            continue;
        };
        if let Some(size_s) = fields.next()
            && let Ok(bytes) = size_s.trim().parse::<u64>()
        {
            sizes.insert(name.to_string(), ByteSize(bytes));
        }
        if let Some(desc) = fields.next() {
            let trimmed = desc.trim();
            if !trimmed.is_empty() {
                descs.insert(name.to_string(), CompactString::new(trimmed));
            }
        }
    }
    (sizes, descs)
}

fn parse_expac_repo_sizes(stdout: &str) -> HashMap<(String, String), u64> {
    let mut map = HashMap::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut parts = line.split_whitespace();
        let (Some(repo_pkg), Some(size_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some((repo, name)) = repo_pkg.split_once('/') else {
            continue;
        };
        if let Ok(bytes) = size_s.parse::<u64>() {
            map.insert((repo.to_string(), name.to_string()), bytes);
        }
    }
    map
}

fn parse_expac_installed_sizes(stdout: &str) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(size_s)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Ok(bytes) = size_s.parse::<u64>() {
            map.insert(name.to_string(), bytes);
        }
    }
    map
}

/// Computes net installed-size delta (bytes) for `to_install` and `to_upgrade` targets.
/// Upgrades only contribute when both new sync size and current installed size are known.
fn compute_arch_size_delta(
    to_install: &[PkgKey],
    to_upgrade: &[PkgKey],
    sync_sizes: &HashMap<(String, String), u64>,
    installed_sizes: &HashMap<String, u64>,
) -> Option<i64> {
    let mut delta: i128 = 0;
    let mut saw_any = false;

    for key in to_install {
        if let Some(&new_sz) = sync_sizes.get(&(key.repo.to_string(), key.name.to_string())) {
            let old_sz = installed_sizes.get(key.name.as_str()).copied().unwrap_or(0);
            delta += i128::from(new_sz) - i128::from(old_sz);
            saw_any = true;
        }
    }
    for key in to_upgrade {
        if let (Some(&new_sz), Some(&old_sz)) = (
            sync_sizes.get(&(key.repo.to_string(), key.name.to_string())),
            installed_sizes.get(key.name.as_str()),
        ) {
            delta += i128::from(new_sz) - i128::from(old_sz);
            saw_any = true;
        }
    }

    saw_any.then(|| i64::try_from(delta).ok()).flatten()
}

fn parse_first_column_set(stdout: &str) -> BTreeSet<String> {
    stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_updates_lines(stdout: &str) -> BTreeMap<String, CompactString> {
    let mut updates = BTreeMap::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Format: `<name> <old_ver> -> <new_ver>` (with optional `[ignored]`).
        let mut parts = trimmed.split_whitespace();
        let (Some(name), Some(_old), Some("->"), Some(new_ver)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        updates.insert(name.to_string(), CompactString::new(new_ver));
    }
    updates
}

fn build_sync_repo_index<'a>(
    repo_rank: &HashMap<&str, usize>,
    sync_packages: &'a [Package],
) -> HashMap<&'a str, Vec<(usize, &'a str, &'a str)>> {
    let mut by_name: HashMap<&'a str, Vec<(usize, &'a str, &'a str)>> = HashMap::new();
    for pkg in sync_packages {
        let rank = repo_rank
            .get(pkg.key.repo.as_str())
            .copied()
            .unwrap_or(usize::MAX);
        by_name.entry(pkg.key.name.as_str()).or_default().push((
            rank,
            pkg.key.repo.as_str(),
            pkg.version.as_str(),
        ));
    }
    by_name
}

fn resolve_installed_repo<'a>(
    name: &str,
    inst_ver: Option<&str>,
    is_foreign: bool,
    by_name: &HashMap<&'a str, Vec<(usize, &'a str, &'a str)>>,
) -> Option<&'a str> {
    if is_foreign {
        return None;
    }
    by_name.get(name).and_then(|candidates| {
        // Prefer exact version match in highest-priority repo, then highest-priority repo overall.
        if let Some(ver) = inst_ver {
            candidates
                .iter()
                .filter(|(_, _, candidate_ver)| *candidate_ver == ver)
                .min_by_key(|(rank, _, _)| *rank)
                .or_else(|| candidates.iter().min_by_key(|(rank, _, _)| *rank))
                .map(|(_, repo, _)| *repo)
        } else {
            candidates
                .iter()
                .min_by_key(|(rank, _, _)| *rank)
                .map(|(_, repo, _)| *repo)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn build_reconciled_packages(
    repo_order: &[String],
    mut sync_packages: Vec<Package>,
    installed_versions: &[(String, String)],
    installed_sizes: &HashMap<String, ByteSize>,
    installed_descs: &HashMap<String, CompactString>,
    explicit: &BTreeSet<String>,
    foreign: &BTreeSet<String>,
    orphans: &BTreeSet<String>,
    updates: &BTreeMap<String, CompactString>,
) -> Vec<Package> {
    let repo_rank: HashMap<&str, usize> = repo_order
        .iter()
        .enumerate()
        .map(|(idx, r)| (r.as_str(), idx))
        .collect();

    let by_name = build_sync_repo_index(&repo_rank, &sync_packages);

    let mut local_only = Vec::new();
    let mut installed_entries = Vec::with_capacity(installed_versions.len());
    for (name, inst_ver) in installed_versions {
        let is_foreign = foreign.contains(name);
        let matched_repo =
            resolve_installed_repo(name.as_str(), Some(inst_ver.as_str()), is_foreign, &by_name);

        let repo_name = matched_repo.unwrap_or_else(|| {
            local_only.push(Package {
                key: PkgKey::new(BackendId::Arch, "local", PkgScope::System, name.as_str()),
                version: CompactString::new(inst_ver),
                installed_version: Some(CompactString::new(inst_ver)),
                desc: installed_descs.get(name).cloned().unwrap_or_default(),
                installed_size: installed_sizes.get(name).copied(),
                download_size: None,
                installed: true,
                explicit: explicit.contains(name),
                orphan: orphans.contains(name),
                foreign: is_foreign,
                has_update: false,
            });
            "local"
        });

        installed_entries.push(InstalledEntry {
            key: PkgKey::new(BackendId::Arch, repo_name, PkgScope::System, name.as_str()),
            version: CompactString::new(inst_ver),
            explicit: explicit.contains(name),
            orphan: orphans.contains(name),
            foreign: is_foreign,
            installed_size: installed_sizes.get(name).copied(),
        });
    }
    sync_packages.extend(local_only);

    let mut catalog = Catalog {
        distro_id: CompactString::const_new("arch"),
        packages: sync_packages,
        repo_counts: Vec::new(),
    };
    reconcile_installed(&mut catalog, &installed_entries);

    for pkg in &mut catalog.packages {
        if pkg.desc.is_empty()
            && let Some(desc) = installed_descs.get(pkg.key.name.as_str())
        {
            pkg.desc = desc.clone();
        }
        if pkg.installed && updates.contains_key(pkg.key.name.as_str()) {
            pkg.has_update = true;
        }
    }

    catalog.packages
}

/// Parses `pacman -Si` / `pacman -Qi` wrapped key-value blocks into [`PkgDetail`].
#[must_use]
pub fn parse_pacman_info_detail(stdout: &str) -> PkgDetail {
    let mut detail = PkgDetail::default();
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut current_key: Option<String> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            if !fields.is_empty() {
                break;
            }
            continue;
        }
        if !line.starts_with(' ')
            && let Some((key, val)) = line.split_once(':')
        {
            let k = key.trim().to_string();
            fields.insert(k.clone(), val.trim().to_string());
            current_key = Some(k);
        } else if let Some(k) = &current_key
            && let Some(existing) = fields.get_mut(k)
        {
            let cont = line.trim();
            if !cont.is_empty() {
                if !existing.is_empty() {
                    if k == "Optional Deps" {
                        existing.push('\n');
                    } else {
                        existing.push(' ');
                    }
                }
                existing.push_str(cont);
            }
        }
    }

    detail.description = non_empty_field(&fields, "Description");
    detail.maintainer =
        non_empty_field(&fields, "Packager").or_else(|| non_empty_field(&fields, "Maintainer"));
    detail.license = non_empty_field(&fields, "Licenses");
    detail.url = non_empty_field(&fields, "URL");
    detail.architecture = non_empty_field(&fields, "Architecture");
    detail.build_date = non_empty_field(&fields, "Build Date");
    detail.install_date = non_empty_field(&fields, "Install Date");
    detail.install_reason = non_empty_field(&fields, "Install Reason");
    detail.validated_by = non_empty_field(&fields, "Validated By");
    detail.groups = split_pacman_list(fields.get("Groups"));
    detail.provides = split_pacman_list(fields.get("Provides"));
    detail.depends = split_pacman_list(fields.get("Depends On"));
    detail.optional_deps = split_pacman_optional_deps(fields.get("Optional Deps"));
    detail.required_by = split_pacman_list(fields.get("Required By"));
    detail.conflicts = split_pacman_list(fields.get("Conflicts With"));
    detail.replaces = split_pacman_list(fields.get("Replaces"));
    detail.installed_size = fields
        .get("Installed Size")
        .and_then(|s| parse_bytes(s).ok());
    detail.download_size = fields
        .get("Download Size")
        .and_then(|s| parse_bytes(s).ok());

    detail
}

fn non_empty_field(fields: &BTreeMap<String, String>, key: &str) -> Option<CompactString> {
    let val = fields.get(key)?.trim();
    if val.is_empty() || val == "None" {
        None
    } else {
        Some(CompactString::new(val))
    }
}

fn split_pacman_list(val: Option<&String>) -> Vec<CompactString> {
    let Some(s) = val else {
        return Vec::new();
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "None" {
        return Vec::new();
    }
    trimmed.split_whitespace().map(CompactString::new).collect()
}

fn split_pacman_optional_deps(val: Option<&String>) -> Vec<CompactString> {
    let Some(s) = val else {
        return Vec::new();
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "None" {
        return Vec::new();
    }
    // `parse_pacman_info_detail` joins `Optional Deps` continuation lines with `'\n'`.
    trimmed
        .split('\n')
        .map(str::trim)
        .filter(|entry| !entry.is_empty() && *entry != "None")
        .map(CompactString::new)
        .collect()
}

/// Parsed host settings from `pacman-conf` (`B-01`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PacmanConfInfo {
    pub db_path: Option<PathBuf>,
    pub cache_dirs: Vec<PathBuf>,
    pub ignore_pkgs: Vec<String>,
    pub hold_pkgs: Vec<String>,
    pub download_user: Option<String>,
}

impl PacmanConfInfo {
    /// Queries `pacman-conf` for `DBPath`, `CacheDir`, `IgnorePkg`, `HoldPkg`, and `DownloadUser`.
    #[must_use]
    pub fn probe_system() -> Self {
        let Some(bin) = find_in_path("pacman-conf") else {
            return Self::default();
        };
        let query = |key: &str| -> Vec<String> {
            let Ok(out) = std::process::Command::new(&bin)
                .arg(key)
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .output()
            else {
                return Vec::new();
            };
            if !out.status.success() {
                return Vec::new();
            }
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        };
        let db_path = query("DBPath").into_iter().next().map(PathBuf::from);
        let cache_dirs = query("CacheDir").into_iter().map(PathBuf::from).collect();
        let ignore_pkgs = query("IgnorePkg");
        let hold_pkgs = query("HoldPkg");
        let download_user = query("DownloadUser").into_iter().next();
        Self {
            db_path,
            cache_dirs,
            ignore_pkgs,
            hold_pkgs,
            download_user,
        }
    }

    #[must_use]
    pub fn db_lock_path(&self) -> PathBuf {
        self.db_path
            .as_deref()
            .unwrap_or_else(|| Path::new("/var/lib/pacman"))
            .join("db.lck")
    }
}

/// Collects source file stamps for `/var/lib/pacman/sync/*.db`, `/var/lib/pacman/local`,
/// an aggregated fingerprint of `/var/lib/pacman/local/*/desc` (so `pacman -D --asexplicit`
/// / `--asdeps` invalidates the cache without storing 1,500+ entries), and `/etc/pacman.conf`.
#[must_use]
pub fn default_sync_source_stamps(sync_dir: &Path, local_dir: &Path) -> Vec<SourceStamp> {
    let mut stamps = Vec::new();
    if let Ok(entries) = fs::read_dir(sync_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("db")
                && let Some(stamp) = stat_source_stamp(&path)
            {
                stamps.push(stamp);
            }
        }
    }
    if let Some(local_stamp) = stat_source_stamp(local_dir) {
        stamps.push(local_stamp);
    }
    if let Ok(entries) = fs::read_dir(local_dir) {
        let mut count = 0u64;
        let mut max_secs = 0i64;
        let mut max_nanos = 0u32;
        let mut size_mix = 0u64;
        for entry in entries.flatten() {
            let desc = entry.path().join("desc");
            if let Some(s) = stat_source_stamp(&desc) {
                count = count.saturating_add(1);
                if (s.mtime_secs, s.mtime_nanos) > (max_secs, max_nanos) {
                    max_secs = s.mtime_secs;
                    max_nanos = s.mtime_nanos;
                }
                size_mix = size_mix.wrapping_add(s.size_bytes.rotate_left((count % 31) as u32));
            }
        }
        if count > 0 {
            stamps.push(SourceStamp {
                path: format!("{}/__desc_aggregate__", local_dir.display()),
                size_bytes: count,
                mtime_secs: max_secs,
                mtime_nanos: max_nanos,
                inode: size_mix,
            });
        }
    }
    if let Some(conf) = stat_source_stamp(Path::new("/etc/pacman.conf")) {
        stamps.push(conf);
    }
    stamps.sort_by(|a, b| a.path.cmp(&b.path));
    stamps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).expect("write shim script");
        let mut perms = fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
        path
    }

    #[test]
    fn parses_real_recorded_pacman_si_bash_fixture_is_chunk_invariant() {
        use rig_exec::{AvtEmulator, TerminalEmulator};

        let fixture = include_bytes!("../../../tests/fixtures/pacman/info-bash.bytes");
        let mut parsed = Vec::new();
        for chunk_size in [1_usize, 7, 4096, fixture.len()] {
            let mut emu = AvtEmulator::new(120, 80, 500);
            for chunk in fixture.chunks(chunk_size) {
                emu.feed_bytes(chunk);
            }
            let lines = emu.screen_text_lines();
            let start_idx = lines
                .iter()
                .position(|l| l.starts_with("Repository"))
                .expect("Repository line in VT-rendered fixture");
            let rendered = lines[start_idx..].join("\n");
            let detail = parse_pacman_info_detail(&rendered);
            assert_eq!(
                detail.description.as_deref(),
                Some("The GNU Bourne Again shell")
            );
            assert_eq!(detail.license.as_deref(), Some("GPL-3.0-or-later"));
            assert!(detail.depends.iter().any(|d| d == "readline"));
            assert!(detail.depends.iter().any(|d| d == "glibc"));
            assert!(detail.download_size.is_some());
            assert!(detail.installed_size.is_some());
            parsed.push(detail);
        }
        for d in &parsed[1..] {
            assert_eq!(d, &parsed[0], "parsed PkgDetail differed by chunk size");
        }
    }

    #[test]
    fn replays_real_arch_pacman_install_remove_and_failure_fixtures() {
        use rig_exec::{AvtEmulator, TerminalEmulator};

        let cases: &[(&[u8], &str)] = &[
            (
                include_bytes!("../../../tests/fixtures/pacman/install-figlet.bytes"),
                "installing figlet...",
            ),
            (
                include_bytes!("../../../tests/fixtures/pacman/install-already.bytes"),
                "there is nothing to do",
            ),
            (
                include_bytes!("../../../tests/fixtures/pacman/remove-figlet.bytes"),
                "removing figlet...",
            ),
            (
                include_bytes!("../../../tests/fixtures/pacman/fail-not-found.bytes"),
                "error: target not found: definitely-nonexistent-rig-pkg",
            ),
        ];

        for (bytes, expected) in cases {
            let mut screens = Vec::new();
            let mut states = Vec::new();
            for chunk_size in [1_usize, 7, 4096, bytes.len()] {
                let mut emu = AvtEmulator::new(100, 30, 500);
                let mut ext = PacmanProgressExtractor::default();
                let mut state = ProgressState::new(None);
                for chunk in bytes.chunks(chunk_size) {
                    emu.feed_bytes(chunk);
                }
                let lines = emu.screen_text_lines();
                for line in &lines {
                    ext.observe_line(line, &mut state);
                }
                if let Some(total) = state.total_pkgs {
                    assert!(state.finished_pkgs <= total);
                }
                states.push(state);
                screens.push(lines.join("\n"));
            }
            for s in &screens[1..] {
                assert_eq!(s, &screens[0], "pacman VT rendering differed by chunk size");
            }
            for st in &states[1..] {
                assert_eq!(st, &states[0], "pacman progress differed by chunk size");
            }
            assert!(
                screens[0].contains(expected),
                "expected {expected:?} in:\n{}",
                screens[0]
            );
            let final_state = &states[0];
            let phase = |kind| {
                final_state
                    .phases
                    .iter()
                    .find(|p| p.kind == kind)
                    .map(|p| &p.status)
            };
            match *expected {
                "installing figlet..." => {
                    assert_eq!(phase(PhaseKind::Download), Some(&PhaseStatus::Done));
                    assert_eq!(phase(PhaseKind::Verify), Some(&PhaseStatus::Done));
                    assert_eq!(phase(PhaseKind::Install), Some(&PhaseStatus::Done));
                    assert!(matches!(
                        phase(PhaseKind::Hooks),
                        Some(PhaseStatus::Active(ProgressSignal::Indeterminate { .. }))
                    ));
                    let figlet = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "figlet");
                    assert_eq!(final_state.pkgs.get(&figlet), Some(&PkgStep::Done));
                    assert_eq!(final_state.finished_pkgs, 1);
                }
                "removing figlet..." => {
                    assert_eq!(phase(PhaseKind::Download), Some(&PhaseStatus::Pending));
                    assert_eq!(phase(PhaseKind::Install), Some(&PhaseStatus::Done));
                    assert!(matches!(
                        phase(PhaseKind::Hooks),
                        Some(PhaseStatus::Active(ProgressSignal::Indeterminate { .. }))
                    ));
                    let figlet = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "figlet");
                    assert_eq!(final_state.pkgs.get(&figlet), Some(&PkgStep::Done));
                    assert_eq!(final_state.finished_pkgs, 1);
                }
                _ => {
                    assert!(final_state.pkgs.is_empty());
                    assert_eq!(final_state.finished_pkgs, 0);
                    assert!(
                        final_state
                            .phases
                            .iter()
                            .all(|p| matches!(p.status, PhaseStatus::Pending))
                    );
                }
            }
        }
    }

    #[test]
    fn pacman_progress_extractor_stays_monotonic_and_bounded() {
        let mut extractor = PacmanProgressExtractor::default();
        let mut state = ProgressState::new(None);
        extractor.observe_line("", &mut state);
        assert_eq!(state.finished_pkgs, 0);
        assert!(state.total_pkgs.is_none());

        extractor.observe_line(":: Retrieving packages...", &mut state);
        extractor.observe_line("(1/3) installing readline", &mut state);
        assert_eq!(state.total_pkgs, Some(3));
        assert_eq!(state.finished_pkgs, 0);
        // Repeated screen scans must never downgrade Install back to Download!
        extractor.observe_line(":: Retrieving packages...", &mut state);
        assert!(matches!(
            state
                .phases
                .iter()
                .find(|p| p.kind == PhaseKind::Install)
                .map(|p| &p.status),
            Some(PhaseStatus::Active(ProgressSignal::Determinate { .. }))
        ));
        extractor.observe_line("(3/3) installing bash", &mut state);
        assert_eq!(state.finished_pkgs, 2);
        assert!(state.finished_pkgs <= 3);
        let readline = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "readline");
        let bash = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "bash");
        assert_eq!(state.pkgs.get(&readline), Some(&PkgStep::Done));
        assert_eq!(state.pkgs.get(&bash), Some(&PkgStep::Unpacking));
        extractor.observe_line(":: Running post-transaction hooks...", &mut state);
        assert_eq!(state.pkgs.get(&bash), Some(&PkgStep::Done));
        assert_eq!(state.finished_pkgs, 3);

        // Single-package `(1/1)` must finish at 1/1 once hooks begin.
        let mut single_ext = PacmanProgressExtractor::default();
        let mut single_state = ProgressState::new(None);
        single_ext.observe_line("(1/1) installing foo", &mut single_state);
        assert_eq!(single_state.total_pkgs, Some(1));
        assert_eq!(single_state.finished_pkgs, 0);
        single_ext.observe_line(":: Running post-transaction hooks...", &mut single_state);
        assert_eq!(single_state.finished_pkgs, 1);
        let foo = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "foo");
        assert_eq!(single_state.pkgs.get(&foo), Some(&PkgStep::Done));
    }

    #[tokio::test]
    async fn plan_tx_rejects_mixed_requests_and_flags_bash_and_kernel_variants() {
        let dir = TempDir::new().expect("tempdir");
        let pacman_shim = write_executable(
            dir.path(),
            "pacman",
            r#"#!/bin/sh
echo "bash 5.3.0-1 1000"
echo "linux-lts 6.12.0-1 2000"
exit 0
"#,
        );
        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman_shim,
            expac_bin: None,
            checkupdates_bin: None,
            pacman_conf_bin: None,
            sync_dir: dir.path().to_path_buf(),
            local_dir: dir.path().to_path_buf(),
            lock_path: dir.path().join("db.lck"),
            os_release_path: dir.path().join("os-release"),
            extra_protected: vec![],
        });
        let cancel = CancellationToken::new();

        let mixed = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Arch,
                        "extra",
                        PkgScope::System,
                        "figlet",
                    )],
                    remove: vec![PkgKey::new(
                        BackendId::Arch,
                        "local",
                        PkgScope::System,
                        "oldpkg",
                    )],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .expect("mixed plan");
        assert!(!mixed.conflicts.is_empty());

        let rm = backend
            .plan_tx(
                &TxRequest {
                    install: vec![],
                    remove: vec![
                        PkgKey::new(BackendId::Arch, "local", PkgScope::System, "bash"),
                        PkgKey::new(BackendId::Arch, "local", PkgScope::System, "linux-lts"),
                    ],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .expect("remove plan");
        assert!(rm.warnings.iter().any(|w| w.contains("'bash'")));
        assert!(rm.warnings.iter().any(|w| w.contains("'linux-lts'")));
    }

    #[tokio::test]
    async fn query_sync_packages_propagates_cancelled_from_expac() {
        let dir = TempDir::new().expect("tempdir");
        let expac_shim = write_executable(dir.path(), "expac", "#!/bin/sh\nexit 0\n");
        let pacman_shim = write_executable(dir.path(), "pacman", "#!/bin/sh\nexit 0\n");
        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman_shim,
            expac_bin: Some(expac_shim),
            checkupdates_bin: None,
            pacman_conf_bin: None,
            sync_dir: dir.path().to_path_buf(),
            local_dir: dir.path().to_path_buf(),
            lock_path: dir.path().join("db.lck"),
            os_release_path: dir.path().join("os-release"),
            extra_protected: vec![],
        });
        let cancel = CancellationToken::new();
        cancel.cancel();
        let res = backend
            .query_sync_packages(&QueryContext::new(), &cancel)
            .await;
        assert!(matches!(res, Err(BackendError::Cancelled)));
    }

    #[test]
    fn rt21_build_tx_command_never_runs_partial_upgrade_sy_and_passes_color_never() {
        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            ..ArchBackendConfig::probe_system()
        });

        let install_plan = TxPlan {
            to_install: vec![PkgKey::new(
                BackendId::Arch,
                "extra",
                PkgScope::System,
                "ripgrep",
            )],
            ..TxPlan::default()
        };
        let cmd = backend.build_tx_command(
            &install_plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert!(cmd.needs_root);
        assert!(cmd.args.contains(&"-S".to_string()));
        assert!(cmd.args.contains(&"--needed".to_string()));
        assert!(cmd.args.contains(&"--color".to_string()));
        assert!(cmd.args.contains(&"never".to_string()));
        assert!(cmd.args.contains(&"--noconfirm".to_string()));
        assert!(cmd.args.contains(&"extra/ripgrep".to_string()));
        assert!(
            !cmd.args.iter().any(|a| a.starts_with("-Sy")),
            "must never pass -Sy on targeted install: {:?}",
            cmd.args
        );

        let upgrade_plan = TxPlan {
            to_upgrade: vec![PkgKey::new(
                BackendId::Arch,
                "core",
                PkgScope::System,
                "bash",
            )],
            ..TxPlan::default()
        };
        let up_cmd = backend.build_tx_command(
            &upgrade_plan,
            &ExecOpts {
                interactive: true,
                no_color: false,
            },
        );
        assert!(up_cmd.args.contains(&"-Syu".to_string()));
        assert!(!up_cmd.args.contains(&"--noconfirm".to_string()));
    }

    #[tokio::test]
    async fn rt10_rt20_single_invocation_per_query_ignores_sl_installed_tags() {
        let dir = TempDir::new().expect("tempdir");
        let log_file = dir.path().join("invocations.log");

        let pacman_shim = write_executable(
            dir.path(),
            "pacman",
            &format!(
                r#"#!/bin/sh
echo "pacman $*" >> "{log}"
for arg in "$@"; do
  case "$arg" in
    -Sl)
      # Deliberately lie with [installed] on core/acl even though Q says cachyos-core-v3 version matches!
      echo "cachyos-core-v3 acl 2.4.0-1.1"
      echo "core acl 2.4.0-1 [installed: 2.4.0-1.1]"
      echo "extra ripgrep 16.0.0-1 [installed]"
      exit 0
      ;;
    -Q)
      echo "acl 2.4.0-1.1"
      echo "yay-bin 12.4.2-1"
      exit 0
      ;;
    -Qe)
      echo "yay-bin 12.4.2-1"
      exit 0
      ;;
    -Qm)
      echo "yay-bin 12.4.2-1"
      exit 0
      ;;
    -Qtdq)
      exit 1
      ;;
    -Qu)
      echo "acl 2.4.0-1.1 -> 2.4.0-2"
      exit 0
      ;;
  esac
done
exit 1
"#,
                log = log_file.display()
            ),
        );

        let conf_shim = write_executable(
            dir.path(),
            "pacman-conf",
            r#"#!/bin/sh
echo "cachyos-core-v3"
echo "core"
echo "extra"
"#,
        );

        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman_shim,
            expac_bin: None,
            checkupdates_bin: None,
            pacman_conf_bin: Some(conf_shim),
            sync_dir: dir.path().to_path_buf(),
            local_dir: dir.path().to_path_buf(),
            lock_path: dir.path().join("db.lck"),
            os_release_path: dir.path().join("os-release"),
            extra_protected: vec![],
        });

        let ctx = QueryContext::new();
        let cancel = CancellationToken::new();
        // Run twice concurrently with shared QueryContext to verify single-execution deduplication (`RT-20`).
        let (snap1, snap2) = tokio::join!(
            backend.sync_snapshot(&ctx, &cancel),
            backend.sync_snapshot(&ctx, &cancel)
        );
        let snap1 = snap1.expect("snapshot 1");
        assert_eq!(snap1, snap2.expect("snapshot 2"));

        // Verify -Sl ran only once across concurrent sync calls.
        let invocations = fs::read_to_string(&log_file).expect("log");
        let sl_count = invocations.lines().filter(|l| l.contains("-Sl")).count();
        assert_eq!(sl_count, 1, "expected single -Sl run, got:\n{invocations}");

        // Repo separation preserved + [installed] annotation on -Sl ignored (`RT-10`).
        let cachy_acl = snap1
            .packages
            .iter()
            .find(|p| p.key.repo == "cachyos-core-v3" && p.key.name == "acl")
            .expect("cachyos-core-v3/acl");
        let core_acl = snap1
            .packages
            .iter()
            .find(|p| p.key.repo == "core" && p.key.name == "acl")
            .expect("core/acl");
        let ripgrep = snap1
            .packages
            .iter()
            .find(|p| p.key.name == "ripgrep")
            .expect("extra/ripgrep");
        let yay = snap1
            .packages
            .iter()
            .find(|p| p.key.repo == "local" && p.key.name == "yay-bin")
            .expect("local/yay-bin");

        assert!(cachy_acl.installed);
        assert!(cachy_acl.has_update);
        assert!(!core_acl.installed, "core/acl must stay uninstalled");
        assert!(
            !ripgrep.installed,
            "bogus -Sl [installed] annotation on ripgrep must be ignored"
        );
        assert!(yay.foreign && yay.explicit && yay.installed);
    }

    #[test]
    fn pacman_progress_extractor_is_idempotent_across_repeated_vt_rescans() {
        let snapshot = [
            "(1/3) installing a...",
            "(2/3) installing b...",
            "(3/3) installing c...",
        ];
        let mut ext = PacmanProgressExtractor::default();
        let mut state = ProgressState::new(None);
        for _ in 0..4 {
            for line in snapshot {
                ext.observe_line(line, &mut state);
            }
        }
        let a = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "a");
        let b = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "b");
        let c = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, "c");
        assert_eq!(state.pkgs.get(&a), Some(&PkgStep::Done));
        assert_eq!(state.pkgs.get(&b), Some(&PkgStep::Done));
        assert_eq!(
            state.pkgs.get(&c),
            Some(&PkgStep::Unpacking),
            "in-progress package c must not be marked Done on repeated VT rescan"
        );
        assert_eq!(state.finished_pkgs, 2);
        assert_eq!(state.total_pkgs, Some(3));

        ext.observe_line(":: Running post-transaction hooks...", &mut state);
        assert_eq!(state.pkgs.get(&c), Some(&PkgStep::Done));
        assert_eq!(state.finished_pkgs, 3);
    }

    #[tokio::test]
    async fn plan_tx_resolves_canonical_repos_and_passes_needed_and_double_dash() {
        let dir = TempDir::new().expect("tempdir");
        let log_file = dir.path().join("pacman.log");
        let pacman_shim = write_executable(
            dir.path(),
            "pacman",
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{log}"
case "$*" in
  *"-Qu"*)
    echo "bash 5.2-1 -> 5.3-1"
    exit 0
    ;;
  *"-Sl"*)
    echo "core bash 5.3-1"
    echo "extra figlet 2.2.5-1"
    echo "extra libdep 1.0-1"
    exit 0
    ;;
  *"-Q"*)
    echo "bash 5.2-1"
    echo "figlet 2.2.5-1"
    echo "libdep 1.0-1"
    exit 0
    ;;
  *"-Sp"*)
    echo "extra figlet 2.2.5-1 12345"
    exit 0
    ;;
  *"-Rp"*)
    echo "figlet 2.2.5-1 12345"
    echo "libdep 1.0-1 6789"
    exit 0
    ;;
esac
exit 1
"#,
                log = log_file.display()
            ),
        );
        let conf_shim = write_executable(
            dir.path(),
            "pacman-conf",
            "#!/bin/sh\necho core\necho extra\n",
        );
        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman_shim,
            expac_bin: None,
            checkupdates_bin: None,
            pacman_conf_bin: Some(conf_shim),
            sync_dir: dir.path().to_path_buf(),
            local_dir: dir.path().to_path_buf(),
            lock_path: dir.path().join("db.lck"),
            os_release_path: dir.path().join("os-release"),
            extra_protected: vec![],
        });
        let cancel = CancellationToken::new();

        let upg = backend
            .plan_tx(
                &TxRequest {
                    install: vec![],
                    remove: vec![],
                    upgrade: true,
                },
                &cancel,
            )
            .await
            .expect("upgrade plan");
        assert_eq!(upg.to_upgrade.len(), 1);
        assert_eq!(upg.to_upgrade[0].repo, "core");
        assert_eq!(upg.to_upgrade[0].name, "bash");

        let inst = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Arch,
                        "extra",
                        PkgScope::System,
                        "figlet",
                    )],
                    remove: vec![],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .expect("install plan");
        assert_eq!(inst.to_install.len(), 1);
        assert_eq!(inst.to_install[0].repo, "extra");

        let rm = backend
            .plan_tx(
                &TxRequest {
                    install: vec![],
                    remove: vec![PkgKey::new(
                        BackendId::Arch,
                        "extra",
                        PkgScope::System,
                        "figlet",
                    )],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .expect("remove plan");
        assert_eq!(rm.to_remove.len(), 2);
        assert_eq!(rm.to_remove[0].repo, "extra");
        assert_eq!(rm.to_remove[1].repo, "extra");
        assert_eq!(rm.to_remove[1].name, "libdep");

        let log = fs::read_to_string(&log_file).expect("read pacman log");
        assert!(
            log.lines()
                .any(|l| l.contains("-Sp --needed --print-format %r %n %v %s -- extra/figlet")),
            "expected -Sp --needed -- in log:\n{log}"
        );
        assert!(
            log.lines()
                .any(|l| l.contains("-Rp --print-format %n %v %s -- figlet")),
            "expected -Rp -- in log:\n{log}"
        );

        let rm_cmd = backend.build_tx_command(&rm, &ExecOpts::default());
        assert_eq!(
            rm_cmd.args,
            vec!["--noconfirm", "-R", "--", "figlet", "libdep"]
        );
        let inst_cmd = backend.build_tx_command(&inst, &ExecOpts::default());
        assert_eq!(
            inst_cmd.args,
            vec!["--noconfirm", "-S", "--needed", "--", "extra/figlet"]
        );
    }

    #[tokio::test]
    async fn real_cachyos_host_readonly_probe_when_pacman_present() {
        let cfg = ArchBackendConfig::probe_system();
        if !cfg.pacman_bin.is_file() || !cfg.sync_dir.is_dir() {
            return;
        }
        let backend = ArchBackend::new(cfg);
        let cancel = CancellationToken::new();
        let detect = backend.detect(&cancel).await;
        assert!(detect.available);
        assert!(detect.version.is_some());

        let ctx = QueryContext::new();
        let snapshot = backend
            .sync_snapshot(&ctx, &cancel)
            .await
            .expect("real host snapshot");
        assert!(snapshot.packages.len() > 100);
        assert!(
            snapshot
                .packages
                .iter()
                .any(|p| p.key.name == "bash" && p.installed)
        );
        assert!(
            snapshot
                .packages
                .iter()
                .any(|p| p.key.name == "pacman" && p.installed)
        );

        let plan = backend
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Arch,
                        "core",
                        PkgScope::System,
                        "bash",
                    )],
                    remove: vec![],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .expect("dry-run plan_tx");
        assert!(!plan.to_install.is_empty());
        assert!(plan.download_size.is_some());
    }

    #[test]
    fn parses_pacman_si_and_qi_descriptions_and_sizes() {
        let si_sample = "\
Repository      : cachyos-extra-v3
Name            : 6tunnel
Version         : 0.14-1.1
Description     : Tunnels IPv6 connections for IPv4-only
                  applications
Download Size   : 12.47 KiB
Installed Size  : 31.72 KiB

Repository      : extra
Name            : 6tunnel
Version         : 0.14-1
Description     : Tunnels IPv6 connections for IPv4-only applications
Download Size   : 12.15 KiB
Installed Size  : 31.72 KiB
";
        let pkgs = parse_pacman_si_output(si_sample);
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].key.repo.as_str(), "cachyos-extra-v3");
        assert_eq!(pkgs[0].key.name.as_str(), "6tunnel");
        assert_eq!(
            pkgs[0].desc.as_str(),
            "Tunnels IPv6 connections for IPv4-only applications"
        );
        assert!(pkgs[0].download_size.is_some());
        assert!(pkgs[0].installed_size.is_some());
        assert_eq!(pkgs[1].key.repo.as_str(), "extra");
        assert_eq!(pkgs[1].desc, pkgs[0].desc);

        let qi_sample = "\
Name            : my-aur-tool
Version         : 1.0-1
Description     : Local foreign helper
                  utility
Installed Size  : 2.00 MiB
";
        let (sizes, descs) = parse_pacman_qi_metadata(qi_sample);
        assert_eq!(
            sizes.get("my-aur-tool").map(|b| b.as_u64()),
            Some(2 * 1024 * 1024)
        );
        assert_eq!(
            descs.get("my-aur-tool").map(|d| d.as_str()),
            Some("Local foreign helper utility")
        );
    }

    #[tokio::test]
    async fn plan_tx_omits_explicit_targets_when_already_up_to_date() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let pacman = dir.path().join("pacman");
        fs::write(&pacman, "#!/bin/sh\nexit 0\n").expect("write mock pacman");
        let mut perms = fs::metadata(&pacman).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&pacman, perms).expect("chmod");

        let backend = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman,
            ..ArchBackendConfig::default()
        });
        let req = TxRequest {
            install: vec![PkgKey::new(
                BackendId::Arch,
                "cachyos",
                PkgScope::System,
                "zen-browser-bin",
            )],
            ..TxRequest::default()
        };
        let plan = backend
            .plan_tx(&req, &CancellationToken::new())
            .await
            .expect("plan_tx");
        assert!(plan.to_install.is_empty());
        assert!(
            plan.explicit_targets.is_empty(),
            "already-up-to-date targets must not emit a no-op sudo pacman step"
        );
    }

    #[test]
    fn expac_size_parsers_and_delta_math_handle_install_upgrade_shrink_and_unknown() {
        let sync_sizes = parse_expac_repo_sizes(
            "cachyos-extra-v3/figlet 669265\nextra/figlet 656977\ncore/glibc 1200000\nextra/slim 500000\n",
        );
        let inst_sizes = parse_expac_installed_sizes("glibc 1000000\nslim 800000\n");

        assert_eq!(
            sync_sizes.get(&("cachyos-extra-v3".to_string(), "figlet".to_string())),
            Some(&669_265)
        );
        assert_eq!(
            sync_sizes.get(&("extra".to_string(), "figlet".to_string())),
            Some(&656_977)
        );
        assert_eq!(inst_sizes.get("glibc"), Some(&1_000_000));

        // Fresh install (+669265) + dep upgrade (+200000) + shrinking upgrade (-300000).
        let to_install = vec![
            PkgKey::new(
                BackendId::Arch,
                "cachyos-extra-v3",
                PkgScope::System,
                "figlet",
            ),
            PkgKey::new(BackendId::Arch, "core", PkgScope::System, "glibc"),
        ];
        let to_upgrade = vec![
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "slim"),
            // Missing installed size on upgrade must be skipped rather than inflating delta.
            PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "figlet"),
        ];
        assert_eq!(
            compute_arch_size_delta(&to_install, &to_upgrade, &sync_sizes, &inst_sizes),
            Some(669_265 + 200_000 - 300_000)
        );

        // No matching sizes returns None (honest unknown).
        let unknown = vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "ghost",
        )];
        assert_eq!(
            compute_arch_size_delta(&unknown, &[], &sync_sizes, &inst_sizes),
            None
        );
    }

    #[tokio::test]
    async fn plan_tx_populates_installed_size_delta_with_expac_fallback_and_remove() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let write_script = |dir: &std::path::Path, name: &str, body: &str| {
            let path = dir.join(name);
            let mut f = std::fs::File::create(&path).expect("create script");
            f.write_all(body.as_bytes()).expect("write script");
            f.sync_all().expect("sync script");
            drop(f);
            let mut perms = std::fs::metadata(&path).expect("stat").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).expect("chmod");
            path
        };

        let dir = TempDir::new().expect("tempdir");
        let pacman = write_script(
            dir.path(),
            "pacman",
            r#"#!/bin/sh
case "$*" in
  *"-Sp"*)
    printf "cachyos-extra-v3 figlet 2.2.5-6.1 110850\ncore glibc 2.42-1 10000\n"
    exit 0
    ;;
  *"-Rp"*)
    printf "paru 2.2.1-1 8168390\n"
    exit 0
    ;;
  *"-Si"*)
    printf "Repository      : cachyos-extra-v3\nName            : figlet\nVersion         : 2.2.5-6.1\nDescription     : Banner tool\nDownload Size   : 108.25 KiB\nInstalled Size  : 653.58 KiB\n\nRepository      : core\nName            : glibc\nVersion         : 2.42-1\nDescription     : C library\nDownload Size   : 10.00 KiB\nInstalled Size  : 1.50 MiB\n"
    exit 0
    ;;
  *"-Qi"*)
    printf "error: package 'figlet' was not found\n" >&2
    printf "Name            : glibc\nVersion         : 2.41-1\nInstalled Size  : 1.00 MiB\n"
    exit 1
    ;;
esac
exit 1
"#,
        );
        let expac = write_script(
            dir.path(),
            "expac",
            r#"#!/bin/sh
if [ "$1" = "-S" ]; then
  printf "cachyos-extra-v3/figlet 669265\ncore/glibc 1200000\n"
  exit 0
fi
if [ "$1" = "-Q" ]; then
  printf "glibc 1000000\n"
  exit 0
fi
exit 1
"#,
        );
        let broken_expac = write_script(dir.path(), "expac-broken", "#!/bin/sh\nexit 1\n");

        // 1. Install with expac: exact bytes (+669265 + (1200000 - 1000000) = +869265).
        let with_expac = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman.clone(),
            expac_bin: Some(expac),
            ..ArchBackendConfig::default()
        });
        let install_req = TxRequest {
            install: vec![PkgKey::new(
                BackendId::Arch,
                "cachyos-extra-v3",
                PkgScope::System,
                "figlet",
            )],
            ..TxRequest::default()
        };
        let p_expac = with_expac
            .plan_tx(&install_req, &CancellationToken::new())
            .await
            .expect("plan with expac");
        assert_eq!(p_expac.download_size, Some(ByteSize(120_850)));
        assert_eq!(p_expac.installed_size_delta, Some(869_265));

        // 2. Broken expac falls back cleanly to pacman -Si + mixed exit-1 -Qi.
        let with_fallback = ArchBackend::new(ArchBackendConfig {
            pacman_bin: pacman.clone(),
            expac_bin: Some(broken_expac),
            ..ArchBackendConfig::default()
        });
        let p_fb = with_fallback
            .plan_tx(&install_req, &CancellationToken::new())
            .await
            .expect("plan with pacman fallback");
        assert_eq!(p_fb.download_size, Some(ByteSize(120_850)));
        let expected_fb = parse_bytes("653.58 KiB").unwrap().0 as i64
            + parse_bytes("1.50 MiB").unwrap().0 as i64
            - parse_bytes("1.00 MiB").unwrap().0 as i64;
        assert_eq!(p_fb.installed_size_delta, Some(expected_fb));

        // 3. Removal uses -Rp %s directly (negative bytes).
        let rm_req = TxRequest {
            remove: vec![PkgKey::new(
                BackendId::Arch,
                "cachyos",
                PkgScope::System,
                "paru",
            )],
            ..TxRequest::default()
        };
        let p_rm = with_expac
            .plan_tx(&rm_req, &CancellationToken::new())
            .await
            .expect("remove plan");
        assert_eq!(p_rm.installed_size_delta, Some(-8_168_390));
    }
}
