use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use rig_exec::{AvtEmulator, TerminalEmulator};
use std::hint::black_box;

fn bench_vt_replay(c: &mut Criterion) {
    let fixture = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/pacman/info-bash.bytes"
    ))
    .expect("read pacman info-bash fixture");

    // Repeat real redraw-style bytes to measure sustained emulator throughput.
    let mut redraw_stream = Vec::with_capacity(64 * 1024);
    for i in 0..800u32 {
        redraw_stream.extend_from_slice(
            format!(
                "\rpkg-{i:04} [##########----------] {:3}%  12.4 MiB/s  00:02",
                i % 101
            )
            .as_bytes(),
        );
    }

    let mut group = c.benchmark_group("vt_emulator");
    group.throughput(Throughput::Bytes(fixture.len() as u64));
    group.bench_function("pacman_info_bash_fixture", |b| {
        b.iter(|| {
            let mut emu = AvtEmulator::new(100, 30, 5_000);
            emu.feed_bytes(black_box(&fixture));
            black_box(emu.snapshot(0))
        });
    });

    group.throughput(Throughput::Bytes(redraw_stream.len() as u64));
    group.bench_function("high_volume_cr_redraw", |b| {
        b.iter(|| {
            let mut emu = AvtEmulator::new(100, 30, 5_000);
            emu.feed_bytes(black_box(&redraw_stream));
            black_box(emu.snapshot(0))
        });
    });
    group.finish();
}

criterion_group!(benches, bench_vt_replay);
criterion_main!(benches);
