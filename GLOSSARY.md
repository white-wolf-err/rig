# Glossary

Single-sense terms used across `rig`'s code and documentation. Every entry matches its canonical spelling and casing.

- **Applied Change**: Structured post-transaction record (`AppliedChange`) emitted strictly on zero exit so the UI reconciles package state without parsing log prefixes.
- **Askpass Socket**: Private `0700`/`0600` Unix-domain socket used by `sudo -A` (`AskpassSocketGuard`) to supply a `SecretString` password only to the matching UID peer via `SO_PEERCRED`.
- **Backend**: One package-manager implementation (`Backend` trait) covering detection, catalog sync, inspection, dry-run planning, command construction, lock inspection, protection rules, and progress extraction.
- **Catalog**: In-memory snapshot (`Catalog`) of packages across active backends, paired with per-repo summary counts (`RepoSummary`).
- **Effect**: Pure description of side-effectful work (`Effect` enum) returned by `rig-tui`'s `update()` and executed by the `rig` binary.
- **Filter Chip**: Horizontal quick-filter pill in the `Filter [h/l]` bar (`ChipFilter`) scoping the visible package list by source, state, or repository.
- **Indeterminate Progress**: Spinner plus elapsed wall time paired with the live terminal pane when a tool emits no structured progress stream (`ProgressSignal::Indeterminate`).
- **Instance Lock**: Advisory `flock(2)` lock (`InstanceLock`) preventing two interactive `rig` TUI processes from mutating the same user state concurrently. Never unlinked on release.
- **Keymap**: Single-source-of-truth binding registry (`KEYBINDINGS` plus `[keys]` overrides in `Keymap`) driving input dispatch, footer hints, and the `?` Help modal.
- **Lazy Catalog**: Remote package index fetched only when the user enters its filter chip (`AUR`, `Flatpak`, or `Snap`) instead of blocking startup.
- **Mode**: A distinct way to use `rig`: **TUI mode** (interactive terminal UI), **CLI mode** (headless subcommands), or **Contributor mode** (building, testing, and extending the workspace).
- **Package Key**: Canonical four-part identity `(backend, repo, scope, name)` (`PkgKey`). Same-named packages in different repos or scopes remain distinct.
- **Progress Signal**: Either observed `Determinate` values or honest `Indeterminate` status (`ProgressSignal`) attached to a transaction phase.
- **Protected Package**: Essential system package, running kernel, or core runtime snap whose removal requires typing exact `CONFIRM`.
- **PTY Engine**: Single pseudo-terminal plus VT emulator pipeline (`PtyHandle` + `AvtEmulator`) shared by both interactive and non-interactive transactions.
- **Query AST**: Parsed structured search representation (`QueryAst`) combining free text with `repo:`, `is:`, `source:`, `size:`, negation, and quoted phrases.
- **Source Stamp**: Real filesystem metadata tuple (`SourceStamp` — path, size, mtime, entry count) used to invalidate `rkyv` catalog caches instead of a wall-clock TTL.
- **Terminal Snapshot**: Immutable, coalesced copy of the VT emulator grid (`TermSnapshot`) published over a `watch` channel without blocking the PTY reader thread.
- **Transaction Plan**: Dry-run preview (`TxPlan`) listing installs, upgrades, removals, size totals, warnings, and conflicts before any mutating command runs.
