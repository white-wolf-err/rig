# Changelog

All notable changes to `rig` are documented in this file.

## 1.4.0 — 2027-01-02

### Added
- **Structured JSON export manifests (`rig export`):** Exports explicit-only installed packages by default as a `rig-export` (`schema: 1`) JSON manifest containing distro metadata (`id`, `id_like`, `family`, `native_backend`), selection metadata, honest `notes`, and categorized buckets (`native`, `aur`, `flatpak` keeping `system`/`user` scope and origin remote without runtimes, `snap`, tracked local `local_apps` AppImages/tarballs with `source_path` and `sha256`, and non-repo `manual` packages). Supports `--explicit`, `--include-deps` (`--deps`), `--no-aur`, `--no-flatpak`, `--no-snap`, `--no-local-apps`, `--json`, legacy one-name-per-line `--plain`, atomic `-o` / `--output`, and `-i` / `--interactive` (plus automatic stderr prompts in a TTY when no selection flags are given; non-TTY `-i` exits cleanly with an error).
- **Manifest import (`rig install <path.json>`):** Validates schema, format, regular-file/`<= 16 MiB` limits, and package identifiers (rejecting flag injection, whitespace, slashes, and control characters). Enforces distro-family compatibility (refusing cross-family imports like `debian` ↔ `arch` ↔ `fedora`, while allowing same-family imports like `cachyos` ↔ `arch` with a note and repo remapping; cross-distro Flatpak-only manifests remain portable). Skips already-installed items, never auto-adds missing Flatpak remotes or helpers, executes automatable items through `rig`'s existing transaction pipeline (preserving exact Flatpak `system`/`user` scope), and prints a **Manual install required** summary before and after execution. Rejects mixing a manifest with other arguments.
- **Synced `rig config init` template:** Updated `DEFAULT_CONFIG_TEMPLATE` in `crates/rig/src/ops.rs` to cover every key in `rig-core::Config` (all 24 `[general]` keys, `[search]`, `[updates]`, and a commented `[keys]` block) and strengthened `default_config_template_parses_cleanly` to assert zero unknown-key warnings and exact equality with `Config::default()`.

### Fixed
- **Honest `dnf` export behavior:** When `dnf` has no per-package `explicit` flags populated, `rig export` exports all installed native packages, sets `selection.explicit_only = false`, and records an explicit note instead of silently returning an empty list.
- **Honest `remove_flags` documentation:** Clarified in `DEFAULT_CONFIG_TEMPLATE` and `docs/reference/config.md` that `remove_flags` is currently reserved (parsed into config/state, not yet forwarded to backend remove commands).
- **Shell completion parity:** Updated `rig __complete` flag candidates for `export` (with distro-aware `--no-aur` / `--no-flatpak` gating).

### Notes on verification
- Passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`384` passed, `0` failed), `cargo test --doc --workspace`, `python3 scripts/check-docs.py`, the CI honesty & safety source gate, `cargo deny check`, `cargo audit`, and static `x86_64-unknown-linux-musl` build/install/purity checks (`DEMO DATA: 0`, `/home/atomic: 0`).
- Live verified read-only on host CachyOS: `rig export --explicit -o ...` (`native: 270 · aur: 12 · flatpak: 5`), `rig install --dry-run` (`skipped: 287 already installed`, `to install: 0`), and cross-family `debian`/`apt` manifest rejection.
- Not run live: mutating `rig install <export.json>` against missing packages on a fresh VM/container, and live interactive TTY prompt walkthrough for `rig export`.
- Remaining unverified item: live `snapd` PTY/CLI capture (`// UNVERIFIED:` markers remain in `snap.rs` and `clean.rs`).

## 1.3.1 — 2027-01-02

