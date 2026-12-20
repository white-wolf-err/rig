use std::collections::BTreeSet;
use std::path::PathBuf;

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    AurHelperMode, BackendId, LockStatus, Package, PhaseKind, PhaseStatus, PkgDetail, PkgKey,
    PkgScope, ProgressSignal, ProgressState, TxPlan, TxRequest, ValidationStatus,
};
use tokio_util::sync::CancellationToken;

use crate::arch::{ArchBackend, parse_pacman_info_detail};
use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext,
};
use crate::util::{
    find_in_path, is_running_kernel_package, run_capture_scrubbed, running_kernel_release,
};

/// Supported unprivileged AUR helper binaries (never auto-installed, Brief §6.2 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AurHelperKind {
    Paru,
    Yay,
}

impl AurHelperKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paru => "paru",
            Self::Yay => "yay",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AurBackendConfig {
    pub helper: AurHelperKind,
    pub helper_bin: PathBuf,
    pub pacman_bin: PathBuf,
    pub lock_path: PathBuf,
    pub extra_protected: Vec<String>,
}

impl AurBackendConfig {
    /// Probes `$PATH` for `paru` or `yay` respecting `mode`. Never installs missing helpers.
    #[must_use]
    pub fn probe_system(mode: AurHelperMode) -> Option<Self> {
        let (helper, helper_bin) = match mode {
            AurHelperMode::None => return None,
            AurHelperMode::Paru => (AurHelperKind::Paru, find_in_path("paru")?),
            AurHelperMode::Yay => (AurHelperKind::Yay, find_in_path("yay")?),
            AurHelperMode::Auto => {
                if let Some(p) = find_in_path("paru") {
                    (AurHelperKind::Paru, p)
                } else {
                    let y = find_in_path("yay")?;
                    (AurHelperKind::Yay, y)
                }
            }
        };

        Some(Self {
            helper,
            helper_bin,
            pacman_bin: find_in_path("pacman").unwrap_or_else(|| PathBuf::from("pacman")),
            lock_path: PathBuf::from("/var/lib/pacman/db.lck"),
            extra_protected: Vec::new(),
        })
    }
}

/// AUR backend delegating builds strictly unprivileged to `paru`/`yay` (`F-01` / `RT-18`).
///
/// Uses lazy metadata (only installed foreign `-Qm` packages during `sync_snapshot`, plus
/// on-demand `search_aur` / `inspect`) to keep RAM usage well below 100 MiB (`D-09` / `RT-24`).
#[derive(Debug, Clone)]
pub struct AurBackend {
    cfg: AurBackendConfig,
}

