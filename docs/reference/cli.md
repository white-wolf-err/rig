# CLI Commands and Flags Reference

Every subcommand and flag mirrors `crates/rig/src/cli.rs`. Help text adapts automatically to the detected distro (hiding AUR flags off Arch, hiding `--all` when only one source exists, and hiding internal `exec` and `__complete` everywhere).

Learn concept: [Why rig exists](../learn/01-why-rig-exists.md), [Caches and operations](../learn/05-caches-and-operations.md).

## Global flags

```text
rig [--aur | --all | --official] [--color <auto|always|never>]
    [--icons <auto|ascii|unicode|nerd>] [--theme <id>]
    [--backend <id> | --source <id>] [--reduced-motion]
    [--aur-helper <auto|paru|yay|none>] [--config <path>]
    [--backends] [--json]
```

| Flag | Default | Effect |
| --- | --- | --- |
| `--aur` | `false` | Open the TUI focused on installed/live AUR packages (Arch only). Conflicts with `--all`, `--official`. |
| `--all` | `false` | Open the TUI across all available sources (official repos, AUR on Arch, Flatpak when present). |
| `--official` | `false` | Limit the TUI to official repository packages only (Arch only). |
| `--color <mode>` | config/env | Force color output (`auto`, `always`, `never`). See [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons). |
| `--icons <mode>` | config/env | Icon glyph set (`auto`, `ascii`, `unicode`, `nerd`). `nerd` requires a patched font. |
| `--theme <id>` | config | Override configured theme (`terminal`, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`, or custom filename stem). |
| `--backend <id>` / `--source <id>` | auto | Scope execution to one backend (`pacman`, `aur`, `apt`, `dnf`, `zypper`, `apk`, `flatpak`, `snap`). |
| `--reduced-motion` | `false` | Disable spinners and animations. |
| `--aur-helper <mode>` | config | Override AUR helper (`auto`, `paru`, `yay`, `none`) for this run (Arch only). |
| `--config <path>` | XDG path | Load an explicit `config.toml` file. |
| `--backends` | `false` | Print detected backend availability and exit (`--json` emits structured JSON). |
| `--json` | `false` | Emit structured JSON where supported (`--backends`, `status`, `list`, `self-update`, `doctor`, `history`). |
| `--askpass-client <path>` | hidden | Internal `SUDO_ASKPASS` socket client invoked by `sudo -A`. |

## Subcommands

### `search`

```text
rig search [--aur | --flatpak | --all] <query...>
```

Search packages with free text and [Query AST](../learn/02-domain-and-identity.md#query-ast) filters (`repo:`, `is:`, `source:`, `size:`).

### `list`

```text
rig list [--aur | --flatpak | --all] [--installed] [--updates] [--orphans] [--explicit] [--foreign] [-i | --info] [--json]
```

List packages matching the given state flags across the active [Catalog](../learn/02-domain-and-identity.md#catalogs). `--installed` behaves like `pacman -Q`; `-i` / `--info` prints full native package metadata blocks (like `pacman -Qi`, defaulting to installed packages when no state filter is set); `--json` emits structured JSON (`schema: 1`).

### `info`

```text
rig info [--aur | --flatpak | --all] <package>
```

Show full metadata for `name`, `repo/name`, `aur/name`, or a Flatpak app ID.

### `install`

```text
rig install [--aur | --flatpak | --all] [--dry-run] [--yes] <packages...>
```

Also accepts local package paths (`.deb`, `.rpm`, `.pkg.tar.zst`, `PKGBUILD`, `.flatpak`, `.flatpakref`, `.AppImage`, tarballs) and exported JSON manifests (`rig export` `.json` files — rejects manifests from a different distro family, skips already-installed packages, and reports local apps / missing backends / unresolved packages for manual install).

Compute and print a [Transaction Plan](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation) (showing `(system)`/`(user)` scope for Flatpak targets), prompt `[Y/n]` (unless `--yes`), and execute through the [PTY Engine](../learn/03-execution-engine.md#pty-engine). Explicit `aur/`, `flatpak/`, `snap/`, and reverse-DNS Flatpak IDs auto-route without `--all`, and Arch official + AUR targets chain in one PTY to reuse `sudo`'s per-TTY ticket. Bare empty prefixes (`aur/`, `flatpak/`, `snap/`) exit `2`. Pass `-` to read package names from stdin. Local package and archive paths (`.deb`, `.rpm`, `.pkg.tar.{zst,xz,gz}`, `PKGBUILD` / `*.pkgbuild` / directory containing `PKGBUILD`, `.flatpak`, `.flatpakref`, `.AppImage`, `.tar.{gz,xz,zst,bz2}`) auto-route to their matching host backend (with PKGBUILD review and askpass-scrubbed `makepkg -si --needed` as unprivileged user) or to `rig app` for user-only AppImages and tarballs. Do not mix local paths and repo names in one invocation.

### `remove`

```text
rig remove [--aur | --flatpak | --all] [--dry-run] [--yes] <packages...>
```

Compute and print a removal [Transaction Plan](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation). Removing a [Protected Package](../learn/04-backends-and-safety.md#protected-packages) always requires typing exact `CONFIRM`, even with `--yes`. Pass `-` to read package names from stdin.

### `update`

```text
rig update [--aur | --flatpak | --all] [--dry-run] [--yes]
```

Preview and run a full system upgrade (on Arch, always full `pacman -Syu`, never partial upgrades). When `[updates].guided_checklist = true`, prints a brief pre-update Arch News headline (when Arch/CachyOS is online) and a post-update checklist (`.pacnew`/`.pacsave`/`.rpmnew`/`.dpkg-new`/`.apk-new`, orphans, cache size, and reboot/kernel status). See [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `check-updates`

```text
rig check-updates [--notify] [--refresh-cache] [--force] [--json]
```

Read-only, non-root check across the native package manager (`checkupdates` on Arch — never `pacman -Sy`, `--cacheonly` on DNF, `--no-refresh` on Zypper, `--no-network` on APK, local lists on APT), AUR (`-Qua`), Flatpak (`remote-ls --updates`), and Snap (`refresh --list`). With `--refresh-cache`, warms user-owned `.rkyv` caches only. With `--notify`, sends one `notify-send` desktop alert per configured schedule cooldown (`--force` bypasses cooldown).

### `schedule`

```text
rig schedule [status | enable | disable | set <off|weekly|twice-weekly|daily|OnCalendar>]
```

Inspect or manage opt-in scheduled update checks using zero-daemon `systemd --user` timer units (`rig-check-updates.{service,timer}` with `OnStartupSec=5m` and `Persistent=true`). On hosts without a `systemd --user` bus, prints a ready-to-use `cron` entry instead.

### `setup`

```text
rig setup [--dry-run] [--yes]
```

Detect the host OS and primary package manager, report present vs. missing optional helpers (`expac`, `pacman-contrib`, `curl`, `gzip`, `flatpak`, and `paru`/`yay` on Arch when available in official repos), offer to add the `flathub` `--user` remote, initialize default `config.toml` if missing, and install or update shell completions (`zsh`, `bash`, `fish`) while skipping up-to-date scripts. Also detects and prompts interactively to remove user-owned duplicate completion files, legacy `rig completions` / `source` rc lines (atomic rewrite; skipped under `--yes`), and stale zsh `zcompdump*` caches. `--dry-run` prints the plan without making changes; `--yes` applies safe defaults without interactive prompts (never piping remote URLs to a shell, running partial upgrades, or editing shell rc files).

### `completions`

```text
rig completions <zsh|bash|fish>
```

Print a distro-aware shell completion script (hides AUR off Arch). Skips Tokio, tracing, locks, and network access.

### `status`

```text
rig status [--offline | --no-updates] [--updates] [--json]
```

Show real package and system metrics: distro, kernel, primary backend version, local routing-table network state, installed package counts broken down by source (official vs. AUR/foreign on Arch, Flatpak `system`/`user` apps and runtimes, Snap), explicit/dependency/orphan counts, total installed disk size and top 5 largest packages, concurrent read-only update counts (`--updates` prints the pending package list; `--offline` skips network checks honestly without reporting `0`), locks, package cache size, `.pacnew`/`.rpmnew`/`.dpkg-new`/`.apk-new` drift count, reboot hint, active recovery marker, and last recorded transaction.

### `self-update`

```text
rig self-update [--check] [--dry-run] [--yes] [--json]
```

Opt-in manual updater fetching the latest `rig` release metadata and `SHA256SUMS` from GitHub Releases over HTTPS (using `curl` with askpass env vars scrubbed). Verifies the exact 64-hex SHA-256 digest and downloaded binary's `--version` output before atomically replacing the current executable. Refuses non-writable directories without escalating privileges.

### `doctor`

```text
rig doctor [--json]
```

Diagnose detected backends, local routing-table network state (`route_up`/`offline`/`unknown`, zero DNS/HTTP traffic), locks, privilege escalators and `sudo` timestamp caveats, `RIGCAT02` caches with ages (including `aur-catalog.rkyv`, `flatpak-catalog.rkyv`, and `installed-extras.rkyv`), shell completion drift/shadowing and stale zsh `zcompdump*`, terminal settings, and stale `active_run.json` recovery status.

### `config`

Manage `$XDG_CONFIG_HOME/rig/config.toml` ([Configuration Reference](config.md)):

- **`path`** — Print the active `config.toml` path.
- **`init`** (`--force`) — Write a documented default `config.toml`.
- **`check`** — Validate `config.toml` and report unknown or invalid keys.
- **`edit`** — Open `config.toml` in `$VISUAL` or `$EDITOR`.
- **`aur-helper`** (`[mode]`) — Show or persist `auto`, `paru`, `yay`, or `none` (Arch only).

### `clean`

```text
rig clean [--cache] [--orphans] [--uninstalled] [--aur-cache] [--flatpak] [--rig-cache] [--all] [--keep <N>] [--dry-run] [--yes] [--json]
```

Preview real reclaimable sizes and clean native package caches (Arch `paccache -k <N>`, APT `apt-get clean`, DNF `clean all`, Zypper `clean --all`, APK `cache clean`), uninstalled Arch cached archives (`--uninstalled`, `paccache -ruk0`), orphan dependencies (`--orphans`), cloned AUR helper build directories (`--aur-cache`, preserving `packages.aur`/`vcs.json`/`completion.cache`), unused Flatpak runtimes (`--flatpak`), and `rig`'s internal `*.rkyv` caches and `rig.log.1` (`--rig-cache`). With no category flag, defaults to `--cache` + `--orphans` and lists other available categories; `--all` selects every safe category for the host. Also accessible interactively inside the TUI Status modal via `c`.

### `app`

```text
rig app <install | update | list | info | verify | remove> ...
```

Manage user-installed AppImages and tarballs without root under `$XDG_DATA_HOME/rig/apps/` with an atomic `apps.json` registry (`schema: 1`), SHA-256 checksums, managed symlinks in `~/.local/bin/`, and optional `.desktop` files in `~/.local/share/applications/rig-app-<id>.desktop`:

- **`install <file>`** (`--name`, `--bin`, `--exec`, `--version-label`, `--no-link`, `--no-desktop`, `--dry-run`, `--yes`) — Validates tarballs against path traversal, device nodes, and escaping symlinks before extraction; never auto-executes AppImages.
- **`update <name> <file>`** (`--exec`, `--version-label`, `--dry-run`, `--yes`) — Atomically swaps in a newer local AppImage or tarball with backup rollback on failure.
- **`list`** (`--json`) — Lists tracked local apps with kind, version (or `unknown`), and disk size.
- **`info <name>`** (`--json`) — Shows full metadata, SHA-256, paths, symlink, and `.desktop` entry.
- **`verify [name]`** (`--json`) — Re-checks executables, symlinks, `.desktop` files, and AppImage SHA-256 checksums for drift.
- **`remove <name>`** (`--dry-run`, `--yes`) — Deletes only `rig`-managed paths, owned symlinks, and `rig-app-<id>.desktop`.

### `files`

```text
rig files <package>
```

List files installed by an existing package.

### `owns`

```text
rig owns <path>
```

Print which installed package owns `<path>`.

### `export`

```text
rig export [--explicit | --include-deps] [--no-aur] [--no-flatpak] [--no-snap] [--no-local-apps] [--json | --plain] [-o <path>] [-i]
```

Export installed packages as a structured JSON manifest (`schema: 1`, `format: "rig-export"`) that `rig install <path.json>` can apply on a matching distro family. Defaults to explicitly installed packages only, prompts interactively on a terminal when no selection flags are given (or with `-i` / `--interactive`), writes atomically when `-o` / `--output` is set, and keeps legacy one-name-per-line output under `--plain`. Tracks native repo packages, Arch AUR/foreign packages, Flatpak apps (preserving `system`/`user` scope and origin remote), Snap packages, tracked local AppImages/tarballs (for manual install reporting), and non-repo local packages.

### `history`

```text
rig history [--limit <N>] [--json]
```

Display recent transactions from `history.jsonl` with UTC timestamps (default limit `20`). See [History, crash recovery, and logging](../learn/05-caches-and-operations.md#history-crash-recovery-and-logging).

### `exec`

Hidden internal debugging subcommand:

```text
rig exec [--interactive] <cmd...>
```

Runs an arbitrary command inside `rig`'s [PTY Engine](../learn/03-execution-engine.md#pty-engine) pane.

### `__complete`

Hidden cache-only completion helper:

```text
rig __complete [args...]
```

Streams validated `rkyv` caches without Tokio, tracing, subprocesses, or network access. Recognizes `--backend`/`--source`, `--flatpak`, `aur/`, `flatpak/`, and `--all`. See [Fast cache-only completions](../learn/05-caches-and-operations.md#fast-cache-only-completions).
