use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    BackendId, ByteSize, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey, PkgScope,
    ProgressSignal, ProgressState, ValidationStatus, parse_bytes,
};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext, TxPlan, TxRequest,
};
use crate::util::{find_in_path, run_capture_scrubbed};

// UNVERIFIED: awaiting live snapd PTY capture (snap is not installed on host or containers).

/// Core runtime snaps protected from accidental removal without typing `CONFIRM`.
const PROTECTED_SNAP_NAMES: &[&str] = &[
    "snapd", "core", "core18", "core20", "core22", "core24", "bare",
];

/// Returns `true` for essential base/runtime snaps requiring exact `CONFIRM` before removal.
#[must_use]
pub fn is_protected_snap_package(name: &str) -> bool {
    PROTECTED_SNAP_NAMES.contains(&name)
}

fn validate_snap_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Configuration for [`SnapBackend`].
#[derive(Debug, Clone)]
pub struct SnapBackendConfig {
    pub snap_bin: PathBuf,
}

impl SnapBackendConfig {
    /// Probes `$PATH` for `snap`. Never installs `snapd`.
    #[must_use]
    pub fn probe_system() -> Option<Self> {
        Some(Self {
            snap_bin: find_in_path("snap")?,
        })
    }
}

/// Optional Snap backend (`BackendId::Snap`) wrapping the `snap` CLI.
/// Note: `snap` is independent from `apt` — `apt` only manages `.deb` packages (and occasional
/// transitional stubs), while `snap` manages squashfs snaps, channels, revisions, and confinement.
#[derive(Debug, Clone)]
pub struct SnapBackend {
    cfg: SnapBackendConfig,
    /// Tracks snaps explicitly confirmed as requiring `--classic` during `plan_tx`/`inspect`.
    classic_snaps: Arc<Mutex<BTreeSet<String>>>,
}

impl SnapBackend {
    #[must_use]
    pub fn new(cfg: SnapBackendConfig) -> Self {
        Self {
            cfg,
            classic_snaps: Arc::new(Mutex::new(BTreeSet::new())),
        }
    }

    #[must_use]
    pub fn probe_system() -> Option<Self> {
        SnapBackendConfig::probe_system().map(Self::new)
    }

    #[must_use]
    pub fn binary_path(&self) -> &Path {
        &self.cfg.snap_bin
    }

    fn record_confinement(&self, name: &str, confinement: Option<&str>) {
        if let Ok(mut guard) = self.classic_snaps.lock() {
            if confinement.is_some_and(|c| c.eq_ignore_ascii_case("classic")) {
                guard.insert(name.to_owned());
            } else {
                guard.remove(name);
            }
        }
    }

    fn is_known_classic(&self, name: &str) -> bool {
        self.classic_snaps
            .lock()
            .ok()
            .is_some_and(|g| g.contains(name))
    }

