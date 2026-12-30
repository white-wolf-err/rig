use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use rig_core::Catalog;
use rkyv::rancor::Error as RkyvError;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Deserialize, Serialize, access, deserialize, to_bytes};
use tempfile::Builder as TempFileBuilder;

pub const CACHE_MAGIC: [u8; 8] = *b"RIGCAT02";
pub const CACHE_SCHEMA_VERSION: u32 = 1;
pub const CACHE_HEADER_LEN: usize = 32;
pub const MAX_CACHE_PAYLOAD_BYTES: usize = 256 * 1024 * 1024;

#[inline]
const fn current_arch_bits_endian() -> u32 {
    let bits: u32 = if cfg!(target_pointer_width = "64") {
        64
    } else if cfg!(target_pointer_width = "32") {
        32
    } else {
        0
    };
    let endian: u32 = if cfg!(target_endian = "little") { 1 } else { 2 };
    (bits << 8) | endian
}

#[inline]
#[must_use]
fn crc32_ieee(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// Real package-database source fingerprint used to invalidate the cache without a blind TTL.
#[derive(Debug, Clone, PartialEq, Eq, Archive, Serialize, Deserialize)]
pub struct SourceStamp {
    pub path: String,
    pub size_bytes: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Archive, Serialize, Deserialize)]
pub struct CachedCatalog {
    pub stamps: Vec<SourceStamp>,
    pub catalog: Catalog,
}

/// 32-byte aligned header preceding the `rkyv` payload on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheHeader {
    pub magic: [u8; 8],
    pub schema_version: u32,
    pub arch_bits_endian: u32,
    pub payload_len: u64,
    pub flags: u32,
    pub payload_crc32: u32,
}

impl CacheHeader {
    #[must_use]
    pub const fn new(payload_len: u64, payload_crc32: u32) -> Self {
        Self {
            magic: CACHE_MAGIC,
            schema_version: CACHE_SCHEMA_VERSION,
            arch_bits_endian: current_arch_bits_endian(),
            payload_len,
            flags: 0,
            payload_crc32,
        }
    }

    #[must_use]
    pub fn to_bytes(self) -> [u8; CACHE_HEADER_LEN] {
        let mut out = [0u8; CACHE_HEADER_LEN];
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.schema_version.to_le_bytes());
        out[12..16].copy_from_slice(&self.arch_bits_endian.to_le_bytes());
        out[16..24].copy_from_slice(&self.payload_len.to_le_bytes());
        out[24..28].copy_from_slice(&self.flags.to_le_bytes());
        out[28..32].copy_from_slice(&self.payload_crc32.to_le_bytes());
        out
    }

    #[must_use]
    pub const fn from_bytes(bytes: &[u8; CACHE_HEADER_LEN]) -> Self {
        let magic = [
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ];
        Self {
            magic,
            schema_version: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            arch_bits_endian: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            payload_len: u64::from_le_bytes([
                bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22],
                bytes[23],
            ]),
            flags: u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
            payload_crc32: u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheMissReason {
    NotFound,
    Io(String),
    TruncatedHeader,
    BadMagic,
    SchemaMismatch { found: u32, expected: u32 },
    ArchMismatch,
    FlagsMismatch,
    LengthMismatch,
    ChecksumMismatch,
    ValidationFailed,
    StaleSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheReadOutcome {
    Hit(Catalog),
    Miss(CacheMissReason),
}

/// Atomically writes `cached` via a unique temp file in the same directory + `sync_all()` +
/// `rename(2)` + parent directory `sync_all()`.
pub fn write_catalog_atomic(path: &Path, cached: &CachedCatalog) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;

    let payload = to_bytes::<RkyvError>(cached)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    let crc = crc32_ieee(&payload);
    let header = CacheHeader::new(payload.len() as u64, crc).to_bytes();

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("catalog.rkyv");
    let prefix = format!(".{file_name}.tmp.");
    let mut tmp = TempFileBuilder::new().prefix(&prefix).tempfile_in(parent)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    tmp.as_file_mut().write_all(&header)?;
    tmp.as_file_mut().write_all(&payload)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;

    // Flush the directory entry so the atomic rename survives power loss.
    let dir = File::open(parent)?;
    dir.sync_all()?;
    Ok(())
}

fn read_validated_payload(path: &Path) -> Result<AlignedVec<16>, CacheMissReason> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(CacheMissReason::NotFound);
        }
        Err(err) => return Err(CacheMissReason::Io(err.to_string())),
    };

    let mut hdr_buf = [0u8; CACHE_HEADER_LEN];
    if let Err(err) = file.read_exact(&mut hdr_buf) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Err(CacheMissReason::TruncatedHeader);
        }
        return Err(CacheMissReason::Io(err.to_string()));
    }

    let hdr = CacheHeader::from_bytes(&hdr_buf);
    if hdr.magic != CACHE_MAGIC {
        return Err(CacheMissReason::BadMagic);
    }
    if hdr.schema_version != CACHE_SCHEMA_VERSION {
        return Err(CacheMissReason::SchemaMismatch {
            found: hdr.schema_version,
            expected: CACHE_SCHEMA_VERSION,
        });
    }
    if hdr.arch_bits_endian != current_arch_bits_endian() {
        return Err(CacheMissReason::ArchMismatch);
    }
    if hdr.flags != 0 {
        return Err(CacheMissReason::FlagsMismatch);
    }

    let Ok(payload_len) = usize::try_from(hdr.payload_len) else {
        return Err(CacheMissReason::LengthMismatch);
    };
    if payload_len == 0 || payload_len > MAX_CACHE_PAYLOAD_BYTES {
        return Err(CacheMissReason::LengthMismatch);
    }

    // Check file length before allocating `payload_len` to avoid oversized allocs on corrupt headers.
    let expected_file_len = (CACHE_HEADER_LEN as u64).saturating_add(hdr.payload_len);
    if let Ok(meta) = file.metadata()
        && meta.len() != expected_file_len
    {
        return Err(CacheMissReason::LengthMismatch);
    }

    let mut aligned = AlignedVec::<16>::with_capacity(payload_len);
    aligned.resize(payload_len, 0);
    if let Err(err) = file.read_exact(&mut aligned) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Err(CacheMissReason::LengthMismatch);
        }
        return Err(CacheMissReason::Io(err.to_string()));
    }
    let mut trailing = [0u8; 1];
    match file.read(&mut trailing) {
        Ok(0) => {}
        Ok(_) => return Err(CacheMissReason::LengthMismatch),
        Err(err) => return Err(CacheMissReason::Io(err.to_string())),
    }

    if crc32_ieee(&aligned) != hdr.payload_crc32 {
        return Err(CacheMissReason::ChecksumMismatch);
    }

    Ok(aligned)
}