### Fixed
- **Non-interactive `PKGBUILD` installs (`rig install --yes`):** `local_pkg.rs` now passes `--noconfirm` to `makepkg -si --needed` when `--yes` is set (`makepkg_args(yes)`), preventing `pacman -U` from stalling at `Proceed with installation? [Y/n]` while keeping PTY stdin forwarding enabled for `sudo`.
- **Stricter local app ID validation:** `normalize_app_id` in `local_apps.rs` now explicitly rejects `/`, `\`, and `\0` instead of silently stripping them.

### Testing
- Added isolated CLI integration suite (`crates/rig/tests/cli_integration.rs`) with per-test `0700` `XDG_RUNTIME_DIR` and expanded multi-variation tests across `rig-core`, `rig-backends`, `rig-tui`, and `rig` (`325 → 378` tests, `0` failed, `0` deleted; zero new product dependencies).
- Measured workspace coverage via `cargo-llvm-cov nextest --workspace`: lines `56.19% → 74.10%` (+17.91 pp), regions `55.42% → 72.82%` (+17.40 pp), functions `58.48% → 75.85%` (+17.37 pp), with `rig` jumping from `29.26% → 62.99%` (+33.73 pp).

### Notes on verification
- Passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`378` passed, `0` failed), `cargo test --doc --workspace`, `python3 scripts/check-docs.py`, the CI honesty & safety source gate, `cargo deny check`, `cargo audit`, and static `x86_64-unknown-linux-musl` build/install/purity checks (`DEMO DATA: 0`, `/home/atomic: 0`).
- Live verified end-to-end: `.pkg.tar.zst` and `PKGBUILD` (`--yes`) install/remove in `archlinux:latest` Podman, `.rpm` build/install/remove (`rpm-build` + `dnf5`) in `fedora:latest` Podman, `.flatpak` bundle and `.flatpakref` in isolated host `XDG_DATA_HOME` (`--user`), real Flathub `flatpak --user` install/remove (`flathub/net.sourceforge.Pdfedit`, restored original state), and `rig clean --all` across `archlinux:latest`, `fedora:latest`, `debian:stable`, `alpine:latest`, and `opensuse/tumbleweed:latest`.
- Remaining unverified item: live `snapd` PTY/CLI capture (`snap` is not installed on host and `ubuntu:latest` Podman has no booted `systemd`/`snapd` confinement; `// UNVERIFIED:` markers remain in `snap.rs` and `clean.rs`).

## 1.3.0 — 2027-01-01

### Added
- **User-only AppImage & tarball manager (`rig app` + `rig install <archive>`):** Zero new Cargo dependencies. Manages local software under `$XDG_DATA_HOME/rig/apps/<id>/` (`0700`) with an atomic `$XDG_DATA_HOME/rig/apps.json` registry (`schema: 1`, `0600`), managed symlinks in `$XDG_BIN_HOME`/`~/.local/bin/`, and optional sanitized `.desktop` files in `~/.local/share/applications/rig-app-<id>.desktop`. Supports `install`, `update` (atomic swap with backup rollback), `list [--json]`, `info [--json]`, `verify [name] [--json]` (SHA-256 + executable/symlink/desktop drift checks), and `remove`. Validates `tar -tvf` listings against absolute paths, `..` traversal, block/char/FIFO nodes, and escaping symlinks before extraction; never auto-executes AppImages.
- **Local package file installation (`rig install <path>`):** Auto-routes `.deb` (`dpkg-deb` + `apt-get -s` + `apt-get install -- <abs>`), `.rpm` (`rpm -qp` + `dnf`/`dnf5 --assumeno` or `zypper --dry-run` + native install without `--allow-unsigned-rpm`), `.pkg.tar.{zst,xz,gz}` / `.pkg.tar` (`pacman -Qpi` + `pacman -Up` + `pacman -U -- <abs>`, never `-Sy`), `PKGBUILD` / `*.pkgbuild` / directory containing `PKGBUILD` (content preview + static `scan_pkgbuild_notes`, refuses root, scrubs askpass env vars, runs `makepkg -si --needed` in PTY), and `.flatpak` / `.flatpakref` (honoring `flatpak_default_scope` with `--bundle` / `--from`). Rejects mixed local paths and repo names in one command (exit `2`) without hijacking repo identifiers.
- **Expanded cleanup & maintenance (`rig clean` + TUI modal):** Added `--uninstalled` (`paccache -ruk0`), `--aur-cache` (removes non-symlink build dirs inside `~/.cache/paru/clone` and `~/.cache/yay`, preserving `packages.aur`, `vcs.json`, and `completion.cache`), `--flatpak` (`flatpak uninstall --unused` per active scope, honest `size unknown`), `--rig-cache` (`*.rkyv` + `rig.log.1`), `--all`, `--keep <N>`, `--json` (`schema: 1`), Zypper/APK cache cleanup, APT `apt-get -s autoremove` preview/cleanup, and a pure TUI **Maintenance & Cleanup** overlay opened with `c` inside Status (`S`). Distro-aware help and `rig __complete` gate AUR/Flatpak flags and descriptions off Arch / when Flatpak is absent.

