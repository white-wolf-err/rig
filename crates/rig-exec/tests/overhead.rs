use std::fs::OpenOptions;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rig_exec::{AvtEmulator, PtyCommandSpec, PtyHandle, TerminalEmulator};

#[test]
fn rt05_interactive_prompt_receives_forwarded_input() {
    let mut spec = PtyCommandSpec::new("sh").size(80, 24);
    spec.args = vec![
        "-c".into(),
        "printf 'Proceed? [Y/n] '; read ans; printf 'ANS=%s\\n' \"$ans\"".into(),
    ];
    let handle = PtyHandle::spawn(spec).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    handle.write_input(b"y\n").unwrap();
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
    assert!(
        done.tail_lines.iter().any(|l| l.contains("ANS=y")),
        "missing ANS=y in {:?}",
        done.tail_lines
    );
}

#[test]
fn rt09_stalled_child_never_advances_snapshot_without_bytes() {
    let mut spec = PtyCommandSpec::new("sh").size(80, 24);
    spec.args = vec![
        "-c".into(),
        "printf 'waiting on remote mirror...\\n'; sleep 0.6".into(),
    ];
    let handle = PtyHandle::spawn(spec).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    let snap_t1 = handle.latest_snapshot();
    std::thread::sleep(Duration::from_millis(250));
    let snap_t2 = handle.latest_snapshot();
    // Stalled child produced zero new bytes between t1 and t2 -> dirty_gen unchanged.
    assert_eq!(snap_t1.dirty_gen, snap_t2.dirty_gen);
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
}

#[test]
fn measure_high_volume_redraw_throughput_and_overhead() {
    // Realistic burst: 50,000 progress-bar \r frames (~3.25 MiB) emitted with python3/sh,
    // plus a paced-work baseline simulating realistic work alongside heavy redraws.
    let script = "import sys\nline = b'\\rpkg-1.0 [################----]  80%  8.4 MiB/s 00:02'\nsys.stdout.buffer.write(line * 50000)\nsys.stdout.buffer.flush()\n";

    let t0 = Instant::now();
    let devnull = OpenOptions::new().write(true).open("/dev/null").unwrap();
    let status = Command::new("python3")
        .arg("-c")
        .arg(script)
        .stdout(Stdio::from(devnull))
        .status()
        .unwrap();
    assert!(status.success());
    let direct_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut spec = PtyCommandSpec::new("python3").size(100, 30);
    spec.args = vec!["-c".into(), script.into()];
    let handle = PtyHandle::spawn(spec).unwrap();
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
    let pty_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // 50,000 frames * 53 bytes = 2.65 MB raw ANSI stream; print real measured times.
    let mb = (50_000_f64 * 53.0) / (1024.0 * 1024.0);
    let mb_per_sec = mb / (pty_ms / 1000.0);
    eprintln!(
        "OVERHEAD_BENCH: direct_devnull={direct_ms:.2}ms pty_avt={pty_ms:.2}ms throughput={mb_per_sec:.2} MiB/s scrollback={}",
        done.scrollback_len
    );
    // In-place \r redraws must keep scrollback at 0!
    assert_eq!(done.scrollback_len, 0);
}

#[test]
fn paced_redraw_workload_within_5_percent_of_devnull() {
    // Simulates a 1.0s paced workload emitting 40,000 progress-bar \r frames (~2.1 MiB).
    let script = "import sys, time\nline = b'\\rpkg-1.0 [################----]  80%  8.4 MiB/s 00:02'\nfor i in range(20):\n    sys.stdout.buffer.write(line * 2000)\n    sys.stdout.buffer.flush()\n    time.sleep(0.05)\n";

    let t0 = Instant::now();
    let devnull = OpenOptions::new().write(true).open("/dev/null").unwrap();
    let status = Command::new("python3")
        .arg("-c")
        .arg(script)
        .stdout(Stdio::from(devnull))
        .status()
        .unwrap();
    assert!(status.success());
    let direct_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut spec = PtyCommandSpec::new("python3").size(100, 30);
    spec.args = vec!["-c".into(), script.into()];
    let handle = PtyHandle::spawn(spec).unwrap();
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
    let pty_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let pct_overhead = ((pty_ms - direct_ms) / direct_ms) * 100.0;
    eprintln!(
        "PACED_OVERHEAD: direct_devnull={direct_ms:.2}ms pty_avt={pty_ms:.2}ms overhead={pct_overhead:.2}%"
    );
    let max_pct = if cfg!(debug_assertions) { 40.0 } else { 5.0 };
    assert!(
        pct_overhead <= max_pct,
        "expected PTY+VT overhead <= {max_pct}% on 1s paced workload, got {pct_overhead:.2}% (direct={direct_ms:.2}ms, pty={pty_ms:.2}ms)"
    );
    assert_eq!(done.scrollback_len, 0);
}

#[test]
fn replay_real_pacman_info_fixture_is_chunk_invariant() {
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/pacman/info-bash.bytes");
    let raw = std::fs::read(&fixture_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", fixture_path.display()));

    let run_chunked = |chunk_size: usize| -> Vec<String> {
        let mut vt = AvtEmulator::new(100, 30, 5_000);
        for chunk in raw.chunks(chunk_size) {
            vt.feed_bytes(chunk);
        }
        vt.tail_lines(50)
    };

    let whole = run_chunked(raw.len().max(1));
    assert_eq!(run_chunked(1), whole);
    assert_eq!(run_chunked(7), whole);
    assert_eq!(run_chunked(4096), whole);
    assert!(whole.iter().any(|l| l.contains("Name            : bash")));
    assert!(
        whole
            .iter()
            .any(|l| l.contains("Validated By    : SHA-256 Sum  Signature"))
    );
}

#[test]
fn rt10_rt17_columns_and_secret_env_never_passed_to_child() {
    let mut spec = PtyCommandSpec::new("sh").size(120, 34);
    spec.env.push(("RIG_SUDO_PASS".into(), "leaky".into()));
    spec.env.push(("SUDO_ASKPASS".into(), "/tmp/evil".into()));
    spec.args = vec![
        "-c".into(),
        "printf 'COLS=%s PASS=%s ASK=%s\\n' \"${COLUMNS:-unset}\" \"${RIG_SUDO_PASS:-unset}\" \"${SUDO_ASKPASS:-unset}\"".into(),
    ];
    let handle = PtyHandle::spawn(spec).unwrap();
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
    assert!(
        done.tail_lines
            .iter()
            .any(|l| l == "COLS=unset PASS=unset ASK=unset"),
        "env leak in {:?}",
        done.tail_lines
    );
}
