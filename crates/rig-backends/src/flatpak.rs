use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::identity::ArchivedPkgScope;
use rig_core::{
    BackendId, ByteSize, Catalog, LockStatus, Package, PkgDetail, PkgKey, PkgScope, ProgressState,
    parse_bytes,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext, TxPlan, TxRequest,
};
use crate::cache::{
    CachedCatalog, SourceStamp, with_validated_archive_allow_stale, write_catalog_atomic,
};
use crate::util::{find_in_path, run_capture_scrubbed, stat_source_stamp};

/// On-disk validated `rkyv` cache file for the lazy full Flatpak app catalog.
pub const FLATPAK_CATALOG_CACHE_FILE: &str = "flatpak-catalog.rkyv";
/// Freshness window before refreshing Flatpak remote app metadata (24 hours).
pub const FLATPAK_CACHE_FRESH_SECS: i64 = 24 * 60 * 60;

/// Real observed phase update while loading the full Flatpak catalog (`no-fake-data`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatpakCatalogProgress {
    pub phase: String,
}

/// Outcome of lazy Flatpak catalog loading with honest stale-cache fallback details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatpakCatalogLoadResult {
    pub packages: Vec<Package>,
    pub from_stale_cache: bool,
    pub offline_reason: Option<String>,
}

fn unix_now_secs_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Configuration for [`FlatpakBackend`].
#[derive(Debug, Clone)]
pub struct FlatpakBackendConfig {
    pub flatpak_bin: PathBuf,
}

impl FlatpakBackendConfig {
    /// Probes `$PATH` for `flatpak`. Never installs missing tooling.
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        Some(Self {
            flatpak_bin: find_in_path("flatpak")?,
        })
    }
}

/// Optional Flatpak backend supporting `--user` and `--system` scopes (`BackendId::Flatpak`).
#[derive(Debug, Clone)]
pub struct FlatpakBackend {
    cfg: FlatpakBackendConfig,
}

