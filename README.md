# rig

Static-binary, cross-distro package manager TUI written in Rust (`edition = "2024"`, MSRV `1.88`). Complete re-engineering of `rig` v1 with a single PTY + VT execution engine, CRC32 + `bytecheck`-validated `rkyv` catalog caches, `nucleo` incremental fuzzy search, and strict honest-data invariants.

## Workspace Architecture

```text
rig               Composition root: clap CLI, tokio runtime, 60 fps event loop, DEC ?2026, panic hook
├── catalog_service/{complete,statusfd,tx,tests}.rs
├── runtime/{catalog_loads,exec,tests}.rs
├── cli.rs, config_io.rs, main.rs, multi_source.rs, ops.rs, paths.rs, terminal_guard.rs
├── rig-tui       Pure TEA UI: AppState, update(), view(), KeyBinding registry, themes, SearchEngine
│   ├── update/{actions,modals,tests}.rs
│   ├── view/{chrome,list,detail,modals,tests}.rs
│   └── keymap.rs, pkgbuild.rs, progress_view.rs, search.rs, state.rs, term_pane.rs, theme.rs
├── rig-backends  Backend trait, Registry, QueryContext, atomic rkyv cache, distro backends
│   └── apk.rs, apt.rs, arch.rs, aur.rs, dnf.rs, flatpak.rs, snap.rs, zypper.rs
├── rig-exec      Unified PTY + VT engine (avt + pty-process), instance flock, privilege isolation, locks
└── rig-core      Pure domain types (zero I/O, zero async): PkgKey, TxOp, QueryAst, ProgressState, Config
```

`rig-tui` never imports `std::fs`, `std::process`, `tokio::fs`, or concrete backend crates.

## Backend Status & Verification Matrix

| Backend | Implementation | Live Verification Status |
|---|---|---|
| Arch (`pacman`) | `ArchBackend` (`expac`/`-Si`/`-Sl`, `-Q*`, `checkupdates`/`-Qu`, `pacman-conf`, `-Sp`/`-Rp` dry-run plans, `--color never`, no `-Sy <pkg>`, `/proc` lock checks) | Verified on CachyOS (`pacman v7.1.0`) and in rootless `podman` (`archlinux:latest`: multi-pkg `-Syu`, install, remove, protected `CONFIRM` guard, `files`/`owns`/`export`/`clean`/`history`). |
| AUR (`paru`/`yay`) | `AurBackend` (lazy `-Qm`/`-Qe`, on-demand `-Ssa`, `-Sia` with `-Qi` fallback, `needs_root: false`, askpass scrubbed, mixed native-before-AUR ordering, lazy `aur-catalog.rkyv` loader with `ETag`/`304` + offline/cutoff fallback) | Read-only paths and full 131k-package lazy catalog cache verified on CachyOS (`paru v2.2.1`; `yay v13.1.0` exit-code quirk handled). Live AUR build/install PTY capture still unverified. |
| Debian/Ubuntu (`apt`) | `AptBackend` (`dpkg-query`/`apt-cache`/`apt-mark`/`apt-get -s`, `APT::Status-Fd=3` via `0700`/`0600` FIFO, `pmconffile:`, phased-update / reboot-required helpers, `fcntl(F_GETLK)` locks) | Verified in rootless `podman` on Debian 13 (`apt 3.0.4`) and Ubuntu 26.04 (`apt 3.2.1`, non-root **`sudo-rs 0.2.13`**), including live `pmconffile:` capture and FIFO fixture replays. |
| Fedora/Rocky (`dnf5`/`dnf4`) | `DnfBackend` (`dnf5`/`dnf4` detection, `dnf5 check-upgrade --json`, `rpm -qa`, `dnf repoquery`, `--assumeno` solver plan, honest indeterminate progress, `fcntl(F_GETLK)` locks) | Both **`dnf5` (`5.4.10.0`, Fedora 45)** and **`dnf4` (`4.14.0`, Rocky Linux 9)** verified in rootless `podman`. |
| Alpine (`apk`) | `ApkBackend` (`apk-tools 3.x` list, info, upgradable, simulate parsers, multi-line conflict errors) | Verified in rootless `podman` on `alpine:latest` (`apk-tools 3.0.12-r0`). |
| openSUSE (`zypper`) | `ZypperBackend` (`--xmlout` dry-run `<install-summary>` byte totals, exit codes `100`–`106`, files/owns) | Verified in rootless `podman` on `opensuse/tumbleweed:latest` (`zypper 1.14.103`). |
| Flatpak | `FlatpakBackend` (canonical `(flatpak, remote, scope, app_id)` identity for `--system` and `--user`, lazy `flatpak-catalog.rkyv` loader with `--cached` fast path + live refresh + offline fallback) | Listing, lazy 6,981-entry catalog cache (`system` + `user`), and CLI completion verified live on host (`flatpak 1.18.6`). Live install mutation not yet executed. |
| Snap | `SnapBackend` (`snap list`/`find`/`info`/`refresh --list`, automatic `--classic` detection with warning, protected base snaps, `needs_root: true`, honest indeterminate progress, opportunistic `Snap` chip) | Unit-tested against documented CLI formats (`snap` is not installed on host or containers, so live `snapd` PTY capture is still unverified). |

