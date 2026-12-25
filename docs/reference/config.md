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
| `aur_helper` | `auto` \| `paru` \| `yay` \| `none` | `"auto"` | Preferred AUR helper on Arch. |
| `aur_eager_preload` | bool | `false` | Reserved option controlling eager AUR preloading. |
| `pkgbuild_review` | bool | `false` | Opt-in gate requiring `PKGBUILD` review/diff before AUR installs/upgrades. |
| `ignore_missing_aur_helper` | bool | `false` | Suppress the missing AUR helper prompt on Arch. |
| `ignore_missing_flatpak` | bool | `false` | Suppress the missing Flatpak prompt. |
| `terminal_progress` | bool | `true` | Emit `OSC 9;4` progress indicators (cleared on exit and panic). |
| `terminal_osc52` | bool | `true` | Emit `OSC 52` clipboard sequences for `y` / `Y`. |
| `remove_flags` | `string[]` | `[]` | Extra backend-specific flags forwarded on removals. |
| `default_exec_mode` | `non-interactive` \| `interactive` | `"non-interactive"` | Default execution mode for confirmed transactions. |
| `scrollback_rows` | integer (`1000..=50000`) | `5000` | Clamped finalized rows retained per PTY transaction. |
| `show_terminal_pane` | bool | `true` | Expand the live terminal pane by default while a command runs. |
| `omarchy_guard_bypass` | bool | `false` | Reserved compatibility flag for Omarchy systems. |

## `[search]`

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `smart_case` | bool | `true` | Case-insensitive matching unless query contains uppercase letters. |
| `normalize_latin` | bool | `true` | Fold Latin diacritics during fuzzy matching. |

## `[keys]`

Map of `action_name = "<key_spec>"` overrides validated by [`Keymap`](rig-tui.md#keymap) and [`parse_key_spec`](rig-tui.md#parse_key_spec). See [Keybindings Reference](keybindings.md) for every valid action name.

## Custom theme files (`$XDG_CONFIG_HOME/rig/themes/<name>.toml`)

Optional TOML files (`<= 64 KiB`, regular file only) accepting `display_name`, optional `base` palette name, and `#RRGGBB` overrides for `surface`, `bg`, `surface_alt`, `selection_bg`, `selection_fg`, `text`, `text_muted`, `accent`, `accent_alt`, `success`, `warning`, `danger`, `info`, `border`, `border_ui`, `border_focus`, `repo_core`, `repo_extra`, `repo_multilib`, `repo_aur`, and `repo_thirdparty`.
