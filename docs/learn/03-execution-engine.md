# Execution Engine

`rig-exec` executes every package-manager command through one pseudo-terminal and VT emulator pipeline. It builds only on [Domain and identity](02-domain-and-identity.md).

## Terminal snapshots

**The problem.** Parsing raw ANSI byte streams with regexes breaks on carriage-return redraws, cursor positioning, alternate screens, and wide Unicode characters.

**The concept.** A [`TerminalEmulator`](../reference/rig-exec.md#terminalemulator) consumes raw PTY bytes and produces an immutable **Terminal Snapshot** ([`TermSnapshot`](../reference/rig-core.md#termsnapshot)) containing styled [`TermCell`](../reference/rig-core.md#termcell) rows, [`TermCellAttrs`](../reference/rig-core.md#termcellattrs) flags, [`TermColor`](../reference/rig-core.md#termcolor) values, and [`TermCursor`](../reference/rig-core.md#termcursor) position. [`AvtEmulator`](../reference/rig-exec.md#avtemulator) backs this trait using `avt`.

**What it unlocks.** Decoupled rendering and chunk-invariant fixture replay (see [Record and replay PTY fixtures](../guides/record-and-replay-fixtures.md)).

## PTY engine

**The problem.** Blocking a PTY reader thread on a bounded UI channel stalls the child package manager. Closing the reader on a fixed timer after process exit drops trailing errors. Running separate code paths for interactive and non-interactive runs causes subtle drift.

**The concept.** The **PTY Engine** runs every transaction — interactive or not — through [`PtyHandle`](../reference/rig-exec.md#ptyhandle), configured by [`PtyCommandSpec`](../reference/rig-exec.md#ptycommandspec). It spawns the child in a real PTY sized to the UI pane (`TIOCSWINSZ`), sets `LC_ALL=C` and `LANG=C`, strips hardcoded `COLUMNS`/`LINES`, and launches a dedicated reader OS thread that updates [`AvtEmulator`](../reference/rig-exec.md#avtemulator) under a bounded lock and publishes coalesced snapshots over a `watch` channel.

- UI code controls input, resize, scrollback offset, and escalation cancel (`SIGINT` -> `SIGTERM` -> `SIGKILL`) through [`PtyController`](../reference/rig-exec.md#ptycontroller).
- The reader drains until `EIO`/EOF so delayed post-exit output is preserved in [`PtyCompletion`](../reference/rig-exec.md#ptycompletion).
- Spawn and runtime failures return [`PtyExecError`](../reference/rig-exec.md#ptyexecerror).

<details>
<summary>Aside: Why `watch` instead of `mpsc`?</summary>

A progress bar redrawing 500 times per second overwrites the same screen cells. A `watch` channel always retains the newest [`TermSnapshot`](../reference/rig-core.md#termsnapshot) and never blocks the producer, so PTY throughput stays within 2–5% of writing straight to `/dev/null` even if the UI stalls.

</details>

**What it unlocks.** Honest live progress rendering in [TUI and theming](06-tui-and-theming.md#embedded-terminal-and-progress).

## Progress signals and honesty

**The problem.** Timers, easing curves, and guessed percentages lie to users whenever a tool (`pacman`, `dnf5`, `apk`, `zypper`, `snap`) omits machine-readable progress.

**The concept.** A **Progress Signal** ([`ProgressSignal`](../reference/rig-core.md#progresssignal)) is either `Determinate` (backed by real observed counts, bytes, speed, or ETA) or **Indeterminate Progress** (`Indeterminate { label }`). [`ProgressState`](../reference/rig-core.md#progressstate) tracks five [`PhaseStep`](../reference/rig-core.md#phasestep) stages ([`PhaseKind`](../reference/rig-core.md#phasekind) with [`PhaseStatus`](../reference/rig-core.md#phasestatus)), deduplicated per-package [`PkgStep`](../reference/rig-core.md#pkgstep) transitions, and real throughput history.

Three invariants hold across every update:

1. With no new bytes, progress does not advance over time.
2. `finished_pkgs` never exceeds `total_pkgs` when `total_pkgs` is known.
3. Percentages and completed phases stay monotonic.

**What it unlocks.** Structured progress extractors in [Backends and safety](04-backends-and-safety.md).

## Lock detection

**The problem.** Two `rig` instances can race on cache/state files, and APT/RPM lockfiles exist on disk even when no process holds a lock.

**The concept.** An **Instance Lock** ([`InstanceLock`](../reference/rig-exec.md#instancelock)) acquires a non-blocking `flock(2)` on `$XDG_RUNTIME_DIR/rig/rig.lock` (failing with [`InstanceLockError`](../reference/rig-exec.md#instancelockerror) if another TUI owns it) and never unlinks the file on drop. For package managers, [`check_pacman_lock`](../reference/rig-exec.md#check_pacman_lock) inspects `/var/lib/pacman/db.lck` and `/proc`, while [`check_apt_locks`](../reference/rig-exec.md#check_apt_locks) and [`check_dnf_locks`](../reference/rig-exec.md#check_dnf_locks) delegate to [`check_fcntl_lock`](../reference/rig-exec.md#check_fcntl_lock) using POSIX `fcntl(F_GETLK)`. Results return [`LockStatus`](../reference/rig-core.md#lockstatus), including `Unknown` when unprivileged `EACCES` prevents reading the lockfile. `rig` never deletes `/var/lib/pacman/db.lck`.

**What it unlocks.** Honest pre-flight warnings and lock failure hints.

## Privilege isolation and askpass

**The problem.** Passing passwords via environment variables (`RIG_SUDO_PASS`) or argv leaks secrets to `/proc` and child processes, including untrusted AUR `PKGBUILD` builds.

**The concept.** [`detect_escalator`](../reference/rig-exec.md#detect_escalator) probes `$PATH` via [`find_in_path`](../reference/rig-exec.md#find_in_path) (or [`find_in_path_value`](../reference/rig-exec.md#find_in_path_value)) and returns [`EscalatorKind`](../reference/rig-exec.md#escalatorkind) (`DirectRoot`, `Sudo`, or `Doas`). [`has_cached_credentials`](../reference/rig-exec.md#has_cached_credentials) checks whether elevation can run without prompting.

When socket askpass is selected, [`AskpassSocketGuard`](../reference/rig-exec.md#askpasssocketguard) creates a `0700`/`0600` Unix-domain socket verified by `SO_PEERCRED` UID matching, paired with `rig --askpass-client` ([`run_askpass_client`](../reference/rig-exec.md#run_askpass_client)). [`build_elevated_pty_spec`](../reference/rig-exec.md#build_elevated_pty_spec) and [`try_build_elevated_pty_spec`](../reference/rig-exec.md#try_build_elevated_pty_spec) construct the elevated [`PtyCommandSpec`](../reference/rig-exec.md#ptycommandspec) or return [`ElevatorError`](../reference/rig-exec.md#elevatorerror). Askpass variables are always scrubbed from AUR helpers, `curl`, `flatpak`, and `snap`.

Next: [Backends and safety](04-backends-and-safety.md).
