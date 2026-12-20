# rig (`rig-rs`)

Static-binary, cross-distro package manager TUI written in Rust (`edition = "2024"`, MSRV `1.88`). Complete re-engineering of `rig` v1 with a single PTY + VT execution engine, warm-validated `rkyv` catalog cache, `nucleo` incremental fuzzy search, and strict honest-data invariants.

## Workspace Architecture

```text
rig            Composition root: clap CLI, tokio runtime, 60 fps event loop, DEC ?2026, panic hook
├── rig-tui       Pure TEA UI: AppState, update(), view(), KeyBinding registry, themes, SearchEngine
├── rig-backends  Backend trait, Registry, QueryContext, atomic rkyv cache, distro backends
├── rig-exec      Unified PTY + VT engine (avt + pty-process), instance flock, privilege isolation, locks
└── rig-core      Pure domain types (zero I/O, zero async): PkgKey, TxOp, QueryAst, ProgressState, Config
```

`rig-tui` never imports `std::fs`, `std::process`, `tokio::fs`, or concrete backend crates.

## Backend Status & Verification Matrix

| Backend | Implementation | Live Verification Status |
|---|---|---|
| Arch (`pacman`) | `ArchBackend` (`expac`/`pacman -Sl`, `-Q*`, `checkupdates`/`pacman -Qu`, `-Sp`/`-Rp` dry-run plans, `--color never`, no `-Sy <pkg>`, `-Si`/`-Qi` detail parser, `/proc` lock checks) | Read-only paths verified on CachyOS (`pacman v7.1.0 - libalpm v16.0.1`). Full install/remove/dry-run/protected-guard matrix verified in rootless `podman` (`docker.io/library/archlinux:latest`), with real PTY fixtures under `tests/fixtures/pacman/`. |
| AUR (`paru`/`yay`) | `AurBackend` (lazy `-Qm`, on-demand `-Ssa`, `-Sia` detail, `needs_root: false`, askpass/secret env scrubbed, mixed native-before-AUR ordering) | Read-only paths verified on CachyOS (`paru v2.2.1`; `yay v13.1.0` exit-code quirk handled). Live AUR install not yet executed. |
| Debian/Ubuntu (`apt`) | `AptBackend` (`dpkg-query`/`apt-cache`/`apt-mark`/`apt-get -s`, `APT::Status-Fd=3` via `0700`/`0600` FIFO, monotonic `AptStatusFdExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard) | Verified in rootless `podman` on Debian 13 (`apt 3.0.4`) and Ubuntu 26.04.1 LTS (`apt 3.2.1`), including non-root `sudo` + `APT::Status-Fd=3` FIFO sandbox, `proptest` (`RT-07`), source dedup (`RT-31`), FIFO permissions (`RT-11`), and real PTY + `.statusfd` fixture replays under `tests/fixtures/apt/`. |
| Fedora (`dnf4`/`dnf5`) | `DnfBackend` (`rpm -qa`, `dnf repoquery`, `dnf check-update`, native `--assumeno` solver plan, honest indeterminate `DnfProgressExtractor`, `fcntl(F_GETLK)` locks, protected-package `CONFIRM` guard) | `dnf5` (`5.4.10.0`) verified in rootless `podman` on Fedora 45 (install/remove/protected-rpm rejection/`update --dry-run`), with real PTY fixture replays under `tests/fixtures/dnf5/`. `dnf4` remains unverified. |

`zypper`, `apk`, Flatpak, Snap, and multi-shell completion generators are out of scope for v2.0.

## Keybindings (TUI)

Defined in a single source of truth ([keymap.rs](crates/rig-tui/src/keymap.rs)); input dispatch, footer hints, and `?` help modal all read from `KEYBINDINGS`.

| Keys | Action |
|---|---|
| `j` / `↓`, `k` / `↑` | Move selection down / up |
| `Ctrl+d` / `PgDn`, `Ctrl+u` / `PgUp` | Half-page down / up |
| `g` / `Home`, `G` / `End` | Jump to top / bottom |
| `Space` | Mark or unmark package in queue |
| `Enter` | Plan & execute marked or selected package(s) |
| `u` | Plan full system upgrade (`-Syu` on Arch) |
| `r` | Refresh package catalog |
| `f` | Cycle Remove tab filter chip (`All`, `Explicit`, `Orphans`, `Foreign`) |
| `/` | Focus search bar (inline DSL: `repo:`, `is:`, `size:`) |
| `Tab` / `Shift+Tab` / `1-3` | Switch between `Install`, `Remove`, and `Updates` tabs |
| `d` | Toggle detail pane / overlay |
| `t` | Cycle color theme |
| `m` | Toggle reduced motion |
| `?` | Toggle help overlay |
| `Esc` | Close modal / leave search (never quits) |
| `q` / `Ctrl+c` | Quit from top level |

Inside finished execution modals, `l` toggles the full log and `r` retries interactively where offered.

## CLI Usage

```bash
rig                                  # Launch TUI
rig --backends                       # Print detected backend status
rig --backend pacman search ripgrep  # Strictly scope to one backend (alias: --source)
rig search <query>                   # Fuzzy search + DSL (repo:, is:, size:)
rig search --aur <query>             # On-demand unprivileged AUR search
rig list [--installed|--updates|--orphans|--explicit|--foreign]
rig info <pkg|repo/pkg|aur/pkg>      # Package metadata
rig install [--dry-run] [--yes] <pkg...>
rig remove [--dry-run] [--yes] <pkg...>
rig update [--dry-run] [--yes]
rig exec [--interactive] <cmd...>    # Run any command in the unified PTY + VT screen
rig __complete <scope> [prefix]      # Cache-only zero-copy completions (hidden)
```

Global flags: `--color <auto|always|never>`, `--icons <auto|ascii|unicode|nerd>`, `--theme <id>`, `--backend <id>`, `--reduced-motion`, `--config <path>`, `--backends`.

## Configuration

`$XDG_CONFIG_HOME/rig/config.toml`:

- `[general]`: `theme` (`tokyo-night` default, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`, `terminal`), `color`, `icons`, `reduced_motion`, `privilege_escalator` (`auto|sudo|doas`), `sudo_askpass_mode` (`pty|socket`), `aur_helper` (`auto|paru|yay|none`), `remove_flags`, `default_exec_mode`, `scrollback_rows` (clamped `1000..=50000`), `show_terminal_pane`.
- `[search]`: `smart_case`, `normalize_latin`.
- `[keys]`: optional override map.