    /// Browses featured Snap Store packages (`snap find` with no query).
    /// Note: `snapd` deliberately does not return an unfiltered full store index;
    /// running `snap find` without arguments returns the Snap Store's curated featured list.
    pub async fn browse_featured_snaps(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<Package>, BackendError> {
        let args = vec!["find".to_owned()];
        let out = run_capture_scrubbed(&self.cfg.snap_bin, &args, &[0], cancel).await?;
        Ok(parse_snap_find_output(&out.stdout))
    }

    /// Queries the Snap Store on demand (`snap find <query>`).
    pub async fn search_snap(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Package>, BackendError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        if trimmed.starts_with('-') {
            return Err(BackendError::Command(format!(
                "invalid snap search query '{trimmed}'"
            )));
        }
        let args = vec!["find".to_owned(), "--".to_owned(), trimmed.to_owned()];
        let out = run_capture_scrubbed(&self.cfg.snap_bin, &args, &[0], cancel).await?;
        Ok(parse_snap_find_output(&out.stdout))
    }

    /// Lists snaps with available updates (`snap refresh --list`).
    pub async fn list_updates(
        &self,
        cancel: &CancellationToken,
    ) -> Result<BTreeMap<String, String>, BackendError> {
        let args = vec!["refresh".to_owned(), "--list".to_owned()];
        let out = run_capture_scrubbed(&self.cfg.snap_bin, &args, &[0], cancel).await?;
        Ok(parse_snap_refresh_list_output(&out.stdout))
    }

    /// Runs `snap info <name>` and returns parsed metadata including confinement.
    pub async fn inspect_parsed(
        &self,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<SnapInfoParsed, BackendError> {
        let clean = name.strip_prefix("snap/").unwrap_or(name);
        if !validate_snap_name(clean) {
            return Err(BackendError::Command(format!(
                "invalid snap name '{clean}'"
            )));
        }
        let args = vec!["info".to_owned(), "--".to_owned(), clean.to_owned()];
        let out = run_capture_scrubbed(&self.cfg.snap_bin, &args, &[0], cancel).await?;
        let parsed = parse_snap_info(&out.stdout);
        self.record_confinement(clean, parsed.confinement.as_deref());
        Ok(parsed)
    }

    #[must_use]
    pub fn build_update_command(&self) -> CommandSpec {
        CommandSpec {
            program: self.cfg.snap_bin.to_string_lossy().into_owned(),
            args: vec!["refresh".to_owned()],
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            // Headless/SSH systems require root or polkit auth to mutate snaps.
            needs_root: true,
        }
    }
}

#[async_trait]
impl Backend for SnapBackend {
    fn id(&self) -> BackendId {
        BackendId::Snap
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
        match run_capture_scrubbed(&self.cfg.snap_bin, &args, &[0], cancel).await {
            Ok(out) => {
                let ver = out
                    .stdout
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("snap "))
                    .map(|v| format!("snap {}", v.trim()))
                    .or_else(|| {
                        out.stdout
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .map(ToOwned::to_owned)
                    });
                BackendDetection {
                    id: BackendId::Snap,
                    available: true,
                    version: ver,
                }
            }
            Err(_) => BackendDetection {
                id: BackendId::Snap,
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
        let list_args = vec!["list".to_owned()];
        let list_fut = run_capture_scrubbed(&self.cfg.snap_bin, &list_args, &[0], cancel);
        let upd_fut = self.list_updates(cancel);
        let (list_res, upd_res) = tokio::join!(list_fut, upd_fut);
        let list_out = list_res?;
        let mut packages = parse_snap_list_output(&list_out.stdout);
        // Treat update-check failure (e.g. offline) gracefully without discarding installed snaps.
        if let Ok(updates) = upd_res {
            for pkg in &mut packages {
                if let Some(new_ver) = updates.get(pkg.key.name.as_str()) {
                    pkg.has_update = true;
                    if pkg.installed_version.is_none() {
                        pkg.installed_version = Some(pkg.version.clone());
                    }
                    pkg.version = CompactString::new(new_ver);
                }
            }
        }
        Ok(BackendSnapshot {
            id: BackendId::Snap,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let parsed = self.inspect_parsed(key.name.as_str(), cancel).await?;
        Ok(parsed.detail)
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        let mut plan = TxPlan::default();
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            plan.conflicts.push(
                "Install/upgrade and remove cannot be combined in one Snap transaction; run them separately.".to_owned(),
            );
            return Ok(plan);
        }

        let mut total_dl: u64 = 0;
        let mut saw_dl = false;
        for key in &req.install {
            let name = key.name.strip_prefix("snap/").unwrap_or(key.name.as_str());
            if !validate_snap_name(name) {
                plan.conflicts
                    .push(format!("Invalid snap package name '{name}'."));
                continue;
            }
            match self.inspect_parsed(name, cancel).await {
                Ok(info) => {
                    let resolved = PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name);
                    plan.explicit_targets.push(resolved.clone());
                    plan.to_install.push(resolved);
                    if let Some(conf) = info.confinement.as_deref()
                        && conf.eq_ignore_ascii_case("classic")
                    {
                        plan.warnings.push(format!(
                            "'{name}' requires classic confinement (--classic): it is NOT sandboxed and gets full system access."
                        ));
                    } else if let Some(conf) = info.confinement.as_deref()
                        && conf.eq_ignore_ascii_case("devmode")
                    {
                        plan.warnings.push(format!(
                            "'{name}' declares devmode confinement (not strictly sandboxed)."
                        ));
                    }
                    if let Some(dl) = info.detail.download_size {
                        total_dl = total_dl.saturating_add(dl.as_u64());
                        saw_dl = true;
                    }
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                Err(err) => {
                    plan.conflicts
                        .push(format!("Snap '{name}' could not be inspected: {err}"));
                }
            }
        }
        if saw_dl {
            plan.download_size = Some(ByteSize(total_dl));
        }

        if req.upgrade {
            match self.list_updates(cancel).await {
                Ok(updates) => {
                    for name in updates.into_keys() {
                        plan.to_upgrade.push(PkgKey::new(
                            BackendId::Snap,
                            "snap",
                            PkgScope::System,
                            name,
                        ));
                    }
                }
                Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                Err(err) => {
                    plan.warnings
                        .push(format!("Could not preview snap updates: {err}"));
                }
            }
        }

        for key in &req.remove {
            let name = key.name.strip_prefix("snap/").unwrap_or(key.name.as_str());
            if !validate_snap_name(name) {
                plan.conflicts
                    .push(format!("Invalid snap package name '{name}'."));
                continue;
            }
            plan.to_remove
                .push(PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name));
        }
        Ok(plan)
    }

    fn build_tx_command(&self, plan: &TxPlan, _opts: &ExecOpts) -> CommandSpec {
        let install_targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };

        let mut args = Vec::new();
        if !plan.to_upgrade.is_empty() && install_targets.is_empty() && plan.to_remove.is_empty() {
            return self.build_update_command();
        } else if let Some(first) = install_targets.first() {
            args.push("install".to_owned());
            if self.is_known_classic(first.name.as_str()) {
                args.push("--classic".to_owned());
            }
            args.push("--".to_owned());
            args.push(first.name.to_string());
        } else if !plan.to_remove.is_empty() {
            args.push("remove".to_owned());
            args.push("--".to_owned());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        } else {
            return self.build_update_command();
        }

        CommandSpec {
            program: self.cfg.snap_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_owned(), "C".to_owned()),
                ("LANG".to_owned(), "C".to_owned()),
            ],
            needs_root: true,
        }
    }

