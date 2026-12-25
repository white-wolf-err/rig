# Quick Start: CLI Mode

Run headless diagnostics, search packages, preview a dry-run install, and enable shell completions using [CLI commands](../reference/cli.md).

## 1. Install `rig`

Install the static release binary or run `./install.sh --completions` as shown in [TUI mode](tui.md#1-install-rig).

## 2. Diagnose your host

```bash
rig doctor
rig --backends
```

[`rig doctor`](../reference/cli.md#doctor) reports detected [Backends](../learn/04-backends-and-safety.md#backend-trait), [Lock Detection](../learn/03-execution-engine.md#lock-detection) state, privilege escalation tools, [Cache](../learn/05-caches-and-operations.md#rigcat02-caches) status, and terminal color capabilities.

## 3. Search and inspect

```bash
rig search ripgrep
rig search 'repo:extra size:<20MiB ripgrep'
rig info ripgrep
```

On Arch hosts, pass `--aur` to include [AUR](../learn/04-backends-and-safety.md#aur-backend), or `--all` to search every available source.

## 4. Preview and install

```bash
rig install --dry-run ripgrep
rig install ripgrep
```

Without `--dry-run`, `rig` displays the [Transaction Plan](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation) and prompts `[Y/n]`. Removing a [Protected Package](../learn/04-backends-and-safety.md#protected-packages) always requires typing exact `CONFIRM`, even with `--yes`.

## 5. Enable shell completions

```bash
rig completions zsh  > ~/.local/share/zsh/site-functions/_rig
rig completions bash > ~/.local/share/bash-completion/completions/rig
rig completions fish > ~/.config/fish/vendor_completions.d/rig.fish
```

Completions call [`rig __complete`](../reference/cli.md#__complete), which reads validated [Lazy Catalogs](../learn/05-caches-and-operations.md#lazy-catalogs) with zero network or subprocess calls.

## 6. Next steps

- Inspect every subcommand and flag in [CLI Reference](../reference/cli.md).
- Create a config file with `rig config init` and see [Configuration Reference](../reference/config.md).
