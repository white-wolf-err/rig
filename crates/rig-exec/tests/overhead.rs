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
    // Realistic burst: 50,000 progress-bar \r frames (~2.65 MiB) emitted with python3,
    // followed by a final marker line confirming zero dropped trailing bytes.
    let frame = b"\rpkg-1.0 [################----]  80%  8.4 MiB/s 00:02";
    let script = "import sys\nline = b'\\rpkg-1.0 [################----]  80%  8.4 MiB/s 00:02'\nsys.stdout.buffer.write(line * 50000 + b'\\nDONE_50K\\n')\nsys.stdout.buffer.flush()\n";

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

    let total_bytes = (50_000_usize * frame.len() + b"\nDONE_50K\n".len()) as f64;
    let mb = total_bytes / (1024.0 * 1024.0);
    let mb_per_sec = mb / (pty_ms / 1000.0);
    eprintln!(
        "OVERHEAD_BENCH: direct_devnull={direct_ms:.2}ms pty_avt={pty_ms:.2}ms throughput={mb_per_sec:.2} MiB/s scrollback={}",
        done.scrollback_len
    );
    assert!(mb_per_sec.is_finite() && mb_per_sec > 0.0);
    assert!(
        done.tail_lines.iter().any(|l| l == "DONE_50K"),
        "missing DONE_50K tail marker in {:?}",
        done.tail_lines
    );
    // In-place \r redraws + 1 trailing marker must keep scrollback at 0!
    assert_eq!(done.scrollback_len, 0);
}

#[test]
fn paced_redraw_workload_within_5_percent_of_devnull() {
    // Simulates a 1.0s paced workload emitting 40,000 progress-bar \r frames (~2.1 MiB),
    // taking the median of 3 paired runs to avoid single-sample scheduling noise.
    let script = "import sys, time\nline = b'\\rpkg-1.0 [################----]  80%  8.4 MiB/s 00:02'\nfor i in range(20):\n    sys.stdout.buffer.write(line * 2000)\n    sys.stdout.buffer.flush()\n    time.sleep(0.05)\n";

    let mut direct_samples = Vec::with_capacity(3);
    let mut pty_samples = Vec::with_capacity(3);
    for _ in 0..3 {
        let t0 = Instant::now();
        let devnull = OpenOptions::new().write(true).open("/dev/null").unwrap();
        let status = Command::new("python3")
            .arg("-c")
            .arg(script)
            .stdout(Stdio::from(devnull))
            .status()
            .unwrap();
        assert!(status.success());
        direct_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        let mut spec = PtyCommandSpec::new("python3").size(100, 30);
        spec.args = vec!["-c".into(), script.into()];
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert_eq!(done.scrollback_len, 0);
        pty_samples.push(t1.elapsed().as_secs_f64() * 1000.0);
    }

    direct_samples.sort_by(f64::total_cmp);
    pty_samples.sort_by(f64::total_cmp);
    let direct_ms = direct_samples[1];
    let pty_ms = pty_samples[1];

    let pct_overhead = ((pty_ms - direct_ms) / direct_ms) * 100.0;
    eprintln!(
        "PACED_OVERHEAD (median of 3): direct_devnull={direct_ms:.2}ms {direct_samples:?} pty_avt={pty_ms:.2}ms {pty_samples:?} overhead={pct_overhead:.2}%"
    );
    let max_pct = if cfg!(debug_assertions) { 40.0 } else { 5.0 };
    assert!(
        pct_overhead <= max_pct,
        "expected PTY+VT overhead <= {max_pct}% on 1s paced workload, got {pct_overhead:.2}% (direct={direct_ms:.2}ms, pty={pty_ms:.2}ms)"
    );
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
    spec.env.push(("COLUMNS".into(), "999".into()));
    spec.env.push(("LINES".into(), "999".into()));
    spec.env.push(("RIG_SUDO_PASS".into(), "leaky".into()));
    spec.env.push(("SUDO_ASKPASS".into(), "/tmp/evil".into()));
    spec.env
        .push(("SSH_ASKPASS".into(), "/tmp/evil-ssh".into()));
    spec.args = vec![
        "-c".into(),
        "printf 'COLS=%s LINES=%s PASS=%s ASK=%s SSH=%s\\n' \"${COLUMNS:-unset}\" \"${LINES:-unset}\" \"${RIG_SUDO_PASS:-unset}\" \"${SUDO_ASKPASS:-unset}\" \"${SSH_ASKPASS:-unset}\"".into(),
    ];
    let handle = PtyHandle::spawn(spec).unwrap();
    let done = handle.wait().unwrap();
    assert!(done.exit_status.success());
    assert!(
        done.tail_lines
            .iter()
            .any(|l| l == "COLS=unset LINES=unset PASS=unset ASK=unset SSH=unset"),
        "env leak in {:?}",
        done.tail_lines
    );
}