### Fixed
- **Arch `rig clean` missing `paccache` early return:** Skipping cache pruning when `paccache` is absent no longer aborts before running orphan cleanup or other selected categories.
- **Cleanup history & TUI user-cache logging:** `rig clean` and TUI user-cache cleanups now record `history.jsonl` / `active_run.json` cleanly.
- **Corrupt `.pkg.tar.*` dry-run exit code:** `rig install --dry-run <corrupt.pkg.tar.zst>` now fails with `pacman -Up`'s non-zero exit code instead of printing a warning and exiting `0`.
- **Shell completion parity:** Added `app` to zsh subcommands and gated `clean` flags on `is_arch` and `has_flatpak` inside `rig __complete`.

### Notes on verification
- Passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`325` passed, `0` failed), `cargo test --doc --workspace`, `python3 scripts/check-docs.py`, `cargo deny check`, `cargo audit`, and static `x86_64-unknown-linux-musl` build/install/purity checks (`DEMO DATA: 0`, `/home/atomic: 0`).
- Verified live on host CachyOS (`rig clean --all --dry-run` / `--json`, `rig app` install/list/info/verify/update/remove + tamper drift detection, `desktop-file-validate`, `rig install --dry-run` on `PKGBUILD`/missing `.deb`/wrong-backend `.deb`, zsh completion, and `rig __complete`).
- Verified offline in rootless Podman across `debian:stable` (including building, installing, verifying with `dpkg -s`, and removing a real dummy `.deb`, plus confirming `rig __complete -- clean --` hides Arch/Flatpak flags), `ubuntu:latest`, `fedora:latest`, `rockylinux:9`, `opensuse/tumbleweed:latest`, `alpine:latest`, and `archlinux:latest` (including corrupt `.pkg.tar.zst` non-zero exit and orphan reporting without `paccache`).
- Remaining unverified items: live `snapd` PTY capture (`snap` is experimental/best-effort; `// UNVERIFIED:` in `clean.rs` and `snap.rs`), and live mutating installs of `.rpm`/`.pkg.tar.zst`/`PKGBUILD`/`.flatpak`/`.flatpakref` (dry-runs/unit tests verified; `.deb` verified live in ephemeral Debian container).

## 1.2.0 — 2026-12-31

### Added
- **Automated GitHub Release workflow (`.github/workflows/release.yml`):** Triggered on `vX.Y.Z` tags — checks tag matches `Cargo.toml`, runs `fmt`/`clippy`/`test`/`doc-test`/`check-docs.py`, builds static `rig` (`x86_64-unknown-linux-musl`) and `rig-arm64` (`aarch64-unknown-linux-musl` on `ubuntu-24.04-arm`) with `--remap-path-prefix` and static/purity checks, generates combined `SHA256SUMS`, extracts the matching `CHANGELOG.md` section, and publishes the GitHub Release (`--prerelease` for pre-releases, `--latest` otherwise).
- **Opt-in `rig self-update [--check] [--dry-run] [--yes] [--json]`:** Zero new Cargo dependencies (uses `curl` and `sha256sum` with `SUDO_ASKPASS`/`RIG_SUDO_PASS` scrubbed). Compares exact semver against GitHub's latest release, verifies target directory writability before downloading (never escalates silently), validates the 64-hex `SHA256SUMS` digest and staged `--version` output, and atomically replaces the executable.
- **TUI Status & Package Metrics overlay (`S`):** Pure `rig-tui` modal (`StatusModalState` / `SystemStatusSnapshot`) triggered by `Action::OpenStatus` (`S`, refresh with `r`, close with `S`/`Esc`/`q`) displaying real system info, package counts, sizes, top largest packages, concurrent update counts, locks, cache size, config drift, reboot hint, and last transaction fetched asynchronously via `Effect::LoadSystemStatus`.