fn stamps_match_archived(
    archived: &ArchivedCachedCatalog,
    expected_stamps: &[SourceStamp],
) -> bool {
    if expected_stamps.is_empty() || archived.stamps.len() != expected_stamps.len() {
        return false;
    }
    archived
        .stamps
        .iter()
        .zip(expected_stamps.iter())
        .all(|(a, e)| {
            a.path.as_str() == e.path.as_str()
                && a.size_bytes.to_native() == e.size_bytes
                && a.mtime_secs.to_native() == e.mtime_secs
                && a.mtime_nanos.to_native() == e.mtime_nanos
                && a.inode.to_native() == e.inode
        })
}

/// Reads and strictly validates a cache file with CRC32 + `rkyv::access` (`bytecheck`).
/// Unchecked archive access is forbidden; any corruption, truncation, or stamp mismatch returns `Miss`.
#[must_use]
pub fn load_catalog_validated(path: &Path, expected_stamps: &[SourceStamp]) -> CacheReadOutcome {
    if expected_stamps.is_empty() {
        return CacheReadOutcome::Miss(CacheMissReason::StaleSource);
    }
    let aligned = match read_validated_payload(path) {
        Ok(buf) => buf,
        Err(reason) => return CacheReadOutcome::Miss(reason),
    };

    let archived = match access::<ArchivedCachedCatalog, RkyvError>(&aligned) {
        Ok(val) => val,
        Err(_) => return CacheReadOutcome::Miss(CacheMissReason::ValidationFailed),
    };

    if !stamps_match_archived(archived, expected_stamps) {
        return CacheReadOutcome::Miss(CacheMissReason::StaleSource);
    }

    let Ok(decoded) = deserialize::<Catalog, RkyvError>(&archived.catalog) else {
        return CacheReadOutcome::Miss(CacheMissReason::ValidationFailed);
    };

    CacheReadOutcome::Hit(decoded)
}

/// Validates header, CRC32, `rkyv::access` (`bytecheck`), and source stamps, then invokes `f`
/// directly on the zero-copy [`ArchivedCachedCatalog`] without heap-deserializing every package.
#[must_use]
pub fn with_validated_archive<R, F>(path: &Path, expected_stamps: &[SourceStamp], f: F) -> Option<R>
where
    F: FnOnce(&ArchivedCachedCatalog) -> R,
{
    if expected_stamps.is_empty() {
        return None;
    }
    let aligned = read_validated_payload(path).ok()?;
    let archived = access::<ArchivedCachedCatalog, RkyvError>(&aligned).ok()?;
    if !stamps_match_archived(archived, expected_stamps) {
        return None;
    }
    Some(f(archived))
}