    fn build_tx_commands(&self, plan: &TxPlan, opts: &ExecOpts) -> Vec<CommandSpec> {
        let install_targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };
        if install_targets.len() > 1 {
            // `snap install --classic` accepts one snap per invocation when classic differs per snap.
            return install_targets
                .iter()
                .map(|k| {
                    let sub = TxPlan {
                        explicit_targets: vec![k.clone()],
                        to_install: vec![k.clone()],
                        ..TxPlan::default()
                    };
                    self.build_tx_command(&sub, opts)
                })
                .collect();
        }
        vec![self.build_tx_command(plan, opts)]
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(SnapProgressExtractor)
    }

    fn check_locks(&self) -> LockStatus {
        // `snapd` serializes transactions via its daemon change queue rather than a file lock.
        LockStatus::Unlocked
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        installed
            .iter()
            .filter(|p| p.installed && is_protected_snap_package(p.key.name.as_str()))
            .map(|p| p.key.clone())
            .collect()
    }

    fn validate_config(&self) -> ValidationStatus {
        if self.cfg.snap_bin.is_file() {
            ValidationStatus::Unverified {
                reason: CompactString::const_new(
                    "snap binary present; live snapd transactions unverified on this host",
                ),
            }
        } else {
            ValidationStatus::Unverified {
                reason: CompactString::const_new("snap binary not found"),
            }
        }
    }
}

/// Parsed `snap info <name>` metadata including confinement for safe `--classic` handling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapInfoParsed {
    pub detail: PkgDetail,
    pub confinement: Option<String>,
    pub tracking: Option<String>,
    pub installed_version: Option<String>,
}