### Fixed
- **Flatpak default scope honored (`flatpak_default_scope`):** `FlatpakBackend::resolve_remote_info` previously sorted `system` remotes before `user` regardless of `key.scope`; added `sort_remote_candidates` so `flatpak_default_scope = "user"` (default) tries `user` remotes first (and falls back to `system` only when absent). Also matched `<remote>/<app>` lookups in `multi_source.rs` against the configured default scope.
- **Multi-branch Flatpak runtimes in `rig list --flatpak -i`:** `collect_flatpak_info_blocks` now queries `(scope, application, branch)` once and passes the explicit branch to `flatpak info`, preventing multi-branch runtimes (e.g. `org.gnome.Platform` `50`/`51`) from being silently dropped (`35/35` refs printed on host CachyOS).
- **Completion trailing `--`:** Fixed `parse_complete_args` in `complete.rs` so `rig __complete -- status --` and `rig __complete -- self-update --` complete long flags instead of treating the trailing `--` as an end-of-options separator.
- **Cross-distro `status` & `list -i` bugs caught in Podman:**
  - Suppressed misleading `(0 official, N foreign)` and `0 explicit, N deps` output on offline non-Arch systems (Debian, Fedora, Rocky 9).
  - Kept wrapped Fedora `dnf5` `rpm -qai` `Signature:` lines intact instead of splitting on `:27` in the timestamp.
  - Replaced Alpine `apk info -a` / `-p` (`--root`, exit `99` in `apk-tools 3.0.12-r0`) with batched `apk info --no-network -d -w -s -R -r -P -- <names...>` grouped by package.

### Notes on verification
- Passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`314` passed), `cargo test --doc --workspace`, `python3 scripts/check-docs.py`, `cargo deny check`, `cargo audit`, and static `x86_64-unknown-linux-musl` build/purity checks (`DEMO DATA: 0`, `/home/atomic: 0`).
- Verified live on host CachyOS (`rig status --offline`, `rig self-update --check`, `rig install --dry-run flatpak/net.sourceforge.Pdfedit` selecting `(user)`, `rig remove flatpak/ai.storyteller.pdfcraft` in `(user)` scope, `rig list --flatpak -i` printing `35/35` refs, and `rig __complete -- status --`).
- Verified offline in rootless Podman across `debian:stable` (`78` pkgs), `fedora:latest` (`149` pkgs), `rockylinux:9` (`147` pkgs), `alpine:latest` (`16` pkgs), and `opensuse/tumbleweed:latest` (`118` pkgs).
- Remaining unverified item: live `snapd` PTY capture (`snap` is experimental/best-effort; `snapd` not installed on this host). `aarch64-unknown-linux-musl` CI builds and release uploads are verified on `ubuntu-24.04-arm`.

## 1.1.0 — 2026-12-31

### Added
- **`rig status [--offline | --no-updates] [--updates] [--json]`:** Reports real system and package metrics across enabled sources: distro, running kernel, primary backend version, local routing-table network state (zero DNS/HTTP probes), installed counts broken down into official vs. `aur/foreign` on Arch, explicit/dependency/orphan counts, Flatpak apps split `system`/`user` plus runtime count, Snap count when installed, total installed disk size (noting partial measurement if any entries omit sizes), top 5 largest installed packages, concurrent read-only update counts (`--updates` lists pending packages per source; `--offline` skips network checks honestly without reporting `0`), locks, package cache size, config drift counts (`.pacnew`/`.rpmnew`/`.dpkg-new`/`.apk-new`), reboot hint, stale recovery marker, and last recorded transaction.
- **`rig list -i`/`--info` and `--json`:** Prints full native package metadata blocks (like `pacman -Qi`, defaulting to installed packages when no state filter is given) using batched reads (`pacman -Qi`, `/var/lib/dpkg/status`, `rpm -qai`, `apk info -a`, plus dedicated `flatpak info` parsing for right-aligned keys and title lines) and emits structured `schema: 1` JSON in both plain and `-i`/`--info` modes.
- **Completions & docs:** Added `status` and `list -i`/`--info`/`--json` to `rig __complete`, generated zsh completion script, `docs/reference/cli.md`, `docs/url-list.txt`, and `README.md`.

