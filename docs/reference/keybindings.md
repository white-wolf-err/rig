# Keybindings Reference

Every top-level binding below comes directly from [`KEYBINDINGS`](rig-tui.md#keybindings) in `crates/rig-tui/src/keymap.rs`. Override any binding under `[keys]` in `config.toml` using its action name.

Learn concept: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

## Global bindings (`Navigation & Tabs`)

| Default keys | `[keys]` action name | Description |
| --- | --- | --- |
| `a` | `add_repo` / `open_add_repo` | Open Add Custom Repository modal (URL, COPR, PPA, Flatpak). |
| `,` | `settings` / `open_settings` | Open live Settings menu. |
| `A` | `aur_helper` / `open_aur_helper_picker` | Choose AUR helper (`auto`, `paru`, `yay`, `none`; Arch only). |
| `R` | `reload_config` | Reload `config.toml` and theme. |
| `/` | `focus_search` | Focus search bar. |
| `Tab` / `1`–`3` | `next_tab`, `switch_install`, `switch_remove`, `switch_updates` | Switch `Install` / `Remove` / `Updates`. |
| `Shift+Tab` | `prev_tab` | Previous tab. |
| `d` | `toggle_detail` | Toggle detail pane / overlay on narrow and medium screens. |
| `t` | `cycle_theme` | Cycle color theme and persist to `config.toml`. |
| `m` | `toggle_reduced_motion` | Toggle reduced motion. |
| `?` | `toggle_help` | Toggle keybindings help overlay. |
| `q` | `quit` | Quit `rig` from top level. |

## Package list bindings (`Package List & Actions`)

| Default keys | `[keys]` action name | Description |
| --- | --- | --- |
| `j` / `↓` | `move_down` | Move selection down. |
| `k` / `↑` | `move_up` | Move selection up. |
| `h` / `←` | `prev_filter` | Previous filter chip. |
| `l` / `→` | `next_filter` | Next filter chip. |
| `J` | `scroll_detail_down` | Scroll Package Info pane down. |
| `K` | `scroll_detail_up` | Scroll Package Info pane up. |
| `Ctrl+d` / `PgDn` | `half_page_down` | Half-page down. |
| `Ctrl+u` / `PgUp` | `half_page_up` | Half-page up. |
| `g` / `Home` | `go_top` | Jump to first package. |
| `G` / `End` | `go_bottom` | Jump to last package. |
| `Space` | `toggle_mark` | Mark or unmark package in queue. |
| `c` | `clear_marks` | Clear all selected packages. |
| `Enter` | `primary_action` | Plan and execute marked or selected packages. |
| `u` | `system_upgrade` | Plan full system upgrade. |
| `r` | `refresh_catalog` | Refresh active catalog (or lazy source cache on `AUR`/`Flatpak`/`Snap`). |
| `v` | `view_pkgbuild` | Review AUR `PKGBUILD` / diff (when `pkgbuild_review = true`). |
| `y` | `copy_name` / `copy_package_name` | Copy selected package name (`OSC 52`). |
| `Y` | `copy_install` / `copy_install_command` | Copy install command (`OSC 52`). |
| `f` | `cycle_remove_filter` | Cycle `Remove` tab filter chip. |

## Overlays

| Key | `[keys]` action name | Description |
| --- | --- | --- |
| `Esc` | `back_out` | Close innermost modal or exit search (never quits). |

## Transaction / Exec modal keys

| Key | State | Effect |
| --- | --- | --- |
| `t` | Running / finished | Toggle live terminal pane (or `Output` ↔ `Summary` once finished). |
| `i` | Running | Enter interactive PTY input forwarding. |
| `Ctrl+]` | Interactive | Leave interactive PTY input forwarding. |
| `PgUp` / `PgDn` | Running / expanded | Scroll terminal scrollback buffer. |
| `c` | Running | Cancel running transaction (double-confirm `[y/c]`). |
| `l` | Finished | Toggle Full Log scrolled to top of scrollback. |
| `r` | Failed (with plan) | Retry transaction interactively. |
| `Enter` / `Esc` | Finished | Close summary/output modal. |

## Settings modal keys (`,`)

| Key | Effect |
| --- | --- |
| `j` / `k` (or `↑` / `↓`) | Move between settings. |
| `Space` / `Enter` / `l` / `→` | Toggle or cycle next value (applies live and saves). |
| `h` / `←` | Cycle previous value (applies live and saves). |
| `R` | Reload `config.toml` from disk. |
| `Esc` / `,` / `q` | Close Settings modal. |