impl AurBackend {
    #[must_use]
    pub fn new(cfg: AurBackendConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn probe_system(mode: AurHelperMode) -> Option<Self> {
        AurBackendConfig::probe_system(mode).map(Self::new)
    }

    #[must_use]
    pub fn helper_kind(&self) -> AurHelperKind {
        self.cfg.helper
    }

    #[must_use]
    pub fn config(&self) -> &AurBackendConfig {
        &self.cfg
    }

    /// Searches AUR on demand without preloading 130k+ entries into RAM.
    /// Runs unprivileged with `SUDO_ASKPASS` / `SSH_ASKPASS` / `RIG_SUDO_PASS` scrubbed (`RT-18`).
    pub async fn search_aur(
        &self,
        query: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Package>, BackendError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Ssa".to_string(),
            trimmed.to_string(),
        ];
        // Verified locally: `paru -Ssa <miss>` exits 1; `yay -Ssa <miss>` exits 0.
        let out = run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0, 1], cancel).await?;
        if out.exit_code == 1 && out.stdout.trim().is_empty() {
            return Ok(Vec::new());
        }
        if out.exit_code != 0 && !out.stdout.trim().is_empty() {
            return Err(BackendError::Command(format!(
                "{} -Ssa exited with {}: {}",
                self.cfg.helper.as_str(),
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(parse_aur_search_output(&out.stdout))
    }

    /// Builds ordered commands for a mixed native (`pacman`) + AUR (`paru`/`yay`) transaction:
    /// native official packages ALWAYS execute first (`needs_root: true`), followed by AUR
    /// targets unprivileged (`needs_root: false`, askpass scrubbed, `RT-18`).
    #[must_use]
    pub fn build_mixed_commands(
        &self,
        arch: &ArchBackend,
        plan: &TxPlan,
        opts: &ExecOpts,
    ) -> Vec<CommandSpec> {
        let mut cmds = Vec::new();
        let native_install: Vec<PkgKey> = plan
            .explicit_targets
            .iter()
            .chain(
                if plan.explicit_targets.is_empty() {
                    plan.to_install.as_slice()
                } else {
                    &[]
                }
                .iter(),
            )
            .filter(|k| k.backend == BackendId::Arch)
            .cloned()
            .collect();
        let aur_install: Vec<PkgKey> = plan
            .explicit_targets
            .iter()
            .chain(
                if plan.explicit_targets.is_empty() {
                    plan.to_install.as_slice()
                } else {
                    &[]
                }
                .iter(),
            )
            .filter(|k| k.backend == BackendId::Aur)
            .cloned()
            .collect();

        let native_upgrade: Vec<PkgKey> = plan
            .to_upgrade
            .iter()
            .filter(|k| k.backend == BackendId::Arch)
            .cloned()
            .collect();
        let aur_upgrade: Vec<PkgKey> = plan
            .to_upgrade
            .iter()
            .filter(|k| k.backend == BackendId::Aur)
            .cloned()
            .collect();

        let native_remove: Vec<PkgKey> = plan
            .to_remove
            .iter()
            .filter(|k| k.backend == BackendId::Arch || k.backend == BackendId::Aur)
            .cloned()
            .collect();

        if !native_install.is_empty() || !native_upgrade.is_empty() {
            let native_plan = TxPlan {
                explicit_targets: native_install.clone(),
                to_install: native_install,
                to_upgrade: native_upgrade,
                ..TxPlan::default()
            };
            cmds.push(arch.build_tx_command(&native_plan, opts));
        }

        if !native_remove.is_empty() {
            let remove_plan = TxPlan {
                to_remove: native_remove,
                ..TxPlan::default()
            };
            cmds.push(arch.build_tx_command(&remove_plan, opts));
        }

        if !aur_install.is_empty() || !aur_upgrade.is_empty() {
            let aur_plan = TxPlan {
                explicit_targets: aur_install.clone(),
                to_install: aur_install,
                to_upgrade: aur_upgrade,
                ..TxPlan::default()
            };
            cmds.push(self.build_tx_command(&aur_plan, opts));
        }

        cmds
    }
}

#[async_trait]
impl Backend for AurBackend {
    fn id(&self) -> BackendId {
        BackendId::Aur
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            has_status_fd: false,
            supports_aur: true,
            supports_dry_run_solver: false,
        }
    }

    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection {
        let args = vec!["--version".to_string()];
        match run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0], cancel).await {
            Ok(out) => BackendDetection {
                id: BackendId::Aur,
                available: true,
                version: out
                    .stdout
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(ToOwned::to_owned),
            },
            Err(_) => BackendDetection {
                id: BackendId::Aur,
                available: false,
                version: None,
            },
        }
    }

    /// Lazy metadata: queries only installed foreign packages via `pacman -Qm` and explicit
    /// install flags via `pacman -Qe` (both shared via `QueryContext`), never eagerly preloading
    /// 130k+ AUR records (`D-09` / `RT-24`).
    async fn sync_snapshot(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError> {
        let qm_args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Qm".to_string(),
        ];
        let qe_args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Qe".to_string(),
        ];
        let mut qm_key = vec![self.cfg.pacman_bin.to_string_lossy().into_owned()];
        qm_key.extend(qm_args.iter().cloned());
        let mut qe_key = vec![self.cfg.pacman_bin.to_string_lossy().into_owned()];
        qe_key.extend(qe_args.iter().cloned());

        let pacman_qm = self.cfg.pacman_bin.clone();
        let pacman_qe = self.cfg.pacman_bin.clone();
        let cancel_qm = cancel.clone();
        let cancel_qe = cancel.clone();

        let (qm_res, qe_res) = tokio::join!(
            ctx.get_or_run(qm_key, || async move {
                run_capture_scrubbed(&pacman_qm, &qm_args, &[0, 1], &cancel_qm).await
            }),
            ctx.get_or_run(qe_key, || async move {
                run_capture_scrubbed(&pacman_qe, &qe_args, &[0, 1], &cancel_qe).await
            }),
        );

        let qm_out = qm_res?;
        if qm_out.exit_code != 0 && !(qm_out.exit_code == 1 && qm_out.stdout.trim().is_empty()) {
            return Err(BackendError::Command(format!(
                "pacman -Qm exited with {}: {}",
                qm_out.exit_code,
                qm_out.stderr.trim()
            )));
        }

        let qe_out = qe_res?;
        if qe_out.exit_code != 0 && !(qe_out.exit_code == 1 && qe_out.stdout.trim().is_empty()) {
            return Err(BackendError::Command(format!(
                "pacman -Qe exited with {}: {}",
                qe_out.exit_code,
                qe_out.stderr.trim()
            )));
        }

        let explicit_set: BTreeSet<&str> = if qe_out.exit_code == 1 {
            BTreeSet::new()
        } else {
            qe_out
                .stdout
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .collect()
        };

        let packages = if qm_out.exit_code == 1 && qm_out.stdout.trim().is_empty() {
            Vec::new()
        } else {
            qm_out
                .stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    let name = parts.next()?;
                    let ver = parts.next()?;
                    Some(Package {
                        key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name),
                        version: CompactString::new(ver),
                        installed_version: Some(CompactString::new(ver)),
                        desc: CompactString::default(),
                        installed_size: None,
                        download_size: None,
                        installed: true,
                        explicit: explicit_set.contains(name),
                        orphan: false,
                        foreign: true,
                        has_update: false,
                    })
                })
                .collect()
        };

        Ok(BackendSnapshot {
            id: BackendId::Aur,
            packages,
        })
    }

    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError> {
        let args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Sia".to_string(),
            key.name.to_string(),
        ];
        let out = match run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0], cancel).await {
            Ok(out) => out,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(_) => {
                // Fall back to local `-Qi` when the foreign package is absent from AUR or offline.
                let fallback = vec![
                    "--color".to_string(),
                    "never".to_string(),
                    "-Qi".to_string(),
                    key.name.to_string(),
                ];
                run_capture_scrubbed(&self.cfg.pacman_bin, &fallback, &[0], cancel).await?
            }
        };
        Ok(parse_pacman_info_detail(&out.stdout))
    }

    async fn plan_tx(
        &self,
        req: &TxRequest,
        _cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError> {
        let mut plan = TxPlan::default();
        if (req.upgrade || !req.install.is_empty()) && !req.remove.is_empty() {
            plan.conflicts.push(
                "Mixed install/upgrade and remove in a single AUR transaction are not supported; run them as separate transactions.".to_string(),
            );
            return Ok(plan);
        }
        if !req.install.is_empty() {
            plan.explicit_targets.extend(req.install.iter().cloned());
            plan.to_install.extend(req.install.iter().cloned());
            plan.warnings.push(format!(
                "AUR packages will be built unprivileged via {} with askpass env scrubbed; review PKGBUILD interactively if untrusted.",
                self.cfg.helper.as_str()
            ));
        }
        if req.upgrade {
            plan.warnings.push(format!(
                "AUR upgrade runs `{} -Sua` unprivileged without exposing askpass sockets.",
                self.cfg.helper.as_str()
            ));
        }
        if !req.remove.is_empty() {
            plan.to_remove.extend(req.remove.iter().cloned());
        }
        Ok(plan)
    }

    /// Always emits `needs_root: false` — AUR helpers refuse to run as root and must never receive
    /// `SUDO_ASKPASS` or `RIG_SUDO_PASS` (`F-01` / `RT-18`).
    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if opts.no_color {
            args.push("--color".to_string());
            args.push("never".to_string());
        }
        if !opts.interactive {
            args.push("--noconfirm".to_string());
        }

        let install_targets = if !plan.explicit_targets.is_empty() {
            &plan.explicit_targets
        } else {
            &plan.to_install
        };

        if !plan.to_upgrade.is_empty() {
            args.push("-Sua".to_string());
            for key in install_targets {
                args.push(format!("aur/{}", key.name));
            }
        } else if !install_targets.is_empty() {
            args.push("-S".to_string());
            args.push("--needed".to_string());
            for key in install_targets {
                args.push(format!("aur/{}", key.name));
            }
        } else if !plan.to_remove.is_empty() {
            args.push("-R".to_string());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        }

        CommandSpec {
            program: self.cfg.helper_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_string(), "C".to_string()),
                ("LANG".to_string(), "C".to_string()),
            ],
            // Crucial invariant: AUR helpers & PKGBUILD trees MUST run unprivileged!
            needs_root: false,
        }
    }

    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor> {
        Box::new(AurProgressExtractor)
    }

    fn check_locks(&self) -> LockStatus {
        rig_exec::check_pacman_lock(&self.cfg.lock_path)
    }

    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey> {
        let rel = running_kernel_release();
        installed
            .iter()
            .filter(|pkg| {
                pkg.installed
                    && (self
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
        if self.cfg.helper_bin.is_file() {
            ValidationStatus::Unverified {
                reason: CompactString::new(
                    "AUR helper binary present; PKGBUILD trust is user-verified",
                ),
            }
        } else {
            ValidationStatus::Unverified {
                reason: CompactString::new("AUR helper binary not found"),
            }
        }
    }
}

/// Honest indeterminate progress extractor for `paru`/`yay` CLI output.
#[derive(Debug, Default)]
pub struct AurProgressExtractor;

impl ProgressExtractor for AurProgressExtractor {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState) {
        let trimmed = line.trim();
        // UNVERIFIED: awaiting live AUR build/install PTY capture.
        if trimmed.starts_with(":: Resolving dependencies")
            || trimmed.starts_with(":: Downloading PKGBUILDs")
        {
            if let Some(step) = state.phases.iter_mut().find(|p| p.kind == PhaseKind::Sync)
                && matches!(step.status, PhaseStatus::Pending)
            {
                step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                    label: CompactString::from("Fetching AUR PKGBUILDs"),
                });
            }
        } else if trimmed.starts_with("==> Making package:")
            && let Some(step) = state
                .phases
                .iter_mut()
                .find(|p| p.kind == PhaseKind::Install)
            && !matches!(step.status, PhaseStatus::Done | PhaseStatus::Failed)
        {
            step.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                label: CompactString::from("Building AUR package"),
            });
        }
    }
}