### Changed
- Parallelized read-only update checks (`check_updates_concurrent`) across native, AUR, Flatpak, and Snap sources and reused the helper in both `rig status` and `rig check-updates` (live `rig check-updates --json` dropped from `13.584s` to `1.402s` on host CachyOS).
- Reused `read_recent_history` and `dir_regular_file_bytes` helpers in `ops.rs` across `history`, `clean`, and `status`.
- Scrubbed `SUDO_ASKPASS` and `RIG_SUDO_PASS` inside read-only `run_read_cmd` invocations.

### Notes on verification
- Passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`305` passed), `cargo test --doc --workspace`, `python3 scripts/check-docs.py`, and static `x86_64-unknown-linux-musl` build verification.
- Verified live on host CachyOS: `rig status`, `rig status --offline`, `rig status --updates`, `rig status --offline --json`, `rig list --foreign -i`, `rig list --installed -i`, `rig list --flatpak -i`, `rig list --orphans --json`, `rig check-updates --json`, and `rig __complete`.
- Non-Arch batch info paths (`/var/lib/dpkg/status`, `rpm -qai`, `apk info -a`, and `snap`) were compiled and linted only (not exercised in containers for this release).

## 1.0.0 — 2026-12-30

### Added
- **Guided updates, scheduled notifier & cache warm-up:**
  - `rig check-updates [--notify] [--refresh-cache] [--force] [--json]` checks native (`checkupdates` on Arch, never `pacman -Sy`), AUR (`-Qua`), Flatpak (`remote-ls --updates`), and Snap (`refresh --list`) without root, warms user-owned `.rkyv` caches only, and sends one `notify-send` alert per schedule cooldown window.
  - `rig schedule [status | enable | disable | set <off|weekly|twice-weekly|daily|OnCalendar>]` manages opt-in zero-daemon `systemd --user` timers (`OnStartupSec=5m`, `Persistent=true`) and prints ready-to-use `cron` entries on non-systemd hosts.
  - Optional pre-/post-update checklist around `rig update` (Arch News RSS headlines on Arch/CachyOS, `.pacnew`/`.pacsave`/`.rpmnew`/`.dpkg-new`/`.apk-new`, orphan count, pacman cache size, and reboot/kernel status).
  - Optional `updates.background_warmup` setting warming stale user-owned `.rkyv` caches asynchronously after TUI startup.
- **Complete Settings menu (`,`) & frozen `v1.0.0` config schema:**
  - Exposes `color`, `privilege_escalator`, `sudo_askpass_mode`, opt-in `sudo_loop` (`sudo -n -v` keepalive in mixed PTY scripts, zero stored passwords/askpass leaks), `aur_fetch_policy`, `aur_eager_preload`, `flatpak_fetch_policy`, `flatpak_default_scope` (`user`/`system`), `snap_fetch_policy`, `cache_ttl_hours` (`1..=720`, presets `12h`/`24h`/`48h`/`7d`), un-ignore toggles for missing sources, and `[updates]` controls (`schedule`, `guided_checklist`, `background_warmup`), with viewport scrolling on `80×24` terminals.
- **Cross-distro routing, CLI polish & diagnostics:**
  - Shared auto-routing for `flatpak/`, `snap/`, `aur/`, and reverse-DNS Flatpak IDs across `info`, `install`, `remove`, and `files`; `zypper`, `apk`, and `snap/` wired into mixed install/upgrade/remove flows; CLI Flatpak/Snap mutations refresh `installed-extras.rkyv`.
  - Semantic 16-color terminal-native ANSI styling (`cli_style.rs`), grouped root `--help` flags, distro-tailored examples, and backtick-free prose.
  - Per-distro recovery hints (`rig_core::recovery_hint`) across Arch, AUR, APT, DNF, Zypper, APK, Flatpak, and Snap.
  - Enhanced `rig doctor` (completion drift/shadowing, stale zsh `zcompdump*`, local routing-table `network` state, `sudo` timestamp caveats, cache ages, `active_run.json` recovery) and `rig setup` (skips up-to-date completions, prompts to overwrite drifted files, cleans user-owned duplicates, legacy rc lines, and stale `zcompdump*`).
  - `installed_size_delta` (`Net size`) populated in `ArchBackend::plan_tx`.
  - Native `build-arm64` job (`ubuntu-24.04-arm`, `aarch64-unknown-linux-musl`) added to `.github/workflows/ci.yml` producing `rig-arm64` artifact + checksum.