impl FlatpakBackend {
    #[must_use]
    pub fn new(cfg: FlatpakBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        FlatpakBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn binary_path(&self) -> &Path {
        &self.cfg.flatpak_bin
    }

    #[must_use]
    pub fn source_stamps(&self) -> Vec<SourceStamp> {
        default_flatpak_source_stamps()
    }

    /// Queries configured Flatpak remotes on demand using tab-separated columns.
    pub async fn search_flatpak(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Package>, BackendError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let args = vec![
            "search".to_owned(),
            "--columns=name,description,application,version,branch,remotes".to_owned(),
            "--".to_owned(),
            trimmed.to_owned(),
        ];
        let out = run_capture_scrubbed(&self.cfg.flatpak_bin, &args, &[0], cancel).await?;
        Ok(parse_flatpak_search_output(&out.stdout))
    }

    /// Lists configured remotes as `(remote_name, scope)` pairs.
    pub async fn list_remotes(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, PkgScope)>, BackendError> {
        let args = vec!["remotes".to_owned(), "--columns=name,options".to_owned()];
        let out = run_capture_scrubbed(&self.cfg.flatpak_bin, &args, &[0], cancel).await?;
        Ok(parse_flatpak_remotes_output(&out.stdout))
    }

    /// Resolves `(remote, scope)` for a target `app_id` by checking configured remotes.
    async fn resolve_remote_info(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<Option<(String, PkgScope, PkgDetail)>, BackendError> {
        let remotes = self.list_remotes(cancel).await.unwrap_or_default();
        let preferred_remote = (!key.repo.is_empty() && !key.repo.eq_ignore_ascii_case("flatpak"))
            .then_some(key.repo.as_str());

        let mut candidates: Vec<(String, PkgScope)> = Vec::new();
        if let Some(pref) = preferred_remote {
            for (name, scope) in &remotes {
                if name == pref {
                    candidates.push((name.clone(), *scope));
                }
            }
            sort_remote_candidates(&mut candidates, key.scope);
            if candidates.is_empty() {
                candidates.push((pref.to_owned(), key.scope));
            }
        } else {
            // Honor the requested/configured scope (`key.scope`, from `flatpak_default_scope`),
            // falling back to the other scope when the app exists only there.
            candidates = remotes;
            sort_remote_candidates(&mut candidates, key.scope);
        }

        for (remote, scope) in candidates {
            let scope_flag = flatpak_scope_flag(scope);
            let args = vec![
                "remote-info".to_owned(),
                scope_flag.to_owned(),
                "--".to_owned(),
                remote.clone(),
                key.name.to_string(),
            ];
            match run_capture_scrubbed(&self.cfg.flatpak_bin, &args, &[0], cancel).await {
                Ok(out) => {
                    return Ok(Some((
                        remote,
                        scope,
                        parse_flatpak_remote_info_detail(&out.stdout),
                    )));
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                Err(_) => continue,
            }
        }
        Ok(None)
    }

    #[must_use]
    pub fn build_update_command(&self, opts: &ExecOpts) -> CommandSpec {
        let mut args = vec!["update".to_owned()];
        if !opts.interactive {
            args.push("-y".to_owned());
            args.push("--noninteractive".to_owned());
        }
        CommandSpec {
            program: self.cfg.flatpak_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            // Desktop polkit handles `--system`; `--user` requires no root.
            needs_root: false,
        }
    }
}

#[async_trait]
impl Backend for FlatpakBackend {
    fn id(&self) -> BackendId {
        BackendId::Flatpak
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: false,
            supports_aur: false,
            supports_dry_run_solver: false,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_owned()];
        match run_capture_scrubbed(&self.cfg.flatpak_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Flatpak,
                available: true,
                version: out
                    .stdout
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(ToOwned::to_owned),
            },
            Err(_) => BackendDetection {
                id: BackendId::Flatpak,
                available: false,
                version: None,
            },
        }
    }

    async fn sync_snapshot(
        &self,
        _ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError> {
        let args = vec![
            "list".to_owned(),
            "--columns=application,name,version,origin,installation,description".to_owned(),
        ];
        let out = run_capture_scrubbed(&self.cfg.flatpak_bin, &args, &[0], cancel).await?;
        Ok(BackendSnapshot {
            id: BackendId::Flatpak,
            packages: parse_flatpak_list_output(&out.stdout),
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let info_args = vec![
            "info".to_owned(),
            flatpak_scope_flag(key.scope).to_owned(),
            "--".to_owned(),
            key.name.to_string(),
        ];
        match run_capture_scrubbed(&self.cfg.flatpak_bin, &info_args, &[0], cancel).await {
            Ok(out) => return Ok(parse_flatpak_remote_info_detail(&out.stdout)),
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) => {}
        }
        if let Some((_remote, _scope, detail)) = self.resolve_remote_info(key, cancel).await? {
            return Ok(detail);
        }
        Err(BackendError::Command(format!(
            "Flatpak app '{}' not found in configured remotes",
            key.name
        )))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        let mut plan = TxPlan::default();
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            plan.conflicts.push(
                "Install/upgrade and remove cannot be combined in one Flatpak transaction; run them separately.".to_owned(),
            );
            return Ok(plan);
        }

        let mut total_dl: u64 = 0;
        let mut saw_dl = false;
        let mut total_inst: i64 = 0;
        let mut saw_inst = false;

        for key in &req.install {
            match self.resolve_remote_info(key, cancel).await? {
                Some((remote, scope, detail)) => {
                    let resolved =
                        PkgKey::new(BackendId::Flatpak, remote, scope, key.name.as_str());
                    plan.explicit_targets.push(resolved.clone());
                    plan.to_install.push(resolved);
                    if let Some(dl) = detail.download_size {
                        total_dl = total_dl.saturating_add(dl.as_u64());
                        saw_dl = true;
                    }
                    if let Some(inst) = detail.installed_size
                        && let Ok(v) = i64::try_from(inst.as_u64())
                    {
                        total_inst = total_inst.saturating_add(v);
                        saw_inst = true;
                    }
                }
                None => {
                    plan.conflicts.push(format!(
                        "Flatpak app '{}' was not found in configured remotes.",
                        key.name
                    ));
                }
            }
        }
        if saw_dl {
            plan.download_size = Some(ByteSize(total_dl));
        }
        if saw_inst {
            plan.installed_size_delta = Some(total_inst);
        }
        if req.upgrade {
            plan.warnings
                .push("Flatpak will update installed apps and runtimes.".to_owned());
        }
        if !req.remove.is_empty() {
            plan.to_remove.extend(req.remove.iter().cloned());
        }
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        let install_targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };

        if !plan.to_upgrade.is_empty() && install_targets.is_empty() && plan.to_remove.is_empty() {
            return self.build_update_command(opts);
        } else if let Some(first) = install_targets.first() {
            args.push("install".to_owned());
            if !opts.interactive {
                args.push("-y".to_owned());
                args.push("--noninteractive".to_owned());
            }
            args.push(flatpak_scope_flag(first.scope).to_owned());
            args.push("--".to_owned());
            if !first.repo.is_empty() && !first.repo.eq_ignore_ascii_case("flatpak") {
                args.push(first.repo.to_string());
            }
            for key in install_targets {
                args.push(key.name.to_string());
            }
        } else if let Some(first) = plan.to_remove.first() {
            args.push("uninstall".to_owned());
            if !opts.interactive {
                args.push("-y".to_owned());
                args.push("--noninteractive".to_owned());
            }
            args.push(flatpak_scope_flag(first.scope).to_owned());
            args.push("--".to_owned());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        } else {
            return self.build_update_command(opts);
        }

        CommandSpec {
            program: self.cfg.flatpak_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            // Desktop polkit handles `--system`; `--user` requires no root.
            needs_root: false,
        }
    }

    fn build_tx_commands(&self, plan: &TxPlan, opts: &ExecOpts) -> Vec<CommandSpec> {
        let install_targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };
        let mut cmds = Vec::new();
        // Split by (scope, remote) so each `flatpak install` invocation passes one remote cleanly.
        if !install_targets.is_empty() {
            let mut groups: Vec<(PkgScope, CompactString, Vec<PkgKey>)> = Vec::new();
            for key in install_targets {
                if let Some(g) = groups
                    .iter_mut()
                    .find(|(s, r, _)| *s == key.scope && *r == key.repo)
                {
                    g.2.push(key.clone());
                } else {
                    groups.push((key.scope, key.repo.clone(), vec![key.clone()]));
                }
            }
            for (_scope, _remote, keys) in groups {
                let sub = TxPlan {
                    explicit_targets: keys.clone(),
                    to_install: keys,
                    ..TxPlan::default()
                };
                cmds.push(self.build_tx_command(&sub, opts));
            }
        } else if !plan.to_remove.is_empty() {
            let mut groups: Vec<(PkgScope, Vec<PkgKey>)> = Vec::new();
            for key in &plan.to_remove {
                if let Some(g) = groups.iter_mut().find(|(s, _)| *s == key.scope) {
                    g.1.push(key.clone());
                } else {
                    groups.push((key.scope, vec![key.clone()]));
                }
            }
            for (_scope, keys) in groups {
                let sub = TxPlan {
                    to_remove: keys,
                    ..TxPlan::default()
                };
                cmds.push(self.build_tx_command(&sub, opts));
            }
        } else {
            cmds.push(self.build_update_command(opts));
        }
        cmds
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(FlatpakProgressExtractor)
    }