/// Parses real `paru -Ssa --color never` / `yay -Ssa --color never` 2-line entries.
#[must_use]
pub fn parse_aur_search_output(stdout: &str) -> Vec<Package> {
    let mut pkgs = Vec::new();
    let lines: Vec<&str> = stdout.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let header = lines[i].trim();
        if let Some(rest) = header.strip_prefix("aur/") {
            let mut parts = rest.split_whitespace();
            let (Some(name), Some(ver)) = (parts.next(), parts.next()) else {
                i += 1;
                continue;
            };
            let desc = if i + 1 < lines.len() && lines[i + 1].starts_with(' ') {
                let d = lines[i + 1].trim();
                i += 2;
                d
            } else {
                i += 1;
                ""
            };
            let installed = header.contains("[Installed]") || header.contains("[installed]");
            pkgs.push(Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name),
                version: CompactString::new(ver),
                installed_version: installed.then(|| CompactString::new(ver)),
                desc: CompactString::new(desc),
                installed_size: None,
                download_size: None,
                installed,
                explicit: false,
                orphan: false,
                foreign: true,
                has_update: false,
            });
        } else {
            i += 1;
        }
    }
    pkgs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arch::ArchBackendConfig;

    #[test]
    fn parses_real_paru_and_yay_search_outputs() {
        let paru_sample = "\
aur/zettli 1.0.1-1 [+0 ~0.00]
    A fuzzy CLI note manager with fzf + bat + ripgrep
aur/vim-ripgrep-git r27.ec87af6-2 [+0 ~0.00] [out-of-date: 2025-02-13] [orphaned]
    Use RipGrep in Vim and display results in a quickfix list.
";
        let parsed_paru = parse_aur_search_output(paru_sample);
        assert_eq!(parsed_paru.len(), 2);
        assert_eq!(parsed_paru[0].key.backend, BackendId::Aur);
        assert_eq!(parsed_paru[0].key.repo, "aur");
        assert_eq!(parsed_paru[0].key.name, "zettli");
        assert_eq!(parsed_paru[0].version, "1.0.1-1");
        assert!(parsed_paru[0].desc.contains("fzf + bat + ripgrep"));
        assert_eq!(parsed_paru[1].key.name, "vim-ripgrep-git");

        let yay_sample = "\
aur/fuzzy 0.0.2-2 (+0 0.00) [445d21h] 
    Dynamic live fuzzy finder in C# using ripgrep
aur/greeg-bin 0.14.1-1 (+0 0.00) [21d22h] 
    Indexed, ripgrep-compatible code search for AI agents
";
        let parsed_yay = parse_aur_search_output(yay_sample);
        assert_eq!(parsed_yay.len(), 2);
        assert_eq!(parsed_yay[0].key.name, "fuzzy");
        assert_eq!(parsed_yay[1].key.name, "greeg-bin");
    }

    #[test]
    fn parses_real_paru_sia_yay_bin_output() {
        let raw = "\
Repository      : aur
Name            : yay-bin
Version         : 13.1.0-1
Description     : Yet another yogurt. Pacman wrapper and AUR helper written in go. Pre-compiled.
URL             : https://github.com/Jguer/yay
AUR URL         : https://aur.archlinux.org/packages/yay-bin
Groups          : None
Licenses        : GPL-3.0-or-later
Provides        : yay
Depends On      : pacman>6.1  git
Make Deps       : None
Check Deps      : None
Optional Deps   : sudo  doas
Conflicts With  : yay
Maintainer      : jguer
Votes           : 372
";
        let detail = parse_pacman_info_detail(raw);
        assert_eq!(detail.maintainer.as_deref(), Some("jguer"));
        assert_eq!(detail.license.as_deref(), Some("GPL-3.0-or-later"));
        assert_eq!(detail.url.as_deref(), Some("https://github.com/Jguer/yay"));
        assert!(detail.depends.iter().any(|d| d == "git"));
        assert!(detail.conflicts.iter().any(|c| c == "yay"));
    }

    #[test]
    fn mixed_queue_orders_native_before_aur_and_aur_never_runs_as_root() {
        let arch = ArchBackend::new(ArchBackendConfig {
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            expac_bin: None,
            checkupdates_bin: None,
            pacman_conf_bin: None,
            sync_dir: PathBuf::from("/nonexistent"),
            local_dir: PathBuf::from("/nonexistent"),
            lock_path: PathBuf::from("/nonexistent/db.lck"),
            os_release_path: PathBuf::from("/etc/os-release"),
            extra_protected: Vec::new(),
        });
        let aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: PathBuf::from("/usr/bin/paru"),
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: PathBuf::from("/nonexistent/db.lck"),
            extra_protected: Vec::new(),
        });
        let native_key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "git");
        let aur_key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "yay-bin");
        let plan = TxPlan {
            explicit_targets: vec![aur_key.clone(), native_key.clone()],
            to_install: vec![aur_key, native_key],
            ..TxPlan::default()
        };
        let cmds = aur.build_mixed_commands(
            &arch,
            &plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].program.ends_with("pacman"));
        assert!(cmds[0].needs_root);
        assert!(cmds[0].args.contains(&"--color".to_string()));
        assert!(cmds[1].program.ends_with("paru"));
        assert!(!cmds[1].needs_root, "AUR helper must never run as root");
        assert!(cmds[1].args.contains(&"aur/yay-bin".to_string()));

        // Mixed native install + remove must emit separate commands instead of dropping remove.
        let rm_key = PkgKey::new(BackendId::Arch, "local", PkgScope::System, "old-pkg");
        let mixed_plan = TxPlan {
            explicit_targets: vec![
                PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "git"),
                PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "yay-bin"),
            ],
            to_remove: vec![rm_key],
            ..TxPlan::default()
        };
        let mixed_cmds = aur.build_mixed_commands(&arch, &mixed_plan, &ExecOpts::default());
        assert_eq!(mixed_cmds.len(), 3);
        assert!(mixed_cmds[0].args.contains(&"-S".to_string()));
        assert!(mixed_cmds[0].needs_root);
        assert!(mixed_cmds[1].args.contains(&"-R".to_string()));
        assert!(mixed_cmds[1].args.contains(&"old-pkg".to_string()));
        assert!(mixed_cmds[1].needs_root);
        assert!(mixed_cmds[2].program.ends_with("paru"));
        assert!(!mixed_cmds[2].needs_root);
    }

    #[tokio::test]
    async fn sync_snapshot_reports_foreign_deps_non_explicit_and_inspect_falls_back_to_qi() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let pacman = dir.path().join("pacman");
        fs::write(
            &pacman,
            r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    -Qm)
      echo "yay-bin 13.1.0-1"
      echo "foreign-dep 0.1.0-1"
      exit 0
      ;;
    -Qe)
      echo "yay-bin 13.1.0-1"
      exit 0
      ;;
    -Qi)
      echo "Name            : foreign-dep"
      echo "Licenses        : MIT"
      echo "Packager        : local-builder"
      exit 0
      ;;
  esac
