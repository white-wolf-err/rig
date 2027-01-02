use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use compact_str::CompactString;
use rig_core::{
    AurHelperMode, BackendId, ByteSize, Catalog, LockStatus, Package, PhaseKind, PhaseStatus,
    PkgDetail, PkgKey, PkgScope, ProgressSignal, ProgressState, TxPlan, TxRequest,
    ValidationStatus, format_bytes_iec,
};
use serde::de::{self, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tokio_util::sync::CancellationToken;

use crate::arch::{ArchBackend, parse_pacman_info_detail};
use crate::backend::{
    Backend, BackendCaps, BackendDetection, BackendError, BackendSnapshot, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext,
};
use crate::cache::{
    CachedCatalog, SourceStamp, with_validated_archive_allow_stale, write_catalog_atomic,
};
use crate::util::{
    find_in_path, is_running_kernel_package, run_capture_scrubbed, running_kernel_release,
};

/// Official AUR metadata archive URL (supports HTTP ETag & Content-Length).
pub const AUR_META_URL: &str = "https://aur.archlinux.org/packages-meta-v1.json.gz";
/// Freshness window before re-checking ETag with `aur.archlinux.org` (24 hours).
pub const AUR_CACHE_FRESH_SECS: i64 = 24 * 60 * 60;
pub const AUR_CATALOG_CACHE_FILE: &str = "aur-catalog.rkyv";
const AUR_CATALOG_ETAG_FILE: &str = "aur-catalog.etag";

/// Real observed progress while loading or downloading the full AUR catalog (`no-fake-data`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AurCatalogProgress {
    pub phase: String,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
}

/// Outcome of lazy AUR catalog loading with honest stale-cache fallback details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AurCatalogLoadResult {
    pub packages: Vec<Package>,
    pub from_stale_cache: bool,
    pub offline_reason: Option<String>,
}

struct TempFilesGuard(Vec<PathBuf>);

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

fn unix_now_secs_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Parses the final HTTP response block from `curl --dump-header` output (handles redirects).
/// Returns `(status_code, content_length, etag)`.
#[must_use]
pub fn parse_http_headers(raw: &str) -> (Option<u16>, Option<u64>, Option<String>) {
    let mut status = None;
    let mut content_length = None;
    let mut etag = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("HTTP/") {
            status = trimmed
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok());
            // Reset per-response headers so redirects don't bleed into final response metadata.
            content_length = None;
            etag = None;
            continue;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let val = val.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<u64>().ok();
            } else if name.eq_ignore_ascii_case("etag") && !val.is_empty() {
                etag = Some(val.to_owned());
            }
        }
    }

    (status, content_length, etag)
}

/// Maps a `curl` exit code (and real observed downloaded byte count) to an honest user message.
#[must_use]
pub fn classify_curl_error(exit_code: i32, bytes_done: u64, stderr: &str) -> String {
    match exit_code {
        6 | 7 => "No internet connection — could not reach aur.archlinux.org".to_owned(),
        18 | 52 | 55 | 56 => {
            if bytes_done > 0 {
                format!(
                    "Connection lost after {} — check your internet and press r to retry",
                    format_bytes_iec(ByteSize(bytes_done))
                )
            } else {
                "Connection dropped while contacting aur.archlinux.org — press r to retry"
                    .to_owned()
            }
        }
        28 => {
            if bytes_done > 0 {
                format!(
                    "Connection stalled after {} — press r to retry",
                    format_bytes_iec(ByteSize(bytes_done))
                )
            } else {
                "Connection timed out while contacting aur.archlinux.org — press r to retry"
                    .to_owned()
            }
        }
        22 => "AUR server returned an HTTP error — try again later".to_owned(),
        35 | 60 => "TLS/SSL error while contacting aur.archlinux.org".to_owned(),
        _ => {
            let detail = stderr.lines().map(str::trim).find(|l| !l.is_empty());
            match detail {
                Some(d) => format!("Failed to download AUR catalog: {d}"),
                None => format!("Failed to download AUR catalog (curl exit {exit_code})"),
            }
        }
    }
}