Respects `NO_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE`, `NO_MOTION`, `REDUCED_MOTION`, and `TERM=dumb`.

## Invariants & Security

- **Honest UI (`no-fake-data`):** No timer-, easing-, or RNG-driven progress bars, percentages, ETAs, or speeds. Tools without structured progress (`pacman`, `dnf` CLI) display an indeterminate spinner + elapsed wall time alongside the live VT pane.
- **Privilege isolation:** No plaintext password env vars (`RIG_SUDO_PASS`) or argv secrets. `sudo -A` uses a private Unix socket (`SecretString`), and `SUDO_ASKPASS`/`SSH_ASKPASS` are scrubbed from AUR helpers and `PKGBUILD` environments. `doas` falls back to interactive PTY prompting.
- **Package safety:** No partial upgrades (`pacman -Sy <pkg>`). Always previews a dry-run plan before mutations. Removing protected packages or the running kernel requires typing exact `CONFIRM`. Lockfiles are inspected via `/proc` or `fcntl(F_GETLK)` and never auto-deleted.

## Build & Quality Gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --release -p rig-exec --test overhead -- --nocapture
cargo test --release -p rig-tui nucleo_100k -- --nocapture
cargo build --release --target x86_64-unknown-linux-musl
./scripts/check-no-fake-data.sh target/x86_64-unknown-linux-musl/release/rig
cargo deny check   # requires cargo-deny
```

## Licensing & Attribution

This workspace is licensed under `MIT OR Apache-2.0`. Dependency notice: `nucleo` (`0.5.0`) and `nucleo-matcher` (`0.3.1`) are licensed under **`MPL-2.0`**.