/// Parses `snap list` stdout into installed [`Package`] entries.
#[must_use]
pub fn parse_snap_list_output(raw: &str) -> Vec<Package> {
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else {
        return Vec::new();
    };
    if header.contains("No snaps are installed") || !header.starts_with("Name") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in lines {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 2 {
            continue;
        }
        let name = cols[0];
        let version = cols[1];
        if !validate_snap_name(name) {
            continue;
        }
        out.push(Package {
            key: PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name),
            version: CompactString::new(version),
            installed_version: Some(CompactString::new(version)),
            desc: CompactString::default(),
            installed_size: None,
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    out
}

/// Parses `snap refresh --list` stdout (supporting both 5- and 6-column headers) into `name -> version`.
#[must_use]
pub fn parse_snap_refresh_list_output(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else {
        return out;
    };
    if header.contains("All snaps up to date") || !header.starts_with("Name") {
        return out;
    }
    let headers: Vec<&str> = header.split_whitespace().collect();
    let ver_idx = headers.iter().position(|&h| h == "Version").unwrap_or(1);
    for line in lines {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if let (Some(&name), Some(&ver)) = (cols.first(), cols.get(ver_idx))
            && validate_snap_name(name)
        {
            out.insert(name.to_owned(), ver.to_owned());
        }
    }
    out
}

/// Parses `snap find [query]` stdout into available [`Package`] entries.
/// Skips preamble lines (e.g. `"No search term specified. Here are some interesting snaps:"`
/// emitted by bare `snap find`).
#[must_use]
pub fn parse_snap_find_output(raw: &str) -> Vec<Package> {
    let mut out = Vec::new();
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.find(|l| {
        let trimmed = l.trim_start();
        trimmed.starts_with("No matching snaps") || trimmed.starts_with("Name")
    }) else {
        return out;
    };
    if header.trim_start().contains("No matching snaps") {
        return out;
    }
    // Use header column offset for `Summary` because summaries contain arbitrary spaces.
    let summary_col = header.find("Summary");
    for line in lines {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 2 {
            continue;
        }
        let name = cols[0];
        if !validate_snap_name(name) {
            continue;
        }
        let version = cols[1];
        let desc = if let Some(start) = summary_col
            && line.len() > start
        {
            line[start..].trim()
        } else if cols.len() > 4 {
            cols[4]
        } else {
            ""
        };
        out.push(Package {
            key: PkgKey::new(BackendId::Snap, "snap", PkgScope::System, name),
            version: CompactString::new(version),
            installed_version: None,
            desc: CompactString::new(desc),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    out
}

fn parse_channel_size(rest: &str) -> Option<ByteSize> {
    for tok in rest.split_whitespace() {
        if tok.starts_with('(') || tok == "-" || tok == "classic" || tok == "devmode" {
            continue;
        }
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit())
            && let Ok(sz) = parse_bytes(tok)
        {
            return Some(sz);
        }
    }
    None
}

/// Parses `snap info <name>` stdout into [`SnapInfoParsed`].
#[must_use]
pub fn parse_snap_info(raw: &str) -> SnapInfoParsed {
    let mut detail = PkgDetail::default();
    let mut summary: Option<String> = None;
    let mut desc_lines: Vec<String> = Vec::new();
    let mut in_desc = false;
    let mut in_channels = false;
    let mut confinement: Option<String> = None;
    let mut tracking: Option<String> = None;
    let mut installed_ver: Option<String> = None;
    let mut channel_sizes: Vec<(String, ByteSize)> = Vec::new();

    for line in raw.lines() {
        if in_desc {
            if line.starts_with("  ") || line.is_empty() {
                desc_lines.push(
                    line.strip_prefix("  ")
                        .unwrap_or(line)
                        .trim_end()
                        .to_owned(),
                );
                continue;
            }
            in_desc = false;
        }
        if in_channels {
            if line.starts_with("  ") {
                if let Some((chan, rest)) = line.trim().split_once(':')
                    && let Some(sz) = parse_channel_size(rest)
                {
                    channel_sizes.push((chan.trim().to_owned(), sz));
                }
                continue;
            }
            in_channels = false;
        }

        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "summary" if !val.is_empty() => summary = Some(val.to_owned()),
            "publisher" if !val.is_empty() => detail.maintainer = Some(CompactString::new(val)),
            "store-url" if !val.is_empty() => detail.url = Some(CompactString::new(val)),
            "license" if !val.is_empty() && val != "unset" => {
                detail.license = Some(CompactString::new(val));
            }
            "confinement" if !val.is_empty() => confinement = Some(val.to_owned()),
            "tracking" if !val.is_empty() => tracking = Some(val.to_owned()),
            "description" => {
                if val == "|" || val.is_empty() {
                    in_desc = true;
                } else {
                    desc_lines.push(val.to_owned());
                }
            }
            "channels" => in_channels = true,
            "installed" if !val.is_empty() => {
                let mut parts = val.split_whitespace();
                if let Some(ver) = parts.next() {
                    installed_ver = Some(ver.to_owned());
                }
                if let Some(sz) = parse_channel_size(val) {
                    detail.installed_size = Some(sz);
                }
            }
            _ => {}
        }
    }

    let desc_joined = desc_lines.join("\n").trim().to_owned();
    if !desc_joined.is_empty() {
        detail.description = Some(CompactString::new(desc_joined));
    } else if let Some(s) = summary {
        detail.description = Some(CompactString::new(s));
    }

    // Prefer tracked channel size, falling back to `latest/stable` or first reported channel size.
    if let Some(ref tr) = tracking
        && let Some((_, sz)) = channel_sizes.iter().find(|(c, _)| c == tr)
    {
        detail.download_size = Some(*sz);
    } else if let Some((_, sz)) = channel_sizes.iter().find(|(c, _)| c == "latest/stable") {
        detail.download_size = Some(*sz);
    } else if let Some((_, sz)) = channel_sizes.first() {
        detail.download_size = Some(*sz);
    }

    let mut reason_parts = Vec::new();
    if let Some(ref conf) = confinement {
        reason_parts.push(format!("confinement: {conf}"));
    }
    if let Some(ref tr) = tracking {
        reason_parts.push(format!("tracking: {tr}"));
    }
    if !reason_parts.is_empty() {
        detail.install_reason = Some(CompactString::new(reason_parts.join(", ")));
    }

    SnapInfoParsed {
        detail,
        confinement,
        tracking,
        installed_version: installed_ver,
    }
}

/// Honest indeterminate progress extractor for `snap` CLI output (`no-fake-data`).
#[derive(Debug, Default)]
pub struct SnapProgressExtractor;

impl ProgressExtractor for SnapProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        // UNVERIFIED: awaiting live snapd PTY capture.
        if trimmed.contains("Download snap") || trimmed.contains("Fetch and check assertions") {
            if let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Download)
                && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
            {
                step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                    label: CompactString::const_new("Downloading snap"),
                });
            }
        } else if (trimmed.contains("Mount snap")
            || trimmed.contains("Setup snap")
            || trimmed.contains("Run install hook")
            || trimmed.contains("Remove snap"))
            && let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Install)
            && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
        {
            step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                label: CompactString::const_new("Applying snap change"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_snap_list_find_refresh_and_info() {
        let list_raw = "\
Name             Version          Rev   Tracking         Publisher   Notes
core20           20240419         2318  latest/stable    canonical*  base
nvim             0.9.5            555   latest/edge      canonical*  classic
";
        let listed = parse_snap_list_output(list_raw);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].key.backend, BackendId::Snap);
        assert_eq!(listed[0].key.repo.as_str(), "snap");
        assert_eq!(listed[0].key.name.as_str(), "core20");
        assert!(listed[0].installed);
        assert_eq!(listed[1].key.name.as_str(), "nvim");
        assert_eq!(listed[1].version.as_str(), "0.9.5");
        assert!(parse_snap_list_output("No snaps are installed yet.\n").is_empty());

        let find_raw = "\
Name     Version  Publisher      Notes  Summary
nvim     0.9.5    canonical*     -      Vim-fork focused on extensibility
hx       23.11    helix-editor   -      A post-modern modal text editor
";
        let found = parse_snap_find_output(find_raw);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].key.name.as_str(), "nvim");
        assert_eq!(found[0].desc.as_str(), "Vim-fork focused on extensibility");
        assert!(!found[0].installed);
        assert_eq!(found[1].desc.as_str(), "A post-modern modal text editor");
        assert!(parse_snap_find_output("No matching snaps for \"zzz\"\n").is_empty());

        let featured_raw = "\
No search term specified. Here are some interesting snaps:
Name     Version  Publisher      Notes  Summary
vlc      3.0.20   videolan*      -      The ultimate media player
";
        let featured = parse_snap_find_output(featured_raw);
        assert_eq!(featured.len(), 1);
        assert_eq!(featured[0].key.name.as_str(), "vlc");
        assert_eq!(featured[0].desc.as_str(), "The ultimate media player");

        let refresh_5 = "\
Name       Version    Rev   Publisher    Notes
nvim       0.10.0     612   canonical*   classic
";
        let upd5 = parse_snap_refresh_list_output(refresh_5);
        assert_eq!(upd5.get("nvim").map(String::as_str), Some("0.10.0"));

        let refresh_6 = "\
Name       Version    Rev   Size    Publisher    Notes
nvim       0.10.1     615   33MB    canonical*   classic
";
        let upd6 = parse_snap_refresh_list_output(refresh_6);
        assert_eq!(upd6.get("nvim").map(String::as_str), Some("0.10.1"));
        assert!(parse_snap_refresh_list_output("All snaps up to date.\n").is_empty());

        let info_raw = "\
name:      nvim
summary:   Vim-fork focused on extensibility
publisher: Canonical*
store-url: https://snapcraft.io/nvim
license:   Apache-2.0
description: |
  Neovim is a project that seeks to aggressively refactor Vim.
  Line two here.