- **Release hardening & expanded tests:**
  - `--remap-path-prefix` in `build.sh` strips local source/registry/home paths from release binaries.
  - Added `proptest` fuzzing and malformed-input tests for `RIGCAT02` caches, `apk`, `zypper`, `flatpak`, and `aur`, config migration tests, and tiny-viewport wide-Unicode Settings render tests.

### Fixed
- Fixed `rig info aur/<pkg>` reporting `Installed : no` from the cached AUR catalog by verifying installed state via `pacman -Q -- <pkg>`.
- Eliminated parallel `ETXTBSY` test flake in `rig-backends` (`run_capture_inner` retries `ExecutableFileBusy` briefly).
- Cold offline `dnf5`/`dnf4` (`--cacheonly`) and `apk` (`--no-network`) degrade gracefully to installed packages in milliseconds instead of hanging on DNS/mirrors.
- Guarded CLI PTY pass-through and stdin forwarder with `tcgetpgrp == getpgrp` to prevent `SIGTTOU`/`SIGTTIN` hangs under `timeout` without `--foreground`.
- Fixed APT removal FIFO sessions labeling `[status] Install:` instead of `[status] Remove:`.
- Flatpak `Transaction Plan` rows display `(system)` or `(user)` scope; ambiguous same-backend exact matches under `--yes` select repo-order instead of hanging; cross-source ambiguity fails fast.
- Preserved `installed-extras.rkyv` across transient single-backend refresh failures and kept `fzf-tab` completion readable with Flatpak display names and side preview.

### Notes on verification & deferred items
- Verified live across host CachyOS (`pacman`, `paru v2.2.1` single-PTY AUR + mixed official/AUR install/remove, `flatpak` system install/remove, `check-updates --notify --force`, `schedule`, `notify-send` cooldown stub) and a 7-distro rootless Podman matrix (online + `--network=none` offline).
- Still unverified / experimental: live `snapd` PTY capture (Snap is marked experimental/best-effort) and the `ubuntu-24.04-arm` `rig-arm64` CI build (runs on GitHub push). Live Flatpak `--user` install mutation was also skipped in the interactive host capture.
- Deferred past `v1.0.0`: `.deb`/`.rpm` packaging, `rig self-update`, and AUR submission (new registrations closed).

## 0.1.1 — 2026-12-26

### Added
- `rig setup [--dry-run] [--yes]` command detecting the host OS family, missing recommended helpers (`expac`, `pacman-contrib`, `curl`, `gzip`, `flatpak`, and `paru`/`yay` on Arch when available in official repos; manual `makepkg -si` note otherwise), `flathub` `--user` remote, default `config.toml` (never overwrites), and `zsh`/`bash`/`fish` user-local completions.
- Native `--flatpak` flag across `search`, `list`, `info`, `install`, `remove`, and `update` (hidden when Flatpak is unavailable; conflicts with `--aur`/`--all`), plus Flatpak display descriptions in `install --flatpak` completions.
- `installed-extras.rkyv` cache and `--describe` completion output (`<id>\t<Display Name>`) with no 200-item cap on `remove` and auto-routing for `flatpak/` and `snap/` in `rig remove`.
- Honest `pacman` `404` / stale sync DB recovery hint in both CLI and TUI (`rig update` / full `-Syu` or mirror refresh; never advises partial upgrades).
- Full documentation site (`docs/`), `GLOSSARY.md`, tightened `AGENTS.md`, and `scripts/check-docs.py` CI integrity gate.

