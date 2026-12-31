<div align="center">

# rig

A fast, static-binary package manager TUI for Linux, written in Rust.

One keyboard-first interface across Arch, AUR, Debian/Ubuntu, Fedora/Rocky, Alpine, openSUSE, Flatpak, and Snap.

[Install](#install) · [Quick Start](#quick-start) · [Docs](docs/README.md) · [Screenshots](#screenshots) · [Distros](#supported-distros) · [Keybindings](#keybindings) · [Config](#configuration)

<br>

<img src="assets/demo.gif" alt="rig TUI demo — live search, dry-run plan, AUR, Flatpak, and help" width="960">

</div>

---

## Why rig

- **Fast from the first frame** — Loads `rkyv` catalog caches in ~17 ms (`~8 ms` zero-copy), filters 100k+ packages with `nucleo` in under 16 ms, and caps redraws at 60 fps with ~0% idle CPU.
- **Real terminal output** — Every transaction runs through a single PTY + VT emulator (`avt` + `pty-process`). Progress bars, colors, and prompts behave like a real terminal, and trailing diagnostics are drained to EOF.
- **Honest progress** — No timer-based percentages, fake ETAs, or guessed speeds. Tools with structured progress (like APT `Status-Fd` and `pacman`) show real counts and bytes; tools without it show an indeterminate spinner next to the live terminal pane.
- **Safe defaults** — Dry-run plans before every change, exact `CONFIRM` required to remove protected packages or the running kernel, no partial upgrades (`pacman -Sy <pkg>`), and no plaintext passwords in environment variables or argv.
- **One static binary** — Builds cleanly against `x86_64-unknown-linux-musl` with zero runtime dependencies.

## Install

Requires Rust `1.88+`.

### Using the scripts (recommended)

`build.sh` only builds (defaults to a static `musl` binary for your architecture). `install.sh` calls `build.sh` and installs to `~/.local/bin/rig` with no `sudo` required.

```bash
git clone https://github.com/white-wolf-err/rig.git
cd rig
./build.sh                       # Build only (static musl release binary)
./install.sh                     # Build via ./build.sh and install to ~/.local/bin/rig
```

Useful flags: `./build.sh --host` (dynamic native build), `./install.sh --completions` (also install zsh/bash/fish completions), `./install.sh --prefix /usr/local` (or `PREFIX`/`DESTDIR` for packaging), `./install.sh --skip-build` (install what `./build.sh` already built).

### Or install with Cargo

```bash
cargo install --git https://github.com/white-wolf-err/rig rig
```

## Quick Start

```bash
rig                              # Open the TUI
rig status                       # Show package counts, sizes, updates, and system metrics
rig doctor                       # Check detected backends, caches, locks, and privileges
rig --backends                   # List available package managers
```

Common CLI commands:

```bash
rig search ripgrep               # Search official repos (ranked exact/prefix matches first)
rig search --aur ripgrep         # Include AUR
rig search --all firefox         # Search every available source
rig info firefox                 # Show full package details
rig install ripgrep fd           # Preview plan, then prompt [Y/n]
rig remove ripgrep               # Remove with dry-run plan and protected-package guard
rig update                       # Full system upgrade
rig list --installed -i          # Installed packages with pacman -Qi style metadata (--json supported)
rig list --updates               # List pending updates (--installed, --orphans, --explicit, --foreign)
rig files ripgrep                # List files owned by an installed package
rig owns /usr/bin/rg             # Find which package owns a path
rig clean --dry-run              # Preview cache/orphan cleanup
rig export --explicit            # Export explicitly installed package names
rig history                      # Show UTC-timestamped transaction history
```

Useful flags: `--dry-run`, `--yes`, `--backend <id>` (alias `--source`), `--aur`, `--all`, `--theme <id>`, `--color <auto|always|never>`, `--icons <auto|ascii|unicode|nerd>`, `--reduced-motion`.

Shell completions (distro-aware — hides AUR off Arch):

```bash
rig completions zsh  > ~/.zfunc/_rig
rig completions bash > ~/.local/share/bash-completion/completions/rig
rig completions fish > ~/.config/fish/completions/rig.fish
```

## Screenshots

### Themes

Press `t` inside the TUI to cycle through all 7 built-in palettes (saved automatically to `config.toml`), or drop custom TOML themes into `~/.config/rig/themes/`. Respects `NO_COLOR`, `NO_MOTION`, and `TERM=dumb`.

<p align="center">
  <img src="assets/themes.gif" alt="rig cycling through Tokyo Night, Catppuccin Mocha, Gruvbox Dark, Nord, Rose Pine, Kanagawa Wave, and Terminal ANSI-16" width="920">
</p>

### Views

<table>
  <tr>
    <td width="50%">
      <img src="assets/search.png" alt="Ranked fuzzy search for ripgrep">
      <p align="center"><sub><strong>Ranked fuzzy search</strong> — exact and prefix matches appear above description hits</sub></p>
    </td>
    <td width="50%">
      <img src="assets/remove.png" alt="Remove tab with installed packages and full SIZE/REPO columns">
      <p align="center"><sub><strong>Remove tab</strong> — installed packages with filter chips (<code>Explicit</code>, <code>Foreign</code>, repos)</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/flatpak.png" alt="Flatpak catalog showing system and user scopes">
      <p align="center"><sub><strong>Flatpak catalog</strong> — lazy-loaded with distinct <code>:sys</code> and <code>:user</code> scopes</sub></p>
    </td>
    <td width="50%">
      <img src="assets/pkgbuild.png" alt="Opt-in AUR PKGBUILD review modal">
      <p align="center"><sub><strong>PKGBUILD review</strong> (opt-in) — indented wrapping, unified diff, and baseline tracking</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="assets/help.png" alt="Help and keybindings modal">
      <p align="center"><sub><strong>Built-in help (<code>?</code>)</strong> — generated straight from the keymap registry</sub></p>
    </td>
    <td width="50%">
      <img src="assets/cli.png" alt="CLI search output for firefox and ripgrep">
      <p align="center"><sub><strong>Headless CLI</strong> — shares the same search ranking and plan engine as the TUI</sub></p>
    </td>
  </tr>
</table>

## Supported Distros

<p align="center">
  <img src="assets/distros.png" alt="rig running on openSUSE Tumbleweed, Rocky Linux 9, Debian 13, and Arch Linux" width="940">
</p>

| Backend | Distros | Status |
|---|---|---|
| `pacman` | Arch, CachyOS, EndeavourOS | Verified live (host + `archlinux:latest` container) |
| `aur` (`paru`/`yay`) | Arch family | Verified live (`paru v2.2.1` single-PTY official + AUR install/remove, 131k lazy catalog) |
| `apt` | Debian, Ubuntu | Verified live (`debian:stable`, `ubuntu:latest` incl. non-root `sudo-rs` + `Status-Fd`) |
| `dnf` (`dnf5`/`dnf4`) | Fedora, Rocky, RHEL | Verified live (`fedora:latest` `dnf5`, `rockylinux:9` `dnf4`) |
| `apk` | Alpine Linux | Verified live (`alpine:latest` `apk-tools 3.x`) |
| `zypper` | openSUSE Tumbleweed | Verified live (`opensuse/tumbleweed:latest` `--xmlout`) |
| `flatpak` | Linux (`system` & `user`) | Listing, 6.9k lazy catalog, completions, and live `system` install/remove verified |
| `snap` | Linux (`snapd`) | **Experimental / best-effort** — unit-tested against documented CLI output; live `snapd` PTY capture unverified |

If an optional source like `paru`/`yay` or `flatpak` isn't installed, `rig` shows a clean status badge and prompts once (`Install`, `Not now`, or `Ignore`). It never installs tools silently.

## Keybindings

Press `?` anytime in the TUI for the full list.

| Keys | Action |
|---|---|
| `j` / `k` (or `↑` / `↓`) | Move up / down (`g` / `G` jump to top / bottom, `Ctrl+d` / `Ctrl+u` half-page) |
| `/` | Focus search bar |
| `h` / `l` (or `←` / `→`) | Cycle filter chips (`All`, `AUR`, `Flatpak`, `Installed`, repos…) |
| `Tab` / `1`–`3` | Switch between `Install`, `Remove`, and `Updates` |
| `Space` / `c` | Mark package / clear selection |
| `Enter` | Preview dry-run plan and run |
| `u` | Plan full system upgrade |
| `J` / `K` | Scroll detail pane (`d` toggles overlay on narrow screens) |
| `y` / `Y` | Copy package name / full key (`OSC 52`) |
| `v` | Review AUR `PKGBUILD` / diff (when `pkgbuild_review = true`) |
| `r` / `R` | Refresh active catalog / reload `config.toml` |
| `A` | Pick AUR helper (Arch only) |
| `t` / `m` | Cycle theme / toggle reduced motion |
| `?` / `Esc` / `q` | Help / close modal / quit |

### Search Filters

Mix free text with filters inside `/`:

```text
repo:extra ripgrep         # Exact repository match
is:orphan                  # Also: installed, explicit, dep, update, foreign
source:flatpak             # pacman, aur, apt, dnf, zypper, apk, flatpak, snap
size:>50MiB                # Operators: > >= < <= =   Units: B K/KiB M/MiB G/GiB
-is:foreign                # Prefix with - to negate
"static binary"            # Quoted phrase
```

## Configuration

Optional config lives at `$XDG_CONFIG_HOME/rig/config.toml` (run `rig config init` to create one, `rig config check` to validate, `rig config edit` to open in `$EDITOR`).

```toml
[general]
theme = "tokyo-night"          # terminal, tokyo-night, catppuccin-mocha, gruvbox-dark, nord, rose-pine, kanagawa-wave
icons = "auto"                 # auto, ascii, unicode, nerd
reduced_motion = false
aur_helper = "auto"            # auto, paru, yay, none
aur_fetch_policy = "cached"    # cached, live (also flatpak_fetch_policy, snap_fetch_policy)
flatpak_default_scope = "user" # user, system
cache_ttl_hours = 24           # 1..=720 hours for AUR/Flatpak catalog caches
pkgbuild_review = false        # opt-in AUR PKGBUILD review & diff gate
privilege_escalator = "auto"   # auto, sudo, doas
sudo_askpass_mode = "pty"      # pty, socket
sudo_loop = false              # opt-in sudo -n -v keepalive for long mixed builds
terminal_progress = true       # OSC 9;4 terminal progress bar
terminal_osc52 = true          # OSC 52 clipboard copy

[search]
smart_case = true
normalize_latin = true

[updates]
schedule = "off"               # off, weekly, twice-weekly, daily, or systemd OnCalendar
notify = true
refresh_cache = true
guided_checklist = true
background_warmup = false

[keys]
# Optional keybind overrides (see `rig --help` or `?` in-app for defaults)
```

Custom themes go in `~/.config/rig/themes/<name>.toml` with an optional `base` palette and `#RRGGBB` overrides; invalid keys or low WCAG contrast trigger a warning without crashing.

## Safety & Architecture

Five-crate Rust workspace (`edition = "2024"`, MSRV `1.88`):

```text
rig            CLI, tokio runtime, 60 fps loop, DEC ?2026 sync updates, panic hook
├── rig-tui        Pure TEA UI (zero I/O, zero subprocess imports)
├── rig-backends   Backend trait, atomic rkyv caches, 8 package-manager backends
├── rig-exec       PTY + VT engine (avt + pty-process), flock, lock detection, askpass
└── rig-core       Pure domain types, query AST, progress state, config
```

- **No plaintext secrets** — `sudo -A` uses a private Unix socket (`SecretString`, `SO_PEERCRED`); askpass env vars are scrubbed from AUR helpers, `curl`, and `flatpak`.
- **Safe caches & locks** — `rkyv` caches use a `RIGCAT02` header, SIMD `crc32fast`, `bytecheck` validation, and atomic temp + `sync_all` + `rename`. Package locks are inspected via `/proc` or `fcntl(F_GETLK)` and never auto-deleted.
- **Clean terminal exit** — Custom panic hook restores sync updates, mouse capture, alternate screen, and raw mode even under `panic = "abort"`.

## Measured Performance

- **100k catalog cache load (`--release`):** `16.59 ms` validated, `8.39 ms` zero-copy.
- **PTY + VT redraw overhead:** `2.03%` vs `/dev/null` (CI gate `<= 5%`).
- **Warm cache completion (`rig __complete`):** `0.085 s` across 131k AUR packages, `0.009 s` across 3.5k unique Flatpak IDs.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --doc --workspace
cargo test --release -p rig-exec --test overhead -- --nocapture
cargo test --release -p rig-tui nucleo_100k -- --nocapture
cargo deny check
cargo audit
```

## License

Licensed under [GPL-3.0-or-later](LICENSE).
`nucleo` and `nucleo-matcher` are licensed under `MPL-2.0` (compatible with GPLv3+).
