# rig v2 (`rig-rs`) — Agent & Contributor Guide

`rig` v2 is a static-binary, cross-distro package manager TUI written in Rust (`edition = "2024"`, MSRV `1.88`).

## Workspace Architecture (5-Crate DAG)

```
rig (binary composition root: clap CLI, tokio runtime, 60fps loop, DEC ?2026, tracing, panic hook)
 ├── rig-tui       (pure TEA UI: AppState, update(), view(), KeyBinding registry, Theme, SearchEngine)
 ├── rig-backends  (Backend trait, Registry, QueryContext, atomic rkyv cache, distro backends [M2-M5])
 ├── rig-exec      (unified PTY+VT engine, instance flock, privilege isolation, lock detection)
 └── rig-core      (pure domain types, zero I/O, zero async: PkgKey, TxOp, AppliedChange, ByteSize, QueryAst, Config)
```

**Strict crate boundary:** `rig-tui` depends **only** on `rig-core` (and pure UI/matching crates). It must **never** import `std::fs`, `std::process`, `tokio::fs`, or any concrete backend crate. All I/O runs via `Effect` values executed by `rig`.

## Non-Negotiable Invariants

### 1. Honest UI & Real Data Only (`no-fake-data`, Brief §0.1)
- Every counter, progress bar, percentage, speed, ETA, package entry, and status must come from real system state or real process output.
- Never drive progress, percentages, ETAs, speeds, or sparklines from timers, easing curves, random numbers, or assumed durations.
- When a tool provides no structured progress stream (`pacman`, `dnf5` CLI), render an **indeterminate** indicator (spinner + elapsed wall time) paired with the live terminal pane — never an invented percentage.
- Any demo/mock data lives strictly in `#[cfg(test)]` or behind an explicit, non-default `demo` Cargo feature that prints a visible `"DEMO DATA"` banner. Release builds must never contain demo data.

### 2. Execution Engine (Brief §§5.1–5.4)
- **Single PTY + VT engine always:** Both interactive and non-interactive transactions flow through one PTY + VT emulator engine (`rig-exec`). Never parse progress by splitting raw PTY bytes on `\r`/`\n` with regexes.
- **Zero UI backpressure:** The dedicated PTY reader OS thread never blocks on bounded UI channels; it updates emulator state under a bounded lock and publishes coalesced snapshots via a `watch` channel.
- **Drain to `EIO`/EOF:** Never terminate PTY reading on a fixed post-exit millisecond timer; drain until `EIO`/EOF so trailing diagnostics are never lost.
- **Dynamic PTY sizing:** Initialize and resize (`TIOCSWINSZ`) the PTY to match the actual terminal pane; never hardcode `COLUMNS` in child environments.
- **Locale & color:** Pass `LC_ALL=C` and `LANG=C` for command output parsing while preserving `TERM=xterm-256color` / `COLORTERM=truecolor` when color is enabled. Explicitly pass `--color never` to `pacman` under `NO_COLOR` or monochrome mode (`pacman` ignores `NO_COLOR`).
- **Credential security (`F-01`):** Plaintext passwords in environment variables (`RIG_SUDO_PASS`) or argv are permanently banned. Never expose `SUDO_ASKPASS` or askpass socket paths to AUR helpers (`paru`/`yay`) or `makepkg`/`PKGBUILD` trees.

### 3. Package Manager Safety (Brief §6.2)
- **No partial upgrades on Arch:** Never run `pacman -Sy <pkg>`. Installs use `pacman -S --needed <repo/pkg>`; upgrades use full `pacman -Syu`.
- **Canonical package identity:** `(backend, repo, scope, name)` — never collapse overlapping repos or scopes.
- **Never auto-install** missing helper binaries or third-party repositories.
- **Protected packages & running kernel** require typing exact `CONFIRM` before removal.
- **Dry-run plan first:** Always compute and display a dry-run transaction plan before executing mutations.
- **Authoritative installed/update state:** Derive from `pacman -Q` and `checkupdates`/`pacman -Qu`, not `pacman -Sl` `[installed]` annotations.
- **Typed post-tx reconciliation:** Emit structured `AppliedChange { op: TxOp, key: PkgKey, ... }` values rather than string-prefix conventions.

