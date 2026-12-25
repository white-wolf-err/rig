# rig Documentation

Welcome to the `rig` documentation. Each fact lives in **one home**; other pages link to it instead of repeating it.

## Section Ownership

| Section | Owns | Links out to |
| --- | --- | --- |
| [Quick starts](#quick-starts) | Shortest path to working output for one mode of use | Learn for concepts, Reference for exports/flags |
| [Learn](#learn) | What each concept is, why it exists, and the order to learn it | Reference on every export mention |
| [Guides](#guides) | Steps and choices for one concrete task | Learn for concepts, Reference for exports |
| [Reference](#reference) | Hand-written entry per public export, CLI command, config key, env var, and keybinding | Learn for the concept behind the entry |

## Quick starts

Choose one mode to get started immediately:

- [TUI mode](quick-starts/tui.md) — Install `rig`, open the interactive UI, search, preview a plan, and run a transaction.
- [CLI mode](quick-starts/cli.md) — Diagnose the host, search packages, preview a dry-run install, and generate completions.
- [Contributor mode](quick-starts/contributor.md) — Clone, run tests and checks, and build a static `musl` binary.

## Learn

Read in order; each chapter builds only on earlier chapters:

1. [Why rig exists](learn/01-why-rig-exists.md) — The problems `rig` solves and the 5-crate workspace layout.
2. [Domain and identity](learn/02-domain-and-identity.md) — Canonical package keys, catalogs, query AST, configuration, and custom repository specs.
3. [Execution engine](learn/03-execution-engine.md) — Single PTY + VT engine, snapshots, honest progress signals, locks, and credential isolation.
4. [Backends and safety](learn/04-backends-and-safety.md) — The `Backend` trait, dry-run plans, reconciliation, safety guards, and all 8 backends.
5. [Caches and operations](learn/05-caches-and-operations.md) — `RIGCAT02` caches, lazy remote catalogs, history, crash recovery, completions, and panic hygiene.
6. [TUI and theming](learn/06-tui-and-theming.md) — Pure TEA loop, keymap registry, fuzzy search, PKGBUILD diffing, themes, accessibility, and layout.

## Guides

Task-focused walkthroughs:

- [Add a new backend](guides/add-a-backend.md)
- [Add a custom repository](guides/add-a-custom-repo.md)
- [Configure themes, icons, and keybindings](guides/configure-themes-and-keys.md)
- [Record and replay PTY fixtures](guides/record-and-replay-fixtures.md)
- [Build and publish a release](guides/release-and-packaging.md)

## Reference

- [CLI commands and flags](reference/cli.md)
- [Configuration (`config.toml`)](reference/config.md)
- [Environment variables and XDG paths](reference/env-and-paths.md)
- [Keybindings](reference/keybindings.md)
- [`rig-core` exports](reference/rig-core.md)
- [`rig-exec` exports](reference/rig-exec.md)
- [`rig-backends` exports](reference/rig-backends.md)
- [`rig-tui` exports](reference/rig-tui.md)

## Automated Checks

Run `python3 scripts/check-docs.py` to verify:

1. **Coverage (two-way):** every public export in `crates/{rig-core,rig-exec,rig-backends,rig-tui}/src/lib.rs` has an entry in `docs/reference/<crate>.md`, and no stale entry remains.
2. **Config and CLI coverage:** every known `config.toml` key in `config_io.rs` and every `Commands`/`ConfigCommand` variant in `cli.rs` is documented in Reference.
3. **Cross-links:** every Reference entry links to Learn, and every inline-code export mention in Learn and Guides links to its Reference entry.
4. **Links and anchors:** every relative `.md` link and `#anchor` resolves to an existing file and heading.
5. **URL list and redirects:** every page and heading anchor matches committed [`url-list.txt`](url-list.txt); any removed URL requires an entry in `docs/redirects.md`.

What no script can judge (sentence clarity, problem-first order, glossary discipline, and one-home-per-fact) is reviewed manually against [`GLOSSARY.md`](../GLOSSARY.md).

## Additional Project Files

- [`AGENTS.md`](../AGENTS.md) — Contributor/agent guide, invariants, quality gates, and recommended skills.
- [`GLOSSARY.md`](../GLOSSARY.md) — Canonical terms used across code and docs.
- [`CHANGELOG.md`](../CHANGELOG.md) — Release history and milestone record.
- [`README.md`](../README.md) — Overview, screenshots, and quick install snippet.