/// Strictly validates header, CRC32, and `rkyv::access` (`bytecheck`), while allowing stale
/// source stamps. Intended for cache-only shell completion so `rig install <Tab>` keeps working
/// immediately after an install, remove, or sync updates `/var/lib/pacman/local` or sync DBs.
#[must_use]
pub fn with_validated_archive_allow_stale<R, F>(path: &Path, f: F) -> Option<R>
where
    F: FnOnce(&ArchivedCachedCatalog) -> R,
{
    let aligned = read_validated_payload(path).ok()?;
    let archived = access::<ArchivedCachedCatalog, RkyvError>(&aligned).ok()?;
    Some(f(archived))
}

#[cfg(test)]
mod tests {
    use rig_core::{BackendId, Package, PkgKey, PkgScope};
    use tempfile::TempDir;

    use super::*;

    fn sample_cached_catalog() -> (CachedCatalog, Vec<SourceStamp>) {
        let stamps = vec![SourceStamp {
            path: "/var/lib/pacman/local".into(),
            size_bytes: 4096,
            mtime_secs: 1_760_000_000,
            mtime_nanos: 123_456_789,
            inode: 42,
        }];
        let mut catalog = Catalog {
            distro_id: "cachyos".into(),
            packages: vec![Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "pkg-alpha"),
                version: "1.2.3-1".into(),
                installed_version: Some("1.2.3-1".into()),
                desc: "test catalog entry".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        catalog.recompute_repo_counts();
        (
            CachedCatalog {
                stamps: stamps.clone(),
                catalog,
            },
            stamps,
        )
    }

    #[test]
    fn rt25_roundtrip_and_header_validation_rejects_corruption() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("catalog-cachyos.rkyv");
        let (cached, stamps) = sample_cached_catalog();

        write_catalog_atomic(&cache_path, &cached).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Hit(cached.catalog.clone())
        );

        let original_bytes = fs::read(&cache_path).unwrap();

