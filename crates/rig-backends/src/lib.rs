#![forbid(unsafe_code)]

pub mod backend;
pub mod cache;

pub use backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendRegistry, BackendSnapshot,
    CommandSpec, ExecOpts, QueryContext, TxPlan, TxRequest,
};
pub use cache::{
    CACHE_MAGIC, CACHE_SCHEMA_VERSION, CacheHeader, CacheMissReason, CacheReadOutcome,
    CachedCatalog, SourceStamp, load_catalog_validated, write_catalog_atomic,
};