### Fixed
- Mixed official + AUR transactions run inside a single PTY (`0700` POSIX `/bin/sh` trampoline, strict single-quoting, `|| exit $?`, askpass vars scrubbed before `paru`/`yay`/`makepkg`) so `sudo` reuses its per-TTY ticket instead of prompting twice.
- Native `pacman` steps inside `AurBackend::build_mixed_commands` pass `--noconfirm` after plan confirmation, eliminating the double `[Y/n]` prompt on mixed official + AUR installs.
- `ArchBackend::plan_tx` omits `explicit_targets` when `pacman -Sp --needed` exits 0 with nothing to install, preventing no-op `sudo pacman` runs before AUR helpers.
- Clarified AUR transaction warning to state helpers build as your user and final `pacman -U` installation is system-wide.
- Non-TUI AUR `search` (`--aur`, `--all`) and `info` (`--aur`, `--all`) now read the 24h `aur-catalog.rkyv` cache first (`info --aur` ~31 ms, `info --all` ~184 ms, warm `search --aur` ~144 ms) with live fallback only when absent from cache.
- Zsh completion (`_rig`) bypasses `fzf-tab`'s pure-zsh loop on `> 2000` entries by piping directly to `fzf` (no `</dev/tty` `MULTIOS` bug), vectorizes normal filtering, and invokes `_rig "$@"` on autoload so the 1st `<TAB>` on 131k AUR entries opens in ~0.64 s instead of timing out past 25 s.

## 0.1.0 — 2026-12-23

### Architecture & Structure
- Re-engineered `rig` into a 5-crate Rust workspace (`edition = "2024"`, MSRV `1.88`): `rig-core`, `rig-exec`, `rig-backends`, `rig-tui`, and `rig`.
- Enforced `#![forbid(unsafe_code)]` across workspace crates and strict zero-I/O boundary inside `rig-tui`.
- Relicense workspace under `GPL-3.0-or-later` (`LICENSE`) and remove obsolete planning docs, verification dumps, scratch files, dev skill folders, and unused fixture `.timing` files.
- Split the four largest source files into focused Rust 2024 submodules: `view/{chrome,list,detail,modals,tests}.rs`, `update/{actions,modals,tests}.rs`, `catalog_service/{complete,statusfd,tx,tests}.rs`, and `runtime/{catalog_loads,exec,tests}.rs`.
- Pruned unused Cargo feature flags and redundant direct dependencies (323 -> 252 locked crates).

### Backends & Execution
- Unified PTY + VT engine (`avt` + `pty-process`) with zero-backpressure `watch` snapshots, `EIO`/EOF draining, dynamic `TIOCSWINSZ` sizing, `LC_ALL=C` + explicit `--color never`, `DEC ?2026` synchronized updates, and `panic = "abort"` terminal restore hook.
- Privilege isolation: Unix-socket `SUDO_ASKPASS` (`SecretString`, `SO_PEERCRED`), `doas` PTY fallback, `sudo-rs` compatibility, and scrubbed askpass env vars for AUR helpers and remote metadata loaders.
- Distro backends verified across a 7-distro rootless `podman` matrix:
  - **Arch (`pacman`)**: `expac`/`-Si`/`-Sl`, `-Q*`, `checkupdates`/`-Qu`, `pacman-conf`, `/proc` lock checks, partial-upgrade prevention (`no -Sy <pkg>`).
  - **AUR (`paru`/`yay`)**: lazy `-Qm`/`-Qe`, on-demand `-Ssa`, `-Sia` with `-Qi` fallback, mixed native-before-AUR ordering, helper picker (`A` / `--aur-helper`), lazy full `aur-catalog.rkyv` loader with HTTP `ETag`/`304`, real byte progress, offline/mid-download stale-cache fallback, and opt-in `PKGBUILD` review/diff viewer (`general.pkgbuild_review = false` by default; when enabled, gates Confirm before AUR installs/upgrades and supports `v`, unified diff vs saved `0700`/`0600` baseline under `$XDG_STATE_HOME/rig/pkgbuilds/`, and factual pattern notes).
  - **Snap (`snapd`)**: `SnapBackend` (`snap list`/`find`/`info`/`refresh --list`, dynamic column parsing, automatic `--classic` detection with non-sandboxed warning, protected base snaps, `needs_root: true`, honest indeterminate progress, opportunistic `Snap` chip and CLI `--backend snap` / `--all` routing). Unit-tested; live `snapd` PTY capture pending.
  - **Debian/Ubuntu (`apt`)**: `dpkg-query`/`apt-cache`/`apt-mark`/`apt-get -s`, `APT::Status-Fd=3` private FIFO, live `pmconffile:` capture, phased-update / reboot-required helpers, `fcntl(F_GETLK)` locks, verified with `sudo-rs`.
  - **Fedora/Rocky (`dnf5`/`dnf4`)**: `dnf5 check-upgrade --json`, `--assumeno` solver plans, honest indeterminate progress, `fcntl(F_GETLK)` locks; both `dnf5` and `dnf4` verified.
  - **Alpine (`apk-tools 3.x`)**: `ApkBackend` with simulate/list/info/upgradable parsers.
  - **openSUSE (`zypper`)**: `ZypperBackend` with `--xmlout` dry-run byte totals and exit codes `100`–`106`.
  - **Flatpak**: system and user scopes preserved separately, lazy `flatpak-catalog.rkyv` loader (`--cached` fast path + live refresh + offline fallback).