done
exit 1
"#,
        )
        .expect("write pacman");
        let mut p = fs::metadata(&pacman).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(&pacman, p).unwrap();

        let helper = dir.path().join("paru");
        fs::write(&helper, "#!/bin/sh\nexit 1\n").expect("write helper");
        let mut hp = fs::metadata(&helper).unwrap().permissions();
        hp.set_mode(0o755);
        fs::set_permissions(&helper, hp).unwrap();

        let aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: helper,
            pacman_bin: pacman,
            lock_path: dir.path().join("db.lck"),
            extra_protected: Vec::new(),
        });

        let snap = aur
            .sync_snapshot(&QueryContext::new(), &CancellationToken::new())
            .await
            .expect("snapshot");
        let yay = snap
            .packages
            .iter()
            .find(|pkg| pkg.key.name == "yay-bin")
            .unwrap();
        let dep = snap
            .packages
            .iter()
            .find(|pkg| pkg.key.name == "foreign-dep")
            .unwrap();
        assert!(yay.explicit);
        assert!(!dep.explicit);

        let detail = aur
            .inspect(&dep.key, &CancellationToken::new())
            .await
            .expect("fallback -Qi");
        assert_eq!(detail.license.as_deref(), Some("MIT"));
        assert_eq!(detail.maintainer.as_deref(), Some("local-builder"));
    }

    #[tokio::test]
    async fn real_host_aur_helper_detect_when_present() {
        let Some(aur) = AurBackend::probe_system(AurHelperMode::Auto) else {
            return;
        };
        let det = aur.detect(&CancellationToken::new()).await;
        assert!(det.available);
        assert!(det.version.is_some());
    }
}