    fn check_locks(&self) -> LockStatus {
        // OSTree/Flatpak handles internal repo locking safely; never report fake lock state.
        LockStatus::Unlocked
    }

    fn protected_packages(&self, _installed: &[Package]) -> BTreeSet<PkgKey> {
        BTreeSet::new()
    }
}

/// Honest indeterminate progress extractor for `flatpak` CLI (`no-fake-data`).
#[derive(Debug, Default)]
pub struct FlatpakProgressExtractor;

impl ProgressExtractor for FlatpakProgressExtractor {
    fn observe_line(&mut self, _line: &str, _state: &mut ProgressState) {}
}

fn sort_remote_candidates(candidates: &mut [(String, PkgScope)], preferred_scope: PkgScope) {
    candidates.sort_by_key(|(name, scope)| (usize::from(*scope != preferred_scope), name.clone()));
}

fn flatpak_scope_flag(scope: PkgScope) -> &'static str {
    match scope {
        PkgScope::User => "--user",
        PkgScope::System => "--system",
    }
}

fn format_flatpak_display_desc(name: &str, desc: &str) -> CompactString {
    if desc.is_empty() {
        CompactString::new(name)
    } else if name.is_empty() {
        CompactString::new(desc)
    } else {
        CompactString::new(format!("{name} - {desc}"))
    }
}

/// Parses `flatpak list --columns=application,name,version,origin,installation,description`.
#[must_use]
pub fn parse_flatpak_list_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(app_id) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = cols.next().map(str::trim).unwrap_or("");
        let version = cols.next().map(str::trim).unwrap_or("");
        let origin = cols.next().map(str::trim).filter(|s| !s.is_empty());
        let installation = cols.next().map(str::trim).unwrap_or("system");
        let desc = cols.next().map(str::trim).unwrap_or("");
        let scope = if installation.eq_ignore_ascii_case("user") {
            PkgScope::User
        } else {
            PkgScope::System
        };
        let repo = origin.unwrap_or("flatpak");
        let display_desc = format_flatpak_display_desc(name, desc);
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Flatpak, repo, scope, app_id),
            version: CompactString::new(version),
            installed_version: Some(CompactString::new(version)),
            desc: display_desc,
            installed_size: None,
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    pkgs
}

/// Parses `flatpak search --columns=name,description,application,version,branch,remotes`.
#[must_use]
pub fn parse_flatpak_search_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.eq_ignore_ascii_case("No matches found") {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let name = cols[0].trim();
        let desc = cols[1].trim();
        let app_id = cols[2].trim();
        if app_id.is_empty() {
            continue;
        }
        let version = cols.get(3).map(|s| s.trim()).unwrap_or("");
        let branch = cols.get(4).map(|s| s.trim()).unwrap_or("");
        let remote = cols
            .get(5)
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("flatpak");
        let ver_display = if version.is_empty() { branch } else { version };
        let display_desc = format_flatpak_display_desc(name, desc);
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Flatpak, remote, PkgScope::System, app_id),
            version: CompactString::new(ver_display),
            installed_version: None,
            desc: display_desc,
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

