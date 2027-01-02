use super::*;

/// Active `APT::Status-Fd=3` FIFO reader handle shared by CLI and TUI execution paths.
pub struct StatusFdSession {
    pub fifo_path: PathBuf,
    pub rx: watch::Receiver<ProgressState>,
    _dir: TempDir,
    done: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl StatusFdSession {
    /// Signals the reader thread to exit after draining buffered bytes and joins it.
    pub fn finish(mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StatusFdSession {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

/// Creates a private `0700` temp dir containing a `0600` FIFO for `APT::Status-Fd=3` (`D-02` / `RT-11`).
pub fn create_status_fd_fifo() -> io::Result<(TempDir, PathBuf)> {
    let dir = Builder::new()
        .prefix("rig-apt-fifo-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let dir_file = File::open(dir.path())?;
    mknodat(
        &dir_file,
        "status.fifo",
        FileType::Fifo,
        Mode::from_raw_mode(0o600),
        0,
    )
    .map_err(io::Error::from)?;
    let fifo_path = dir.path().join("status.fifo");
    Ok((dir, fifo_path))
}

pub(super) fn process_statusfd_chunk(
    pending: &mut Vec<u8>,
    chunk: &[u8],
    extractor: &mut AptStatusFdExtractor,
    state: &mut ProgressState,
) -> bool {
    pending.extend_from_slice(chunk);
    let mut changed = false;
    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes[..pos]);
        extractor.observe_status_line(&line, state);
        while let Some(w) = extractor.take_warning() {
            state.push_warning(w);
        }
        changed = true;
    }
    changed
}

/// Spawns a non-blocking `O_RDONLY | O_NONBLOCK` reader on a private `APT::Status-Fd=3` FIFO
/// and publishes extracted `ProgressState` updates over a coalesced `watch` channel.
pub fn spawn_apt_statusfd_session() -> io::Result<StatusFdSession> {
    let (dir, fifo_path) = create_status_fd_fifo()?;
    let reader_fd = rustix::fs::open(
        &fifo_path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let mut reader_file = File::from(reader_fd);
    let done = Arc::new(AtomicBool::new(false));
    let reader_done = Arc::clone(&done);
    let initial = ProgressState::new(None);
    let (tx, rx) = watch::channel(initial.clone());

    let reader = std::thread::Builder::new()
        .name("rig-apt-statusfd".to_owned())
        .spawn(move || {
            let mut extractor = AptStatusFdExtractor::default();
            let mut state = initial;
            let mut buf = [0u8; 4096];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match reader_file.read(&mut buf) {
                    Ok(0) => {
                        if reader_done.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Ok(n) => {
                        if process_statusfd_chunk(
                            &mut pending,
                            &buf[..n],
                            &mut extractor,
                            &mut state,
                        ) {
                            let _ = tx.send(state.clone());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if reader_done.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !pending.is_empty() {
                let line = String::from_utf8_lossy(&pending);
                extractor.observe_status_line(&line, &mut state);
                while let Some(w) = extractor.take_warning() {
                    state.push_warning(w);
                }
                let _ = tx.send(state);
            }
        })?;

    Ok(StatusFdSession {
        fifo_path,
        rx,
        _dir: dir,
        done,
        reader: Some(reader),
    })
}

pub(super) fn print_statusfd_warnings_only(
    state: &ProgressState,
    seen_warnings: &mut BTreeSet<String>,
    at_line_start: &mut bool,
) {
    let mut new_warnings = Vec::new();
    for w in &state.warnings {
        if seen_warnings.insert(w.to_string()) {
            new_warnings.push(w.to_string());
        }
    }
    if new_warnings.is_empty() {
        return;
    }
    if !*at_line_start {
        let _ = writeln!(io::stdout());
        let _ = io::stdout().flush();
        *at_line_start = true;
    }
    let mut err = io::stderr().lock();
    for w in new_warnings {
        let _ = writeln!(err, "warning: {w}");
    }
    let _ = err.flush();
}

pub(super) fn enable_apt_fancy_progress(cmd: &mut CommandSpec) {
    if cmd.program.ends_with("apt-get") {
        cmd.args.insert(0, "-o".to_owned());
        cmd.args.insert(1, "Dpkg::Progress-Fancy=1".to_owned());
    }
}

pub(super) fn print_statusfd_milestone(
    state: &ProgressState,
    last_label: &mut String,
    seen_warnings: &mut BTreeSet<String>,
    is_remove: bool,
) {
    for w in &state.warnings {
        if seen_warnings.insert(w.to_string()) {
            let _ = writeln!(io::stderr(), "warning: {w}");
        }
    }
    let mut parts = Vec::new();
    for phase in &state.phases {
        let phase_label = if is_remove && phase.kind == rig_core::PhaseKind::Install {
            "Remove"
        } else {
            phase.kind.label()
        };
        match &phase.status {
            PhaseStatus::Active(ProgressSignal::Determinate {
                done,
                total,
                speed_bps,
                eta_secs,
                ..
            }) if *total > 0 => {
                let pct = ((*done).min(*total) as f64 / *total as f64 * 100.0).round() as u32;
                let mut extra = String::new();
                if let Some(spd) = speed_bps {
                    extra.push_str(&format!(
                        " {}/s",
                        format_bytes_iec(rig_core::ByteSize(*spd))
                    ));
                }
                if let Some(eta) = eta_secs {
                    extra.push_str(&format!(" ETA {eta}s"));
                }
                parts.push(format!("{phase_label}: {pct}%{extra}"));
            }
            PhaseStatus::Active(ProgressSignal::Indeterminate { label }) => {
                parts.push(format!("{phase_label}: {label}"));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return;
    }
    let summary = parts.join(" | ");
    if summary != *last_label {
        *last_label = summary.clone();
        let _ = writeln!(io::stderr(), "[status] {summary}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn statusfd_fifo_session_streams_progress_and_formats_milestones() {
        let mut session = spawn_apt_statusfd_session().expect("spawn fifo session");
        let fifo = session.fifo_path.clone();
        let writer = std::thread::spawn(move || {
            let mut f = OpenOptions::new().write(true).open(&fifo).unwrap();
            writeln!(f, "dlstatus:1:50.0000:Retrieving file 1 of 2").unwrap();
            writeln!(f, "pmstatus:figlet:67.0000:Installing figlet").unwrap();
            write!(f, "pmstatus:figlet:100.0000:Installed figlet").unwrap();
            f.flush().unwrap();
        });

        let mut observed_figlet = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout_at(deadline, session.rx.changed()).await {
                Ok(Ok(())) => {
                    let st = session.rx.borrow().clone();
                    if st.pkgs.keys().any(|k| k.name.as_str() == "figlet") {
                        observed_figlet = true;
                        break;
                    }
                }
                _ => break,
            }
        }
        writer.join().expect("fifo writer thread");
        let mut rx_after = session.rx.clone();
        session.finish();
        assert!(observed_figlet, "expected FIFO reader to extract figlet");
        let final_state = rx_after.borrow_and_update().clone();
        assert!(
            final_state.pkgs.keys().any(|k| k.name.as_str() == "figlet"),
            "expected final state to include figlet: {final_state:?}"
        );

        let mut apt_cmd = CommandSpec {
            program: "/usr/bin/apt-get".to_owned(),
            args: vec!["install".to_owned(), "-y".to_owned(), "figlet".to_owned()],
            env: Vec::new(),
            needs_root: true,
        };
        enable_apt_fancy_progress(&mut apt_cmd);
        assert_eq!(&apt_cmd.args[..2], &["-o", "Dpkg::Progress-Fancy=1"]);

        let mut pacman_cmd = CommandSpec {
            program: "/usr/bin/pacman".to_owned(),
            args: vec!["-S".to_owned(), "figlet".to_owned()],
            env: Vec::new(),
            needs_root: true,
        };
        enable_apt_fancy_progress(&mut pacman_cmd);
        assert_eq!(pacman_cmd.args, vec!["-S", "figlet"]);

        // Exercise milestone & warning formatting across determinate and indeterminate phases.
        let mut st = ProgressState::new(Some(1));
        st.push_warning("dpkg warning test");
        if let Some(p) = st
            .phases
            .iter_mut()
            .find(|p| p.kind == rig_core::PhaseKind::Install)
        {
            p.status = PhaseStatus::Active(ProgressSignal::Determinate {
                done: 1,
                total: 2,
                bytes_done: None,
                bytes_total: None,
                speed_bps: Some(1024),
                eta_secs: Some(3),
            });
        }
        let mut seen = BTreeSet::new();
        let mut last = String::new();
        print_statusfd_milestone(&st, &mut last, &mut seen, true);
        assert!(last.contains("Remove: 50%"));
        assert!(last.contains("ETA 3s"));
        assert!(seen.contains("dpkg warning test"));

        // Switching is_remove to false labels Install instead of Remove.
        print_statusfd_milestone(&st, &mut last, &mut seen, false);
        assert!(last.contains("Install: 50%"));

        // Indeterminate phase branch.
        if let Some(p) = st
            .phases
            .iter_mut()
            .find(|p| p.kind == rig_core::PhaseKind::Download)
        {
            p.status = PhaseStatus::Active(ProgressSignal::Indeterminate {
                label: "fetching".into(),
            });
        }
        print_statusfd_milestone(&st, &mut last, &mut seen, false);
        assert!(last.contains("Download: fetching"));

        // Duplicate milestone & already-seen warning are no-ops.
        let prev = last.clone();
        print_statusfd_milestone(&st, &mut last, &mut seen, false);
        assert_eq!(last, prev);

        let mut at_start = false;
        print_statusfd_warnings_only(&st, &mut seen, &mut at_start);
        assert!(!at_start);

        print_statusfd_warnings_only(&st, &mut BTreeSet::new(), &mut at_start);
        assert!(at_start);
    }
}
