# Quick Start: TUI Mode

Open the interactive [TUI](../learn/06-tui-and-theming.md#tea-loop), search packages, preview a [Transaction Plan](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation), and run your first transaction.

## 1. Install `rig`

Download the latest static `x86_64` release binary and verify its checksum:

```bash
curl -fsSL https://github.com/white-wolf-err/rig/releases/latest/download/rig -o ~/.local/bin/rig
curl -fsSL https://github.com/white-wolf-err/rig/releases/latest/download/SHA256SUMS -o /tmp/rig.SHA256SUMS
chmod +x ~/.local/bin/rig
(cd ~/.local/bin && grep ' rig$' /tmp/rig.SHA256SUMS | sha256sum -c -)
rm /tmp/rig.SHA256SUMS
```

Or build and install from source (works on both `x86_64` and `aarch64`):

```bash
git clone https://github.com/white-wolf-err/rig.git
cd rig
./install.sh --completions
```

If `~/.local/bin` is not on your `PATH`, `./install.sh` appends it to your shell startup file automatically (pass `--no-modify-path` to skip).

## 2. Launch the TUI

```bash
rig
```

`rig` opens immediately using its cached [Catalog](../learn/02-domain-and-identity.md#catalogs) and refreshes in the background.

## 3. Search, preview, and run

1. Press `/` to focus search and type a package name or [Query AST](../learn/02-domain-and-identity.md#query-ast) filter (for example, `repo:extra ripgrep`).
2. Press `h` or `l` to cycle [Filter Chips](../learn/06-tui-and-theming.md#filter-chips) (`All`, `AUR`, `Flatpak`, `Snap`, `Installed`, `Not Installed`, and repos).
3. Press `Space` to mark packages, then `Enter` to preview the dry-run [Transaction Plan](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).
4. Press `Enter` to run inside the [PTY Engine](../learn/03-execution-engine.md#pty-engine) modal (or `Esc` to cancel).
5. When finished, press `Enter` or `Esc` to close the summary screen, or `t` / `l` to inspect full output.

## 4. Next steps

- Press `?` for the full [Keybindings](../reference/keybindings.md) overlay.
- Press `,` to open the live Settings menu backed by [`config.toml`](../reference/config.md).
- Press `a` to add a repository — see [Add a custom repository](../guides/add-a-custom-repo.md).
- Read [Why rig exists](../learn/01-why-rig-exists.md) to learn how `rig` works.
