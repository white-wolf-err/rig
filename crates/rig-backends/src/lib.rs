#![forbid(unsafe_code)]

pub mod apk;
pub mod apt;
pub mod arch;
pub mod aur;
pub mod backend;
pub mod cache;
pub mod dnf;
pub mod flatpak;
pub mod snap;
pub mod util;
pub mod zypper;

pub use apk::{
    ApkBackend, ApkBackendConfig, ApkProgressExtractor, default_apk_source_stamps,
    parse_apk_info_output, parse_apk_list_output, parse_apk_simulate_output,
    parse_apk_upgradable_output, split_apk_name_version,
};
pub use apt::{
    AptBackend, AptBackendConfig, AptStatusFdExtractor, apt_reboot_required, dedup_apt_sources,
    default_apt_source_stamps, parse_apt_cache_dumpavail, parse_apt_phased_percent,
    parse_apt_simulate_plan, parse_deb822_detail,
};
pub use arch::{
    ArchBackend, ArchBackendConfig, PacmanConfInfo, PacmanProgressExtractor,
    default_sync_source_stamps, parse_expac_sync_output, parse_pacman_info_detail,
    parse_pacman_qi_metadata, parse_pacman_si_output, parse_pacman_sl_output,
};
pub use aur::{
    AUR_CACHE_FRESH_SECS, AUR_CATALOG_CACHE_FILE, AUR_META_URL, AurBackend, AurBackendConfig,
    AurCatalogLoadResult, AurCatalogProgress, AurHelperAvailability, AurHelperKind,
    AurProgressExtractor, classify_curl_error, load_aur_catalog_cached,
    load_aur_catalog_cached_with_ttl, parse_aur_meta_json_reader, parse_aur_search_output,
    parse_http_headers, validate_aur_pkg_name,
};
pub use backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendRegistry, BackendSnapshot,
    CachedCommandOutput, CommandSpec, ExecOpts, ProgressExtractor, QueryContext, TxPlan, TxRequest,
    derive_applied_changes,
};
pub use cache::{
    CACHE_MAGIC, CACHE_SCHEMA_VERSION, CacheHeader, CacheMissReason, CacheReadOutcome,
    CachedCatalog, SourceStamp, load_catalog_validated, with_validated_archive,
    with_validated_archive_allow_stale, write_catalog_atomic,
};
pub use dnf::{
    DnfBackend, DnfBackendConfig, DnfFlavor, DnfProgressExtractor, default_dnf_source_stamps,
    parse_dnf_assumeno_plan, parse_dnf_check_update, parse_dnf_check_update_json, parse_dnf_info,
    parse_dnf_repoquery,
};
pub use flatpak::{
    FLATPAK_CACHE_FRESH_SECS, FLATPAK_CATALOG_CACHE_FILE, FlatpakBackend, FlatpakBackendConfig,
    FlatpakCatalogLoadResult, FlatpakCatalogProgress, FlatpakProgressExtractor,
    classify_flatpak_error, default_flatpak_source_stamps, load_flatpak_catalog_cached,
    load_flatpak_catalog_cached_with_ttl, parse_flatpak_list_output,
    parse_flatpak_remote_info_detail, parse_flatpak_remote_ls_output, parse_flatpak_remotes_output,
    parse_flatpak_search_output,
};
pub use snap::{
    SnapBackend, SnapBackendConfig, SnapInfoParsed, SnapProgressExtractor,
    is_protected_snap_package, parse_snap_find_output, parse_snap_info, parse_snap_list_output,
    parse_snap_refresh_list_output,
};
pub use util::{
    OsReleaseInfo, is_running_kernel_package, parse_os_release, read_os_release,
    running_kernel_release,
};
pub use zypper::{
    ZypperBackend, ZypperBackendConfig, ZypperProgressExtractor, default_zypper_source_stamps,
    parse_zypper_dry_run_xml, parse_zypper_info, parse_zypper_solvables_xml,
    parse_zypper_updates_xml,
};