/// Parses `flatpak remote-ls --app --columns=application,name,version,description,origin`
/// while preserving canonical `(BackendId::Flatpak, remote, scope, app_id)` identity and
/// formatting `desc` as `"{name} - {description}"` (matching `list` and `search`).
#[must_use]
pub fn parse_flatpak_remote_ls_output(stdout: &str, scope: PkgScope) -> Vec<Package> {
    let mut pkgs = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(app_id) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = cols.next().map(str::trim).unwrap_or("");
        let version = cols.next().map(str::trim).unwrap_or("");
        let desc = cols.next().map(str::trim).unwrap_or("");
        let origin = cols
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("flatpak");
        let display_desc = format_flatpak_display_desc(name, desc);
        pkgs.push(Package {
            key: PkgKey::new(BackendId::Flatpak, origin, scope, app_id),
            version: CompactString::new(version),
            installed_version: None,
            desc: display_desc,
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

/// Maps Flatpak / OSTree / GLib remote errors to honest, actionable user messages.
#[must_use]
pub fn classify_flatpak_error(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("could not resolve host")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("network is unreachable")
        || lower.contains("failed to connect")
        || lower.contains("no route to host")
        || lower.contains("could not connect")
        || lower.contains("cannot resolve hostname")
    {
        return "No internet connection — could not reach Flatpak remote (press r to retry)"
            .to_owned();
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return "Connection timed out contacting Flatpak remote — press r to retry".to_owned();
    }
    if lower.contains("connection reset")
        || lower.contains("transfer interrupted")
        || lower.contains("server returned nothing")
        || lower.contains("unexpected eof")
        || lower.contains("early eof")
        || lower.contains("connection closed")
    {
        return "Connection lost while fetching Flatpak catalog — press r to retry".to_owned();
    }
    if lower.contains("no remotes") {
        return "No Flatpak remotes configured — add a remote (e.g. flathub) and press r to retry"
            .to_owned();
    }
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("Hint:"));
    match detail {
        Some(d) => format!("Failed to fetch Flatpak catalog: {d}"),
        None => "Failed to fetch Flatpak catalog — press r to retry".to_owned(),
    }
}

fn read_flatpak_cache(cache_path: &Path) -> Option<(Vec<Package>, i64)> {
    with_validated_archive_allow_stale(cache_path, |archived| {
        let saved_at = archived
            .stamps
            .first()
            .map_or(0, |s| s.mtime_secs.to_native());
        let mut pkgs = Vec::with_capacity(archived.catalog.packages.len());
        for p in archived.catalog.packages.iter() {
            let scope = match p.key.scope {
                ArchivedPkgScope::User => PkgScope::User,
                ArchivedPkgScope::System => PkgScope::System,
            };
            pkgs.push(Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    p.key.repo.as_str(),
                    scope,
                    p.key.name.as_str(),
                ),
                version: CompactString::new(p.version.as_str()),
                installed_version: None,
                desc: CompactString::new(p.desc.as_str()),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            });
        }
        (pkgs, saved_at)
    })
}

fn save_flatpak_cache_atomic(
    cache_path: &Path,
    packages: &[Package],
    saved_at_secs: i64,
) -> Result<(), String> {
    let cached = CachedCatalog {
        stamps: vec![SourceStamp {
            path: "flatpak:remote-ls".to_owned(),
            size_bytes: packages.len() as u64,
            mtime_secs: saved_at_secs,
            mtime_nanos: 0,
            inode: 0,
        }],
        catalog: Catalog {
            distro_id: CompactString::const_new("flatpak"),
            packages: packages.to_vec(),
            repo_counts: Vec::new(),
        },
    };
    write_catalog_atomic(cache_path, &cached)
        .map_err(|err| format!("Failed saving Flatpak catalog cache: {err}"))
}

async fn query_flatpak_scope_remote_ls(
    flatpak_bin: &Path,
    scope: PkgScope,
    cached_only: bool,
    cancel: &CancellationToken,
) -> Result<Vec<Package>, BackendError> {
    let mut args = vec![
        "remote-ls".to_owned(),
        flatpak_scope_flag(scope).to_owned(),
        "--app".to_owned(),
    ];
    if cached_only {
        args.push("--cached".to_owned());
    }
    args.push("--columns=application,name,version,description,origin".to_owned());
    let out = run_capture_scrubbed(flatpak_bin, &args, &[0], cancel).await?;
    Ok(parse_flatpak_remote_ls_output(&out.stdout, scope))
}

