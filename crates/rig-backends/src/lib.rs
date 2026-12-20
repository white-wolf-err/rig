#![forbid(unsafe_code)]

pub mod apt;
pub mod arch;
pub mod aur;
pub mod backend;
pub mod cache;
pub mod dnf;
pub mod util;

pub use apt::{
    AptBackend, AptBackendConfig, AptStatusFdExtractor, dedup_apt_sources,
    default_apt_source_stamps, parse_apt_cache_dumpavail, parse_apt_simulate_plan,
    parse_deb822_detail,
};
pub use arch::{
    ArchBackend, ArchBackendConfig, PacmanProgressExtractor, default_sync_source_stamps,
    parse_expac_sync_output, parse_pacman_info_detail, parse_pacman_sl_output,
};
pub use aur::{
    AurBackend, AurBackendConfig, AurHelperKind, AurProgressExtractor, parse_aur_search_output,
};
pub use backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendRegistry, BackendSnapshot,
    CachedCommandOutput, CommandSpec, ExecOpts, ProgressExtractor, QueryContext, TxPlan, TxRequest,
    derive_applied_changes,
};
pub use cache::{
    CACHE_MAGIC, CACHE_SCHEMA_VERSION, CacheHeader, CacheMissReason, CacheReadOutcome,
    CachedCatalog, SourceStamp, load_catalog_validated, with_validated_archive,
    write_catalog_atomic,
};
pub use dnf::{
    DnfBackend, DnfBackendConfig, DnfFlavor, DnfProgressExtractor, default_dnf_source_stamps,
    parse_dnf_assumeno_plan, parse_dnf_check_update, parse_dnf_info, parse_dnf_repoquery,
};
pub use util::{
    OsReleaseInfo, is_running_kernel_package, parse_os_release, read_os_release,
    running_kernel_release,
};
