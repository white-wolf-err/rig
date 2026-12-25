# Why rig Exists

This is the only page in the docs that explains why `rig` was built. Every other page states facts.

## The problems `rig` solves

Cross-distro package managers are fast on the command line, yet interactive wrappers routinely break down in six ways:

1. **Mangled output and progress bars.** Splitting raw PTY bytes on `\r` and `\n` turns every progress-bar redraw into a junk line, strips cursor movement, and evicts real errors from scrollback.
2. **Stalled child processes.** Sending every output event through a bounded UI channel blocks the PTY reader when the UI is busy, fills the kernel PTY buffer, and stalls the package manager itself.
3. **Dropped trailing diagnostics.** Closing the PTY reader on a fixed post-exit millisecond timer loses final errors and hook summaries.
4. **Fake progress.** Driving bars or ETAs from timers or assumed durations misleads the user when a CLI exposes no structured progress stream.
5. **Unsafe mutations.** Running partial upgrades (`pacman -Sy <pkg>`), collapsing same-named packages from different repos, mutating without a dry-run preview, or leaking plaintext passwords via environment variables breaks systems.
6. **Startup and search lag.** Spawning sequential subprocesses on startup and matching with naive substring scans feels sluggish next to the native tool.

## How `rig` solves them

`rig` is a single static-binary Rust workspace (`edition = "2024"`, MSRV `1.88`) organized as a strict 5-crate directed acyclic graph:

```text
rig            CLI, tokio runtime, 60 fps loop, DEC ?2026 sync updates, panic hook
├── rig-tui        Pure TEA UI (zero I/O, zero subprocess imports)
├── rig-backends   Backend trait, atomic rkyv caches, 8 distro/source backends
├── rig-exec       Unified PTY + VT engine, instance flock, lock detection, askpass
└── rig-core       Pure domain types (zero I/O, zero async)
```

Every layer has one responsibility:

- `rig-core` defines pure data structures with zero I/O and zero async dependencies.
- `rig-exec` owns one pseudo-terminal plus VT emulator engine for both interactive and non-interactive commands.
- `rig-backends` wraps host package managers behind a uniform trait and validates binary catalog caches.
- `rig-tui` implements a pure Elm-architecture state machine that emits side-effect descriptions instead of calling the OS.
- `rig` is the composition root that connects CLI parsing, the Tokio runtime, config persistence, logging, and terminal cleanup.

<details>
<summary>Aside: Why wrap CLIs in a PTY instead of linking libalpm or libapt-pkg?</summary>

Linking C/C++ libraries (`alpm`, `rust-apt`, `libdnf5`) ties the binary to host SONAME versions, breaks static `musl` builds, and forces license and ABI coupling across distros. Wrapping the host CLI inside a PTY lets one static binary run across Arch, Debian, Ubuntu, Fedora, Rocky, Alpine, and openSUSE while preserving exact native resolver and hook behavior.

</details>

## What it unlocks

Start at [Domain and identity](02-domain-and-identity.md) to learn the pure types every other crate shares.