        // 1. Bad magic
        let mut bad_magic = original_bytes.clone();
        bad_magic[0] = b'X';
        fs::write(&cache_path, &bad_magic).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::BadMagic)
        );

        // 2. Wrong schema version
        let mut bad_schema = original_bytes.clone();
        bad_schema[8..12].copy_from_slice(&99_u32.to_le_bytes());
        fs::write(&cache_path, &bad_schema).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::SchemaMismatch {
                found: 99,
                expected: CACHE_SCHEMA_VERSION,
            })
        );

        // 3. Wrong arch/endian tag
        let mut bad_arch = original_bytes.clone();
        bad_arch[12..16].copy_from_slice(&0_u32.to_le_bytes());
        fs::write(&cache_path, &bad_arch).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::ArchMismatch)
        );

        // 4. Truncated payload
        let truncated = &original_bytes[..original_bytes.len() - 5];
        fs::write(&cache_path, truncated).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::LengthMismatch)
        );

        // 5. Bit-flipped payload across every single byte offset must return ChecksumMismatch
        for offset in CACHE_HEADER_LEN..original_bytes.len() {
            let mut mutated = original_bytes.clone();
            mutated[offset] ^= 0xFF;
            fs::write(&cache_path, &mutated).unwrap();
            assert_eq!(
                load_catalog_validated(&cache_path, &stamps),
                CacheReadOutcome::Miss(CacheMissReason::ChecksumMismatch),
                "offset {offset} did not fail checksum"
            );
        }

        // 6. Structurally invalid rkyv payload (even with matching CRC) must fail bytecheck safely
        let bad_payload = vec![0xFF_u8; 64];
        let mut bad_archive = CacheHeader::new(bad_payload.len() as u64, crc32_ieee(&bad_payload))
            .to_bytes()
            .to_vec();
        bad_archive.extend_from_slice(&bad_payload);
        fs::write(&cache_path, &bad_archive).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::ValidationFailed)
        );

        // 7. Stale source stamps trigger Miss(StaleSource)
        fs::write(&cache_path, &original_bytes).unwrap();
        let mut changed_stamps = stamps;
        changed_stamps[0].mtime_secs += 1;
        assert_eq!(
            load_catalog_validated(&cache_path, &changed_stamps),
            CacheReadOutcome::Miss(CacheMissReason::StaleSource)
        );
    }

    #[test]
    fn rt25_atomic_rename_replaces_cache_cleanly() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("catalog-cachyos.rkyv");
        let (mut cached1, stamps) = sample_cached_catalog();
        write_catalog_atomic(&cache_path, &cached1).unwrap();

        let f_before = File::open(&cache_path).unwrap();

        cached1.catalog.distro_id = "arch".into();
        write_catalog_atomic(&cache_path, &cached1).unwrap();

        drop(f_before);
        match load_catalog_validated(&cache_path, &stamps) {
            CacheReadOutcome::Hit(cat) => assert_eq!(cat.distro_id, "arch"),
            other => panic!("expected Hit, got {other:?}"),
        }
    }

    #[test]
    fn rejects_trailing_bytes_and_handles_concurrent_atomic_writes() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("catalog-concurrent.rkyv");
        let (cached, stamps) = sample_cached_catalog();

        write_catalog_atomic(&cache_path, &cached).unwrap();
        assert_eq!(
            with_validated_archive(&cache_path, &stamps, |a| a.catalog.packages.len()),
            Some(1)
        );

        // Trailing garbage byte must fail both validated loaders.
        let mut extended = fs::read(&cache_path).unwrap();
        extended.push(0x42);
        fs::write(&cache_path, &extended).unwrap();
        assert_eq!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Miss(CacheMissReason::LengthMismatch)
        );
        assert_eq!(
            with_validated_archive(&cache_path, &stamps, |a| a.catalog.packages.len()),
            None
        );

        // Concurrent writers must never collide on a shared PID temp file.
        std::thread::scope(|s| {
            for idx in 0..8_u32 {
                let path = &cache_path;
                let mut copy = cached.clone();
                copy.catalog.distro_id = format!("arch-{idx}").into();
                s.spawn(move || {
                    for _ in 0..4 {
                        write_catalog_atomic(path, &copy).unwrap();
                    }
                });
            }
        });
        assert!(matches!(
            load_catalog_validated(&cache_path, &stamps),
            CacheReadOutcome::Hit(_)
        ));
    }

    #[test]
    fn empty_stamps_always_miss_and_cache_file_is_0600() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("catalog-empty-stamps.rkyv");
        let (mut cached, _stamps) = sample_cached_catalog();
        cached.stamps.clear();

        write_catalog_atomic(&cache_path, &cached).unwrap();
        let mode = fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            load_catalog_validated(&cache_path, &[]),
            CacheReadOutcome::Miss(CacheMissReason::StaleSource)
        );
        assert_eq!(
            with_validated_archive(&cache_path, &[], |a| a.catalog.packages.len()),
            None
        );
    }

    #[test]
    fn allow_stale_accepts_changed_stamps_and_rejects_corruption() {
        let dir = TempDir::new().unwrap();
        let cache_path = dir.path().join("catalog-stale-complete.rkyv");
        let (cached, stamps) = sample_cached_catalog();

        write_catalog_atomic(&cache_path, &cached).unwrap();
        let changed_stamps = vec![SourceStamp {
            path: "/var/lib/pacman/local".into(),
            size_bytes: 9999,
            mtime_secs: 1_760_000_999,
            mtime_nanos: 0,
            inode: 42,
        }];
        assert_eq!(
            with_validated_archive(&cache_path, &changed_stamps, |a| a.catalog.packages.len()),
            None
        );
        assert_eq!(
            with_validated_archive_allow_stale(&cache_path, |a| a.catalog.packages.len()),
            Some(1)
        );
        assert_eq!(
            with_validated_archive(&cache_path, &stamps, |a| a.catalog.packages.len()),
            Some(1)
        );

        let mut corrupted = fs::read(&cache_path).unwrap();
        corrupted[CACHE_HEADER_LEN] ^= 0xFF;
        fs::write(&cache_path, &corrupted).unwrap();
        assert_eq!(
            with_validated_archive_allow_stale(&cache_path, |a| a.catalog.packages.len()),
            None
        );
    }

    proptest::proptest! {
        #[test]
        fn prop_cache_rejects_arbitrary_corrupted_bytes_without_panic(
            raw in proptest::collection::vec(proptest::num::u8::ANY, 0..256),
            with_magic in proptest::bool::ANY,
        ) {
            let dir = TempDir::new().unwrap();
            let cache_path = dir.path().join("fuzz.rkyv");
            let mut bytes = raw;
            if with_magic && bytes.len() >= CACHE_HEADER_LEN {
                bytes[0..8].copy_from_slice(&CACHE_MAGIC);
                bytes[8..12].copy_from_slice(&CACHE_SCHEMA_VERSION.to_le_bytes());
                bytes[12..16].copy_from_slice(&current_arch_bits_endian().to_le_bytes());
            }
            fs::write(&cache_path, &bytes).unwrap();
            let (_, stamps) = sample_cached_catalog();
            assert!(matches!(
                load_catalog_validated(&cache_path, &stamps),
                CacheReadOutcome::Miss(_)
            ));
            assert_eq!(
                with_validated_archive_allow_stale(&cache_path, |_| 1usize),
                None
            );
        }
    }
}
