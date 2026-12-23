use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use rig_core::{
    AppliedChange, BackendId, LockStatus, Package, PkgDetail, PkgKey, ProgressState, TxOp,
    ValidationStatus,
};
pub use rig_core::{TxPlan, TxRequest};
use thiserror::Error;
use tokio::sync::{Mutex, OnceCell};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackendCaps {
    pub has_status_fd: bool,
    pub supports_aur: bool,
    pub supports_dry_run_solver: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendDetection {
    pub id: BackendId,
    pub available: bool,
    pub version: Option<String>,
}

/// Captured output of a non-interactive metadata query cached within [`QueryContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedCommandOutput {
    pub exit_code: i32,
    pub stdout: Arc<String>,
    pub stderr: Arc<String>,
}

/// Scoped per-sync cache sharing subprocess outputs across sibling backends (e.g. Arch + AUR).
/// Ensures each expensive query executes at most once per sync cycle (`RT-20`).
#[derive(Debug, Default)]
pub struct QueryContext {
    entries: Mutex<HashMap<Vec<String>, Arc<OnceCell<CachedCommandOutput>>>>,
}

impl QueryContext {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a cached command result for `key` or invokes `run` once even under concurrency.
    pub async fn get_or_run<F, Fut>(
        &self,
        key: Vec<String>,
        run: F,
    ) -> Result<CachedCommandOutput, BackendError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<CachedCommandOutput, BackendError>>,
    {
        let cell = {
            let mut guard = self.entries.lock().await;
            Arc::clone(
                guard
                    .entry(key)
                    .or_insert_with(|| Arc::new(OnceCell::new())),
            )
        };
        let value = cell.get_or_try_init(run).await?;
        Ok(value.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendSnapshot {
    pub id: BackendId,
    pub packages: Vec<Package>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOpts {
    pub interactive: bool,
    pub no_color: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub needs_root: bool,
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("operation cancelled")]
    Cancelled,
    #[error("package database is locked")]
    Locked(LockStatus),
    #[error("package not found: {}", targets.join(", "))]
    NotFound { targets: Vec<String> },
    #[error("dependency conflict: {}", details.join("; "))]
    Conflict { details: Vec<String> },
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("backend command failed: {0}")]
    Command(String),
    #[error("cache error: {0}")]
    Cache(String),
    #[error("backend not implemented in this milestone: {0}")]
    NotImplemented(&'static str),
}

impl BackendError {
    /// Stable CLI exit code mapping (`C-06`).
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Cancelled => 130,
            Self::Locked(_) => 11,
            Self::NotFound { .. } => 12,
            Self::Conflict { .. } => 13,
            Self::AuthFailed(_) => 14,
            Self::Network(_) => 15,
            Self::Command(_) | Self::Cache(_) | Self::NotImplemented(_) => 1,
        }
    }
}

/// Honest progress observation trait implemented per backend in M1-M5.
pub trait ProgressExtractor: Send + Sync {
    fn observe_line(&mut self, line: &str, state: &mut ProgressState);
}

/// Uniform async backend interface (`Box<dyn Backend>` via `#[async_trait]`).
#[async_trait]
pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;
    fn capabilities(&self) -> BackendCaps;
    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection;
    async fn sync_snapshot(
        &self,
        ctx: &QueryContext,
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError>;
    async fn inspect(
        &self,
        key: &PkgKey,
        cancel: &CancellationToken,
    ) -> Result<PkgDetail, BackendError>;
    async fn plan_tx(
        &self,
        req: &TxRequest,
        cancel: &CancellationToken,
    ) -> Result<TxPlan, BackendError>;
    /// Builds the primary single command for `plan`.
    ///
    /// Callers executing plans that may contain both install/upgrade and remove entries
    /// should prefer [`Self::build_tx_commands`], which never drops `plan.to_remove`.
    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec;
    /// Builds one or more ordered commands for `plan`, splitting install/upgrade and remove
    /// into separate commands so `plan.to_remove` is never silently dropped.
    ///
    /// Note: `plan_tx` rejects mixed user install/upgrade + remove requests via `plan.conflicts`,
    /// whereas a single install `plan_tx` result from `apt` or `dnf` may contain solver-computed
    /// conflict removals already performed by the `install` command itself.
    fn build_tx_commands(&self, plan: &TxPlan, opts: &ExecOpts) -> Vec<CommandSpec> {
        let mut cmds = Vec::new();
        let has_install_or_upgrade = !plan.to_upgrade.is_empty()
            || !plan.to_install.is_empty()
            || !plan.explicit_targets.is_empty();
        if has_install_or_upgrade {
            let mut inst_plan = plan.clone();
            inst_plan.to_remove.clear();
            cmds.push(self.build_tx_command(&inst_plan, opts));
        }
        if !plan.to_remove.is_empty() {
            let rm_plan = TxPlan {
                to_remove: plan.to_remove.clone(),
                ..TxPlan::default()
            };
            cmds.push(self.build_tx_command(&rm_plan, opts));
        }
        cmds
    }
    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor>;
    fn check_locks(&self) -> LockStatus;
    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey>;
    fn validate_config(&self) -> ValidationStatus {
        ValidationStatus::Unverified {
            reason: "no validator implemented".into(),
        }
    }
}

/// Registry of compiled backends. In M0 skeleton no package-manager backends are registered yet.
#[derive(Default, Clone)]
pub struct BackendRegistry {
    backends: Vec<Arc<dyn Backend>>,
}

impl BackendRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, backend: Arc<dyn Backend>) {
        self.backends.push(backend);
    }

    #[must_use]
    pub fn list(&self) -> &[Arc<dyn Backend>] {
        &self.backends
    }
}

