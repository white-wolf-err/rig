# Environment Variables and XDG Paths Reference

Learn concepts: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons), [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass), and [Caches and operations](../learn/05-caches-and-operations.md).

## Environment variables read by `rig`

| Variable | Effect |
| --- | --- |
| `TERM` | Color-depth and icon auto-detection (`dumb` selects monochrome + ASCII + reduced motion). |
| `COLORTERM` | `truecolor` or `24bit` enables 24-bit RGB theme colors. |
| `NO_COLOR` | Non-empty value forces monochrome output (also passes `--color never` to `pacman`). |
| `CLICOLOR` | `0` forces monochrome output unless overridden. |
| `CLICOLOR_FORCE` | Non-empty non-`0` value forces color output. |
| `NO_MOTION` | Truthy value (`!= ""`, `0`, `false`) enables reduced motion. |
| `REDUCED_MOTION` | Alias for `NO_MOTION`. |
| `LC_ALL` / `LANG` | Used on startup for UTF-8 icon auto-detection. Child commands always receive `LC_ALL=C` and `LANG=C` for stable parsing. |
| `VISUAL` / `EDITOR` | Editor launched by `rig config edit`. |
| `PATH` | Searched by [`find_in_path`](rig-exec.md#find_in_path) (`EXEC_OK`, empty segments skipped) for package managers and escalators. |
| `HOME` | Fallback root for user-local paths (including Flatpak user scope). |
| `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` | Resolved via `xdg::BaseDirectories::with_prefix("rig")`. |

## Environment variables scrubbed or rejected

- `RIG_SUDO_PASS` is permanently banned and removed from child environments.
- `SUDO_ASKPASS`, `SSH_ASKPASS`, `GIT_ASKPASS`, `SSH_ASKPASS_REQUIRE`, `SUDO_PROMPT`, and `ASKPASS` are scrubbed from AUR helpers, `curl`, `flatpak`, `snap`, and `makepkg` trees.
- `COLUMNS` and `LINES` are stripped from child environments so the PTY's `TIOCSWINSZ` dimensions remain authoritative.

## XDG file layout

| Path | Purpose |
| --- | --- |
| `$XDG_CONFIG_HOME/rig/config.toml` | User configuration ([Configuration Reference](config.md)). |
| `$XDG_CONFIG_HOME/rig/themes/*.toml` | Optional custom theme overrides (`<= 64 KiB`). |
| `$XDG_CACHE_HOME/rig/catalog-<distro>.rkyv` | Atomic `RIGCAT02` official catalog cache invalidated by [`SourceStamp`](rig-backends.md#sourcestamp). |
| `$XDG_CACHE_HOME/rig/aur-catalog.rkyv` | Lazy full AUR catalog cache (`ETag`/`304`, offline fallback). |
| `$XDG_CACHE_HOME/rig/flatpak-catalog.rkyv` | Lazy full Flatpak catalog cache (`system` + `user` scopes). |
| `$XDG_DATA_HOME/rig/apps.json` | Atomic registry (`schema: 1`) of user-installed AppImages and tarballs managed by `rig app`. |
| `$XDG_DATA_HOME/rig/apps/<id>/` | Managed AppImage files and safely extracted tarball directories (`0700` dir, zero root). |
| `$XDG_DATA_HOME/applications/rig-app-<id>.desktop` | Optional desktop entry written by `rig app install` / `update`. |
| `$XDG_BIN_HOME/<bin>` / `~/.local/bin/<bin>` | Managed symlink pointing inside `$XDG_DATA_HOME/rig/apps/<id>/`. |
| `$XDG_STATE_HOME/rig/rig.log` | Tracing log file (`0600`, `O_NOFOLLOW`, rotates above 5 MiB). |
| `$XDG_STATE_HOME/rig/history.jsonl` | UTC-timestamped transaction history log. |
| `$XDG_STATE_HOME/rig/active_run.json` | In-flight transaction crash marker (cleared cleanly on exit). |
| `$XDG_STATE_HOME/rig/last-update-notify.json` | Cooldown state for `rig check-updates --notify` so alerts match the configured schedule. |
| `$XDG_CONFIG_HOME/systemd/user/rig-check-updates.{service,timer}` | Opt-in user timer units written by `rig schedule enable` / `set`. |
| `$XDG_STATE_HOME/rig/pkgbuilds/` | Opt-in AUR `PKGBUILD` baseline files (`0700` dir, `0600` files, `O_NOFOLLOW`). |
| `$XDG_RUNTIME_DIR/rig/rig.lock` | Instance `flock(2)` file (falls back to `$XDG_STATE_HOME/rig/rig.lock`; never unlinked). |