/// Streams AUR `packages-meta-v1.json` directly into `Vec<Package>`, retaining only
/// `Name`, `Version`, and `Description` to keep peak RAM low (~130k entries).
pub fn parse_aur_meta_json_reader<R: Read>(reader: R) -> Result<Vec<Package>, String> {
    enum AurField {
        Name,
        Version,
        Description,
        Other,
    }
    impl<'de> de::Deserialize<'de> for AurField {
        fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct FieldVisitor;
            impl Visitor<'_> for FieldVisitor {
                type Value = AurField;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("field identifier")
                }
                fn visit_str<E: de::Error>(self, value: &str) -> Result<AurField, E> {
                    Ok(match value {
                        "Name" => AurField::Name,
                        "Version" => AurField::Version,
                        "Description" => AurField::Description,
                        _ => AurField::Other,
                    })
                }
            }
            deserializer.deserialize_identifier(FieldVisitor)
        }
    }

    struct EntryVisitor;
    impl<'de> Visitor<'de> for EntryVisitor {
        type Value = Option<Package>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an AUR package metadata object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut name: Option<CompactString> = None;
            let mut version: Option<CompactString> = None;
            let mut desc: Option<CompactString> = None;

            while let Some(key) = map.next_key::<AurField>()? {
                match key {
                    AurField::Name => name = map.next_value::<Option<CompactString>>()?,
                    AurField::Version => version = map.next_value::<Option<CompactString>>()?,
                    AurField::Description => desc = map.next_value::<Option<CompactString>>()?,
                    AurField::Other => {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
            }

            let Some(name) = name.filter(|n| !n.is_empty()) else {
                return Ok(None);
            };
            Ok(Some(Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name),
                version: version.unwrap_or_default(),
                installed_version: None,
                desc: desc.unwrap_or_default(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            }))
        }
    }

    struct EntrySeed;
    impl<'de> de::DeserializeSeed<'de> for EntrySeed {
        type Value = Option<Package>;
        fn deserialize<D: de::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_map(EntryVisitor)
        }
    }

    struct ArrayVisitor;
    impl<'de> Visitor<'de> for ArrayVisitor {
        type Value = Vec<Package>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an array of AUR package metadata objects")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut packages = Vec::with_capacity(131_072);
            while let Some(maybe_pkg) = seq.next_element_seed(EntrySeed)? {
                if let Some(pkg) = maybe_pkg {
                    packages.push(pkg);
                }
            }
            Ok(packages)
        }
    }

    let mut de = serde_json::Deserializer::from_reader(BufReader::with_capacity(64 * 1024, reader));
    let packages = (&mut de)
        .deserialize_seq(ArrayVisitor)
        .map_err(|err| format!("Malformed AUR metadata JSON: {err}"))?;
    if packages.is_empty() {
        return Err("AUR metadata archive was empty".to_owned());
    }
    Ok(packages)
}