/// Derives typed [`AppliedChange`] entries from a planned transaction strictly when `exit_code == 0`.
/// Never reports applied mutations for a non-zero exit (`F-03` / `RT-26`).
#[must_use]
pub fn derive_applied_changes(plan: &TxPlan, exit_code: i32) -> Vec<AppliedChange> {
    if exit_code != 0 {
        return Vec::new();
    }
    let mut changes =
        Vec::with_capacity(plan.to_install.len() + plan.to_upgrade.len() + plan.to_remove.len());
    for key in &plan.to_install {
        changes.push(AppliedChange {
            op: TxOp::Install,
            key: key.clone(),
            old_ver: None,
            new_ver: None,
        });
    }
    for key in &plan.to_upgrade {
        changes.push(AppliedChange {
            op: TxOp::Upgrade,
            key: key.clone(),
            old_ver: None,
            new_ver: None,
        });
    }
    for key in &plan.to_remove {
        changes.push(AppliedChange {
            op: TxOp::Remove,
            key: key.clone(),
            old_ver: None,
            new_ver: None,
        });
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::PkgScope;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn derive_applied_changes_emits_strictly_on_zero_exit() {
        let inst = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "figlet");
        let upg = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash");
        let rem = PkgKey::new(BackendId::Arch, "local", PkgScope::System, "oldpkg");
        let plan = TxPlan {
            explicit_targets: vec![inst.clone()],
            to_install: vec![inst.clone()],
            to_upgrade: vec![upg.clone()],
            to_remove: vec![rem.clone()],
            ..TxPlan::default()
        };

        assert!(derive_applied_changes(&plan, 1).is_empty());
        assert!(derive_applied_changes(&plan, -1).is_empty());

        let changes = derive_applied_changes(&plan, 0);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].op, TxOp::Install);
        assert_eq!(changes[0].key, inst);
        assert_eq!(changes[1].op, TxOp::Upgrade);
        assert_eq!(changes[1].key, upg);
        assert_eq!(changes[2].op, TxOp::Remove);
        assert_eq!(changes[2].key, rem);

        // Already-up-to-date plan with only explicit_targets must emit zero changes.
        let noop_plan = TxPlan {
            explicit_targets: vec![inst],
            ..TxPlan::default()
        };
        assert!(derive_applied_changes(&noop_plan, 0).is_empty());
    }

    #[tokio::test]
    async fn query_context_deduplicates_concurrent_calls() {
        let ctx = QueryContext::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let run = || {
            let calls = Arc::clone(&calls);
            ctx.get_or_run(vec!["echo".into(), "ok".into()], move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
                Ok(CachedCommandOutput {
                    exit_code: 0,
                    stdout: Arc::new("ok\n".into()),
                    stderr: Arc::new(String::new()),
                })
            })
        };
        let (a, b) = tokio::join!(run(), run());
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
