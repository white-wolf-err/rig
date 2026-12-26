# Changelog

All notable changes to `rig` are documented in this file.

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
