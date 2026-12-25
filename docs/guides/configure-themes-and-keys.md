# Configure Themes, Icons, and Keybindings

Customize `rig`'s palette, icon set, motion, search behavior, and key bindings live or via `config.toml`.

**What it assumes:** [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry), and [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

## 1. Change settings inside the TUI

Press `,` to open the live Settings menu.

- `j` / `k` (or `↑` / `↓`) selects a row.
- `Space`, `Enter`, `l`, or `h` (or `←` / `→`) toggles or cycles the value.
- Changes apply immediately and write atomically to `config.toml` while preserving comments, CRLF endings, and root keys.
- Press `R` at any time to reload `config.toml` from disk.

Press `t` on the main screen to cycle [`BUILTIN_THEMES`](../reference/rig-tui.md#builtin_themes) directly.

## 2. Edit `config.toml` directly

Initialize and open the file with [`rig config`](../reference/cli.md#config):

```bash
rig config init
rig config edit
rig config check
```

See [Configuration Reference](../reference/config.md) for every section, key, type, and default value.

## 3. Create a custom theme

Drop a TOML file (regular file, `<= 64 KiB`) into `$XDG_CONFIG_HOME/rig/themes/my-ocean.toml`:

```toml
display_name = "My Ocean"
base = "tokyo-night"
accent = "#00d4ff"
border_focus = "#00d4ff"
```

Select it by setting `theme = "my-ocean"` under `[general]` in `config.toml` (or `--theme my-ocean`). Invalid hex strings fail safely back to the default theme with a warning toast; low-contrast pairs emit warnings from [`theme_contrast_warnings`](../reference/rig-tui.md#theme_contrast_warnings).

## 4. Override keybindings

Add `[keys]` entries using action names from [Keybindings Reference](../reference/keybindings.md) and specs accepted by [`parse_key_spec`](../reference/rig-tui.md#parse_key_spec) (`Ctrl+q`, `Alt+j`, `Shift+Tab`, `F1`, `Space`, or single characters):

```toml
[keys]
quit = "Ctrl+q"
settings = "F2"
add_repo = "Ctrl+a"
```

Conflicts and unknown action names never crash `rig`; they display as a status notice on startup or reload (`R`).