/// Lazily loads the full Flatpak application catalog from a CRC32+`bytecheck`-validated on-disk
/// `rkyv` cache, querying `flatpak remote-ls --system` and `--user` separately to preserve
/// canonical scope identity. Falls back honestly to prior cache or `--cached` summaries when
/// offline or if the connection drops midway.
pub async fn load_flatpak_catalog_cached<F>(
    flatpak_bin: &Path,
    cache_dir: &Path,
    force_refresh: bool,
    cancel: &CancellationToken,
    on_progress: F,
) -> Result<FlatpakCatalogLoadResult, String>
where
    F: FnMut(FlatpakCatalogProgress) + Send,
{
    load_flatpak_catalog_cached_with_ttl(
        flatpak_bin,
        cache_dir,
        force_refresh,
        FLATPAK_CACHE_FRESH_SECS,
        cancel,
        on_progress,
    )
    .await
}

/// Same as [`load_flatpak_catalog_cached`] but with a caller-configured cache freshness window
/// in seconds (`max_age_secs`).
pub async fn load_flatpak_catalog_cached_with_ttl<F>(
    flatpak_bin: &Path,
    cache_dir: &Path,
    force_refresh: bool,
    max_age_secs: i64,
    cancel: &CancellationToken,
    mut on_progress: F,
) -> Result<FlatpakCatalogLoadResult, String>
where
    F: FnMut(FlatpakCatalogProgress) + Send,
{
    let cache_path = cache_dir.join(FLATPAK_CATALOG_CACHE_FILE);

    on_progress(FlatpakCatalogProgress {
        phase: "Checking Flatpak catalog cache...".to_owned(),
    });

    let cached = {
        let p = cache_path.clone();
        tokio::task::spawn_blocking(move || read_flatpak_cache(&p))
            .await
            .ok()
            .flatten()
    };

    let now = unix_now_secs_i64();
    if !force_refresh
        && let Some((pkgs, saved_at)) = &cached
        && *saved_at > 0
        && now.saturating_sub(*saved_at) < max_age_secs.max(0)
    {
        return Ok(FlatpakCatalogLoadResult {
            packages: pkgs.clone(),
            from_stale_cache: false,
            offline_reason: None,
        });
    }

    let fallback_or_err = |reason: String| -> Result<FlatpakCatalogLoadResult, String> {
        if let Some((pkgs, _)) = cached.clone() {
            Ok(FlatpakCatalogLoadResult {
                packages: pkgs,
                from_stale_cache: true,
                offline_reason: Some(reason),
            })
        } else {
            Err(reason)
        }
    };

    let remotes_args = vec!["remotes".to_owned(), "--columns=name,options".to_owned()];
    let remotes_out = match run_capture_scrubbed(flatpak_bin, &remotes_args, &[0], cancel).await {
        Ok(out) => out,
        Err(BackendError::Cancelled) => return Err("Flatpak catalog load cancelled".to_owned()),
        Err(err) => return fallback_or_err(classify_flatpak_error(&err.to_string())),
    };
    let remotes = parse_flatpak_remotes_output(&remotes_out.stdout);
    let has_system = remotes.iter().any(|(_, s)| *s == PkgScope::System);
    let has_user = remotes.iter().any(|(_, s)| *s == PkgScope::User);
    if !has_system && !has_user {
        return fallback_or_err(
            "No Flatpak remotes configured — add a remote (e.g. flathub) and press r to retry"
                .to_owned(),
        );
    }

    let mut active_scopes = Vec::new();
    if has_system {
        active_scopes.push(PkgScope::System);
    }
    if has_user {
        active_scopes.push(PkgScope::User);
    }

    let mut collected = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_unique = |pkgs: Vec<Package>| {
        for pkg in pkgs {
            if seen.insert(pkg.key.clone()) {
                collected.push(pkg);
            }
        }
    };

    let mut used_cached_fallback = false;
    let mut offline_reason: Option<String> = None;

    for scope in active_scopes {
        let scope_label = match scope {
            PkgScope::System => "system",
            PkgScope::User => "user",
        };
        if !force_refresh {
            on_progress(FlatpakCatalogProgress {
                phase: format!("Loading cached Flatpak {scope_label} apps..."),
            });
            match query_flatpak_scope_remote_ls(flatpak_bin, scope, true, cancel).await {
                Ok(pkgs) if !pkgs.is_empty() => {
                    push_unique(pkgs);
                    continue;
                }
                Err(BackendError::Cancelled) => {
                    return Err("Flatpak catalog load cancelled".to_owned());
                }
                Ok(_) | Err(_) => {}
            }
        }

        on_progress(FlatpakCatalogProgress {
            phase: format!("Fetching Flatpak {scope_label} apps from remotes..."),
        });
        match query_flatpak_scope_remote_ls(flatpak_bin, scope, false, cancel).await {
            Ok(pkgs) => push_unique(pkgs),
            Err(BackendError::Cancelled) => {
                return Err("Flatpak catalog load cancelled".to_owned());
            }
            Err(err) => {
                let reason = classify_flatpak_error(&err.to_string());
                if cached.is_some() {
                    return fallback_or_err(reason);
                }
                // Try Flatpak's own local OSTree summary cache once before failing.
                if let Ok(pkgs) =
                    query_flatpak_scope_remote_ls(flatpak_bin, scope, true, cancel).await
                    && !pkgs.is_empty()
                {
                    used_cached_fallback = true;
                    offline_reason.get_or_insert(reason);
                    push_unique(pkgs);
                } else if offline_reason.is_none() {
                    offline_reason = Some(reason);
                }
            }
        }
    }

    if collected.is_empty() {
        return fallback_or_err(
            offline_reason.unwrap_or_else(|| {
                "No Flatpak applications found in configured remotes".to_owned()
            }),
        );
    }

    collected.sort_unstable_by(|a, b| {
        a.key
            .name
            .as_bytes()
            .iter()
            .map(u8::to_ascii_lowercase)
            .cmp(b.key.name.as_bytes().iter().map(u8::to_ascii_lowercase))
            .then_with(|| a.key.name.cmp(&b.key.name))
            .then_with(|| a.key.repo.cmp(&b.key.repo))
            .then_with(|| a.key.cmp(&b.key))
    });

    if !used_cached_fallback {
        let save_path = cache_path.clone();
        let save_pkgs = collected.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = save_flatpak_cache_atomic(&save_path, &save_pkgs, now);
        })
        .await;
    }

    Ok(FlatpakCatalogLoadResult {
        packages: collected,
        from_stale_cache: used_cached_fallback || offline_reason.is_some(),
        offline_reason,
    })
}