confinement: classic
tracking:    latest/stable
channels:
  latest/stable:    0.9.5    (555) 32MB classic
  latest/candidate: 0.10.0   (591) 34MB classic
installed:          0.9.5    (555) 32MB classic
";
        let info = parse_snap_info(info_raw);
        assert_eq!(info.confinement.as_deref(), Some("classic"));
        assert_eq!(info.tracking.as_deref(), Some("latest/stable"));
        assert_eq!(info.installed_version.as_deref(), Some("0.9.5"));
        assert_eq!(
            info.detail.url.as_deref(),
            Some("https://snapcraft.io/nvim")
        );
        assert_eq!(info.detail.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(
            info.detail.description.as_deref(),
            Some("Neovim is a project that seeks to aggressively refactor Vim.\nLine two here.")
        );
        assert_eq!(info.detail.download_size, Some(ByteSize(32_000_000)));
        assert_eq!(info.detail.installed_size, Some(ByteSize(32_000_000)));
        assert!(
            info.detail
                .install_reason
                .as_deref()
                .is_some_and(|r| r.contains("classic") && r.contains("latest/stable"))
        );
    }

    #[test]
    fn classic_flag_only_emitted_when_recorded_and_multi_install_splits() {
        let snap = SnapBackend::new(SnapBackendConfig {
            snap_bin: PathBuf::from("/usr/bin/snap"),
        });
        snap.record_confinement("code", Some("classic"));
        snap.record_confinement("hello", Some("strict"));
        let plan = TxPlan {
            explicit_targets: vec![
                PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "code"),
                PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "hello"),
            ],
            to_install: vec![
                PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "code"),
                PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "hello"),
            ],
            ..TxPlan::default()
        };
        let cmds = snap.build_tx_commands(
            &plan,
            &ExecOpts {
                interactive: false,
                no_color: false,
            },
        );
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].needs_root);
        assert_eq!(cmds[0].args, vec!["install", "--classic", "--", "code"]);
        assert!(cmds[1].needs_root);
        assert_eq!(cmds[1].args, vec!["install", "--", "hello"]);
    }

    #[test]
    fn snap_progress_extractor_stays_indeterminate_with_no_fake_percent() {
        let mut ext = SnapProgressExtractor;
        let mut st = ProgressState::new(None);
        ext.observe_line(
            "Download snap \"hello\" (42) from channel \"stable\"",
            &mut st,
        );
        assert!(matches!(
            st.phases
                .iter()
                .find(|p| p.kind == PhaseKind::Download)
                .map(|p| &p.status),
            Some(PhaseStatus::Active(ProgressSignal::Indeterminate { .. }))
        ));
        assert!(st.total_pkgs.is_none());
        assert_eq!(st.finished_pkgs, 0);
        assert!(st.pkgs.is_empty());
    }

    #[tokio::test]
    async fn snap_backend_exercises_detect_sync_inspect_plan_and_protected() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let script = tmp.path().join("snap");
        fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  --version|version)
    echo "snap    2.63"
    echo "snapd   2.63"
    ;;
  list)
    echo "Name      Version   Rev  Tracking       Publisher   Notes"
    echo "core22    20240101  100  latest/stable  canonical** base"
    echo "hello     2.10      42   latest/stable  canonical** -"
    ;;
  refresh)
    if [ "$2" = "--list" ]; then
      echo "Name   Version  Rev  Size   Publisher    Notes"
      echo "hello  2.11     43   120kB  canonical**  -"
    fi
    ;;
  info)
    echo "name:      hello"
    echo "summary:   GNU Hello"
    echo "confinement: strict"
    echo "tracking:  latest/stable"
    echo "installed: 2.10 (42) 120kB -"
    ;;
  *)
    exit 1
    ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let snap = SnapBackend::new(SnapBackendConfig { snap_bin: script });
        let cancel = CancellationToken::new();
        let ctx = QueryContext::new();

        assert_eq!(snap.id(), BackendId::Snap);
        assert!(matches!(snap.check_locks(), LockStatus::Unlocked));
        let det = snap.detect(&cancel).await;
        assert!(det.available);

        let snapshot = snap.sync_snapshot(&ctx, &cancel).await.unwrap();
        assert_eq!(snapshot.id, BackendId::Snap);
        assert!(
            snapshot
                .packages
                .iter()
                .any(|p| p.key.name == "hello" && p.has_update)
        );
        assert!(
            snapshot
                .packages
                .iter()
                .any(|p| p.key.name == "core22" && p.installed)
        );

        let protected = snap.protected_packages(&snapshot.packages);
        assert!(protected.iter().any(|k| k.name == "core22"));

        let hello = PkgKey::new(BackendId::Snap, "snap", PkgScope::System, "hello");
        let detail = snap.inspect(&hello, &cancel).await.unwrap();
        assert_eq!(detail.description.as_deref(), Some("GNU Hello"));

        // Invalid snap names rejected; valid install/remove/upgrade plans built cleanly.
        let bad_plan = snap
            .plan_tx(
                &TxRequest {
                    install: vec![PkgKey::new(
                        BackendId::Snap,
                        "snap",
                        PkgScope::System,
                        "-bad",
                    )],
                    remove: vec![PkgKey::new(
                        BackendId::Snap,
                        "snap",
                        PkgScope::System,
                        "BAD!",
                    )],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!bad_plan.conflicts.is_empty());

        let inst_plan = snap
            .plan_tx(
                &TxRequest {
                    install: vec![hello.clone()],
                    remove: Vec::new(),
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(inst_plan.to_install.len(), 1);
        assert_eq!(
            snap.build_tx_command(&inst_plan, &ExecOpts::default()).args,
            vec!["install", "--", "hello"]
        );

        let rm_plan = snap
            .plan_tx(
                &TxRequest {
                    install: Vec::new(),
                    remove: vec![hello],
                    upgrade: false,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(
            snap.build_tx_command(&rm_plan, &ExecOpts::default()).args,
            vec!["remove", "--", "hello"]
        );

        let upg_cmd = snap.build_tx_command(
            &TxPlan {
                to_upgrade: vec![PkgKey::new(
                    BackendId::Snap,
                    "snap",
                    PkgScope::System,
                    "hello",
                )],
                ..TxPlan::default()
            },
            &ExecOpts::default(),
        );
        assert_eq!(upg_cmd.args, vec!["refresh"]);
    }
}