fn read_aur_cache(cache_path: &Path) -> Option<(Vec<Package>, i64, u64)> {
    with_validated_archive_allow_stale(cache_path, |archived| {
        let (saved_at, gz_size) = archived.stamps.first().map_or((0, 0), |s| {
            (s.mtime_secs.to_native(), s.size_bytes.to_native())
        });
        let mut pkgs = Vec::with_capacity(archived.catalog.packages.len());
        for p in archived.catalog.packages.iter() {
            pkgs.push(Package {
                key: PkgKey::new(
                    BackendId::Aur,
                    p.key.repo.as_str(),
                    PkgScope::System,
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
        (pkgs, saved_at, gz_size)
    })
}

fn save_aur_cache_atomic(
    cache_path: &Path,
    packages: &[Package],
    saved_at_secs: i64,
    gz_size: u64,
) -> Result<(), String> {
    let cached = CachedCatalog {
        stamps: vec![SourceStamp {
            path: AUR_META_URL.to_owned(),
            size_bytes: gz_size,
            mtime_secs: saved_at_secs,
            mtime_nanos: 0,
            inode: 0,
        }],
        catalog: Catalog {
            distro_id: CompactString::const_new("aur"),
            packages: packages.to_vec(),
            repo_counts: Vec::new(),
        },
    };
    write_catalog_atomic(cache_path, &cached)
        .map_err(|err| format!("Failed saving AUR catalog cache: {err}"))
}

fn write_private_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut tmp) = tempfile::Builder::new()
        .prefix(".aur-etag.")
        .tempfile_in(path.parent().unwrap_or_else(|| Path::new(".")))
    {
        let _ = tmp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
        if tmp.as_file_mut().write_all(text.as_bytes()).is_ok() && tmp.as_file().sync_all().is_ok()
        {
            let _ = tmp.persist(path);
        }
    }
}

fn decompress_and_parse_aur_gz(gzip_bin: &Path, gz_path: &Path) -> Result<Vec<Package>, String> {
    let mut child = std::process::Command::new(gzip_bin)
        .arg("-dc")
        .arg("--")
        .arg(gz_path)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Failed to launch gzip: {err}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "gzip stdout pipe missing".to_owned())?;
    let parse_res = parse_aur_meta_json_reader(stdout);
    let output = child
        .wait_with_output()
        .map_err(|err| format!("Failed waiting on gzip: {err}"))?;

    if !output.status.success() {
        return Err(
            "Downloaded AUR catalog was incomplete or corrupted — press r to retry".to_owned(),
        );
    }
    parse_res
}

/// Lazily loads the full AUR catalog from a CRC32+`bytecheck`-validated on-disk `rkyv` cache,
/// downloading `packages-meta-v1.json.gz` via `curl` + `gzip` only when missing, stale (>24h),
/// or `force_refresh == true`. Falls back honestly to any valid prior cache when offline or if
/// the connection drops midway.
pub async fn load_aur_catalog_cached<F>(
    cache_dir: &Path,
    force_refresh: bool,
    cancel: &CancellationToken,
    on_progress: F,
) -> Result<AurCatalogLoadResult, String>
where
    F: FnMut(AurCatalogProgress) + Send,
{
    load_aur_catalog_cached_with_ttl(
        cache_dir,
        force_refresh,
        AUR_CACHE_FRESH_SECS,
        cancel,
        on_progress,
    )
    .await
}

/// Same as [`load_aur_catalog_cached`] but with a caller-configured cache freshness window in
/// seconds (`max_age_secs`).
pub async fn load_aur_catalog_cached_with_ttl<F>(
    cache_dir: &Path,
    force_refresh: bool,
    max_age_secs: i64,
    cancel: &CancellationToken,
    mut on_progress: F,
) -> Result<AurCatalogLoadResult, String>
where
    F: FnMut(AurCatalogProgress) + Send,
{
    let cache_path = cache_dir.join(AUR_CATALOG_CACHE_FILE);
    let etag_path = cache_dir.join(AUR_CATALOG_ETAG_FILE);

    on_progress(AurCatalogProgress {
        phase: "Checking AUR catalog cache...".to_owned(),
        bytes_done: None,
        bytes_total: None,
    });

    let cached = {
        let p = cache_path.clone();
        tokio::task::spawn_blocking(move || read_aur_cache(&p))
            .await
            .ok()
            .flatten()
    };

    let now = unix_now_secs_i64();
    if !force_refresh
        && let Some((pkgs, saved_at, _gz_size)) = &cached
        && saved_at > &0
        && now.saturating_sub(*saved_at) < max_age_secs.max(0)
    {
        return Ok(AurCatalogLoadResult {
            packages: pkgs.clone(),
            from_stale_cache: false,
            offline_reason: None,
        });
    }

    let fallback_or_err = |reason: String| -> Result<AurCatalogLoadResult, String> {
        if let Some((pkgs, _, _)) = cached.clone() {
            Ok(AurCatalogLoadResult {
                packages: pkgs,
                from_stale_cache: true,
                offline_reason: Some(reason),
            })
        } else {
            Err(reason)
        }
    };

    let Some(curl_bin) = find_in_path("curl") else {
        return fallback_or_err("curl not found in $PATH — cannot fetch AUR catalog".to_owned());
    };
    let Some(gzip_bin) = find_in_path("gzip") else {
        return fallback_or_err("gzip not found in $PATH — cannot unpack AUR catalog".to_owned());
    };

    if let Err(err) = fs::create_dir_all(cache_dir) {
        return fallback_or_err(format!("Cannot create cache directory: {err}"));
    }

    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let gz_tmp = cache_dir.join(format!(".aur-meta-{unique}.json.gz.tmp"));
    let hdr_tmp = cache_dir.join(format!(".aur-meta-{unique}.headers.tmp"));
    let err_tmp = cache_dir.join(format!(".aur-meta-{unique}.stderr.tmp"));
    let _cleanup = TempFilesGuard(vec![gz_tmp.clone(), hdr_tmp.clone(), err_tmp.clone()]);

    let phase_label = if cached.is_some() {
        "Refreshing AUR catalog from aur.archlinux.org..."
    } else {
        "Downloading full AUR catalog from aur.archlinux.org..."
    };
    on_progress(AurCatalogProgress {
        phase: phase_label.to_owned(),
        bytes_done: Some(0),
        bytes_total: None,
    });

    let mut cmd = tokio::process::Command::new(&curl_bin);
    cmd.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--connect-timeout",
        "10",
        "--speed-limit",
        "1024",
        "--speed-time",
        "15",
        "--max-time",
        "180",
    ]);
    if cached.is_some()
        && etag_path.is_file()
        && let Ok(etag) = fs::read_to_string(&etag_path)
    {
        let clean = etag.trim();
        if !clean.is_empty() {
            cmd.arg("-H").arg(format!("If-None-Match: {clean}"));
        }
    }
    let stderr_file = File::create(&err_tmp).map_or(Stdio::null(), Stdio::from);
    cmd.arg("--dump-header")
        .arg(&hdr_tmp)
        .arg("--output")
        .arg(&gz_tmp)
        .arg(AUR_META_URL)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("SUDO_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env_remove("GIT_ASKPASS")
        .env_remove("RIG_SUDO_PASS")
        .env_remove("SUDO_PROMPT")
        .env_remove("ASKPASS")
        .stdout(Stdio::null())
        .stderr(stderr_file)
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => return fallback_or_err(format!("Failed to launch curl: {err}")),
    };

    let mut last_reported: (u64, Option<u64>) = (0, None);
    let mut poll_tick = tokio::time::interval(Duration::from_millis(150));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let status = loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                drop(child);
                return Err("AUR catalog download cancelled".to_owned());
            }
            res = child.wait() => {
                break res.map_err(|err| format!("Failed waiting for curl: {err}"))?;
            }
            _ = poll_tick.tick() => {
                let bytes_done = fs::metadata(&gz_tmp).map_or(0, |m| m.len());
                let bytes_total = fs::read_to_string(&hdr_tmp)
                    .ok()
                    .and_then(|raw| parse_http_headers(&raw).1);
                if (bytes_done, bytes_total) != last_reported {
                    last_reported = (bytes_done, bytes_total);
                    on_progress(AurCatalogProgress {
                        phase: phase_label.to_owned(),
                        bytes_done: Some(bytes_done),
                        bytes_total,
                    });
                }
            }
        }
    };

    let stderr_text = fs::read_to_string(&err_tmp).unwrap_or_default();
    let bytes_done = fs::metadata(&gz_tmp).map_or(0, |m| m.len());
    let hdr_raw = fs::read_to_string(&hdr_tmp).unwrap_or_default();
    let (http_status, content_len, etag) = parse_http_headers(&hdr_raw);

    if !status.success() {
        let code = status.code().unwrap_or(1);
        let reason = classify_curl_error(code, bytes_done, &stderr_text);
        return fallback_or_err(reason);
    }

    if http_status == Some(304)
        && let Some((pkgs, _, gz_size)) = cached
    {
        let p = cache_path.clone();
        let save_pkgs = pkgs.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = save_aur_cache_atomic(&p, &save_pkgs, now, gz_size);
        })
        .await;
        return Ok(AurCatalogLoadResult {
            packages: pkgs,
            from_stale_cache: false,
            offline_reason: None,
        });
    }

    // Double-check Content-Length so silently truncated streams are never trusted.
    if let Some(expected) = content_len
        && bytes_done != expected
    {
        return fallback_or_err(format!(
            "Connection lost after {} of {} — press r to retry",
            format_bytes_iec(ByteSize(bytes_done)),
            format_bytes_iec(ByteSize(expected)),
        ));
    }

    on_progress(AurCatalogProgress {
        phase: "Unpacking AUR catalog...".to_owned(),
        bytes_done: None,
        bytes_total: None,
    });

    let gz_for_parse = gz_tmp.clone();
    let cache_for_save = cache_path.clone();
    let unpack_res = tokio::task::spawn_blocking(move || {
        let pkgs = decompress_and_parse_aur_gz(&gzip_bin, &gz_for_parse)?;
        let _ = save_aur_cache_atomic(&cache_for_save, &pkgs, now, bytes_done);
        Ok::<Vec<Package>, String>(pkgs)
    })
    .await
    .map_err(|err| format!("AUR unpack task failed: {err}"))?;

    match unpack_res {
        Ok(pkgs) => {
            if let Some(tag) = etag {
                write_private_text(&etag_path, &tag);
            }
            Ok(AurCatalogLoadResult {
                packages: pkgs,
                from_stale_cache: false,
                offline_reason: None,
            })
        }
        Err(reason) => fallback_or_err(reason),
    }
}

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