`aarch64` CI build jobs are not yet implemented. Live AUR build/install, live Flatpak install, and live `snapd` captures remain unverified.

## Keybindings (TUI)

Defined in a single source of truth ([keymap.rs](crates/rig-tui/src/keymap.rs)); input dispatch, footer hints, and `?` help modal all read from `KEYBINDINGS`.

| Keys | Action |
|---|---|
| `j` / `↓`, `k` / `↑` | Move selection down / up |
| `Ctrl+d` / `PgDn`, `Ctrl+u` / `PgUp` | Half-page down / up |
| `g` / `Home`, `G` / `End` | Jump to top / bottom |
| `h` / `←`, `l` / `→` | Cycle horizontal quick-filter chip (`Filter [h/l]`, incl. lazy `AUR` & `Flatpak`) |
| `J` / `K` | Scroll detail pane down / up |
| `Space` | Mark or unmark package in queue |
| `c` | Clear all selected packages |
| `Enter` | Plan & execute marked or selected package(s) |
| `u` | Plan full system upgrade (`-Syu` on Arch) |
| `r` | Refresh active catalog (AUR when on `AUR` chip, Flatpak when on `Flatpak` chip, else primary) |
| `R` | Reload `config.toml` |
| `y` / `Y` | Copy package name / full key via `OSC 52` |
| `A` | Open AUR helper picker (Arch only) |
| `v` | Review AUR `PKGBUILD` and unified diff vs saved baseline (opt-in: `general.pkgbuild_review = true`) |
| `/` | Focus search bar (inline DSL: `repo:`, `is:`, `size:`) |
| `Tab` / `Shift+Tab` / `1-3` | Switch between `Install`, `Remove`, and `Updates` tabs |
| `d` | Toggle detail overlay on medium/narrow viewports |
| `t` | Cycle color theme (persists atomically to `config.toml`) |
| `m` | Toggle reduced motion |
| `?` | Toggle help overlay |
| `Esc` | Close modal / leave search (never quits) |
| `q` / `Ctrl+c` | Quit from top level |

On wide viewports, the `Selected Packages` panel expands dynamically up to 12 visible entries; on tiled/medium viewports, it splits the bottom area side-by-side with `Package Info`. Mouse clicks select tabs, filter chips, search focus, and rows; scroll wheel routes to the active modal, detail pane, or list.

Inside active execution modals, `c` uses a double-confirm cancel (`y`/`c` again to stop). Inside finished execution modals, `l` toggles full-log scrollback view and `r` retries interactively when an origin plan is present.

## CLI Usage

```bash
rig                                       # Launch TUI
rig --backends [--json]                   # Print detected backend status
rig --backend pacman search ripgrep       # Strictly scope to one backend (alias: --source)
rig search [--aur|--all] <query>          # Search official, AUR, or all sources
rig list [--installed|--updates|--orphans|--explicit|--foreign]
rig info [--aur|--all] <pkg|repo/pkg|aur/pkg|app.id>
rig install [--aur|--all] [--dry-run] [--yes] <pkg... | ->
rig remove [--aur|--all] [--dry-run] [--yes] <pkg... | ->
rig update [--aur|--all] [--dry-run] [--yes]
rig clean [--cache|--orphans|--dry-run|--yes]
rig files <pkg>                           # List files owned by installed package
rig owns <path>                           # Find owning package for a file path
rig export [--explicit]                   # Export installed package names
rig history [--limit N] [--json]          # Show UTC-timestamped transaction history
rig doctor [--json]                       # Check backends, locks, privilege, caches, terminal
rig config path|init|check|edit|aur-helper
rig completions zsh|bash|fish             # Generate distro-aware shell completion script
rig __complete -- <args...>               # Cache-only completion (hidden; reads aur/flatpak rkyv)
```

