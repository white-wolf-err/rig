use criterion::{Criterion, criterion_group, criterion_main};
use rig_core::{BackendId, ByteSize, Catalog, Package, PkgKey, PkgScope, Tab, parse_query};
use rig_tui::{ChipFilter, NucleoSearchEngine, SearchEngine};
use std::hint::black_box;
use std::sync::Arc;

fn synthetic_100k_catalog() -> Arc<Catalog> {
    let mut packages = Vec::with_capacity(100_000);
    for i in 0..100_000usize {
        packages.push(Package {
            key: PkgKey::new(
                BackendId::Arch,
                if i % 4 == 0 { "core" } else { "extra" },
                PkgScope::System,
                if i == 77_777 {
                    "ripgrep".to_owned()
                } else {
                    format!("pkg-{i:06}")
                },
            ),
            version: "14.1.0-1".into(),
            installed_version: (i % 5 == 0).then(|| "14.1.0-1".into()),
            desc: if i == 77_777 {
                "Line-oriented recursive regex search tool".into()
            } else {
                "Utility package for benchmarking fuzzy search".into()
            },
            installed_size: Some(ByteSize(2_097_152)),
            download_size: None,
            installed: i % 5 == 0,
            explicit: i % 10 == 0,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    Arc::new(Catalog {
        distro_id: "bench".into(),
        packages,
        repo_counts: Vec::new(),
    })
}

fn bench_search_100k(c: &mut Criterion) {
    let catalog = synthetic_100k_catalog();
    let mut engine = NucleoSearchEngine::new(Arc::new(|| {}));
    engine.set_catalog(&catalog);
    let ast = parse_query("ripgrep");

    let mut group = c.benchmark_group("nucleo_100k");
    group.sample_size(20);
    group.bench_function("query_ripgrep", |b| {
        b.iter(|| {
            let mut outcome = engine.query(
                black_box(&catalog),
                Tab::Install,
                &ChipFilter::All,
                black_box(&ast),
                12,
            );
            while outcome.running {
                outcome = engine.tick(&catalog, Tab::Install, &ChipFilter::All, &ast, 12);
            }
            black_box(outcome.indices.len())
        });
    });
    group.finish();
}

criterion_group!(benches, bench_search_100k);
criterion_main!(benches);