/// Parses `flatpak remotes --columns=name,options`.
#[must_use]
pub fn parse_flatpak_remotes_output(stdout: &str) -> Vec<(String, PkgScope)> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let opts = parts.next().unwrap_or("");
        let scope = if opts.split(',').any(|o| o.eq_ignore_ascii_case("user")) {
            PkgScope::User
        } else {
            PkgScope::System
        };
        out.push((name.to_owned(), scope));
    }
    out
}

/// Parses `flatpak info` / `flatpak remote-info` key/value metadata.
/// Normalizes `\u{a0}` non-breaking spaces emitted by Flatpak size lines (e.g. `132.7\u{a0}MB`).
#[must_use]
pub fn parse_flatpak_remote_info_detail(stdout: &str) -> PkgDetail {
    let mut detail = PkgDetail::default();
    for raw in stdout.lines() {
        let line = raw.trim();
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().replace('\u{a0}', " ");
        if val.is_empty() {
            continue;
        }
        match key {
            "Arch" => detail.architecture = Some(CompactString::new(val)),
            "License" => detail.license = Some(CompactString::new(val)),
            "Download Size" => detail.download_size = parse_bytes(&val).ok(),
            "Installed Size" => detail.installed_size = parse_bytes(&val).ok(),
            "Runtime" => detail.depends.push(CompactString::new(val)),
            "Date" => detail.build_date = Some(CompactString::new(val)),
            "Branch" => detail
                .groups
                .push(CompactString::new(format!("branch:{val}"))),
            _ => {}
        }
    }
    detail
}

