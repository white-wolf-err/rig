use criterion::{Criterion, criterion_group, criterion_main};
use rig_backends::{
    CacheReadOutcome, CachedCatalog, SourceStamp, load_catalog_validated, with_validated_archive,
    write_catalog_atomic,
};
use rig_core::{BackendId, ByteSize, Catalog, Package, PkgKey, PkgScope};
use std::hint::black_box;
use tempfile::TempDir;

fn synthetic_100k_catalog() -> (CachedCatalog, Vec<SourceStamp>) {
    let packages = (0..100_000usize)
        .map(|i| Package {
            key: PkgKey::new(
                BackendId::Arch,
                if i % 3 == 0 { "core" } else { "extra" },
                PkgScope::System,
                format!("pkg-{i:06}"),
            ),
            version: "1.2.3-1".into(),
            installed_version: (i % 5 == 0).then(|| "1.2.3-1".into()),
            desc: "Benchmark catalog package entry".into(),
            installed_size: Some(ByteSize(1_048_576)),
            download_size: Some(ByteSize(262_144)),
            installed: i % 5 == 0,
            explicit: i % 10 == 0,
            orphan: false,
            foreign: false,
            has_update: i % 50 == 0,
        })
        .collect();
    let mut catalog = Catalog {
        distro_id: "bench".into(),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    let stamps = vec![SourceStamp {
        path: "/var/lib/pacman/sync/core.db".to_owned(),
        size_bytes: 12345,
        mtime_secs: 67890,
        mtime_nanos: 0,
        inode: 42,
    }];
    (
        CachedCatalog {
            stamps: stamps.clone(),
            catalog,
        },
        stamps,
    )
}

fn bench_cache_load(c: &mut Criterion) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("catalog-100k.rkyv");
    let (cached, stamps) = synthetic_100k_catalog();
    write_catalog_atomic(&path, &cached).expect("write cache");

    let mut group = c.benchmark_group("rkyv_cache_100k");
    group.sample_size(20);
    group.bench_function("load_catalog_validated", |b| {
        b.iter(|| match load_catalog_validated(&path, &stamps) {
            CacheReadOutcome::Hit(cat) => black_box(cat.packages.len()),
            CacheReadOutcome::Miss(r) => panic!("unexpected miss: {r:?}"),
        });
    });
    group.bench_function("with_validated_archive_zerocopy", |b| {
        b.iter(|| {
            let len =
                with_validated_archive(&path, &stamps, |archived| archived.catalog.packages.len())
                    .expect("zero-copy read");
            black_box(len)
        });
    });
    group.finish();
}

criterion_group!(benches, bench_cache_load);
criterion_main!(benches);