### TUI, CLI & Operations
- Built-in truecolor semantic themes (`terminal` default, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`) plus custom TOML theme overrides with WCAG contrast warnings, `NO_COLOR`/monochrome support, and reduced-motion mode.
- Interactive **Settings** modal (`,`) editing 12 real persisted settings (10 off Arch) live with atomic `config.toml` updates preserving comments, CRLF, and root keys.
- Interactive **Add Custom Repository** modal (`a`) supporting Flatpak remotes (`flathub` / `.flatpakrepo`, `--user` scope without root), Fedora/DNF COPR (`dnf5`/`dnf4`) & `.repo` URLs, Debian/Ubuntu PPAs (`add-apt-repository`), and openSUSE/Zypper repos, with strict HTTPS/input validation, live command preview, and PTY execution (never pipes URLs to a shell).
- Unmistakable transaction completion state: auto-switches to Summary (preserving scrollback when scrolled up), status-colored outer border (`success`/`warning`/`danger`), full-width bold inverted banner, hidden cursor on finished output pane, honest `Packages processed` count (no `unknown` total), trailing `Recent Output` tail, and emphasized `Enter/Esc Close` footer.
- Automatic featured package browsing (`snap find`) when entering the `Snap` filter chip, plus honest Flatpak no-remotes guidance (`Press a and type flathub` / `flatpak remote-add`) without blaming internet connectivity.
- POSIX `build.sh` (with `cc` linker preflight and static `musl` verification) and `install.sh` (auto-adds install dir to shell `PATH`, `--no-modify-path`, `--completions`).
- Horizontal `Filter [h/l]` chips including lazy `AUR` and `Flatpak` tabs (deduping overlapping backend repo chips), two-column tiled `Selected Packages` panel (up to 12 visible items), distinct Install/Remove/Upgrade markers, `c` deselect-all, `y`/`Y` `OSC 52` copy, `OSC 9;4` terminal progress, bracketed paste protection, `R` config reload, and missing-source install/ignore prompts.
- CLI subcommands: `search`, `list`, `info`, `install`, `remove`, `update`, `clean`, `files`, `owns`, `export`, `history` (UTC timestamps), `doctor` (including `aur-catalog.rkyv` and `flatpak-catalog.rkyv` health), `config`, `completions` (`zsh`, `bash`, `fish`), and cache-only `__complete` reading full `aur-catalog.rkyv` and `flatpak-catalog.rkyv` caches without network calls or 200-item truncation.
- Pretty TTY-colored CLI transaction plans (showing `(dry-run)` only with `--dry-run`) and default-`Y` confirmation prompts while keeping exact `CONFIRM` required for protected package removal.
- `history.jsonl` + `active_run.json` crash recovery markers and rotating `rig.log` (`0600`, `O_NOFOLLOW`, 5 MiB cap).

### Security & Verification
- SIMD `crc32fast` + `rkyv::access` (`bytecheck`) atomic cache validation (`RIGCAT02`), `find_in_path` (`EXEC_OK`), `cargo deny check`, `cargo audit`, CI honesty/purity gate, compiled-binary `e2e_tui` PTY test, and static `x86_64-unknown-linux-musl` binary verification.
- Fixed `rt04` PTY drain test race on POSIX `dash` by setting `trap '' HUP` before background subshell fork.
- Still unverified / deferred: live AUR build/install PTY capture, live Flatpak install mutation, live `snapd` PTY capture, and `aarch64` CI build job.
