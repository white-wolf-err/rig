use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use rig_core::Catalog;
use rkyv::rancor::Error as RkyvError;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Deserialize, Serialize, access, deserialize, to_bytes};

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

/// Standard IEEE CRC32 (tableless bitwise/slice-free or 256-entry const LUT) to
/// detect silent non-UB bit flips (e.g. turning `"extra"` into valid UTF-8 `"extra\0"`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[must_use]
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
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
    pub fn from_bytes(bytes: &[u8; CACHE_HEADER_LEN]) -> Self {
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&bytes[0..8]);
        Self {
            magic,
            schema_version: u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")),
            arch_bits_endian: u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes")),
            payload_len: u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")),
            flags: u32::from_le_bytes(bytes[24..28].try_into().expect("4 bytes")),
            payload_crc32: u32::from_le_bytes(bytes[28..32].try_into().expect("4 bytes")),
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

/// Atomically writes `cached` via temp file in the same directory + `sync_all()` + `rename(2)`.
pub fn write_catalog_atomic(path: &Path, cached: &CachedCatalog) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }

    let payload = to_bytes::<RkyvError>(cached)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    let crc = crc32_ieee(&payload);
    let header = CacheHeader::new(payload.len() as u64, crc).to_bytes();

    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("catalog.rkyv");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}"));

    {
        let mut tmp_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        tmp_file.write_all(&header)?;
        tmp_file.write_all(&payload)?;
        tmp_file.sync_all()?;
    }

    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Reads and strictly validates a cache file with CRC32 + `rkyv::access` (`bytecheck`).
/// Unchecked archive access is forbidden; any corruption, truncation, or stamp mismatch returns `Miss`.
#[must_use]
pub fn load_catalog_validated(path: &Path, expected_stamps: &[SourceStamp]) -> CacheReadOutcome {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return CacheReadOutcome::Miss(CacheMissReason::NotFound);
        }
        Err(err) => return CacheReadOutcome::Miss(CacheMissReason::Io(err.to_string())),
    };

    let mut hdr_buf = [0u8; CACHE_HEADER_LEN];
    if let Err(err) = file.read_exact(&mut hdr_buf) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return CacheReadOutcome::Miss(CacheMissReason::TruncatedHeader);
        }
        return CacheReadOutcome::Miss(CacheMissReason::Io(err.to_string()));
    }

    let hdr = CacheHeader::from_bytes(&hdr_buf);
    if hdr.magic != CACHE_MAGIC {
        return CacheReadOutcome::Miss(CacheMissReason::BadMagic);
    }
    if hdr.schema_version != CACHE_SCHEMA_VERSION {
        return CacheReadOutcome::Miss(CacheMissReason::SchemaMismatch {
            found: hdr.schema_version,
            expected: CACHE_SCHEMA_VERSION,
        });
    }
    if hdr.arch_bits_endian != current_arch_bits_endian() {
        return CacheReadOutcome::Miss(CacheMissReason::ArchMismatch);
    }
    if hdr.flags != 0 {
        return CacheReadOutcome::Miss(CacheMissReason::FlagsMismatch);
    }

    let Ok(payload_len) = usize::try_from(hdr.payload_len) else {
        return CacheReadOutcome::Miss(CacheMissReason::LengthMismatch);
    };
    if payload_len == 0 || payload_len > MAX_CACHE_PAYLOAD_BYTES {
        return CacheReadOutcome::Miss(CacheMissReason::LengthMismatch);
    }

    let mut raw_bytes = Vec::new();
    if let Err(err) = file.read_to_end(&mut raw_bytes) {
        return CacheReadOutcome::Miss(CacheMissReason::Io(err.to_string()));
    }
    if raw_bytes.len() != payload_len {
        return CacheReadOutcome::Miss(CacheMissReason::LengthMismatch);
    }

    if crc32_ieee(&raw_bytes) != hdr.payload_crc32 {
        return CacheReadOutcome::Miss(CacheMissReason::ChecksumMismatch);
    }

    let mut aligned = AlignedVec::<16>::with_capacity(raw_bytes.len());
    aligned.extend_from_slice(&raw_bytes);

    let archived = match access::<ArchivedCachedCatalog, RkyvError>(&aligned) {
        Ok(val) => val,
        Err(_) => return CacheReadOutcome::Miss(CacheMissReason::ValidationFailed),
    };

    let Ok(decoded) = deserialize::<CachedCatalog, RkyvError>(archived) else {
        return CacheReadOutcome::Miss(CacheMissReason::ValidationFailed);
    };

    if decoded.stamps != expected_stamps {
        return CacheReadOutcome::Miss(CacheMissReason::StaleSource);
    }

    CacheReadOutcome::Hit(decoded.catalog)
}

/// Validates header, CRC32, `rkyv::access` (`bytecheck`), and source stamps, then invokes `f`
/// directly on the zero-copy [`ArchivedCachedCatalog`] without heap-deserializing every package.
#[must_use]
pub fn with_validated_archive<R, F>(path: &Path, expected_stamps: &[SourceStamp], f: F) -> Option<R>
where
    F: FnOnce(&ArchivedCachedCatalog) -> R,
{
    let mut file = File::open(path).ok()?;
    let mut hdr_buf = [0u8; CACHE_HEADER_LEN];
    file.read_exact(&mut hdr_buf).ok()?;
    let hdr = CacheHeader::from_bytes(&hdr_buf);
    if hdr.magic != CACHE_MAGIC
        || hdr.schema_version != CACHE_SCHEMA_VERSION
        || hdr.arch_bits_endian != current_arch_bits_endian()
        || hdr.flags != 0
    {
        return None;
    }
    let payload_len = usize::try_from(hdr.payload_len).ok()?;
    if payload_len == 0 || payload_len > MAX_CACHE_PAYLOAD_BYTES {
        return None;
    }
    let mut aligned = AlignedVec::<16>::with_capacity(payload_len);
    aligned.resize(payload_len, 0);
    file.read_exact(&mut aligned).ok()?;
    if crc32_ieee(&aligned) != hdr.payload_crc32 {
        return None;
    }
    let archived = access::<ArchivedCachedCatalog, RkyvError>(&aligned).ok()?;
    if archived.stamps.len() != expected_stamps.len() {
        return None;
    }
    for (a, e) in archived.stamps.iter().zip(expected_stamps.iter()) {
        if a.path.as_str() != e.path.as_str()
            || a.size_bytes.to_native() != e.size_bytes
            || a.mtime_secs.to_native() != e.mtime_secs
            || a.mtime_nanos.to_native() != e.mtime_nanos
            || a.inode.to_native() != e.inode
        {
            return None;
        }
    }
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
}
