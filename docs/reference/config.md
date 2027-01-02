# Configuration (`config.toml`) Reference

Default path: `$XDG_CONFIG_HOME/rig/config.toml` (override with `--config <path>`). Unknown or invalid keys never crash `rig`; they emit a warning toast and fall back to defaults.

Learn concept: [Configuration types](../learn/02-domain-and-identity.md#configuration-types). Task guide: [Configure themes, icons, and keybindings](../guides/configure-themes-and-keys.md).

## `[general]`

| Key | Type / Values | Default | Notes |
| --- | --- | --- | --- |
| `theme` | string / `ThemeId` | `"terminal"` | Built-in (`terminal`, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`) or custom filename stem under `themes/`. |
| `color` | `auto` \| `always` \| `never` | `"auto"` | Color output mode. Overridden by `--color`. |
| `icons` | `auto` \| `ascii` \| `unicode` \| `nerd` | `"auto"` | `auto` selects only `ascii` or `unicode`; `nerd` is opt-in. |
| `reduced_motion` | bool | `false` | Disables spinners and animations. Also set by `NO_MOTION` or `REDUCED_MOTION`. |
| `privilege_escalator` | `auto` \| `sudo` \| `doas` | `"auto"` | Escalator selection policy. See [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass). |
| `sudo_askpass_mode` | `pty` \| `socket` | `"pty"` | Password prompt path (`pty` interactive or `socket` Unix-socket `SUDO_ASKPASS`). |
| `sudo_loop` | bool | `false` | Opt-in non-interactive `sudo -n -v` keepalive during long mixed builds (never stores passwords or leaks askpass vars). |
| `aur_helper` | `auto` \| `paru` \| `yay` \| `none` | `"auto"` | Preferred AUR helper on Arch. |
| `aur_fetch_policy` | `cached` \| `live` | `"cached"` | AUR catalog lookup policy (`cached` uses `aur-catalog.rkyv`, `live` bypasses cache). |
| `aur_eager_preload` | bool | `false` | Preload the AUR catalog automatically after TUI startup on Arch hosts. |
| `flatpak_fetch_policy` | `cached` \| `live` | `"cached"` | Flatpak catalog lookup policy (`cached` uses `flatpak-catalog.rkyv`, `live` queries remotes directly). |
| `flatpak_default_scope` | `user` \| `system` | `"user"` | Default scope for `flatpak/<id>` CLI installs when no remote scope is explicit. |
| `snap_fetch_policy` | `cached` \| `live` | `"cached"` | Snap featured listing lookup policy (`cached` reuses in-memory session list, `live` re-queries `snap find`). |
| `cache_ttl_hours` | integer (`1..=720`) | `24` | Freshness window in hours for AUR and Flatpak catalog caches. |
| `pkgbuild_review` | bool | `false` | Opt-in gate requiring `PKGBUILD` review/diff before AUR installs/upgrades. |
| `ignore_missing_aur_helper` | bool | `false` | Suppress the missing AUR helper prompt on Arch. |
| `ignore_missing_flatpak` | bool | `false` | Suppress the missing Flatpak prompt. |
| `terminal_progress` | bool | `true` | Emit `OSC 9;4` progress indicators (cleared on exit and panic). |
| `terminal_osc52` | bool | `true` | Emit `OSC 52` clipboard sequences for `y` / `Y`. |
| `remove_flags` | `string[]` | `[]` | Reserved: extra backend-specific flags for removals (parsed into config/state; not yet forwarded by backends). |
| `default_exec_mode` | `non-interactive` \| `interactive` | `"non-interactive"` | Default execution mode for confirmed transactions. |
| `scrollback_rows` | integer (`1000..=50000`) | `5000` | Clamped finalized rows retained per PTY transaction. |
| `show_terminal_pane` | bool | `true` | Expand the live terminal pane by default while a command runs. |
| `omarchy_guard_bypass` | bool | `false` | Reserved compatibility flag for Omarchy systems. |

## `[search]`

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `smart_case` | bool | `true` | Case-insensitive matching unless query contains uppercase letters. |
| `normalize_latin` | bool | `true` | Fold Latin diacritics during fuzzy matching. |

## `[updates]`

| Key | Type / Values | Default | Notes |
| --- | --- | --- | --- |
| `schedule` | `off` \| `weekly` \| `twice-weekly` \| `daily` \| `"<OnCalendar>"` | `"off"` | Update-check cadence used by scheduled checks. |
| `notify` | bool | `true` | Send desktop notification (`notify-send`) when updates are found. |
| `refresh_cache` | bool | `true` | Refresh user-owned `.rkyv` caches during scheduled update checks. |
| `guided_checklist` | bool | `true` | Run optional pre-/post-update checklist (news, `.pacnew`/`.rpmnew`, orphans, reboot status). |
| `background_warmup` | bool | `false` | Warm stale user-owned caches asynchronously after TUI startup. |

## `[keys]`

Map of `action_name = "<key_spec>"` overrides validated by [`Keymap`](rig-tui.md#keymap) and [`parse_key_spec`](rig-tui.md#parse_key_spec). See [Keybindings Reference](keybindings.md) for every valid action name.

## Custom theme files (`$XDG_CONFIG_HOME/rig/themes/<name>.toml`)

Optional TOML files (`<= 64 KiB`, regular file only) accepting `display_name`, optional `base` palette name, and `#RRGGBB` overrides for `surface`, `bg`, `surface_alt`, `selection_bg`, `selection_fg`, `text`, `text_muted`, `accent`, `accent_alt`, `success`, `warning`, `danger`, `info`, `border`, `border_ui`, `border_focus`, `repo_core`, `repo_extra`, `repo_multilib`, `repo_aur`, and `repo_thirdparty`.
