#![forbid(unsafe_code)]

pub mod arch;
pub mod backend;
pub mod cache;

pub use arch::{
    ArchBackend, ArchBackendConfig, PacmanProgressExtractor, default_sync_source_stamps,
    parse_expac_sync_output, parse_pacman_info_detail, parse_pacman_sl_output,
};
pub use backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendRegistry, BackendSnapshot,
    CachedCommandOutput, CommandSpec, ExecOpts, ProgressExtractor, QueryContext, TxPlan, TxRequest,
};
pub use cache::{
    CACHE_MAGIC, CACHE_SCHEMA_VERSION, CacheHeader, CacheMissReason, CacheReadOutcome,
    CachedCatalog, SourceStamp, load_catalog_validated, write_catalog_atomic,
};