Global flags: `--color <auto|always|never>`, `--icons <auto|ascii|unicode|nerd>`, `--theme <id>`, `--backend <id>`, `--aur-helper <auto|paru|yay|none>`, `--official`, `--aur`, `--all`, `--reduced-motion`, `--config <path>`, `--backends`.

Interactive CLI plans display clean TTY-colored summaries (showing `(dry-run)` only under `--dry-run`) and default to `Y` (`Proceed? [Y/n]`), while protected package removals still require typing exact `CONFIRM`.

## Configuration

`$XDG_CONFIG_HOME/rig/config.toml`:

- `[general]`: `theme` (`terminal` default, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`, or custom `<id>` from `~/.config/rig/themes/<id>.toml`), `color`, `icons`, `reduced_motion`, `privilege_escalator` (`auto|sudo|doas`), `sudo_askpass_mode` (`pty|socket`), `aur_helper` (`auto|paru|yay|none`), `ignore_missing_aur_helper`, `ignore_missing_flatpak`, `terminal_progress`, `terminal_osc52`, `remove_flags`, `default_exec_mode`, `scrollback_rows` (clamped `1000..=50000`), `show_terminal_pane`.
- `[search]`: `smart_case`, `normalize_latin`.
- `[keys]`: optional override map (disables old defaults on rebind; warns on invalid, unknown, or conflicting bindings).

Custom theme TOMLs under `$XDG_CONFIG_HOME/rig/themes/*.toml` inherit from an optional `base` built-in palette, validate `#RRGGBB` hex values, and warn on low WCAG contrast.

Respects `NO_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE`, `NO_MOTION`, `REDUCED_MOTION`, and `TERM=dumb`.

## Invariants & Security

- **Honest UI (`no-fake-data`):** No timer-, easing-, or RNG-driven progress bars, percentages, ETAs, or speeds. Tools without structured progress show an indeterminate spinner + elapsed time alongside the live VT pane.
- **Privilege isolation:** No plaintext password env vars (`RIG_SUDO_PASS`) or argv secrets. `sudo -A` uses a private Unix socket (`SecretString`, `SO_PEERCRED`), and askpass env vars are scrubbed from AUR helpers, `curl`, and `flatpak`. `doas` falls back to interactive PTY prompting.
- **Package safety:** No partial upgrades (`pacman -Sy <pkg>`). Always previews a dry-run plan before mutations. Removing protected packages or the running kernel requires exact `CONFIRM`. Lockfiles are inspected via `/proc` or `fcntl(F_GETLK)` and never auto-deleted.
- **Safe caches & logs:** `RIGCAT02` 32-byte header + SIMD `crc32fast` + `rkyv::access` (`bytecheck`), atomic temp file + `sync_all()` + `rename(2)` (`0600`), rotating `rig.log` (5 MiB cap, `O_NOFOLLOW`, `0600`).

## Measured Performance (`--release` / `criterion`)

- **Cache load (`rkyv_cache_100k` with `crc32fast`):** `load_catalog_validated` `16.59 ms`, `with_validated_archive_zerocopy` `8.39 ms` (`< 50 ms` target).
- **PTY + `avt` paced redraw overhead (`overhead.rs`, median of 3):** `2.03%` (gate `<= 5%`).
- **`rig __complete` live timing (CachyOS warm caches):** `--aur ""` (131,032 pkgs) `0.085 s`; `--aur disc` `0.038 s`; `--backend flatpak ""` (3,491 unique IDs) `0.009 s`.
- **`nucleo` 100k search (`rig-tui`):** `< 16 ms` cold query + viewport highlights target (enforced in CI).

## Build & Quality Gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --doc --workspace
cargo test --release -p rig-exec --test overhead -- --nocapture
cargo test --release -p rig-tui nucleo_100k -- --nocapture
cargo bench -p rig-exec --bench vt_replay -- --noplot
cargo bench -p rig-backends --bench cache_load -- --noplot
cargo bench -p rig-tui --bench search_100k -- --noplot
cargo build --release --target x86_64-unknown-linux-musl
cargo deny check
cargo audit
```

## Licensing & Attribution

Licensed under `GPL-3.0-or-later` ([LICENSE](LICENSE)). Dependency notice: `nucleo` (`0.5.0`) and `nucleo-matcher` (`0.3.1`) are licensed under **`MPL-2.0`** (compatible with GPLv3+).
