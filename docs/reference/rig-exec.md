# `rig-exec` Exports Reference

Hand-written entry for every public export in `crates/rig-exec/src/lib.rs` (`#![forbid(unsafe_code)]`).

## Privilege isolation and askpass

### `AskpassSocketGuard`
- RAII guard owning a private `0700`/`0600` Unix-domain askpass socket with `SO_PEERCRED` UID verification.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `ElevatorError`
- Error returned when privilege escalation tooling is missing or socket/command setup fails.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `EscalatorKind`
- Detected elevation mode (`DirectRoot`, `Sudo`, `Doas`).
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `build_elevated_pty_spec`
- Wraps a command into an elevated [`PtyCommandSpec`](#ptycommandspec) using the detected escalator.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `detect_escalator`
- Selects `DirectRoot`, `Sudo`, or `Doas` respecting `EscalatorMode`.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `find_in_path`
- Searches `$PATH` for an executable file (`EXEC_OK`), skipping empty segments.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `find_in_path_value`
- Same lookup logic as [`find_in_path`](#find_in_path) against an explicit `PATH` value (pure/testable).
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `has_cached_credentials`
- Timed probe checking whether `sudo`/`doas` can elevate without prompting.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `run_askpass_client`
- Client entry invoked by `rig --askpass-client` to fetch a `Zeroizing` password over the askpass Unix socket.
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `try_build_elevated_pty_spec`
- Fallible variant of [`build_elevated_pty_spec`](#build_elevated_pty_spec) returning [`ElevatorError`](#elevatorerror).
- Learn: [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

## Instance and package-manager locks

### `InstanceLock`
- Advisory non-blocking `flock(2)` guard preventing concurrent interactive `rig` TUI sessions; never unlinks the lockfile on drop.
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `InstanceLockError`
- Error returned when another instance holds the lock or the lockfile cannot be opened (`O_NOFOLLOW`).
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `check_apt_locks`
- Checks APT/dpkg frontend and archive lockfiles via [`check_fcntl_lock`](#check_fcntl_lock).
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `check_dnf_locks`
- Checks RPM/DNF transaction lockfiles via [`check_fcntl_lock`](#check_fcntl_lock).
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `check_fcntl_lock`
- Probes an advisory POSIX byte-range lock using `fcntl(F_GETLK)` without modifying or deleting the file.
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `check_pacman_lock`
- Inspects `/var/lib/pacman/db.lck` and `/proc` without ever deleting the lockfile.
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

## PTY engine

### `PtyCommandSpec`
- Builder describing child program, args, env, initial PTY size, scrollback limit, `no_color`, and `scrub_askpass_env`.
- Learn: [PTY engine](../learn/03-execution-engine.md#pty-engine).

### `PtyCompletion`
- Final process outcome returned after draining the PTY to `EIO`/EOF (exit status, interrupt flag, tail lines, final snapshot, transcript error).
- Learn: [PTY engine](../learn/03-execution-engine.md#pty-engine).

### `PtyController`
- Non-blocking handle for writing input, resizing (`TIOCSWINSZ`), setting scroll offset, reading snapshots, and escalating cancel signals.
- Learn: [PTY engine](../learn/03-execution-engine.md#pty-engine).

### `PtyExecError`
- Error returned on PTY allocation, spawn, resize, or wait failure.
- Learn: [PTY engine](../learn/03-execution-engine.md#pty-engine).

### `PtyHandle`
- Owns the spawned child process and reader OS thread; call `wait()` after subscribing to snapshots.
- Learn: [PTY engine](../learn/03-execution-engine.md#pty-engine).

## VT emulator

### `AvtEmulator`
- Default [`TerminalEmulator`](#terminalemulator) implementation backed by `avt` with bounded finalized scrollback.
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).

### `TerminalEmulator`
- Trait abstracting raw byte feeding, resizing, and immutable snapshot extraction.
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).
