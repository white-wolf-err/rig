# rig — Agent & Contributor Guide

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
# Format, lint, test, bench
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench -p rig-exec --bench vt_replay -- --noplot
cargo bench -p rig-backends --bench cache_load -- --noplot
cargo bench -p rig-tui --bench search_100k -- --noplot

# Static musl build (requires x86_64-unknown-linux-musl target)
cargo build --release --target x86_64-unknown-linux-musl

# Dependency & advisory gate (requires cargo-deny & cargo-audit)
cargo deny check
cargo audit
```

## Milestone Status

- **M0 (Skeleton):** Workspace scaffold, `rig-core` foundational types/parsers, `rig-exec` instance `flock`, `rig-backends` `rkyv` header/validation, `rig-tui` theme system + 3-tab responsive shell + single-source keymap/help, `rig` CLI + 60 fps zero-idle-timer loop + panic hook, CI gates.
- **M1 (Exec engine):** Single PTY+VT engine (`avt` + `pty-process` behind `TerminalEmulator`), coalesced `watch` snapshot publishing, `TermPaneWidget`, sub-cell progress bars, `/proc` & `fcntl(F_GETLK)` lock detection, Unix-socket `SUDO_ASKPASS` (`SecretString`, `doas` PTY fallback), real `pacman -Si bash` fixture replay, and release overhead verification (`<= 5%`).
- **M2 (Arch backend — core & podman matrix verified):** `QueryContext` per-sync deduplication, `ArchBackend`, `NucleoSearchEngine`, TUI list/detail/confirm (`CONFIRM` protected guard)/password/summary flows, cache-first `rkyv` startup + background sync, headless CLI. Full install/remove/dry-run/protected-guard matrix verified in rootless `podman` (`archlinux:latest`, `pacman v7.1.0`) with real PTY fixtures under `tests/fixtures/pacman/`.
- **M3 (AUR backend — read-only verified; live AUR install pending):** `AurBackend` (`paru`/`yay`, lazy `-Qm`, on-demand `-Ssa`, `-Sia` detail, `needs_root: false`, askpass/secret env scrubbed, mixed native-before-AUR ordering). Verified read-only on CachyOS (`paru v2.2.1`; `yay v13.1.0` exit-code quirk handled).
- **M4 (`apt` backend — Debian 13 & Ubuntu 26.04 podman matrix + non-root `sudo` FIFO verified):** `AptBackend` (`dpkg-query`/`apt-cache`/`apt-mark`/`apt-get -s`, `APT::Status-Fd=3` via `0700`/`0600` FIFO, monotonic `AptStatusFdExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard, CLI dispatch). Fixed `[arch]` upgrade-detection bug; real PTY + `.statusfd` fixtures under `tests/fixtures/apt/`.
- **M5 (`dnf` backend — Fedora 45 `dnf5` podman matrix verified; `dnf4` unverified):** `DnfBackend` (`dnf5`/`dnf4` detection, `rpm -qa`, `dnf repoquery`, `dnf check-update`, native `--assumeno` solver plan with conflict extraction from stdout/stderr, honest indeterminate `DnfProgressExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard, CLI dispatch). Real PTY fixtures under `tests/fixtures/dnf5/`.
- **M6 (Polish, multi-backend CLI, security gates, & docs — complete):** Remove tab filter chips (`f`), horizontal `Filter [h/l]` chips, dynamic `repo_w` column width, sync-generation staleness drop (`RT-23`), Arch partial-upgrade warning notice, lockfile failure hint, `HostBackends` strict `--backend`/`--source` scoping (`RT-20`), `list`, `search --aur`, zero-copy `rkyv` `__complete` (`RT-21`), symmetric `apt`/`dnf` CLI `install`/`remove`/`update` + protected `CONFIRM` guard, race-free `O_RDONLY | O_NONBLOCK` FIFO reader, `StreamLineEmitter` redraw dedup, `DirectRoot`/`DEBIAN_FRONTEND=noninteractive` env passthrough, `cargo deny check` + `cargo audit` passing, `README.md`, and `AGENTS.md`.
- **M6.1 (Hardening, full config/runtime wiring, benches, & final 4-distro matrix — complete):**
  - `rig-core` / `rig-exec`: SI compact byte formatting (`RT-28`) + exact decimal parsing; `reconcile_installed` clearing `foreign`/`has_update`; consistent `size:` operator semantics & stronger `proptest`s; monotonic `ProgressState` + interleaved `proptest` (`RT-07`); `LockStatus::Unknown` honest reporting, exact `comm`/fd lock matching (`F-23`), pure-Rust `fcntl_lock` test, `O_NOFOLLOW` lock/askpass/transcript hardening (`0600`); PTY exit-gated signaling, `Drop` `SIGKILL` grace, `COLUMNS`/`LINES` filtering inside `spec.env`, `max(exited_at, last_bytes_at)` silence timer; `DirectRoot` env passthrough, timed credential probes, `poll()` askpass server (`break` inside UID match) + `Zeroizing` bounded `SO_PEERCRED` client (`RT-17`/`RT-18`); `O(1)` `total_rows_fast` + bounded `line_at` tail.
  - `rig-backends`: `derive_applied_changes` (`F-03`/`RT-26`), `build_tx_commands` split (never drops `to_remove`), `O(1)` Arch reconcile, `expac` cancel propagation, `PacmanProgressExtractor` single+multi-pkg/hooks tracking, `AurBackend` `-Qm`/`-Qe` dedup + `-Qi` fallback, `AptBackend` positional `$1` `[ -p "$1" ] || exit 1` FIFO + canonical `"apt"` repo + `pmconffile:` warning + `Provides`/`Replaces` + error propagation, `DnfBackend` `Dnf4`/`Dnf5` branching + header-aware `parse_dnf_info` + exit 100, `NamedTempFile` + parent dir `sync_all` + zero double-buffer `AlignedVec` cache.
  - `rig-tui`: `DetailOverlay` Wide guard + overlay scrolling, `PasswordBuffer` (`Zeroizing<String>`, redacted `Debug`), `[keys]` `Keymap` overrides, `[search]` `smart_case`/`normalize_latin`, pure `ThemeOverride`/`resolve_custom_theme`, `AppState::apply_config`, Brief §7.4 Progress (phase stepper, pkg/byte bars, real `speed_history` sparkline) & Summary (counts/sizes/failed pkgs, conditional `r`, `l` full-log toggle, double-confirm `c`), mouse wheel/click routing, `SearchEngine` chip filtering, canonical `PkgKey` `UpdatesRefreshed`, cached `queue_size_cache`, CJK-safe search horizontal scroll, 43 tests + 12 snapshot tests (`ThemeId::Terminal` default preserved).
  - `rig`: Multi-backend TUI/CLI/cache/completion across Arch/APT/DNF, `AppliedChange` reconciliation, live `APT::Status-Fd=3` progress in CLI & TUI, stdin forwarding, `AskpassMode::Pty`/`Socket` honoring, custom theme TOML loader + atomic `SaveTheme`, `SIGTERM`/`SIGHUP` bounded cancel, `LockDecision::Warn` on unprivileged `EACCES`, separated `pm_interactive` vs `pty_interactive` (fixing `apt-get remove --yes` stall under `AskpassMode::Pty`), tracked `scripts/scan-no-fake-data.sh`, hardened `check-no-fake-data.sh` & `.github/workflows/ci.yml` (`msrv` `1.88`, `cargo-audit`, positive `ldd`), and 3 `criterion` benchmarks. Verified `139` workspace tests + 13-step 4-distro (`archlinux:latest`, `debian:stable`, `ubuntu:latest`, `fedora:latest`) + `debian-nonroot-sudo` `podman` matrix (`OVERALL_MATRIX_EXIT=0`).
  - **Still `UNVERIFIED` (honestly documented):** `dnf4` runtime/fixtures (Fedora 45 ships `dnf5`), live AUR install (`paru`/`yay` mutation avoided on host), and `pmconffile:` live APT capture.
- **M6.2 & M7 expansion (complete & 7-distro verified):**
  - **Perf/security/hygiene:** Pruned unused Cargo features (`tokio::{fs,io-util}`, `pty-process::async`, `ratatui::{macros,underline-color}`, redundant `rig-tui -> nucleo-matcher`), cutting locked deps from 323 → 252; `crc32fast` SIMD CRC32 (`load_catalog_validated` 16.59 ms, −56.3%; `with_validated_archive_zerocopy` 8.39 ms, −74.4%); lazy Tokio startup (`--askpass-client`, `completions`, `__complete`); unified `rig_exec::find_in_path` (`EXEC_OK`, empty-`PATH` skip); `#![forbid(unsafe_code)]` on `rig`; `rig.log` rotation (> 5 MiB); enriched `BackendError` + exit-code mapping; `SourceStamp` fixes (Arch `local/*/desc` aggregate + `/etc/pacman.conf`, APT `extended_states`/`.sources`/`preferences.d`, RPM `rpmdb.sqlite-wal/-shm`); `SearchEngine` scratch-buffer reuse + tab bitsets; bounded 512-entry `detail_cache`; bracketed paste protection (`Msg::Paste`); `OSC 9;4` progress bar (`terminal_progress`, cleared on exit/panic); `OSC 52` clipboard copy (`y`/`Y`, `terminal_osc52`); complete `encode_key_for_pty` (`Alt`, `Shift+Tab`, `Ins`, `PgUp/Dn`, `F1..F12`) + `Ansi16` RGB downgrade; custom-theme WCAG contrast warnings; unknown `config.toml` key warnings + `R` reload.
  - **Missing-source UX & AUR helper selection:** `SourceStatus` header badges (`aur:paru`/`aur:yay`/`aur:missing`/`aur:off` on Arch only; `flatpak`/`flatpak:missing` on Linux), interactive missing-source modal (`y` Install / `n` Not now / `i` Ignore forever saved to `config.toml`), CLI interactive prompt on `--aur` missing, AUR helper picker (TUI `A`, CLI `--aur-helper` & `rig config aur-helper`), and distro-aware help/completions hiding `exec` everywhere and AUR off non-Arch.
  - **CLI & backends:** Added `rig doctor [--json]`, `rig config path|init|check|edit|aur-helper`, `rig clean [--cache|--orphans|--dry-run]`, `rig files`, `rig owns`, `rig export [--explicit]`, `rig history [--json]`, `--backends --json`, stdin `-` for `install`/`remove`, `history.jsonl` + `active_run.json` crash recovery, `dnf5 check-upgrade --json`, `pacman-conf` reads (`DBPath`/`HoldPkg`/`IgnorePkg`/`DownloadUser`), APT phased-update / reboot-required helpers, **`ApkBackend` (`apk-tools 3.0.12`)**, and **`ZypperBackend` (`--xmlout` with `<install-summary>` byte totals & exit codes `100`–`106`)**.
  - **Verified (221 workspace/snapshot/E2E tests, 0 warnings, `cargo deny check`, `cargo audit --no-fetch`, `check-no-fake-data.sh`, `ldd` statically linked):**
    - Compiled-binary `e2e_tui` PTY test (startup, `?` help, resize, search, clean exit 0, `DEC ?2026l`, `?1049l`, `?1000l`, `?2004l`, `OSC 9;4;0`).
    - **7-distro live `podman` matrix passed:** `archlinux:latest` (multi-pkg `-Syu`/install/remove, `files`/`owns`/`export`/`clean`/`history`, missing `aur`/`flatpak`), `debian:stable` (fancy bottom bar, zero `[status]` spam, live `pmconffile:` capture!), `ubuntu:latest` (non-root **`sudo-rs 0.2.13-0ubuntu1.3`**!), `fedora:latest` (`dnf5 5.4.10.0`), `rockylinux:9` (**`dnf4 4.14.0`** — all 5 `UNVERIFIED` markers cleared!), `alpine:latest` (`apk-tools 3.0.12-r0` + multi-line conflict errors), and `opensuse/tumbleweed:latest` (`zypper 1.14.103` XML dry-run byte totals + install/files/owns/remove).
    - **Still `UNVERIFIED` / deferred (honestly documented):** live AUR build/install capture (`aur.rs:1216`, avoided mutating host), live Flatpak install mutation, live `snapd` PTY capture (`snap` absent on host/containers), `zypper lu` exit-7 warning during `zypper remove`, `aarch64` build CI, and optional `libghostty-vt` / `cargo-fuzz` / `cargo-mutants` / `run0` / Landlock / packaging workflows.
- **Production structuring & polish (complete):**
  - **Modularized giant source files (Rust 2024 layout, no `mod.rs`):** split `view.rs` -> `view/{chrome,list,detail,modals,tests}.rs`, `update.rs` -> `update/{actions,modals,tests}.rs`, `catalog_service.rs` -> `catalog_service/{complete,statusfd,tx,tests}.rs`, and `runtime.rs` -> `runtime/{catalog_loads,exec,tests}.rs`.
  - **Lazy full AUR & Flatpak catalogs:** `aur-catalog.rkyv` (`ETag`/`304`, real byte bar, offline/cutoff stale-cache fallback) and `flatpak-catalog.rkyv` (`--system` + `--user` scopes preserved, `--cached` fast path + live refresh + offline fallback); `ChipFilter::Flatpak` right after `AUR` on `Tab::Install` with duplicate `Repo("aur")`/`Repo("flatpak")` chips hidden; `r` refreshes active lazy catalog.
  - **`PKGBUILD` review/diff & `SnapBackend`:** added `AurBackend::fetch_pkgbuild` (`-Gp --`, scrubbed env, `validate_aur_pkg_name`), `$XDG_STATE_HOME/rig/pkgbuilds/` `0700`/`0600` `O_NOFOLLOW` baseline storage, pure bounded LCS unified diff & factual shell-pattern notes (`pkgbuild.rs`), opt-in `general.pkgbuild_review` (`false` by default — skips review UI/warnings unless enabled; when `true`, `Enter`/`i` in `Confirm` gates each AUR target and `v` opens the viewer while preserving `Confirm` underneath); added opportunistic `SnapBackend` (`snap.rs`, `--classic` confinement detection + warning, protected base snaps, `needs_root: true`, honest indeterminate progress, `Snap` chip, `--backend snap`/`--all` CLI routing). Fixed `rt04` POSIX `dash` `SIGHUP` race by installing `trap '' HUP` before fork.
  - **Non-TUI completions (`rig __complete`):** recognizes `--backend`/`--source` (incl. `=`), `--flatpak`, `aur/`, `flatpak/`, `--all`; streams validated `aur-catalog.rkyv` (131k+) and `flatpak-catalog.rkyv` (3.4k+ unique IDs) with zero network/subprocess calls and no 200-item cap for remote-backed scopes while keeping `remove`/`files` installed-only.
  - **UX & CLI polish:** pretty TTY-colored CLI plans (hiding `(dry-run)` unless `--dry-run`), default-`Y` confirm (`CONFIRM` still required for protected removals), two-column tiled `Selected Packages` (up to 12 visible entries), distinct Install/Remove/Upgrade markers, `c` deselect-all, `rig history` UTC timestamps, `active_run.json` across CLI+TUI, `rig doctor` reports `aur-catalog.rkyv` & `flatpak-catalog.rkyv` status, `GPL-3.0-or-later` `LICENSE`, `CHANGELOG.md`, removed `docs/`, `.scratch/`, `.agents/`, and unused fixture `.timing` files, cleaned `deny.toml`, CI doc-test + release `nucleo_100k` gates, refreshed `README.md`.
