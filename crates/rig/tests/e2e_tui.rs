use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::time::{Duration, Instant};

use rig_exec::{PtyCommandSpec, PtyHandle};
use tempfile::TempDir;

#[test]
fn compiled_binary_tui_starts_renders_handles_keys_resizes_and_restores_cleanly() {
    let bin = env!("CARGO_BIN_EXE_rig");
    let xdg = TempDir::new().expect("temp xdg");
    let cfg_dir = xdg.path().join("config").join("rig");
    let state_dir = xdg.path().join("state").join("rig");
    let cache_dir = xdg.path().join("cache").join("rig");
    let runtime_dir = xdg.path().join("run");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runtime_dir)
        .unwrap();
    // Silence missing-source startup prompt so the test exercises the main workspace cleanly.
    fs::write(
        cfg_dir.join("config.toml"),
        "[general]\ntheme = \"tokyo-night\"\nignore_missing_aur_helper = true\nignore_missing_flatpak = true\n",
    )
    .unwrap();

    let mut spec = PtyCommandSpec::new(bin).size(100, 30);
    spec.env.push((
        "XDG_CONFIG_HOME".to_owned(),
        xdg.path().join("config").to_string_lossy().into_owned(),
    ));
    spec.env.push((
        "XDG_STATE_HOME".to_owned(),
        xdg.path().join("state").to_string_lossy().into_owned(),
    ));
    spec.env.push((
        "XDG_CACHE_HOME".to_owned(),
        xdg.path().join("cache").to_string_lossy().into_owned(),
    ));
    spec.env.push((
        "XDG_RUNTIME_DIR".to_owned(),
        runtime_dir.to_string_lossy().into_owned(),
    ));
    spec.env
        .push(("COLORTERM".to_owned(), "truecolor".to_owned()));
    spec.env
        .push(("TERM".to_owned(), "xterm-256color".to_owned()));

    let (raw_tx, mut raw_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let handle = PtyHandle::spawn_with_raw_tap(spec, Some(raw_tx)).expect("spawn rig TUI");
    let ctrl = handle.controller();
    let snap_rx = handle.subscribe_snapshots();

    // Wait up to 3s for first rendered frame containing `rig` and `Install`.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_frame = false;
    let mut last_text = String::new();
    while Instant::now() < deadline {
        let snap = snap_rx.borrow().clone();
        let text = snap.plain_lines().join("\n");
        if text.contains("rig") && text.contains("Install") {
            saw_frame = true;
            break;
        }
        last_text = text;
        std::thread::sleep(Duration::from_millis(25));
    }
    if !saw_frame {
        let mut raw = Vec::new();
        while let Ok(chunk) = raw_rx.try_recv() {
            raw.extend_from_slice(&chunk);
        }
        panic!(
            "TUI did not render initial header/tabs within 3s\n--- screen ---\n{last_text}\n--- raw ---\n{}",
            String::from_utf8_lossy(&raw)
        );
    }

    // Exercise help modal (`?`), close (`Esc`), resize, search (`/` + `Esc`), then quit (`q`).
    ctrl.write_input(b"?").expect("open help");
    std::thread::sleep(Duration::from_millis(120));
    let help_text = snap_rx.borrow().plain_lines().join("\n");
    assert!(
        help_text.contains("Help & Keybindings"),
        "help modal missing:\n{help_text}"
    );

    ctrl.write_input(b"\x1b").expect("close help");
    std::thread::sleep(Duration::from_millis(80));
    ctrl.resize(120, 40).expect("resize");
    std::thread::sleep(Duration::from_millis(100));
    ctrl.write_input(b"/bash\x1b").expect("search and blur");
    std::thread::sleep(Duration::from_millis(80));
    ctrl.write_input(b"q").expect("quit");

    let completion = handle.wait().expect("wait rig exit");
    assert_eq!(
        completion.exit_status.code(),
        Some(0),
        "expected clean exit 0"
    );

    let mut raw = Vec::new();
    while let Ok(chunk) = raw_rx.try_recv() {
        raw.extend_from_slice(&chunk);
    }
    let raw_s = String::from_utf8_lossy(&raw);
    assert!(raw_s.contains("\x1b[?2026l"), "missing DEC ?2026 end");
    assert!(raw_s.contains("\x1b[?1049l"), "missing leave alt screen");
    assert!(raw_s.contains("\x1b[?1000l"), "missing disable mouse");
    assert!(
        raw_s.contains("\x1b[?2004l"),
        "missing disable bracketed paste"
    );
    assert!(raw_s.contains("\x1b]9;4;0\x1b\\"), "missing OSC 9;4 clear");
}