/// Validates an Arch/AUR package name before passing it to external tools or filesystem caches.
/// Rejects empty names, leading `-`, path separators, `..`, whitespace, and control characters.
#[must_use]
pub fn validate_aur_pkg_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'+' | b'-'))
}

/// Reports which AUR helper binaries are currently installed in `$PATH`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AurHelperAvailability {
    pub has_paru: bool,
    pub has_yay: bool,
}

impl AurHelperAvailability {
    #[must_use]
    pub fn probe() -> Self {
        Self {
            has_paru: find_in_path("paru").is_some(),
            has_yay: find_in_path("yay").is_some(),
        }
    }

    #[must_use]
    pub const fn any(self) -> bool {
        self.has_paru || self.has_yay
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
            "--".to_string(),
            trimmed.to_string(),
        ];
        // Verified locally: `paru -Ssa <miss>` exits 1 with empty stderr; `yay -Ssa <miss>` exits 0.
        let out = run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0, 1], cancel).await?;
        if out.exit_code == 1 && out.stdout.trim().is_empty() && out.stderr.trim().is_empty() {
            return Ok(Vec::new());
        }
        if out.exit_code != 0 {
            return Err(BackendError::Command(format!(
                "{} -Ssa exited with {}: {}",
                self.cfg.helper.as_str(),
                out.exit_code,
                out.stderr.trim()
            )));
        }
        // `paru` reports AUR RPC errors like "Too many package results." with exit code 0.
        if let Some(err_line) = out
            .stderr
            .lines()
            .chain(out.stdout.lines())
            .map(str::trim)
            .find(|l| l.starts_with("error:"))
        {
            return Err(BackendError::Command(err_line.to_owned()));
        }
        Ok(parse_aur_search_output(&out.stdout))
    }

    /// Fetches the raw `PKGBUILD` for an AUR package using `paru`/`yay -Gp -- <name>`.
    /// Always runs unprivileged with askpass/secret env vars scrubbed (`F-01` / `RT-18`).
    pub async fn fetch_pkgbuild(
        &self,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<String, BackendError> {
        let trimmed = name.trim();
        let trimmed = trimmed.strip_prefix("aur/").unwrap_or(trimmed);
        if !validate_aur_pkg_name(trimmed) {
            return Err(BackendError::Command(format!(
                "invalid AUR package name '{trimmed}'"
            )));
        }
        let args = vec![
            "--color".to_string(),
            "never".to_string(),
            "-Gp".to_string(),
            "--".to_string(),
            trimmed.to_string(),
        ];
        let out = run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0], cancel).await?;
        let text = out.stdout.trim_start_matches(['\r', '\n']);
        if text.trim().is_empty() {
            return Err(BackendError::Command(format!(
                "no PKGBUILD returned for '{trimmed}'"
            )));
        }
        Ok(text.to_owned())
    }

    /// Builds an explicit full native + AUR upgrade command (`paru`/`yay -Syu`),
    /// always running unprivileged with askpass/secret env vars scrubbed (`F-01` / `RT-18`).
    #[must_use]
    pub fn build_full_upgrade_command(&self, opts: &ExecOpts) -> CommandSpec {
        let mut args = Vec::new();
        if opts.no_color {
            args.push("--color".to_string());
            args.push("never".to_string());
        }
        if !opts.interactive {
            args.push("--noconfirm".to_string());
        }
        args.push("-Syu".to_string());
        CommandSpec {
            program: self.cfg.helper_bin.to_string_lossy().into_owned(),
            args,
            env: vec![
                ("LC_ALL".to_string(), "C".to_string()),
                ("LANG".to_string(), "C".to_string()),
            ],
            needs_root: false,
        }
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

        // Keep native pacman steps non-interactive after the user already confirmed the plan,
        // so mixed official+AUR transactions do not prompt [Y/n] twice.
        let native_opts = ExecOpts {
            interactive: false,
            no_color: opts.no_color,
        };
        if !native_install.is_empty() || !native_upgrade.is_empty() {
            let native_plan = TxPlan {
                explicit_targets: native_install.clone(),
                to_install: native_install,
                to_upgrade: native_upgrade,
                ..TxPlan::default()
            };
            cmds.push(arch.build_tx_command(&native_plan, &native_opts));
        }

        if !native_remove.is_empty() {
            let remove_plan = TxPlan {
                to_remove: native_remove,
                ..TxPlan::default()
            };
            cmds.push(arch.build_tx_command(&remove_plan, &native_opts));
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
            "--".to_string(),
            key.name.to_string(),
        ];
        let out = match run_capture_scrubbed(&self.cfg.helper_bin, &args, &[0], cancel).await {
            Ok(out) => out,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
            Err(aur_err) => {
                // Fall back to local `-Qi` when the foreign package is absent from AUR or offline.
                let fallback = vec![
                    "--color".to_string(),
                    "never".to_string(),
                    "-Qi".to_string(),
                    "--".to_string(),
                    key.name.to_string(),
                ];
                match run_capture_scrubbed(&self.cfg.pacman_bin, &fallback, &[0], cancel).await {
                    Ok(out) => out,
                    Err(BackendError::Cancelled) => return Err(BackendError::Cancelled),
                    Err(_) => {
                        let msg = aur_err.to_string();
                        if msg.to_ascii_lowercase().contains("not found") {
                            return Err(BackendError::Command(format!(
                                "package '{}' was not found in AUR",
                                key.name
                            )));
                        }
                        return Err(aur_err);
                    }
                }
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
                "AUR packages are built as your user via {}; final installation via pacman -U is system-wide.",
                self.cfg.helper.as_str()
            ));
        }
        if req.upgrade {
            plan.warnings.push(format!(
                "AUR upgrades run as your user via `{} -Sua`.",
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
            if !install_targets.is_empty() {
                args.push("--".to_string());
                for key in install_targets {
                    args.push(format!("aur/{}", key.name));
                }
            }
        } else if !install_targets.is_empty() {
            args.push("-S".to_string());
            args.push("--needed".to_string());
            args.push("--".to_string());
            for key in install_targets {
                args.push(format!("aur/{}", key.name));
            }
        } else if !plan.to_remove.is_empty() {
            args.push("-R".to_string());
            args.push("--".to_string());
            for key in &plan.to_remove {
                args.push(key.name.to_string());
            }
        } else {
            // Never emit a bare `paru`/`yay` invocation with zero action flags.
            args.push("-Sua".to_string());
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
        // Verified against live `paru v2.2.1` PTY capture (`tests/fixtures/aur/paru-install-pipes.txt`).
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

fn parse_installed_tag(header: &str) -> (bool, Option<&str>) {
    if let Some(idx) = header
        .find("[Installed:")
        .or_else(|| header.find("[installed:"))
    {
        let after = &header[idx + "[Installed:".len()..];
        let ver = after
            .split_once(']')
            .map(|(v, _)| v.trim())
            .filter(|v| !v.is_empty());
        return (true, ver);
    }
    if header.contains("[Installed]") || header.contains("[installed]") {
        return (true, None);
    }
    (false, None)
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
            let (installed, installed_ver_tag) = parse_installed_tag(header);
            let installed_version =
                installed.then(|| CompactString::new(installed_ver_tag.unwrap_or(ver)));
            pkgs.push(Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, name),
                version: CompactString::new(ver),
                installed_version,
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
        // When interactive=true on mixed installs, native pacman steps must still pass
        // --noconfirm (plan was already confirmed) while paru stays interactive.
        let interactive_cmds = aur.build_mixed_commands(
            &arch,
            &mixed_plan,
            &ExecOpts {
                interactive: true,
                no_color: false,
            },
        );
        assert_eq!(interactive_cmds.len(), 3);
        assert!(
            interactive_cmds[0]
                .args
                .contains(&"--noconfirm".to_string())
        );
        assert!(
            interactive_cmds[1]
                .args
                .contains(&"--noconfirm".to_string())
        );
        assert!(
            !interactive_cmds[2]
                .args
                .contains(&"--noconfirm".to_string()),
            "AUR helper should keep interactive prompts when requested"
        );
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

    #[test]
    fn parses_installed_version_tag_and_builds_explicit_upgrade_commands() {
        let sample = "\
aur/foo 2.0.0-1 [+10 ~1.00] [Installed: 1.5.0-1]
    Foo package
aur/bar 1.0.0-1 (+2 0.10) [installed: 0.9.0-2]
    Bar package
aur/baz 3.0.0-1 [+1 ~0.00] [Installed]
    Baz package
";
        let pkgs = parse_aur_search_output(sample);
        assert_eq!(pkgs.len(), 3);
        assert!(pkgs[0].installed);
        assert_eq!(pkgs[0].version, "2.0.0-1");
        assert_eq!(pkgs[0].installed_version.as_deref(), Some("1.5.0-1"));
        assert!(pkgs[1].installed);
        assert_eq!(pkgs[1].installed_version.as_deref(), Some("0.9.0-2"));
        assert!(pkgs[2].installed);
        assert_eq!(pkgs[2].installed_version.as_deref(), Some("3.0.0-1"));

        let aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: PathBuf::from("/usr/bin/paru"),
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: PathBuf::from("/nonexistent/db.lck"),
            extra_protected: Vec::new(),
        });

        let empty_cmd = aur.build_tx_command(&TxPlan::default(), &ExecOpts::default());
        assert!(!empty_cmd.needs_root);
        assert!(empty_cmd.args.contains(&"-Sua".to_string()));
        assert!(!empty_cmd.args.contains(&"--".to_string()));

        let full_cmd = aur.build_full_upgrade_command(&ExecOpts {
            interactive: false,
            no_color: true,
        });
        assert!(!full_cmd.needs_root);
        assert_eq!(
            full_cmd.args,
            vec!["--color", "never", "--noconfirm", "-Syu"]
        );

        let inst_cmd = aur.build_tx_command(
            &TxPlan {
                to_install: vec![PkgKey::new(
                    BackendId::Aur,
                    "aur",
                    PkgScope::System,
                    "yay-bin",
                )],
                ..TxPlan::default()
            },
            &ExecOpts::default(),
        );
        assert_eq!(
            inst_cmd.args,
            vec!["--noconfirm", "-S", "--needed", "--", "aur/yay-bin"]
        );

        let rm_cmd = aur.build_tx_command(
            &TxPlan {
                to_remove: vec![PkgKey::new(
                    BackendId::Aur,
                    "aur",
                    PkgScope::System,
                    "yay-bin",
                )],
                ..TxPlan::default()
            },
            &ExecOpts::default(),
        );
        assert_eq!(rm_cmd.args, vec!["--noconfirm", "-R", "--", "yay-bin"]);
    }

    #[tokio::test]
    async fn search_aur_surfaces_stderr_on_exit_1_and_allows_silent_miss() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let miss_bin = dir.path().join("paru-miss");
        fs::write(&miss_bin, "#!/bin/sh\nexit 1\n").unwrap();
        let err_bin = dir.path().join("paru-err");
        fs::write(&err_bin, "#!/bin/sh\necho 'network timeout' >&2\nexit 1\n").unwrap();
        for p in [&miss_bin, &err_bin] {
            let mut perms = fs::metadata(p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(p, perms).unwrap();
        }

        let miss_aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: miss_bin,
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: dir.path().join("db.lck"),
            extra_protected: Vec::new(),
        });
        let mut miss_res = miss_aur
            .search_aur("nothing", &CancellationToken::new())
            .await;
        for _ in 0..5 {
            if matches!(&miss_res, Err(BackendError::Command(m)) if m.contains("Text file busy")) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                miss_res = miss_aur
                    .search_aur("nothing", &CancellationToken::new())
                    .await;
            } else {
                break;
            }
        }
        let miss_res = miss_res.expect("silent exit 1 should be empty vec");
        assert!(miss_res.is_empty());

        let err_aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: err_bin,
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: dir.path().join("db.lck"),
            extra_protected: Vec::new(),
        });
        let mut err_res = err_aur.search_aur("foo", &CancellationToken::new()).await;
        for _ in 0..5 {
            if matches!(&err_res, Err(BackendError::Command(m)) if m.contains("Text file busy")) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                err_res = err_aur.search_aur("foo", &CancellationToken::new()).await;
            } else {
                break;
            }
        }
        match err_res {
            Err(BackendError::Command(msg)) => assert!(msg.contains("network timeout")),
            other => panic!("expected Err(Command), got {other:?}"),
        }
    }

    #[test]
    fn parses_aur_meta_json_headers_and_curl_errors() {
        let sample = r#"[
            {"ID":1,"Name":"010editor","Version":"17.0-1","Description":"Hex editor","NumVotes":18,"Keywords":["hex"]},
            {"ID":2,"Name":"no-desc-pkg","Version":"0.1-1","Description":null,"Depends":["glibc"]}
        ]"#;
        let pkgs = parse_aur_meta_json_reader(sample.as_bytes()).expect("parse valid json");
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].key.backend, BackendId::Aur);
        assert_eq!(pkgs[0].key.repo.as_str(), "aur");
        assert_eq!(pkgs[0].key.name.as_str(), "010editor");
        assert_eq!(pkgs[0].version.as_str(), "17.0-1");
        assert_eq!(pkgs[0].desc.as_str(), "Hex editor");
        assert!(!pkgs[0].installed);
        assert_eq!(pkgs[1].key.name.as_str(), "no-desc-pkg");
        assert!(pkgs[1].desc.is_empty());

        assert!(parse_aur_meta_json_reader(b"[]".as_slice()).is_err());
        assert!(parse_aur_meta_json_reader(br#"[{"Name":"cut"#.as_slice()).is_err());

        let hdrs = "HTTP/2 302 \r\ncontent-length: 0\r\netag: \"old\"\r\n\r\nHTTP/2 200 \r\nContent-Length: 11276614\r\nETag: \"abc123\"\r\n";
        assert_eq!(
            parse_http_headers(hdrs),
            (Some(200), Some(11_276_614), Some("\"abc123\"".to_owned()))
        );
        let hdr_304 = "HTTP/2 304 \r\nETag: \"abc123\"\r\n";
        assert_eq!(
            parse_http_headers(hdr_304),
            (Some(304), None, Some("\"abc123\"".to_owned()))
        );

        assert!(classify_curl_error(6, 0, "").contains("No internet"));
        assert!(classify_curl_error(7, 0, "").contains("No internet"));
        assert!(classify_curl_error(18, 3_500_000, "").contains("Connection lost after"));
        assert!(classify_curl_error(56, 1_000_000, "").contains("Connection lost after"));
        assert!(classify_curl_error(28, 0, "").contains("timed out"));
        assert!(classify_curl_error(28, 500_000, "").contains("stalled after"));
        assert!(classify_curl_error(22, 0, "").contains("HTTP error"));
        assert!(classify_curl_error(35, 0, "").contains("TLS/SSL"));
    }

    #[test]
    fn validate_aur_pkg_name_rejects_traversal_and_flags() {
        assert!(validate_aur_pkg_name("paru-bin"));
        assert!(validate_aur_pkg_name("lib32-gcc-libs"));
        assert!(validate_aur_pkg_name("foo+bar_1.0@test"));
        assert!(!validate_aur_pkg_name(""));
        assert!(!validate_aur_pkg_name("-Syu"));
        assert!(!validate_aur_pkg_name("../etc/passwd"));
        assert!(!validate_aur_pkg_name("aur/paru-bin"));
        assert!(!validate_aur_pkg_name("foo bar"));
        assert!(!validate_aur_pkg_name("foo\0bar"));
    }

    #[test]
    fn aur_progress_extractor_replays_live_paru_fixture() {
        let fixture = include_str!("../tests/fixtures/aur/paru-install-pipes.txt");
        let mut ext = AurProgressExtractor;
        let mut state = ProgressState::new(None);
        let mut saw_sync_label = false;
        let mut saw_build_label = false;
        for line in fixture.lines() {
            ext.observe_line(line, &mut state);
            if let Some(step) = state.phases.iter().find(|p| p.kind == PhaseKind::Sync)
                && matches!(
                    &step.status,
                    PhaseStatus::Active(ProgressSignal::Indeterminate { label })
                        if label == "Fetching AUR PKGBUILDs"
                )
            {
                saw_sync_label = true;
            }
            if let Some(step) = state.phases.iter().find(|p| p.kind == PhaseKind::Install)
                && matches!(
                    &step.status,
                    PhaseStatus::Active(ProgressSignal::Indeterminate { label })
                        if label == "Building AUR package"
                )
            {
                saw_build_label = true;
            }
        }
        assert!(
            saw_sync_label,
            "expected Sync indeterminate phase from paru fixture"
        );
        assert!(
            saw_build_label,
            "expected Install indeterminate phase from paru fixture"
        );
    }

    #[test]
    fn temp_files_guard_removes_partial_downloads_and_preserves_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let cache = dir.path().join(AUR_CATALOG_CACHE_FILE);
        let original = b"preserved-cache-sentinel";
        fs::write(&cache, original).unwrap();
        let tmp_gz = dir.path().join(".aur-meta-test.json.gz.tmp");
        let tmp_hdr = dir.path().join(".aur-meta-test.headers.tmp");
        fs::write(&tmp_gz, b"partial").unwrap();
        fs::write(&tmp_hdr, b"HTTP/2 200\r\n").unwrap();
        {
            let _guard = TempFilesGuard(vec![tmp_gz.clone(), tmp_hdr.clone()]);
        }
        assert!(!tmp_gz.exists());
        assert!(!tmp_hdr.exists());
        assert_eq!(fs::read(&cache).unwrap(), original);
    }

    proptest::proptest! {
        #[test]
        fn prop_aur_parsers_never_panic(s in ".{0,256}") {
            let _ = parse_http_headers(&s);
            let _ = parse_aur_search_output(&s);
            let _ = validate_aur_pkg_name(&s);
            let _ = parse_aur_meta_json_reader(s.as_bytes());
            let _ = classify_curl_error(18, s.len() as u64, &s);
        }
    }

    #[test]
    fn aur_validators_headers_curl_errors_and_commands_cover_edge_cases() {
        assert!(validate_aur_pkg_name("paru-bin"));
        assert!(validate_aur_pkg_name("lib32-foo+bar.git"));
        assert!(!validate_aur_pkg_name(""));
        assert!(!validate_aur_pkg_name("-flag"));
        assert!(!validate_aur_pkg_name("bad/name"));
        assert!(!validate_aur_pkg_name("bad;name"));

        let (status, content_len, etag) =
            parse_http_headers("HTTP/2 304 \r\nETag: \"abc123\"\r\nContent-Length: 42\r\n");
        assert_eq!(status, Some(304));
        assert_eq!(content_len, Some(42));
        assert_eq!(etag.as_deref(), Some("\"abc123\""));

        let e_dns = classify_curl_error(6, 0, "Could not resolve host");
        assert!(e_dns.contains("No internet connection"));
        let e_conn = classify_curl_error(7, 0, "Failed to connect");
        assert!(e_conn.contains("No internet connection"));
        let e_tls = classify_curl_error(60, 0, "SSL certificate problem");
        assert!(!e_tls.is_empty());
        let e_timeout_zero = classify_curl_error(28, 0, "Operation timed out");
        assert!(e_timeout_zero.contains("timed out"));
        let e_timeout_some = classify_curl_error(28, 2048, "Operation timed out");
        assert!(e_timeout_some.contains("stalled after"));
        let e_partial_zero = classify_curl_error(18, 0, "transfer closed");
        assert!(e_partial_zero.contains("dropped"));
        let e_partial_some = classify_curl_error(18, 128, "transfer closed");
        assert!(e_partial_some.contains("Connection lost after"));
        let e_http = classify_curl_error(22, 0, "HTTP 503");
        assert!(e_http.contains("HTTP error"));

        let dir = tempfile::TempDir::new().unwrap();
        let aur = AurBackend::new(AurBackendConfig {
            helper: AurHelperKind::Paru,
            helper_bin: PathBuf::from("/usr/bin/paru"),
            pacman_bin: PathBuf::from("/usr/bin/pacman"),
            lock_path: dir.path().join("db.lck"),
            extra_protected: Vec::new(),
        });
        let upg = aur.build_full_upgrade_command(&ExecOpts {
            interactive: false,
            no_color: true,
        });
        assert_eq!(upg.args, vec!["--color", "never", "--noconfirm", "-Syu"]);
        assert!(!upg.needs_root);

        let upg_color = aur.build_full_upgrade_command(&ExecOpts {
            interactive: true,
            no_color: false,
        });
        assert_eq!(upg_color.args, vec!["-Syu"]);
        assert!(!upg_color.needs_root);

        let arch = crate::arch::ArchBackend::default();
        let mixed_plan = TxPlan {
            explicit_targets: vec![
                PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep"),
                PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "paru-bin"),
            ],
            ..TxPlan::default()
        };
        let mixed = aur.build_mixed_commands(
            &arch,
            &mixed_plan,
            &ExecOpts {
                interactive: false,
                no_color: true,
            },
        );
        assert_eq!(mixed.len(), 2);
        assert!(mixed[0].needs_root);
        assert!(!mixed[1].needs_root);
        assert!(matches!(aur.check_locks(), LockStatus::Unlocked));
    }
}
