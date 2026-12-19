use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use rig_core::{
    BackendId, ByteSize, LockStatus, Package, PkgDetail, PkgKey, ProgressState, ValidationStatus,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxRequest {
    pub install: Vec<PkgKey>,
    pub remove: Vec<PkgKey>,
    pub upgrade: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxPlan {
    pub to_install: Vec<PkgKey>,
    pub to_upgrade: Vec<PkgKey>,
    pub to_remove: Vec<PkgKey>,
    pub download_size: Option<ByteSize>,
    pub installed_size_delta: Option<i64>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<String>,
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
    #[error("backend command failed: {0}")]
    Command(String),
    #[error("cache error: {0}")]
    Cache(String),
    #[error("backend not implemented in this milestone: {0}")]
    NotImplemented(&'static str),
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
    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec;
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