/// Stats system and user Flatpak OSTree repositories for cache invalidation when present.
#[must_use]
pub fn default_flatpak_source_stamps() -> Vec<SourceStamp> {
    let mut stamps = Vec::new();
    let sys = PathBuf::from("/var/lib/flatpak/repo");
    if let Some(s) = stat_source_stamp(&sys) {
        stamps.push(s);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user = PathBuf::from(home).join(".local/share/flatpak/repo");
        if let Some(s) = stat_source_stamp(&user) {
            stamps.push(s);
        }
    }
    stamps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_flatpak_1_18_6_list_search_remotes_and_info() {
        let list_out = "\
com.github.tchx84.Flatseal\tFlatseal\t2.4.1\tflathub\tuser\tManage Flatpak permissions
com.github.wwmm.easyeffects\tEasy Effects\t8.3.3\tflathub\tsystem\tSimple audio effects
";
        let installed = parse_flatpak_list_output(list_out);
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].key.backend, BackendId::Flatpak);
        assert_eq!(installed[0].key.scope, PkgScope::User);
        assert_eq!(installed[0].key.repo, "flathub");
        assert_eq!(installed[0].key.name, "com.github.tchx84.Flatseal");
        assert_eq!(installed[1].key.scope, PkgScope::System);

        let search_out = "\
Firefox\tFast, Private & Safe Web Browser\torg.mozilla.firefox\t162.0.1\tstable\tflathub
Nvidia VAAPI driver\tVA-API implementation that uses NVDEC as a backend\torg.freedesktop.Platform.VAAPI.nvidia\t\t26.08\tflathub
No matches found
";
        let found = parse_flatpak_search_output(search_out);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].key.name, "org.mozilla.firefox");
        assert_eq!(found[0].version, "162.0.1");
        assert_eq!(found[1].version, "26.08");
        assert!(parse_flatpak_search_output("No matches found\n").is_empty());

        let remotes =
            parse_flatpak_remotes_output("flathub\tsystem\nladybird\tsystem\nflathub\tuser\n");
        assert_eq!(
            remotes,
            vec![
                ("flathub".to_owned(), PkgScope::System),
                ("ladybird".to_owned(), PkgScope::System),
                ("flathub".to_owned(), PkgScope::User),
            ]
        );

        let info_out = "\
Firefox - Fast, Private & Safe Web Browser

            ID: org.mozilla.firefox
          Arch: x86_64
        Branch: stable
       License: MPL-2.0
 Download Size: 132.7\u{a0}MB
Installed Size: 352.2\u{a0}MB
       Runtime: org.freedesktop.Platform/x86_64/25.08
          Date: 2026-12-15 14:03:53 +0000
