#![forbid(unsafe_code)]

pub mod bytes;
pub mod config;
pub mod identity;
pub mod input;
pub mod progress;
pub mod query;
pub mod recovery;
pub mod repo;
pub mod term;

pub use bytes::{ByteSize, ParseBytesError, format_bytes_compact, format_bytes_iec, parse_bytes};
pub use config::{
    AskpassMode, AurHelperMode, ColorMode, Config, EscalatorMode, FetchPolicy, FlatpakDefaultScope,
    IconMode, MissingSourceKind, SearchConfig, Tab, ThemeId, UpdateSchedule, UpdatesConfig,
};
pub use identity::{
    AppliedChange, BackendId, Catalog, InstalledEntry, LockStatus, Package, PkgDetail, PkgId,
    PkgKey, PkgScope, RepoSummary, TxOp, TxPlan, TxRequest, UserError, ValidationStatus,
    reconcile_installed,
};
pub use input::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
pub use progress::{PhaseKind, PhaseStatus, PhaseStep, PkgStep, ProgressSignal, ProgressState};
pub use query::{
    FilterTerm, QueryAst, QueryDiagnostic, SizeCmp, SizeFilter, StatusFilter, parse_query,
};
pub use recovery::{
    PACMAN_STALE_MIRROR_HINT, detect_backend_from_command, is_lock_error, recovery_hint,
};
pub use repo::{
    CustomRepoSpec, FLATHUB_REPO_URL, HostRepoCaps, PlannedRepoCommand, RepoRefreshTarget,
    parse_custom_repo_spec, plan_add_repo, repo_examples_for,
};
pub use term::{TermCell, TermCellAttrs, TermColor, TermCursor, TermSnapshot};