### 4. Cache, Locks, & Terminal Hygiene
- **Cache (`rig-backends`):** Prefix `rkyv` catalog files with a 32-byte aligned header (`RIGCAT02`, schema version, arch/endian tag, length, flags). Always validate with `rkyv::access` (`bytecheck`) — never `access_unchecked`. Write via temp file in the same directory + `sync_all()` + atomic `rename(2)`.
- **Locks (`rig-exec`):** Never unlink the instance `flock` lockfile on release. Use POSIX `fcntl(F_GETLK)` for APT/RPM lock detection (those lockfiles exist even when unlocked). Never auto-delete `/var/lib/pacman/db.lck`.
- **Panic hook & `panic = "abort"`:** Under release `panic = "abort"`, `Drop` guards do not run on panic. A custom panic hook installed before entering alternate screen must execute `EndSynchronizedUpdate`, disable mouse capture, leave alternate screen, and disable raw mode first.
- **Banned crates (`deny.toml`):** `bincode`, `tui-textarea`, `tui-term`, `wezterm-term`, `portable-pty`, `directories-next`, `ptyprocess`, `fuzzy-matcher`, `alpm`, `rust-apt`.

## Commands & Quality Gates

```bash
# Format, lint, test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Static musl build (requires x86_64-unknown-linux-musl target)
cargo build --release --target x86_64-unknown-linux-musl

# Honesty scan & release binary check
./scripts/check-no-fake-data.sh
.agents/skills/no-fake-data/scripts/scan.sh

# Dependency & advisory gate (requires cargo-deny)
cargo deny check
```

## Milestone Status

- **Phase R:** Complete (`docs/phase-r/`).
- **M0 (Skeleton):** Workspace scaffold, `rig-core` foundational types/parsers, `rig-exec` instance `flock`, `rig-backends` `rkyv` header/validation, `rig-tui` theme system + 3-tab responsive shell + single-source keymap/help, `rig` CLI + 60 fps zero-idle-timer loop + panic hook, CI gates.
- **M1 (Exec engine):** Single PTY+VT engine (`avt` + `pty-process` behind `TerminalEmulator`), coalesced `watch` snapshot publishing, `TermPaneWidget`, sub-cell progress bars, `/proc` & `fcntl(F_GETLK)` lock detection, Unix-socket `SUDO_ASKPASS` (`SecretString`, `doas` PTY fallback), real `pacman -Si bash` fixture replay, and release overhead verification (`<= 5%`).
- **M2 (Arch backend — core & podman matrix verified):** `QueryContext` per-sync deduplication, `ArchBackend`, `NucleoSearchEngine`, TUI list/detail/confirm (`CONFIRM` protected guard)/password/summary flows, cache-first `rkyv` startup + background sync, headless CLI. Full install/remove/dry-run/protected-guard matrix verified in rootless `podman` (`archlinux:latest`, `pacman v7.1.0`) with real PTY fixtures under `tests/fixtures/pacman/`.
- **M3 (AUR backend — read-only verified; live AUR install pending):** `AurBackend` (`paru`/`yay`, lazy `-Qm`, on-demand `-Ssa`, `-Sia` detail, `needs_root: false`, askpass/secret env scrubbed, mixed native-before-AUR ordering). Verified read-only on CachyOS (`paru v2.2.1`; `yay v13.1.0` exit-code quirk handled).
- **M4 (`apt` backend — Debian 13 & Ubuntu 26.04 podman matrix + non-root `sudo` FIFO verified):** `AptBackend` (`dpkg-query`/`apt-cache`/`apt-mark`/`apt-get -s`, `APT::Status-Fd=3` via `0700`/`0600` FIFO, monotonic `AptStatusFdExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard, CLI dispatch). Fixed `[arch]` upgrade-detection bug; real PTY + `.statusfd` fixtures under `tests/fixtures/apt/`.
- **M5 (`dnf` backend — Fedora 45 `dnf5` podman matrix verified; `dnf4` unverified):** `DnfBackend` (`dnf5`/`dnf4` detection, `rpm -qa`, `dnf repoquery`, `dnf check-update`, native `--assumeno` solver plan with conflict extraction from stdout/stderr, honest indeterminate `DnfProgressExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard, CLI dispatch). Real PTY fixtures under `tests/fixtures/dnf5/`.
- **M6 (Polish, multi-backend CLI, security gates, & docs — complete):** Remove tab filter chips (`f`), dynamic `repo_w` column width, sync-generation staleness drop (`RT-23`), Arch partial-upgrade warning notice, lockfile failure hint, `HostBackends` strict `--backend`/`--source` scoping (`RT-20`), `list`, `search --aur`, zero-copy `rkyv` `__complete` (`RT-21`), symmetric `apt`/`dnf` CLI `install`/`remove`/`update` + protected `CONFIRM` guard, race-free `O_RDONLY | O_NONBLOCK` FIFO reader, `StreamLineEmitter` redraw dedup, `DirectRoot`/`DEBIAN_FRONTEND=noninteractive` env passthrough, `cargo deny check` + `cargo audit` passing, `docs/verification/SUDO-LOG.md` & `sudo-history.jsonl`, `README.md`, and `AGENTS.md`.