";
        let detail = parse_flatpak_remote_info_detail(info_out);
        assert_eq!(detail.architecture.as_deref(), Some("x86_64"));
        assert_eq!(detail.license.as_deref(), Some("MPL-2.0"));
        assert_eq!(detail.download_size, parse_bytes("132.7 MB").ok());
        assert_eq!(detail.installed_size, parse_bytes("352.2 MB").ok());
        assert_eq!(
            detail.depends,
            vec!["org.freedesktop.Platform/x86_64/25.08"]
        );
    }

    #[test]
    fn sort_remote_candidates_honors_preferred_scope_first() {
        let mut cands = vec![
            ("flathub".to_owned(), PkgScope::System),
            ("ladybird".to_owned(), PkgScope::System),
            ("flathub".to_owned(), PkgScope::User),
        ];
        sort_remote_candidates(&mut cands, PkgScope::User);
        assert_eq!(cands[0], ("flathub".to_owned(), PkgScope::User));
        assert_eq!(cands[1], ("flathub".to_owned(), PkgScope::System));

        sort_remote_candidates(&mut cands, PkgScope::System);
        assert_eq!(cands[0], ("flathub".to_owned(), PkgScope::System));
        assert_eq!(cands[1], ("ladybird".to_owned(), PkgScope::System));
        assert_eq!(cands[2], ("flathub".to_owned(), PkgScope::User));
    }

    #[test]
    fn flatpak_build_tx_command_uses_scope_remote_and_double_dash_unprivileged() {
        let backend = FlatpakBackend::new(FlatpakBackendConfig {
            flatpak_bin: PathBuf::from("/usr/bin/flatpak"),
        });
        let inst = backend.build_tx_command(
            &TxPlan {
                explicit_targets: vec![PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "com.github.tchx84.Flatseal",
                )],
                ..TxPlan::default()
            },
            &ExecOpts {
                interactive: false,
                no_color: false,
            },
        );
        assert!(!inst.needs_root);
        assert_eq!(
            inst.args,
            vec![
                "install",
                "-y",
                "--noninteractive",
                "--user",
                "--",
                "flathub",
                "com.github.tchx84.Flatseal",
            ]
        );
    }

    #[test]
    fn parses_real_flatpak_remote_ls_preserving_scope_and_classifies_errors() {
        let sample = "\
org.ladybird.Ladybird\tLadybird\t2026.51.1\tTruly independent web browser\tladybird
ai.jan.Jan\tJan\t0.8.8\tPrivate offline AI assistant\tflathub
org.no.desc\tNoDesc\t1.0\t\tflathub
org.no.name\t\t1.0\t\tflathub
";
        let sys = parse_flatpak_remote_ls_output(sample, PkgScope::System);
        let usr = parse_flatpak_remote_ls_output(sample, PkgScope::User);
        assert_eq!(sys.len(), 4);
        assert_eq!(sys[0].key.backend, BackendId::Flatpak);
        assert_eq!(sys[0].key.repo.as_str(), "ladybird");
        assert_eq!(sys[0].key.scope, PkgScope::System);
        assert_eq!(sys[0].key.name.as_str(), "org.ladybird.Ladybird");
        assert_eq!(sys[0].version.as_str(), "2026.51.1");
        assert_eq!(
            sys[0].desc.as_str(),
            "Ladybird - Truly independent web browser"
        );
        assert!(!sys[0].installed);
        assert_eq!(usr[1].key.scope, PkgScope::User);
        assert_ne!(sys[1].key, usr[1].key);
        assert_eq!(sys[2].desc.as_str(), "NoDesc");
        assert!(sys[3].desc.is_empty());

        assert!(
            classify_flatpak_error("error: Unable to load summary: Could not resolve host")
                .contains("No internet")
        );
        assert!(classify_flatpak_error("error: Connection timed out").contains("timed out"));
        assert!(
            classify_flatpak_error("error: Connection reset by peer").contains("Connection lost")
        );
        assert!(classify_flatpak_error("error: No remotes").contains("No Flatpak remotes"));
    }

    #[tokio::test]
    async fn load_flatpak_catalog_cached_uses_cache_and_falls_back_when_offline() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let cache_dir = dir.path().join("cache");
        let fake_fp = dir.path().join("flatpak");
        fs::write(
            &fake_fp,
            r#"#!/bin/sh
if [ "$1" = "remotes" ]; then
  printf "flathub\tsystem\nflathub\tuser\n"
  exit 0
fi
if [ "$1" = "remote-ls" ] && [ "$2" = "--system" ]; then
  printf "org.app.One\tOne\t1.0\tSystem App\tflathub\n"
  exit 0
fi
if [ "$1" = "remote-ls" ] && [ "$2" = "--user" ]; then
  printf "org.app.One\tOne\t1.0\tUser App\tflathub\n"
  printf "org.app.Two\tTwo\t2.0\tSecond App\tflathub\n"
  exit 0
fi
exit 1
"#,
        )
        .unwrap();
        let mut p = fs::metadata(&fake_fp).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(&fake_fp, p).unwrap();

        let loaded = load_flatpak_catalog_cached(
            &fake_fp,
            &cache_dir,
            false,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("initial load");
        assert!(!loaded.from_stale_cache);
        assert_eq!(loaded.packages.len(), 3);
        assert!(cache_dir.join(FLATPAK_CATALOG_CACHE_FILE).is_file());

        // Rewrite shim to simulate offline network failure during forced refresh.
        let offline_fp = dir.path().join("flatpak-offline");
        fs::write(
            &offline_fp,
            "#!/bin/sh\nif [ \"$1\" = \"remotes\" ]; then\n  printf \"flathub\\tsystem\\n\"\n  exit 0\nfi\necho 'error: Could not resolve host: dl.flathub.org' >&2\nexit 1\n",
        )
        .unwrap();
        let mut p2 = fs::metadata(&offline_fp).unwrap().permissions();
        p2.set_mode(0o755);
        fs::set_permissions(&offline_fp, p2).unwrap();

        let fallback = load_flatpak_catalog_cached(
            &offline_fp,
            &cache_dir,
            true,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .expect("offline fallback to cached catalog");
        assert!(fallback.from_stale_cache);
        assert_eq!(fallback.packages.len(), 3);
        assert!(
            fallback
                .offline_reason
                .as_deref()
                .is_some_and(|r| r.contains("No internet"))
        );
    }

    #[test]
    fn malformed_flatpak_outputs_never_panic() {
        assert_eq!(
            parse_flatpak_remotes_output("\t\nonlyone\n"),
            vec![("onlyone".to_owned(), PkgScope::System)]
        );
        assert!(parse_flatpak_list_output("\n\tname\tver\n").is_empty());
        let list_fallback = parse_flatpak_list_output("org.example.App\n");
        assert_eq!(list_fallback.len(), 1);
        assert_eq!(list_fallback[0].key.repo.as_str(), "flatpak");
        assert_eq!(list_fallback[0].key.scope, PkgScope::System);

        assert!(parse_flatpak_remote_ls_output("\n\tname\tver\n", PkgScope::User).is_empty());
        let ls_fallback = parse_flatpak_remote_ls_output("org.example.App\n", PkgScope::User);
        assert_eq!(ls_fallback.len(), 1);
        assert_eq!(ls_fallback[0].key.repo.as_str(), "flatpak");
        assert_eq!(ls_fallback[0].key.scope, PkgScope::User);

        let detail = parse_flatpak_remote_info_detail("No colon lines\nInstalled: not-a-size\n");
        assert!(detail.installed_size.is_none());
    }

    proptest::proptest! {
        #[test]
        fn prop_flatpak_parsers_never_panic(s in ".{0,256}") {
            let _ = parse_flatpak_remotes_output(&s);
            let _ = parse_flatpak_list_output(&s);
            let _ = parse_flatpak_remote_ls_output(&s, PkgScope::System);
            let _ = parse_flatpak_search_output(&s);
            let _ = classify_flatpak_error(&s);
        }
    }
}
